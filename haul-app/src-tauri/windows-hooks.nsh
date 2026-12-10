; Haul's NSIS installer hooks.
; On uninstall, take out the keys Haul wrote to open .torrent files and magnet links
; (src-tauri/src/assoc.rs), leaving whatever other apps set alone.

!macro NSIS_HOOK_POSTUNINSTALL
  DeleteRegKey HKCU "Software\Classes\Haul.Torrent"
  DeleteRegKey HKCU "Software\Classes\Haul.Magnet"
  DeleteRegValue HKCU "Software\Classes\.torrent\OpenWithProgids" "Haul.Torrent"
  ReadRegStr $0 HKCU "Software\Classes\.torrent" ""
  StrCmp $0 "Haul.Torrent" 0 +2
    DeleteRegValue HKCU "Software\Classes\.torrent" ""
  ReadRegStr $0 HKCU "Software\Classes\magnet\shell\open\command" ""
  StrCpy $1 "$INSTDIR\haul.exe"
  StrLen $2 $1
  StrCpy $0 $0 $2 1
  StrCmp $0 $1 0 +2
    DeleteRegKey HKCU "Software\Classes\magnet"
  DeleteRegKey HKCU "Software\Haul\Capabilities"
  DeleteRegValue HKCU "Software\RegisteredApplications" "Haul"
!macroend
