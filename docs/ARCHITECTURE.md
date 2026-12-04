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
2. **Compensation d'hystérésis** : à chaque transition armé→relâché on verrouille
   `k* = secteur(θ_push)`. Puis
   `q' = q − h_{k*} · w`, `w = max(0, 1 − |q − h_{k*}| / r_h)`, `r_h ≈ 0,3`.
   La correction est pleine au point de retour mesuré et s'efface quand le joueur repousse le stick.
   Deadzone utilisée : `d_c` si `h_{k*}` a été mesuré, `d` (non compensée) sinon.
3. **Filtre 1€** par axe (période `T_e` mesurée entre reports) :
   `v̂ ← lowpass(Δq'/T_e, f_d)` ; `f_c = f_min + β·|v̂|` ; `τ = 1/(2π f_c)` ;
   `α = 1 / (1 + τ/T_e)` ; `q̂ ← q̂ + α(q' − q̂)`.
   Réglage initial dérivé du profil : `f_min` tel que le résidu au repos `< σ_w/4`, `β` réglé pour
   < 1 frame de retard à vitesse de visée moyenne. (Alternative équivalente : Kalman à vitesse
   constante, `R = σ_w²`, `Q` gonflé quand l'innovation normalisée dépasse un seuil χ².)
4. **Deadzone radiale + correction de circularité** :
   `R(θ)` interpolé entre secteurs (non couverts → rayon moyen) ;
   `ρ' = 0` si `r̂ ≤ d`, sinon `(r̂ − d) / (R(θ) − d)`, borné à 1.
5. **Anti-deadzone du jeu** (`a` = deadzone interne du jeu, réglée par l'utilisateur) :
   `ρ_out = a + (1 − a)·ρ'` si `ρ' > 0` → le moindre mouvement voulu sort de la deadzone du jeu.
6. Sortie `ρ_out · (cos θ, sin θ)` → int16 XInput.

### 2.4 Flashage — garde-fous (étape 4)

- Switch : écrire dans la **zone de calibration utilisateur** SPI (`0x8010`, magic `B2 A1`), jamais
  dans la zone usine (`0x603D`). « Restaurer usine » = effacer le magic utilisateur → la manette
  retombe sur sa calibration d'usine intacte. Le dump binaire complet reste obligatoire avant écriture.
- Sony : les commandes de calibration DS4/DualSense ne sont pas documentées par Sony (rétro-ingénierie
  communautaire) et varient selon la révision de carte. Prévoir une liste blanche de firmwares testés.
