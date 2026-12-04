//! Banc d'essai : un stick usé simulé (proche d'une DualShock 4 réelle mesurée), calibré par le
//! protocole en 3 étapes, puis joué sur un scénario de jeu. Mesure ce que le joueur ressent :
//! fuite au repos (drift résiduel), retard en visée, jitter, atteinte de la butée.
//! `cargo test -p drift-core --release bench -- --nocapture` affiche les mesures.

use crate::analysis::analyze_phases;
use crate::capture::Sample;
use crate::device::Model;
use crate::filter::{Params, Reactivity, StickFilter};
use std::f32::consts::{PI, TAU};

const RATE: f32 = 250.0;
const DT: f32 = 1.0 / RATE;

struct Rng(u32);
impl Rng {
    /// Uniforme dans [-1, 1].
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(1664525).wrapping_add(1013904223);
        (self.0 >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
    }
}

/// Stick physique usé. `intent` = position voulue par le joueur dans le disque unité.
struct WornStick {
    /// 1 = usure comparable à la DualShock 4 mesurée ; plus haut = plus usé.
    wear: f32,
    center: [f32; 2],
    /// Dérive lente (unités/s), ex. échauffement du potentiomètre.
    creep: [f32; 2],
    last_push: Option<f32>,
    pushing: bool,
    /// Amplitude d'hystérésis tirée à chaque poussée : un vrai stick ne revient jamais deux fois au même point.
    spread: f32,
    rng: Rng,
}

impl WornStick {
    fn new(seed: u32, wear: f32) -> Self {
        Self {
            wear,
            center: [0.06 * wear, -0.05 * wear],
            creep: [0.0002, 0.0001], // ≈ 2,5 % sur deux minutes
            last_push: None,
            pushing: false,
            spread: 1.0,
            rng: Rng(seed),
        }
    }

    /// Retour au centre décalé vers la direction de poussée, d'amplitude variable selon l'angle.
    fn hysteresis(a: f32) -> [f32; 2] {
        let m = 0.07 * (1.0 + 0.3 * (2.0 * a + 0.5).sin());
        [m * a.cos(), m * a.sin()]
    }

    /// Course maximale selon l'angle (circularité imparfaite).
    fn edge(a: f32) -> f32 {
        0.93 + 0.05 * (3.0 * a).sin()
    }

    fn raw(&mut self, t: f32, intent: [f32; 2]) -> [u16; 4] {
        let r = intent[0].hypot(intent[1]);
        let a = intent[1].atan2(intent[0]);
        if r >= 0.6 {
            if !self.pushing {
                self.spread = 1.0 + 0.15 * self.rng.next();
            }
            self.last_push = Some(a);
        }
        self.pushing = r >= 0.6;
        let k = self.spread * self.wear;
        let h = self.last_push.map_or([0.0; 2], |a| Self::hysteresis(a).map(|v| v * k));
        let w = (1.0 - r / 0.3).max(0.0);
        let e = Self::edge(a);
        let p = [0, 1].map(|k| {
            self.center[k] + self.creep[k] * self.wear * t + intent[k] * e + h[k] * w + 0.006 * self.wear * self.rng.next()
        });
        // DualShock 4 : 8 bits, Y vers le bas.
        let q = |v: f32| (127.5 + v * 127.5).round().clamp(0.0, 255.0) as u16;
        [q(p[0]), q(-p[1]), 128, 128]
    }
}

fn polar(r: f32, a: f32) -> [f32; 2] {
    [r * a.cos(), r * a.sin()]
}

/// Protocole de l'interface : repos, relâchements dans 8 directions, cercles.
fn calibrate(stick: &mut WornStick, params: impl Fn(&mut Params)) -> (StickFilter, f32) {
    let (mut rest, mut flick, mut rotate) = (vec![], vec![], vec![]);
    let mut t = 0.0;
    let mut push = |v: &mut Vec<Sample>, stick: &mut WornStick, t: &mut f32, intent: [f32; 2]| {
        v.push(Sample { t: *t, raw: stick.raw(*t, intent) });
        *t += DT;
    };
    while t < 3.0 {
        if t >= 0.5 {
            push(&mut rest, stick, &mut t, [0.0; 2]);
        } else {
            stick.raw(t, [0.0; 2]);
            t += DT;
        }
    }
    for k in 0..8 {
        let a = k as f32 * TAU / 8.0;
        let t0 = t;
        while t - t0 < 0.5 {
            let intent = if t - t0 < 0.12 { polar(1.0, a) } else { [0.0; 2] };
            push(&mut flick, stick, &mut t, intent);
        }
    }
    let t0 = t;
    while t - t0 < 3.0 {
        // On force contre le bord pendant la calibration (8 % plus loin qu'en jeu), comme observé
        // sur une vraie DualShock 4 : la sortie doit quand même atteindre 1 en jeu.
        let intent = polar(1.08, TAU * (t - t0));
        push(&mut rotate, stick, &mut t, intent);
    }
    let model = Model::Ds4;
    let report = analyze_phases(&rest, &flick, &rotate, model, 0).expect("calibration");
    let mut p = Params::from_profile(&report, model, RATE);
    params(&mut p);
    (StickFilter::new(model, 0, &report, p), t)
}

#[derive(Debug)]
pub struct Score {
    /// % des échantillons au repos (0,4 s après le relâchement) où la sortie n'est pas nulle.
    pub leak_pct: f32,
    /// Idem de 50 à 250 ms après le relâchement : tressautement pendant le retour au centre.
    pub leak_transient_pct: f32,
    /// Idem, sur la dernière minute (dérive lente accumulée).
    pub leak_late_pct: f32,
    /// Retard en visée lente (1 Hz) et rapide (3 Hz), en ms.
    pub lag_1hz_ms: f32,
    pub lag_3hz_ms: f32,
    /// Jitter de la sortie stick tenu immobile, en % de la course.
    pub jitter_pct: f32,
    /// Plus petite amplitude atteinte en butée (doit valoir 1).
    pub min_reach: f32,
    /// Erreur angulaire moyenne en butée, en degrés.
    pub angle_err_deg: f32,
}

pub fn run(seed: u32, wear: f32, params: impl Fn(&mut Params)) -> Score {
    let mut stick = WornStick::new(seed, wear);
    let (mut f, mut t) = calibrate(&mut stick, params);
    let mut rng = Rng(seed ^ 0xA5A5);
    let mut step = |f: &mut StickFilter, stick: &mut WornStick, t: &mut f32, intent: [f32; 2]| {
        let o = f.process(*t as f64, stick.raw(*t, intent));
        *t += DT;
        o
    };

    // Relâchements depuis des directions quelconques, puis repos : le stick doit rester à zéro.
    let (mut leak, mut rest_n, mut leak_late, mut late_n, mut tr, mut tr_n) = (0, 0, 0, 0, 0, 0);
    for i in 0..80 {
        let a = rng.next() * PI;
        let t0 = t;
        while t - t0 < 1.4 {
            let pushing = t - t0 < 0.15;
            let o = step(&mut f, &mut stick, &mut t, if pushing { polar(1.0, a) } else { [0.0; 2] });
            if t - t0 > 0.2 && t - t0 <= 0.4 {
                tr += (o != [0.0; 2]) as u32;
                tr_n += 1;
            }
            if t - t0 > 0.4 {
                let l = (o != [0.0; 2]) as u32;
                leak += l;
                rest_n += 1;
                if i >= 40 {
                    leak_late += l;
                    late_n += 1;
                }
            }
        }
    }

    // Tenu immobile à mi-course : jitter.
    let a = 0.5;
    let mut held = vec![];
    let t0 = t;
    while t - t0 < 3.0 {
        let o = step(&mut f, &mut stick, &mut t, polar(0.5, a));
        if t - t0 > 1.0 {
            held.push(o[0] * a.cos() + o[1] * a.sin());
        }
    }
    let m = held.iter().sum::<f32>() / held.len() as f32;
    let jitter = (held.iter().map(|v| (v - m).powi(2)).sum::<f32>() / held.len() as f32).sqrt();

    // Visée : oscillation radiale autour de 0,5 ; retard = déphasage du fondamental.
    let mut lag = |freq: f32, amp: f32| {
        let t0 = t;
        let (mut si, mut ci, mut so, mut co) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        while t - t0 < 1.0 + 4.0 / freq {
            let ph = TAU * freq * (t - t0);
            let r = 0.5 + amp * ph.sin();
            let o = step(&mut f, &mut stick, &mut t, polar(r, a));
            if t - t0 >= 1.0 {
                let out = o[0] * a.cos() + o[1] * a.sin();
                si += r * ph.sin();
                ci += r * ph.cos();
                so += out * ph.sin();
                co += out * ph.cos();
            }
        }
        let d = (ci.atan2(si) - co.atan2(so)).rem_euclid(TAU);
        let d = if d > PI { d - TAU } else { d };
        d / (TAU * freq) * 1000.0
    };
    let lag_1hz_ms = lag(1.0, 0.2);
    let lag_3hz_ms = lag(3.0, 0.15);

    // Butée dans des directions quelconques.
    let (mut min_reach, mut ang_err, mut n) = (f32::MAX, 0.0, 0);
    for _ in 0..24 {
        let a = rng.next() * PI;
        let t0 = t;
        let mut o = [0.0; 2];
        while t - t0 < 0.4 {
            o = step(&mut f, &mut stick, &mut t, polar(1.0, a));
        }
        min_reach = min_reach.min(o[0].hypot(o[1]));
        let d = (o[1].atan2(o[0]) - a).rem_euclid(TAU);
        ang_err += (if d > PI { TAU - d } else { d }).to_degrees();
        n += 1;
        let t0 = t;
        while t - t0 < 0.6 {
            step(&mut f, &mut stick, &mut t, [0.0; 2]);
        }
    }

    Score {
        leak_pct: 100.0 * leak as f32 / rest_n as f32,
        leak_transient_pct: 100.0 * tr as f32 / tr_n as f32,
        leak_late_pct: 100.0 * leak_late as f32 / late_n as f32,
        lag_1hz_ms,
        lag_3hz_ms,
        jitter_pct: 100.0 * jitter,
        min_reach,
        angle_err_deg: ang_err / n as f32,
    }
}

#[test]
#[ignore] // réglage : cargo test -p drift-core --release sweep -- --ignored --nocapture
fn sweep() {
    for beta in [10.0, 30.0, 60.0, 120.0] {
        for d_cutoff in [1.0, 3.0, 8.0] {
            for mc in [1.0, 2.0, 4.0] {
                let s = run(1, 1.0, |p| {
                    p.beta = beta;
                    p.d_cutoff = d_cutoff;
                    p.min_cutoff *= mc;
                });
                println!(
                    "beta {beta:5} dcut {d_cutoff:3} min×{mc} | lag {:5.2} / {:5.2} ms | jitter {:.3} % | fuite {:.1} / {:.1} %",
                    s.lag_1hz_ms, s.lag_3hz_ms, s.jitter_pct, s.leak_pct, s.leak_transient_pct
                );
            }
        }
    }
}

/// Seuils de non-régression. Mesures de référence (v0.1.1, avant l'ancrage) : fuite au repos
/// 23-33 %, tressautement 38-46 %, jitter 0,4 %, butée 0,95, erreur d'angle 1,3-1,4°.
#[test]
fn bench_worn_stick() {
    for wear in [1.0, 1.7] {
        for seed in [1, 7, 42, 99, 1234] {
            // (profil, retard max en ms, jitter max en % ; le jitter brut du stick simulé est 0,4 % × usure)
            for (r, max_lag, max_jitter) in
                [(Reactivity::Smooth, 8.0, 0.2), (Reactivity::Normal, 3.0, 0.25), (Reactivity::Fast, 2.0, 0.35)]
            {
                let s = run(seed, wear, |p| p.set_reactivity(r));
                println!("usure {wear} seed {seed:4} {r:?} : {s:?}");
                assert_eq!(s.leak_pct, 0.0, "dérive au repos : {s:?}");
                assert_eq!(s.leak_late_pct, 0.0, "dérive lente non suivie : {s:?}");
                assert!(s.leak_transient_pct < 1.0, "tressautement : {s:?}");
                assert!(s.lag_1hz_ms < max_lag && s.lag_3hz_ms < max_lag, "retard : {s:?}");
                assert!(s.jitter_pct < max_jitter * wear, "jitter : {s:?}");
                // Usure ×1,7 : la dérive lente cumulée (~8 %) atteint la limite suivie sans recalibrer.
                assert!(s.min_reach > if wear > 1.0 { 0.96 } else { 0.97 }, "butée : {s:?}");
                assert!(s.angle_err_deg < 1.0, "angle : {s:?}");
            }
        }
    }
}
