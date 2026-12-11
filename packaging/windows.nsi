Unicode true
!include "MUI2.nsh"
!include "x64.nsh"
!ifndef PAYLOAD
  !error "Define PAYLOAD as the extracted CaptionFlow directory"
!endif
!ifndef PAYLOAD_GLOB
  !define PAYLOAD_GLOB "${PAYLOAD}/*"
!endif
!ifndef OUTPUT
  !define OUTPUT "CaptionFlow-Setup.exe"
!endif
!ifndef VERSION
  !error "Define VERSION from the shared worker/release.json"
!endif
!define MUI_ICON "../portable/resources/CaptionFlow.ico"
!define MUI_UNICON "../portable/resources/CaptionFlow.ico"
!ifdef COHERE_OFFLINE
  !define PRODUCT "CaptionFlow Cohere Offline"
!else
  !define PRODUCT "CaptionFlow"
!endif
Name "${PRODUCT}"
OutFile "${OUTPUT}"
InstallDir "$LOCALAPPDATA\Programs\${PRODUCT}"
InstallDirRegKey HKCU "Software\${PRODUCT}" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${PRODUCT}"
VIAddVersionKey "FileDescription" "${PRODUCT} Installer"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "CaptionFlow contributors"
!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION "LaunchApp"
!define MUI_FINISHPAGE_RUN_TEXT "Open ${PRODUCT}"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "CaptionFlow requires 64-bit Windows."
    Abort
  ${EndIf}
  SetShellVarContext current
FunctionEnd

Function LaunchApp
  Exec '"$INSTDIR\CaptionFlowGPUI.exe"'
FunctionEnd

Section "${PRODUCT}"
  SetOutPath "$INSTDIR"
  File /r "${PAYLOAD_GLOB}"
!ifdef COHERE_OFFLINE
  ; An upgrade can leave the previous edition's bundled inference DLLs behind.
  RMDir /r "$INSTDIR\portable\data\runtimes\transcribe-0.6.0-windows-x86_64-cpu-vulkan"
!endif
  CreateDirectory "$SMPROGRAMS\${PRODUCT}"
  CreateShortCut "$SMPROGRAMS\${PRODUCT}\${PRODUCT}.lnk" "$INSTDIR\CaptionFlowGPUI.exe" "" "$INSTDIR\portable\resources\CaptionFlow.ico"
  WriteRegStr HKCU "Software\${PRODUCT}" "InstallDir" "$INSTDIR"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}" "DisplayName" "${PRODUCT}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}" "DisplayIcon" "$INSTDIR\portable\resources\CaptionFlow.ico"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}" "Publisher" "HGskrd"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}" "URLInfoAbout" "https://github.com/HGskrd/CaptionFlow"
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  SetShellVarContext current
  Delete "$SMPROGRAMS\${PRODUCT}\${PRODUCT}.lnk"
  RMDir "$SMPROGRAMS\${PRODUCT}"
  RMDir /r "$INSTDIR\python"
  RMDir /r "$INSTDIR\portable"
  RMDir /r "$INSTDIR\Sources"
  RMDir /r "$INSTDIR\docs"
  Delete "$INSTDIR\CaptionFlowGPUI.exe"
  Delete "$INSTDIR\CaptionFlowWorker.exe"
  Delete "$INSTDIR\CaptionFlowAudio.exe"
!ifdef COHERE_OFFLINE
  Delete "$INSTDIR\msvcp140.dll"
  Delete "$INSTDIR\vcruntime140.dll"
  Delete "$INSTDIR\vcruntime140_1.dll"
  Delete "$INSTDIR\vcomp140.dll"
!endif
  Delete "$INSTDIR\update-manifest.json"
  Delete "$INSTDIR\Start CaptionFlow.cmd"
  Delete "$INSTDIR\README.txt"
  Delete "$INSTDIR\dependency-sha256.json"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "Software\${PRODUCT}"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}"
  ; Keep user models, preferences and benchmark history in LOCALAPPDATA\CaptionFlow.
SectionEnd
