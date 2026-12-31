//! Who starts the transcode worker (design: "One transcode queue per host", #1064). The worker's
//! loop, the host's ffmpeg and a job are [`crate::transcode`]'s (#1048); the host lock is
//! `recordings/transcode.lock` ([`sim_recording::recording::queue`]), one job at a time per host.
//!
//! Four things start a worker: the startup scan of a long-lived front end ([`startup_scan`]),
//! a take that ends in one (`take.rs`, through `transcode::kick`), the foreground `simee record
//! start` on its way out ([`spawn_detached`]: a short-lived process can't finish a job, so a
//! detached child does) and a `recording_files` that finds a video nobody transcodes ([`start`]). The child
//! is [`run_foreground`].

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use sim_recording::recording::queue;
use sim_recording::recording::{Manifest, RecordingStore};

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
/// worker holds the lock. On a host without a usable ffmpeg the recording `id`, which it was started for, stays
/// H.264, and the error says why. The others go on waiting: this process may have a shorter `PATH` than the server.
pub fn run_foreground(id: Option<&str>) -> Result<i32, String> {
    let ours = |m: &Manifest| id == Some(m.id.as_str());
    crate::transcode::drain_on(&store()?, &ours, &crate::transcode::Env::host, &crate::transcode::second_look)?;
    Ok(0)
}

static OFFERED: AtomicBool = AtomicBool::new(false);

/// This program answers `transcode-worker` with [`run_foreground`], so a call may start it again as one.
pub fn offer() {
    OFFERED.store(true, Ordering::Relaxed);
}

/// Starts a worker for `store`, whose recording `id` waits: here in a process that is `long_lived`, else
/// detached. Never waits; with a worker at it already, that one does the work.
pub(crate) fn start(store: &RecordingStore, id: &str, long_lived: bool) {
    if long_lived {
        crate::transcode::kick(store.root().to_owned());
    } else if OFFERED.load(Ordering::Relaxed)
        && let Ok(exe) = std::env::current_exe()
    {
        // The next call, or the next start of a server, makes up for a failure.
        let _ = spawn_detached(&exe, id);
    }
}

/// Starts `exe transcode-worker <id>` in the background (its own process group, at background
/// priority) when recordings wait and no worker holds the lock; whether it did. The caller, whose
/// recording is `id`, does not wait for it.
pub fn spawn_detached(exe: &Path, id: &str) -> io::Result<bool> {
    let store = store().map_err(io::Error::other)?;
    if !crate::transcode::has_work(&store)? {
        return Ok(false);
    }
    // A worker that holds the lock is draining the queue; one that starts and loses the race exits at once.
    if queue::try_transcode_lock(&store)?.is_none() {
        return Ok(false);
    }
    spawn(exe, id, background_wrapper())?;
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

fn spawn(exe: &Path, id: &str, wrapper: Option<(&str, &[&str])>) -> io::Result<()> {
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
        command.args(args).arg(exe).args(["transcode-worker", id]);
        detached(&mut command);
        match command.spawn() {
            Ok(_) => return Ok(()),
            // No such wrapper: run without lowering the priority rather than not at all.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    let mut command = Command::new(exe);
    command.args(["transcode-worker", id]);
    detached(&mut command);
    command.spawn().map(drop)
}
