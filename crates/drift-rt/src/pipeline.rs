//! Boucle temps réel : report HID → filtres → manette Xbox 360 virtuelle (ViGEmBus).
//! Pilotée par les reports (docs/ARCHITECTURE.md §1) : aucun timer, aucune allocation, aucun lock.

use drift_core::{capture::raise_priority, device::Model, filter::StickFilter};
use hidapi::HidDevice;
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
/// `on_tick(brut, corrigé)` est appelé dans le thread temps réel : il ne doit jamais bloquer.
pub fn run(
    dev: &HidDevice,
    model: Model,
    mut filters: [Option<StickFilter>; 2],
    stop: &AtomicBool,
    mut on_tick: impl FnMut(&[u16; 4], &[[f32; 2]; 2]),
) -> Result<Stats, Box<dyn Error>> {
    let client = Client::connect().map_err(|e| -> Box<dyn Error> {
        match e {
            vigem_client::Error::BusNotFound => {
                "Le pilote ViGEmBus n'est pas installé : installe-le (winget install ViGEm.ViGEmBus), puis relance l'application.".into()
            }
            e => format!("ViGEmBus inaccessible : {e}").into(),
        }
    })?;
    let mut pad = Xbox360Wired::new(client, TargetId::XBOX360_WIRED);
    pad.plugin()?;
    pad.wait_ready()?;
    raise_priority();

    let mut buf = [0u8; 128];
    let (t0, mut total, mut st) = (Instant::now(), Duration::ZERO, Stats::default());
    while !stop.load(Ordering::Relaxed) {
        let n = dev.read_timeout(&mut buf, 10)?; // rend la main dès qu'un report arrive
        let tick = Instant::now();
        let r = &buf[..n];
        let (Some(raw), Some((buttons, lt, rt))) = (model.parse(r), model.buttons(r)) else { continue };

        let t = (tick - t0).as_secs_f64();
        let mut s = [[0.0f32; 2]; 2];
        for (k, f) in filters.iter_mut().enumerate() {
            if let Some(f) = f {
                s[k] = f.process(t, raw);
            }
        }
        pad.update(&XGamepad {
            buttons: XButtons { raw: buttons },
            left_trigger: lt,
            right_trigger: rt,
            thumb_lx: axis(s[0][0]),
            thumb_ly: axis(s[0][1]),
            thumb_rx: axis(s[1][0]),
            thumb_ry: axis(s[1][1]),
        })?;

        let dt = tick.elapsed();
        on_tick(&raw, &s);
        total += dt;
        st.max_us = st.max_us.max(dt.as_secs_f64() * 1e6);
        st.reports += 1;
    }
    st.mean_us = total.as_secs_f64() * 1e6 / st.reports.max(1) as f64;
    Ok(st)
}

/// Le pilote ViGEmBus est-il installé ?
pub fn vigem_installed() -> bool {
    !matches!(Client::connect(), Err(vigem_client::Error::BusNotFound))
}

fn axis(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0).round() as i16
}
