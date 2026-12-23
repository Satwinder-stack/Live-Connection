; Connected NSIS installer hooks (bundle.windows.nsis.installerHooks).

; Remove the toast identity that opendesk-notify registers at startup
; (register_app_id: HKCU\Software\Classes\AppUserModelId\<AUMID>).
; Install mode is currentUser, so the key lives in HKCU of the uninstalling user.
; If this is an update, the next app start registers it again, so deleting it is safe.
!macro NSIS_HOOK_POSTUNINSTALL
  DeleteRegKey HKCU "Software\Classes\AppUserModelId\app.connected.desktop"
!macroend
