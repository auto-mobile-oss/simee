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
/// process was given instead: `~/Library/Application Support/simee` on macOS and
/// `$XDG_STATE_HOME/simee` (or `~/.local/state/simee`) elsewhere.
pub fn user_state_dir() -> Option<PathBuf> {
    user_state_dir_from(
        std::env::var_os("SIMEE_STATE_DIR"),
        std::env::var_os("HOME"),
        std::env::var_os("XDG_STATE_HOME"),
        cfg!(target_os = "macos"),
    )
}

fn user_state_dir_from(
    state: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
    xdg: Option<std::ffi::OsString>,
    macos: bool,
) -> Option<PathBuf> {
    if let Some(dir) = state.filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let home = home.filter(|h| !h.is_empty()).map(PathBuf::from);
    if macos {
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

    fn o(s: &str) -> Option<std::ffi::OsString> {
        Some(s.into())
    }

    #[test]
    fn the_environment_then_the_platform_default() {
        assert_eq!(user_state_dir_from(o("/s"), o("/h"), None, true), Some("/s".into()));
        assert_eq!(user_state_dir_from(o(""), o("/h"), None, true), Some("/h/Library/Application Support/simee".into()));
        assert_eq!(user_state_dir_from(None, o("/h"), o("/x"), false), Some("/x/simee".into()));
        assert_eq!(user_state_dir_from(None, o("/h"), None, false), Some("/h/.local/state/simee".into()));
        assert_eq!(user_state_dir_from(None, None, None, false), None);
    }
}
