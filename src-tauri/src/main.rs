//! Façade Tauri : commandes UI → crates drift-core / drift-rt, télémétrie 60 Hz → UI.
//! Le device HID appartient à un seul thread à la fois (aperçu, calibration ou live).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use drift_core::{
    analysis::{self, StickReport},
    capture::{self, Sample},
    device::Model,
    flash::{self, SonyStep, SwitchCal},
    source::{self, Entry, Source},
    filter::{Params, Reactivity, StickFilter},
};
use drift_rt::{hidhide, pipeline};
use hidapi::{HidApi, HidDevice};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State};

/// Dernière position vue par le thread qui possède le device. Écrite en try_lock (jamais bloquant).
#[derive(Default)]
struct Tele {
    model: Option<Model>,
    raw: [u16; 4],
    out: Option<[[f32; 2]; 2]>,
    /// Boutons XInput. L'interface ne s'en sert que quand sa fenêtre est au premier plan.
    buttons: u16,
    seq: u64,
}
type Shared = Arc<Mutex<Tele>>;

fn publish(tele: &Shared, raw: &[u16; 4], out: Option<[[f32; 2]; 2]>, buttons: u16) {
    if let Ok(mut t) = tele.try_lock() {
        t.raw = *raw;
        t.out = out;
        t.buttons = buttons;
        t.seq += 1;
    }
}

/// Calibration par étapes : le thread d'aperçu range chaque échantillon dans la phase en cours.
#[derive(Default)]
struct Recorder {
    step: Option<usize>,
    start: Option<Instant>,
    phases: [Vec<Sample>; 3],
}
type Rec = Arc<Mutex<Recorder>>;

const REST_SKIP: f32 = 0.5; // temps de lâcher la manette après avoir validé
const REST_SECS: f32 = 2.5;
const FLICK_DIRS: usize = 6; // directions minimum (sur 8) pour passer à la suite
const RING_SECTORS: usize = 32; // secteurs minimum (sur 36)

impl Recorder {
    fn begin(&mut self, step: usize) {
        self.step = Some(step);
        self.start = Some(Instant::now());
        self.phases[step].clear();
    }

    fn rest(&self) -> Vec<Sample> {
        self.phases[0].iter().filter(|s| s.t >= REST_SKIP).copied().collect()
    }
}

#[derive(Serialize)]
struct Progress {
    step: usize,
    progress: f32,
    can_next: bool,
    /// Le stick a bougé pendant le repos : l'étape a été relancée.
    restarted: bool,
    /// Étape 2 : directions déjà validées par stick.
    dirs: [Option<[bool; 8]>; 2],
    /// Étape 3 : secteurs de 10° déjà atteints par stick.
    ring: [Option<Vec<bool>>; 2],
}

fn progress(rec: &mut Recorder, model: Model) -> Option<Progress> {
    let step = rec.step?;
    let sticks = [0, 1].map(|s| model.sticks()[s]);
    let mut p = Progress { step, progress: 0.0, can_next: false, restarted: false, dirs: [None, None], ring: [None, None] };
    let rest = rec.rest();
    let rest_stats = [0, 1].map(|s| sticks[s].then(|| analysis::rest_stats(&rest, model, s).ok()).flatten());
    match step {
        0 => {
            if rest_stats.iter().flatten().any(|r| r.noise_radius > 0.15) {
                rec.begin(0);
                p.restarted = true;
                return Some(p);
            }
            let elapsed = rec.phases[0].last().map_or(0.0, |s| s.t) - REST_SKIP;
            p.progress = (elapsed / REST_SECS).clamp(0.0, 1.0);
            p.can_next = p.progress >= 1.0;
        }
        1 => {
            let mut least = 8;
            for s in 0..2 {
                if let Some(rs) = &rest_stats[s] {
                    let d = analysis::hysteresis(&rec.phases[1], model, s, rs).sectors.map(|x| x.is_some());
                    least = least.min(d.iter().filter(|&&x| x).count());
                    p.dirs[s] = Some(d);
                }
            }
            p.progress = least as f32 / 8.0;
            p.can_next = least >= FLICK_DIRS;
        }
        _ => {
            let mut least = 36;
            for s in 0..2 {
                if let Some(rs) = &rest_stats[s] {
                    let r: Vec<bool> = analysis::range(&rec.phases[2], model, s, rs).iter().map(|&r| r > 0.0).collect();
                    least = least.min(r.iter().filter(|&&x| x).count());
                    p.ring[s] = Some(r);
                }
            }
            p.progress = least as f32 / 36.0;
            p.can_next = least >= RING_SECTORS;
        }
    }
    Some(p)
}

struct Worker {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<(Source, Option<pipeline::Stats>)>,
}

struct Pad {
    model: Model,
    entry: Entry,
    /// None pendant qu'un thread possède la manette.
    src: Option<Source>,
    worker: Option<Worker>,
    reports: [Option<StickReport>; 2],
    rate: f32,
    live: bool,
    /// Identifie la manette pour retrouver sa calibration (modèle + numéro de série).
    profile_key: String,
}

impl Pad {
    /// Arrête le thread en cours et récupère le device.
    fn stop(&mut self) -> Option<pipeline::Stats> {
        let w = self.worker.take()?;
        w.stop.store(true, Ordering::Relaxed);
        let (src, stats) = w.handle.join().ok()?;
        self.src = Some(src);
        stats
    }

    fn start_preview(&mut self, app: &AppHandle, tele: &Shared, rec: &Rec) {
        let Some(mut src) = self.src.take() else { return };
        let (stop, tele, app, rec) = (Arc::new(AtomicBool::new(false)), tele.clone(), app.clone(), rec.clone());
        let flag = stop.clone();
        let handle = thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                match src.read(10) {
                    Ok(Some(f)) => {
                        publish(&tele, &f.raw, None, f.buttons);
                        let mut r = rec.lock().unwrap();
                        if let (Some(k), Some(t0)) = (r.step, r.start) {
                            r.phases[k].push(Sample { t: t0.elapsed().as_secs_f32(), raw: f.raw });
                        }
                    }
                    Ok(None) => {}
                    Err(_) => {
                        let _ = app.emit("disconnected", ());
                        break;
                    }
                }
            }
            (src, None)
        });
        self.worker = Some(Worker { stop, handle });
    }
}

struct AppState {
    api: Mutex<HidApi>,
    pad: Mutex<Option<Pad>>,
    tele: Shared,
    rec: Rec,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Serialize)]
struct PadInfo {
    index: usize,
    model: String,
    name: String,
    connection: Option<&'static str>,
}

#[tauri::command]
fn list_pads(state: State<AppState>) -> Result<Vec<PadInfo>, String> {
    let mut api = state.api.lock().unwrap();
    api.refresh_devices().map_err(err)?;
    Ok(source::list(&api)
        .into_iter()
        .enumerate()
        .map(|(index, e)| PadInfo { index, model: format!("{:?}", e.model), connection: e.connection(), name: e.name })
        .collect())
}

#[derive(Serialize)]
struct Selected {
    model: String,
    sticks: [bool; 2],
    connection: Option<&'static str>,
    /// Calibration enregistrée pour cette manette, rechargée à l'ouverture.
    saved: Option<Calibration>,
}

/// Échantillons bruts des 3 étapes : on les réanalyse au chargement, ce qui profite des
/// améliorations futures de l'analyse sans recalibrer.
#[derive(Serialize, Deserialize)]
struct SavedProfile {
    saved_at: u64,
    rate: f32,
    rest: Vec<Sample>,
    flick: Vec<Sample>,
    rotate: Vec<Sample>,
}

fn profile_path(app: &AppHandle, key: &str) -> Result<std::path::PathBuf, String> {
    let safe: String = key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
    Ok(app.path().app_data_dir().map_err(err)?.join("profiles").join(format!("{safe}.json")))
}

/// Analyse les 3 étapes et installe le résultat sur la manette.
fn apply_calibration(pad: &mut Pad, rest: &[Sample], flick: &[Sample], rotate: &[Sample], rate: f32, saved_at: Option<u64>) -> Calibration {
    pad.rate = rate;
    let mut errors = [None, None];
    for s in 0..2 {
        pad.reports[s] = None;
        if pad.model.sticks()[s] {
            match analysis::analyze_phases(rest, flick, rotate, pad.model, s) {
                Ok(r) => pad.reports[s] = Some(r),
                Err(e) => errors[s] = Some(e),
            }
        }
    }
    Calibration { rate, sticks: [0, 1].map(|s| pad.reports[s].as_ref().map(StickSummary::from)), errors, saved_at }
}

#[tauri::command]
fn select_pad(index: usize, app: AppHandle, state: State<AppState>) -> Result<Selected, String> {
    let mut slot = state.pad.lock().unwrap();
    if let Some(p) = slot.as_mut() {
        p.stop();
    }
    *slot = None;
    let api = state.api.lock().unwrap();
    let entry = source::list(&api).into_iter().nth(index).ok_or("manette introuvable, actualise la liste")?;
    let model = entry.model;
    let src = entry.open(&api).map_err(err)?;
    state.tele.lock().unwrap().model = Some(model);
    let mut pad = Pad {
        model,
        profile_key: entry.profile_key(),
        entry,
        src: Some(src),
        worker: None,
        reports: [None, None],
        rate: 0.0,
        live: false,
    };
    // Calibration enregistrée : illisible ou incomplète = ignorée (il suffira de recalibrer).
    let saved = profile_path(&app, &pad.profile_key)
        .ok()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<SavedProfile>(&b).ok())
        .map(|s| apply_calibration(&mut pad, &s.rest, &s.flick, &s.rotate, s.rate, Some(s.saved_at)))
        .filter(|c| c.errors.iter().all(Option::is_none));
    if saved.is_none() {
        pad.reports = [None, None];
    }
    let connection = pad.entry.connection();
    state.rec.lock().unwrap().step = None;
    pad.start_preview(&app, &state.tele, &state.rec);
    *slot = Some(pad);
    Ok(Selected { model: format!("{model:?}"), sticks: model.sticks(), connection, saved })
}

/// Résumé d'un stick pour l'UI. Unités : fraction de la course (1 = butée nominale).
#[derive(Serialize)]
struct StickSummary {
    center: [f32; 2],
    noise: f32,
    creep: f32,
    hysteresis: f32,
    events: usize,
    directions: usize,
    /// Point de retour par direction de poussée (relatif au centre), None si non mesuré.
    returns: [Option<[f32; 2]>; 8],
    circularity_error: Option<f32>,
    /// Rayon max mesuré par secteur de 10° (relatif au centre).
    range: Option<Vec<f32>>,
    deadzone: f32,
    deadzone_compensated: f32,
}

impl From<&StickReport> for StickSummary {
    fn from(r: &StickReport) -> Self {
        Self {
            center: r.rest.center,
            noise: r.rest.sigma_white[0].max(r.rest.sigma_white[1]),
            creep: r.rest.creep_per_s[0].hypot(r.rest.creep_per_s[1]),
            hysteresis: r.hysteresis.magnitude,
            events: r.hysteresis.events,
            directions: r.hysteresis.sectors.iter().flatten().count(),
            returns: r.hysteresis.sectors.map(|s| s.map(|s| s.offset)),
            circularity_error: r.circularity.as_ref().map(|c| c.error_rms),
            range: r.circularity.as_ref().map(|c| c.r_max.to_vec()),
            deadzone: r.deadzone,
            deadzone_compensated: r.deadzone_compensated,
        }
    }
}

#[derive(Serialize)]
struct Calibration {
    rate: f32,
    sticks: [Option<StickSummary>; 2],
    errors: [Option<String>; 2],
    /// Date d'enregistrement (secondes Unix), None si pas enregistrée.
    saved_at: Option<u64>,
}

#[tauri::command]
fn calib_begin(state: State<AppState>) -> Result<(), String> {
    let slot = state.pad.lock().unwrap();
    let pad = slot.as_ref().ok_or("aucune manette sélectionnée")?;
    if pad.live {
        return Err("arrête la correction avant de calibrer".into());
    }
    state.rec.lock().unwrap().begin(0);
    Ok(())
}

#[tauri::command]
fn calib_progress(state: State<AppState>) -> Option<Progress> {
    let model = state.pad.lock().unwrap().as_ref()?.model;
    progress(&mut state.rec.lock().unwrap(), model)
}

#[tauri::command]
fn calib_cancel(state: State<AppState>) {
    state.rec.lock().unwrap().step = None;
}

/// Valide l'étape en cours. Après la dernière, analyse et renvoie le résultat.
#[tauri::command]
fn calib_next(app: AppHandle, state: State<AppState>) -> Result<Option<Calibration>, String> {
    let mut slot = state.pad.lock().unwrap();
    let pad = slot.as_mut().ok_or("aucune manette sélectionnée")?;
    let mut rec = state.rec.lock().unwrap();
    let p = progress(&mut rec, pad.model).ok_or("aucune calibration en cours")?;
    if !p.can_next {
        return Err("étape pas encore terminée".into());
    }
    if p.step < 2 {
        rec.begin(p.step + 1);
        return Ok(None);
    }
    rec.step = None;
    let rest = rec.rest();
    let rate = capture::rate(&rest);
    let mut cal = apply_calibration(pad, &rest, &rec.phases[1], &rec.phases[2], rate, None);
    if cal.errors.iter().all(Option::is_none) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let profile = SavedProfile {
            saved_at: now,
            rate,
            rest,
            flick: rec.phases[1].clone(),
            rotate: rec.phases[2].clone(),
        };
        let saved = profile_path(&app, &pad.profile_key).and_then(|p| {
            std::fs::create_dir_all(p.parent().unwrap()).map_err(err)?;
            std::fs::write(&p, serde_json::to_vec(&profile).map_err(err)?).map_err(err)
        });
        match saved {
            Ok(()) => cal.saved_at = Some(now),
            Err(e) => {
                let _ = app.emit("warning", format!("Calibration non enregistrée ({e}) : il faudra recalibrer au prochain lancement."));
            }
        }
    }
    Ok(Some(cal))
}

#[tauri::command]
fn start_live(game_deadzone: f32, reactivity: String, app: AppHandle, state: State<AppState>) -> Result<(), String> {
    if !(0.0..0.5).contains(&game_deadzone) {
        return Err("deadzone du jeu hors bornes".into());
    }
    let reactivity = match reactivity.as_str() {
        "smooth" => Reactivity::Smooth,
        "fast" => Reactivity::Fast,
        _ => Reactivity::Normal,
    };
    let mut slot = state.pad.lock().unwrap();
    let pad = slot.as_mut().ok_or("aucune manette sélectionnée")?;
    if state.rec.lock().unwrap().step.is_some() {
        return Err("termine la calibration d'abord".into());
    }
    let model = pad.model;
    let mut filters = [None, None];
    for s in 0..2 {
        if model.sticks()[s] {
            let r = pad.reports[s].as_ref().ok_or("calibre la manette d'abord")?;
            let mut p = Params::from_profile(r, model, pad.rate);
            p.game_deadzone = game_deadzone;
            p.set_reactivity(reactivity);
            filters[s] = Some(StickFilter::new(model, s, r, p));
        }
    }
    pad.stop();
    let mut src = pad.src.take().ok_or("manette occupée")?;
    let (hide, restart) = hidhide::targets(&pad.entry);
    let (stop, tele, app2) = (Arc::new(AtomicBool::new(false)), state.tele.clone(), app.clone());
    let flag = stop.clone();
    let handle = thread::spawn(move || {
        // Le garde vit jusqu'à la fin du thread : Drop restaure HidHide, même sur erreur.
        let _hidden = if hide.is_empty() {
            let _ = app2.emit("warning", "Manette introuvable pour le masquage : le jeu risque de voir les deux manettes.");
            None
        } else {
            match hidhide::Hidden::hide(&hide, &restart) {
                Ok((g, warning)) => {
                    if let Some(w) = warning {
                        let _ = app2.emit("warning", w);
                    }
                    Some(g)
                }
                Err(e) => {
                    let _ = app2.emit(
                        "warning",
                        format!("HidHide indisponible ({e}) : le jeu verra les deux manettes. Lance l'application en administrateur."),
                    );
                    None
                }
            }
        };
        match pipeline::run(&mut src, filters, &flag, |raw, out, buttons| publish(&tele, raw, Some(*out), buttons)) {
            Ok(st) => (src, Some(st)),
            Err(e) => {
                let _ = app2.emit("live-error", e.to_string());
                (src, None)
            }
        }
    });
    pad.worker = Some(Worker { stop, handle });
    pad.live = true;
    Ok(())
}

// ───────────────────── Écriture de la calibration dans la manette ─────────────────────

#[derive(Serialize)]
struct FlashInfo {
    /// "sony" (calibration interne), "switch" (mémoire SPI) ou "none".
    kind: &'static str,
    /// Pourquoi l'écriture n'est pas possible, ou pas dans l'état actuel.
    reason: Option<String>,
    /// Switch : sauvegarde faite avant la dernière écriture (restaurable).
    backup: Option<String>,
}

fn safe_name(key: &str) -> String {
    key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

fn backups_dir(app: &AppHandle) -> Result<std::path::PathBuf, String> {
    Ok(app.path().app_data_dir().map_err(err)?.join("backups"))
}

const BEFORE_WRITE: &str = "-avant-ecriture.bin";

/// Sauvegarde faite juste avant la dernière écriture de cette manette.
fn latest_backup(app: &AppHandle, key: &str) -> Option<std::path::PathBuf> {
    let prefix = format!("{}-", safe_name(key));
    std::fs::read_dir(backups_dir(app).ok()?)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(&prefix) && n.ends_with(BEFORE_WRITE)))
        .max()
}

/// Copie horodatée de la mémoire de calibration. Aucune écriture si elle échoue.
fn save_backup(app: &AppHandle, key: &str, data: &[u8], suffix: &str) -> Result<std::path::PathBuf, String> {
    let dir = backups_dir(app)?;
    std::fs::create_dir_all(&dir).map_err(err)?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let path = dir.join(format!("{}-{now}{suffix}", safe_name(key)));
    std::fs::write(&path, data).map_err(|e| format!("sauvegarde impossible ({e}) : rien n'a été écrit dans la manette"))?;
    Ok(path)
}

fn sony_blocker(pad: &Pad) -> Option<&'static str> {
    if pad.entry.is_dualsense_edge() {
        Some("La DualSense Edge gère sa calibration par profils : non prise en charge.")
    } else if !pad.entry.is_usb() {
        Some("Branche la manette avec un câble USB pour écrire dans sa mémoire.")
    } else {
        None
    }
}

#[tauri::command]
fn flash_info(app: AppHandle, state: State<AppState>) -> Result<FlashInfo, String> {
    let slot = state.pad.lock().unwrap();
    let pad = slot.as_ref().ok_or("aucune manette sélectionnée")?;
    let (kind, reason) = match pad.model {
        Model::Ds4 | Model::DualSense => ("sony", sony_blocker(pad).map(String::from)),
        Model::SwitchPro | Model::JoyConL | Model::JoyConR => ("switch", None),
        Model::Xbox | Model::Generic => (
            "none",
            Some("Cette manette n'a pas de calibration modifiable : la correction fonctionne seulement sur PC, avec Drift-00.".into()),
        ),
    };
    let backup = latest_backup(&app, &pad.profile_key).and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
    Ok(FlashInfo { kind, reason, backup })
}

/// Arrête l'aperçu, prête la manette à `f`, puis relance l'aperçu, même en cas d'erreur.
fn with_hid<T>(app: &AppHandle, f: impl FnOnce(&HidDevice, &mut Pad) -> Result<T, String>) -> Result<T, String> {
    let state = app.state::<AppState>();
    let mut slot = state.pad.lock().unwrap();
    let pad = slot.as_mut().ok_or("aucune manette sélectionnée")?;
    if pad.live {
        return Err("arrête la correction avant d'écrire dans la manette".into());
    }
    if state.rec.lock().unwrap().step.is_some() {
        return Err("termine la calibration d'abord".into());
    }
    pad.stop();
    let src = pad.src.take().ok_or("manette occupée")?;
    let r = match src.hid() {
        Some(dev) => f(dev, pad),
        None => Err("écriture non prise en charge pour cette manette".into()),
    };
    pad.src = Some(src);
    pad.start_preview(app, &state.tele, &state.rec);
    r
}

/// Une étape de la calibration interne DS4 / DualSense, ou l'enregistrement final ("save").
#[tauri::command]
async fn flash_sony(step: String, app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        with_hid(&app, |dev, pad| {
            if let Some(why) = sony_blocker(pad) {
                return Err(why.into());
            }
            let step = match step.as_str() {
                "save" => return flash::sony_save(dev, pad.model).map_err(err),
                "center_begin" => SonyStep::CenterBegin,
                "center_sample" => SonyStep::CenterSample,
                "center_end" => SonyStep::CenterEnd,
                "range_begin" => SonyStep::RangeBegin,
                "range_end" => SonyStep::RangeEnd,
                _ => return Err("étape inconnue".into()),
            };
            flash::sony_step(dev, pad.model, step).map_err(err)?;
            if matches!(step, SonyStep::CenterEnd | SonyStep::RangeEnd) {
                // La manette envoie désormais des valeurs recalibrées : l'ancienne calibration PC ne vaut plus.
                pad.reports = [None, None];
                if let Ok(p) = profile_path(&app, &pad.profile_key) {
                    let _ = std::fs::remove_file(p);
                }
            }
            Ok(())
        })
    })
    .await
    .map_err(err)?
}

/// Écrit la calibration Drift-00 dans la mémoire d'une manette Switch. Renvoie le nom de la sauvegarde.
#[tauri::command]
async fn flash_switch_write(app: AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        with_hid(&app, |dev, pad| {
            let cals = [0, 1].map(|s| pad.reports[s].as_ref().map(|r| SwitchCal::from_report(r, pad.model)));
            if (0..2).any(|s| pad.model.sticks()[s] && cals[s].is_none()) {
                return Err("calibre d'abord la manette dans Drift-00".into());
            }
            let backup = flash::switch_backup(dev).map_err(err)?;
            let path = save_backup(&app, &pad.profile_key, &backup, BEFORE_WRITE)?;
            flash::switch_write(dev, cals).map_err(err)?;
            Ok(path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
        })
    })
    .await
    .map_err(err)?
}

/// "backup" : remet la mémoire telle qu'avant la dernière écriture. "factory" : calibration d'usine.
#[tauri::command]
async fn flash_switch_restore(kind: String, app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        with_hid(&app, |dev, pad| {
            let current = flash::switch_backup(dev).map_err(err)?;
            save_backup(&app, &pad.profile_key, &current, "-avant-restauration.bin")?;
            match kind.as_str() {
                "backup" => {
                    let p = latest_backup(&app, &pad.profile_key).ok_or("aucune sauvegarde pour cette manette")?;
                    let data = std::fs::read(p).map_err(err)?;
                    flash::switch_restore(dev, &data, pad.model).map_err(err)
                }
                "factory" => flash::switch_factory(dev, pad.model).map_err(err),
                _ => Err("restauration inconnue".into()),
            }
        })
    })
    .await
    .map_err(err)?
}

#[derive(Serialize)]
struct LiveStats {
    reports: u64,
    mean_us: f64,
    max_us: f64,
}

#[tauri::command]
fn stop_live(app: AppHandle, state: State<AppState>) -> Result<Option<LiveStats>, String> {
    let mut slot = state.pad.lock().unwrap();
    let pad = slot.as_mut().ok_or("aucune manette sélectionnée")?;
    let st = pad.stop();
    pad.live = false;
    pad.start_preview(&app, &state.tele, &state.rec);
    Ok(st.map(|s| LiveStats { reports: s.reports, mean_us: s.mean_us, max_us: s.max_us }))
}

#[derive(Serialize)]
struct DriverStatus {
    /// Correction en direct possible sur ce système (manette virtuelle) : Windows uniquement.
    live_supported: bool,
    vigem: bool,
    /// "missing" | "admin" | "ready"
    hidhide: &'static str,
    /// Relancer en administrateur n'a de sens qu'en build installé (en dev, le serveur Vite mourrait).
    can_relaunch: bool,
}

#[tauri::command]
fn driver_status() -> DriverStatus {
    DriverStatus {
        live_supported: cfg!(windows),
        vigem: pipeline::vigem_installed(),
        hidhide: match hidhide::access() {
            hidhide::Access::Missing => "missing",
            hidhide::Access::NeedsAdmin => "admin",
            hidhide::Access::Ready => "ready",
        },
        can_relaunch: !cfg!(debug_assertions),
    }
}

/// Lance l'installeur officiel embarqué (signé Nefarius), avec élévation UAC, et attend la fin.
/// Renvoie true si Windows demande un redémarrage.
#[tauri::command]
async fn install_driver(name: String, app: AppHandle) -> Result<bool, String> {
    let file = match name.as_str() {
        "vigem" => "ViGEmBus_setup.exe",
        "hidhide" => "HidHide_setup.exe",
        _ => return Err("pilote inconnu".into()),
    };
    let path = app.path().resource_dir().map_err(err)?.join("drivers").join(file);
    if !path.is_file() {
        return Err(format!("installeur introuvable : {}", path.display()));
    }
    let display_name = if name == "vigem" { "ViGEm Bus Driver" } else { "HidHide" };
    let quote = |p: &std::path::Path| p.display().to_string().replace('\'', "''");
    // Script lancé en administrateur (une seule demande UAC). On n'arrive ici que si le pilote manque :
    // une inscription Windows Installer orpheline ferait sinon une simple « reconfiguration » sans rien installer.
    let elevated = format!(
        "Get-ChildItem HKLM:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall, HKLM:\\Software\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall |\n\
         Get-ItemProperty | Where-Object {{ $_.DisplayName -eq '{display_name}' }} |\n\
         ForEach-Object {{ Start-Process msiexec.exe -ArgumentList '/x', $_.PSChildName, '/qn', '/norestart' -Wait }}\n\
         $p = Start-Process -FilePath '{}' -ArgumentList '/exenoui','/qn','/norestart' -Wait -PassThru\n\
         exit $p.ExitCode\n",
        quote(&path)
    );
    let ps1 = std::env::temp_dir().join("drift00-install-driver.ps1");
    std::fs::write(&ps1, format!("\u{feff}{elevated}")).map_err(err)?;
    let script = format!(
        "$p = Start-Process powershell.exe -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','\"{}\"' -Verb RunAs -Wait -PassThru; exit $p.ExitCode",
        quote(&ps1)
    );
    let status = tauri::async_runtime::spawn_blocking(move || {
        std::process::Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &script]).status()
    })
    .await
    .map_err(err)?
    .map_err(err)?;
    match status.code() {
        Some(0) => Ok(false),
        Some(3010) => Ok(true), // ERROR_SUCCESS_REBOOT_REQUIRED
        Some(1) => Err("installation annulée (autorisation administrateur refusée ?)".into()),
        c => Err(format!("l'installeur a échoué (code {c:?})")),
    }
}

/// Relance l'application avec les droits administrateur (nécessaires pour piloter HidHide).
#[tauri::command]
fn relaunch_admin(app: AppHandle) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(err)?;
    let script = format!("Start-Process -FilePath '{}' -Verb RunAs", exe.display().to_string().replace('\'', "''"));
    let ok = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .status()
        .map_err(err)?
        .success();
    if !ok {
        return Err("relance annulée".into());
    }
    app.exit(0);
    Ok(())
}

#[derive(Serialize, Clone)]
struct TeleEvent {
    raw: [[f32; 2]; 2],
    out: Option<[[f32; 2]; 2]>,
    buttons: u16,
}

fn main() {
    // Une session précédente tuée a pu laisser la manette masquée : on répare avant tout.
    if let Err(e) = hidhide::recover() {
        eprintln!("réparation HidHide impossible : {e}");
    }
    let api = HidApi::new().expect("initialisation HID impossible");
    let tele: Shared = Default::default();

    tauri::Builder::default()
        .manage(AppState { api: Mutex::new(api), pad: Mutex::new(None), tele: tele.clone(), rec: Default::default() })
        .setup(move |app| {
            let handle = app.handle().clone();
            thread::spawn(move || {
                let mut last = u64::MAX;
                loop {
                    thread::sleep(Duration::from_millis(16));
                    let (model, raw, out, buttons, seq) = {
                        let t = tele.lock().unwrap();
                        (t.model, t.raw, t.out, t.buttons, t.seq)
                    };
                    if let (Some(m), true) = (model, seq != last) {
                        last = seq;
                        let _ = handle.emit("telemetry", TeleEvent { raw: [0, 1].map(|s| m.normalize(raw, s)), out, buttons });
                    }
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![list_pads, select_pad, calib_begin, calib_progress, calib_next, calib_cancel, start_live, stop_live, driver_status, install_driver, relaunch_admin, flash_info, flash_sony, flash_switch_write, flash_switch_restore])
        .build(tauri::generate_context!())
        .expect("démarrage Tauri")
        .run(|app, ev| {
            if let RunEvent::Exit = ev {
                // Rend la manette physique visible et débranche la virtuelle avant de quitter.
                if let Some(p) = app.state::<AppState>().pad.lock().unwrap().as_mut() {
                    p.stop();
                }
            }
        });
}
