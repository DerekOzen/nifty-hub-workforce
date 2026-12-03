; Nifty Hub Workforce installer hooks.
;
; A real uninstall must leave nothing behind: the device token in Credential Manager, the
; encrypted offline queue and its key, logs, and the launch-at-sign-in entry.
;
; Installing a newer version must NOT do that, or every employee would have to re-enrol after an
; update. When the new installer removes the old version first, it runs the old uninstaller in
; place ("uninstall.exe _?=<install dir>"), so the uninstaller's own folder ($EXEDIR) is the
; install folder. A real uninstall (Windows Settings, Control Panel, or running uninstall.exe)
; first copies the uninstaller to a temporary folder and runs it from there. Updates started with
; /UPDATE are skipped as well.

!macro NWF_IS_REAL_UNINSTALL _out
  StrCpy ${_out} 1
  ${If} $UpdateMode = 1
    StrCpy ${_out} 0
  ${EndIf}
  ${If} $EXEDIR == $INSTDIR
    StrCpy ${_out} 0
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro NWF_IS_REAL_UNINSTALL $R9
  ${If} $R9 = 1
    ; Ask the running agent (if any) to clock off and delete its data, then give it time to exit.
    ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --uninstall-cleanup'
    Sleep 4000
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  !insertmacro NWF_IS_REAL_UNINSTALL $R9
  ${If} $R9 = 1
    ; Belt and braces, in case the agent could not run.
    nsExec::Exec 'cmdkey /delete:NiftyHubWorkforce/device_token'
    Pop $0
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "NiftyHubWorkforce"
    RMDir /r "$LOCALAPPDATA\${BUNDLEID}"
  ${EndIf}
!macroend

; The desktop shortcut is the first thing people see. Windows keeps its own icon
; cache per shortcut, so a shortcut left behind by an earlier build can keep
; showing the old artwork even after the exe beside it carries the new icon.
; Point it at this build on every install and ask Windows to refresh the cache.
!macro NSIS_HOOK_POSTINSTALL
  Delete "$DESKTOP\${PRODUCTNAME}.lnk"
  CreateShortCut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe" "" "$INSTDIR\${MAINBINARYNAME}.exe" 0
  nsExec::Exec 'ie4uinit.exe -show'
!macroend
