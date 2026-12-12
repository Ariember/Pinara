Unicode true
RequestExecutionLevel user
!include "MUI2.nsh"
!include "x64.nsh"
!define ARP "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pinara"
!define MUI_ICON "..\apps\pinara\assets\app\pinara.ico"
!define MUI_UNICON "${MUI_ICON}"
Name "Pinara"
OutFile "${OUTPUT}"
InstallDir "$LOCALAPPDATA\Programs\Pinara"
SetCompressor /SOLID lzma
BrandingText "Pinara ${VERSION}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\pinara.exe"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "SimpChinese"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "Pinara requires Windows x64." /SD IDOK
    Abort
  ${EndIf}
  ; Refuse to merge two payloads. The in-app updater replaces them transactionally.
  IfFileExists "$INSTDIR\pinara.exe" occupied
  IfFileExists "$INSTDIR\VERSION.json" occupied
  IfFileExists "$INSTDIR\licenses" occupied
  IfFileExists "$INSTDIR\source" occupied
  Return
occupied:
  MessageBox MB_ICONSTOP "Use Settings > About to update Pinara, or uninstall the existing copy first.$\r$\n$INSTDIR" /SD IDOK
  Abort
FunctionEnd

Section
  SetOutPath "$INSTDIR"
  File /r "${PAYLOAD}\*"
  WriteUninstaller "$INSTDIR\Uninstall-Pinara.exe"
  CreateShortcut "$SMPROGRAMS\Pinara.lnk" "$INSTDIR\pinara.exe"
  SetRegView 64
  WriteRegStr HKCU "${ARP}" "DisplayName" "Pinara"
  WriteRegStr HKCU "${ARP}" "Publisher" "Ariember"
  WriteRegStr HKCU "${ARP}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${ARP}" "DisplayIcon" "$INSTDIR\pinara.exe"
  WriteRegStr HKCU "${ARP}" "UninstallString" '"$INSTDIR\Uninstall-Pinara.exe"'
  WriteRegDWORD HKCU "${ARP}" "NoModify" 1
  WriteRegDWORD HKCU "${ARP}" "NoRepair" 1
  IfErrors 0 +2
    Abort "Failed to register Pinara."
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\pinara.exe"
  IfErrors 0 +3
    MessageBox MB_ICONSTOP "Close Pinara before uninstalling." /SD IDOK
    Abort
  ; Remove only package-owned names. Leave user files and rollback copies alone.
  !include "${CLEANUP}"
  Delete "$SMPROGRAMS\Pinara.lnk"
  SetRegView 64
  DeleteRegKey HKCU "${ARP}"
  Delete "$INSTDIR\Uninstall-Pinara.exe"
  RMDir "$INSTDIR"
SectionEnd
