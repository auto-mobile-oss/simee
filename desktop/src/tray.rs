//! The tray item (menu bar item) as data (#3444, part of #2501): the icon's state, the menu and the
//! notification a long job leaves when it ends. Every host builds and tests it; only the native
//! `NSStatusItem` and notification calls, behind `cfg(target_os = "macos")`, are left to #2501.
//!
//! - **Source of truth:** [`crate::jobs::Jobs`]. The icon and the menu are derived from it on every
//!   call; the tray keeps only whether a job failed that nobody has seen yet.
//! - **Icon:** busy while any device has a job, failed when the last jobs to end failed and the
//!   window hasn't been shown since, idle otherwise.
//! - **Menu:** open the window, the running jobs (one disabled line each, by device name), quit.
//! - **Notifications:** one per job that ran at least [`LONG_JOB`] and ended while the window was
//!   unfocused; quick jobs and jobs that end under the user's eyes stay quiet.

#![cfg_attr(not(test), allow(dead_code))]

use std::time::Duration;

use crate::jobs::{Finished, Jobs};

/// A job that ran this long is worth a notification when it ends.
pub const LONG_JOB: Duration = Duration::from_secs(10);

/// What the tray's icon shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Idle,
    Busy,
    Failed,
}

/// One line of the tray's menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    /// Shows and focuses the main window.
    OpenWindow,
    /// A running job, as a disabled line: "Pixel 8: Booting…".
    Job {
        udid: String,
        text: String,
    },
    Separator,
    Quit,
}

/// A notification to raise: a title and a body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub title: String,
    pub body: String,
}

/// The tray's own state.
#[derive(Default)]
pub struct Tray {
    /// A job failed since the window was last shown.
    failed: bool,
}

impl Tray {
    /// The icon for the jobs now.
    pub fn icon(&self, jobs: &Jobs) -> Icon {
        if jobs.any() {
            Icon::Busy
        } else if self.failed {
            Icon::Failed
        } else {
            Icon::Idle
        }
    }

    /// The menu for the jobs now; `name` gives a device's display name from its UDID.
    pub fn menu(&self, jobs: &Jobs, name: impl Fn(&str) -> String) -> Vec<Item> {
        let mut items = vec![Item::OpenWindow];
        let running: Vec<Item> =
            jobs.others(None).map(|(udid, label)| Item::Job { udid: udid.to_owned(), text: format!("{}: {label}", name(udid)) }).collect();
        if !running.is_empty() {
            items.push(Item::Separator);
            items.extend(running);
        }
        items.push(Item::Separator);
        items.push(Item::Quit);
        items
    }

    /// Takes the jobs that just ended: a failure marks the icon, and the notifications to raise
    /// come back. `focused` is whether the window has focus now.
    pub fn ended(&mut self, done: &[Finished], focused: bool, name: impl Fn(&str) -> String) -> Vec<Notification> {
        let mut notes = Vec::new();
        for job in done {
            let failed = job.result.is_err();
            self.failed |= failed;
            if focused || job.elapsed < LONG_JOB {
                continue;
            }
            let what = job.label.trim_end_matches('…');
            let body = match &job.result {
                Ok(()) => format!("{what} finished"),
                Err(e) => format!("{what} failed: {e}"),
            };
            notes.push(Notification { title: name(&job.udid), body });
        }
        notes
    }

    /// The window was shown or focused: a failure it now shows no longer marks the icon.
    pub fn window_shown(&mut self) {
        self.failed = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{BOOTING, SHUTTING_DOWN};
    use std::sync::mpsc;
    use std::time::Instant;

    fn name(udid: &str) -> String {
        format!("Device {udid}")
    }

    fn done(udid: &str, secs: u64, result: Result<(), String>) -> Finished {
        Finished { udid: udid.into(), label: BOOTING, elapsed: Duration::from_secs(secs), result }
    }

    /// Starts a job that waits for the returned sender.
    fn start(jobs: &mut Jobs, udid: &str, label: &'static str) -> mpsc::Sender<()> {
        let (tx, rx) = mpsc::channel::<()>();
        jobs.start(
            udid,
            label,
            Box::new(move || {
                rx.recv().ok();
                Ok(())
            }),
            None,
        )
        .expect("starts");
        tx
    }

    fn drain(jobs: &mut Jobs) -> Vec<Finished> {
        let start = Instant::now();
        loop {
            let f = jobs.finished();
            if !f.is_empty() {
                return f;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "a job finished");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn the_icon_follows_jobs_starting_finishing_and_failing() {
        let (mut jobs, mut tray) = (Jobs::default(), Tray::default());
        assert_eq!(tray.icon(&jobs), Icon::Idle);
        let gate = start(&mut jobs, "A", BOOTING);
        assert_eq!(tray.icon(&jobs), Icon::Busy);
        gate.send(()).expect("release");
        let finished = drain(&mut jobs);
        tray.ended(&finished, true, name);
        assert_eq!(tray.icon(&jobs), Icon::Idle, "a job that went well leaves no mark");

        jobs.start("B", BOOTING, Box::new(|| Err("no display".into())), None).expect("starts");
        let finished = drain(&mut jobs);
        tray.ended(&finished, true, name);
        assert_eq!(tray.icon(&jobs), Icon::Failed);
        let gate = start(&mut jobs, "C", BOOTING);
        assert_eq!(tray.icon(&jobs), Icon::Busy, "a running job outranks an old failure");
        gate.send(()).expect("release");
        drain(&mut jobs);
        assert_eq!(tray.icon(&jobs), Icon::Failed);
        tray.window_shown();
        assert_eq!(tray.icon(&jobs), Icon::Idle, "showing the window clears it");
    }

    #[test]
    fn the_menu_lists_running_jobs() {
        let (mut jobs, tray) = (Jobs::default(), Tray::default());
        assert_eq!(tray.menu(&jobs, name), [Item::OpenWindow, Item::Separator, Item::Quit]);
        let _a = start(&mut jobs, "A", BOOTING);
        let _b = start(&mut jobs, "B", SHUTTING_DOWN);
        assert_eq!(
            tray.menu(&jobs, name),
            [
                Item::OpenWindow,
                Item::Separator,
                Item::Job { udid: "A".into(), text: "Device A: Booting…".into() },
                Item::Job { udid: "B".into(), text: "Device B: Shutting down…".into() },
                Item::Separator,
                Item::Quit,
            ]
        );
    }

    #[test]
    fn a_long_job_ending_while_unfocused_notifies_and_a_short_one_does_not() {
        let mut tray = Tray::default();
        let notes = tray.ended(&[done("A", 12, Ok(())), done("B", 3, Ok(()))], false, name);
        assert_eq!(notes, [Notification { title: "Device A".into(), body: "Booting finished".into() }]);
    }

    #[test]
    fn the_threshold_is_inclusive_and_a_focused_window_gets_none() {
        let mut tray = Tray::default();
        assert_eq!(tray.ended(&[done("A", 10, Ok(()))], false, name).len(), 1);
        assert_eq!(tray.ended(&[done("A", 9, Ok(()))], false, name).len(), 0);
        assert!(tray.ended(&[done("A", 60, Ok(()))], true, name).is_empty());
    }

    #[test]
    fn a_failure_notifies_with_its_reason_and_marks_the_icon_even_when_short() {
        let (jobs, mut tray) = (Jobs::default(), Tray::default());
        let notes = tray.ended(&[done("A", 20, Err("no display".into()))], false, name);
        assert_eq!(notes, [Notification { title: "Device A".into(), body: "Booting failed: no display".into() }]);
        assert!(tray.ended(&[done("B", 1, Err("x".into()))], false, name).is_empty());
        assert_eq!(tray.icon(&jobs), Icon::Failed);
    }
}
