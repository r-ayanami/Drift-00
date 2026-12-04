# Drift-00 — Architecture & design du signal (Étape 1)

## 1. Architecture

```
drift-00/
├─ Cargo.toml                       # workspace
├─ crates/
│  ├─ drift-core/                   # Rust pur, aucune dépendance Tauri → testable en CLI   [MVP ✅]
│  │  ├─ src/device.rs              # détection HID, modèles, init Switch, parse des reports
│  │  ├─ src/capture.rs             # thread temps réel de capture (TIME_CRITICAL)
│  │  ├─ src/analysis.rs            # stats repos / hystérésis / circularité → profil
│  │  ├─ src/filter/                # (étape 2) pipeline d'inférence (voir §2.3)
│  │  └─ src/bin/drift-capture.rs   # CLI : protocole de calibration 10 s
│  ├─ drift-rt/                     # boucle temps réel : HID → filtre → ViGEm                    [✅]
│  │  ├─ src/pipeline.rs            # 1 thread, 0 alloc, 0 lock ; sortie Xbox 360 via vigem-client
│  │  ├─ src/hidhide.rs             # IOCTL HidHide : whitelist de l'exe + masquage de la manette ;
│  │  │                             #   restauré au Drop (arrêt, erreur, panique), fichier d'état
│  │  │                             #   écrit avant modification → réparé au lancement suivant après un kill
│  │  └─ src/bin/drift-live.rs      # CLI : calibration 10 s puis mode live (Ctrl+C pour arrêter)
│  └─ drift-flash/                  # (étape 4) écriture persistante
│     ├─ src/backup.rs              # dump horodaté + SHA-256 ; aucune écriture sans backup relu et vérifié
│     ├─ src/switch_spi.rs          # sous-cmd 0x10 (lecture SPI) / 0x11 (écriture SPI)
│     └─ src/sony.rs                # DS4 / DualSense : feature reports (rétro-ingénierie, voir risques)
├─ src-tauri/                       # (étape 5) façade mince : commandes Tauri → crates
│  ├─ src/commands.rs               # calibrate(), start_live(), flash(), restore_factory()
│  └─ src/telemetry.rs              # télémétrie décimée à 60 Hz vers l'UI (events Tauri)
└─ ui/                              # React + TypeScript
   └─ src/pages/{Calibrate,Live,Flash}.tsx, src/components/StickScope.tsx
```

### Threads et flux

```
[hid-rt  TIME_CRITICAL]  read HID (bloque jusqu'à l'arrivée d'un report)
        │  parse → filtre (< 10 µs) → vigem.update()
        ├──► SPSC ring (rtrb) ──► [telemetry] décime à 60 Hz ──► Tauri event ──► UI
        ◄── paramètres du filtre via arc-swap (lock-free, UI → RT)
[main / Tauri]  commandes, flashage (jamais pendant que hid-rt possède le device)
```

**Décision clé : la boucle est pilotée par les reports, pas par un timer 1000 Hz.**
Une manette n'envoie que 60–1000 reports/s (Switch Pro BT ≈ 66 Hz, DS4/DualSense USB 250 Hz
d'origine). Un timer fixe ajouterait jusqu'à 1 ms de latence et dupliquerait des frames.
On traite chaque report à son arrivée : la latence ajoutée = temps du filtre (µs), et la boucle
tient 1000 Hz si la manette les fournit.

Le device HID est possédé par un seul thread à la fois : mode Live et mode Flash sont exclusifs.

## 2. Design du signal

Notation : `p = (x, y)` position normalisée (≈ [-1, 1], Y vers le haut), `c` centre au repos,
`q = p − c`, `r = |q|`, `θ = atan2(q_y, q_x)`. `LSB = 1/demi-course` (1 pas de quantification).

### 2.1 Protocole de capture (10 s, une seule capture continue, phases par horodatage)

| Fenêtre      | Consigne                                    | Ce qu'on mesure |
|--------------|---------------------------------------------|-----------------|
| 0,5 – 3 s    | ne rien toucher                             | centre, bruit, dérive lente |
| 3,5 – 7 s    | pousser à fond dans une direction et lâcher, ~8 fois, directions variées | hystérésis directionnelle |
| 7,5 – 10 s   | faire des cercles en butée                  | circularité, amplitudes min/max |

Les 0,5 s après chaque changement de consigne sont jetées (temps de réaction).

**Repos** (N échantillons `p_i`, temps `t_i`) :
- centre `c = mean(p)`
- bruit blanc `σ_w = std(Δp) / √2` — la différence première annule la dérive lente ;
  pour du bruit blanc `Var(Δp) = 2σ²`.
- bruit total `σ_t = std(p)` ; si `σ_t ≫ σ_w`, une composante basse fréquence (dérive) existe.
- dérive `ċ` = pente de la régression linéaire `p(t)` (unités/s).
- enveloppe de bruit `r_rest = max_i |p_i − c|`.

**Hystérésis** — détection d'événements de relâchement par machine à états :
1. *armé* quand `r ≥ 0,6` ; on mémorise la direction de poussée `θ_push = θ` (dernier échantillon armé) ;
2. *relâché* quand `r < 0,2` ;
3. *stabilisé* quand une fenêtre de 40 ms (≥ 3 échantillons) a une amplitude crête-à-crête
   `< 4σ_w + 2 LSB` ; le point de repos `s = moyenne de la fenêtre` ; abandon si > 300 ms ou ré-armement.

Chaque événement donne `(θ_push, s − c)`. On regroupe par secteur `k = round(θ_push / 45°) mod 8` :
`h_k = mean(s − c)`, `σ_hk = dispersion`. `h_k` est **l'enveloppe d'hystérésis** : là où le stick
revient quand on le relâche depuis la direction k (typiquement `h_k` pointe *vers* k : le ressort
ne ramène pas tout à fait au centre). Magnitude `H = max_k |h_k|`.

**Circularité** (échantillons avec `r ≥ 0,5`) : 36 secteurs de 10°, `R_k = max r` dans le secteur.
Erreur de circularité `E = RMS(R_k / mean(R) − 1)`. On garde aussi les min/max bruts par axe :
c'est exactement le format de calibration Switch (centre, max−centre, centre−min).

**Deadzone recommandée** :
- sans compensation : `d = max(r_rest, max_k(|h_k| + 2σ_hk)) + 2 LSB`
- avec compensation d'hystérésis : `d_c = max(r_rest, max_k 2σ_hk) + 2 LSB`

### 2.2 Choix du modèle : filtre adaptatif d'abord, MLP ensuite

Recommandation : **v1 = pipeline déterministe** (ci-dessous). Raisons :
- un MLP a besoin de données étiquetées « bruit » vs « intention humaine » qu'on n'a pas encore ;
- la séparation recherchée est essentiellement fréquentielle/de vitesse : un potentiomètre usé
  produit des incréments **non corrélés** d'un échantillon à l'autre, une micro-correction humaine
  produit des incréments **corrélés** (mouvement monotone sur > 20 ms, bande < ~12 Hz).
  Un filtre passe-bas dont la coupure dépend de la vitesse filtrée (*1€ filter*, Casiez 2012)
  fait exactement ce tri, sans entraînement ;
- budget : ~30 flops/tick, < 1 µs.

**v2 (MLP ONNX via `ort`)**, une fois le pipeline v1 en place pour générer des données :
entrée = `[q_t, Δq_{t-1..t-7}, |v̂|, r, sin θ_rel, cos θ_rel, temps depuis relâchement]` (≈ 22 features),
réseau 22→32→16→2 tanh, sortie = correction résiduelle `Δq`. ≈ 1,3 k MAC → quelques µs.
Entraînement auto-supervisé : trajectoires humaines simulées + bruit réel enregistré au repos
(`σ_w`, spectre) + hystérésis mesurée → cible = trajectoire propre.

### 2.3 Pipeline d'inférence (par report, par stick)

1. **Recentrage** : `q = p − c`.
2. **Point de repos : prédit, puis mesuré** (v1). Au relâchement (passage armé `r ≥ 0,6` → `r < 0,2`),
   on *prédit* le point de retour `ĥ(θ_push)` par interpolation entre les directions mesurées voisines
   (pondérée par l'écart angulaire). Dès que le stick est immobile 40 ms (crête-à-crête
   `< 4σ_w + 2 LSB`), on *mesure* le vrai point de repos `m` et on s'y **ancre**.
   - Compensation : `q' = q − o · w`, `o` = ancre (sinon prédiction), `w = max(0, 1 − |q − o| / r_h)`,
     `r_h ≈ 0,3` : pleine au point de repos, nulle quand le joueur pousse franchement.
   - Dérive lente : l'écart `m − ĥ` est reporté à 15 % sur le centre `c` à chaque relâchement
     (borné à ±0,08 autour du centre calibré), et l'ancre suit le stick par EMA (τ = 5 s) tant qu'il
     reste au repos. Couvre l'échauffement et l'usure sans recalibrer.
   - Deadzone : autour d'une ancre, le bruit seul `1,25·r_rest + 1 LSB` ; sinon `d_c` (prédiction
     entre deux directions mesurées) ou `d` (prédiction incertaine).
   - Une poussée lente et volontaire près du centre ne déclenche jamais d'ancrage : seul un relâchement
     depuis `r ≥ 0,6` le fait, pour ne jamais « avaler » une petite visée tenue.
3. **Filtre 1€** (période `T_e` mesurée entre reports) :
   `v̂ ← lowpass(Δq'/T_e, f_d)` ; `f_c = f_min + β·|v̂|` ; `α = 1 / (1 + 1/(2π f_c T_e))` ; `q̂ ← q̂ + α(q' − q̂)`.
   `f_min` vise un bruit résiduel immobile `σ_w/4`. `(β, f_d)` selon la réactivité choisie, réglés sur
   le banc d'essai : Douce (10, 3), Normale (60, 3), Vive (120, 8).
4. **Deadzone radiale + correction de circularité** :
   `R(θ)` interpolé entre secteurs (non couverts → rayon moyen), avec 3 % de marge sous la butée ;
   `ρ' = 0` si `r̂ ≤ d`, sinon `(r̂ − d) / (0,97·R(θ) − d)`, borné à 1. Un axe à la butée du capteur
   (0 ou pleine échelle) donne `ρ' = 1` : un centre décalé fait saturer le capteur avant `R(θ)`.
5. **Anti-deadzone du jeu** (`a` = deadzone interne du jeu, réglée par l'utilisateur) :
   `ρ_out = a + (1 − a)·ρ'` si `ρ' > 0` → le moindre mouvement voulu sort de la deadzone du jeu.
6. Sortie `ρ_out · (cos θ, sin θ)` → int16 XInput.

### 2.4 Banc d'essai (`crates/drift-core/src/bench.rs`)

Stick usé simulé (DualShock 4 8 bits, 250 Hz) : centre décalé ~8 %, hystérésis 7 % variant avec
l'angle et de ±15 % d'un relâchement à l'autre, circularité ±5 %, bruit, dérive lente ~2,5 %/2 min.
Calibré par le protocole en 3 étapes puis joué ~3 min. Seuils de non-régression (×2 usures,
5 tirages, 3 réactivités) : dérive au repos 0 %, tressautement < 1 %, retard < 3 ms (Normale),
jitter réduit, butée > 0,97, erreur d'angle < 1°.

| Mesure (usure ×1) | v0.1.1 | v1.0 (Normale) |
|---|---|---|
| Sortie non nulle au repos | 23-33 % | 0 % |
| Idem après 2 min de dérive lente | 35-41 % | 0 % |
| Tressautement après relâchement | 38-46 % | 0 % |
| Jitter tenu immobile | 0,40 % | 0,17-0,22 % |
| Retard en visée | ~0,5 ms | ~2 ms |
| Butée atteinte | 0,95 | 0,98-1,0 |
| Erreur d'angle en butée | 1,3-1,4° | 0,15-0,25° |

### 2.5 Sources d'entrée (v2, `crates/drift-core/src/source.rs`)

- PlayStation / Nintendo : reports HID connus (device.rs).
- Xbox et compatibles : API XInput, interrogée toutes les 0,5 ms ; l'indice de notre manette
  virtuelle est exclu (`get_user_index`). Masquage : toute la pile de la manette (nœuds
  `VID_045E` de classe XnaComposite / XboxComposite / HID « IG_ ») sauf celle issue d'un parent
  `ROOT\` (ViGEmBus), puis redémarrage des nœuds de tête (`pnputil /restart-device`).
- Autres manettes HID (usage Joystick/Gamepad) : HidP sur le descripteur ; stick gauche X/Y,
  stick droit Z/Rz ou Rx/Ry (la paire qui repose au milieu), l'autre paire en gâchettes.
  Tout est ramené sur 16 bits.

### 2.6 Correction permanente (v2, `crates/drift-core/src/flash.rs`)

- **DS4 / DualSense (USB)** : calibration interne de la manette, protocole dualshock-tools :
  rapports 0x90/0x91/0x92 (DS4) ou 0x82/0x83 (DualSense) — centre (début, 4 prélèvements
  après relâchement, fin), puis course (début, cercles, fin) ; chaque réponse est vérifiée.
  Temporaire jusqu'à l'enregistrement NVS (déverrouillage puis verrouillage). Pas de lecture
  de la calibration d'origine possible : on peut recalibrer, pas revenir en arrière.
- **Pro Controller / Joy-Con** : calibration utilisateur SPI (`0x8010` gauche, `0x801B` droit :
  magic `B2 A1` + 9 octets, 12 bits). Centre au repos, bord typique par axe −5 %. Sauvegarde
  horodatée de `0x6000+0x60` et `0x8000+0x40` avant écriture (aucune écriture si elle échoue),
  relecture après écriture, restauration de la sauvegarde ou effacement (retour usine).
- **Xbox / génériques** : aucune calibration modifiable connue.

### 2.7 Flashage — garde-fous initiaux — garde-fous (étape 4)

- Switch : écrire dans la **zone de calibration utilisateur** SPI (`0x8010`, magic `B2 A1`), jamais
  dans la zone usine (`0x603D`). « Restaurer usine » = effacer le magic utilisateur → la manette
  retombe sur sa calibration d'usine intacte. Le dump binaire complet reste obligatoire avant écriture.
- Sony : les commandes de calibration DS4/DualSense ne sont pas documentées par Sony (rétro-ingénierie
  communautaire) et varient selon la révision de carte. Prévoir une liste blanche de firmwares testés.
