; Windows installer. Built by scripts/build-windows.sh:
; makensis -DVERSION=... -DLANGUAGE=Ukrainian -DEXE=... -DOUT=... installer.nsi
Unicode true
!include "MUI2.nsh"

!define KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Barnacle"

Name "Barnacle"
OutFile "${OUT}"
InstallDir "$PROGRAMFILES64\Barnacle"
RequestExecutionLevel admin
SetCompressor /SOLID lzma
BrandingText "Barnacle ${VERSION}"

!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN "$INSTDIR\Barnacle.exe"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "${LANGUAGE}"

Section
  SetShellVarContext all
  SetRegView 64
  SetOutPath "$INSTDIR"
  ; If the program is open, the file is busy: Windows offers to close it and retry.
  File "/oname=Barnacle.exe" "${EXE}"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "$SMPROGRAMS\Barnacle.lnk" "$INSTDIR\Barnacle.exe"
  CreateShortcut "$DESKTOP\Barnacle.lnk" "$INSTDIR\Barnacle.exe"
  WriteRegStr HKLM "${KEY}" "DisplayName" "Barnacle"
  WriteRegStr HKLM "${KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${KEY}" "DisplayIcon" "$INSTDIR\Barnacle.exe"
  WriteRegStr HKLM "${KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKLM "${KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${KEY}" "NoRepair" 1
SectionEnd

; User settings stay: they are useful if the program is installed again.
Section "Uninstall"
  SetShellVarContext all
  SetRegView 64
  Delete "$SMPROGRAMS\Barnacle.lnk"
  Delete "$DESKTOP\Barnacle.lnk"
  Delete "$INSTDIR\Barnacle.exe"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKLM "${KEY}"
SectionEnd
