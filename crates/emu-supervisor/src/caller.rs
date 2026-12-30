//! The thread whose call waits: its memory, files and namespaces.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::FileExt;

use rustix::fs::{Mode, OFlags, ResolveFlags};

use crate::errno::{Errno, Result};
use crate::{status, sys};

pub struct Caller {
    pub pid: i32,
    /// `/proc/<pid>`, which stays this thread's even when its number is used again.
    proc: OwnedFd,
}

/// Android on arm64 keeps tags in a pointer's top byte.
fn untagged(at: u64) -> u64 {
    at & 0x00ff_ffff_ffff_ffff
}

impl Caller {
    /// `procs`: the host's `/proc`.
    pub fn of(procs: &OwnedFd, listener: BorrowedFd<'_>, call: &sys::Call) -> Result<Caller> {
        let proc = rustix::fs::openat(procs, call.pid.to_string(), OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
        // The number was the caller's when the directory was opened, if it still waits now.
        if !sys::still_waits(listener, call.id) {
            return Err(Errno::NOENT);
        }
        Ok(Caller { pid: call.pid as i32, proc })
    }

    fn open(&self, name: &str, flags: OFlags) -> Result<File> {
        Ok(rustix::fs::openat(&self.proc, name, flags | OFlags::CLOEXEC, Mode::empty())?.into())
    }

    fn text(&self, name: &str) -> Result<String> {
        let mut s = String::new();
        self.open(name, OFlags::RDONLY)?.read_to_string(&mut s)?;
        Ok(s)
    }

    pub fn read(&self, at: u64, to: &mut [u8]) -> Result<()> {
        if to.is_empty() {
            return Ok(());
        }
        self.open("mem", OFlags::RDONLY)?.read_exact_at(to, untagged(at)).map_err(|_| Errno::FAULT)
    }

    pub fn write(&self, at: u64, from: &[u8]) -> Result<()> {
        if from.is_empty() {
            return Ok(());
        }
        self.open("mem", OFlags::WRONLY)?.write_all_at(from, untagged(at)).map_err(|_| Errno::FAULT)
    }

    /// The string at `at`, up to 4 KB; nothing for a null pointer.
    pub fn string(&self, at: u64) -> Result<String> {
        const PAGE: u64 = 4096;
        if at == 0 {
            return Ok(String::new());
        }
        let mem = self.open("mem", OFlags::RDONLY)?;
        let (mut at, mut out) = (untagged(at), Vec::new());
        while out.len() < PAGE as usize {
            // Up to the page's end: the next one may not be there.
            let mut piece = [0; PAGE as usize];
            let piece = &mut piece[..(PAGE - at % PAGE) as usize];
            mem.read_exact_at(piece, at).map_err(|_| Errno::FAULT)?;
            if let Some(end) = piece.iter().position(|b| *b == 0) {
                out.extend_from_slice(&piece[..end]);
                return String::from_utf8(out).map_err(|_| Errno::INVAL);
            }
            out.extend_from_slice(piece);
            at += piece.len() as u64;
        }
        Err(Errno::INVAL)
    }

    /// What the caller's descriptor names.
    pub fn path_of(&self, fd: i32) -> Result<String> {
        if fd < 0 {
            return Err(Errno::BADF);
        }
        let path = rustix::fs::readlinkat(&self.proc, format!("fd/{fd}"), Vec::new()).map_err(|_| Errno::BADF)?;
        path.into_string().map_err(|_| Errno::INVAL)
    }

    /// Opens a path as the caller sees it: no link in it leads out of the container.
    pub fn open_path(&self, path: &str, flags: OFlags, mode: u32) -> Result<File> {
        if !path.starts_with('/') {
            return Err(Errno::INVAL);
        }
        let root = self.open("root", OFlags::PATH | OFlags::DIRECTORY)?;
        let fd = rustix::fs::openat2(&root, path, flags | OFlags::CLOEXEC, Mode::from_raw_mode(mode), ResolveFlags::IN_ROOT)?;
        Ok(fd.into())
    }

    pub fn create(&self, path: &str, content: &str) -> Result<()> {
        Ok(self.open_path(path, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL, 0o600)?.write_all(content.as_bytes())?)
    }

    /// A copy of the caller's descriptor, for an option of the socket behind it.
    pub fn descriptor(&self, fd: i32) -> Result<OwnedFd> {
        use rustix::process::{Pid, PidfdFlags, PidfdGetfdFlags, pidfd_getfd, pidfd_open};
        let process = status::process(&self.text("status")?).and_then(Pid::from_raw).ok_or(Errno::BADF)?;
        Ok(pidfd_getfd(pidfd_open(process, PidfdFlags::empty())?, fd, PidfdGetfdFlags::empty())?)
    }

    /// The host's number of the thread the caller knows as `id`, when it is one of its own process.
    pub fn thread(&self, id: i32) -> Option<i32> {
        if id == 0 || self.text("status").ok().as_deref().and_then(status::own_id) == Some(id) {
            return Some(self.pid);
        }
        let tasks = rustix::fs::Dir::read_from(self.open("task", OFlags::RDONLY | OFlags::DIRECTORY).ok()?).ok()?;
        tasks.flatten().find_map(|t| {
            let name = t.file_name().to_str().ok()?;
            let host = name.parse().ok()?;
            (status::own_id(&self.text(&format!("task/{name}/status")).ok()?) == Some(id)).then_some(host)
        })
    }

    pub fn last_gid(&self) -> Option<u64> {
        status::last_id(&self.text("gid_map").ok()?)
    }

    /// Runs `work` in the caller's mount namespace, on a thread of its own that ends with it.
    pub fn in_mounts(&self, work: impl FnOnce() -> Result<()> + Send) -> Result<()> {
        use rustix::thread::{LinkNameSpaceType, move_into_link_name_space};
        let mounts = self.open("ns/mnt", OFlags::RDONLY)?;
        std::thread::scope(|s| {
            let done = std::thread::Builder::new().spawn_scoped(s, move || {
                sys::own_directories()?;
                move_into_link_name_space(mounts.as_fd(), Some(LinkNameSpaceType::Mount))?;
                rustix::process::umask(Mode::from_raw_mode(0o022));
                work()
            })?;
            done.join().unwrap_or(Err(Errno::IO))
        })
    }
}
