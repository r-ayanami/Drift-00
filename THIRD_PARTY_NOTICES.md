# Composants tiers redistribués

L'installeur de Drift-00 embarque, sans modification, les installeurs officiels suivants :

| Composant | Version | Rôle | Licence |
|---|---|---|---|
| [ViGEmBus](https://github.com/nefarius/ViGEmBus) | 1.22.0 | Manette Xbox 360 virtuelle | BSD-3-Clause — [texte](licenses/ViGEmBus-LICENSE.txt) |
| [HidHide](https://github.com/nefarius/HidHide) | 1.5.230 | Masquage de la manette physique | MIT — [texte](licenses/HidHide-LICENSE.txt) |

Ils sont téléchargés depuis les releases GitHub de leur éditeur par `scripts/fetch-drivers.ps1`, qui vérifie leur empreinte SHA-256.
