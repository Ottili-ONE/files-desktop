; Ottili Files — the Windows installer.
; Per-user on purpose: no admin rights are needed, the app is per-computer anyway.
; Build (from the repository root, needs NSIS on PATH):
;   makensis /DVERSION=0.2.0 /DVERSION4=0.2.0.0 packaging\windows\installer.nsi
; The binaries must exist first: cargo build --release -p ottili-files-gui -p ottili-files-cli

Unicode true

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef VERSION4
  !define VERSION4 "${VERSION}.0"
!endif

Name "Ottili Files"
OutFile "OttiliFiles-Setup-${VERSION}-x64.exe"
InstallDir "$LOCALAPPDATA\Programs\Ottili Files"
InstallDirRegKey HKCU "Software\Ottili\Files" "InstallDir"
RequestExecutionLevel user

; Relative to this script's folder. Do not prefix ${__FILEDIR__}: makensis runs from the repository root in CI,
; and the folder was then doubled ("packaging\windows\packaging\windows\ottili-files.ico").
Icon "ottili-files.ico"

VIProductVersion "${VERSION4}"
VIFileVersion "${VERSION4}"
VIAddVersionKey "ProductName" "Ottili Files"
VIAddVersionKey "CompanyName" "Ottili"
VIAddVersionKey "FileDescription" "Ottili Files setup"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "GPL-3.0-only"
VIAddVersionKey "Website" "https://files.ottili.one"

Page directory
Page instfiles

UninstallText "This will remove Ottili Files from this computer. Your files in the sync folder are not touched."

; The app keeps its own settings, database and token under the user's home folder;
; removing the program leaves all of that in place, so a reinstall picks up where it stopped.

Section "Install"
  SetOutPath "$INSTDIR"
  !cd "${__FILEDIR__}\..\..\"
  File "target\release\ottili-files-app.exe"
  File "target\release\ottili-files.exe"
  !cd "${__FILEDIR__}"
  File "ottili-files.ico"

  CreateDirectory "$SMPROGRAMS\Ottili Files"
  CreateShortcut "$SMPROGRAMS\Ottili Files\Ottili Files.lnk" "$INSTDIR\ottili-files-app.exe" "" "$INSTDIR\ottili-files.ico"
  CreateShortcut "$SMPROGRAMS\Ottili Files\Uninstall Ottili Files.lnk" "$INSTDIR\Uninstall.exe"
  CreateShortcut "$DESKTOP\Ottili Files.lnk" "$INSTDIR\ottili-files-app.exe" "" "$INSTDIR\ottili-files.ico"

  WriteUninstaller "$INSTDIR\Uninstall.exe"

  WriteRegStr HKCU "Software\Ottili\Files" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ottili Files" "DisplayName" "Ottili Files"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ottili Files" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ottili Files" "Publisher" "Ottili"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ottili Files" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ottili Files" "DisplayIcon" "$INSTDIR\ottili-files.ico"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ottili Files" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ottili Files" "URLInfoAbout" "https://files.ottili.one"
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ottili Files" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ottili Files" "NoRepair" 1
SectionEnd

Section "Uninstall"
  Delete "$DESKTOP\Ottili Files.lnk"
  Delete "$SMPROGRAMS\Ottili Files\Ottili Files.lnk"
  Delete "$SMPROGRAMS\Ottili Files\Uninstall Ottili Files.lnk"
  RMDir "$SMPROGRAMS\Ottili Files"
  Delete "$INSTDIR\Uninstall.exe"
  Delete "$INSTDIR\ottili-files-app.exe"
  Delete "$INSTDIR\ottili-files.exe"
  Delete "$INSTDIR\ottili-files.ico"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ottili Files"
  DeleteRegKey HKCU "Software\Ottili\Files"
SectionEnd