//! simee's state directory, for the layers under `sim-api` that need it (the Xcode pin is read by
//! every process that finds Xcode, #866). `sim_api::state_dir` is this.

use std::path::PathBuf;
use std::sync::OnceLock;

static STATE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// simee's state directory: the folder [`use_state_dir`] gave this process, else
/// `$SIMEE_STATE_DIR`, else [`user_state_dir`].
pub fn state_dir() -> Option<PathBuf> {
    STATE_DIR.get().cloned().or_else(user_state_dir)
}

/// The user's state directory, as `$SIMEE_STATE_DIR` and the home directory say, whatever this
/// process was given instead: `~/Library/Application Support/simee` on macOS,
/// `%LOCALAPPDATA%\simee` on Windows (local, not roaming: recordings and the perf store are large
/// and machine-specific; `HOME` isn't consulted there) and `$XDG_STATE_HOME/simee` (or
/// `~/.local/state/simee`) elsewhere.
pub fn user_state_dir() -> Option<PathBuf> {
    let env = |k: &str| std::env::var_os(k);
    let host = if cfg!(windows) {
        Host::Windows
    } else if cfg!(target_os = "macos") {
        Host::MacOs
    } else {
        Host::Other
    };
    user_state_dir_from(env("SIMEE_STATE_DIR"), env("HOME"), env("XDG_STATE_HOME"), env("LOCALAPPDATA"), host)
}

/// Which host's rule [`user_state_dir_from`] applies (a parameter so every host tests all three).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Host {
    MacOs,
    Windows,
    Other,
}

fn user_state_dir_from(
    state: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
    xdg: Option<std::ffi::OsString>,
    local_app_data: Option<std::ffi::OsString>,
    host: Host,
) -> Option<PathBuf> {
    if let Some(dir) = state.filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if host == Host::Windows {
        return local_app_data.filter(|d| !d.is_empty()).map(|d| PathBuf::from(d).join("simee"));
    }
    let home = home.filter(|h| !h.is_empty()).map(PathBuf::from);
    if host == Host::MacOs {
        return home.map(|h| h.join("Library/Application Support/simee"));
    }
    xdg.filter(|d| !d.is_empty()).map(PathBuf::from).or_else(|| home.map(|h| h.join(".local/state"))).map(|d| d.join("simee"))
}

/// Makes `dir` this process's state directory. The first call wins; a later one naming another
/// directory is an error naming the one in use.
pub fn use_state_dir(dir: PathBuf) -> Result<(), PathBuf> {
    match STATE_DIR.set(dir) {
        Ok(()) => Ok(()),
        Err(dir) => match STATE_DIR.get() {
            Some(set) if *set == dir => Ok(()),
            Some(set) => Err(set.clone()),
            None => Err(dir),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(state: Option<&str>, home: Option<&str>, xdg: Option<&str>, local: Option<&str>, host: Host) -> Option<PathBuf> {
        user_state_dir_from(state.map(Into::into), home.map(Into::into), xdg.map(Into::into), local.map(Into::into), host)
    }

    #[test]
    fn the_environment_then_the_platform_default() {
        assert_eq!(d(Some("/s"), Some("/h"), None, None, Host::MacOs), Some("/s".into()));
        assert_eq!(d(Some(""), Some("/h"), None, None, Host::MacOs), Some("/h/Library/Application Support/simee".into()));
        assert_eq!(d(None, Some("/h"), Some("/x"), None, Host::Other), Some("/x/simee".into()));
        assert_eq!(d(None, Some("/h"), None, None, Host::Other), Some("/h/.local/state/simee".into()));
        assert_eq!(d(None, None, None, None, Host::Other), None);
    }

    #[test]
    fn windows_uses_local_app_data_and_ignores_home() {
        let local = PathBuf::from("C:\\Users\\u\\AppData\\Local").join("simee");
        assert_eq!(d(None, None, None, Some("C:\\Users\\u\\AppData\\Local"), Host::Windows), Some(local.clone()), "no HOME needed");
        // Git Bash sets HOME and XDG_STATE_HOME; neither moves the state.
        assert_eq!(d(None, Some("/c/Users/u"), Some("/x"), Some("C:\\Users\\u\\AppData\\Local"), Host::Windows), Some(local));
        // SIMEE_STATE_DIR still overrides; an empty one doesn't.
        assert_eq!(d(Some("D:\\simee"), None, None, Some("C:\\L"), Host::Windows), Some("D:\\simee".into()));
        assert_eq!(d(Some(""), None, None, Some("C:\\L"), Host::Windows), Some(PathBuf::from("C:\\L").join("simee")));
        // Nothing to name: no directory, never one under HOME.
        assert_eq!(d(None, Some("/h"), None, None, Host::Windows), None);
        assert_eq!(d(None, None, None, Some(""), Host::Windows), None);
        // The other hosts ignore LOCALAPPDATA.
        assert_eq!(d(None, Some("/h"), None, Some("C:\\L"), Host::MacOs), Some("/h/Library/Application Support/simee".into()));
    }
}
