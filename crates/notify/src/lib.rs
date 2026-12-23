//! Windows toast notifications for Connected (Phase 5): incoming requests while the window is
//! hidden, sessions starting and ending, unattended logins, lockouts.
//!
//! - Plain text only: a title and a body, XML-escaped and length-capped here.
//! - No action buttons. Clicking a toast launches the app through its AppUserModelID; with the
//!   single-instance plugin that just focuses the running window. Nothing else happens.
//! - Toasts are shown under the app's AppUserModelID ([`AUMID`], the `identifier` in
//!   tauri.conf.json). Windows only shows toasts for an AUMID it knows: the installer's
//!   Start-menu shortcut registers it, and [`register_app_id`] does the same per user
//!   without a shortcut (dev builds, portable runs). [`unregister_app_id`] undoes it.
//! - Windows' own settings (Focus Assist, per-app notification switches) still apply; that
//!   is the user's choice, not something to work around.

use std::path::Path;

/// The app's AppUserModelID: tauri.conf.json `identifier`.
pub const AUMID: &str = "app.connected.desktop";
/// Longest title kept, in characters.
pub const MAX_TITLE: usize = 64;
/// Longest body kept, in characters.
pub const MAX_BODY: usize = 256;

/// Why a notification could not be shown.
#[derive(Debug, thiserror::Error)]
pub enum NotifyError {
    /// A Windows call failed.
    #[error("notification failed: {0}")]
    Os(String),
    /// Toasts are only implemented on Windows.
    #[error("notifications are not supported on this platform")]
    Unsupported,
}

/// Shows a toast under [`AUMID`]. Blocks for a few milliseconds; safe to call from any thread
/// (WinRT is initialised on a short-lived thread of its own, so the caller's COM apartment is
/// untouched).
pub fn notify(title: &str, body: &str) -> Result<(), NotifyError> {
    notify_as(AUMID, title, body)
}

/// [`notify`] under another AppUserModelID.
///
/// On macOS `aumid` is ignored: notifications go out under the app bundle's identity, and
/// only from a bundled app (not `cargo run` / `tauri dev`), otherwise [`NotifyError::Os`].
pub fn notify_as(aumid: &str, title: &str, body: &str) -> Result<(), NotifyError> {
    #[cfg(windows)]
    {
        let xml = toast_xml(title, body);
        let aumid = aumid.to_owned();
        std::thread::Builder::new()
            .name("opendesk-toast".into())
            .spawn(move || win::show(&aumid, &xml))
            .map_err(|e| NotifyError::Os(format!("thread: {e}")))?
            .join()
            .map_err(|_| NotifyError::Os("toast thread panicked".into()))?
    }
    #[cfg(target_os = "macos")]
    {
        let _ = aumid;
        mac::show(&clean(title, MAX_TITLE), &clean(body, MAX_BODY))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (aumid, title, body);
        Err(NotifyError::Unsupported)
    }
}

/// Registers `aumid` for the current user (HKCU\Software\Classes\AppUserModelId\<aumid>)
/// with a display name and optional icon, so toasts show without a Start-menu shortcut.
/// Harmless if the installer's shortcut already registers it.
///
/// On macOS this instead asks the user for permission to show notifications (once; macOS
/// remembers the answer). Call it at startup in both cases.
pub fn register_app_id(
    aumid: &str,
    display_name: &str,
    icon: Option<&Path>,
) -> Result<(), NotifyError> {
    #[cfg(windows)]
    {
        win::register(aumid, display_name, icon)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (aumid, display_name, icon);
        mac::request_authorization()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (aumid, display_name, icon);
        Err(NotifyError::Unsupported)
    }
}

/// Removes what [`register_app_id`] added. Call from the uninstaller. Absent is fine.
pub fn unregister_app_id(aumid: &str) -> Result<(), NotifyError> {
    #[cfg(windows)]
    {
        win::unregister(aumid)
    }
    #[cfg(target_os = "macos")]
    {
        // Nothing was registered; macOS keeps the permission with the app bundle.
        let _ = aumid;
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = aumid;
        Err(NotifyError::Unsupported)
    }
}

/// The toast XML: `ToastGeneric` with two text lines, no actions, no images. Text is
/// stripped of control characters, capped ([`MAX_TITLE`], [`MAX_BODY`]) and XML-escaped.
pub fn toast_xml(title: &str, body: &str) -> String {
    format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        escape(&clean(title, MAX_TITLE)),
        escape(&clean(body, MAX_BODY))
    )
}

/// Control characters out (newlines become spaces), whitespace collapsed, capped with "…".
fn clean(s: &str, max: usize) -> String {
    let collapsed = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.chars().count() <= max {
        return collapsed;
    }
    let mut out: String = collapsed.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(windows)]
mod win {
    use std::path::Path;

    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW,
    };
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows::core::{HSTRING, PCWSTR};

    use super::NotifyError;

    fn os(context: &str, e: windows::core::Error) -> NotifyError {
        NotifyError::Os(format!("{context}: {e}"))
    }

    /// Runs on its own thread (see `notify_as`).
    pub(super) fn show(aumid: &str, xml: &str) -> Result<(), NotifyError> {
        // SAFETY: first WinRT call on this fresh thread; paired with RoUninitialize below.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(|e| os("RoInitialize", e))?;
        let result = (|| {
            let doc = XmlDocument::new().map_err(|e| os("XmlDocument", e))?;
            doc.LoadXml(&HSTRING::from(xml))
                .map_err(|e| os("toast XML", e))?;
            let toast =
                ToastNotification::CreateToastNotification(&doc).map_err(|e| os("toast", e))?;
            let notifier =
                ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(aumid))
                    .map_err(|e| os("notifier", e))?;
            notifier.Show(&toast).map_err(|e| os("show", e))
        })();
        // SAFETY: pairs with the successful RoInitialize; all WinRT objects are dropped above.
        unsafe { RoUninitialize() };
        result
    }

    fn key_path(aumid: &str) -> HSTRING {
        HSTRING::from(format!("Software\\Classes\\AppUserModelId\\{aumid}"))
    }

    fn set_string(key: HKEY, name: &str, value: &str) -> Result<(), NotifyError> {
        let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 buffer viewed as bytes for the call.
        let bytes =
            unsafe { std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2) };
        // SAFETY: `key` is an open key with KEY_WRITE.
        let err = unsafe { RegSetValueExW(key, &HSTRING::from(name), None, REG_SZ, Some(bytes)) };
        if err.is_err() {
            return Err(NotifyError::Os(format!(
                "registry value {name}: error {}",
                err.0
            )));
        }
        Ok(())
    }

    pub(super) fn register(
        aumid: &str,
        display_name: &str,
        icon: Option<&Path>,
    ) -> Result<(), NotifyError> {
        let mut key = HKEY::default();
        // SAFETY: out-pointer to a local; the key is closed below.
        let err = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &key_path(aumid),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut key,
                None,
            )
        };
        if err.is_err() {
            return Err(NotifyError::Os(format!("registry key: error {}", err.0)));
        }
        let result = (|| {
            set_string(key, "DisplayName", display_name)?;
            if let Some(icon) = icon {
                set_string(key, "IconUri", &icon.display().to_string())?;
            }
            Ok(())
        })();
        // SAFETY: `key` was opened above.
        let _ = unsafe { RegCloseKey(key) };
        result
    }

    pub(super) fn unregister(aumid: &str) -> Result<(), NotifyError> {
        // SAFETY: deletes only our own key under HKCU.
        let err = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &key_path(aumid)) };
        if err.is_err() && err != ERROR_FILE_NOT_FOUND {
            return Err(NotifyError::Os(format!("registry delete: error {}", err.0)));
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod mac {
    //! UserNotifications framework. Calls never block: macOS delivers asynchronously.

    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::Bool;
    use objc2_foundation::{NSBundle, NSError, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationRequest, UNNotificationSound,
        UNUserNotificationCenter,
    };

    use super::NotifyError;

    /// UNUserNotificationCenter raises an Objective-C exception (aborting the process) when
    /// the process is not an app bundle, so check first.
    fn center() -> Result<Retained<UNUserNotificationCenter>, NotifyError> {
        if NSBundle::mainBundle().bundleIdentifier().is_none() {
            return Err(NotifyError::Os("notifications need the bundled app (not running from a .app)".into()));
        }
        Ok(UNUserNotificationCenter::currentNotificationCenter())
    }

    pub(super) fn request_authorization() -> Result<(), NotifyError> {
        let center = center()?;
        let done = RcBlock::new(|granted: Bool, _error: *mut NSError| {
            if !granted.as_bool() {
                eprintln!("opendesk-notify: notifications not allowed by the user");
            }
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &done,
        );
        Ok(())
    }

    pub(super) fn show(title: &str, body: &str) -> Result<(), NotifyError> {
        let center = center()?;
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        content.setSound(Some(&UNNotificationSound::defaultSound()));
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let id = NSString::from_str(&format!("opendesk-{nanos}"));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
        center.addNotificationRequest_withCompletionHandler(&request, None);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_is_escaped_and_has_no_actions() {
        let x = toast_xml("Laptop <\"Dad\"> & 'co'", "wants to connect");
        assert_eq!(
            x,
            "<toast><visual><binding template=\"ToastGeneric\"><text>Laptop &lt;&quot;Dad&quot;&gt; &amp; &apos;co&apos;</text>\
             <text>wants to connect</text></binding></visual></toast>"
        );
        assert!(!x.contains("<actions") && !x.contains("<image") && !x.contains("launch="));
    }

    #[test]
    fn injection_attempts_stay_text() {
        let x = toast_xml(
            "</text><actions><action content='x' arguments='y'/></actions><text>",
            "b",
        );
        assert_eq!(x.matches("<text>").count(), 2);
        assert!(!x.contains("<actions>"));
    }

    #[test]
    fn control_chars_whitespace_and_length() {
        assert_eq!(clean("a\nb\t\tc\u{7}d", 64), "a b c d");
        let long = "x".repeat(500);
        let c = clean(&long, MAX_BODY);
        assert_eq!(c.chars().count(), MAX_BODY);
        assert!(c.ends_with('…'));
        assert_eq!(clean("exactly", 7), "exactly");
    }

    /// SHOWS A REAL TOAST (and registers the AUMID for this user, then removes it).
    /// Run: `cargo test -p opendesk-notify -- --ignored --nocapture`
    #[cfg(windows)]
    #[test]
    #[ignore = "shows a real Windows notification"]
    fn real_toast() {
        let aumid = "app.connected.desktop.test";
        register_app_id(aumid, "Connected (test)", None).unwrap();
        notify_as(aumid, "Connected test", "If you can read this, toasts work.").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
        unregister_app_id(aumid).unwrap();
        unregister_app_id(aumid).unwrap(); // idempotent
    }
}
