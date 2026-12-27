//! When a broker session is released (#5119): AutoMobile's rules (`sessionLivenessWindows.ts`,
//! `SessionHeartbeatMonitor.ts`). Pure: every time is milliseconds since the Unix epoch, passed in.
//!
//! - **Idle**: [`IDLE_MS`] after the end of its last call, whoever still heartbeats. A one-shot CLI
//!   session may have asked for a longer window, up to [`MAX_ONE_SHOT_IDLE_MS`].
//! - **Owner gone**: no heartbeat for [`OWNER_GONE_MS`]. With a scan every
//!   [`SCAN_MS`] that is at most 10 s after the last one. A one-shot CLI session has no owner
//!   between its calls, so only the idle window ends it.
//!
//! A server sets other windows with [`Windows`] (#5462), and a session may ask for shorter ones.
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
/// How long after its last heartbeat an owner is gone: AutoMobile's 4 s lease and 4 s of grace.
pub const OWNER_GONE_MS: u64 = 8_000;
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
    #[serde(default = "owner_gone_ms")]
    pub owner_gone_ms: u64,
}

fn owner_gone_ms() -> u64 {
    OWNER_GONE_MS
}

impl Rules {
    /// The rules of a client that heartbeats, on a server with the default windows.
    pub const HEARTBEAT: Rules = Rules { one_shot: false, idle_ms: IDLE_MS, owner_gone_ms: OWNER_GONE_MS };
}

/// The variable that sets a server's [`Windows`]: `idle_s=60,owner_gone_s=20`.
pub const WINDOWS_ENV: &str = "SIMEE_SESSION_WINDOWS";
/// The keys of [`Windows`], in the variable and the host config's `[sessions]`.
pub const WINDOW_KEYS: [&str; 6] = ["heartbeat_s", "owner_gone_s", "idle_s", "max_idle_s", "min_owner_gone_s", "min_idle_s"];

/// The windows a server gives its sessions (#5462), in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Windows {
    /// How often a client is told to heartbeat.
    pub heartbeat_s: u64,
    pub owner_gone_s: u64,
    pub idle_s: u64,
    /// The longest idle window a one-shot CLI session may ask for.
    pub max_idle_s: u64,
    /// The shortest windows a session may ask for.
    pub min_owner_gone_s: u64,
    pub min_idle_s: u64,
}

impl Default for Windows {
    fn default() -> Windows {
        Windows {
            heartbeat_s: HEARTBEAT_MS / 1000,
            owner_gone_s: OWNER_GONE_MS / 1000,
            idle_s: IDLE_MS / 1000,
            max_idle_s: MAX_ONE_SHOT_IDLE_MS / 1000,
            min_owner_gone_s: 4,
            min_idle_s: 10,
        }
    }
}

impl Windows {
    /// The defaults with what `text` sets, or what is wrong with it.
    pub fn parse(text: &str) -> Result<Windows, String> {
        let mut w = Windows::default();
        for pair in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=').ok_or_else(|| format!("`{pair}` isn't `key=seconds`"))?;
            let seconds: u64 = value.trim().parse().map_err(|_| format!("`{pair}`: a whole number of seconds is needed"))?;
            let (slot, min, max) = match key.trim() {
                "heartbeat_s" => (&mut w.heartbeat_s, 1, 60),
                // The clients heartbeat every 2 s whatever they are told, and may miss one.
                "owner_gone_s" => (&mut w.owner_gone_s, 4, 3_600),
                "min_owner_gone_s" => (&mut w.min_owner_gone_s, 4, 3_600),
                "idle_s" => (&mut w.idle_s, 5, 3_600),
                "min_idle_s" => (&mut w.min_idle_s, 5, 3_600),
                // As long as a device lease can be.
                "max_idle_s" => (&mut w.max_idle_s, 5, 3_600),
                other => return Err(format!("unknown key `{other}` (known: {})", WINDOW_KEYS.join(", "))),
            };
            if !(min..=max).contains(&seconds) {
                return Err(format!("{} must be {min}-{max}", key.trim()));
            }
            *slot = seconds;
        }
        if w.owner_gone_s < 2 * w.heartbeat_s {
            return Err(format!("owner_gone_s ({}) must be at least twice heartbeat_s ({})", w.owner_gone_s, w.heartbeat_s));
        }
        // A floor is for what sessions ask for: it never raises the server's own window.
        w.min_owner_gone_s = w.min_owner_gone_s.max(2 * w.heartbeat_s).min(w.owner_gone_s);
        w.min_idle_s = w.min_idle_s.min(w.idle_s);
        w.max_idle_s = w.max_idle_s.max(w.idle_s);
        Ok(w)
    }

    /// The rules `session_open`'s `one_shot`, `idle_s` and `owner_gone_s` ask for, or why they can't be had.
    pub fn rules(&self, one_shot: bool, idle_s: Option<u64>, owner_gone_s: Option<u64>) -> Result<Rules, String> {
        let max_idle = if one_shot { self.max_idle_s } else { self.idle_s };
        if idle_s.is_some_and(|s| !(self.min_idle_s..=max_idle).contains(&s)) {
            let why = if one_shot { "" } else { ": only a one-shot CLI session (`simee session-open --idle-s`) can ask for longer" };
            return Err(format!("idle_s must be {}-{max_idle}{why}", self.min_idle_s));
        }
        if one_shot && owner_gone_s.is_some() {
            return Err(
                "`owner_gone_s` is for a client that heartbeats: a one-shot CLI session has none, and only its idle window ends it".into(),
            );
        }
        if owner_gone_s.is_some_and(|s| !(self.min_owner_gone_s..=self.owner_gone_s).contains(&s)) {
            return Err(format!("owner_gone_s must be {}-{}", self.min_owner_gone_s, self.owner_gone_s));
        }
        Ok(Rules {
            one_shot,
            idle_ms: idle_s.unwrap_or(self.idle_s) * 1000,
            owner_gone_ms: owner_gone_s.unwrap_or(self.owner_gone_s) * 1000,
        })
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
    (!rules.one_shot && now.saturating_sub(alive) > rules.owner_gone_ms).then_some(Lapse::OwnerGone)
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
        let window = OWNER_GONE_MS;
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
        let w = Windows::default();
        let rules = w.rules(true, Some(3_600), None).expect("an hour");
        assert_eq!(lapse(rules, seen(T, 0), Some(0), T + MAX_ONE_SHOT_IDLE_MS - 1), None);
        assert_eq!(lapse(rules, seen(T, 0), Some(0), T + MAX_ONE_SHOT_IDLE_MS), Some(Lapse::Idle));
        assert_eq!(w.rules(true, None, None), Ok(Rules { one_shot: true, ..Rules::HEARTBEAT }));
        for bad in [0, 9, 3_601] {
            assert_eq!(w.rules(true, Some(bad), None), Err("idle_s must be 10-3600".to_owned()));
        }
        assert!(w.rules(true, None, Some(6)).expect_err("no owner").contains("owner_gone_s"));
    }

    #[test]
    fn a_heartbeating_session_may_only_shorten_the_servers_windows() {
        let w = Windows::default();
        assert_eq!(w.rules(false, None, None), Ok(Rules::HEARTBEAT));
        let short = w.rules(false, Some(30), Some(4)).expect("shorter");
        assert_eq!(lapse(short, seen(T, T), Some(0), T + 4_001), Some(Lapse::OwnerGone));
        assert_eq!(lapse(short, seen(T, T + 29_000), Some(0), T + 30_000), Some(Lapse::Idle));
        assert!(w.rules(false, Some(121), None).expect_err("longer").starts_with("idle_s must be 10-120: only a one-shot"));
        for bad in [3, 9] {
            assert_eq!(w.rules(false, None, Some(bad)), Err("owner_gone_s must be 4-8".to_owned()));
        }
    }

    #[test]
    fn a_server_sets_its_windows_and_a_mistake_is_named() {
        assert_eq!(Windows::parse(""), Ok(Windows::default()));
        let w = Windows::parse("idle_s=600, owner_gone_s=60,heartbeat_s=5").expect("windows");
        assert_eq!((w.idle_s, w.owner_gone_s, w.heartbeat_s, w.min_owner_gone_s), (600, 60, 5, 10));
        assert_eq!(w.rules(false, None, None), Ok(Rules { one_shot: false, idle_ms: 600_000, owner_gone_ms: 60_000 }));
        // A window below the default floor is its own floor.
        let short = Windows::parse("idle_s=5").expect("windows");
        assert_eq!(short.rules(false, None, None).map(|r| r.idle_ms), Ok(5_000));
        assert_eq!(short.rules(false, Some(6), None).map_err(|e| e.starts_with("idle_s must be 5-5")), Err(true));
        for (bad, says) in [
            ("idle", "key=seconds"),
            ("idle_s=x", "whole number"),
            ("idel_s=5", "unknown key `idel_s`"),
            ("idle_s=3601", "idle_s must be 5-3600"),
            ("owner_gone_s=3", "owner_gone_s must be 4-3600"),
            ("heartbeat_s=5", "at least twice heartbeat_s"),
        ] {
            assert!(Windows::parse(bad).expect_err(bad).contains(says), "{bad}");
        }
    }

    /// A record from before the window was one of its rules.
    #[test]
    fn rules_without_an_owner_window_have_the_default() {
        assert_eq!(serde_json::from_str::<Rules>(r#"{"one_shot": false, "idle_ms": 120000}"#).expect("reads"), Rules::HEARTBEAT);
    }
}
