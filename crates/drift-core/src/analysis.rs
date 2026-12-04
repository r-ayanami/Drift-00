//! Statistiques du protocole de capture 10 s (voir docs/ARCHITECTURE.md §2.1).
//! Unités : position normalisée ≈ [-1, 1], Y vers le haut, sauf `RawCal` (unités brutes du device).

use crate::{capture::Sample, device::Model};
use std::f32::consts::TAU;

/// Fenêtres d'analyse (s). Les 0,5 s après chaque consigne sont jetées (temps de réaction).
pub const REST: (f32, f32) = (0.5, 3.0);
pub const FLICK: (f32, f32) = (3.5, 7.0);
pub const ROTATE: (f32, f32) = (7.5, 10.0);

pub(crate) const R_HI: f32 = 0.6; // armé : stick poussé
pub(crate) const R_LO: f32 = 0.2; // relâché
const SETTLE_WIN: f32 = 0.04; // fenêtre de stabilité (s)
/// Un ressort usé ou un pouce qui glisse peut mettre plusieurs centaines de ms à ramener le stick.
const SETTLE_TIMEOUT: f32 = 1.0;

#[derive(Debug, Clone)]
pub struct RestStats {
    pub center: [f32; 2],
    /// Bruit haute fréquence : std(Δp)/√2.
    pub sigma_white: [f32; 2],
    /// std(p) ; ≫ sigma_white ⇒ dérive basse fréquence.
    pub sigma_total: [f32; 2],
    /// Pente de dérive lente (unités/s).
    pub creep_per_s: [f32; 2],
    /// max |p − centre| au repos.
    pub noise_radius: f32,
    pub n: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct HystSector {
    /// Point de repos moyen après relâchement depuis ce secteur, relatif au centre.
    pub offset: [f32; 2],
    /// Dispersion RMS des points de repos.
    pub spread: f32,
    pub n: u32,
}

#[derive(Debug, Clone)]
pub struct Hysteresis {
    /// Secteur k = direction de poussée k·45° (0 = droite, 2 = haut).
    pub sectors: [Option<HystSector>; 8],
    pub events: usize,
    /// max_k |offset_k|.
    pub magnitude: f32,
}

#[derive(Debug, Clone)]
pub struct Circularity {
    /// Rayon max par secteur de 10° (0 = secteur non couvert).
    pub r_max: [f32; 36],
    pub coverage: f32,
    /// RMS(R_k / mean(R) − 1) sur les secteurs couverts.
    pub error_rms: f32,
}

/// Format directement transposable en calibration Switch (centre, max−centre, centre−min).
#[derive(Debug, Clone)]
pub struct RawCal {
    pub center: [u16; 2],
    pub min: [u16; 2],
    pub max: [u16; 2],
}

#[derive(Debug, Clone)]
pub struct StickReport {
    pub rest: RestStats,
    pub hysteresis: Hysteresis,
    /// None si moins de la moitié des secteurs ont été couverts.
    pub circularity: Option<Circularity>,
    pub raw_cal: RawCal,
    /// Deadzone radiale recommandée sans compensation d'hystérésis.
    pub deadzone: f32,
    /// Deadzone radiale recommandée avec compensation d'hystérésis.
    pub deadzone_compensated: f32,
}

type Pt = (f32, [f32; 2]);

/// Protocole minuté de 10 s (CLI) : découpe la capture continue en phases par horodatage.
pub fn analyze(samples: &[Sample], model: Model, stick: usize) -> Result<StickReport, String> {
    let window = |w: (f32, f32)| samples.iter().filter(|s| s.t >= w.0 && s.t < w.1).copied().collect::<Vec<_>>();
    analyze_phases(&window(REST), &window(FLICK), &window(ROTATE), model, stick)
}

/// Analyse à partir des échantillons de chaque phase (repos, relâchements, cercles).
pub fn analyze_phases(
    rest: &[Sample],
    flick: &[Sample],
    rotate: &[Sample],
    model: Model,
    stick: usize,
) -> Result<StickReport, String> {
    let lsb = 1.0 / model.nominal().1;
    let rs = rest_stats(rest, model, stick)?;
    let hysteresis = hysteresis(flick, model, stick, &rs);

    let r_max = range(rotate, model, stick, &rs);
    let covered: Vec<f32> = r_max.iter().copied().filter(|&r| r > 0.0).collect();
    let circularity = (covered.len() >= 18).then(|| {
        let mean = covered.iter().sum::<f32>() / covered.len() as f32;
        let err = covered.iter().map(|r| (r / mean - 1.0).powi(2)).sum::<f32>() / covered.len() as f32;
        Circularity { r_max, coverage: covered.len() as f32 / 36.0, error_rms: err.sqrt() }
    });

    // Calibration brute : centre au repos, extrêmes pendant les mouvements.
    let n = rest.len() as f64;
    let center_raw = [0, 1].map(|a| (rest.iter().map(|s| s.raw[2 * stick + a] as f64).sum::<f64>() / n).round() as u16);
    let (mut min, mut max) = (center_raw, center_raw);
    for s in flick.iter().chain(rotate) {
        for a in 0..2 {
            let v = s.raw[2 * stick + a];
            min[a] = min[a].min(v);
            max[a] = max[a].max(v);
        }
    }

    let present = || hysteresis.sectors.iter().flatten();
    let worst = |f: &dyn Fn(&HystSector) -> f32| present().map(f).fold(0.0, f32::max);
    let deadzone = rs.noise_radius.max(worst(&|s| len(s.offset) + 2.0 * s.spread)) + 2.0 * lsb;
    let deadzone_compensated = rs.noise_radius.max(worst(&|s| 2.0 * s.spread)) + 2.0 * lsb;

    Ok(StickReport {
        rest: rs,
        hysteresis,
        circularity,
        raw_cal: RawCal { center: center_raw, min, max },
        deadzone,
        deadzone_compensated,
    })
}

/// Phase repos : centre, bruit, dérive lente.
pub fn rest_stats(rest: &[Sample], model: Model, stick: usize) -> Result<RestStats, String> {
    let rest: Vec<Pt> = rest.iter().map(|s| (s.t, model.normalize(s.raw, stick))).collect();
    if rest.len() < 20 {
        return Err(format!("trop peu d'échantillons au repos ({})", rest.len()));
    }
    let mut center = [0.0; 2];
    let mut sigma_white = [0.0; 2];
    let mut sigma_total = [0.0; 2];
    let mut creep_per_s = [0.0; 2];
    let (t_mean, _) = mean_std(rest.iter().map(|p| p.0));
    for a in 0..2 {
        let (m, sd) = mean_std(rest.iter().map(|p| p.1[a]));
        center[a] = m;
        sigma_total[a] = sd;
        sigma_white[a] = mean_std(rest.windows(2).map(|w| w[1].1[a] - w[0].1[a])).1 / 2f32.sqrt();
        let (cov, var) = rest.iter().fold((0.0, 0.0), |(c, v), p| {
            let dt = p.0 - t_mean;
            (c + dt * (p.1[a] - m), v + dt * dt)
        });
        creep_per_s[a] = if var > 0.0 { cov / var } else { 0.0 };
    }
    let noise_radius = rest.iter().map(|p| len([p.1[0] - center[0], p.1[1] - center[1]])).fold(0.0, f32::max);
    Ok(RestStats { center, sigma_white, sigma_total, creep_per_s, noise_radius, n: rest.len() })
}

/// Phase relâchements : point de retour moyen par direction de poussée.
pub fn hysteresis(flick: &[Sample], model: Model, stick: usize, rest: &RestStats) -> Hysteresis {
    let c = rest.center;
    let flick: Vec<Pt> = flick
        .iter()
        .map(|s| {
            let p = model.normalize(s.raw, stick);
            (s.t, [p[0] - c[0], p[1] - c[1]])
        })
        .collect();
    // 3 crans du capteur : un stick 8 bits au repos oscille souvent entre deux ou trois valeurs.
    let tol = 4.0 * rest.sigma_white[0].max(rest.sigma_white[1]) + 3.0 / model.nominal().1;
    let mut acc: [Vec<[f32; 2]>; 8] = Default::default();
    let mut armed: Option<f32> = None;
    let mut i = 0;
    while i < flick.len() {
        let q = flick[i].1;
        let r = len(q);
        if r >= R_HI {
            armed = Some(q[1].atan2(q[0]));
        } else if let (Some(theta), true) = (armed, r < R_LO) {
            armed = None;
            if let Some((point, next)) = settle_point(&flick, i, tol) {
                acc[sector(theta, 8)].push(point);
                i = next;
                continue;
            }
        }
        i += 1;
    }
    let sectors = acc.map(|pts| {
        (!pts.is_empty()).then(|| {
            let n = pts.len() as f32;
            let offset = [
                pts.iter().map(|p| p[0]).sum::<f32>() / n,
                pts.iter().map(|p| p[1]).sum::<f32>() / n,
            ];
            let spread =
                (pts.iter().map(|p| len([p[0] - offset[0], p[1] - offset[1]]).powi(2)).sum::<f32>() / n).sqrt();
            HystSector { offset, spread, n: pts.len() as u32 }
        })
    });
    let present = || sectors.iter().flatten();
    Hysteresis {
        events: present().map(|s| s.n as usize).sum(),
        magnitude: present().map(|s| len(s.offset)).fold(0.0, f32::max),
        sectors,
    }
}

/// Phase cercles : bord du stick par secteur de 10° (0 = secteur pas encore atteint).
/// Bord *typique*, pas le maximum : le maximum est atteint en forçant contre le bord et n'est
/// plus retrouvé en jeu, où la sortie plafonnerait alors sous 1. On prend la médiane des
/// échantillons proches du maximum du secteur (≥ 85 %), ce qui écarte aussi l'arrivée vers le bord.
pub fn range(rotate: &[Sample], model: Model, stick: usize, rest: &RestStats) -> [f32; 36] {
    let mut by_sector: [Vec<f32>; 36] = std::array::from_fn(|_| Vec::new());
    for s in rotate {
        let p = model.normalize(s.raw, stick);
        let q = [p[0] - rest.center[0], p[1] - rest.center[1]];
        let r = len(q);
        if r >= 0.5 {
            by_sector[sector(q[1].atan2(q[0]), 36)].push(r);
        }
    }
    by_sector.map(|mut v| {
        let max = v.iter().copied().fold(0.0, f32::max);
        v.retain(|&r| r >= 0.85 * max);
        v.sort_by(f32::total_cmp);
        v.get(v.len() / 2).copied().unwrap_or(0.0)
    })
}

/// Après un relâchement à l'index `i` : première fenêtre de SETTLE_WIN (≥ 3 échantillons)
/// dont l'amplitude crête-à-crête est < tol. Retourne (moyenne, index suivant).
fn settle_point(f: &[Pt], i: usize, tol: f32) -> Option<([f32; 2], usize)> {
    for j in i..f.len() {
        if f[j].0 - f[i].0 > SETTLE_TIMEOUT || len(f[j].1) >= R_HI {
            return None; // trop lent, ou le joueur a repoussé le stick
        }
        let k = (j..f.len()).find(|&k| f[k].0 - f[j].0 >= SETTLE_WIN && k - j >= 2)?;
        let w = &f[j..=k];
        let ptp = |a: usize| {
            let (lo, hi) = w.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(p.1[a]), hi.max(p.1[a])));
            hi - lo
        };
        if ptp(0) < tol && ptp(1) < tol {
            let n = w.len() as f32;
            let mean = [0, 1].map(|a| w.iter().map(|p| p.1[a]).sum::<f32>() / n);
            return Some((mean, k + 1));
        }
    }
    None
}

pub(crate) fn sector(theta: f32, n: usize) -> usize {
    ((theta / (TAU / n as f32)).round() as i64).rem_euclid(n as i64) as usize
}

fn len(p: [f32; 2]) -> f32 {
    p[0].hypot(p[1])
}

fn mean_std(it: impl Iterator<Item = f32> + Clone) -> (f32, f32) {
    let n = it.clone().count().max(1) as f32;
    let m = it.clone().sum::<f32>() / n;
    (m, (it.map(|v| (v - m).powi(2)).sum::<f32>() / n).sqrt())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const H: f32 = 0.04;

    /// Protocole synthétique (Switch Pro, 125 Hz) : centre (0,05 ; −0,02), bruit ±0,002,
    /// 8 relâchements avec retour décalé de H vers la direction de poussée, puis cercles de rayon 0,95.
    pub(crate) fn synthetic() -> Vec<Sample> {
        let (c_nom, half, _) = Model::SwitchPro.nominal();
        let center = [0.05, -0.02];
        let h = H;
        let mut seed = 1u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            ((seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0) * 0.002
        };
        let mut samples = Vec::new();
        let dt = 0.008; // 125 Hz
        for i in 0..1250 {
            let t = i as f32 * dt;
            let p = if t < 3.5 {
                [center[0] + noise(), center[1] + noise()]
            } else if t < 7.0 {
                let k = ((t - 3.5) / 0.4) as usize;
                let th = k.min(7) as f32 * TAU / 8.0;
                if k < 8 && (t - 3.5) % 0.4 < 0.12 {
                    [0.95 * th.cos(), 0.95 * th.sin()]
                } else {
                    [center[0] + h * th.cos() + noise(), center[1] + h * th.sin() + noise()]
                }
            } else {
                let th = TAU * t;
                [center[0] + 0.95 * th.cos(), center[1] + 0.95 * th.sin()]
            };
            let raw = |v: f32| (c_nom + v * half).round() as u16;
            samples.push(Sample { t, raw: [raw(p[0]), raw(p[1]), 2048, 2048] });
        }
        samples
    }

    #[test]
    fn recovers_center_hysteresis_and_circularity() {
        let h = H;
        let r = analyze(&synthetic(), Model::SwitchPro, 0).unwrap();
        assert!((r.rest.center[0] - 0.05).abs() < 0.002 && (r.rest.center[1] + 0.02).abs() < 0.002);
        assert!(r.rest.sigma_white[0] > 0.0 && r.rest.sigma_white[0] < 0.003);
        assert_eq!(r.hysteresis.events, 8, "{:#?}", r.hysteresis);
        for (k, s) in r.hysteresis.sectors.iter().enumerate() {
            let s = s.expect("chaque direction couverte");
            let th = k as f32 * TAU / 8.0;
            assert!((s.offset[0] - h * th.cos()).abs() < 0.005 && (s.offset[1] - h * th.sin()).abs() < 0.005);
        }
        assert!((r.hysteresis.magnitude - h).abs() < 0.005);
        assert!(r.deadzone > h && r.deadzone_compensated < r.deadzone);
        let c = r.circularity.unwrap();
        assert_eq!(c.coverage, 1.0);
        assert!(c.error_rms < 0.01);
        assert_eq!(r.raw_cal.center, [2123, 2018]);
    }

    /// Vu sur une vraie DualShock 4 : au repos le capteur 8 bits est parfaitement stable, mais
    /// après un relâchement le stick s'arrête entre deux valeurs et oscille sur trois crans.
    /// Avec une tolérance de 2 crans, ces relâchements n'étaient jamais comptés.
    #[test]
    fn noisy_release_on_8bit_sensor_is_counted() {
        let model = Model::Ds4;
        let lsb = 1.0 / 127.5;
        let raw = |x: f32, y: f32| {
            let q = |v: f32| (127.5 + v * 127.5).round().clamp(0.0, 255.0) as u16;
            [q(x), q(-y), 128, 128]
        };
        let dt = 0.004f32;
        let rest: Vec<Sample> = (0..625).map(|i| Sample { t: i as f32 * dt, raw: raw(0.05, -0.03) }).collect();
        let rs = rest_stats(&rest, model, 0).unwrap();
        assert!(rs.sigma_white[0] < 1e-6, "repos parfaitement stable");
        let mut flick = vec![];
        let mut t = 0.0f32;
        for k in 0..4 {
            let a = k as f32 * TAU / 4.0;
            let t0 = t;
            let mut i = 0;
            while t - t0 < 1.0 {
                let e = t - t0;
                let r = if e < 0.15 { 0.95 } else { 0.06 + 0.89 * (-(e - 0.15) / 0.06).exp() };
                let jitter = (i % 3) as f32 * lsb; // 0, 1, 2 crans
                flick.push(Sample { t, raw: raw(0.05 + r * a.cos() + jitter, -0.03 + r * a.sin()) });
                t += dt;
                i += 1;
            }
        }
        assert_eq!(hysteresis(&flick, model, 0, &rs).events, 4);
    }
}