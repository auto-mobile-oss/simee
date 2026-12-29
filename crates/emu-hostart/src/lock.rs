//! A lock file two calls take in turn, of one process or of several: the module whose reports Gradle
//! writes, and the framework cache of one system image.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::{Error, Result};

const POLL: Duration = Duration::from_millis(50);

/// The lock, held until it is dropped (or the process ends).
#[derive(Debug)]
pub struct Lock(File);

impl Drop for Lock {
    /// Closing the file isn't enough: a process that is being started on another thread has a copy of it for a moment, and
    /// with it the lock.
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Takes the lock at `path`, whose file and directory are made if missing and never removed: another
/// call may hold a removed one. `waiting` is called once when someone else has it.
pub fn take(path: &Path, timeout: Duration, waiting: &dyn Fn(), canceled: &dyn Fn() -> bool) -> Result<Lock> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(Error::io(dir))?;
    }
    let file = OpenOptions::new().create(true).truncate(false).write(true).open(path).map_err(Error::io(path))?;
    let started = Instant::now();
    let mut said = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Lock(file)),
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(Error::io(path)(e)),
        }
        if !std::mem::replace(&mut said, true) {
            waiting();
        }
        if canceled() {
            return Err(Error::Setup("canceled while waiting for another call".into()));
        }
        if started.elapsed() >= timeout {
            return Err(Error::Setup(format!("another call has held {} for {} s", path.display(), timeout.as_secs())));
        }
        std::thread::sleep(POLL);
    }
}

/// The lock at `path` if nobody has it, without waiting. Its directory has to be there.
pub fn try_take(path: &Path) -> Result<Option<Lock>> {
    let file = OpenOptions::new().create(true).truncate(false).write(true).open(path).map_err(Error::io(path))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Lock(file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(Error::io(path)(e)),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn a_second_taker_waits_until_the_first_lets_go() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-lock");
        let path = dir.join("made/one.lock");
        let long = Duration::from_secs(20);
        let first = take(&path, long, &|| panic!("nobody has it"), &|| false).expect("free");
        let said = Cell::new(0);
        let e = take(&path, Duration::ZERO, &|| said.set(said.get() + 1), &|| false).expect_err("held").to_string();
        assert!(e.contains("another call has held") && said.get() == 1, "{e}");
        assert!(take(&path, long, &|| {}, &|| true).expect_err("canceled").to_string().contains("canceled"));
        // Let go of while the second waits.
        let first = Cell::new(Some(first));
        take(&path, long, &|| drop(first.take()), &|| false).expect("its turn");
    }

    #[test]
    fn it_is_let_go_of_though_a_starting_process_has_its_file() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-lock-copy");
        let path = dir.join("one.lock");
        let free = || panic!("it was let go of");
        let first = take(&path, Duration::ZERO, &free, &|| false).expect("free");
        let _copy = first.0.try_clone().expect("a copy, as a fork makes");
        drop(first);
        take(&path, Duration::ZERO, &free, &|| false).expect("free again");
    }
}
