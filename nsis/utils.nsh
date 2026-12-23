; Repo-owned NSIS helper macros for the GPUI installer.
;
; The Tauri CLI used to render its own utils.nsh into target/release/nsis on every
; build. These are the macros this installer actually uses, kept in the repo so the
; GPUI packaging path does not depend on a Tauri CLI run. Two deliberate changes
; from Tauri's copy:
;
;   * CheckIfAppIsRunning uses Windows' tasklist/taskkill instead of the
;     nsis_tauri_utils.dll plugin. The plugin lives in
;     %LOCALAPPDATA%\tauri\NSIS\Plugins\x86-unicode\additional, which is a Tauri
;     toolchain artifact rather than part of a stock NSIS install.
;   * RunAsUser is not needed: the installer is currentUser only and never elevates.

; Change shell and registry context based on running architecture and install mode.
!macro SetContext
  !if "${INSTALLMODE}" == "currentUser"
    SetShellVarContext current
  !else if "${INSTALLMODE}" == "perMachine"
    SetShellVarContext all
  !endif

  ${If} ${RunningX64}
    !if "${ARCH}" == "x64"
      SetRegView 64
    !else if "${ARCH}" == "arm64"
      SetRegView 64
    !else
      SetRegView 32
    !endif
  ${EndIf}
!macroend

; Checks whether the app is running and offers to kill it in interactive installs.
; Under /S the window is closed without asking (same contract as Tauri's template):
; terminals survive because they belong to the daemon process, not the app exe.
!macro CheckIfAppIsRunning executableName productName
  !define UniqueID ${__LINE__}

  ; The staged language files already have {{product_name}} replaced, so the
  ; existing appRunning* LangStrings can be used verbatim in both installer and
  ; uninstaller code (no StrFunc calls, which would be installer-only).
  StrCpy $R1 "$(appRunning)"
  StrCpy $R2 "$(appRunningOkKill)"
  StrCpy $R3 "$(failedToKillApp)"

  ; tasklist image filter and find /I are case-insensitive, so an older Tauri
  ; install (multiterminals.exe) and this one (MultiTerminals.exe) both match.
  ; System32\find.exe is explicit because Git for Windows puts its own find on
  ; PATH for some users.
  nsExec::ExecToStack 'cmd /c tasklist /FI "IMAGENAME eq ${executableName}" /NH | "$SYSDIR\find.exe" /I "${executableName}" >nul'
  Pop $0
  Pop $R0
  ${If} $0 != 0
    Goto app_check_done_${UniqueID}
  ${EndIf}

  IfSilent kill_${UniqueID} 0
  ${IfThen} $PassiveMode != 1 ${|} MessageBox MB_OKCANCEL "$R2" IDOK kill_${UniqueID} IDCANCEL cancel_${UniqueID} ${|}

  kill_${UniqueID}:
    ; A healthy app dies immediately, but a crashed one can stay listed while
    ; Windows Error Reporting writes its dump (and antivirus scans the exe).
    StrCpy $R4 0
  kill_loop_${UniqueID}:
    nsExec::ExecToStack '"$SYSDIR\taskkill.exe" /IM "${executableName}" /F'
    Pop $0
    Pop $R0
    Sleep 500
    nsExec::ExecToStack 'cmd /c tasklist /FI "IMAGENAME eq ${executableName}" /NH | "$SYSDIR\find.exe" /I "${executableName}" >nul'
    Pop $0
    Pop $R0
    ${If} $0 != 0
      Goto app_check_done_${UniqueID}
    ${EndIf}
    IntOp $R4 $R4 + 1
    ${If} $R4 < 60
      Goto kill_loop_${UniqueID}
    ${EndIf}
    IfSilent silent_${UniqueID} ui_${UniqueID}
    silent_${UniqueID}:
      System::Call 'kernel32::AttachConsole(i -1)i.r0'
      ${If} $0 != 0
        System::Call 'kernel32::GetStdHandle(i -11)i.r0'
        System::call 'kernel32::SetConsoleTextAttribute(i r0, i 0x0004)' ; red
        FileWrite $0 "$R1$\n"
      ${EndIf}
      Abort
    ui_${UniqueID}:
      Abort $R3
  cancel_${UniqueID}:
    Abort $R1
  app_check_done_${UniqueID}:
    !undef UniqueID
!macroend

; Sets AppUserModelId on a shortcut.
!macro SetLnkAppUserModelId shortcut
  !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ShellLink} ${IID_IShellLink} r0 ""
  ${If} $0 P<> 0
    ${IUnknown::QueryInterface} $0 '("${IID_IPersistFile}",.r1)'
    ${If} $1 P<> 0
      ${IPersistFile::Load} $1 '("${shortcut}", ${STGM_READWRITE})'
      ${IUnknown::QueryInterface} $0 '("${IID_IPropertyStore}",.r2)'
      ${If} $2 P<> 0
        System::Call 'Oleaut32::SysAllocString(w "${BUNDLEID}") i.r3'
        System::Call '*${SYSSTRUCT_PROPERTYKEY}(${PKEY_AppUserModel_ID})p.r4'
        System::Call '*${SYSSTRUCT_PROPVARIANT}(${VT_BSTR},,&i4 $3)p.r5'
        ${IPropertyStore::SetValue} $2 '($4,$5)'

        System::Call 'Oleaut32::SysFreeString($3)'
        System::Free $4
        System::Free $5
        ${IPropertyStore::Commit} $2 ""
        ${IUnknown::Release} $2 ""
        ${IPersistFile::Save} $1 '("${shortcut}",1)'
      ${EndIf}
      ${IUnknown::Release} $1 ""
    ${EndIf}
    ${IUnknown::Release} $0 ""
  ${EndIf}
!macroend

; Deletes jump list entries and recent destinations.
!macro DeleteAppUserModelId
  !insertmacro ComHlpr_CreateInProcInstance ${CLSID_DestinationList} ${IID_ICustomDestinationList} r1 ""
  ${If} $1 P<> 0
    ${ICustomDestinationList::DeleteList} $1 '("${BUNDLEID}")'
    ${IUnknown::Release} $1 ""
  ${EndIf}
  !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ApplicationDestinations} ${IID_IApplicationDestinations} r1 ""
  ${If} $1 P<> 0
    ${IApplicationDestinations::SetAppID} $1 '("${BUNDLEID}")i.r0'
    ${If} $0 >= 0
      ${IApplicationDestinations::RemoveAllDestinations} $1 ''
    ${EndIf}
    ${IUnknown::Release} $1 ""
  ${EndIf}
!macroend

; Unpins a shortcut from Start menu and Taskbar.
!macro UnpinShortcut shortcut
  !insertmacro ComHlpr_CreateInProcInstance ${CLSID_StartMenuPin} ${IID_IStartMenuPinnedList} r0 ""
  ${If} $0 P<> 0
      System::Call 'SHELL32::SHCreateItemFromParsingName(ws, p0, g "${IID_IShellItem}", *p0r1)' "${shortcut}"
      ${If} $1 P<> 0
          ${IStartMenuPinnedList::RemoveFromList} $0 '(r1)'
          ${IUnknown::Release} $1 ""
      ${EndIf}
      ${IUnknown::Release} $0 ""
  ${EndIf}
!macroend

; Set target path for a .lnk shortcut.
!macro SetShortcutTarget shortcut target
  !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ShellLink} ${IID_IShellLink} r0 ""
  ${If} $0 P<> 0
    ${IUnknown::QueryInterface} $0 '("${IID_IPersistFile}",.r1)'
    ${If} $1 P<> 0
      ${IPersistFile::Load} $1 '("${shortcut}", ${STGM_READWRITE})'
      ${IShellLink::SetPath} $0 '(w "${target}")'
      ${IPersistFile::Save} $1 '("${shortcut}",1)'
      ${IUnknown::Release} $1 ""
    ${EndIf}
    ${IUnknown::Release} $0 ""
  ${EndIf}
!macroend

!define /ifndef MAX_PATH 260
!define /ifndef SLGP_RAWPATH 0x4

; Test if a .lnk shortcut's target matches; pushes 1 for yes, 0 for no.
!macro IsShortcutTarget shortcut target
  StrCpy $3 0
  !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ShellLink} ${IID_IShellLink} r0 ""
  ${If} $0 P<> 0
    ${IUnknown::QueryInterface} $0 '("${IID_IPersistFile}", .r1)'
    ${If} $1 P<> 0
      ${IPersistFile::Load} $1 '("${shortcut}", ${STGM_READ})'
      System::Alloc MAX_PATH
      Pop $2
      ${IShellLink::GetPath} $0 '(.r2, ${MAX_PATH}, 0, ${SLGP_RAWPATH})'
      ${If} $2 == "${target}"
        StrCpy $3 1
      ${EndIf}
      System::Free $2
      ${IUnknown::Release} $1 ""
    ${EndIf}
    ${IUnknown::Release} $0 ""
  ${EndIf}
  Push $3
!macroend
