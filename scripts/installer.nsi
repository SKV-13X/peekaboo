; Installs Peekaboo for the current user. No administrator rights needed.
Unicode true
ManifestDPIAware true
!include "MUI2.nsh"
!define KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Peekaboo"
Name "Peekaboo"
OutFile "..\dist\Peekaboo-${VERSION}-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\Peekaboo"
RequestExecutionLevel user
SetCompressor /SOLID lzma
!define MUI_ICON "..\assets\peekaboo.ico"
!define MUI_UNICON "..\assets\peekaboo.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\Peekaboo.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Open Peekaboo"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Peekaboo"
VIAddVersionKey "FileDescription" "Peekaboo setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "MIT License"

; Asks a running copy to close, and waits up to five seconds for it.
!macro CLOSE un
Function ${un}ClosePeekaboo
  StrCpy $1 0
  loop:
    FindWindow $0 "PeekabooHost"
    IntCmp $0 0 done
    SendMessage $0 16 0 0 /TIMEOUT=2000
    Sleep 250
    IntOp $1 $1 + 1
    IntCmp $1 20 done loop done
  done:
  Sleep 300
FunctionEnd
!macroend
!insertmacro CLOSE ""
!insertmacro CLOSE "un."

Section
  Call ClosePeekaboo
  SetOutPath "$INSTDIR"
  File "/oname=Peekaboo.exe" "..\dist\Peekaboo.exe"
  File "/oname=prun.exe" "..\dist\prun.exe"
  File "/oname=LICENSE.txt" "..\LICENSE"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "$SMPROGRAMS\Peekaboo.lnk" "$INSTDIR\Peekaboo.exe"
  WriteRegStr HKCU "Software\Classes\peekaboo" "" "URL:Peekaboo"
  WriteRegStr HKCU "Software\Classes\peekaboo" "URL Protocol" ""
  WriteRegStr HKCU "Software\Classes\peekaboo\DefaultIcon" "" "$INSTDIR\Peekaboo.exe,0"
  WriteRegStr HKCU "Software\Classes\peekaboo\shell\open\command" "" '"$INSTDIR\Peekaboo.exe" "%1"'
  WriteRegStr HKCU "${KEY}" "DisplayName" "Peekaboo"
  WriteRegStr HKCU "${KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${KEY}" "Publisher" "Peekaboo"
  WriteRegStr HKCU "${KEY}" "DisplayIcon" "$INSTDIR\Peekaboo.exe"
  WriteRegStr HKCU "${KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${KEY}" "EstimatedSize" ${SIZE}
  WriteRegDWORD HKCU "${KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${KEY}" "NoRepair" 1
SectionEnd

; Settings, notes and history in %LOCALAPPDATA%\Peekaboo are kept.
Section "Uninstall"
  Call un.ClosePeekaboo
  Delete "$INSTDIR\Peekaboo.exe"
  Delete "$INSTDIR\prun.exe"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Peekaboo.lnk"
  DeleteRegKey HKCU "Software\Classes\peekaboo"
  DeleteRegKey HKCU "${KEY}"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Peekaboo"
SectionEnd
