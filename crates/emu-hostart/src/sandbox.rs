//! What an app's process may do (#5573): the app's code is confined to its run's folder, with no network, before it
//! starts. macOS has `sandbox-exec` for it, which Apple marks as deprecated and still ships; its profile is
//! `app/confine.sb` with this run's paths added. No other host is supported yet, and a run that can't be confined
//! isn't started: the caller has to say that it wants none.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sim_core::host_test::Ending;

use crate::launch::{self, Leftovers};
use crate::{Error, Result};

const PROFILE: &str = include_str!("../app/confine.sb");
const ENV: &str = "/usr/bin/env";
/// What the profile lets no process start, to see that it holds.
const FORBIDDEN: &str = "/usr/bin/true";
/// How long each look at whether it holds gets: it takes about 10 ms.
const LOOK: Duration = Duration::from_secs(20);

/// The host's way to confine a process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sandbox {
    program: PathBuf,
}

fn refused(why: impl std::fmt::Display) -> Error {
    Error::Setup(format!(
        "the app isn't started, because it can't be confined: {why}. For an app of your own, `sandbox: false` (--no-sandbox) runs it as you, with your files and network"
    ))
}

impl Sandbox {
    pub fn of_host() -> Result<Sandbox> {
        if cfg!(target_os = "macos") {
            Sandbox::at("/usr/bin/sandbox-exec")
        } else {
            Err(refused("simee has no sandbox for this system yet (issue 5573)"))
        }
    }

    /// One whose `sandbox-exec` is `program`.
    pub fn at(program: impl Into<PathBuf>) -> Result<Sandbox> {
        let program = program.into();
        if program.is_file() { Ok(Sandbox { program }) } else { Err(refused(format!("{} isn't there", program.display()))) }
    }

    /// `inner` confined: it may write in `run` and read that and `reads` (a file, or a directory and what is in it),
    /// and it gets the environment `inner` sets and none of this process's. Tried first: an error unless the profile
    /// loads, and stops something it has to stop.
    pub fn confine(&self, inner: &Command, run: &Path, reads: &[PathBuf], canceled: &(dyn Fn() -> bool + Sync)) -> Result<Command> {
        let program = real(Path::new(inner.get_program()))?;
        let run = real(run)?;
        let profile = profile(&program, &run, reads)?;
        let mut env: Vec<OsString> = vec![pair("HOME", run.as_os_str()), pair("TMPDIR", run.join("tmp").as_os_str())];
        env.push("PATH=/usr/bin:/bin".into());
        env.extend(inner.get_envs().filter_map(|(k, v)| Some(pair(k, v?))));
        // `env` sets it, not this process: with System Integrity Protection on, macOS takes DYLD_LIBRARY_PATH from
        // whatever starts one of its own programs.
        let under = |program: &Path| {
            let mut c = Command::new(&self.program);
            c.arg("-p").arg(&profile).args([ENV, "-i"]).args(&env).arg(program).env_clear().current_dir(&run);
            c
        };
        let tmp = run.join("tmp");
        std::fs::create_dir_all(&tmp).map_err(Error::io(&tmp))?;
        let look = |program: &str| launch::supervise(&mut under(Path::new(program)), Leftovers::Kill, LOOK, 4 << 10, &|_| {}, canceled);
        let allowed = look(ENV)?;
        if allowed.ending != Ending::Completed {
            let said = String::from_utf8_lossy(&allowed.output);
            return Err(refused(format!("{} failed: {}", self.program.display(), said.trim())));
        }
        if look(FORBIDDEN)?.ending == Ending::Completed {
            return Err(refused(format!("{} ran a program it was told not to", self.program.display())));
        }
        let mut c = under(&program);
        c.args(inner.get_args());
        if let Some(cwd) = inner.get_current_dir() {
            c.current_dir(cwd);
        }
        Ok(c)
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

#[cfg(all(test, unix))]
#[path = "sandbox_tests.rs"]
mod tests;
