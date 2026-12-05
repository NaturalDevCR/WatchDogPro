; WatchDogPro NSIS installer hooks (Tauri 2).
; The service executable ships as a Tauri sidecar: $INSTDIR\watchdog_service.exe

!macro NSIS_HOOK_PREINSTALL
  ; Upgrading: stop the running service so its executable can be replaced.
  IfFileExists "$INSTDIR\watchdog_service.exe" 0 +2
    nsExec::ExecToLog '"$INSTDIR\watchdog_service.exe" stop'
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; Register (or update) the Windows service and start it.
  DetailPrint "Installing WatchDogPro service..."
  nsExec::ExecToLog '"$INSTDIR\watchdog_service.exe" install'
  Pop $0
  StrCmp $0 "0" +2
    MessageBox MB_ICONEXCLAMATION|MB_OK "The WatchDogPro service could not be installed (code $0). Run 'watchdog_service.exe install' as Administrator from $INSTDIR." /SD IDOK
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; Stop and remove the service. Configuration in %ProgramData%\WatchDogPro is kept.
  DetailPrint "Removing WatchDogPro service..."
  nsExec::ExecToLog '"$INSTDIR\watchdog_service.exe" uninstall'
  ; Remove the "start panel with Windows" scheduled task, if present.
  nsExec::ExecToLog 'schtasks.exe /Delete /TN "WatchDogPro Panel" /F'
!macroend
