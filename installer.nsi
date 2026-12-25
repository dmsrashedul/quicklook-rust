; QuickLookRS Setup 0.1.3 (codename quicklook-rust — Rashed picks final name)
; ONE file: this Setup. Per-user install, NO admin/UAC, no service.
; Inside: quicklook.exe only (tray + Space hook + preview + isolated
; --preview-host mode for PDF/Office handlers, same exe).
Unicode True
Name "QuickLookRS 0.1.3"
OutFile "dist\QuickLookRS-Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\QuickLookRS"
InstallDirRegKey HKCU "Software\QuickLookRS" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma
VIProductVersion "0.1.3.0"
VIAddVersionKey "ProductName" "QuickLookRS"
VIAddVersionKey "FileVersion" "0.1.3"
VIAddVersionKey "FileDescription" "QuickLookRS Setup (codename)"
VIAddVersionKey "LegalCopyright" "QuickLookRS"

!include "MUI2.nsh"
!define MUI_ICON "assets\app.ico"
!define MUI_UNICON "assets\app.ico"
!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_TEXT "QuickLookRS installed and running in the tray.$\r$\n$\r$\nExplorer ba Desktop-e file select kore SPACE chaplei instant preview.$\r$\nSpace/Esc = close, Left/Right = navigate, Enter = open, F = fullscreen, C = copy path.$\r$\n$\r$\nRename/search/address bar-e Space normal kaj korbe, preview khulbe na."
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Section "QuickLookRS" SecMain
  SetOutPath "$INSTDIR"
  ; Upgrade-safe: close previous instance before replacing the exe.
  nsExec::ExecToLog 'taskkill /IM quicklook.exe /F'
  Sleep 800
  File "target\x86_64-pc-windows-gnu\release\quicklook.exe"
  WriteRegStr HKCU "Software\QuickLookRS" "InstallDir" "$INSTDIR"
  ; Start with Windows (per-user Run key; tray menu can toggle it off).
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "QuickLookRS" '"$INSTDIR\quicklook.exe"'
  CreateDirectory "$SMPROGRAMS\QuickLookRS"
  CreateShortcut "$SMPROGRAMS\QuickLookRS\QuickLookRS.lnk" "$INSTDIR\quicklook.exe" "" "$INSTDIR\quicklook.exe" 0
  CreateShortcut "$SMPROGRAMS\QuickLookRS\Uninstall QuickLookRS.lnk" "$INSTDIR\Uninstall.exe" "" "$INSTDIR\Uninstall.exe" 0
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\QuickLookRS" "DisplayName" "QuickLookRS 0.1.3"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\QuickLookRS" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\QuickLookRS" "DisplayVersion" "0.1.3"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\QuickLookRS" "Publisher" "QuickLookRS"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\QuickLookRS" "DisplayIcon" "$INSTDIR\quicklook.exe,0"
  ; Launch now (tray).
  Exec '"$INSTDIR\quicklook.exe"'
SectionEnd

Section "Uninstall"
  nsExec::ExecToLog 'taskkill /IM quicklook.exe /F'
  Sleep 800
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "QuickLookRS"
  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\QuickLookRS"
  DeleteRegKey HKCU "Software\QuickLookRS"
  Delete "$SMPROGRAMS\QuickLookRS\QuickLookRS.lnk"
  Delete "$SMPROGRAMS\QuickLookRS\Uninstall QuickLookRS.lnk"
  RMDir "$SMPROGRAMS\QuickLookRS"
  Delete "$INSTDIR\quicklook.exe"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  ; Logs/config cleanup.
  RMDir /r "$LOCALAPPDATA\QuickLookRS"
SectionEnd
