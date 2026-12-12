//! The Android SDK location setting (#3863, slice of #2385): one folder saved in simee's state
//! directory, shared by every front end. `emu_avd::SdkChoice` weighs it after `ANDROID_HOME` and
//! `ANDROID_SDK_ROOT` and before the standard location. The file is
//! `<state dir>/android-sdk.json`: `{"sdk_root": "/path"}`.

use std::path::{Path, PathBuf};

/// The setting's file under the state directory.
pub const FILE: &str = "android-sdk.json";

/// What the saved setting says.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum SdkSetting {
    /// No file, or no folder in it: nothing is set.
    #[default]
    Unset,
    /// The saved folder (it may no longer exist).
    Folder(PathBuf),
    /// A file that exists but couldn't be read or parsed; the text says why.
    Unreadable(String),
}

/// The setting's file in `state_dir`.
pub fn path(state_dir: &Path) -> PathBuf {
    state_dir.join(FILE)
}

/// Reads the setting from `state_dir`. A missing file is [`SdkSetting::Unset`], never an error.
pub fn read(state_dir: &Path) -> SdkSetting {
    let file = path(state_dir);
    match std::fs::read_to_string(&file) {
        Ok(text) => parse(&text).unwrap_or_else(|e| SdkSetting::Unreadable(format!("{}: {e}", file.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SdkSetting::Unset,
        Err(e) => SdkSetting::Unreadable(format!("{}: {e}", file.display())),
    }
}

/// The setting the process's state directory holds ([`crate::state_dir::state_dir`]); unset when
/// there is no state directory.
pub fn read_current() -> SdkSetting {
    crate::state_dir::state_dir().map_or(SdkSetting::Unset, |d| read(&d))
}

fn parse(text: &str) -> Result<SdkSetting, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON ({e})"))?;
    let obj = v.as_object().ok_or("expected a JSON object")?;
    match obj.get("sdk_root") {
        None | Some(serde_json::Value::Null) => Ok(SdkSetting::Unset),
        Some(serde_json::Value::String(s)) if s.is_empty() => Ok(SdkSetting::Unset),
        Some(serde_json::Value::String(s)) => Ok(SdkSetting::Folder(PathBuf::from(s))),
        Some(_) => Err("`sdk_root` isn't a string".to_owned()),
    }
}

/// Saves `folder` (the caller has checked it is a directory), replacing any setting.
pub fn write(state_dir: &Path, folder: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(state_dir)?;
    let text = serde_json::json!({"sdk_root": folder.to_string_lossy()}).to_string() + "\n";
    let tmp = state_dir.join(format!(".{FILE}.{}", std::process::id()));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path(state_dir)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Removes the setting; `Ok(false)` when there was none.
pub fn clear(state_dir: &Path) -> std::io::Result<bool> {
    match std::fs::remove_file(path(state_dir)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("simee-sdk-setting-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_missing_file_is_unset() {
        assert_eq!(read(&temp("missing")), SdkSetting::Unset);
    }

    #[test]
    fn write_read_clear_round_trip() {
        let d = temp("round");
        write(&d, Path::new("/opt/sdk")).unwrap();
        assert_eq!(read(&d), SdkSetting::Folder(PathBuf::from("/opt/sdk")));
        write(&d, Path::new("/other")).unwrap();
        assert_eq!(read(&d), SdkSetting::Folder(PathBuf::from("/other")));
        assert!(clear(&d).unwrap());
        assert!(!clear(&d).unwrap());
        assert_eq!(read(&d), SdkSetting::Unset);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_file_that_cannot_be_parsed_is_unreadable_not_a_crash() {
        let d = temp("bad");
        std::fs::create_dir_all(&d).unwrap();
        for text in ["{not json", "[1]", r#"{"sdk_root": 3}"#] {
            std::fs::write(path(&d), text).unwrap();
            assert!(matches!(read(&d), SdkSetting::Unreadable(_)), "{text}");
        }
        std::fs::write(path(&d), r#"{"sdk_root": ""}"#).unwrap();
        assert_eq!(read(&d), SdkSetting::Unset);
        let _ = std::fs::remove_dir_all(&d);
    }
}
