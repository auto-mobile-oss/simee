//! simee's state directory as the window uses it (#1565, #1566): the saved finishes and
//! environments the 3D view reads and the look panel writes live there, beside what the API it
//! serves keeps (parked ledgers, the tooling policy, thumbnails).
//!
//! - A live window resolves `sim_api::state_dir()`: the user's.
//! - A headless run (`--snap`, `--tree`, `--script`, `--video`, `--list-scenes`) gets a private,
//!   empty folder of its own unless `SIMEE_STATE_DIR` names one ([`isolate_headless`]), so a scene
//!   renders the same on every host and a scripted click never changes the user's saved looks.
//! - A test gives sim-api a private folder for the whole process (`tests::isolate`, which every
//!   test window's `init()` calls), so nothing the window calls resolves the user's directory; the
//!   window's own reads ([`get`]) resolve none unless the test names a folder for its thread
//!   (`for_test`), so tests never see each other's files either.
//!
//! Only these two make a run private: `isolate_headless` (headless runs alone) and the test
//! setup, which exists only in test builds. The desktop names sim-api's state directory
//! functions nowhere else (a test fails otherwise).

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
/// new private one, for the window and every API call it makes; the folder's guard (it goes when
/// dropped), or none for a run that keeps the user's. An error when it can't be made: the caller
/// stops rather than fall back to the user's.
pub fn isolate_headless(headless: bool, given: Option<OsString>) -> std::io::Result<Option<sim_api::PrivateStateDir>> {
    isolate_with(headless, given, sim_api::use_state_dir)
}

/// [`isolate_headless`], handing the folder to `install` (sim-api's, or a test's recorder).
fn isolate_with(
    headless: bool,
    given: Option<OsString>,
    install: impl FnOnce(PathBuf) -> Result<(), PathBuf>,
) -> std::io::Result<Option<sim_api::PrivateStateDir>> {
    if !wants_private(headless, given.as_ref()) {
        return Ok(None);
    }
    let dir = sim_api::private_state_dir("desktop-headless")?;
    install(dir.path().to_owned()).map_err(|set| std::io::Error::other(format!("the state directory is already {}", set.display())))?;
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
pub mod tests {
    use super::*;

    /// The test process's private state directory: made once, and given to sim-api.
    static ISOLATED: std::sync::OnceLock<sim_api::PrivateStateDir> = std::sync::OnceLock::new();

    /// Gives sim-api this test process's private state directory, once (`init()` calls it, so
    /// every test window has it). A static is never dropped: the next process that makes a
    /// private directory removes this one once this process is gone.
    pub fn isolate() {
        ISOLATED.get_or_init(|| {
            let dir = sim_api::private_state_dir("desktop-tests").expect("a private state dir for the tests");
            sim_api::use_state_dir(dir.path().to_owned()).expect("the tests' state dir is the first");
            // The performance store too, with the recordings in it: noting input asks it who records a device.
            sim_api::use_perf_dir(dir.path().join("perf")).expect("the tests' perf store is the first");
            dir
        });
    }

    /// The test process's private state directory, as sim-api resolves it.
    pub fn api_dir() -> PathBuf {
        isolate();
        ISOLATED.get().map(|d| d.path().to_owned()).expect("isolated")
    }

    /// Whatever `SIMEE_STATE_DIR` and `HOME` say, a test window's API calls (finish, environment,
    /// park, tooling) resolve the test process's private folder, never the user's.
    #[test]
    fn a_test_window_never_resolves_the_users_state_dir() {
        let _ = crate::init();
        let dir = sim_api::state_dir().expect("a private state dir");
        assert_ne!(Some(&dir), sim_api::user_state_dir().as_ref(), "the user's: does init() isolate?");
        assert!(dir.starts_with(std::env::temp_dir()), "{}", dir.display());
        let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        assert!(name.starts_with("simee-state-desktop-tests-"), "{name}");
        // Nor the user's performance store: it is the private folder's, and set for good.
        let other = std::env::temp_dir().join("not-the-tests-perf");
        assert_eq!(sim_api::use_perf_dir(other), Err(dir.join("perf")), "the perf store is the private folder's");
    }

    /// A headless run that `SIMEE_STATE_DIR` names nothing for gets a private, empty folder for
    /// its API, gone when its guard drops; a live window, or a run given a directory, keeps the
    /// user's and installs nothing. (The installer is a recorder: the process's own stays as is.)
    #[test]
    fn a_headless_run_gets_a_private_state_dir_unless_one_is_given() {
        assert!(!wants_private(false, None), "a live window");
        assert!(!wants_private(true, Some(&OsString::from("/tmp/mine"))), "SIMEE_STATE_DIR given");
        assert!(wants_private(true, Some(&OsString::new())), "an empty one names nothing");
        let refuse = |_: PathBuf| -> Result<(), PathBuf> { panic!("nothing is installed") };
        assert!(isolate_with(false, None, refuse).expect("live").is_none());
        assert!(isolate_with(true, Some("/tmp/mine".into()), refuse).expect("given").is_none());
        let mut installed = None;
        let dir = isolate_with(true, None, |d| {
            installed = Some(d);
            Ok(())
        })
        .expect("made")
        .expect("private");
        assert_eq!(installed.as_deref(), Some(dir.path()), "the API gets the folder");
        assert_eq!(std::fs::read_dir(dir.path()).expect("listed").count(), 0, "nothing saved in it");
        let path = dir.path().to_owned();
        drop(dir);
        assert!(!path.exists(), "the run's end removes it");
        assert!(isolate_with(true, None, Err).is_err(), "a refused folder is an error, not the user's");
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
    /// a test's per-thread folder, and a `use_state_dir` elsewhere could make a live window's state
    /// private (only a headless run's, or a test's, may be).
    #[test]
    fn only_the_seam_names_the_state_dir_functions() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let names = [
            concat!("sim_api::", "state_dir"),
            concat!("sim_api::", "user_state_dir"),
            concat!("sim_api::", "use_state_dir"),
            concat!("sim_api::", "private_state_dir"),
        ];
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
