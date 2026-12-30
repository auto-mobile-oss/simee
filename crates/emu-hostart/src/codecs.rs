//! The process that decodes video and sound for an app (#5702). An app's `MediaCodec` (`app/src/Codecs.kt`) asks for it over two
//! named pipes in the run's folder; it is started when the first request comes, so an app that plays nothing costs a
//! thread that sleeps. What it decodes is the app's, so it is confined as the app is, to a folder of its own that stays
//! empty: it reads and writes nothing but the two pipes, which this process opened for it.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::event::{PollFd, PollFlags, poll};
use rustix::fs::{FileType, Mode, OFlags};

use crate::app::Codecs;
use crate::sandbox::Sandbox;
use crate::{Error, Result, launch};

/// In a run's folder: the formats, a line each, for the app's list of codecs; what the app asks; what it is told.
pub(crate) const FORMATS: &str = "codecs.txt";
const ASKED: &str = "codecs.ask";
const SAID: &str = "codecs.say";

/// Runs `app` in `work` with `codecs` there for it. Pictures that can't be decoded are the app's to hear of, and never
/// end a run: the pipes then close.
pub(crate) fn beside<T>(codecs: Option<&Codecs<'_>>, sandbox: Option<&Sandbox>, work: &Path, app: impl FnOnce() -> Result<T>) -> Result<T> {
    let Some(codecs) = codecs.filter(|c| !c.formats.is_empty()) else { return app() };
    let list = work.join(FORMATS);
    std::fs::write(&list, codecs.formats.join("\n")).map_err(Error::io(&list))?;
    let (over, end) = std::io::pipe().map_err(Error::io(work))?;
    let ended = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            if let Err(e) = serve(codecs, sandbox, work, &over, &ended) {
                eprintln!("simee: the app gets no video or sound: {e}");
            }
        });
        let out = app();
        ended.store(true, Ordering::Release);
        // Its other end wakes who waits.
        drop(end);
        out
    })
}

fn serve(codecs: &Codecs<'_>, sandbox: Option<&Sandbox>, work: &Path, over: &std::io::PipeReader, ended: &AtomicBool) -> Result<()> {
    let (asked, said) = (work.join(ASKED), work.join(SAID));
    make(&[&asked, &said])?;
    let (asked, said) = (open(&asked)?, open(&said)?);
    let wait = |on: &[&dyn std::os::fd::AsFd]| -> Result<bool> {
        let mut fds: Vec<_> = on.iter().map(|f| PollFd::from_borrowed_fd(f.as_fd(), PollFlags::IN)).collect();
        while let Err(e) = poll(&mut fds, None) {
            if e != rustix::io::Errno::INTR {
                return Err(Error::io(work)(e.into()));
            }
        }
        Ok(fds.last().is_some_and(|f| !f.revents().is_empty()))
    };
    if wait(&[&asked, over])? {
        return Ok(());
    }
    let own = Folder::beside(work)?;
    let mut inner = Command::new(codecs.program);
    inner.args(codecs.args);
    let mut command = match sandbox {
        Some(sandbox) => sandbox.confine(&inner, &own.0, &[], &|| ended.load(Ordering::Acquire))?,
        None => inner,
    };
    command.stdin(asked).stdout(said).stderr(Stdio::null());
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().map_err(Error::io(codecs.program))?;
    // Holds the ends this process opened: with them gone, the app is told when the decoder ends.
    drop(command);
    let waited = wait(&[over]);
    launch::kill(&mut child);
    let _ = child.wait();
    waited.map(|_| ())
}

/// A folder next to a run's, where the app can't write; gone when this is.
struct Folder(PathBuf);

impl Folder {
    fn beside(work: &Path) -> Result<Folder> {
        let mut name = work.file_name().unwrap_or_default().to_owned();
        name.push("-codecs");
        let at = work.with_file_name(name);
        std::fs::create_dir(&at).map_err(Error::io(&at))?;
        Ok(Folder(at))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(target_os = "linux")]
fn make(pipes: &[&Path]) -> Result<()> {
    pipes.iter().try_for_each(|p| rustix::fs::mkfifoat(rustix::fs::CWD, *p, Mode::RUSR | Mode::WUSR).map_err(|e| Error::io(p)(e.into())))
}

/// rustix has no `mkfifo` for a Mac.
#[cfg(not(target_os = "linux"))]
fn make(pipes: &[&Path]) -> Result<()> {
    let mut command = Command::new("/usr/bin/mkfifo");
    command.args(["-m", "600"]).args(pipes);
    let seen = launch::supervise(&mut command, launch::Leftovers::Kill, std::time::Duration::from_secs(20), 4 << 10, &|_| {}, &|| false)?;
    if seen.ending == sim_core::host_test::Ending::Completed {
        return Ok(());
    }
    Err(Error::Setup(format!("mkfifo: {}", String::from_utf8_lossy(&seen.output).trim())))
}

/// Opens one of the pipes, for both ways so that nobody has to be at its other end yet. The app can write in that folder:
/// anything but a pipe it put there, such as a link to one of the user's files, is refused.
fn open(at: &Path) -> Result<File> {
    let failed = |e: rustix::io::Errno| Error::io(at)(e.into());
    let fd = rustix::fs::open(at, OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty()).map_err(failed)?;
    if FileType::from_raw_mode(rustix::fs::fstat(&fd).map_err(failed)?.st_mode) != FileType::Fifo {
        return Err(Error::Setup(format!("{} is no pipe", at.display())));
    }
    rustix::fs::fcntl_setfl(&fd, OFlags::RDWR).map_err(failed)?;
    Ok(fd.into())
}

#[cfg(test)]
mod tests {
    use std::io::{Read as _, Write as _};

    use sim_core::scratch::Scratch;

    use super::*;

    fn as_program(program: &str) -> Codecs<'_> {
        Codecs { program: Path::new(program), args: &[], formats: &["video/avc", "video/av01"] }
    }

    /// A pipe of the run's, once it is there.
    fn there(work: &Path, name: &str, write: bool) -> File {
        let at = work.join(name);
        for _ in 0..2000 {
            if at.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::fs::OpenOptions::new().read(!write).write(write).open(at).expect("a pipe")
    }

    #[test]
    fn who_asks_is_answered_and_the_decoder_ends_with_the_run() {
        let dir = Scratch::new("codecs-asked");
        let work = dir.join("run");
        std::fs::create_dir(&work).expect("a folder");
        let said = beside(Some(&as_program("/bin/cat")), None, &work, || {
            let mut said = there(&work, SAID, false);
            there(&work, ASKED, true).write_all(b"hello").expect("asked");
            let mut got = [0; 5];
            said.read_exact(&mut got).expect("answered");
            assert!(dir.join("run-codecs").is_dir(), "its own folder, outside the app's");
            Ok(got)
        });
        assert_eq!(said.expect("ran"), *b"hello");
        assert_eq!(std::fs::read_to_string(work.join(FORMATS)).expect("the list"), "video/avc\nvideo/av01");
        assert!(!dir.join("run-codecs").exists());
    }

    #[test]
    fn a_run_that_asks_for_nothing_starts_nothing_and_one_without_codecs_has_no_list() {
        let dir = Scratch::new("codecs-unasked");
        let none = as_program("/nowhere");
        assert_eq!(beside(Some(&none), None, &dir, || Ok(1)).expect("ran"), 1);
        assert!(dir.join(FORMATS).exists() && !dir.with_file_name("run-codecs").exists());
        let dir = Scratch::new("codecs-none");
        for codecs in [None, Some(&Codecs { formats: &[], ..as_program("/bin/cat") })] {
            assert_eq!(beside(codecs, None, &dir, || Ok(1)).expect("ran"), 1);
            assert!(!dir.join(FORMATS).exists());
        }
    }

    #[test]
    fn a_decoder_that_ends_closes_the_app_s_pipe() {
        let dir = Scratch::new("codecs-ends");
        let work = dir.join("run");
        std::fs::create_dir(&work).expect("a folder");
        let ends = as_program("/usr/bin/true");
        let left = beside(Some(&ends), None, &work, || {
            let mut said = there(&work, SAID, false);
            there(&work, ASKED, true).write_all(b"hello").expect("asked");
            let mut left = Vec::new();
            said.read_to_end(&mut left).expect("closed");
            Ok(left)
        });
        assert!(left.expect("ran").is_empty());
    }

    #[test]
    fn only_a_pipe_is_opened() {
        let dir = Scratch::new("codecs-pipes");
        std::fs::write(dir.join("file"), "mine").expect("a file");
        std::os::unix::fs::symlink(dir.join("file"), dir.join("link")).expect("a link");
        make(&[&dir.join("pipe")]).expect("a pipe");
        std::os::unix::fs::symlink(dir.join("pipe"), dir.join("linked")).expect("a link");
        assert!(open(&dir.join("pipe")).is_ok());
        for other in ["file", "link", "linked", "missing"] {
            assert!(open(&dir.join(other)).is_err(), "{other}");
        }
    }
}
