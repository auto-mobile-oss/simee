//! What an app's process may do (#5573): the app's code is confined to its run's folder, with no network, before it
//! starts. macOS has `sandbox-exec` for it, which Apple marks as deprecated and still ships; its profile is
//! `app/confine.sb` with this run's paths added. Linux x86-64 has the kernel's own: Landlock for files and a seccomp
//! filter for system calls, applied in the process between `fork` and `exec` (`sandbox_plan`, `sandbox_filter`,
//! `sandbox_linux`). No other host is supported yet, and a run that can't be confined isn't started: the caller has
//! to say that it wants none. On a Mac the process may start while the sandbox is still being tested ([`Test`]), and gets
//! no further than Android's own setup: nothing of the app's is opened before the test has passed.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(any(all(test, unix), all(target_os = "linux", target_arch = "x86_64")))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sim_core::host_test::Ending;

use crate::launch::{self, Leftovers};
use crate::{Error, Result};

const PROFILE: &str = include_str!("../app/confine.sb");
const ENV: &str = "/usr/bin/env";
/// What the profile lets no process start, to see that it holds.
const FORBIDDEN: &str = "/usr/bin/true";
/// How long each of the two looks at whether it holds gets: it takes about 20 ms, most of it to compile the profile.
const LOOK: Duration = Duration::from_secs(20);

/// The host's way to confine a process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sandbox {
    how: How,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum How {
    /// `sandbox-exec`, or what stands in for it in a test.
    Exec(PathBuf),
    /// Landlock of this ABI and seccomp.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Kernel { abi: u32 },
}

fn refused(why: impl std::fmt::Display) -> Error {
    Error::Setup(format!(
        "the app isn't started, because it can't be confined: {why}. For an app of your own, `sandbox: false` (--no-sandbox) runs it as you, with your files and network"
    ))
}

impl Sandbox {
    pub fn of_host() -> Result<Sandbox> {
        if cfg!(target_os = "macos") { Sandbox::at("/usr/bin/sandbox-exec") } else { Sandbox::of_kernel() }
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn of_kernel() -> Result<Sandbox> {
        use crate::sandbox_plan::LEAST_ABI;
        let abi = match sandbox_linux::abi() {
            Ok(abi) => abi,
            Err(e) if e.raw_os_error() == Some(libc::ENOSYS) => {
                return Err(refused(
                    "this kernel has no Landlock (it needs Linux 6.2 with CONFIG_SECURITY_LANDLOCK=y and `landlock` in /sys/kernel/security/lsm)",
                ));
            }
            Err(e) if e.raw_os_error() == Some(libc::EOPNOTSUPP) => {
                return Err(refused("Landlock is switched off on this kernel (it needs `landlock` in the `lsm=` boot parameter)"));
            }
            Err(e) => return Err(refused(format!("the kernel's Landlock can't be asked: {e}"))),
        };
        if abi < LEAST_ABI {
            return Err(refused(format!(
                "this kernel's Landlock is version {abi}, and the sandbox needs version {LEAST_ABI} (Linux 6.2), which stops a file being truncated that the app may only read"
            )));
        }
        Ok(Sandbox { how: How::Kernel { abi } })
    }

    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    fn of_kernel() -> Result<Sandbox> {
        Err(refused("simee has no sandbox for this system yet (it has one for macOS and for Linux on x86-64, issue 5573)"))
    }

    /// One whose `sandbox-exec` is `program`.
    pub fn at(program: impl Into<PathBuf>) -> Result<Sandbox> {
        let program = program.into();
        if program.is_file() { Ok(Sandbox { how: How::Exec(program) }) } else { Err(refused(format!("{} isn't there", program.display()))) }
    }

    /// `inner` confined: it may write in `run` and read that and `reads` (a file, or a directory and what is in it),
    /// and it gets the environment `inner` sets and none of this process's. Tried first: an error unless the profile
    /// loads, and stops something it has to stop.
    pub fn confine(&self, inner: &Command, run: &Path, reads: &[PathBuf], canceled: &(dyn Fn() -> bool + Sync)) -> Result<Command> {
        let (command, test) = self.confine_untried(inner, run, reads, canceled)?;
        if let Some(test) = test {
            test.passes(canceled)?;
        }
        Ok(command)
    }

    /// [`Sandbox::confine`] with the test left to the caller, who may start the command before it has passed, but nothing
    /// of an app's in it. No test on Linux: there it has passed already.
    pub fn confine_untried(
        &self,
        inner: &Command,
        run: &Path,
        reads: &[PathBuf],
        canceled: &(dyn Fn() -> bool + Sync),
    ) -> Result<(Command, Option<Test>)> {
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        let _ = canceled;
        let program = real(Path::new(inner.get_program()))?;
        let run = real(run)?;
        match &self.how {
            How::Exec(exec) => with_exec(exec, inner, &program, run, reads).map(|(command, test)| (command, Some(test))),
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            How::Kernel { abi } => Ok((kernel(*abi, inner, &program, &run, reads, canceled)?, None)),
        }
    }
}

/// The look at whether `sandbox-exec` holds, with the profile and the environment of the command it is for.
#[derive(Debug)]
pub struct Test {
    exec: PathBuf,
    profile: String,
    env: Vec<OsString>,
    run: PathBuf,
}

impl Test {
    /// `program` confined.
    fn under(&self, program: &Path) -> Command {
        let mut c = Command::new(&self.exec);
        c.arg("-p").arg(&self.profile).args([ENV, "-i"]).args(&self.env).arg(program).env_clear().current_dir(&self.run);
        c
    }

    /// An error unless the profile loads, and stops something it has to stop.
    pub fn passes(&self, canceled: &(dyn Fn() -> bool + Sync)) -> Result<()> {
        let look = |program: &str, canceled: &(dyn Fn() -> bool + Sync)| {
            launch::supervise(&mut self.under(Path::new(program)), Leftovers::Kill, LOOK, 4 << 10, &|_| {}, canceled)
        };
        let (allowed, forbidden) = launch::at_once(|c| look(ENV, c), |c| look(FORBIDDEN, c), canceled);
        let (allowed, forbidden) = (allowed?, forbidden?);
        if allowed.ending != Ending::Completed {
            let said = String::from_utf8_lossy(&allowed.output);
            return Err(refused(format!("{} failed: {}", self.exec.display(), said.trim())));
        }
        if forbidden.ending == Ending::Completed {
            return Err(refused(format!("{} ran a program it was told not to", self.exec.display())));
        }
        Ok(())
    }
}

fn with_exec(exec: &Path, inner: &Command, program: &Path, run: PathBuf, reads: &[PathBuf]) -> Result<(Command, Test)> {
    let profile = profile(program, &run, reads)?;
    // `env` sets it, not this process: with System Integrity Protection on, macOS takes DYLD_LIBRARY_PATH from
    // whatever starts one of its own programs.
    let mut env: Vec<OsString> = vec![pair("HOME", run.as_os_str()), pair("TMPDIR", run.join("tmp").as_os_str())];
    env.push("PATH=/usr/bin:/bin".into());
    env.extend(inner.get_envs().filter_map(|(k, v)| Some(pair(k, v?))));
    let tmp = run.join("tmp");
    std::fs::create_dir_all(&tmp).map_err(Error::io(&tmp))?;
    let test = Test { exec: exec.to_owned(), profile, env, run };
    let mut c = test.under(program);
    c.args(inner.get_args());
    if let Some(cwd) = inner.get_current_dir() {
        c.current_dir(cwd);
    }
    Ok((c, test))
}

/// `inner` for the kernel's sandbox: the same program and arguments, the environment `inner` sets with a `HOME` and a
/// `TMPDIR` in the run's folder, confined just before it starts. Tried first, in a child that is confined the same way
/// and tries what an app might.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn kernel(
    abi: u32,
    inner: &Command,
    program: &Path,
    run: &Path,
    reads: &[PathBuf],
    canceled: &(dyn Fn() -> bool + Sync),
) -> Result<Command> {
    use crate::sandbox_plan::{Inputs, Plan};
    let tmp = run.join("tmp");
    std::fs::create_dir_all(&tmp).map_err(Error::io(&tmp))?;
    let mut env: Vec<(OsString, OsString)> =
        vec![("HOME".into(), run.into()), ("TMPDIR".into(), tmp.into()), ("PATH".into(), "/usr/bin:/bin".into())];
    env.extend(inner.get_envs().filter_map(|(k, v)| Some((k.to_owned(), v?.to_owned()))));
    let plan = Plan::new(abi, &Inputs { program, run, reads, env: &env }, canceled)?;
    try_it(&plan, program, run, canceled)?;
    let mut command = Command::new(program);
    command.env_clear().envs(env.iter().map(|(k, v)| (k, v))).args(inner.get_args());
    command.current_dir(inner.get_current_dir().unwrap_or(run));
    sandbox_linux::confine(&mut command, plan);
    Ok(command)
}

/// What a confined process, in a child that is confined as the app will be, tries: reading, creating and truncating a
/// file outside, a socket of each kind, attaching to and signaling this process, io_uring and starting a program. An
/// error unless every one fails.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn try_it(plan: &crate::sandbox_plan::Plan, program: &Path, run: &Path, canceled: &(dyn Fn() -> bool + Sync)) -> Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    let outside = Outside::new()?;
    let c = |p: PathBuf| CString::new(p.as_os_str().as_bytes()).map_err(|_| refused("a path has a NUL in it"));
    let starting = ["/bin/true", "/usr/bin/true", "/bin/sh"].into_iter().find(|p| Path::new(p).exists()).unwrap_or("/bin/true");
    let tries = sandbox_linux::Probe {
        file: c(outside.0.join("file"))?,
        new: c(outside.0.join("new"))?,
        other: std::process::id(),
        program: CString::new(starting).map_err(|_| refused("a path has a NUL in it"))?,
    };
    let mut command = Command::new(program);
    command.env_clear().current_dir(run);
    sandbox_linux::probe(&mut command, plan.clone(), tries);
    let seen = match launch::supervise(&mut command, Leftovers::Kill, LOOK, 4 << 10, &|_| {}, canceled) {
        Ok(seen) => seen,
        Err(Error::Io { source, .. }) => return Err(refused(format!("the kernel wouldn't apply the confinement: {source}"))),
        Err(e) => return Err(e),
    };
    let said = String::from_utf8_lossy(&seen.output);
    let allowed: Vec<&str> = said.lines().filter_map(|l| l.strip_prefix("allowed: ")).collect();
    if !allowed.is_empty() {
        return Err(refused(format!("the sandbox didn't stop {}", allowed.join(", "))));
    }
    if !said.contains("probe: complete") {
        return Err(refused(format!("the sandbox test didn't end as it should ({:?}): {}", seen.ending, said.trim())));
    }
    Ok(())
}

/// A folder outside every rule, with a file in it, for the test to touch; gone when this is.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
struct Outside(PathBuf);

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
impl Outside {
    fn new() -> Result<Outside> {
        let outside = Outside(fresh(&std::env::temp_dir(), test_name)?);
        let file = outside.0.join("file");
        std::fs::write(&file, "outside\n").map_err(Error::io(&file))?;
        Ok(outside)
    }
}

/// A name for the test's folder that no other thread of this process gets, as two can read the same time. The time is
/// there for a name that nobody else can take beforehand.
#[cfg(any(all(test, unix), all(target_os = "linux", target_arch = "x86_64")))]
fn test_name() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    format!("simee-sandbox-test-{}-{}-{nanos}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

/// Makes a folder in `parent` that wasn't there, with the first free one of a few names. One that is there already isn't
/// ours, so it is never used or emptied: a run that was killed may have left it, under a process id that is ours now.
#[cfg(any(all(test, unix), all(target_os = "linux", target_arch = "x86_64")))]
fn fresh(parent: &Path, mut name: impl FnMut() -> String) -> Result<PathBuf> {
    const TRIES: u32 = 8;
    let mut tried = 1;
    loop {
        let dir = parent.join(name());
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tried < TRIES => tried += 1,
            Err(e) => return Err(Error::io(&dir)(e)),
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
impl Drop for Outside {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn pair(k: impl AsRef<std::ffi::OsStr>, v: &std::ffi::OsStr) -> OsString {
    let mut s = k.as_ref().to_owned();
    s.push("=");
    s.push(v);
    s
}

/// The kernel compares paths with no links in them.
fn real(path: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(path).map_err(Error::io(path))
}

/// `path` as the profile's language has it.
fn quoted(path: &Path) -> Result<String> {
    let text = path.to_str().filter(|t| !t.chars().any(char::is_control));
    let text = text.ok_or_else(|| refused(format!("its profile can't name {}", path.display())))?;
    Ok(format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"")))
}

fn profile(program: &Path, run: &Path, reads: &[PathBuf]) -> Result<String> {
    // `env` would take it for a variable.
    if program.to_string_lossy().contains('=') {
        return Err(refused(format!("there is a = in {}", program.display())));
    }
    let mut text = format!("{PROFILE}(allow process-exec (literal {}))\n", quoted(program)?);
    let run = quoted(run)?;
    text += &format!("(allow file-read* file-write* (subpath {run}))\n");
    for path in reads {
        let path = real(path)?;
        let kind = if path.is_dir() { "subpath" } else { "literal" };
        text += &format!("(allow file-read* ({kind} {}))\n", quoted(&path)?);
    }
    Ok(text)
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use crate::sandbox_linux;

#[cfg(all(test, unix))]
#[path = "sandbox_tests.rs"]
mod tests;
