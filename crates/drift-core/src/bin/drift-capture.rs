//! Protocole de calibration 10 s.  Usage : drift-capture [index_manette]

use drift_core::{analysis, capture, filter, source};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let api = hidapi::HidApi::new()?;
    let found = source::list(&api);
    if found.is_empty() {
        return Err("aucune manette détectée".into());
    }
    for (i, e) in found.iter().enumerate() {
        println!("[{i}] {:?}  {}", e.model, e.name);
    }
    let idx: usize = std::env::args().nth(1).map(|a| a.parse()).transpose()?.unwrap_or(0);
    let entry = found.get(idx).ok_or("index de manette invalide")?;
    let model = entry.model;
    let src = entry.open(&api)?;

    let (_, samples) = capture::guided(src, |m| println!("{m}"), |_| {})?;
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
