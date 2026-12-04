; Installe les pilotes officiels embarqués s'ils manquent (installeur lancé en administrateur : perMachine).
!macro NSIS_HOOK_POSTINSTALL
  ReadRegStr $0 HKLM "SYSTEM\CurrentControlSet\Services\ViGEmBus" "ImagePath"
  StrCmp $0 "" 0 vigem_done
    DetailPrint "Installation du pilote ViGEmBus (manette virtuelle)..."
    ExecWait '"$INSTDIR\drivers\ViGEmBus_setup.exe" /exenoui /qn /norestart' $1
  vigem_done:
  ReadRegStr $0 HKLM "SYSTEM\CurrentControlSet\Services\HidHide" "ImagePath"
  StrCmp $0 "" 0 hidhide_done
    DetailPrint "Installation de HidHide (masquage de la manette physique)..."
    ExecWait '"$INSTDIR\drivers\HidHide_setup.exe" /exenoui /qn /norestart' $1
    SetRebootFlag true
  hidhide_done:
!macroend
