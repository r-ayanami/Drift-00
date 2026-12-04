//! Écriture de la calibration des sticks dans la manette, pour qu'elle reste corrigée sur console.
//!
//! - DualShock 4 / DualSense (USB) : la manette sait se calibrer elle-même (centre, puis course) ;
//!   on pilote cette routine puis on l'enregistre en mémoire permanente. Protocole repris de
//!   dualshock-tools (MIT, https://github.com/dualshock-tools/dualshock-tools.github.io).
//!   Tant que ce n'est pas enregistré, débrancher la manette annule tout.
//! - Pro Controller / Joy-Con : on écrit la « calibration utilisateur » en mémoire SPI, la même
//!   zone que l'écran de calibration de la console. La calibration d'usine (zone séparée) n'est
//!   jamais touchée ; « Revenir à l'usine » efface la zone utilisateur. Format documenté par
//!   dekuNukem (Nintendo_Switch_Reverse_Engineering).
//! - Xbox et manettes génériques : aucune calibration modifiable connue.

use crate::analysis::StickReport;
use crate::device::Model;
use hidapi::HidDevice;
use std::io;
use std::thread::sleep;
use std::time::{Duration, Instant};

fn err(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

fn hid<T>(r: hidapi::HidResult<T>) -> io::Result<T> {
    r.map_err(io::Error::other)
}

// ───────────────────────────── PlayStation ─────────────────────────────

/// Étape de la routine de calibration interne d'une manette Sony.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SonyStep {
    CenterBegin,
    /// Prélève un point de repos (à refaire après avoir bougé puis lâché les sticks).
    CenterSample,
    CenterEnd,
    RangeBegin,
    RangeEnd,
}

impl SonyStep {
    fn args(self) -> [u8; 3] {
        match self {
            SonyStep::CenterBegin => [1, 1, 1],
            SonyStep::CenterSample => [3, 1, 1],
            SonyStep::CenterEnd => [2, 1, 1],
            SonyStep::RangeBegin => [1, 1, 2],
            SonyStep::RangeEnd => [2, 1, 2],
        }
    }

    /// Réponses attendues (DS4 : rapports 0x91 et 0x92 ; DualSense : 0x83).
    fn expect(self, model: Model) -> (u32, Option<u32>) {
        let ds4 = model == Model::Ds4;
        match self {
            SonyStep::CenterBegin | SonyStep::CenterSample => {
                if ds4 { (0x9101_0101, Some(0x9201_01ff)) } else { (0x8301_0101, None) }
            }
            SonyStep::CenterEnd => if ds4 { (0x9101_0102, Some(0x9201_0101)) } else { (0x8301_0102, None) },
            SonyStep::RangeBegin => if ds4 { (0x9101_0201, Some(0x9201_02ff)) } else { (0x8301_0201, None) },
            SonyStep::RangeEnd => if ds4 { (0x9101_0202, Some(0x9201_0201)) } else { (0x8301_0202, None) },
        }
    }
}

fn get_feature(dev: &HidDevice, id: u8) -> io::Result<Vec<u8>> {
    let mut buf = [0u8; 128];
    buf[0] = id;
    let n = hid(dev.get_feature_report(&mut buf))?;
    Ok(buf[..n].to_vec())
}

fn be32(v: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(v.get(..4)?.try_into().ok()?))
}

impl SonyStep {
    fn label(self) -> &'static str {
        match self {
            SonyStep::CenterBegin => "début du centre",
            SonyStep::CenterSample => "mesure du centre",
            SonyStep::CenterEnd => "fin du centre",
            SonyStep::RangeBegin => "début de la course",
            SonyStep::RangeEnd => "fin de la course",
        }
    }
}

/// Envoie une commande de calibration et lit l'état qui en résulte.
fn sony_cmd(dev: &HidDevice, model: Model, args: [u8; 3]) -> io::Result<(Option<u32>, Option<u32>)> {
    let cmd = if model == Model::Ds4 { 0x90 } else { 0x82 };
    let mut out = vec![cmd];
    out.extend(args);
    hid(dev.send_feature_report(&out))?;
    sleep(Duration::from_millis(200));
    sony_status(dev, model)
}

fn sony_status(dev: &HidDevice, model: Model) -> io::Result<(Option<u32>, Option<u32>)> {
    if model == Model::Ds4 {
        Ok((be32(&get_feature(dev, 0x91)?), be32(&get_feature(dev, 0x92)?)))
    } else {
        Ok((be32(&get_feature(dev, 0x83)?), None))
    }
}

/// État : [rapport, 01, étape (1 = centre, 2 = course), état (1 = en cours, 2 = terminé)].
/// Renvoie l'étape restée ouverte, s'il y en a une.
fn open_stage(status: Option<u32>) -> Option<u8> {
    let b = status?.to_be_bytes();
    (b[1] == 1 && b[3] == 1 && matches!(b[2], 1 | 2)).then_some(b[2])
}

/// Exécute une étape et vérifie la réponse de la manette.
pub fn sony_step(dev: &HidDevice, model: Model, step: SonyStep) -> io::Result<()> {
    if step == SonyStep::CenterBegin {
        // Une tentative interrompue peut laisser une étape ouverte : la manette refuse alors de
        // recommencer. On la referme d'abord (temporaire : rien n'est enregistré avant sony_save).
        if let Some(stage) = sony_status(dev, model).ok().and_then(|s| open_stage(s.0)) {
            sony_cmd(dev, model, [2, 1, stage])?;
        }
    }
    let (d1, d2) = sony_cmd(dev, model, step.args())?;
    let (e1, e2) = step.expect(model);
    if d1 != Some(e1) || (e2.is_some() && d2 != e2) {
        let why = match open_stage(d1) {
            Some(1) => "une calibration du centre est déjà en cours",
            Some(2) => "une calibration de la course est déjà en cours",
            _ => "réponse inattendue",
        };
        let code = d1.map_or("aucun".to_string(), |v| format!("{v:08X}"));
        return Err(err(format!(
            "La manette a refusé l'étape « {} » ({why}, code {code}). Débranche puis rebranche la manette, puis réessaie.              Si ça persiste, c'est peut-être une copie non officielle : elles ne prennent pas en charge la calibration.",
            step.label()
        )));
    }
    Ok(())
}

/// Enregistre définitivement la calibration courante (déverrouille puis reverrouille la mémoire).
pub fn sony_save(dev: &HidDevice, model: Model) -> io::Result<()> {
    if model == Model::Ds4 {
        hid(dev.send_feature_report(&[0xa0, 10, 2, 0x3e, 0x71, 0x7f, 0x89]))?;
        sleep(Duration::from_millis(100));
        hid(dev.send_feature_report(&[0xa0, 10, 1, 0]))?;
    } else {
        hid(dev.send_feature_report(&[0x80, 3, 2, 101, 50, 64, 12]))?;
        get_feature(dev, 0x81)?;
        sleep(Duration::from_millis(100));
        hid(dev.send_feature_report(&[0x80, 3, 1]))?;
        get_feature(dev, 0x81)?;
    }
    sleep(Duration::from_millis(200));
    Ok(())
}

// ───────────────────────────── Nintendo Switch ─────────────────────────────

/// Zone de calibration utilisateur : [magic B2 A1][9 octets] pour chaque stick.
const USER_LEFT: u32 = 0x8010;
const USER_RIGHT: u32 = 0x801B;
const USER_LEN: usize = 11;
const MAGIC: [u8; 2] = [0xB2, 0xA1];
/// Sauvegarde : calibration d'usine (0x6000, 0x60 octets) puis utilisateur (0x8000, 0x40 octets).
pub const BACKUP_FACTORY: (u32, usize) = (0x6000, 0x60);
pub const BACKUP_USER: (u32, usize) = (0x8000, 0x40);
/// Marge sous le bord mesuré : la console doit pouvoir atteindre la butée sans forcer.
const EDGE_MARGIN: f32 = 0.05;

/// Sous-commande Switch (report de sortie 0x01) ; renvoie les données de la réponse 0x21.
fn switch_subcmd(dev: &HidDevice, counter: &mut u8, id: u8, args: &[u8]) -> io::Result<Vec<u8>> {
    let mut pkt = vec![0x01, *counter & 0x0F, 0x00, 0x01, 0x40, 0x40, 0x00, 0x01, 0x40, 0x40, id];
    pkt.extend_from_slice(args);
    *counter = counter.wrapping_add(1);
    hid(dev.write(&pkt))?;
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut buf = [0u8; 128];
    while Instant::now() < deadline {
        let n = hid(dev.read_timeout(&mut buf, 50))?;
        if n > 15 && buf[0] == 0x21 && buf[14] == id {
            if buf[13] & 0x80 == 0 {
                return Err(err(format!("la manette a refusé la commande 0x{id:02x}")));
            }
            return Ok(buf[15..n].to_vec());
        }
    }
    Err(err(format!("pas de réponse de la manette (commande 0x{id:02x})")))
}

pub fn spi_read(dev: &HidDevice, addr: u32, len: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    let mut counter = 0;
    while out.len() < len {
        let a = addr + out.len() as u32;
        let n = (len - out.len()).min(0x1D);
        let mut args = a.to_le_bytes().to_vec();
        args.push(n as u8);
        let r = switch_subcmd(dev, &mut counter, 0x10, &args)?;
        // Réponse : adresse (4), taille (1), données.
        if r.len() < 5 + n || r[..4] != a.to_le_bytes() || r[4] as usize != n {
            return Err(err("réponse de lecture SPI inattendue"));
        }
        out.extend_from_slice(&r[5..5 + n]);
    }
    Ok(out)
}

fn spi_write(dev: &HidDevice, addr: u32, data: &[u8]) -> io::Result<()> {
    assert!(data.len() <= 0x1D);
    let mut args = addr.to_le_bytes().to_vec();
    args.push(data.len() as u8);
    args.extend_from_slice(data);
    let r = switch_subcmd(dev, &mut 0, 0x11, &args)?;
    if r.first() != Some(&0) {
        return Err(err("écriture SPI refusée par la manette"));
    }
    // Relecture : on ne fait confiance qu'à ce qui est réellement en mémoire.
    if spi_read(dev, addr, data.len())? != data {
        return Err(err("la relecture ne correspond pas à ce qui a été écrit"));
    }
    Ok(())
}

/// Copie des zones de calibration (usine puis utilisateur), à enregistrer avant toute écriture.
pub fn switch_backup(dev: &HidDevice) -> io::Result<Vec<u8>> {
    let mut b = spi_read(dev, BACKUP_FACTORY.0, BACKUP_FACTORY.1)?;
    b.extend(spi_read(dev, BACKUP_USER.0, BACKUP_USER.1)?);
    Ok(b)
}

/// Deux valeurs 12 bits sur 3 octets.
fn pack12(a: u16, b: u16) -> [u8; 3] {
    [(a & 0xFF) as u8, (((a >> 8) & 0x0F) | ((b & 0x0F) << 4)) as u8, ((b >> 4) & 0xFF) as u8]
}

fn unpack12(v: &[u8]) -> (u16, u16) {
    (v[0] as u16 | ((v[1] as u16 & 0x0F) << 8), (v[1] as u16 >> 4) | ((v[2] as u16) << 4))
}

/// Centre et distances jusqu'au bord (12 bits) : [centre x, y], [max au-dessus x, y], [min en dessous x, y].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchCal {
    pub center: [u16; 2],
    pub above: [u16; 2],
    pub below: [u16; 2],
}

impl SwitchCal {
    /// Depuis l'analyse : centre au repos, bord *typique* dans chaque direction d'axe, moins une marge.
    pub fn from_report(r: &StickReport, model: Model) -> Self {
        let half = model.nominal().1;
        let edge = |deg: usize, fallback: f32| -> u16 {
            let raw = match &r.circularity {
                // Moyenne des 3 secteurs de 10° autour de l'axe.
                Some(c) => {
                    let k = deg / 10;
                    let v: Vec<f32> = [k + 35, k, k + 1].iter().map(|&i| c.r_max[i % 36]).filter(|&x| x > 0.0).collect();
                    if v.is_empty() { fallback } else { v.iter().sum::<f32>() / v.len() as f32 * half }
                }
                None => fallback,
            };
            (raw * (1.0 - EDGE_MARGIN)).round().clamp(1.0, 0xFFF as f32) as u16
        };
        let c = r.raw_cal.center;
        let ext = |a: usize, up: bool| {
            (if up { r.raw_cal.max[a] as f32 - c[a] as f32 } else { c[a] as f32 - r.raw_cal.min[a] as f32 }).max(1.0)
        };
        Self {
            center: c,
            above: [edge(0, ext(0, true)), edge(90, ext(1, true))],
            below: [edge(180, ext(0, false)), edge(270, ext(1, false))],
        }
    }

    /// Ordre des blocs : stick gauche = max, centre, min ; stick droit = centre, min, max.
    pub fn encode(&self, left: bool) -> [u8; 9] {
        let max = pack12(self.above[0], self.above[1]);
        let mid = pack12(self.center[0], self.center[1]);
        let min = pack12(self.below[0], self.below[1]);
        let blocks = if left { [max, mid, min] } else { [mid, min, max] };
        let mut out = [0u8; 9];
        for (i, b) in blocks.iter().enumerate() {
            out[3 * i..3 * i + 3].copy_from_slice(b);
        }
        out
    }

    pub fn decode(v: &[u8; 9], left: bool) -> Self {
        let (a, b, c) = (unpack12(&v[0..3]), unpack12(&v[3..6]), unpack12(&v[6..9]));
        let ((ax, ay), (mx, my), (bx, by)) = if left { (a, b, c) } else { (c, a, b) };
        Self { center: [mx, my], above: [ax, ay], below: [bx, by] }
    }
}

fn user_addr(stick: usize) -> u32 {
    if stick == 0 { USER_LEFT } else { USER_RIGHT }
}

/// Écrit la calibration utilisateur des sticks fournis (indice 0 = gauche, 1 = droit).
pub fn switch_write(dev: &HidDevice, cals: [Option<SwitchCal>; 2]) -> io::Result<()> {
    for (s, cal) in cals.iter().enumerate() {
        if let Some(cal) = cal {
            let mut block = MAGIC.to_vec();
            block.extend(cal.encode(s == 0));
            spi_write(dev, user_addr(s), &block)?;
        }
    }
    Ok(())
}

/// Remet la zone utilisateur telle qu'elle était dans une sauvegarde.
pub fn switch_restore(dev: &HidDevice, backup: &[u8], model: Model) -> io::Result<()> {
    if backup.len() != BACKUP_FACTORY.1 + BACKUP_USER.1 {
        return Err(err("fichier de sauvegarde invalide"));
    }
    for s in (0..2).filter(|&s| model.sticks()[s]) {
        let off = BACKUP_FACTORY.1 + (user_addr(s) - BACKUP_USER.0) as usize;
        spi_write(dev, user_addr(s), &backup[off..off + USER_LEN])?;
    }
    Ok(())
}

/// Efface la calibration utilisateur : la manette retombe sur sa calibration d'usine.
pub fn switch_factory(dev: &HidDevice, model: Model) -> io::Result<()> {
    for s in (0..2).filter(|&s| model.sticks()[s]) {
        spi_write(dev, user_addr(s), &[0xFF; USER_LEN])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_roundtrip() {
        for (a, b) in [(0, 0), (0xFFF, 0), (0x123, 0xABC), (2048, 1500)] {
            assert_eq!(unpack12(&pack12(a, b)), (a, b));
        }
    }

    #[test]
    fn switch_cal_layout() {
        let c = SwitchCal { center: [2050, 1990], above: [1400, 1350], below: [1380, 1420] };
        for left in [true, false] {
            assert_eq!(SwitchCal::decode(&c.encode(left), left), c);
        }
        // Stick gauche : le premier bloc est le maximum (documentation dekuNukem).
        assert_eq!(unpack12(&c.encode(true)[0..3]), (1400, 1350));
        // Stick droit : le premier bloc est le centre.
        assert_eq!(unpack12(&c.encode(false)[0..3]), (2050, 1990));
    }

    #[test]
    fn switch_cal_from_analysis() {
        let rep = crate::analysis::analyze(&crate::analysis::tests::synthetic(), Model::SwitchPro, 0).unwrap();
        let c = SwitchCal::from_report(&rep, Model::SwitchPro);
        assert_eq!(c.center, rep.raw_cal.center);
        // Cercles de rayon 0,95 × 1500 dans le protocole synthétique, moins 5 % de marge.
        for v in c.above.into_iter().chain(c.below) {
            assert!((1300..=1400).contains(&v), "{c:?}");
        }
    }

    #[test]
    fn open_stage_detects_interrupted_calibration() {
        assert_eq!(open_stage(Some(0x9101_0201)), Some(2)); // course commencée (l'erreur vue sur une vraie DS4)
        assert_eq!(open_stage(Some(0x8301_0101)), Some(1)); // centre commencé, DualSense
        assert_eq!(open_stage(Some(0x9101_0202)), None); // course terminée
        assert_eq!(open_stage(None), None);
    }

    #[test]
    fn sony_expectations_match_reference() {
        assert_eq!(SonyStep::RangeEnd.expect(Model::Ds4), (0x9101_0202, Some(0x9201_0201)));
        assert_eq!(SonyStep::CenterEnd.expect(Model::DualSense), (0x8301_0102, None));
    }
}
