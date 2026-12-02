//! simee's state directory as the window uses it (#1565, #1566): the saved finishes and
//! environments the 3D view reads and the look panel writes live there, beside what the API it
//! serves keeps (parked ledgers, the tooling policy, thumbnails).
//!
//! - A live window resolves `sim_api::state_dir()`: the user's.
//! - A headless run (`--snap`, `--tree`, `--script`, `--video`, `--list-scenes`) gets a private,
//!   empty folder of its own unless `SIMEE_STATE_DIR` names one ([`isolate_headless`]), so a scene
//!   renders the same on every host and a scripted click never changes the user's saved looks.
//! - A test build turns on sim-api's `isolated-state` (the dev-dependency), so nothing the process
//!   calls resolves the user's directory; the window's own reads ([`get`]) resolve none unless the
//!   test names a folder for its thread (`for_test`), so tests never see each other's files either.
//!
//! The desktop reads the state directory only through [`get`] (a test fails otherwise).

use std::ffi::OsString;
use std::path::PathBuf;

/// The state directory, if there is one.
#[cfg(not(test))]
pub fn get() -> Option<PathBuf> {
    sim_api::state_dir()
}

/// The state directory: in a test, the folder `for_test` named on this thread, else none.
#[cfg(test)]
pub fn get() -> Option<PathBuf> {
    TEST_DIR.with(|d| d.borrow().clone())
}

/// Whether a run uses a private state directory: a headless one that wasn't given one.
fn wants_private(headless: bool, given: Option<&OsString>) -> bool {
    headless && given.is_none_or(|d| d.is_empty())
}

/// Gives a headless run (`headless`) that `SIMEE_STATE_DIR` (`given`) names no directory for a
/// new private one, for the window and every API call it makes; the directory, or none for a run
/// that keeps the user's. An error when it can't be made: the caller stops rather than fall back
/// to the user's.
pub fn isolate_headless(headless: bool, given: Option<OsString>) -> std::io::Result<Option<PathBuf>> {
    if !wants_private(headless, given.as_ref()) {
        return Ok(None);
    }
    let dir = sim_api::private_state_dir("desktop-headless")?;
    sim_api::use_state_dir(dir.clone())
        .map_err(|set| std::io::Error::other(format!("the state directory is already {}", set.display())))?;
    Ok(Some(dir))
}

#[cfg(test)]
thread_local! {
    /// A test's state directory: per thread, as tests run in parallel and process env is shared.
    static TEST_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Points [`get`] at `dir` on this thread until the guard drops.
#[cfg(test)]
pub fn for_test(dir: impl Into<PathBuf>) -> TestDir {
    let before = TEST_DIR.with(|d| d.replace(Some(dir.into())));
    TestDir(before)
}

/// [`for_test`]'s guard: puts back what the thread resolved before.
#[cfg(test)]
pub struct TestDir(Option<PathBuf>);

#[cfg(test)]
impl Drop for TestDir {
    fn drop(&mut self) {
        let before = self.0.take();
        TEST_DIR.with(|d| *d.borrow_mut() = before);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whatever `SIMEE_STATE_DIR` and `HOME` say, sim-api resolves a private folder in this test
    /// build, never the user's: the dev-dependency's `isolated-state` is on. Every API call the
    /// window makes in a test (finish, environment, park, tooling) resolves through it.
    #[test]
    fn the_api_never_resolves_the_users_state_dir_in_a_test() {
        let dir = sim_api::state_dir().expect("a private state dir");
        assert_ne!(Some(&dir), sim_api::user_state_dir().as_ref(), "the user's: is `isolated-state` on?");
        assert!(dir.starts_with(std::env::temp_dir()), "{}", dir.display());
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        assert!(name.starts_with("simee-state-"), "{name}");
    }

    /// A headless run that `SIMEE_STATE_DIR` names nothing for gets a private, empty folder, and
    /// every API call then resolves it; a live window, or a run given a directory, keeps the user's.
    #[test]
    fn a_headless_run_gets_a_private_state_dir_unless_one_is_given() {
        assert!(!wants_private(false, None), "a live window");
        assert!(!wants_private(true, Some(&OsString::from("/tmp/mine"))), "SIMEE_STATE_DIR given");
        assert!(wants_private(true, Some(&OsString::new())), "an empty one names nothing");
        assert_eq!(isolate_headless(false, None).expect("live"), None);
        assert_eq!(isolate_headless(true, Some("/tmp/mine".into())).expect("given"), None);
        let dir = isolate_headless(true, None).expect("made").expect("private");
        assert_eq!(sim_api::state_dir(), Some(dir.clone()), "the API resolves it too");
        assert_eq!(std::fs::read_dir(&dir).expect("listed").count(), 0, "nothing saved in it");
        assert_ne!(Some(&dir), sim_api::user_state_dir().as_ref());
    }

    /// `for_test` names a folder for its own thread alone, until its guard drops.
    #[test]
    fn for_test_names_a_folder_for_its_thread_alone() {
        assert_eq!(get(), None);
        let dir = std::env::temp_dir().join("simee-desktop-state-dir-test");
        {
            let _dir = for_test(&dir);
            assert_eq!(get(), Some(dir.clone()));
            assert_eq!(std::thread::spawn(get).join().expect("thread"), None, "another thread's stays none");
        }
        assert_eq!(get(), None, "the guard puts it back");
    }

    /// The desktop names sim-api's state directory functions only here: a read elsewhere would skip
    /// a test's per-thread folder, and a second `use_state_dir` would fight [`isolate_headless`].
    #[test]
    fn only_the_seam_names_the_state_dir_functions() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let names = [concat!("sim_api::", "state_dir"), concat!("sim_api::", "user_state_dir"), concat!("sim_api::", "use_state_dir")];
        let mut stack = vec![src];
        let mut found = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("src dir") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("state_dir.rs") {
                    let text = std::fs::read_to_string(&path).expect("source");
                    let line_of = |at: usize| text[..at].matches('\n').count() + 1;
                    // A path to one.
                    for name in names {
                        found.extend(text.match_indices(name).map(|(at, _)| format!("{}:{}", path.display(), line_of(at))));
                    }
                    // An import of one, on however many lines (`use sim_api::{state_dir, …};`).
                    for (at, _) in text.match_indices("use sim_api") {
                        let statement = text[at..].split(';').next().unwrap_or_default();
                        if statement.contains("state_dir") {
                            found.push(format!("{}:{}", path.display(), line_of(at)));
                        }
                    }
                }
            }
        }
        assert!(found.is_empty(), "call crate::state_dir::get() instead of sim-api's state_dir functions at {found:?}");
    }
}
