//! Boucle temps réel : report HID → filtres → manette Xbox 360 virtuelle (ViGEmBus).
//! Pilotée par les reports (docs/ARCHITECTURE.md §1) : aucun timer, aucune allocation, aucun lock.

use drift_core::{capture::raise_priority, filter::StickFilter, source::Source};
use std::error::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use vigem_client::{Client, TargetId, XButtons, XGamepad, Xbox360Wired};

#[derive(Debug, Default)]
pub struct Stats {
    pub reports: u64,
    /// Latence ajoutée par report (fin de read → fin de l'envoi à ViGEm), en µs.
    pub mean_us: f64,
    pub max_us: f64,
}

/// Tourne jusqu'à ce que `stop` passe à true ou que la manette se déconnecte.
/// La manette virtuelle est débranchée au retour (Drop de `Xbox360Wired`).
/// `on_tick(brut, corrigé, boutons)` est appelé dans le thread temps réel : il ne doit jamais bloquer.
pub fn run(
    src: &mut Source,
    mut filters: [Option<StickFilter>; 2],
    stop: &AtomicBool,
    mut on_tick: impl FnMut(&[u16; 4], &[[f32; 2]; 2], u16),
) -> Result<Stats, Box<dyn Error>> {
    let mut pad = plug_virtual_pad()?;
    // Une manette Xbox physique se lit via XInput, comme notre manette virtuelle : il faut
    // connaître l'indice de la virtuelle pour ne jamais relire notre propre sortie.
    let mut virt = None;
    for _ in 0..40 {
        if let Ok(i) = pad.get_user_index() {
            virt = Some(i);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if virt.is_none() && matches!(src, Source::XInput(_)) {
        return Err("Impossible d'identifier la manette virtuelle parmi les manettes Xbox. Relance la correction.".into());
    }
    src.avoid_xinput(virt);
    raise_priority();
    // Le pilote peut refuser quelques reports juste après le branchement (ou de façon passagère) :
    // on saute ces reports, et on n'abandonne que si l'envoi échoue sans interruption pendant 1 s.
    let mut failing_since: Option<Instant> = None;

    let (t0, mut total, mut st) = (Instant::now(), Duration::ZERO, Stats::default());
    while !stop.load(Ordering::Relaxed) {
        // Rend la main dès qu'un nouvel état arrive.
        let Some(frame) = src.read(10)? else { continue };
        let tick = Instant::now();
        let (raw, buttons, lt, rt) = (frame.raw, frame.buttons, frame.lt, frame.rt);

        let t = (tick - t0).as_secs_f64();
        let mut s = [[0.0f32; 2]; 2];
        for (k, f) in filters.iter_mut().enumerate() {
            if let Some(f) = f {
                s[k] = f.process(t, raw);
            }
        }
        let sent = pad.update(&XGamepad {
            buttons: XButtons { raw: buttons },
            left_trigger: lt,
            right_trigger: rt,
            thumb_lx: axis(s[0][0]),
            thumb_ly: axis(s[0][1]),
            thumb_rx: axis(s[1][0]),
            thumb_ry: axis(s[1][1]),
        });
        match sent {
            Ok(()) => failing_since = None,
            Err(e) => {
                if tick - *failing_since.get_or_insert(tick) > Duration::from_secs(1) {
                    return Err(format!("La manette virtuelle ne répond plus ({e}). Relance la correction.").into());
                }
            }
        }

        let dt = tick.elapsed();
        on_tick(&raw, &s, buttons);
        total += dt;
        st.max_us = st.max_us.max(dt.as_secs_f64() * 1e6);
        st.reports += 1;
    }
    st.mean_us = total.as_secs_f64() * 1e6 / st.reports.max(1) as f64;
    Ok(st)
}

/// Branche la manette Xbox 360 virtuelle. Réessaie en cas d'échec passager du pilote.
fn plug_virtual_pad() -> Result<Xbox360Wired<Client>, Box<dyn Error>> {
    let mut last = String::new();
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(300));
        }
        let client = match Client::connect() {
            Ok(c) => c,
            Err(vigem_client::Error::BusNotFound) => {
                return Err("Le pilote ViGEmBus n'est pas installé : installe-le depuis le panneau Préparation, puis relance la correction.".into())
            }
            Err(e) => {
                last = format!("connexion au pilote : {e}");
                continue;
            }
        };
        let mut pad = Xbox360Wired::new(client, TargetId::XBOX360_WIRED);
        if let Err(e) = pad.plugin() {
            last = format!("branchement : {e}");
            continue; // `pad` est débranché en sortant de portée
        }
        // Simple attente que Windows ait reconnu la manette : certaines versions du pilote la font
        // échouer (ex. erreur 259) alors que la manette fonctionne. Les premiers envois sont tolérés.
        let _ = pad.wait_ready();
        return Ok(pad);
    }
    Err(format!("Impossible de brancher la manette virtuelle ({last}). Redémarre le PC si ça persiste.").into())
}

/// Le pilote ViGEmBus est-il installé ?
pub fn vigem_installed() -> bool {
    !matches!(Client::connect(), Err(vigem_client::Error::BusNotFound))
}

fn axis(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0).round() as i16
}
