//! Who starts the transcode worker (design: "One transcode queue per host", #1064). The worker's
//! loop, the host's ffmpeg and a job are [`crate::transcode`]'s (#1048); the host lock is
//! `recordings/transcode.lock` ([`sim_recording::recording::queue`]), one job at a time per host.
//!
//! Three things start a worker: the startup scan of a long-lived front end ([`startup_scan`]),
//! a take that ends in one (`take.rs`, through `transcode::kick`) and the foreground `simee record
//! start` on its way out ([`spawn_detached`]: a short-lived process can't finish a job, so a
//! detached child does). The child is [`run_foreground`].

use std::io;
use std::path::Path;

use sim_recording::recording::RecordingStore;
use sim_recording::recording::queue;

/// The store a worker of this host drains.
fn store() -> Result<RecordingStore, String> {
    Ok(RecordingStore::new(sim_api_core::perf_store::host_store()?.root().join("recordings")))
}

/// What a long-lived front end does at startup: when recordings wait for the transcode (`segments`,
/// or `transcoding` from a crash; never `transcode_off`; or a WebM whose audio a transcode kept, #1904),
/// or an ended hold or a crash left something to remove (#6298), a worker thread sees to it if no process
/// holds the lock. Never waits.
pub fn startup_scan() {
    let Ok(store) = store() else { return };
    if crate::transcode::has_work(&store).unwrap_or(false) || store.needs_sweep().unwrap_or(false) {
        crate::transcode::kick(store.root().to_owned());
    }
}

/// `simee transcode-worker`: drains the queue here, in the foreground; 0 when it ran or another
/// worker holds the lock.
pub fn run_foreground() -> Result<i32, String> {
    let store = store()?;
    let env = crate::transcode::Env::host()?;
    crate::transcode::drain(&store, &env)?;
    Ok(0)
}

/// Starts `exe transcode-worker` in the background (its own process group, at background
/// priority) when recordings wait and no worker holds the lock; whether it did. The caller does
/// not wait for it.
pub fn spawn_detached(exe: &Path) -> io::Result<bool> {
    let store = store().map_err(io::Error::other)?;
    if !crate::transcode::has_work(&store)? {
        return Ok(false);
    }
    // A worker that holds the lock is draining the queue; one that starts and loses the race exits at once.
    if queue::try_transcode_lock(&store)?.is_none() {
        return Ok(false);
    }
    spawn(exe, background_wrapper())?;
    Ok(true)
}

/// A program that lowers its child's priority, where the host has one.
fn background_wrapper() -> Option<(&'static str, &'static [&'static str])> {
    if cfg!(target_os = "macos") {
        Some(("taskpolicy", &["-b"]))
    } else if cfg!(unix) {
        Some(("nice", &["-n", "19"]))
    } else {
        None
    }
}

fn spawn(exe: &Path, wrapper: Option<(&str, &[&str])>) -> io::Result<()> {
    use std::process::{Command, Stdio};
    let detached = |c: &mut Command| {
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(unix)]
        {
            // Its own process group: the Ctrl-C that ended the foreground command doesn't reach it.
            use std::os::unix::process::CommandExt;
            c.process_group(0);
        }
    };
    if let Some((program, args)) = wrapper {
        let mut command = Command::new(program);
        command.args(args).arg(exe).arg("transcode-worker");
        detached(&mut command);
        match command.spawn() {
            Ok(_) => return Ok(()),
            // No such wrapper: run without lowering the priority rather than not at all.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    let mut command = Command::new(exe);
    command.arg("transcode-worker");
    detached(&mut command);
    command.spawn().map(drop)
}
