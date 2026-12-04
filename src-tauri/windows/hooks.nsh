; Hooks de l'installeur Tauri (NSIS). Fichier en UTF-8 avec BOM pour les accents.
; Ajoute une page « Pilotes de correction » entre l'installation et l'écran final :
; l'utilisateur choisit d'installer ViGEmBus (manette virtuelle) et HidHide (masquage).

!include nsDialogs.nsh
!include LogicLib.nsh

Var DrvVigemBox
Var DrvHidHideBox
Var DrvStatus
Var DrvVigemFound
Var DrvHidHideFound

!macro DRIFT_DETECT_DRIVERS
  ReadRegStr $DrvVigemFound HKLM "SYSTEM\CurrentControlSet\Services\ViGEmBus" "ImagePath"
  ReadRegStr $DrvHidHideFound HKLM "SYSTEM\CurrentControlSet\Services\HidHide" "ImagePath"
!macroend

; Une inscription Windows Installer peut survivre au pilote (mise à jour, nettoyage de pilotes) :
; l'installeur officiel ne fait alors qu'une « reconfiguration » sans rien installer.
; Ces fonctions ne sont appelées que si le service du pilote manque : on retire d'abord l'inscription orpheline.
!macro DRIFT_REMOVE_STALE NAME
  StrCpy $R9 "$WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe"
  ${If} ${FileExists} "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
    StrCpy $R9 "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" ; installeur 32 bits : vue 64 bits du registre
  ${EndIf}
  ExecWait `"$R9" -NoProfile -ExecutionPolicy Bypass -Command "Get-ChildItem HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall, HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall | Get-ItemProperty | Where-Object { $$_.DisplayName -eq '${NAME}' } | ForEach-Object { Start-Process msiexec.exe -ArgumentList '/x', $$_.PSChildName, '/qn', '/norestart' -Wait }"`
!macroend

Function DriftInstallVigem
  DetailPrint "Installation du pilote ViGEmBus..."
  !insertmacro DRIFT_REMOVE_STALE "ViGEm Bus Driver"
  ExecWait '"$INSTDIR\drivers\ViGEmBus_setup.exe" /exenoui /qn /norestart'
FunctionEnd

Function DriftInstallHidHide
  DetailPrint "Installation de HidHide..."
  !insertmacro DRIFT_REMOVE_STALE "HidHide"
  ExecWait '"$INSTDIR\drivers\HidHide_setup.exe" /exenoui /qn /norestart'
  SetRebootFlag true ; HidHide n'est actif qu'après redémarrage
FunctionEnd

Function DriversPageCreate
  !insertmacro MUI_HEADER_TEXT "Pilotes de correction" "Nécessaires pour envoyer au jeu le signal corrigé de ta manette."
  !insertmacro DRIFT_DETECT_DRIVERS
  ${If} $DrvVigemFound != ""
  ${AndIf} $DrvHidHideFound != ""
    Abort ; tout est déjà installé : page inutile
  ${EndIf}

  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    Abort
  ${EndIf}

  ${NSD_CreateLabel} 0 0 100% 30u "Pour corriger le joystick drift en jeu, Drift-00 présente au jeu une manette virtuelle au signal propre. Il s'appuie pour cela sur deux pilotes officiels et gratuits :"
  Pop $0

  ${NSD_CreateCheckbox} 0 38u 100% 12u "ViGEmBus : crée la manette virtuelle corrigée (indispensable à la correction)"
  Pop $DrvVigemBox
  ${NSD_Check} $DrvVigemBox
  ${If} $DrvVigemFound != ""
    ${NSD_SetText} $DrvVigemBox "ViGEmBus : déjà installé"
    EnableWindow $DrvVigemBox 0
  ${EndIf}

  ${NSD_CreateCheckbox} 0 56u 100% 12u "HidHide : masque la manette physique pour éviter le double input (recommandé)"
  Pop $DrvHidHideBox
  ${NSD_Check} $DrvHidHideBox
  ${If} $DrvHidHideFound != ""
    ${NSD_SetText} $DrvHidHideBox "HidHide : déjà installé"
    EnableWindow $DrvHidHideBox 0
  ${EndIf}

  ${NSD_CreateLabel} 0 80u 100% 24u "HidHide demande un redémarrage du PC. Tu pourras aussi installer ces pilotes plus tard depuis l'application. Clique sur Suivant pour lancer l'installation."
  Pop $0

  ${NSD_CreateLabel} 0 112u 100% 12u ""
  Pop $DrvStatus

  nsDialogs::Show
FunctionEnd

Function DriversPageLeave
  ${NSD_GetState} $DrvVigemBox $1
  ${NSD_GetState} $DrvHidHideBox $2
  ${If} $1 == ${BST_CHECKED}
  ${AndIf} $DrvVigemFound == ""
    ${NSD_SetText} $DrvStatus "Installation de ViGEmBus en cours..."
    Call DriftInstallVigem
  ${EndIf}
  ${If} $2 == ${BST_CHECKED}
  ${AndIf} $DrvHidHideFound == ""
    ${NSD_SetText} $DrvStatus "Installation de HidHide en cours..."
    Call DriftInstallHidHide
  ${EndIf}
FunctionEnd

; Seul point d'insertion de page offert par le modèle Tauri : juste avant l'écran final.
!macro NSIS_HOOK_PREFINISHPAGE
  Page custom DriversPageCreate DriversPageLeave
!macroend

; Installation silencieuse (/S) : pas d'assistant, on installe ce qui manque.
!macro NSIS_HOOK_POSTINSTALL
  ${If} ${Silent}
    !insertmacro DRIFT_DETECT_DRIVERS
    ${If} $DrvVigemFound == ""
      Call DriftInstallVigem
    ${EndIf}
    ${If} $DrvHidHideFound == ""
      Call DriftInstallHidHide
    ${EndIf}
  ${EndIf}
!macroend
