//! A child started in a group of its own, so a deadline or a shutdown can kill it and everything
//! it started at once (ffmpeg behind its priority wrappers, its helpers): a unix process group
//! (the child's pid is the group's id) or, on Windows, a Job Object (`sim_winpipe::Job`), which
//! also kills what is left in it when the [`Group`] is dropped.

use std::io;
use std::process::{Child, Command};

/// The group a child was started in; see [`spawn`].
#[derive(Debug)]
pub(crate) struct Group {
    id: u32,
    #[cfg(windows)]
    job: sim_winpipe::Job,
}

/// Starts `command` in a group of its own. On unix this sets its process group; on Windows its
/// creation flags (the child starts suspended until it is in its job).
pub(crate) fn spawn(command: &mut Command) -> io::Result<(Child, Group)> {
    #[cfg(unix)]
    {
        use sim_core::hostfs::CommandExt;
        let child = command.process_group(0).spawn()?;
        let id = child.id();
        Ok((child, Group { id }))
    }
    #[cfg(windows)]
    {
        let (child, job) = sim_winpipe::Job::spawn(command)?;
        let id = child.id();
        Ok((child, Group { id, job }))
    }
}

impl Group {
    /// The leader's pid: on unix also the process group's id.
    pub(crate) fn id(&self) -> u32 {
        self.id
    }

    /// Asks the group to finish, as Ctrl-C does (`xctrace` stops recording and saves on SIGINT). Only
    /// call it while the leader is unreaped, as [`Group::kill`]. Windows has no such signal: it kills.
    pub(crate) fn interrupt(&self) -> bool {
        #[cfg(unix)]
        return i32::try_from(self.id)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
            .is_some_and(|pid| rustix::process::kill_process_group(pid, rustix::process::Signal::INT).is_ok());
        #[cfg(windows)]
        return self.kill();
    }

    /// Kills every process in the group; whether that was delivered. Only call it while the
    /// leader is unreaped: on unix a reaped leader's id can be reused by another group.
    pub(crate) fn kill(&self) -> bool {
        #[cfg(unix)]
        return kill_id(self.id);
        #[cfg(windows)]
        return self.job.terminate().is_ok();
    }
}

/// SIGKILLs the process group whose id is `group` (a child [`spawn`] started: its id is its pid);
/// whether the signal was delivered.
///
/// macOS signals the processes the group has at that moment, and a child being forked then is not one
/// yet: it lives on, holding the pipes it inherited, and whoever reads them to the end waits for as long
/// as it runs (#5639). Its parent can't die before that fork is done, so the group is signaled until
/// macOS finds nobody alive in it (zombies don't count). Linux doesn't finish a fork whose parent has
/// a signal waiting, so once is enough, and there a zombie does count.
#[cfg(unix)]
pub(crate) fn kill_id(group: u32) -> bool {
    use rustix::process::{Pid, Signal, kill_process_group};
    let Some(pid) = i32::try_from(group).ok().and_then(Pid::from_raw) else { return false };
    let mut delivered = false;
    // A process that got the signal needs CPU time to die, which a full host may not give it for a while.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while kill_process_group(pid, Signal::KILL).is_ok() {
        delivered = true;
        if !cfg!(target_os = "macos") || std::time::Instant::now() >= until {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    delivered
}

/// Windows has no group to kill by id: a [`Group`]'s job does that, and a job whose handle closed
/// (its process died without a stop) already took its children with it.
#[cfg(not(unix))]
pub(crate) fn kill_id(_: u32) -> bool {
    false
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::{BufRead, BufReader, Read};
    use std::process::Stdio;
    use std::time::Duration;

    use super::*;

    #[test]
    fn kill_ends_the_child_and_what_it_started() {
        // The shell starts a grandchild that shares its stdout, says so, then waits on it. The
        // pipe reaches its end only when both writers are gone, whoever reaps them.
        let (mut child, group) =
            spawn(Command::new("sh").args(["-c", "sleep 60 & echo started; wait"]).stdout(Stdio::piped())).expect("spawn sh");
        assert_eq!(group.id(), child.id());
        let mut out = BufReader::new(child.stdout.take().expect("stdout"));
        let mut line = String::new();
        out.read_line(&mut line).expect("started");
        assert_eq!(line.trim(), "started");
        assert!(group.kill(), "the group was signaled");
        child.wait().expect("reap");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || tx.send(out.read_to_end(&mut Vec::new()).is_ok()));
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(true), "the grandchild outlived its group");
    }

    /// Killed at any moment, so also while the shell forks its child: on macOS one signal missed about one
    /// child in 60 (#5639).
    #[test]
    fn a_child_being_forked_dies_with_its_group() {
        std::thread::scope(|scope| {
            for worker in 0..8u64 {
                scope.spawn(move || {
                    for round in 0..40 {
                        let mut command = Command::new("sh");
                        let (mut child, group) =
                            spawn(command.args(["-c", "sleep 60 & sleep 60 & wait"]).stdout(Stdio::piped())).expect("spawn sh");
                        let mut out = child.stdout.take().expect("stdout");
                        std::thread::sleep(Duration::from_micros((round * 8 + worker) * 50));
                        assert!(group.kill(), "the group was signaled");
                        let (tx, rx) = std::sync::mpsc::channel();
                        std::thread::spawn(move || tx.send(out.read_to_end(&mut Vec::new()).is_ok()));
                        let ended = rx.recv_timeout(Duration::from_secs(10));
                        // Whoever is left goes before the leader's id is given up.
                        group.kill();
                        child.wait().expect("reap");
                        assert_eq!(ended, Ok(true), "a child outlived its group, killed in round {round}");
                    }
                });
            }
        });
    }

    #[test]
    fn a_group_that_fails_to_start_is_an_error() {
        let error = spawn(&mut Command::new("simee-procgroup-no-such-program")).expect_err("no program");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
