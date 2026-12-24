; Repo-owned NSIS installer for the GPUI build of MultiTerminals.
;
; This replaces the installer.nsi that the Tauri CLI used to render at build time
; under target/release/nsis/x64/. The GPUI packaging script stages this file next
; to a generated installer-defines.nsh (version, binary paths, icon, output path)
; and compiles it with makensis directly.
;
; Layout installed (same as the Tauri install contract in mt-core::runtime):
;   %LOCALAPPDATA%\MultiTerminals\
;     MultiTerminals.exe
;     daemon.exe
;     conpty\conpty.dll
;     conpty\OpenConsole.exe
;     conpty\NOTICE.txt
;     uninstall.exe
;
; Contract kept for mt-core::update and the npm CLI:
;   * HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\MultiTerminals
;   * MultiTerminals_<version>_x64-setup.exe
;   * /S silent install; /S /UPDATE silent in-place overwrite (no uninstall step,
;     no shortcut changes)
;   * a running MultiTerminals window is closed before files are replaced; the
;     daemon is a separate exe and is never touched, so terminals survive
;
; Deliberate difference from Tauri's generated template: there is no WebView2
; bootstrap section. The GPUI main window does not need WebView2; only the optional
; inline HTML Visual preview uses it (via gpui-webview), and that preview falls
; back to a native card without WebView2. Requiring a network download for an
; optional preview would block offline installs for no benefit.

Unicode true
ManifestDPIAware true
ManifestDPIAwareness PerMonitorV2

; The packaging script writes installer-defines.nsh beside this file before
; compiling. A caller can also pass /DMT_DEFINES=<path>.
!ifndef MT_DEFINES
  !define MT_DEFINES "installer-defines.nsh"
!endif
!include "${MT_DEFINES}"

!ifndef VERSION
  !error "VERSION is missing from ${MT_DEFINES}; generate installer-defines.nsh with scripts/package-gpui.mjs"
!endif
!ifndef VERSIONWITHBUILD
  !error "VERSIONWITHBUILD is missing from ${MT_DEFINES}"
!endif
!ifndef MAINBINARYSRCPATH
  !error "MAINBINARYSRCPATH is missing from ${MT_DEFINES}"
!endif
!ifndef DAEMONSRCPATH
  !error "DAEMONSRCPATH is missing from ${MT_DEFINES}"
!endif
!ifndef CONPTYDIR
  !error "CONPTYDIR is missing from ${MT_DEFINES}"
!endif
!ifndef INSTALLERICON
  !error "INSTALLERICON is missing from ${MT_DEFINES}"
!endif
!ifndef OUTFILE
  !error "OUTFILE is missing from ${MT_DEFINES}"
!endif

SetCompressor /SOLID "lzma"
SetCompressorDictSize 64

!include MUI2.nsh
!include FileFunc.nsh
!include x64.nsh
!include WordFunc.nsh
!include "Win\COM.nsh"
!include "Win\Propkey.nsh"
!include "utils.nsh"

!define MANUFACTURER "MultiTerminals"
!define PRODUCTNAME "MultiTerminals"
; mt-core::runtime looks for `daemon.exe` beside the app; tests/test-install.mjs
; expects the app itself at `MultiTerminals.exe`.
!define MAINBINARYNAME "MultiTerminals"
!define BUNDLEID "com.local.multiterminals"
!define INSTALLMODE "currentUser"
!define ARCH "x64"
!define ALLOWDOWNGRADES "true"
!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCTNAME}"
!define MANUKEY "Software\${MANUFACTURER}"
!define MANUPRODUCTKEY "${MANUKEY}\${PRODUCTNAME}"
; Rough size of a stripped GPUI build, in KB, added to the on-disk size for the
; Add/Remove Programs estimate. Display-only; never used for install decisions.
!define ESTIMATEDSIZE "30000"

Var PassiveMode
Var UpdateMode
Var NoShortcutMode
Var ReinstallPageCheck
Var DeleteAppDataCheckbox
Var DeleteAppDataCheckboxState

Name "${PRODUCTNAME}"
BrandingText "${MANUFACTURER}"
OutFile "${OUTFILE}"

; NSIS appends the product folder to this in the directory selector; the real
; default (%LOCALAPPDATA%\MultiTerminals, or the previous install location) is
; chosen in .onInit.
!define PLACEHOLDER_INSTALL_DIR "placeholder\${PRODUCTNAME}"
InstallDir "${PLACEHOLDER_INSTALL_DIR}"

VIProductVersion "${VERSIONWITHBUILD}"
VIAddVersionKey "ProductName" "${PRODUCTNAME}"
VIAddVersionKey "FileDescription" "${PRODUCTNAME}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "${MANUFACTURER}"

RequestExecutionLevel user

!define MUI_ICON "${INSTALLERICON}"
!define MUI_LANGDLL_REGISTRY_ROOT "HKCU"
!define MUI_LANGDLL_REGISTRY_KEY "${MANUPRODUCTKEY}"
!define MUI_LANGDLL_REGISTRY_VALUENAME "Installer Language"

; ---- installer pages ---------------------------------------------------------
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_WELCOME

; Maintenance/upgrade page. Only shown when a previous install is in the registry.
Page custom PageReinstall PageLeaveReinstall

!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_DIRECTORY

!insertmacro MUI_PAGE_INSTFILES

!define MUI_FINISHPAGE_NOAUTOCLOSE
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "$(createDesktop)"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION CreateOrUpdateDesktopShortcut
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION RunMainBinary
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_FINISH

; ---- uninstaller pages -------------------------------------------------------
!define /ifndef WS_EX_LAYOUTRTL         0x00400000
!define MUI_PAGE_CUSTOMFUNCTION_SHOW un.ConfirmShow
Function un.ConfirmShow
  ; Add a "Delete the application data" checkbox to the uninstall confirm page.
  ; $1 inner dialog HWND, $2 window DPI, $3 style, $4..$7 rect.
  FindWindow $1 "#32770" "" $HWNDPARENT
  System::Call "user32::GetDpiForWindow(p r1) i .r2"
  ${If} $(^RTL) = 1
    StrCpy $3 "${__NSD_CheckBox_EXSTYLE} | ${WS_EX_LAYOUTRTL}"
    IntOp $4 50 * $2
  ${Else}
    StrCpy $3 "${__NSD_CheckBox_EXSTYLE}"
    IntOp $4 0 * $2
  ${EndIf}
  IntOp $5 100 * $2
  IntOp $6 400 * $2
  IntOp $7 25 * $2
  IntOp $4 $4 / 96
  IntOp $5 $5 / 96
  IntOp $6 $6 / 96
  IntOp $7 $7 / 96
  System::Call 'user32::CreateWindowEx(i r3, w "${__NSD_CheckBox_CLASS}", w "$(deleteAppData)", i ${__NSD_CheckBox_STYLE}, i r4, i r5, i r6, i r7, p r1, i0, i0, i0) i .s'
  Pop $DeleteAppDataCheckbox
  SendMessage $HWNDPARENT ${WM_GETFONT} 0 0 $1
  SendMessage $DeleteAppDataCheckbox ${WM_SETFONT} $1 1
FunctionEnd
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE un.ConfirmLeave
Function un.ConfirmLeave
  SendMessage $DeleteAppDataCheckbox ${BM_GETCHECK} 0 0 $DeleteAppDataCheckboxState
FunctionEnd
!define MUI_PAGE_CUSTOMFUNCTION_PRE un.SkipIfPassive
!insertmacro MUI_UNPAGE_CONFIRM

!insertmacro MUI_UNPAGE_INSTFILES

; ---- languages ---------------------------------------------------------------
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_RESERVEFILE_LANGDLL
; The packaging script stages BOM-prefixed copies of the shared language files
; (makensis needs the BOM for the Chinese strings; the repo copies stay BOM-less).
!include "English.nsh"
!include "SimpChinese.nsh"

; ---- init --------------------------------------------------------------------
Function .onInit
  ${GetOptions} $CMDLINE "/P" $PassiveMode
  ${IfNot} ${Errors}
    StrCpy $PassiveMode 1
  ${EndIf}

  ${GetOptions} $CMDLINE "/NS" $NoShortcutMode
  ${IfNot} ${Errors}
    StrCpy $NoShortcutMode 1
  ${EndIf}

  ${GetOptions} $CMDLINE "/UPDATE" $UpdateMode
  ${IfNot} ${Errors}
    StrCpy $UpdateMode 1
  ${EndIf}

  !insertmacro SetContext

  ${If} $INSTDIR == "${PLACEHOLDER_INSTALL_DIR}"
    StrCpy $INSTDIR "$LOCALAPPDATA\${PRODUCTNAME}"
    Call RestorePreviousInstallLocation
  ${EndIf}
FunctionEnd

; ---- maintenance/upgrade page ------------------------------------------------
Function PageReinstall
  ; Existing install in HKCU (currentUser install mode).
  ReadRegStr $R0 SHCTX "${UNINSTKEY}" ""
  ReadRegStr $R1 SHCTX "${UNINSTKEY}" "UninstallString"
  ${IfThen} "$R0$R1" == "" ${|} Abort ${|}

  StrCpy $R4 "$(older)"
  ReadRegStr $R5 SHCTX "${UNINSTKEY}" "DisplayVersion"
  ${If} $R5 == ""
    StrCpy $R4 "$(unknown)"
    ; Unknown installed version: treat as older so the default is overwrite.
    StrCpy $R0 1
  ${Else}
    ; ${VersionCompare} sets: 0 equal, 1 first newer, 2 second newer.
    ${VersionCompare} "${VERSION}" "$R5" $R6
    ${If} $R6 = 0
      StrCpy $R0 0
    ${ElseIf} $R6 = 1
      StrCpy $R0 1
    ${Else}
      StrCpy $R0 -1
    ${EndIf}
  ${EndIf}

  ${If} $R0 = 0
    ; Reinstalling the same version.
    StrCpy $R1 "$(alreadyInstalledLong)"
    StrCpy $R2 "$(addOrReinstall)"
    StrCpy $R3 "$(uninstallApp)"
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(chooseMaintenanceOption)"
  ${ElseIf} $R0 = 1
    ; Upgrading.
    StrCpy $R1 "$(olderOrUnknownVersionInstalled)"
    StrCpy $R2 "$(uninstallBeforeInstalling)"
    StrCpy $R3 "$(dontUninstall)"
    ${If} $ReinstallPageCheck == ""
      StrCpy $ReinstallPageCheck 2
    ${EndIf}
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(choowHowToInstall)"
  ${ElseIf} $R0 = -1
    ; Downgrading; allowed, and defaults to overwrite too.
    StrCpy $R1 "$(newerVersionInstalled)"
    StrCpy $R2 "$(uninstallBeforeInstalling)"
    StrCpy $R3 "$(dontUninstall)"
    ${If} $ReinstallPageCheck == ""
      StrCpy $ReinstallPageCheck 2
    ${EndIf}
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(choowHowToInstall)"
  ${Else}
    Abort
  ${EndIf}

  ${If} $PassiveMode = 1
    Call PageLeaveReinstall
  ${Else}
    nsDialogs::Create 1018
    Pop $R4
    ${IfThen} $(^RTL) = 1 ${|} nsDialogs::SetRTL $(^RTL) ${|}

    ${NSD_CreateLabel} 0 0 100% 24u $R1
    Pop $R1

    ${NSD_CreateRadioButton} 30u 50u -30u 8u $R2
    Pop $R2
    ${NSD_OnClick} $R2 PageReinstallUpdateSelection

    ${NSD_CreateRadioButton} 30u 70u -30u 8u $R3
    Pop $R3
    ${NSD_OnClick} $R3 PageReinstallUpdateSelection

    ${If} $ReinstallPageCheck <> 2
      SendMessage $R2 ${BM_SETCHECK} ${BST_CHECKED} 0
    ${Else}
      SendMessage $R3 ${BM_SETCHECK} ${BST_CHECKED} 0
    ${EndIf}

    ${NSD_SetFocus} $R2
    nsDialogs::Show
  ${EndIf}
FunctionEnd

Function PageReinstallUpdateSelection
  ${NSD_GetState} $R2 $R1
  ${If} $R1 == ${BST_CHECKED}
    StrCpy $ReinstallPageCheck 1
  ${Else}
    StrCpy $ReinstallPageCheck 2
  ${EndIf}
FunctionEnd

Function PageLeaveReinstall
  ; /UPDATE always installs in place without uninstalling first.
  ${If} $UpdateMode = 1
    Goto reinst_done
  ${EndIf}

  ; Under /P there is no dialog to read: same version reinstalls (first choice),
  ; upgrade/downgrade overwrite in place (second choice).
  ${If} $PassiveMode = 1
    ${If} $R0 = 0
      StrCpy $R1 1
    ${Else}
      StrCpy $R1 0
    ${EndIf}
  ${Else}
    ${NSD_GetState} $R2 $R1
  ${EndIf}

  ; $R0: 0 same, 1 upgrading, -1 downgrading.
  ; $R1: 1 first radio button (add/reinstall or uninstall-first), 0 second.
  ${If} $R0 = 0
    ${If} $R1 = 1
      Goto reinst_done
    ${Else}
      Goto reinst_uninstall
    ${EndIf}
  ${ElseIf} $R0 = 1
    ${If} $R1 = 1
      Goto reinst_uninstall
    ${Else}
      Goto reinst_done
    ${EndIf}
  ${ElseIf} $R0 = -1
    ${If} $R1 = 1
      Goto reinst_uninstall
    ${Else}
      Goto reinst_done
    ${EndIf}
  ${EndIf}

  reinst_uninstall:
    HideWindow
    ClearErrors
    ReadRegStr $4 SHCTX "${MANUPRODUCTKEY}" ""
    ReadRegStr $R1 SHCTX "${UNINSTKEY}" "UninstallString"
    ${IfThen} $UpdateMode = 1 ${|} StrCpy $R1 "$R1 /UPDATE" ${|}
    ${IfThen} $PassiveMode = 1 ${|} StrCpy $R1 "$R1 /P" ${|}
    StrCpy $R1 "$R1 _?=$4"
    ExecWait '$R1' $0
    BringToFront
    ${IfThen} ${Errors} ${|} StrCpy $0 2 ${|}

    ${If} $0 <> 0
    ${OrIf} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
      ${If} $0 = 1
        Abort
      ${EndIf}
      MessageBox MB_ICONEXCLAMATION "$(unableToUninstall)"
      Abort
    ${EndIf}
  reinst_done:
FunctionEnd

; ---- install -----------------------------------------------------------------
Section Install
  SetOutPath $INSTDIR

  !insertmacro CheckIfAppIsRunning "${MAINBINARYNAME}.exe" "${PRODUCTNAME}"

  ; Wait for the previous exe to become replaceable: a crashed process can hold
  ; the image open for a moment after its tasklist entry disappears. Fail rather
  ; than silently skipping this File (NSIS ignores a failed File under /S).
  SetFileAttributes "$INSTDIR\${MAINBINARYNAME}.exe" NORMAL
  StrCpy $R4 0
  wait_app_file_unlocked:
    Delete "$INSTDIR\${MAINBINARYNAME}.exe"
    ${IfNot} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
      Goto app_file_unlocked
    ${EndIf}
    IntOp $R4 $R4 + 1
    ${If} $R4 >= 60
      Abort "Could not replace ${MAINBINARYNAME}.exe: the file is still in use"
    ${EndIf}
    Sleep 500
    Goto wait_app_file_unlocked
  app_file_unlocked:
  ClearErrors
  File "/oname=${MAINBINARYNAME}.exe" "${MAINBINARYSRCPATH}"
  IfErrors 0 +2
    Abort "Could not write ${MAINBINARYNAME}.exe"

  CreateDirectory "$INSTDIR\conpty"
  File /a "/oname=conpty\NOTICE.txt" "${CONPTYDIR}\NOTICE.txt"
  File /a "/oname=conpty\OpenConsole.exe" "${CONPTYDIR}\OpenConsole.exe"
  File /a "/oname=conpty\conpty.dll" "${CONPTYDIR}\conpty.dll"

  File /a "/oname=daemon.exe" "${DAEMONSRCPATH}"

  WriteUninstaller "$INSTDIR\uninstall.exe"

  ; Previous install location, for RestorePreviousInstallLocation.
  WriteRegStr SHCTX "${MANUPRODUCTKEY}" "" $INSTDIR

  ; Add/Remove Programs entry. Registry key must stay exactly this path: the npm CLI
  ; reads InstallLocation and DisplayVersion from it.
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayName" "${PRODUCTNAME}"
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayIcon" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\""
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr SHCTX "${UNINSTKEY}" "Publisher" "${MANUFACTURER}"
  WriteRegStr SHCTX "${UNINSTKEY}" "InstallLocation" "$\"$INSTDIR$\""
  WriteRegStr SHCTX "${UNINSTKEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegStr SHCTX "${UNINSTKEY}" "MainBinaryName" "${MAINBINARYNAME}.exe"
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoModify" "1"
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoRepair" "1"

  ${GetSize} "$INSTDIR" "/M=uninstall.exe /S=0K /G=0" $0 $1 $2
  IntOp $0 $0 + ${ESTIMATEDSIZE}
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD SHCTX "${UNINSTKEY}" "EstimatedSize" "$0"

  Call CreateOrUpdateStartMenuShortcut

  ; Finish page is skipped under /S and /P, so create the desktop shortcut there.
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    Call CreateOrUpdateDesktopShortcut
  ${EndIf}

  ${If} $PassiveMode = 1
    SetAutoClose true
  ${EndIf}
SectionEnd

Function .onInstSuccess
  ; `/R` (with optional `/ARGS`) launches after silent/passive installs; the
  ; interactive finish page has its own run checkbox.
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    ${GetOptions} $CMDLINE "/R" $R0
    ${IfNot} ${Errors}
      ${GetOptions} $CMDLINE "/ARGS" $R0
      ExecShell "open" "$INSTDIR\${MAINBINARYNAME}.exe" "$R0"
    ${EndIf}
  ${EndIf}
FunctionEnd

Function RunMainBinary
  ExecShell "open" "$INSTDIR\${MAINBINARYNAME}.exe"
FunctionEnd

Function CreateOrUpdateStartMenuShortcut
  ; Updates keep the shortcut the user already has; /NS opts out on fresh installs.
  ${If} $UpdateMode = 1
  ${OrIf} $NoShortcutMode = 1
    Return
  ${EndIf}
  CreateShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
  !insertmacro SetLnkAppUserModelId "$SMPROGRAMS\${PRODUCTNAME}.lnk"
FunctionEnd

Function CreateOrUpdateDesktopShortcut
  ${If} $UpdateMode = 1
  ${OrIf} $NoShortcutMode = 1
    Return
  ${EndIf}
  CreateShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
  !insertmacro SetLnkAppUserModelId "$DESKTOP\${PRODUCTNAME}.lnk"
FunctionEnd

; ---- uninstall ---------------------------------------------------------------
Function un.onInit
  !insertmacro SetContext
  !insertmacro MUI_UNGETLANGUAGE

  ${GetOptions} $CMDLINE "/P" $PassiveMode
  ${IfNot} ${Errors}
    StrCpy $PassiveMode 1
  ${EndIf}

  ${GetOptions} $CMDLINE "/UPDATE" $UpdateMode
  ${IfNot} ${Errors}
    StrCpy $UpdateMode 1
  ${EndIf}
FunctionEnd

Section Uninstall
  ; Only the app process is closed. The daemon is a separate exe, so terminals
  ; outlive an uninstall just as they outlive closing the window.
  !insertmacro CheckIfAppIsRunning "${MAINBINARYNAME}.exe" "${PRODUCTNAME}"

  Delete "$INSTDIR\${MAINBINARYNAME}.exe"
  Delete "$INSTDIR\conpty\NOTICE.txt"
  Delete "$INSTDIR\conpty\OpenConsole.exe"
  Delete "$INSTDIR\conpty\conpty.dll"
  Delete "$INSTDIR\daemon.exe"
  Delete "$INSTDIR\uninstall.exe"

  RMDir /REBOOTOK "$INSTDIR\conpty"
  RMDir "$INSTDIR"

  ${If} $UpdateMode <> 1
    !insertmacro DeleteAppUserModelId

    !insertmacro IsShortcutTarget "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $0
    ${If} $0 = 1
      !insertmacro UnpinShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk"
      Delete "$SMPROGRAMS\${PRODUCTNAME}.lnk"
    ${EndIf}

    !insertmacro IsShortcutTarget "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $0
    ${If} $0 = 1
      !insertmacro UnpinShortcut "$DESKTOP\${PRODUCTNAME}.lnk"
      Delete "$DESKTOP\${PRODUCTNAME}.lnk"
    ${EndIf}
  ${EndIf}

  DeleteRegKey HKCU "${UNINSTKEY}"

  ${If} $UpdateMode <> 1
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}"
  ${EndIf}

  ; Optional data deletion (unchecked by default). Workspaces/settings live in
  ; %APPDATA%\MultiTerminals; the bundle-id directories are legacy WebView2 data.
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    DeleteRegKey SHCTX "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty SHCTX "${MANUKEY}"
    DeleteRegValue HKCU "${MANUPRODUCTKEY}" "Installer Language"
    DeleteRegKey /ifempty HKCU "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty HKCU "${MANUKEY}"

    SetShellVarContext current
    RmDir /r "$APPDATA\${PRODUCTNAME}"
    RmDir /r "$APPDATA\${BUNDLEID}"
    RmDir /r "$LOCALAPPDATA\${BUNDLEID}"
    RmDir /r "$LOCALAPPDATA\${PRODUCTNAME}\agent-host"
  ${EndIf}

  ${If} $PassiveMode = 1
  ${OrIf} $UpdateMode = 1
    SetAutoClose true
  ${EndIf}
SectionEnd

Function RestorePreviousInstallLocation
  ReadRegStr $4 SHCTX "${MANUPRODUCTKEY}" ""
  StrCmp $4 "" +2 0
    StrCpy $INSTDIR $4
FunctionEnd


Function SkipIfPassive
  ${IfThen} $PassiveMode = 1 ${|} Abort ${|}
FunctionEnd

Function un.SkipIfPassive
  ${IfThen} $PassiveMode = 1 ${|} Abort ${|}
FunctionEnd
