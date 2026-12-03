; Nifty Hub Workforce installer hooks.
; Uninstall must leave nothing behind: the device token in Credential Manager, the encrypted
; offline queue and its key, logs, and the launch-at-sign-in entry. Updates (/UPDATE) keep them.

!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
    ; Ask the running agent (if any) to clock off and delete its data, then give it time to exit.
    ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --uninstall-cleanup'
    Sleep 4000
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    ; Belt and braces, in case the agent could not run.
    nsExec::Exec 'cmdkey /delete:NiftyHubWorkforce/device_token'
    Pop $0
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "NiftyHubWorkforce"
    RMDir /r "$LOCALAPPDATA\${BUNDLEID}"
  ${EndIf}
!macroend
