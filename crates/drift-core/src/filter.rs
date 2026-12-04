//! Pipeline de correction par report (docs/ARCHITECTURE.md §2.3) :
//! recentrage → ancrage au vrai point de repos → filtre 1€ → deadzone radiale + circularité → anti-deadzone.
//! Aucune allocation, quelques centaines de flops par appel.
//!
//! Point clé : après un relâchement, le point où revient un stick usé varie avec l'angle exact et
//! d'une fois sur l'autre. On le *prédit* (hystérésis mesurée, interpolée selon l'angle) le temps
//! que le stick s'immobilise, puis on le *mesure* (~40 ms) et on s'y ancre. L'écart entre prédiction
//! et mesure sert aussi à suivre la dérive lente du centre (échauffement, usure).

use crate::analysis::{StickReport, R_HI, R_LO};
use crate::device::Model;
use std::f32::consts::TAU;

/// Durée d'immobilité qui valide un point de repos (s).
const SETTLE_WIN: f64 = 0.04;
/// Historique pour la détection d'immobilité : couvre SETTLE_WIN jusqu'à 1000 Hz.
const RING: usize = 64;
/// Constante de temps du suivi du point de repos tant que le stick y reste (s).
const REST_TAU: f32 = 5.0;
/// Part de l'écart prédiction/mesure reportée sur le centre à chaque relâchement.
const CENTER_GAIN: f32 = 0.15;
/// Dérive du centre suivie au maximum (au-delà : recalibrer).
const CENTER_MAX: f32 = 0.08;
/// Marge sous le bord mesuré, pour atteindre 1 même sans forcer contre le bord.
const OUTER_MARGIN: f32 = 0.06;

#[derive(Debug, Clone, Copy)]
pub struct Params {
    /// Coupure minimale du 1€ (Hz) : lissage quand le stick bouge peu.
    pub min_cutoff: f32,
    /// Gain de vitesse du 1€ (Hz par unité/s) : plus haut = moins de retard en mouvement.
    pub beta: f32,
    /// Coupure du filtre de la dérivée (Hz).
    pub d_cutoff: f32,
    /// Rayon à partir duquel la compensation du point de repos est nulle.
    pub hyst_radius: f32,
    /// Deadzone interne du jeu à neutraliser (0 = désactivé).
    pub game_deadzone: f32,
}

/// Compromis lissage / réactivité, réglé sur le banc d'essai (bench.rs) pour un stick 8 bits à 250 Hz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reactivity {
    /// ~5 ms de retard en visée, jitter minimal.
    Smooth,
    /// ~2 ms de retard, jitter divisé par ~2,5.
    Normal,
    /// ~1 ms de retard, pour le jeu compétitif.
    Fast,
}

impl Params {
    pub fn set_reactivity(&mut self, r: Reactivity) {
        (self.beta, self.d_cutoff) = match r {
            Reactivity::Smooth => (10.0, 3.0),
            Reactivity::Normal => (60.0, 3.0),
            Reactivity::Fast => (120.0, 8.0),
        };
    }

    /// `rate_hz` = cadence réelle des reports. `min_cutoff` vise un bruit résiduel immobile ≈ σ_w/4
    /// (y compris sur les sticks 8 bits, où le bruit fait basculer le dernier bit : c'est du jitter visible).
    pub fn from_profile(r: &StickReport, _model: Model, rate_hz: f32) -> Self {
        // Passe-bas d'ordre 1 sur bruit blanc : σ_out² / σ² = α / (2 − α) = g = 1/16.
        let g: f32 = 1.0 / 16.0;
        let a = 2.0 * g / (1.0 + g);
        let _ = r;
        let mut p = Self {
            min_cutoff: a / (1.0 - a) * rate_hz / TAU,
            beta: 0.0,
            d_cutoff: 0.0,
            hyst_radius: 0.3,
            game_deadzone: 0.0,
        };
        p.set_reactivity(Reactivity::Normal);
        p
    }
}

pub struct StickFilter {
    pub params: Params,
    model: Model,
    stick: usize,
    center0: [f32; 2],
    center: [f32; 2],
    hyst: [Option<[f32; 2]>; 8],
    r_max: [f32; 36],
    /// Deadzone autour d'un point de repos mesuré : le bruit seul.
    dz_anchor: f32,
    /// Deadzone autour d'un point prédit entre deux directions mesurées.
    dz_comp: f32,
    /// Deadzone quand la prédiction est incertaine.
    dz_full: f32,
    /// Amplitude crête-à-crête maximale du bruit au repos.
    tol: f32,
    // état
    armed: Option<f32>,
    ever_armed: bool,
    /// Point de repos prédit après le dernier relâchement, et s'il s'appuie sur les deux directions voisines.
    pred: Option<([f32; 2], bool)>,
    /// Relâché, en attente d'immobilité.
    pending: bool,
    /// Point de repos mesuré (relatif au centre).
    anchor: Option<[f32; 2]>,
    ring: [([f32; 2], f64); RING],
    ring_len: usize,
    ring_pos: usize,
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
        let lsb = 1.0 / model.nominal().1;
        let sw = r.rest.sigma_white[0].max(r.rest.sigma_white[1]);
        Self {
            params,
            model,
            stick,
            center0: r.rest.center,
            center: r.rest.center,
            hyst: r.hysteresis.sectors.map(|s| s.map(|s| s.offset)),
            r_max,
            // Marge de 25 % : le pic de bruit vu en 2,5 s de calibration sous-estime celui d'une longue session.
            dz_anchor: 1.25 * r.rest.noise_radius + lsb,
            dz_comp: r.deadzone_compensated,
            dz_full: r.deadzone,
            tol: 4.0 * sw + 3.0 * lsb, // comme analysis.rs : un capteur 8 bits oscille entre 2-3 valeurs
            armed: None,
            ever_armed: false,
            pred: None,
            pending: false,
            anchor: None,
            ring: [([0.0; 2], 0.0); RING],
            ring_len: 0,
            ring_pos: 0,
            last_t: None,
            x: [0.0; 2],
            dx: [0.0; 2],
        }
    }

    /// Un report → position corrigée dans le disque unité, Y vers le haut.
    /// `t` en secondes (f64 : une session de plusieurs heures garde une précision µs).
    pub fn process(&mut self, t: f64, raw: [u16; 4]) -> [f32; 2] {
        let p = self.model.normalize(raw, self.stick);
        let q = [p[0] - self.center[0], p[1] - self.center[1]];
        let r = len(q);
        self.ring[self.ring_pos] = (q, t);
        self.ring_pos = (self.ring_pos + 1) % RING;
        self.ring_len = (self.ring_len + 1).min(RING);
        let dt = self.last_t.map_or(0.0, |t0| (t - t0).max(0.0) as f32);

        // Point de repos : prédit au relâchement, puis mesuré une fois le stick immobile.
        if r >= R_HI {
            self.armed = Some(q[1].atan2(q[0]));
            self.ever_armed = true;
            self.anchor = None;
            self.pending = false;
        } else if r < R_LO {
            if let Some(a) = self.armed.take() {
                self.pred = self.predict(a);
                self.pending = true;
            }
            let first_rest = !self.ever_armed && self.anchor.is_none();
            if self.pending || first_rest {
                if let Some(mut m) = self.stable_mean(t) {
                    if let (true, Some((h, _))) = (self.pending, self.pred) {
                        // Écart prédiction/mesure = dérive du centre (moyennée sur les relâchements).
                        let d = [(m[0] - h[0]) * CENTER_GAIN, (m[1] - h[1]) * CENTER_GAIN];
                        let moved = [self.center[0] + d[0] - self.center0[0], self.center[1] + d[1] - self.center0[1]];
                        if len(moved) <= CENTER_MAX {
                            self.center = [self.center[0] + d[0], self.center[1] + d[1]];
                            m = [m[0] - d[0], m[1] - d[1]];
                        }
                    }
                    if self.pending || len(m) < self.dz_comp {
                        self.anchor = Some(m);
                        self.pending = false;
                    }
                }
            }
        }
        // Tant que le stick reste sur son point de repos, on suit sa dérive lente.
        if let Some(a) = self.anchor.as_mut() {
            if len([q[0] - a[0], q[1] - a[1]]) < self.tol {
                let k = (dt / REST_TAU).min(1.0);
                *a = [a[0] + (q[0] - a[0]) * k, a[1] + (q[1] - a[1]) * k];
            }
        }

        let off = self.anchor.or(self.pred.map(|p| p.0));
        let mut q = q;
        if let Some(h) = off {
            // Pleine sur le point de repos, nulle à hyst_radius de celui-ci.
            let w = (1.0 - len([q[0] - h[0], q[1] - h[1]]) / self.params.hyst_radius).max(0.0);
            q = [q[0] - h[0] * w, q[1] - h[1] * w];
        }

        // Filtre 1€ (coupure commune aux deux axes, pilotée par la vitesse 2D).
        match self.last_t.replace(t) {
            None => self.x = q,
            Some(_) if dt > 0.0 => {
                let ad = alpha(self.params.d_cutoff, dt);
                for a in 0..2 {
                    self.dx[a] += ad * ((q[a] - self.x[a]) / dt - self.dx[a]);
                }
                let ax = alpha(self.params.min_cutoff + self.params.beta * len(self.dx), dt);
                for a in 0..2 {
                    self.x[a] += ax * (q[a] - self.x[a]);
                }
            }
            Some(_) => {} // horodatage dupliqué : on garde l'état
        }

        let dz = match (self.anchor, self.pred) {
            (Some(_), _) => self.dz_anchor,
            (None, Some((_, true))) => self.dz_comp,
            (None, Some((_, false))) => self.dz_full,
            (None, None) if self.ever_armed => self.dz_full,
            (None, None) => self.dz_comp,
        };
        let r = len(self.x);
        if r <= dz {
            return [0.0; 2];
        }
        let th = self.x[1].atan2(self.x[0]);
        let edge = (interp(&self.r_max, th) * (1.0 - OUTER_MARGIN)).max(dz + 1e-3);
        // Un axe à la butée du capteur (0 ou pleine échelle) = stick physiquement au bord. Sans ça, un centre
        // décalé ou qui dérive fait saturer le capteur avant le bord mesuré et la sortie plafonne sous 1.
        let full = (2.0 * self.model.nominal().0).floor() as u16;
        let railed = (0..2).any(|k| matches!(raw[2 * self.stick + k], v if v == 0 || v >= full));
        let rho = if railed && r > 0.5 { 1.0 } else { ((r - dz) / (edge - dz)).min(1.0) };
        let a = self.params.game_deadzone;
        let out = a + (1.0 - a) * rho;
        [out * th.cos(), out * th.sin()]
    }

    /// Point de retour attendu après une poussée d'angle `a`, interpolé entre les directions mesurées.
    /// Le booléen indique si les deux directions voisines ont été mesurées.
    fn predict(&self, a: f32) -> Option<([f32; 2], bool)> {
        let s = a.rem_euclid(TAU) / (TAU / 8.0);
        let k0 = s.floor() as usize % 8;
        let f = s - s.floor();
        let left = (0..8).find_map(|i| self.hyst[(k0 + 8 - i) % 8].map(|v| (v, f + i as f32, i)))?;
        let right = (0..8).find_map(|i| self.hyst[(k0 + 1 + i) % 8].map(|v| (v, 1.0 - f + i as f32, i)))?;
        let (wl, wr) = (right.1, left.1); // le plus proche pèse le plus
        let v = [0, 1].map(|k| (left.0[k] * wl + right.0[k] * wr) / (wl + wr));
        Some((v, left.2 == 0 && right.2 == 0))
    }

    /// Moyenne des SETTLE_WIN dernières secondes si le stick y est resté immobile (au bruit près).
    fn stable_mean(&self, t: f64) -> Option<[f32; 2]> {
        let (mut lo, mut hi, mut sum, mut n, mut oldest) = ([f32::MAX; 2], [f32::MIN; 2], [0.0f32; 2], 0, t);
        for i in 0..self.ring_len {
            let (q, ti) = self.ring[(self.ring_pos + RING - 1 - i) % RING];
            if t - ti > SETTLE_WIN {
                break;
            }
            for k in 0..2 {
                lo[k] = lo[k].min(q[k]);
                hi[k] = hi[k].max(q[k]);
                sum[k] += q[k];
            }
            n += 1;
            oldest = ti;
        }
        let covered = t - oldest >= SETTLE_WIN * 0.75 && n >= 3;
        (covered && hi[0] - lo[0] < self.tol && hi[1] - lo[1] < self.tol).then(|| sum.map(|v| v / n as f32))
    }
}

fn len(p: [f32; 2]) -> f32 {
    p[0].hypot(p[1])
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
    fn release_point_is_anchored() {
        let (mut f, mut t, mut s) = (filter(), 0.0, 7);
        feed(&mut f, &mut t, [0.0; 2], 0.2, 0.002, &mut s);
        feed(&mut f, &mut t, [0.0, 0.95], 0.1, 0.0, &mut s); // poussée vers le haut
        // Revient décalé, et plus loin que l'hystérésis mesurée : seul l'ancrage rattrape ça.
        let out = feed(&mut f, &mut t, [0.03, 0.07], 0.5, 0.002, &mut s);
        assert!(out[out.len() / 2..].iter().all(|o| *o == [0.0; 2]));
        // Une vraie petite poussée depuis ce point de repos est bien transmise.
        let o = *feed(&mut f, &mut t, [0.03, 0.17], 0.3, 0.0, &mut s).last().unwrap();
        assert!(o[1] > 0.05, "{o:?}");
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
