//! Parking an Android device on simee's emu (#2717): the guest's clock frozen with the console's
//! `clock freeze` (every vCPU held at the gate, so the guest runs nothing) and let run again with
//! `clock resume`. The guest's wall clock falls behind by the time it was frozen and nothing in
//! the guest corrects it (measured 2026-12-08, `auto_time=1`), so an unpark steps it forward by
//! that time. This is the record a park leaves and the arithmetic; `sim-api`'s `android_park.rs`
//! sends the commands.

use emu_proto::guest_time::{Mode, Status};
use serde::{Deserialize, Serialize};

/// The directory, under the iOS ledgers' (`crate::park::PARKED_DIR`), that holds Android parks.
pub const ANDROID_DIR: &str = "android";

/// What a park leaves: which emu froze the guest, when, and the clock's lead then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// The AVD's name (its UDID in simee).
    pub avd: String,
    /// The emu process that froze it: a record whose emu isn't the one running now (the device
    /// shut down or rebooted) is stale, and its guest isn't frozen.
    pub pid: i32,
    /// When it was parked, seconds since the Unix epoch.
    pub since_s: u64,
    /// `clock status`'s `lead_ns` right after the freeze. Frozen, the lead falls by the host time
    /// that passes, so the lead at resume says how long the guest stood still.
    pub lead_ns: i64,
    /// The guest's wall clock minus the host's, in milliseconds, read just before the freeze
    /// (`None` when adb didn't answer). An unpark sets the guest to host time plus this, so a clock
    /// Android corrected meanwhile isn't stepped twice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_skew_ms: Option<i64>,
    /// The same in whole seconds, as a park by an older simee wrote it; read only when
    /// `wall_skew_ms` is missing. Seconds lost up to a second each park and unpark, and the losses
    /// added up: the guest fell about half a second further behind the host every cycle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_skew_s: Option<i64>,
    /// When the park inflated the balloon (`balloon_mib`, #2719), the target it had before in MiB,
    /// which an unpark gives back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balloon_before_mib: Option<u64>,
}

impl Record {
    /// Whether the record is the running emu's (`pid`): only then is its guest the one it froze.
    pub fn is_of(&self, pid: i32) -> bool {
        self.pid == pid
    }

    /// How long the guest stood still, in whole milliseconds, given the lead `clock resume`
    /// answered with. Never negative: a lead that rose (a `clock step` while parked) means the
    /// guest's time moved on by itself.
    pub fn frozen_ms(&self, lead_at_resume_ns: i64) -> u64 {
        u64::try_from(self.lead_ns.saturating_sub(lead_at_resume_ns)).unwrap_or(0) / 1_000_000
    }
}

impl Record {
    /// The Unix time, in milliseconds, an unpark sets the guest's wall clock to at host time
    /// `host_ms`: host time plus the recorded skew. `None` for a record that has no skew.
    pub fn wall_target_ms(&self, host_ms: i64) -> Option<i64> {
        self.skew_ms().map(|skew| host_ms.saturating_add(skew))
    }

    /// The guest's wall clock minus the host's at the park, in milliseconds; `None` when none was kept.
    pub fn skew_ms(&self) -> Option<i64> {
        self.wall_skew_ms.or_else(|| self.wall_skew_s.map(|s| s.saturating_mul(1000)))
    }
}

/// How far a stepped guest clock may be from the skew it was stepped to before the step is
/// repeated, in milliseconds.
pub const STEP_RESIDUAL_MS: i64 = 200;

/// What to add to a second step's target after the first one landed `measured_ms` from the host's
/// clock when `wanted_ms` was asked for. The target is computed before adb carries it to the
/// guest, so on a loaded host the guest lands behind by that latency, and the next park records
/// the lag as the skew to keep (Tear's `clock-restored`, #4307). `None` when the guest is close
/// enough.
pub fn step_correction_ms(wanted_ms: i64, measured_ms: i64) -> Option<i64> {
    let lag = wanted_ms.saturating_sub(measured_ms);
    (lag.abs() > STEP_RESIDUAL_MS).then_some(lag)
}

/// The guest command a park reads the guest's wall clock with, to the nanosecond.
pub const SKEW_READ: [&str; 2] = ["date", "+%s.%N"];

/// The guest's wall clock minus the host's, in milliseconds, from what [`SKEW_READ`] printed and
/// the host's Unix time in milliseconds just before and just after the read (the guest's time is
/// taken against their midpoint). A `date` without `%N` (it prints the letters, or nothing after
/// the point) is read as the middle of its second. `None` when it printed no time.
pub fn skew_ms(date_out: &str, host_before_ms: i64, host_after_ms: i64) -> Option<i64> {
    let line = date_out.lines().map(str::trim).find(|l| !l.is_empty())?;
    let (secs, frac) = line.split_once('.').unwrap_or((line, ""));
    let secs = secs.parse::<i64>().ok().filter(|s| *s >= 0)?;
    let digits: String = frac.chars().take(3).collect();
    let frac_ms = if digits.len() == 3 && digits.bytes().all(|b| b.is_ascii_digit()) { digits.parse::<i64>().ok()? } else { 500 };
    let guest_ms = secs.checked_mul(1000)?.checked_add(frac_ms)?;
    let host_ms = host_before_ms + (host_after_ms - host_before_ms) / 2;
    Some(guest_ms - host_ms)
}

/// The record file of `avd`: `<name>.json`. AVD names are `[A-Za-z0-9._-]` (the SDK's rule); any
/// other name has no file, so no path can leave the directory.
pub fn record_file(avd: &str) -> Option<String> {
    let ok = !avd.is_empty() && !avd.starts_with('.') && avd.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    ok.then(|| format!("{avd}.json"))
}

/// The status line in a `clock` command's console reply (a `step` says how it stepped first); a
/// `KO` is the error emu gave, which says nothing was applied.
pub fn status_of(reply: &[String]) -> Result<Status, String> {
    if let Some(ko) = reply.iter().find_map(|l| l.trim().strip_prefix("KO:")) {
        return Err(ko.trim().to_owned());
    }
    reply
        .iter()
        .find_map(|l| Status::parse(l.trim()))
        .ok_or_else(|| format!("emu's console answered no clock status: {}", reply.join(" | ")))
}

/// Whether the clock `status` describes is frozen.
pub fn is_frozen(status: &Status) -> bool {
    matches!(status.mode, Mode::Frozen(_))
}

/// The smallest step of the guest's wall clock an unpark makes: the clock is set to the second
/// (`date +%s`), so a shorter freeze is left alone.
pub const MIN_STEP_MS: u64 = 1000;

/// Reads a parked Android device can answer without its guest running: `info` (the AVD's files
/// and emu's advertisement) and `thumbnail` (a file on the host). Everything else that reaches a
/// device goes through adb or the guest, which hang while it is frozen, so it unparks first.
pub fn answers_parked(method: &str) -> bool {
    matches!(method, "info" | "thumbnail")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(lead_ns: i64) -> Record {
        Record {
            avd: "spare-1".into(),
            pid: 4242,
            since_s: 1_795_000_000,
            lead_ns,
            wall_skew_ms: None,
            wall_skew_s: None,
            balloon_before_mib: None,
        }
    }

    #[test]
    fn the_frozen_time_is_how_far_the_lead_fell() {
        // Frozen for 123.1 s (the 2026-12-08 run), from a guest already 5 s behind.
        assert_eq!(record(-5_000_000_000).frozen_ms(-128_100_000_000), 123_100);
        // Sub-millisecond remainders are dropped; a lead that rose is no time frozen.
        assert_eq!(record(0).frozen_ms(-1_999_999), 1);
        assert_eq!(record(0).frozen_ms(3_600_000_000_000), 0);
        assert_eq!(record(i64::MAX).frozen_ms(i64::MIN), u64::try_from(i64::MAX).expect("max") / 1_000_000);
    }

    #[test]
    fn the_wall_clock_target_is_host_time_plus_the_recorded_skew() {
        let mut r = record(0);
        assert_eq!(r.wall_target_ms(1_800_000_000_500), None, "no skew recorded: no target");
        r.wall_skew_s = Some(-3);
        assert_eq!(r.wall_target_ms(1_800_000_000_500), Some(1_799_999_997_500), "an older simee's seconds");
        r.wall_skew_ms = Some(-380);
        assert_eq!(r.wall_target_ms(1_800_000_000_500), Some(1_800_000_000_120), "milliseconds win over seconds");
        // A record from before the skew was kept still parses.
        let old: Record = serde_json::from_str(r#"{"avd":"a","pid":1,"since_s":2,"lead_ns":3}"#).expect("old record");
        assert_eq!((old.wall_skew_ms, old.wall_skew_s), (None, None));
        let old: Record = serde_json::from_str(r#"{"avd":"a","pid":1,"since_s":2,"lead_ns":3,"wall_skew_s":-1}"#).expect("seconds");
        assert_eq!(old.wall_target_ms(10_000), Some(9_000));
        assert!(!serde_json::to_string(&record(0)).expect("json").contains("wall_skew"));
    }

    /// Each unpark's step lands late by adb's latency and the next park keeps that lag as the skew
    /// to restore, so without a correction the guest fell behind by the latency every cycle (#4307:
    /// 0.5 s a cycle on a loaded host, past 2 s in four).
    #[test]
    fn a_step_that_landed_late_is_corrected_so_cycles_do_not_accumulate() {
        let latency_ms = 600;
        let host = 1_800_000_000_000;
        // A step to `target` lands `latency_ms` after the host time it was computed from.
        let landed = |target: i64| target - (host + latency_ms);
        let mut skew = 0;
        for _ in 0..6 {
            let mut r = record(0);
            r.wall_skew_ms = Some(skew);
            let mut now = landed(r.wall_target_ms(host).expect("target"));
            if let Some(extra) = step_correction_ms(skew, now) {
                now = landed(r.wall_target_ms(host).expect("target") + extra);
            }
            skew = now;
        }
        assert!(skew.abs() <= STEP_RESIDUAL_MS, "{skew}");
    }

    #[test]
    fn a_step_within_the_residual_is_left_alone() {
        assert_eq!(step_correction_ms(-384, -300), None);
        assert_eq!(step_correction_ms(0, -600), Some(600));
        assert_eq!(step_correction_ms(0, 600), Some(-600));
    }

    #[test]
    fn the_skew_is_read_to_the_millisecond_against_the_reads_midpoint() {
        // The 2026-12-12 device run: the guest 384 ms behind.
        assert_eq!(skew_ms("1800000000.366123456\n", 1_800_000_000_740, 1_800_000_000_760), Some(-384));
        assert_eq!(skew_ms("\r\n1800000002.000000000\r\n", 1_800_000_000_000, 1_800_000_000_000), Some(2_000));
        // A `date` without %N: the middle of its second.
        assert_eq!(skew_ms("1800000000.%N", 1_800_000_000_000, 1_800_000_000_000), Some(500));
        assert_eq!(skew_ms("1800000000.N", 1_800_000_000_000, 1_800_000_000_000), Some(500));
        assert_eq!(skew_ms("1800000000", 1_800_000_000_000, 1_800_000_000_000), Some(500));
        for bad in ["", "date: bad format", "-5.000000000", "x.123"] {
            assert_eq!(skew_ms(bad, 0, 0), None, "{bad:?}");
        }
    }

    /// A spare is parked and unparked again and again. Each unpark sets the guest's clock to host
    /// time plus the skew read at the park; in milliseconds that holds the skew where it was. In
    /// whole seconds (`date +%s` against the host's seconds, the target from the host's whole
    /// second) each cycle lost the host's and the guest's fractions of a second, and the guest
    /// drifted behind by about 0.5 s a cycle (-0.38 s to -0.96 s in one 20 s park on a device).
    #[test]
    fn parking_over_and_over_keeps_the_guest_clock_where_it_was() {
        let mut guest_minus_host_ms = -384_i64;
        // Host times with varied fractions of a second, as a farm's parks and unparks fall.
        let mut host_ms = 1_800_000_000_123_i64;
        for cycle in 0..200 {
            let guest_ms = host_ms + guest_minus_host_ms;
            let out = format!("{}.{:03}000000", guest_ms / 1000, guest_ms % 1000);
            let mut r = record(0);
            r.wall_skew_ms = skew_ms(&out, host_ms - 15, host_ms + 15);
            host_ms += 120_000 + (cycle * 337) % 1000;
            guest_minus_host_ms = r.wall_target_ms(host_ms).expect("target") - host_ms;
            host_ms += 30_000 + (cycle * 571) % 1000;
        }
        assert!((guest_minus_host_ms + 384).abs() <= 1, "drifted to {guest_minus_host_ms} ms");
    }

    #[test]
    fn a_record_belongs_to_the_emu_that_froze_the_guest() {
        let r = record(0);
        assert!(r.is_of(4242));
        assert!(!r.is_of(4243), "a reboot is a new emu, whose guest isn't frozen");
        let text = serde_json::to_string(&r).expect("json");
        assert_eq!(serde_json::from_str::<Record>(&text).expect("back"), r);
    }

    #[test]
    fn only_an_avd_name_has_a_record_file() {
        assert_eq!(record_file("Pixel_9_API_36").as_deref(), Some("Pixel_9_API_36.json"));
        assert_eq!(record_file("spare-1.b").as_deref(), Some("spare-1.b.json"));
        for bad in ["", ".hidden", "../x", "a/b", "a b", "a\\b"] {
            assert_eq!(record_file(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_status_line_is_read_from_the_reply_and_a_ko_is_the_error() {
        let frozen = ["state=frozen rate=1 guest_ns=10 host_ns=20 lead_ns=-10 applied=yes".to_owned(), "OK".to_owned()];
        let s = status_of(&frozen).expect("status");
        assert!(is_frozen(&s));
        assert_eq!(s.lead_ns, -10);
        let running = ["state=running rate=1 guest_ns=10 host_ns=10 lead_ns=0 applied=yes".to_owned(), "OK".to_owned()];
        assert!(!is_frozen(&status_of(&running).expect("status")));
        let ko = ["KO: no hypervisor clock here: nothing was applied".to_owned()];
        assert_eq!(status_of(&ko), Err("no hypervisor clock here: nothing was applied".into()));
        // The stock emulator has no `clock` command: its help, not a status.
        let stock = ["KO: unknown command, try 'help'".to_owned()];
        assert!(status_of(&stock).expect_err("stock").contains("unknown command"));
        assert!(status_of(&["OK".to_owned()]).expect_err("nothing").contains("no clock status"));
    }

    #[test]
    fn only_host_side_reads_leave_an_android_device_parked() {
        assert!(answers_parked("info") && answers_parked("thumbnail"));
        // These answer from the host on iOS, but reach adb or the guest on Android.
        for m in ["screen", "screenshot", "processes", "tap"] {
            assert!(!answers_parked(m), "{m}");
        }
    }
}
