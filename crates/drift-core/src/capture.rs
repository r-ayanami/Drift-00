use crate::source::Source;
use std::io;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Sample {
    /// Secondes depuis le début de la capture (horodaté à la réception du report).
    pub t: f32,
    /// [lx, ly, rx, ry] en unités brutes du device.
    pub raw: [u16; 4],
}

/// Lance le thread temps réel de capture pendant `dur`. Piloté par les reports (pas de timer) :
/// chaque report est horodaté dès son arrivée.
/// Rend la source à la fin pour la suite (mode live). `on_sample` voit chaque échantillon (télémétrie UI).
pub fn spawn(
    mut src: Source,
    dur: Duration,
    mut on_sample: impl FnMut(&Sample) + Send + 'static,
) -> JoinHandle<io::Result<(Source, Vec<Sample>)>> {
    thread::Builder::new()
        .name("hid-rt".into())
        .spawn(move || {
            raise_priority();
            // Pré-alloué : ≤ 1 report/ms, donc aucune allocation dans la boucle.
            let mut out = Vec::with_capacity(dur.as_millis() as usize + 64);
            let t0 = Instant::now();
            while t0.elapsed() < dur {
                // Rend la main dès qu'un report arrive ; le timeout ne borne que la latence d'arrêt.
                if let Some(f) = src.read(10)? {
                    out.push(Sample { t: t0.elapsed().as_secs_f32(), raw: f.raw });
                    on_sample(&out[out.len() - 1]);
                }
            }
            Ok((src, out))
        })
        .expect("spawn hid-rt thread")
}

/// Protocole de calibration 10 s (docs/ARCHITECTURE.md §2.1). `say` reçoit chaque consigne
/// au moment où elle doit s'afficher (console ou événement UI).
pub fn guided(
    src: Source,
    mut say: impl FnMut(&str),
    on_sample: impl FnMut(&Sample) + Send + 'static,
) -> io::Result<(Source, Vec<Sample>)> {
    say("Lâche les sticks. Départ dans 2 s…");
    thread::sleep(Duration::from_secs(2));
    let rt = spawn(src, Duration::from_secs(10), on_sample);
    let t0 = Instant::now();
    for (at, msg) in [
        (0, "1/3  NE TOUCHE À RIEN (repos)"),
        (3, "2/3  Pousse à fond dans une direction et LÂCHE — répète en changeant de direction"),
        (7, "3/3  Fais des CERCLES en butée"),
    ] {
        thread::sleep(Duration::from_secs(at).saturating_sub(t0.elapsed()));
        say(msg);
    }
    rt.join().expect("thread hid-rt paniqué")
}

/// Cadence effective des reports (Hz).
pub fn rate(samples: &[Sample]) -> f32 {
    let span = samples.last().map_or(0.0, |s| s.t) - samples.first().map_or(0.0, |s| s.t);
    samples.len() as f32 / span.max(1e-3)
}

#[cfg(windows)]
pub fn raise_priority() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
    };
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
}

#[cfg(not(windows))]
pub fn raise_priority() {}
