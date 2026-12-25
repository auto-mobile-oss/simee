//! When a broker session is released (#5119): AutoMobile's rules (`sessionLivenessWindows.ts`,
//! `SessionHeartbeatMonitor.ts`). Pure: every time is milliseconds since the Unix epoch, passed in.
//!
//! - **Idle**: [`IDLE_MS`] after the end of its last call, whoever still heartbeats. A one-shot CLI
//!   session may have asked for a longer window, up to [`MAX_ONE_SHOT_IDLE_MS`].
//! - **Owner gone**: no heartbeat for [`OWNER_LEASE_MS`] plus [`GRACE_MS`]. With a scan every
//!   [`SCAN_MS`] that is at most 10 s after the last one. A one-shot CLI session has no owner
//!   between its calls, so only the idle window ends it.
//!
//! A call in flight keeps its session: the caller of [`lapse`] checks that before it releases
//! anything, since only it can see the calls of every process.

use serde::{Deserialize, Serialize};

/// The idle window, from the end of the session's last call.
pub const IDLE_MS: u64 = 120_000;
/// The longest idle window a one-shot CLI session may ask for.
pub const MAX_ONE_SHOT_IDLE_MS: u64 = 3_600_000;
/// How often a client heartbeats: it can miss three in a row.
pub const HEARTBEAT_MS: u64 = 2_000;
/// How long after a heartbeat the owner still counts as alive.
pub const OWNER_LEASE_MS: u64 = 4_000;
/// How long a session whose owner missed that is kept for it.
pub const GRACE_MS: u64 = 4_000;
/// How often a long-lived process looks for sessions to release.
pub const SCAN_MS: u64 = 2_000;
/// A scan this long after the one before means this process, or the host, stood still.
const LATE_SCAN_MS: u64 = 2 * SCAN_MS;

/// Why a session is released.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lapse {
    /// No call for its idle window.
    Idle,
    /// No heartbeat from its owner.
    OwnerGone,
}

/// What ends a session, chosen when it opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rules {
    /// Its client is a CLI that exits after each call, and so can't heartbeat.
    pub one_shot: bool,
    pub idle_ms: u64,
}

impl Rules {
    /// The rules of a client that heartbeats.
    pub const HEARTBEAT: Rules = Rules { one_shot: false, idle_ms: IDLE_MS };

    /// The rules `session_open`'s `one_shot` and `idle_s` ask for, or why they can't be had.
    pub fn new(one_shot: bool, idle_s: Option<u64>) -> Result<Rules, String> {
        let Some(idle_s) = idle_s else { return Ok(Rules { one_shot, idle_ms: IDLE_MS }) };
        if !one_shot {
            return Err(format!(
                "`idle_s` is only for a one-shot CLI session (`simee session-open --idle-s`), whose client can't heartbeat between \
                 calls: any other session is released {} s after its last call ends",
                IDLE_MS / 1000
            ));
        }
        let (min, max) = (IDLE_MS / 1000, MAX_ONE_SHOT_IDLE_MS / 1000);
        if !(min..=max).contains(&idle_s) {
            return Err(format!("idle_s must be {min}-{max}"));
        }
        Ok(Rules { one_shot, idle_ms: idle_s * 1000 })
    }
}

/// What was last seen of a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    /// The start or end of its last call.
    pub call_ms: u64,
    pub heartbeat_ms: u64,
}

/// Whether the session's time is up at `now`. `watching_since` is when this process began to look
/// without a break ([`Watch::since`]): an owner is given the whole lease and grace from then, because
/// one that couldn't reach a server (a restart, a host asleep) isn't gone. `None`: this process
/// doesn't watch, and says nothing about owners. A call is as good as a heartbeat.
pub fn lapse(rules: Rules, seen: Seen, watching_since: Option<u64>, now: u64) -> Option<Lapse> {
    if now.saturating_sub(seen.call_ms) >= rules.idle_ms {
        return Some(Lapse::Idle);
    }
    let alive = seen.heartbeat_ms.max(seen.call_ms).max(watching_since?);
    (!rules.one_shot && now.saturating_sub(alive) > OWNER_LEASE_MS + GRACE_MS).then_some(Lapse::OwnerGone)
}

/// A process's scans: since when they have come on time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Watch {
    since: u64,
    last: u64,
}

impl Watch {
    pub fn new(now: u64) -> Watch {
        Watch { since: now, last: now }
    }

    /// Notes a scan at `now`. One that is late starts the watch again: heartbeats may have been
    /// missed for this process's own reasons.
    pub fn scan(&mut self, now: u64) {
        if now.saturating_sub(self.last) > LATE_SCAN_MS {
            self.since = now;
        }
        self.last = now;
    }

    pub fn since(&self) -> u64 {
        self.since
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1_000_000;

    fn seen(call_ms: u64, heartbeat_ms: u64) -> Seen {
        Seen { call_ms, heartbeat_ms }
    }

    #[test]
    fn the_idle_window_runs_from_the_last_call_and_a_heartbeat_does_not_move_it() {
        for beat in [T, T + IDLE_MS - 1, T + IDLE_MS] {
            assert_eq!(lapse(Rules::HEARTBEAT, seen(T, beat), Some(0), T + IDLE_MS), Some(Lapse::Idle), "beat at {beat}");
        }
        assert_eq!(lapse(Rules::HEARTBEAT, seen(T, T + IDLE_MS - 1), Some(0), T + IDLE_MS - 1), None);
    }

    #[test]
    fn an_owner_is_gone_a_lease_and_a_grace_after_its_last_heartbeat() {
        let window = OWNER_LEASE_MS + GRACE_MS;
        let s = seen(T - 60_000, T);
        assert_eq!(lapse(Rules::HEARTBEAT, s, Some(0), T + window), None);
        assert_eq!(lapse(Rules::HEARTBEAT, s, Some(0), T + window + 1), Some(Lapse::OwnerGone));
        // Whenever the scan falls, the release is within the 10 s.
        assert_eq!(window + SCAN_MS, 10_000);
        // A call says the owner is there as a heartbeat does.
        assert_eq!(lapse(Rules::HEARTBEAT, seen(T, T - 60_000), Some(0), T + window), None);
    }

    #[test]
    fn a_process_judges_an_owner_only_after_it_has_watched_that_long() {
        let s = seen(T, T);
        let late = T + 60_000;
        assert_eq!(lapse(Rules::HEARTBEAT, s, None, late), None, "a process that doesn't watch");
        assert_eq!(lapse(Rules::HEARTBEAT, s, Some(late - 1_000), late), None, "a server that just started");
        assert_eq!(lapse(Rules::HEARTBEAT, s, Some(late - 9_000), late), Some(Lapse::OwnerGone));
        // The idle window needs no watcher.
        assert_eq!(lapse(Rules::HEARTBEAT, s, None, T + IDLE_MS), Some(Lapse::Idle));
    }

    #[test]
    fn a_late_scan_starts_the_watch_again() {
        let mut w = Watch::new(T);
        w.scan(T + SCAN_MS);
        w.scan(T + 2 * SCAN_MS + 500);
        assert_eq!(w.since(), T);
        // The host slept for an hour.
        w.scan(T + 3_600_000);
        assert_eq!(w.since(), T + 3_600_000);
    }

    #[test]
    fn a_one_shot_session_has_no_owner_to_lose_and_may_ask_for_up_to_an_hour() {
        let rules = Rules::new(true, Some(3_600)).expect("an hour");
        assert_eq!(lapse(rules, seen(T, 0), Some(0), T + MAX_ONE_SHOT_IDLE_MS - 1), None);
        assert_eq!(lapse(rules, seen(T, 0), Some(0), T + MAX_ONE_SHOT_IDLE_MS), Some(Lapse::Idle));
        assert_eq!(Rules::new(true, None), Ok(Rules { one_shot: true, idle_ms: IDLE_MS }));
        for bad in [0, 119, 3_601] {
            assert_eq!(Rules::new(true, Some(bad)), Err("idle_s must be 120-3600".to_owned()));
        }
        assert!(Rules::new(false, Some(600)).expect_err("a heartbeating client").contains("only for a one-shot CLI session"));
        assert_eq!(Rules::new(false, None), Ok(Rules::HEARTBEAT));
    }
}
