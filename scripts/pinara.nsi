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
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE CheckInstallDir
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\pinara.exe"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_LANGUAGE "SimpChinese"

LangString RequireX64 ${LANG_ENGLISH} "Pinara requires Windows x64."
LangString RequireX64 ${LANG_SIMPCHINESE} "Pinara 需要 64 位 Windows。"
LangString AlreadyInstalled ${LANG_ENGLISH} "Use Settings > About to update Pinara, or uninstall the existing copy first."
LangString AlreadyInstalled ${LANG_SIMPCHINESE} "请在“设置 → 关于”中更新 Pinara，或先卸载已安装的版本。"
LangString EmptyFolder ${LANG_ENGLISH} "Please select an empty folder for Pinara."
LangString EmptyFolder ${LANG_SIMPCHINESE} "请选择一个空文件夹安装 Pinara。"
LangString RegistrationFailed ${LANG_ENGLISH} "Failed to register Pinara."
LangString RegistrationFailed ${LANG_SIMPCHINESE} "注册 Pinara 失败。"
LangString CloseBeforeUninstall ${LANG_ENGLISH} "Close Pinara before uninstalling."
LangString CloseBeforeUninstall ${LANG_SIMPCHINESE} "请先关闭 Pinara 再卸载。"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "$(RequireX64)" /SD IDOK
    Abort
  ${EndIf}
  ; The shortcut and uninstall registration are shared by all install locations.
  SetRegView 64
  ReadRegStr $0 HKCU "${ARP}" "InstallLocation"
  ${If} $0 != ""
  ${AndIf} ${FileExists} "$0\pinara.exe"
    MessageBox MB_ICONSTOP "$(AlreadyInstalled)$\r$\n$0" /SD IDOK
    Abort
  ${EndIf}
FunctionEnd

Function CheckInstallDir
  IfFileExists "$INSTDIR\*.*" 0 done
  FindFirst $0 $1 "$INSTDIR\*.*"
loop:
  StrCmp $1 "" empty
  StrCmp $1 "." next
  StrCmp $1 ".." next
  FindClose $0
  MessageBox MB_ICONSTOP "$(EmptyFolder)$\r$\n$INSTDIR" /SD IDOK
  Abort
next:
  FindNext $0 $1
  Goto loop
empty:
  FindClose $0
done:
  Return
FunctionEnd

Section
  ; Silent installs skip the directory page.
  Call CheckInstallDir
  ; Directory enumeration sets the error flag at end of search.
  ClearErrors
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
    Abort "$(RegistrationFailed)"
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\pinara.exe"
  IfErrors 0 +3
    MessageBox MB_ICONSTOP "$(CloseBeforeUninstall)" /SD IDOK
    Abort
  ; An in-app update changes the archive name. Keep all archives if the installed
  ; manifest cannot be read or its commit is invalid. Never interpolate a path into code.
  SetOutPath "$INSTDIR"
  nsExec::Exec /TIMEOUT=10000 '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -Command "$$id = (Get-Content -LiteralPath VERSION.json -Raw -Encoding UTF8 | ConvertFrom-Json).source_commit; if ($$id -is [string] -and $$id -match $\'\A[0-9a-f]{40}\z$\') { Remove-Item -LiteralPath ($\'source\pinara-$\' + $$id + $\'.zip$\') }"'
  Pop $0
  SetOutPath "$TEMP"
  ; Remove only package-owned names. Leave user files and rollback copies alone.
  !include "${CLEANUP}"
  Delete "$SMPROGRAMS\Pinara.lnk"
  SetRegView 64
  DeleteRegKey HKCU "${ARP}"
  Delete "$INSTDIR\Uninstall-Pinara.exe"
  RMDir "$INSTDIR"
SectionEnd
