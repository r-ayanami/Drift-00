//! Protocole de calibration 10 s.  Usage : drift-capture [index_manette]

use drift_core::{analysis, capture, device, filter};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let api = hidapi::HidApi::new()?;
    let found = device::find(&api);
    if found.is_empty() {
        return Err("aucune manette supportée (DS4, DualSense, Switch Pro, Joy-Con) détectée".into());
    }
    for (i, (m, d)) in found.iter().enumerate() {
        println!("[{i}] {m:?}  {}", d.product_string().unwrap_or("?"));
    }
    let idx: usize = std::env::args().nth(1).map(|a| a.parse()).transpose()?.unwrap_or(0);
    let (model, info) = *found.get(idx).ok_or("index de manette invalide")?;
    let dev = info.open_device(&api)?;
    model.init(&dev)?;

    let (_, samples) = capture::guided(dev, model, |m| println!("{m}"), |_| {})?;
    let rate = capture::rate(&samples);
    println!("\n{} échantillons, {rate:.0} Hz effectifs", samples.len());

    for (stick, name) in [(0, "GAUCHE"), (1, "DROIT")] {
        if model.sticks()[stick] {
            match analysis::analyze(&samples, model, stick) {
                Ok(r) => println!(
                    "\n=== Stick {name} ===\n{r:#?}\nParamètres de filtre : {:#?}",
                    filter::Params::from_profile(&r, model, rate)
                ),
                Err(e) => println!("\n=== Stick {name} === analyse impossible : {e}"),
            }
        }
    }
    Ok(())
}
