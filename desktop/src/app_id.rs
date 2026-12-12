//! The process's explicit AppUserModelID (#2011), so the taskbar button, pinned shortcuts, the jump
//! list and notifications group under one identity. The Start Menu shortcut in
//! `packaging/windows/simee.wxs` carries the same ID. One of the modules allowed to use `unsafe`
//! (the other is `surface.rs`): the shell call takes a raw wide-string pointer.

#![allow(unsafe_code)]

/// The ID the process and the MSI's shortcut share; a test reads the `.wxs` for it.
pub const APP_USER_MODEL_ID: &str = "dev.simee.desktop";

/// `id` as a NUL-terminated UTF-16 string, the form the shell takes.
fn wide(id: &str) -> Vec<u16> {
    id.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Sets the process's AppUserModelID. Call it before the first window exists. A failure is
/// reported, not fatal: the app still runs, grouped by its exe path.
#[cfg(target_os = "windows")]
pub fn set() -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    let id = wide(APP_USER_MODEL_ID);
    // SAFETY: `id` is a NUL-terminated UTF-16 string that outlives the call, which copies it.
    let hr = unsafe { SetCurrentProcessExplicitAppUserModelID(id.as_ptr()) };
    if hr < 0 { Err(format!("HRESULT {hr:#010x}")) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_id_is_a_valid_app_user_model_id() {
        // Documented limits: at most 128 characters, no spaces, dot-separated segments.
        assert!(APP_USER_MODEL_ID.len() <= 128 && !APP_USER_MODEL_ID.contains(' '));
        assert!(APP_USER_MODEL_ID.split('.').count() >= 2);
    }

    #[test]
    fn wide_is_nul_terminated_utf16() {
        let w = wide("dev.simee");
        assert_eq!(w.len(), 10);
        assert_eq!(w.last(), Some(&0));
        assert_eq!(String::from_utf16(&w[..9]).unwrap(), "dev.simee");
    }

    #[test]
    fn the_msi_shortcut_carries_the_same_id() {
        let wxs = include_str!("../../packaging/windows/simee.wxs");
        assert!(wxs.contains("{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, 5"), "System.AppUserModel.ID property key");
        assert!(wxs.contains(&format!("Value=\"{APP_USER_MODEL_ID}\"")));
    }
}
