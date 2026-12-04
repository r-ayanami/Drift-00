import { useEffect, useRef, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

type Vec2 = [number, number];
type PadInfo = { index: number; model: string; name: string };
type Selected = { model: string; sticks: [boolean, boolean]; saved: Calibration | null };
type Summary = {
  center: Vec2;
  noise: number;
  creep: number;
  hysteresis: number;
  events: number;
  directions: number;
  returns: (Vec2 | null)[];
  circularity_error: number | null;
  range: number[] | null;
  deadzone: number;
  deadzone_compensated: number;
};
type Calibration = { rate: number; sticks: (Summary | null)[]; errors: (string | null)[]; saved_at: number | null };
type Reactivity = "smooth" | "normal" | "fast";
const REACTIVITY: { value: Reactivity; label: string; hint: string }[] = [
  { value: "smooth", label: "Douce", hint: "Lissage maximal, ~5 ms de retard" },
  { value: "normal", label: "Normale", hint: "Recommandé, ~2 ms de retard" },
  { value: "fast", label: "Vive", hint: "Jeu compétitif, ~1 ms de retard" },
];

/** Réglage mémorisé entre deux lancements. */
function useStored<T>(key: string, initial: T): [T, (v: T) => void] {
  const [v, setV] = useState<T>(() => {
    try {
      const s = localStorage.getItem(key);
      return s === null ? initial : (JSON.parse(s) as T);
    } catch {
      return initial;
    }
  });
  return [v, (nv: T) => {
    setV(nv);
    localStorage.setItem(key, JSON.stringify(nv));
  }];
}

type ThemePref = "system" | "light" | "dark";
const THEMES: { value: ThemePref; label: string }[] = [
  { value: "system", label: "Auto" },
  { value: "light", label: "Clair" },
  { value: "dark", label: "Sombre" },
];

/** Thème choisi (Auto = celui de Windows), appliqué à la page et à la barre de titre. */
function ThemeToggle() {
  const [pref, setPref] = useStored<ThemePref>("theme", "system");
  useEffect(() => {
    const mq = matchMedia("(prefers-color-scheme: dark)");
    const apply = () => {
      document.documentElement.dataset.theme = pref === "dark" || (pref === "system" && mq.matches) ? "dark" : "light";
    };
    apply();
    mq.addEventListener("change", apply);
    try {
      getCurrentWindow().setTheme(pref === "system" ? null : pref).catch(() => {});
    } catch {
      // hors de Tauri (aperçu navigateur) : pas de barre de titre à régler
    }
    return () => mq.removeEventListener("change", apply);
  }, [pref]);
  return (
    <div className="seg compact" role="radiogroup" aria-label="Thème">
      {THEMES.map((t) => (
        <button key={t.value} role="radio" aria-checked={pref === t.value} className={pref === t.value ? "on" : ""} onClick={() => setPref(t.value)}>
          {t.label}
        </button>
      ))}
    </div>
  );
}

const savedDate = (secs: number) =>
  new Date(secs * 1000).toLocaleDateString("fr-FR", { day: "numeric", month: "long", hour: "2-digit", minute: "2-digit" });
type Tele = { raw: Vec2[]; out: Vec2[] | null; buttons: number };
type Progress = {
  step: number;
  progress: number;
  can_next: boolean;
  restarted: boolean;
  dirs: (boolean[] | null)[];
  ring: (boolean[] | null)[];
};
const FIRST_STEP: Progress = { step: 0, progress: 0, can_next: false, restarted: false, dirs: [null, null], ring: [null, null] };
type LiveStats = { reports: number; mean_us: number; max_us: number };
type Drivers = { vigem: boolean; hidhide: "missing" | "admin" | "ready"; can_relaunch: boolean };
type Hint = { key: string; pad?: string; label: string; on: () => void; disabled?: boolean };

const MODEL_LABEL: Record<string, string> = {
  Ds4: "DualShock 4",
  DualSense: "DualSense",
  SwitchPro: "Pro Controller",
  JoyConL: "Joy-Con (gauche)",
  JoyConR: "Joy-Con (droit)",
  Xbox: "Manette Xbox",
  Generic: "Manette",
};
const STEPS = [
  { short: "Repos", title: "Ne touche à rien", text: "Pose la manette et lâche les sticks : mesure du centre et du bruit." },
  {
    short: "Relâchements",
    title: "Pousse jusqu'au bord, puis lâche le stick",
    text: "Amène le stick contre le bord, puis retire ton pouce : il doit revenir seul au centre. Recommence vers le haut, le bas, les côtés et les diagonales.",
  },
  {
    short: "Cercles",
    title: "Fais des cercles le long du bord",
    text: "Tourne le stick contre le bord, sans forcer, comme en jeu, jusqu'à remplir tout le tour.",
  },
];

/** Boutons de la manette pour Valider / Retour / Correction, aux places habituelles de chaque marque.
 *  Masques XInput positionnels : bas = A (0x1000), droite = B (0x2000), haut = Y (0x8000). */
type PadKeys = { ok: number; back: number; alt: number; glyph: [string, string, string] };
const SONY: PadKeys = { ok: 0x1000, back: 0x2000, alt: 0x8000, glyph: ["✕", "○", "△"] };
const NINTENDO: PadKeys = { ok: 0x2000, back: 0x1000, alt: 0x8000, glyph: ["A", "B", "X"] };
const PAD_KEYS: Record<string, PadKeys> = {
  Ds4: SONY,
  DualSense: SONY,
  SwitchPro: NINTENDO,
  JoyConR: NINTENDO,
  // Joy-Con gauche seul : flèches droite / bas / haut aux places de A / B / X.
  JoyConL: { ok: 0x0008, back: 0x0002, alt: 0x0001, glyph: ["→", "↓", "↑"] },
  Xbox: { ok: 0x1000, back: 0x2000, alt: 0x8000, glyph: ["A", "B", "Y"] },
  Generic: { ok: 0x1000, back: 0x2000, alt: 0x8000, glyph: ["A", "B", "Y"] },
};

const pct = (v: number) => `${(v * 100).toFixed(1)} %`;

function useEvent<T>(name: string, fn: (payload: T) => void) {
  const ref = useRef(fn);
  ref.current = fn;
  useEffect(() => {
    const un = listen<T>(name, (e) => ref.current(e.payload));
    return () => void un.then((f) => f());
  }, [name]);
}

function useKeys(map: Record<string, (() => void) | undefined>) {
  const ref = useRef(map);
  ref.current = map;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const fn = ref.current[e.key];
      if (fn && !(e.target instanceof HTMLInputElement)) {
        e.preventDefault();
        fn();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
}

export default function App() {
  const [pad, setPad] = useState<Selected | null>(null);
  const [drivers, setDrivers] = useState<Drivers | null>(null);
  const refreshDrivers = () => invoke<Drivers>("driver_status").then(setDrivers, () => {});
  useEffect(() => void refreshDrivers(), []);
  const panel = drivers && <DriverPanel d={drivers} refresh={refreshDrivers} />;
  const [notice, setNotice] = useState<string | null>(null);
  useEvent("disconnected", () => {
    setPad(null);
    setNotice("La manette a été déconnectée.");
  });

  const pick = async (index: number) => {
    try {
      setPad(await invoke<Selected>("select_pad", { index }));
      setNotice(null);
    } catch (e) {
      setNotice(String(e));
    }
  };

  return (
    <>
      <Backdrop />
      {pad ? (
        <PadScreen pad={pad} onBack={() => setPad(null)} drivers={drivers} panel={panel} />
      ) : (
        <PadList onPick={pick} notice={notice} panel={panel} />
      )}
    </>
  );
}

/** Fond monochrome : formes lumineuses floues (sombre) ou trame de points (clair), plus un grain de film. */
function Backdrop() {
  return (
    <div className="backdrop" aria-hidden>
      <div className="halftone" />
      <svg className="liquid" viewBox="0 0 1200 800" preserveAspectRatio="xMidYMid slice">
        <defs>
          <filter id="soft" x="-50%" y="-50%" width="200%" height="200%">
            <feGaussianBlur stdDeviation="42" />
          </filter>
          <filter id="softer" x="-50%" y="-50%" width="200%" height="200%">
            <feGaussianBlur stdDeviation="14" />
          </filter>
        </defs>
        <g fill="none" strokeLinecap="round">
          <path filter="url(#soft)" className="l1" strokeWidth="170" d="M720 -80 C 640 140, 980 230, 1260 110" />
          <path filter="url(#soft)" className="l2" strokeWidth="120" d="M500 880 C 560 600, 760 560, 820 360 C 870 190, 1030 270, 1280 320" />
          <path filter="url(#softer)" className="l3" strokeWidth="40" d="M790 700 C 850 620, 960 610, 1020 650" />
        </g>
      </svg>
      <div className="grain" />
    </div>
  );
}

function Screen(props: { title: string; subtitle?: string; status?: ReactNode; notice?: string | null; hints: Hint[]; children: ReactNode }) {
  return (
    <div className="screen">
      <header>
        <div>
          <h1>{props.title}</h1>
          {props.subtitle && <p className="subtitle">{props.subtitle}</p>}
        </div>
        <div className="header-tools">
          {props.status}
          <ThemeToggle />
        </div>
      </header>
      {props.notice && <div className="notice">{props.notice}</div>}
      <main>{props.children}</main>
      <footer>
        {props.hints.map((h) => (
          <button key={h.key} className="hint" onClick={h.on} disabled={h.disabled} title={`Clavier : ${h.key}`}>
            {h.pad ? <span className="glyph">{h.pad}</span> : <kbd>{h.key}</kbd>}
            {h.label}
          </button>
        ))}
      </footer>
    </div>
  );
}

function DriverPanel({ d, refresh }: { d: Drivers; refresh: () => void }) {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [reboot, setReboot] = useState(false);
  if (d.vigem && d.hidhide === "ready" && !error && !reboot) return null;

  const install = async (name: "vigem" | "hidhide") => {
    setBusy(name);
    setError(null);
    try {
      const needsReboot = await invoke<boolean>("install_driver", { name });
      if (needsReboot || name === "hidhide") setReboot(true); // HidHide n'est actif qu'après redémarrage
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
      refresh();
    }
  };
  const button = (name: "vigem" | "hidhide") => (
    <button className="action" onClick={() => install(name)} disabled={!!busy}>
      {busy === name ? "Installation…" : "Installer"}
    </button>
  );

  return (
    <section className="drivers">
      <h3>Préparation</h3>
      <DriverRow
        ok={d.vigem}
        label="Manette virtuelle (ViGEmBus)"
        desc={d.vigem ? "Installée." : "Indispensable pour envoyer le signal corrigé au jeu."}
        action={!d.vigem && button("vigem")}
      />
      <DriverRow
        ok={d.hidhide === "ready"}
        label="Masquage de la manette physique (HidHide)"
        desc={
          d.hidhide === "ready"
            ? "Prêt."
            : d.hidhide === "admin"
              ? "Installé, mais l'application doit tourner en administrateur."
              : "Évite que le jeu voie deux manettes en même temps."
        }
        action={
          d.hidhide === "missing" ? (
            button("hidhide")
          ) : d.hidhide === "admin" ? (
            d.can_relaunch ? (
              <button className="action" onClick={() => invoke("relaunch_admin").catch((e) => setError(String(e)))}>
                Relancer en administrateur
              </button>
            ) : (
              <span className="muted small">Mode dev : relance « npx tauri dev » dans un terminal administrateur</span>
            )
          ) : null
        }
      />
      {reboot && <p className="drivers-note">Installation terminée : redémarre le PC pour l'activer complètement.</p>}
      {error && <p className="drivers-note bad">{error}</p>}
    </section>
  );
}

function DriverRow({ ok, label, desc, action }: { ok: boolean; label: string; desc: string; action: ReactNode }) {
  return (
    <div className="driver-row">
      <span className={`driver-state ${ok ? "ok" : ""}`}>{ok ? "✓" : "!"}</span>
      <div>
        <strong>{label}</strong>
        <p>{desc}</p>
      </div>
      {action}
    </div>
  );
}

function PadList({ onPick, notice, panel }: { onPick: (i: number) => void; notice: string | null; panel: ReactNode }) {
  const [pads, setPads] = useState<PadInfo[] | null>(null);
  const refresh = () => invoke<PadInfo[]>("list_pads").then(setPads, () => setPads([]));
  useEffect(() => {
    refresh();
    const id = setInterval(refresh, 2000);
    return () => clearInterval(id);
  }, []);
  useKeys({ F5: refresh });

  return (
    <Screen
      title="Manettes"
      subtitle="Choisis la manette à analyser"
      notice={notice}
      hints={[{ key: "F5", label: "Actualiser", on: refresh }]}
    >
      {panel}
      {pads?.length === 0 && (
        <p className="empty">
          Aucune manette compatible détectée.
          <br />
          Branche une manette en USB ou appaire-la en Bluetooth : DualShock 4, DualSense, Pro Controller ou Joy-Con.
        </p>
      )}
      <div className="pad-grid">
        {pads?.map((p, i) => (
          <button key={p.index} className="pad-card" onClick={() => onPick(p.index)} autoFocus={i === 0}>
            <PadGlyph />
            <strong>{p.model === "Generic" ? p.name : (MODEL_LABEL[p.model] ?? p.model)}</strong>
            <span>{p.model === "Generic" ? "Manette générique" : p.name}</span>
          </button>
        ))}
      </div>
    </Screen>
  );
}

function PadGlyph() {
  return (
    <svg viewBox="0 0 64 40" className="pad-glyph" aria-hidden>
      <rect x="2" y="4" width="60" height="32" rx="16" />
      <circle cx="20" cy="20" r="7" />
      <circle cx="44" cy="20" r="7" />
    </svg>
  );
}

function PadScreen(props: { pad: Selected; onBack: () => void; drivers: Drivers | null; panel: ReactNode }) {
  const { pad, onBack, drivers, panel } = props;
  const [tele, setTele] = useState<Tele | null>(null);
  const [cal, setCal] = useState<Calibration | null>(pad.saved);
  const [calib, setCalib] = useState<Progress | null>(null);
  const [restartedAt, setRestartedAt] = useState(0);
  const [live, setLive] = useState(false);
  const [gameDz, setGameDz] = useStored("gameDeadzone", 0);
  const [reactivity, setReactivity] = useStored<Reactivity>("reactivity", "normal");
  const [stats, setStats] = useState<LiveStats | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const active = useRef(false);

  const keys = PAD_KEYS[pad.model] ?? SONY;
  const prevButtons = useRef(0);
  const padActions = useRef<Record<"ok" | "back" | "alt", () => void>>(null!);
  useEvent<Tele>("telemetry", (t) => {
    setTele(t);
    const pressed = t.buttons & ~prevButtons.current; // front montant uniquement
    prevButtons.current = t.buttons;
    if (pressed & keys.ok) padActions.current.ok();
    else if (pressed & keys.back) padActions.current.back();
    else if (pressed & keys.alt) padActions.current.alt();
  });
  useEvent<string>("warning", setNotice);
  useEvent<string>("live-error", async (m) => {
    setNotice(m);
    setLive(false);
    await invoke("stop_live");
  });

  // Pendant une étape, l'avancement est relu en continu : il dépend de ce que fait le joueur.
  const calibrating = calib !== null;
  useEffect(() => {
    if (!calibrating) return;
    const id = setInterval(async () => {
      const p = await invoke<Progress | null>("calib_progress");
      if (!active.current || !p) return;
      if (p.restarted) setRestartedAt(Date.now());
      setCalib(p);
    }, 120);
    return () => clearInterval(id);
  }, [calibrating]);

  const startCalib = async () => {
    if (live) return;
    try {
      await invoke("calib_begin");
      active.current = true;
      setNotice(null);
      setCalib(FIRST_STEP);
    } catch (e) {
      setNotice(String(e));
    }
  };

  const nextStep = async () => {
    if (!calib?.can_next) return;
    try {
      const done = await invoke<Calibration | null>("calib_next");
      if (!done) {
        setCalib({ ...FIRST_STEP, step: calib.step + 1 });
        return;
      }
      active.current = false;
      setCalib(null);
      setCal(done);
      const errs = done.errors.filter(Boolean);
      if (errs.length) setNotice(`Calibration incomplète : ${errs.join(" ; ")}. Recommence.`);
    } catch (e) {
      setNotice(String(e));
    }
  };

  const cancelCalib = async () => {
    active.current = false;
    setCalib(null);
    await invoke("calib_cancel");
  };

  const canLive = !!cal && !!drivers?.vigem && pad.sticks.every((has, s) => !has || cal.sticks[s]);
  const toggleLive = async () => {
    if (calib) return;
    try {
      if (live) {
        setStats(await invoke<LiveStats | null>("stop_live"));
        setLive(false);
      } else if (canLive) {
        await invoke("start_live", { gameDeadzone: gameDz, reactivity });
        setLive(true);
        setStats(null);
        setNotice(null);
      }
    } catch (e) {
      setNotice(String(e));
    }
  };

  const back = async () => {
    if (calib) return cancelCalib();
    if (live) await invoke("stop_live").catch(() => {});
    onBack();
  };

  const confirm = calib ? nextStep : startCalib;
  useKeys({ Enter: confirm, " ": toggleLive, Escape: back });
  padActions.current = { ok: confirm, back, alt: toggleLive };
  // En correction active les boutons vont au jeu : l'UI ne les reçoit pas, on affiche le clavier.
  const [gOk, gBack, gAlt] = live ? [undefined, undefined, undefined] : keys.glyph;

  const both = pad.sticks.every(Boolean);
  const last = calib?.step === 2;

  return (
    <Screen
      title="Calibration des sticks"
      subtitle={MODEL_LABEL[pad.model] ?? pad.model}
      status={live || calib ? <span className={`status ${live ? "on" : ""}`}>{live ? "Correction active" : `Étape ${calib!.step + 1} sur 3`}</span> : undefined}
      notice={notice}
      hints={
        calib
          ? [
              { key: "Échap", pad: gBack, label: "Annuler", on: cancelCalib },
              { key: "Entrée", pad: gOk, label: last ? "Voir le résultat" : "Étape suivante", on: nextStep, disabled: !calib.can_next },
            ]
          : [
              { key: "Échap", pad: gBack, label: "Retour", on: back },
              { key: "Entrée", pad: gOk, label: cal ? "Recalibrer" : "Calibrer", on: startCalib, disabled: live },
              { key: "Espace", pad: gAlt, label: live ? "Arrêter la correction" : "Activer la correction", on: toggleLive, disabled: !live && !canLive },
            ]
      }
    >
      {!calib && !live && panel}
      {calib ? (
        <CalibStep
          p={calib}
          both={both}
          restarted={Date.now() - restartedAt < 2000}
          okGlyph={keys.glyph[0]}
          atEdge={!!tele?.raw.some(([x, y], s) => pad.sticks[s] && Math.hypot(x, y) > 0.6)}
        />
      ) : (
        <section className="instruction">
          {live ? (
            <>
              <h2>Correction active</h2>
              <p>Lance ton jeu. Point gris : stick réel · point bleu : ce que reçoit le jeu.</p>
              <div className="cta">
                <button className="action secondary" onClick={toggleLive}>Arrêter la correction</button>
              </div>
            </>
          ) : cal ? (
            <>
              <h2>{cal.saved_at && cal === pad.saved ? `Calibration du ${savedDate(cal.saved_at)}` : "Mesure terminée"}</h2>
              <p>Active la correction pour jouer, ou recalibre si un relevé te paraît faux.</p>
              <div className="cta">
                <button className="action" onClick={toggleLive} disabled={!canLive}>Activer la correction</button>
                <button className="action secondary" onClick={startCalib}>Recalibrer</button>
              </div>
            </>
          ) : (
            <>
              <h2>Calibre ta manette</h2>
              <p>Trois étapes guidées, environ 30 secondes.</p>
              <div className="cta">
                <button className="action" onClick={startCalib}>Commencer la calibration</button>
              </div>
            </>
          )}
        </section>
      )}

      <div className="sticks">
        {[0, 1].map(
          (s) =>
            pad.sticks[s] && (
              <StickCard
                key={s}
                label={s === 0 ? "Stick gauche" : "Stick droit"}
                raw={tele?.raw[s]}
                out={live ? tele?.out?.[s] : null}
                summary={calib ? null : (cal?.sticks[s] ?? null)}
                dirs={calib?.dirs[s] ?? null}
                ring={calib?.ring[s] ?? null}
                measuring={!!calib}
              />
            ),
        )}
      </div>

      {!calib && (
        <div className="panels">
        <section className="panel live-panel">
          <h3>Réglages de la correction</h3>
          <label>
            <span>Deadzone du jeu</span>
            <input type="range" min={0} max={0.3} step={0.01} value={gameDz} disabled={live} onChange={(e) => setGameDz(+e.target.value)} />
            <output>{Math.round(gameDz * 100)} %</output>
          </label>
          <div className="segmented">
            <span>Réactivité</span>
            <div className="seg" role="radiogroup" aria-label="Réactivité">
            {REACTIVITY.map((r) => (
              <button
                key={r.value}
                role="radio"
                aria-checked={reactivity === r.value}
                className={reactivity === r.value ? "on" : ""}
                title={r.hint}
                disabled={live}
                onClick={() => setReactivity(r.value)}
              >
                {r.label}
              </button>
            ))}
            </div>
          </div>
          <p className="muted">
            {stats
              ? `Dernière session : ${stats.reports} reports, ${stats.mean_us.toFixed(1)} µs ajoutées en moyenne`
              : cal
                ? `${cal.rate.toFixed(0)} reports par seconde`
                : "La correction s'active après la calibration."}
            {cal && drivers && !drivers.vigem && " · Installe la manette virtuelle pour activer la correction."}
          </p>
        </section>
        {!live && <FlashPanel hasCal={!!cal} onInvalidate={() => setCal(null)} />}
        </div>
      )}
    </Screen>
  );
}

type FlashInfo = { kind: "sony" | "switch" | "none"; reason: string | null; backup: string | null };

/** Calibration interne DS4 / DualSense : chaque étape envoie ses commandes en sortant. */
const SONY_STEPS: { title: string; text: string; button: string; run: string[] }[] = [
  {
    title: "Lâche les deux sticks",
    text: "Pose la manette sur la table et ne touche plus aux sticks.",
    button: "Commencer",
    run: ["center_begin", "center_sample"],
  },
  ...[1, 2, 3].map((i) => ({
    title: "Bouge les sticks, puis lâche-les",
    text: `Fais tourner les deux sticks dans tous les sens, puis retire tes pouces. (${i}/3)`,
    button: "Continuer",
    run: i === 3 ? ["center_sample", "center_end", "range_begin"] : ["center_sample"],
  })),
  {
    title: "Fais des cercles le long du bord",
    text: "Plusieurs tours lents avec chaque stick, contre le bord mais sans forcer.",
    button: "Terminé",
    run: ["range_end"],
  },
  {
    title: "Vérifie, puis enregistre",
    text: "La nouvelle calibration est déjà active, mais seulement jusqu'à ce que tu débranches la manette. Vérifie les points des sticks au-dessus (au repos, ils doivent être au centre), puis enregistre-la.",
    button: "Enregistrer dans la manette",
    run: ["save"],
  },
];

function FlashPanel({ hasCal, onInvalidate }: { hasCal: boolean; onInvalidate: () => void }) {
  const [info, setInfo] = useState<FlashInfo | null>(null);
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [confirm, setConfirm] = useState<string | null>(null);
  const [sony, setSony] = useState<number | null>(null);
  const refresh = () => invoke<FlashInfo>("flash_info").then(setInfo, () => setInfo(null));
  useEffect(() => void refresh(), []);
  if (!info) return null;

  const run = async (fn: () => Promise<unknown>, ok: string | ((r: unknown) => string)) => {
    setBusy(true);
    setMsg(null);
    setConfirm(null);
    try {
      const r = await fn();
      setMsg({ ok: true, text: typeof ok === "string" ? ok : ok(r) });
      return true;
    } catch (e) {
      setMsg({ ok: false, text: String(e) });
      return false;
    } finally {
      setBusy(false);
      refresh();
    }
  };
  /** Demande une seconde validation avant une écriture. */
  const guarded = (key: string, label: string, action: () => void) =>
    confirm === key ? (
      <span className="confirm">
        <button className="action" onClick={action} disabled={busy}>
          Confirmer
        </button>
        <button className="link" onClick={() => setConfirm(null)}>
          Annuler
        </button>
      </span>
    ) : (
      <button className="action secondary" onClick={() => setConfirm(key)} disabled={busy}>
        {label}
      </button>
    );

  const sonyNext = async () => {
    if (sony === null) return;
    const step = SONY_STEPS[sony];
    const ok = await run(async () => {
      for (const s of step.run) await invoke("flash_sony", { step: s });
    }, sony === SONY_STEPS.length - 1 ? "Enregistrée dans la manette : elle reste calibrée sur console. Refais la calibration Drift-00 pour la correction sur PC." : "");
    if (!ok) return setSony(null);
    if (step.run.includes("center_end")) onInvalidate();
    setMsg((m) => (m?.text ? m : null));
    setSony(sony + 1 < SONY_STEPS.length ? sony + 1 : null);
  };

  return (
    <section className="panel flash">
      <div>
        <h3>Enregistrer dans la manette</h3>
        <p className="muted small">Pour jouer corrigé sur console, sans PC.</p>
      </div>
      {info.kind === "none" && <p className="muted">{info.reason}</p>}

      {info.kind === "sony" &&
        (info.reason ? (
          <p className="muted">{info.reason}</p>
        ) : sony === null ? (
          <>
            <p>La manette se recalibre elle-même, guidée par Drift-00, puis garde le résultat en mémoire.</p>
            <p className="muted small">
              Pas de retour à la calibration d'origine, mais tu peux recalibrer quand tu veux. Garde le câble branché. Copies non
              officielles non prises en charge.
            </p>
            <div className="flash-actions">
              <button className="action secondary" onClick={() => (setMsg(null), setSony(0))} disabled={busy}>
                Lancer la calibration interne
              </button>
            </div>
          </>
        ) : (
          <div className="sony-step">
            <span className="muted small">
              Étape {sony + 1} sur {SONY_STEPS.length}
            </span>
            <strong>{SONY_STEPS[sony].title}</strong>
            <p>{SONY_STEPS[sony].text}</p>
            <div className="flash-actions">
              {sony === SONY_STEPS.length - 1 ? (
                guarded("sony-save", SONY_STEPS[sony].button, sonyNext)
              ) : (
                <button className="action" onClick={sonyNext} disabled={busy}>
                  {busy ? "…" : SONY_STEPS[sony].button}
                </button>
              )}
              <button className="link" onClick={() => setSony(null)} disabled={busy}>
                Abandonner
              </button>
            </div>
          </div>
        ))}

      {info.kind === "switch" && (
        <>
          <p>Écrit la calibration Drift-00 dans la manette, là où la console la lit : elle reste corrigée sans PC.</p>
          <p className="muted small">La calibration d'usine n'est jamais modifiée et l'état précédent est sauvegardé avant chaque écriture.</p>
          {!hasCal && <p className="muted small">Calibre d'abord la manette avec Drift-00 : c'est cette mesure qui sera écrite.</p>}
          <div className="flash-actions">
            {hasCal &&
              guarded("write", "Écrire dans la manette", () =>
                run(
                  () => invoke<string>("flash_switch_write"),
                  (f) => `Écrite et vérifiée. Sur la console, elle s'applique tout de suite. Sauvegarde : ${f}`,
                ),
              )}
            {info.backup &&
              guarded("restore", "Restaurer l'état précédent", () =>
                run(() => invoke("flash_switch_restore", { kind: "backup" }), "Calibration précédente restaurée."),
              )}
            {guarded("factory", "Calibration d'usine", () =>
              run(() => invoke("flash_switch_restore", { kind: "factory" }), "La manette utilise de nouveau sa calibration d'usine."),
            )}
          </div>
        </>
      )}

      {msg && msg.text && <p className={`flash-msg ${msg.ok ? "ok" : "bad"}`}>{msg.text}</p>}
    </section>
  );
}

function CalibStep(props: { p: Progress; both: boolean; restarted: boolean; okGlyph: string; atEdge: boolean }) {
  const { p, both, restarted, okGlyph, atEdge } = props;
  const step = STEPS[p.step];
  const done = p.can_next;
  const counted =
    p.step === 1
      ? `${Math.round(p.progress * 8)}/8 directions`
      : p.step === 2
        ? `${Math.round(p.progress * 100)} % du tour`
        : `${Math.round(p.progress * 100)} %`;
  return (
    <section className="instruction active">
      <ol className="stepper">
        {STEPS.map((s, i) => (
          <li key={i} className={i < p.step ? "done" : i === p.step ? "current" : ""}>
            <span>{i < p.step ? "✓" : i + 1}</span>
            {s.short}
          </li>
        ))}
      </ol>
      <h2>{step.title}</h2>
      <p>
        {step.text}
        {both && p.step > 0 && " Les deux sticks peuvent le faire en même temps."}
      </p>
      <div className={`progress ${done ? "complete" : ""}`}>
        <div style={{ width: `${p.progress * 100}%` }} />
      </div>
      <p className={`step-status ${done ? "ok" : p.step === 1 && atEdge ? "hint-now" : ""}`}>
        {restarted
          ? "Le stick a bougé : on recommence la mesure."
          : done
            ? p.step === 2
              ? `✓ Dernière étape terminée — appuie sur ${okGlyph} pour voir le résultat`
              : `✓ Étape terminée — appuie sur ${okGlyph} pour passer à l'étape suivante`
            : p.step === 1 && atEdge
              ? "Bien ! Maintenant lâche le stick"
              : counted}
      </p>
    </section>
  );
}

function StickCard(props: {
  label: string;
  raw?: Vec2;
  out?: Vec2 | null;
  summary: Summary | null;
  dirs: boolean[] | null;
  ring: boolean[] | null;
  measuring: boolean;
}) {
  const { label, raw, out, summary: s, dirs, ring, measuring } = props;
  const issues = s
    ? [
        Math.hypot(...s.center) > 0.04 && "centre décalé",
        s.hysteresis > 0.06 && "retour au centre imprécis",
        s.noise > 0.01 && "signal bruité",
        s.circularity_error != null && s.circularity_error > 0.05 && "course irrégulière",
      ].filter(Boolean)
    : [];
  const bad = (v: boolean) => (v ? "bad" : "");
  return (
    <article className="stick-card">
      <header>
        <h3>{label}</h3>
        {s && (
          <span className={`badge ${issues.length ? "bad" : "ok"}`} title={issues.join(", ")}>
            {issues.length ? "Drift détecté" : "Pas de drift"}
          </span>
        )}
      </header>
      <div className="stick-body">
        <Scope raw={raw} out={out} s={s} dirs={dirs} ring={ring} />
        <div className="stick-info">
          {s ? (
            <>
              <dl className="metrics">
                <dt>Décalage du centre</dt>
                <dd className={bad(Math.hypot(...s.center) > 0.04)}>{pct(Math.hypot(...s.center))}</dd>
                <dt>Retour au centre</dt>
                <dd className={bad(s.hysteresis > 0.06)}>{pct(s.hysteresis)}</dd>
                <dt>Bruit au repos</dt>
                <dd className={bad(s.noise > 0.01)}>{pct(s.noise)}</dd>
                <dt>Écart de circularité</dt>
                <dd className={bad((s.circularity_error ?? 0) > 0.05)}>
                  {s.circularity_error == null ? "—" : pct(s.circularity_error)}
                </dd>
              </dl>
            </>
          ) : dirs ? (
            <p className="muted">{dirs.filter(Boolean).length}/8 directions validées</p>
          ) : ring ? (
            <p className="muted">{Math.round((ring.filter(Boolean).length / 36) * 100)} % du tour</p>
          ) : (
            <p className="muted">{measuring ? "Mesure en cours…" : "Bouge le stick : le point suit sa position."}</p>
          )}
        </div>
      </div>
    </article>
  );
}

const deg = (a: number) => (a * Math.PI) / 180;
const polar = (r: number, a: number) => `${r * Math.cos(deg(a))} ${-r * Math.sin(deg(a))}`;

/** Repère du stick. Unité = course nominale ; Y vers le haut (inversé pour le SVG). */
function Scope(props: { raw?: Vec2; out?: Vec2 | null; s: Summary | null; dirs: boolean[] | null; ring: boolean[] | null }) {
  const { raw, out, s, dirs, ring } = props;
  const range = s?.range
    ?.map((r, k) => (r > 0 ? polar(r, k * 10).replace(" ", ",") : null))
    .filter(Boolean)
    .join(" ");
  return (
    <svg viewBox="-1.2 -1.2 2.4 2.4" className="scope">
      <circle r={1} className="scope-bg" />
      <circle r={0.5} className="scope-guide" />
      <line x1={-1} x2={1} y1={0} y2={0} className="scope-guide" />
      <line x1={0} x2={0} y1={-1} y2={1} className="scope-guide" />
      {/* Étape 2 : un repère par direction de poussée, allumé une fois le retour mesuré. */}
      {dirs?.map((ok, k) => (
        <path key={k} d={`M ${polar(1.05, k * 45)} L ${polar(1.16, k * 45)}`} className={`scope-mark ${ok ? "lit" : ""}`} />
      ))}
      {/* Étape 3 : le tour se remplit secteur par secteur. */}
      {ring?.map((ok, k) => (
        <path
          key={k}
          d={`M ${polar(1.1, k * 10 - 4.2)} A 1.1 1.1 0 0 0 ${polar(1.1, k * 10 + 4.2)}`}
          className={`scope-arc ${ok ? "lit" : ""}`}
        />
      ))}
      {s && (
        <g transform={`translate(${s.center[0]} ${-s.center[1]})`}>
          {range && <polygon points={range} className="scope-range" />}
          <circle r={s.deadzone_compensated} className="scope-dz" />
          {s.returns.map((p, k) => p && <circle key={k} cx={p[0]} cy={-p[1]} r={0.02} className="scope-return" />)}
          <path d="M -0.07 0 H 0.07 M 0 -0.07 V 0.07" className="scope-center" />
        </g>
      )}
      {raw && <circle cx={raw[0]} cy={-raw[1]} r={0.055} className={`dot raw ${out ? "dim" : ""}`} />}
      {out && <circle cx={out[0]} cy={-out[1]} r={0.065} className="dot out" />}
    </svg>
  );
}
