//! What a confined app's process may reach on Linux (#5573), as the data Landlock and seccomp are given: the access
//! rights this kernel can handle, a rule for each path, the system calls filter. Nothing here asks the kernel for
//! anything (`sandbox_linux` does, in the process that is about to start the app), so what it decides is tested on
//! any host.
//!
//! The paths, and why each is there. The run's folder is written and read; `reads` (the runtime, the framework, the
//! app's APK) are read; the program is executed with the dynamic loader it names; then only what the runtime itself
//! needs of the system:
//!
//! - the libraries `ld.so --list` names for the program (glibc and what it brings), read, and `/etc/ld.so.cache`,
//!   which the loader opens first;
//! - when a run has the Android renderer's folder (`reads` holds one with ANGLE's `libGLESv2.so`, #5841), the files
//!   `ld.so --list` names for `libEGL.so`, `libGLESv2.so` and `libvk_swiftshader.so`, read, by their real paths: ANGLE
//!   links the system's X11 libraries (`libX11`, `libXext`, `libxcb` and what those need), which the dynamic loader
//!   opens whether or not they are used. Only those files: no folder, no X server, no socket. One the loader can't
//!   find is left out, and the library then fails to load, which the app sees as having no OpenGL;
//! - `/dev/urandom`, which Java's random numbers read;
//! - `/sys/devices/system/cpu`, which ART reads for the processors it may use;
//! - `/proc/PID` of the process itself, whole: ART reads `maps` and `task/*/stat` for its stack and its threads, and a
//!   thread's `task/TID` can't be named before the thread exists. It includes `net`, the machine's connections. No
//!   other process's, which holds its memory and environment.

use std::ffi::{CString, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sim_core::host_test::Ending;

use crate::app::OPENGL;
use crate::launch::{self, Leftovers};
use crate::sandbox_filter::Filter;
use crate::{Error, Result};

/// Landlock's filesystem access rights (`LANDLOCK_ACCESS_FS_*`), by the ABI that has them.
pub mod fs {
    pub const EXECUTE: u64 = 1 << 0;
    pub const WRITE_FILE: u64 = 1 << 1;
    pub const READ_FILE: u64 = 1 << 2;
    pub const READ_DIR: u64 = 1 << 3;
    pub const REMOVE_DIR: u64 = 1 << 4;
    pub const REMOVE_FILE: u64 = 1 << 5;
    pub const MAKE_CHAR: u64 = 1 << 6;
    pub const MAKE_DIR: u64 = 1 << 7;
    pub const MAKE_REG: u64 = 1 << 8;
    pub const MAKE_SOCK: u64 = 1 << 9;
    pub const MAKE_FIFO: u64 = 1 << 10;
    pub const MAKE_BLOCK: u64 = 1 << 11;
    pub const MAKE_SYM: u64 = 1 << 12;
    /// ABI 2: a link or a rename from one directory to another.
    pub const REFER: u64 = 1 << 13;
    /// ABI 3: `truncate`, `ftruncate`, `creat` and `O_TRUNC`, which `WRITE_FILE` doesn't cover.
    pub const TRUNCATE: u64 = 1 << 14;
    /// ABI 5: `ioctl` on a device file.
    pub const IOCTL_DEV: u64 = 1 << 15;

    /// All of ABI 3's, the least this sandbox runs on.
    pub const ABI3: u64 = EXECUTE
        | WRITE_FILE
        | READ_FILE
        | READ_DIR
        | REMOVE_DIR
        | REMOVE_FILE
        | MAKE_CHAR
        | MAKE_DIR
        | MAKE_REG
        | MAKE_SOCK
        | MAKE_FIFO
        | MAKE_BLOCK
        | MAKE_SYM
        | REFER
        | TRUNCATE;
    /// What a rule on a file, not a directory, may hold.
    pub const FILE_ONLY: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV;
    pub const READ: u64 = READ_FILE | READ_DIR;
    /// Everything in the run's folder but running a file there and ioctl.
    pub const WRITE_ALL: u64 = ABI3 & !EXECUTE;
}

/// `LANDLOCK_ACCESS_NET_*` (ABI 4): TCP `bind` and `connect`, all of them denied, since no rule allows a port.
pub const NET_TCP: u64 = 0b11;
/// `LANDLOCK_SCOPE_*` (ABI 6): abstract Unix sockets and signals to a process outside the domain.
pub const SCOPES: u64 = 0b11;

/// The least Landlock ABI that keeps the promises: ABI 3 (Linux 6.2) is the first that stops `truncate(2)` on a file
/// the app may only read, and ABI 2's `REFER` is in it, so a rename in the run's folder works. Network, `ioctl` and
/// scopes are added where the kernel has them, and the filter stops the same without them.
pub const LEAST_ABI: u32 = 3;

/// How long listing the program's libraries gets: it takes a few milliseconds.
const LISTING: Duration = Duration::from_secs(20);

/// Every file or directory a rule names, with what it grants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub path: CString,
    pub access: u64,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub abi: u32,
    pub handled_fs: u64,
    pub handled_net: u64,
    pub scoped: u64,
    pub rules: Vec<Rule>,
    /// What the process's own `/proc/PID` gets, added once its PID is known.
    pub proc_access: u64,
    pub filter: Filter,
}

/// What the run is, as `Sandbox::confine` has it.
pub struct Inputs<'a> {
    pub program: &'a Path,
    pub run: &'a Path,
    pub reads: &'a [PathBuf],
    /// The environment the program will have: the libraries it finds depend on `LD_LIBRARY_PATH`.
    pub env: &'a [(OsString, OsString)],
}

/// The files of the system a run reads, when this machine has them: each was seen in a run of the Playground.
const SYSTEM_READS: &[&str] = &["/etc/ld.so.cache", "/dev/urandom", "/sys/devices/system/cpu"];

impl Plan {
    /// `abi` is the kernel's, at least [`LEAST_ABI`].
    pub fn new(abi: u32, inputs: &Inputs<'_>, canceled: &(dyn Fn() -> bool + Sync)) -> Result<Plan> {
        let mut plan = Plan {
            abi,
            handled_fs: fs::ABI3 | if abi >= 5 { fs::IOCTL_DEV } else { 0 },
            handled_net: if abi >= 4 { NET_TCP } else { 0 },
            scoped: if abi >= 6 { SCOPES } else { 0 },
            rules: Vec::new(),
            proc_access: fs::READ,
            filter: Filter::build(),
        };
        plan.allow(inputs.run, fs::WRITE_ALL)?;
        for path in inputs.reads {
            plan.allow(path, fs::READ)?;
        }
        let bytes = std::fs::read(inputs.program).map_err(Error::io(inputs.program))?;
        plan.allow(inputs.program, fs::READ_FILE | fs::EXECUTE)?;
        let loader = interpreter(&bytes).map(PathBuf::from);
        if let Some(loader) = &loader {
            plan.allow(loader, fs::READ_FILE | fs::EXECUTE)?;
            for library in libraries(loader, inputs.program, inputs.env, canceled)? {
                plan.allow(&library, fs::READ_FILE)?;
            }
        }
        if let Some(loader) = loader.as_deref() {
            // What the app's own OpenGL and the framework's native library, which the runtime opens itself, need of the system.
            for library in listed_libraries(loader, inputs, &OPENGL, OPENGL[1], canceled).into_iter().chain(listed_libraries(
                loader,
                inputs,
                &[FRAMEWORK_NATIVE],
                FRAMEWORK_NATIVE,
                canceled,
            )) {
                plan.allow_if_there(&library, fs::READ_FILE);
            }
        }
        for path in SYSTEM_READS {
            plan.allow_if_there(Path::new(path), fs::READ);
        }
        Ok(plan)
    }

    /// A rule for `path`: what it grants a directory, or the part a file can have. A path that isn't there is an error.
    fn allow(&mut self, path: &Path, access: u64) -> Result<()> {
        let real = std::fs::canonicalize(path).map_err(Error::io(path))?;
        let dir = real.is_dir();
        let access = if dir { access } else { access & fs::FILE_ONLY } & self.handled_fs;
        let path = CString::new(real.as_os_str().as_bytes())
            .map_err(|_| Error::Setup(format!("{} has a NUL in its name, which a path in a rule can't", real.display())))?;
        match self.rules.iter_mut().find(|r| r.path == path) {
            Some(rule) => rule.access |= access,
            None => self.rules.push(Rule { path, access }),
        }
        Ok(())
    }

    fn allow_if_there(&mut self, path: &Path, access: u64) {
        if path.exists() {
            let _ = self.allow(path, access);
        }
    }

    /// The rule for this process's own `/proc/PID`, in `buf`: the path, ended by a NUL, and how many bytes it is.
    pub fn proc_path(pid: u32, buf: &mut [u8; 32]) -> usize {
        let head = b"/proc/";
        buf[..head.len()].copy_from_slice(head);
        let mut digits = [0u8; 10];
        let (mut n, mut left) = (0, pid);
        loop {
            digits[n] = b'0' + (left % 10) as u8;
            n += 1;
            left /= 10;
            if left == 0 {
                break;
            }
        }
        let mut at = head.len();
        for d in digits[..n].iter().rev() {
            buf[at] = *d;
            at += 1;
        }
        buf[at] = 0;
        at
    }
}

/// The dynamic loader an ELF program names (`PT_INTERP`), if it has one.
pub fn interpreter(elf: &[u8]) -> Option<String> {
    let u16_at = |o: usize| elf.get(o..o.checked_add(2)?).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |o: usize| elf.get(o..o.checked_add(4)?).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let u64_at = |o: usize| elf.get(o..o.checked_add(8)?).and_then(|b| b.try_into().ok()).map(u64::from_le_bytes);
    // ELF64, little endian.
    if elf.get(..4)? != b"\x7fELF" || *elf.get(4)? != 2 || *elf.get(5)? != 1 {
        return None;
    }
    let (phoff, size, count) = (usize::try_from(u64_at(0x20)?).ok()?, usize::from(u16_at(0x36)?), usize::from(u16_at(0x38)?));
    for i in 0..count {
        let at = phoff.checked_add(i.checked_mul(size)?)?;
        if u32_at(at)? == 3 {
            let (offset, len) = (usize::try_from(u64_at(at.checked_add(8)?)?).ok()?, usize::try_from(u64_at(at.checked_add(32)?)?).ok()?);
            let name = elf.get(offset..offset.checked_add(len)?)?;
            let name = name.split(|&b| b == 0).next()?;
            return String::from_utf8(name.to_vec()).ok();
        }
    }
    None
}

/// The libraries the loader finds for `program`: `ld.so --list`, which resolves them and runs no code of the program's.
fn libraries(loader: &Path, program: &Path, env: &[(OsString, OsString)], canceled: &(dyn Fn() -> bool + Sync)) -> Result<Vec<PathBuf>> {
    let mut command = std::process::Command::new(loader);
    command.arg("--list").arg(program).env_clear().envs(env.iter().map(|(k, v)| (k, v)));
    let seen = launch::supervise(&mut command, Leftovers::Kill, LISTING, 64 << 10, &|_| {}, canceled)?;
    let text = String::from_utf8_lossy(&seen.output);
    if seen.ending != Ending::Completed {
        return Err(Error::Setup(format!(
            "{} --list {} failed, so what the program loads isn't known: {}",
            loader.display(),
            program.display(),
            text.trim()
        )));
    }
    Ok(parse_list(&text))
}

/// layoutlib's library, which `System.load` opens in the runtime: it needs `libdl`, `libpthread` and `librt` of the system, which the
/// runtime's own program doesn't.
const FRAMEWORK_NATIVE: &str = "libandroid_runtime.so";

/// The libraries `names` need, when a read folder holds `marker`: what `ld.so --list` finds for each. A listing that fails, or a
/// library it doesn't find, gives fewer files and never an error: the run goes on without them.
fn listed_libraries(
    loader: &Path,
    inputs: &Inputs<'_>,
    names: &[&str],
    marker: &str,
    canceled: &(dyn Fn() -> bool + Sync),
) -> Vec<PathBuf> {
    let Some(folder) = inputs.reads.iter().find(|dir| dir.join(marker).is_file()) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for name in names {
        let mut command = std::process::Command::new(loader);
        command.arg("--list").arg(folder.join(name)).env_clear().envs(inputs.env.iter().map(|(k, v)| (k, v)));
        let Ok(seen) = launch::supervise(&mut command, Leftovers::Kill, LISTING, 64 << 10, &|_| {}, canceled) else { continue };
        for path in parse_list(&String::from_utf8_lossy(&seen.output)) {
            if !found.contains(&path) {
                found.push(path);
            }
        }
    }
    found
}

/// The paths in `ld.so --list`'s lines: `libc.so.6 => /lib/libc.so.6 (0x7f..)` and `/lib64/ld-linux-x86-64.so.2 (0x7f..)`.
pub fn parse_list(text: &str) -> Vec<PathBuf> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            let path = line.split_once(" => ").map_or(line, |(_, to)| to);
            let path = path.split(" (").next()?.trim();
            path.starts_with('/').then(|| PathBuf::from(path))
        })
        .collect()
}

#[cfg(test)]
#[path = "sandbox_plan_tests.rs"]
mod tests;
