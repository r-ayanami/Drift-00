# Drift-00

Application Windows qui **mesure et corrige le drift des sticks** de manette : centre décalé, retour au centre imprécis, bruit, course irrégulière.

- **Calibration guidée en 3 étapes** (repos, relâchements, cercles), pilotable avec les boutons de la manette.
- **Diagnostic** par stick : décalage du centre, bruit, hystérésis, circularité, deadzone conseillée.
- **Correction en temps réel** : le jeu voit une manette Xbox 360 virtuelle au signal corrigé, et la manette physique est masquée pour éviter le double input.
  - Après chaque relâchement, le vrai point de repos du stick est mesuré en ~40 ms et neutralisé, quelle que soit la direction : plus aucune dérive au repos.
  - La dérive lente (échauffement, usure) est suivie en continu, sans recalibrer.
  - Lissage du micro-jitter réglable : Douce, Normale (~2 ms de retard), Vive (~1 ms).
- **Calibration enregistrée par manette** : rechargée automatiquement au lancement suivant.

Manettes prises en charge : DualShock 4, DualSense, Pro Controller Switch, Joy-Con (USB ou Bluetooth).

## Installation

1. Télécharge `Drift-00_x.y.z_x64-setup.exe` dans les [Releases](../../releases).
2. Lance-le : il installe l'application **et les pilotes nécessaires** s'ils manquent ([ViGEmBus](https://github.com/nefarius/ViGEmBus) pour la manette virtuelle, [HidHide](https://github.com/nefarius/HidHide) pour masquer la manette physique). Un redémarrage peut être demandé.
3. Lance **Drift-00 en administrateur** (requis pour le masquage HidHide).

L'installeur n'est pas signé : Windows SmartScreen peut afficher un avertissement (« Informations complémentaires » → « Exécuter quand même »).

## Utilisation

1. Choisis ta manette.
2. Lance la calibration (✕ / A / Entrée) et suis les 3 étapes.
3. Lis le diagnostic, règle si besoin la deadzone du jeu à neutraliser.
4. Active la correction (△ / X / Espace), puis lance ton jeu.

## Compiler depuis les sources

Prérequis : Rust stable, Node.js 20+, Windows 10/11.

```powershell
npm install
./scripts/fetch-drivers.ps1   # installeurs officiels des pilotes, empreintes vérifiées
npx tauri dev                 # mode développement
npx tauri build               # produit target/release/bundle/nsis/*-setup.exe
```

Outils en ligne de commande : `cargo run --release --bin drift-capture` (calibration seule) et `drift-live` (calibration + correction).

Publier une version : `git tag v0.1.0 && git push origin v0.1.0` — GitHub Actions construit le setup.exe et crée la Release.

## Architecture

- `crates/drift-core` — détection HID, capture temps réel, analyse du drift, filtre de correction.
- `crates/drift-rt` — boucle temps réel vers ViGEmBus, masquage HidHide.
- `src-tauri` + `ui` — application Tauri v2 / React.

Détails et maths : [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md). Composants tiers : [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
