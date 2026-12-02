//! simee's state directory as the window uses it (#1565): the saved finishes and environments the
//! 3D view reads and the look panel writes live there. The app resolves `sim_api::state_dir()`; a
//! test resolves none, unless it names its own folder for its thread ([`for_test`]), so no test
//! reads or writes the developer's saved looks and every one passes or fails the same on any host.
//! Every read of the state directory in the desktop goes through [`get`] (a test fails otherwise).

use std::path::PathBuf;

/// The state directory, if there is one.
#[cfg(not(test))]
pub fn get() -> Option<PathBuf> {
    sim_api::state_dir()
}

/// The state directory: in a test, the folder [`for_test`] named on this thread, else none.
#[cfg(test)]
pub fn get() -> Option<PathBuf> {
    TEST_DIR.with(|d| d.borrow().clone())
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

    /// A test resolves no state directory, whatever `SIMEE_STATE_DIR` or `HOME` say, on its own
    /// thread and on any thread it starts; [`for_test`] names one for its thread alone.
    #[test]
    fn a_test_never_resolves_the_real_state_dir() {
        assert_eq!(get(), None);
        assert_eq!(std::thread::spawn(get).join().expect("thread"), None);
        let dir = std::env::temp_dir().join("simee-desktop-state-dir-test");
        {
            let _dir = for_test(&dir);
            assert_eq!(get(), Some(dir.clone()));
            assert_eq!(std::thread::spawn(get).join().expect("thread"), None, "another thread's stays none");
        }
        assert_eq!(get(), None, "the guard puts it back");
    }

    /// Nothing in the desktop asks `sim_api` for the state directory itself: a direct call would
    /// read the developer's own in a test.
    #[test]
    fn every_state_dir_read_goes_through_the_seam() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![src];
        let mut direct = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("src dir") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("state_dir.rs") {
                    let text = std::fs::read_to_string(&path).expect("source");
                    if text.contains(concat!("sim_api::", "state_dir(")) {
                        direct.push(path.display().to_string());
                    }
                }
            }
        }
        assert!(direct.is_empty(), "call crate::state_dir::get() instead of sim_api::state_dir() in {direct:?}");
    }
}
