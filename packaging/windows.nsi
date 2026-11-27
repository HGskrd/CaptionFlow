Unicode true
!include "MUI2.nsh"
!include "x64.nsh"
!ifndef PAYLOAD
  !error "Define PAYLOAD as the extracted CaptionFlow directory"
!endif
!ifndef OUTPUT
  !define OUTPUT "CaptionFlow-Setup.exe"
!endif
!ifndef VERSION
  !error "Define VERSION from the shared worker/release.json"
!endif
!define MUI_ICON "../portable/resources/CaptionFlow.ico"
!define MUI_UNICON "../portable/resources/CaptionFlow.ico"
!ifdef OFFLINE
  !define PRODUCT "CaptionFlow Offline"
  !define REGROOT HKLM
  InstallDir "$PROGRAMFILES64\CaptionFlow Offline"
  RequestExecutionLevel admin
!else
  !define PRODUCT "CaptionFlow"
  !define REGROOT HKCU
  InstallDir "$LOCALAPPDATA\Programs\CaptionFlow"
  RequestExecutionLevel user
!endif
!define APPKEY "Software\${PRODUCT}"
!define UNINSTALLKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}"
Name "${PRODUCT}"
OutFile "${OUTPUT}"
InstallDirRegKey ${REGROOT} "${APPKEY}" "InstallDir"
SetCompressor /SOLID lzma
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${PRODUCT}"
VIAddVersionKey "FileDescription" "${PRODUCT} Installer"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "CaptionFlow contributors"
!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_INSTFILES
!ifndef OFFLINE
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION "LaunchApp"
!define MUI_FINISHPAGE_RUN_TEXT "Open CaptionFlow"
!endif
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "CaptionFlow requires 64-bit Windows."
    Abort
  ${EndIf}
!ifdef OFFLINE
  SetShellVarContext all
  SetRegView 64
!else
  SetShellVarContext current
!endif
FunctionEnd

!ifndef OFFLINE
Function LaunchApp
  Exec '"$INSTDIR\CaptionFlowGPUI.exe"'
FunctionEnd

!endif

Section "${PRODUCT}"
!ifdef OFFLINE
  IfFileExists "$EXEDIR\models\*.*" +4
    MessageBox MB_ICONSTOP "Extract the complete offline kit and keep its models folder next to Setup." /SD IDOK
    SetErrorLevel 1
    Quit
!endif
  SetOutPath "$INSTDIR"
  File /r "${PAYLOAD}/*"
!ifdef OFFLINE
  ClearErrors
  CopyFiles /SILENT "$EXEDIR\models" "$INSTDIR\portable\data"
  IfErrors offlineFailed
  IfFileExists "$INSTDIR\portable\data\models\*.*" 0 offlineFailed
  nsExec::ExecToLog '"$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\offline-firewall.ps1" -Action Install'
  Pop $0
  StrCmp $0 "0" offlineReady
  offlineFailed:
    MessageBox MB_ICONSTOP "Offline setup failed. Check available disk space and Windows Firewall policy, then rerun this installer." /SD IDOK
    SetErrorLevel 1
    Quit
  offlineReady:
!endif
  CreateDirectory "$SMPROGRAMS\${PRODUCT}"
  CreateShortCut "$SMPROGRAMS\${PRODUCT}\${PRODUCT}.lnk" "$INSTDIR\CaptionFlowGPUI.exe" "" "$INSTDIR\portable\resources\CaptionFlow.ico"
  WriteRegStr ${REGROOT} "${APPKEY}" "InstallDir" "$INSTDIR"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr ${REGROOT} "${UNINSTALLKEY}" "DisplayName" "${PRODUCT}"
  WriteRegStr ${REGROOT} "${UNINSTALLKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr ${REGROOT} "${UNINSTALLKEY}" "DisplayIcon" "$INSTDIR\portable\resources\CaptionFlow.ico"
  WriteRegStr ${REGROOT} "${UNINSTALLKEY}" "Publisher" "HGskrd"
  WriteRegStr ${REGROOT} "${UNINSTALLKEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
!ifndef OFFLINE
  WriteRegStr ${REGROOT} "${UNINSTALLKEY}" "URLInfoAbout" "https://github.com/HGskrd/CaptionFlow"
!endif
  WriteRegDWORD ${REGROOT} "${UNINSTALLKEY}" "NoModify" 1
  WriteRegDWORD ${REGROOT} "${UNINSTALLKEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
!ifdef OFFLINE
  SetShellVarContext all
  SetRegView 64
!else
  SetShellVarContext current
!endif
!ifdef OFFLINE
  nsExec::ExecToLog '"$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\offline-firewall.ps1" -Action Remove'
  Pop $0
  StrCmp $0 "0" +4
    MessageBox MB_ICONSTOP "Could not remove CaptionFlow Offline firewall rules. Rerun the uninstaller as an administrator." /SD IDOK
    SetErrorLevel 1
    Quit
  Delete "$INSTDIR\offline-firewall.ps1"
  Delete "$INSTDIR\offline-edition"
!endif
  Delete "$SMPROGRAMS\${PRODUCT}\${PRODUCT}.lnk"
  RMDir "$SMPROGRAMS\${PRODUCT}"
  RMDir /r "$INSTDIR\python"
  RMDir /r "$INSTDIR\portable"
  RMDir /r "$INSTDIR\Sources"
  RMDir /r "$INSTDIR\docs"
  Delete "$INSTDIR\CaptionFlowGPUI.exe"
  Delete "$INSTDIR\update-manifest.json"
  Delete "$INSTDIR\Start CaptionFlow.cmd"
  Delete "$INSTDIR\README.txt"
  Delete "$INSTDIR\dependency-sha256.json"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey ${REGROOT} "${APPKEY}"
  DeleteRegKey ${REGROOT} "${UNINSTALLKEY}"
  ; Keep user models, preferences and benchmark history in LOCALAPPDATA\CaptionFlow.
SectionEnd
