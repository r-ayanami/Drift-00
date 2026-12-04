//! Mode temps réel : calibration 10 s, puis la manette corrigée est exposée en Xbox 360 virtuelle
//! et la manette physique masquée par HidHide.
//! Usage (en administrateur, pour HidHide) : drift-live [index_manette] [deadzone_du_jeu 0..1]

use drift_core::{
    analysis, capture, device,
    filter::{Params, StickFilter},
};
use drift_rt::{hidhide, pipeline};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows_sys::Win32::{Foundation::BOOL, System::Console::SetConsoleCtrlHandler};

static STOP: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn on_ctrl(_: u32) -> BOOL {
    STOP.store(true, Ordering::Relaxed);
    // Fermeture de la console : Windows tue le process au retour, on laisse le main restaurer HidHide.
    std::thread::sleep(Duration::from_millis(500));
    1
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) };
    let mut args = std::env::args().skip(1);
    let idx: usize = args.next().map(|a| a.parse()).transpose()?.unwrap_or(0);
    let game_dz: f32 = args.next().map(|a| a.parse()).transpose()?.unwrap_or(0.0);
    if !(0.0..1.0).contains(&game_dz) {
        return Err("la deadzone du jeu doit être dans [0, 1)".into());
    }

    let api = hidapi::HidApi::new()?;
    let found = device::find(&api);
    for (i, (m, d)) in found.iter().enumerate() {
        println!("[{i}] {m:?}  {}", d.product_string().unwrap_or("?"));
    }
    let (model, info) = *found.get(idx).ok_or("aucune manette supportée à cet index")?;
    let dev = info.open_device(&api)?;
    model.init(&dev)?;
    let instance = hidhide::instance_path(&info.path().to_string_lossy());

    let (dev, samples) = capture::guided(dev, model, |m| println!("{m}"), |_| {})?;
    let rate = capture::rate(&samples);
    let mut filters = [None, None];
    for s in 0..2 {
        if model.sticks()[s] {
            let r = analysis::analyze(&samples, model, s).map_err(|e| format!("stick {s} : {e} — relance la calibration"))?;
            let mut p = Params::from_profile(&r, model, rate);
            p.game_deadzone = game_dz;
            println!(
                "Stick {s} : hystérésis {:.3}, deadzone {:.3} (compensée {:.3}), {} retours mesurés",
                r.hysteresis.magnitude, r.deadzone, r.deadzone_compensated, r.hysteresis.events
            );
            filters[s] = Some(StickFilter::new(model, s, &r, p));
        }
    }

    // Vit jusqu'à la fin de main, y compris sur erreur ou panique : le Drop restaure HidHide.
    let _hidden = match instance.as_deref().map(hidhide::Hidden::hide) {
        Some(Ok(g)) => {
            println!("Manette physique masquée par HidHide.");
            Some(g)
        }
        Some(Err(e)) => {
            eprintln!("⚠ HidHide indisponible ({e}) : le jeu verra les deux manettes. Installe HidHide et lance en administrateur.");
            None
        }
        None => {
            eprintln!("⚠ chemin HID inattendu ({:?}) : manette non masquée.", info.path());
            None
        }
    };

    println!("Manette Xbox 360 virtuelle active ({rate:.0} Hz). Ctrl+C pour arrêter.");
    let st = pipeline::run(&dev, model, filters, &STOP, |_, _| {})?;
    println!("{} reports, latence ajoutée : moyenne {:.1} µs, max {:.1} µs", st.reports, st.mean_us, st.max_us);
    Ok(())
}
