//! Pipeline d'inférence par report (docs/ARCHITECTURE.md §2.3) :
//! recentrage → compensation d'hystérésis → filtre 1€ → deadzone radiale + circularité → anti-deadzone.
//! Aucune allocation, ~50 flops par appel.

use crate::analysis::{sector, StickReport, R_HI, R_LO};
use crate::device::Model;
use std::f32::consts::TAU;

#[derive(Debug, Clone, Copy)]
pub struct Params {
    /// Coupure minimale du 1€ (Hz) : lissage quand le stick bouge peu.
    pub min_cutoff: f32,
    /// Gain de vitesse du 1€ (Hz par unité/s) : plus haut = moins de retard en mouvement.
    pub beta: f32,
    /// Coupure du filtre de la dérivée (Hz).
    pub d_cutoff: f32,
    /// Rayon à partir duquel la compensation d'hystérésis est nulle.
    pub hyst_radius: f32,
    /// Deadzone interne du jeu à neutraliser (0 = désactivé).
    pub game_deadzone: f32,
}

impl Params {
    /// `rate_hz` = cadence réelle des reports. `min_cutoff` est choisi pour que le bruit blanc
    /// résiduel au repos soit ≤ max(σ_w/4, LSB/2).
    pub fn from_profile(r: &StickReport, model: Model, rate_hz: f32) -> Self {
        let lsb = 1.0 / model.nominal().1;
        let sw = r.rest.sigma_white[0].max(r.rest.sigma_white[1]);
        // Passe-bas d'ordre 1 sur bruit blanc : σ_out² / σ² = α / (2 − α) = g.
        let g = if sw > 0.0 { ((sw / 4.0).max(lsb / 2.0) / sw).powi(2) } else { 1.0 };
        let a = (2.0 * g / (1.0 + g)).min(0.9);
        Self {
            min_cutoff: a / (1.0 - a) * rate_hz / TAU,
            beta: 10.0,
            d_cutoff: 1.0,
            hyst_radius: 0.3,
            game_deadzone: 0.0,
        }
    }
}

pub struct StickFilter {
    pub params: Params,
    model: Model,
    stick: usize,
    center: [f32; 2],
    hyst: [Option<[f32; 2]>; 8],
    r_max: [f32; 36],
    dz_comp: f32,
    dz_full: f32,
    // état
    armed: Option<f32>,
    latched: Option<usize>,
    last_t: Option<f64>,
    x: [f32; 2],
    dx: [f32; 2],
}

impl StickFilter {
    pub fn new(model: Model, stick: usize, r: &StickReport, params: Params) -> Self {
        let r_max = match &r.circularity {
            Some(c) => {
                let covered: Vec<f32> = c.r_max.iter().copied().filter(|&v| v > 0.0).collect();
                let mean = covered.iter().sum::<f32>() / covered.len() as f32;
                c.r_max.map(|v| if v > 0.0 { v } else { mean })
            }
            None => [1.0; 36],
        };
        Self {
            params,
            model,
            stick,
            center: r.rest.center,
            hyst: r.hysteresis.sectors.map(|s| s.map(|s| s.offset)),
            r_max,
            dz_comp: r.deadzone_compensated,
            dz_full: r.deadzone,
            armed: None,
            latched: None,
            last_t: None,
            x: [0.0; 2],
            dx: [0.0; 2],
        }
    }

    /// Un report → position corrigée dans le disque unité, Y vers le haut. `t` en secondes (f64 : une session de plusieurs heures garde une précision µs).
    pub fn process(&mut self, t: f64, raw: [u16; 4]) -> [f32; 2] {
        let p = self.model.normalize(raw, self.stick);
        let mut q = [p[0] - self.center[0], p[1] - self.center[1]];

        // Hystérésis : on verrouille la direction de poussée au moment du relâchement.
        let r = q[0].hypot(q[1]);
        if r >= R_HI {
            self.armed = Some(q[1].atan2(q[0]));
        } else if r < R_LO {
            if let Some(th) = self.armed.take() {
                self.latched = Some(sector(th, 8));
            }
        }
        if let Some(h) = self.latched.and_then(|k| self.hyst[k]) {
            // Pleine au point de retour mesuré, nulle à hyst_radius de celui-ci.
            let w = (1.0 - (q[0] - h[0]).hypot(q[1] - h[1]) / self.params.hyst_radius).max(0.0);
            q = [q[0] - h[0] * w, q[1] - h[1] * w];
        }

        // Filtre 1€ (coupure commune aux deux axes, pilotée par la vitesse 2D).
        match self.last_t.replace(t) {
            None => self.x = q,
            Some(t0) if t > t0 => {
                let dt = (t - t0) as f32;
                let ad = alpha(self.params.d_cutoff, dt);
                for a in 0..2 {
                    self.dx[a] += ad * ((q[a] - self.x[a]) / dt - self.dx[a]);
                }
                let ax = alpha(self.params.min_cutoff + self.params.beta * self.dx[0].hypot(self.dx[1]), dt);
                for a in 0..2 {
                    self.x[a] += ax * (q[a] - self.x[a]);
                }
            }
            Some(_) => {} // horodatage dupliqué : on garde l'état
        }

        // Deadzone : compensée sauf si le dernier relâchement vient d'un secteur jamais mesuré.
        let dz = match self.latched {
            Some(k) if self.hyst[k].is_none() => self.dz_full,
            _ => self.dz_comp,
        };
        let r = self.x[0].hypot(self.x[1]);
        if r <= dz {
            return [0.0; 2];
        }
        let th = self.x[1].atan2(self.x[0]);
        let edge = interp(&self.r_max, th).max(dz + 1e-3);
        let rho = ((r - dz) / (edge - dz)).min(1.0);
        let a = self.params.game_deadzone;
        let out = a + (1.0 - a) * rho;
        [out * th.cos(), out * th.sin()]
    }
}

fn alpha(fc: f32, dt: f32) -> f32 {
    1.0 / (1.0 + 1.0 / (TAU * fc * dt))
}

/// Rayon max interpolé ; le secteur k est centré sur k·10°.
fn interp(r: &[f32; 36], th: f32) -> f32 {
    let s = th.rem_euclid(TAU) / (TAU / 36.0);
    let k = s.floor() as usize % 36;
    let f = s - s.floor();
    r[k] * (1.0 - f) + r[(k + 1) % 36] * f
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{analyze, tests::synthetic};

    const CENTER: [f32; 2] = [0.05, -0.02]; // celui de `synthetic()`
    const DT: f32 = 0.008;

    fn filter() -> StickFilter {
        let rep = analyze(&synthetic(), Model::SwitchPro, 0).unwrap();
        StickFilter::new(Model::SwitchPro, 0, &rep, Params::from_profile(&rep, Model::SwitchPro, 125.0))
    }

    /// Simule `secs` secondes à 125 Hz autour de CENTER + q, bruit ±`noise`.
    fn feed(f: &mut StickFilter, t: &mut f64, q: [f32; 2], secs: f32, noise: f32, seed: &mut u32) -> Vec<[f32; 2]> {
        let raw = |v: f32| (2048.0 + v * 1500.0).round() as u16;
        let mut out = Vec::new();
        for _ in 0..(secs / DT) as usize {
            let mut rnd = || {
                *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                ((*seed >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0) * noise
            };
            let p = [CENTER[0] + q[0] + rnd(), CENTER[1] + q[1] + rnd()];
            out.push(f.process(*t, [raw(p[0]), raw(p[1]), 2048, 2048]));
            *t += DT as f64;
        }
        out
    }

    #[test]
    fn rest_is_silent() {
        let (mut f, mut t, mut s) = (filter(), 0.0, 7);
        assert!(feed(&mut f, &mut t, [0.0; 2], 2.0, 0.002, &mut s).iter().all(|o| *o == [0.0; 2]));
    }

    #[test]
    fn hysteresis_compensated_where_naive_deadzone_leaks() {
        let run = |f: &mut StickFilter| {
            let (mut t, mut s) = (0.0, 7);
            feed(f, &mut t, [0.0; 2], 0.2, 0.002, &mut s);
            feed(f, &mut t, [0.0, 0.95], 0.1, 0.0, &mut s); // poussée vers le haut (secteur 2)
            *feed(f, &mut t, [0.0, 0.04], 0.5, 0.002, &mut s).last().unwrap() // revient décalé de h
        };
        assert_eq!(run(&mut filter()), [0.0; 2]);

        let mut naive = filter();
        naive.hyst = [None; 8];
        naive.dz_full = naive.dz_comp;
        assert!(run(&mut naive)[1] > 0.0, "sans compensation, le stick dérive vers le haut");
    }

    #[test]
    fn full_deflection_reaches_one() {
        let (mut f, mut t, mut s) = (filter(), 0.0, 7);
        let th: f32 = 0.5;
        let o = *feed(&mut f, &mut t, [0.95 * th.cos(), 0.95 * th.sin()], 0.5, 0.0, &mut s).last().unwrap();
        assert!(o[0].hypot(o[1]) > 0.98, "{o:?}");
    }

    #[test]
    fn anti_deadzone_jumps_past_game_deadzone() {
        let mut f = filter();
        f.params.game_deadzone = 0.2;
        let (mut t, mut s) = (0.0, 7);
        let q = [f.dz_comp + 0.01, 0.0];
        let o = *feed(&mut f, &mut t, q, 1.0, 0.0, &mut s).last().unwrap();
        assert!(o[0] >= 0.2 && o[0] < 0.25, "{o:?}");
    }

    #[test]
    fn jitter_reduced_while_holding() {
        let (mut f, mut t, mut s) = (filter(), 0.0, 7);
        let out = feed(&mut f, &mut t, [0.5, 0.0], 2.0, 0.002, &mut s);
        let tail: Vec<f32> = out[out.len() / 2..].iter().map(|o| o[0]).collect();
        let m = tail.iter().sum::<f32>() / tail.len() as f32;
        let sd = (tail.iter().map(|v| (v - m).powi(2)).sum::<f32>() / tail.len() as f32).sqrt();
        let input_sd = 0.002 / 3f32.sqrt(); // uniforme ±0,002
        assert!(sd < input_sd / 2.0, "sd sortie {sd} vs entrée {input_sd}");
    }

    #[test]
    fn tick_cost_under_budget() {
        let mut f = filter();
        let n = 200_000;
        let t0 = std::time::Instant::now();
        for i in 0..n {
            let v = 2048 + (i % 600) as u16;
            std::hint::black_box(f.process(i as f64 * 0.001, [v, 4096 - v, 2048, 2048]));
        }
        let per_tick = t0.elapsed() / n;
        println!("coût par tick : {per_tick:?}");
        assert!(per_tick.as_micros() < 100, "{per_tick:?}"); // budget du cahier des charges : 0,1 ms
    }
}
