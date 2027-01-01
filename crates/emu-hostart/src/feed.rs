//! The way to an app that stays (#5838): its steps go to it one JSON line at a time through a pipe that is its process's
//! standard input, and what it did is read from the results file it appends to, as far as that is written. The process ends
//! by itself once this end of the pipe is closed, as it is when this process ends, however it does.

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::time::Duration;

use sim_core::child_wait::Pace;

use crate::launch;

/// How often a wait looks, at the least.
const LOOK: Duration = Duration::from_millis(5);

/// A pipe: the end an app reads, and the one that is written here.
///
/// On a Mac it is made and then marked as not for children. No app is started in between, which could hold another's pipe
/// open after this process has gone.
pub fn pipe() -> std::io::Result<(File, File)> {
    let _one = launch::starting();
    let (theirs, ours) = std::io::pipe()?;
    #[cfg(unix)]
    {
        // An app that reads nothing doesn't hold the call that writes to it ([`send`]).
        rustix::fs::fcntl_setfl(&ours, rustix::fs::OFlags::NONBLOCK)?;
        Ok((File::from(std::os::fd::OwnedFd::from(theirs)), File::from(std::os::fd::OwnedFd::from(ours))))
    }
    #[cfg(windows)]
    Ok((File::from(std::os::windows::io::OwnedHandle::from(theirs)), File::from(std::os::windows::io::OwnedHandle::from(ours))))
}

/// Writes `line` and its end to the app, unless `stop` says so first. The answer is whether all of it went.
pub fn send(mut to: &File, line: &str, stop: &dyn Fn() -> bool) -> std::io::Result<bool> {
    let line = format!("{line}\n");
    let mut rest = line.as_bytes();
    let pace = Pace::new(LOOK);
    while !rest.is_empty() {
        match to.write(rest) {
            Ok(n) => rest = &rest[n..],
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if stop() {
                    return Ok(false);
                }
                pace.rest();
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

/// A results file, read a line at a time while it is written.
pub struct Results {
    path: PathBuf,
    /// Opened once it is there, and only once: the app can put another file in its place.
    file: Option<File>,
    have: Vec<u8>,
    /// How much of `have` has no line's end in it.
    looked: usize,
    left: u64,
}

/// The most of one that is read: the app writes what it likes.
const MAX_RESULTS: u64 = 256 << 20;

impl Results {
    pub fn at(path: PathBuf) -> Results {
        Results { path, file: None, have: Vec::new(), looked: 0, left: MAX_RESULTS }
    }

    /// The next whole line that is there, without its end. An error is one for good.
    pub fn line(&mut self) -> std::io::Result<Option<String>> {
        loop {
            if let Some(n) = self.have[self.looked..].iter().position(|b| *b == b'\n') {
                let rest = self.have.split_off(self.looked + n + 1);
                let line = std::mem::replace(&mut self.have, rest);
                self.looked = 0;
                return Ok(Some(String::from_utf8_lossy(&line[..line.len() - 1]).into_owned()));
            }
            self.looked = self.have.len();
            if self.file.is_none() {
                match launch::open_plain(&self.path) {
                    Ok(f) => self.file = Some(f),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                    Err(e) => return Err(e),
                }
            }
            let Some(file) = &self.file else { return Ok(None) };
            if self.left == 0 {
                return Err(std::io::Error::other(format!("it wrote more than {} MB of results", MAX_RESULTS >> 20)));
            }
            let n = file.take(self.left.min(1 << 20)).read_to_end(&mut self.have)?;
            if n == 0 {
                return Ok(None);
            }
            self.left -= n as u64;
        }
    }

    /// Waits until `done` says so of a line, which each goes to, or `stop` says so after all that is there was read.
    pub fn until(&mut self, mut done: impl FnMut(String) -> bool, stop: &mut dyn FnMut() -> bool) -> std::io::Result<()> {
        let pace = Pace::new(LOOK);
        loop {
            // Asked first: what an app wrote before it ended is read still.
            let over = stop();
            while let Some(line) = self.line()? {
                if done(line) {
                    return Ok(());
                }
            }
            if over {
                return Ok(());
            }
            pace.rest();
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::cell::Cell;
    use std::io::{BufRead as _, BufReader};

    use sim_core::scratch::Scratch;

    use super::*;

    #[test]
    fn lines_come_whole_as_they_are_written() {
        let dir = Scratch::new("emu-hostart-feed");
        let path = dir.join("results.jsonl");
        let mut results = Results::at(path.clone());
        assert_eq!(results.line().expect("nothing yet"), None);
        let mut f = File::create(&path).expect("a file");
        f.write_all(b"one\ntw").expect("written");
        assert_eq!(results.line().expect("read").as_deref(), Some("one"));
        assert_eq!(results.line().expect("read"), None);
        f.write_all(b"o\n\nthree\n").expect("written");
        let mut seen = Vec::new();
        results
            .until(
                |l| {
                    seen.push(l);
                    seen.len() == 2
                },
                &mut || false,
            )
            .expect("read");
        assert_eq!(seen, ["two", ""]);
        // What was written before the end is read after it.
        results
            .until(
                |l| {
                    seen.push(l);
                    false
                },
                &mut || true,
            )
            .expect("read");
        assert_eq!(seen[2], "three");
    }

    #[test]
    fn a_link_in_the_results_place_is_an_error() {
        let dir = Scratch::new("emu-hostart-feed");
        let path = dir.join("results.jsonl");
        std::os::unix::fs::symlink("/etc/hosts", &path).expect("a link");
        assert!(Results::at(path).line().is_err());
    }

    #[test]
    fn a_file_without_an_end_is_read_to_a_limit() {
        let dir = Scratch::new("emu-hostart-feed");
        let path = dir.join("results.jsonl");
        std::fs::write(&path, [b'x'; 10]).expect("a file");
        let mut results = Results { left: 8, ..Results::at(path) };
        assert!(results.line().expect_err("too much").to_string().contains("more than"));
    }

    #[test]
    fn a_line_goes_through_and_an_app_that_reads_nothing_holds_nobody() {
        let (theirs, ours) = pipe().expect("a pipe");
        assert!(send(&ours, r#"{"do":"observe"}"#, &|| false).expect("sent"));
        let mut line = String::new();
        BufReader::new(&theirs).read_line(&mut line).expect("read");
        assert_eq!(line, "{\"do\":\"observe\"}\n");
        let asked = Cell::new(0);
        let much = "x".repeat(1 << 20);
        let went = send(&ours, &much, &|| {
            asked.set(asked.get() + 1);
            asked.get() > 2
        });
        assert!(!went.expect("stopped"));
        drop(theirs);
        assert!(send(&ours, "gone", &|| false).is_err());
    }
}
