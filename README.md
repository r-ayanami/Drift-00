# Drift-00

Application Windows qui **mesure et corrige le drift des sticks** de manette : centre décalé, retour au centre imprécis, bruit, course irrégulière.

- **Calibration guidée en 3 étapes** (repos, relâchements, cercles), pilotable avec les boutons de la manette.
- **Diagnostic** par stick : décalage du centre, bruit, hystérésis, circularité, deadzone conseillée.
- **Correction en temps réel** : le jeu voit une manette Xbox 360 virtuelle au signal corrigé, et la manette physique est masquée pour éviter le double input.
  - Après chaque relâchement, le vrai point de repos du stick est mesuré en ~40 ms et neutralisé, quelle que soit la direction : plus aucune dérive au repos.
  - La dérive lente (échauffement, usure) est suivie en continu, sans recalibrer.
  - Lissage du micro-jitter réglable : Douce, Normale (~2 ms de retard), Vive (~1 ms).
- **Calibration enregistrée par manette** : rechargée automatiquement au lancement suivant.

- **Correction permanente dans la manette** (pour jouer sur console, sans PC) :
  - DualShock 4 et DualSense (USB) : Drift-00 pilote la calibration interne de la manette (centre, puis course) et l'enregistre dans sa mémoire.
  - Pro Controller et Joy-Con : la calibration mesurée par Drift-00 est écrite dans la zone « calibration utilisateur », celle qu'utilise la console. La calibration d'usine n'est jamais modifiée, la mémoire est sauvegardée avant chaque écriture, et on peut restaurer l'état précédent ou revenir à l'usine.

## Manettes prises en charge

| Manette | Correction sur PC | Correction permanente |
|---|---|---|
| DualShock 4, DualSense | oui (USB, Bluetooth) | oui (USB) |
| Pro Controller, Joy-Con | oui | oui |
| Xbox et compatibles XInput | oui | non (pas de calibration modifiable) |
| Autres manettes HID (8BitDo, Logitech, PowerA…) | oui | non |

Manettes Xbox : pour qu'elles soient masquées aux jeux, Drift-00 les redémarre au lancement de la correction (droits administrateur) ; sinon, débranche-la et rebranche-la. Manettes génériques : la disposition des boutons suit la convention la plus courante et peut différer selon le modèle.

Merci à [dualshock-tools](https://github.com/dualshock-tools/dualshock-tools.github.io) (MIT) pour le protocole de calibration Sony et à [dekuNukem](https://github.com/dekuNukem/Nintendo_Switch_Reverse_Engineering) pour la documentation de la mémoire Switch.

## Installation

Tout se télécharge dans les [Releases](../../releases).

| | Windows | macOS | Linux |
|---|---|---|---|
| Fichier | `Drift-00_x.y.z_x64-setup.exe` | `Drift-00_x.y.z_universal.dmg` | `.deb` ou `.AppImage` |
| Calibration, diagnostic | oui | oui | oui |
| Enregistrement dans la manette | oui | oui | oui |
| Correction en direct | oui | non | non |

La correction en direct a besoin d'une manette virtuelle : sur macOS, Apple ne l'autorise qu'avec un pilote signé par Apple ; sur Linux, elle n'est pas encore faite. Manettes Xbox et génériques : Windows uniquement.

**Windows**
1. Lance le setup : il installe l'application **et les pilotes nécessaires** s'ils manquent ([ViGEmBus](https://github.com/nefarius/ViGEmBus) pour la manette virtuelle, [HidHide](https://github.com/nefarius/HidHide) pour masquer la manette physique). Un redémarrage peut être demandé.
2. Lance **Drift-00 en administrateur** (requis pour le masquage HidHide).

L'installeur n'est pas signé : Windows SmartScreen peut afficher un avertissement (« Informations complémentaires » → « Exécuter quand même »).

**macOS** (Apple Silicon et Intel, macOS 11 ou plus) : ouvre le `.dmg` et glisse Drift-00 dans Applications. L'app n'est pas signée : la première fois, clic droit sur l'app → **Ouvrir**.

**Linux** : installe le `.deb` (`sudo apt install ./Drift-00_*.deb`), qui ajoute aussi une règle donnant accès aux manettes PlayStation et Nintendo. Avec l'`.AppImage`, copie cette règle toi-même pour éviter de lancer l'app en root :
```sh
sudo cp 70-drift-00.rules /etc/udev/rules.d/ && sudo udevadm control --reload && sudo udevadm trigger
```
(le fichier est dans `src-tauri/linux/` du dépôt), puis débranche et rebranche la manette.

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
