//! What CoreSimulator leaves behind for a device that is gone (#2748): a per-device temp directory
//! (`/private/var/tmp/com.apple.CoreSimulator.SimDevice.<UDID>/`, rotated `launchd.log` files) and
//! a per-device log directory (`~/Library/Logs/CoreSimulator/<UDID>/`). Pure: which directory
//! names are a device's, which UDIDs are running, and whether a directory is an orphan. `sim-api`
//! reads the host into these and removes what a reviewed `reclaim` plan selected.
//!
//! A directory is an orphan only when every check passes: its UDID is in no known device set, no
//! `launchd_sim` runs for it, and its newest file is older than [`MIN_AGE_SECS`]. A UDID that is
//! known or running is live whatever the age, and a directory whose age can't be told is kept.

use std::collections::BTreeSet;

/// The directory-name prefix of a device's temp directory.
pub const TMP_PREFIX: &str = "com.apple.CoreSimulator.SimDevice.";

/// How long a directory's newest file must have been untouched before it is an orphan.
pub const MIN_AGE_SECS: u64 = 86_400;

/// Which of the two places a leftover is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// `/private/var/tmp/com.apple.CoreSimulator.SimDevice.<UDID>`
    Tmp,
    /// `~/Library/Logs/CoreSimulator/<UDID>`
    Log,
}

impl Place {
    /// The inventory `source` a leftover of this place is listed as.
    pub fn source(self) -> &'static str {
        match self {
            Place::Tmp => "coresim_tmp",
            Place::Log => "coresim_log",
        }
    }

    pub fn from_source(source: &str) -> Option<Place> {
        match source {
            "coresim_tmp" => Some(Place::Tmp),
            "coresim_log" => Some(Place::Log),
            _ => None,
        }
    }
}

/// Whether `s` is a UDID: 8-4-4-4-12 hexadecimal digits.
pub fn is_udid(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 5 && groups.iter().zip([8, 4, 4, 4, 12]).all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The UDID (uppercase, as CoreSimulator writes it) a directory named `name` belongs to in `place`,
/// or `None` for any other name: a stray file or directory is never a device's.
pub fn parse_udid(name: &str, place: Place) -> Option<String> {
    let raw = match place {
        Place::Tmp => name.strip_prefix(TMP_PREFIX)?,
        Place::Log => name,
    };
    is_udid(raw).then(|| raw.to_ascii_uppercase())
}

/// Every UDID in `text`, uppercase.
fn udids_in(text: &str) -> BTreeSet<String> {
    let bytes = text.as_bytes();
    let mut out = BTreeSet::new();
    // A UDID is 36 ASCII bytes; slide over the text one byte at a time, never splitting a char.
    for start in 0..bytes.len().saturating_sub(35) {
        if let Some(candidate) = text.get(start..start + 36)
            && is_udid(candidate)
        {
            out.insert(candidate.to_ascii_uppercase());
        }
    }
    out
}

/// The devices a `launchd_sim` runs for, from `ps -axww -o command=` lines: a `launchd_sim` command
/// names its device's directory (`.../Devices/<UDID>/data/...`) or its temp directory.
pub fn running_udids(ps: &str) -> BTreeSet<String> {
    ps.lines().filter(|l| l.contains("launchd_sim")).flat_map(udids_in).collect()
}

/// The UDIDs of the entries of a device set directory, from its entry names: each device is a
/// directory named by its UDID.
pub fn set_udids<'a>(entry_names: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    entry_names.into_iter().filter(|n| is_udid(n)).map(str::to_ascii_uppercase).collect()
}

/// What the host says about one leftover's device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The device is in a known set or runs: never removed, however old.
    Live(String),
    /// Nobody knows the device and nothing runs it. `old` is whether its newest file is past
    /// [`MIN_AGE_SECS`] (`None`: the age can't be told, so it is not old).
    Orphan { old: bool },
}

impl Verdict {
    /// Whether a `reclaim --orphaned` may remove it.
    pub fn removable(&self) -> bool {
        matches!(self, Verdict::Orphan { old: true })
    }
}

/// The verdict on the leftover of `udid`: `known` is every UDID in every device set (the default
/// set, simee's, Xcode's, other users' and CI runners'), `running` every device with a
/// `launchd_sim`, and `newest` the modification time (unix seconds) of the newest file under it.
pub fn decide(udid: &str, known: &BTreeSet<String>, running: &BTreeSet<String>, newest: Option<u64>, now: u64) -> Verdict {
    let udid = udid.to_ascii_uppercase();
    if running.contains(&udid) {
        return Verdict::Live("a launchd_sim runs for it".into());
    }
    if known.contains(&udid) {
        return Verdict::Live("the device exists in a device set".into());
    }
    Verdict::Orphan { old: newest.is_some_and(|t| is_old(t, now)) }
}

/// Whether a newest file at `mtime` is older than [`MIN_AGE_SECS`] at `now`. A time in the future is
/// not old.
pub fn is_old(mtime: u64, now: u64) -> bool {
    now.saturating_sub(mtime) >= MIN_AGE_SECS && mtime <= now
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "5F0D2A4C-1B6E-4C0A-9D3F-7A8B9C0D1E2F";
    const B: &str = "00000000-0000-4000-8000-000000000001";
    const NOW: u64 = 1_800_000_000;
    const DAY: u64 = 86_400;

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn names_parse_per_place_and_strays_are_not_devices() {
        assert_eq!(parse_udid(&format!("{TMP_PREFIX}{A}"), Place::Tmp).as_deref(), Some(A));
        assert_eq!(parse_udid(A, Place::Log).as_deref(), Some(A));
        assert_eq!(parse_udid(&a_lower(), Place::Log).as_deref(), Some(A));
        assert_eq!(parse_udid(A, Place::Tmp), None, "a temp directory carries the prefix");
        assert_eq!(parse_udid(&format!("{TMP_PREFIX}{A}"), Place::Log), None);
        assert_eq!(parse_udid(&format!("{TMP_PREFIX}{A}.bak"), Place::Tmp), None);
        assert_eq!(parse_udid(TMP_PREFIX, Place::Tmp), None);
        assert_eq!(parse_udid("com.apple.CoreSimulator.SimDevice.Global", Place::Tmp), None);
        assert_eq!(parse_udid("5F0D2A4C-1B6E-4C0A-9D3F-7A8B9C0D1E2", Place::Log), None, "one digit short");
        assert_eq!(parse_udid("5F0D2A4C-1B6E-4C0A-9D3F-7A8B9C0D1E2G", Place::Log), None, "not hex");
        assert_eq!(parse_udid("../5F0D2A4C-1B6E-4C0A-9D3F-7A8B9C0D1E2F", Place::Log), None);
    }

    fn a_lower() -> String {
        A.to_ascii_lowercase()
    }

    #[test]
    fn running_devices_come_from_launchd_sim_lines_only() {
        let ps = format!(
            "/usr/sbin/cfprefsd\n\
             /Library/Developer/CoreSimulator/Volumes/iOS/Library/Developer/CoreSimulator/Profiles/Runtimes/iOS.simruntime/Contents/Resources/RuntimeRoot/sbin/launchd_sim /Users/me/Library/Developer/CoreSimulator/Devices/{A}/data/var/run/launchd_bootstrap.plist\n\
             /Applications/Foo --device {B}\n\
             launchd_sim /private/var/tmp/{TMP_PREFIX}{b_lower}/x\n",
            b_lower = B.to_ascii_lowercase()
        );
        assert_eq!(running_udids(&ps), set(&[A, B]));
        assert!(running_udids("").is_empty());
        assert!(running_udids("launchd_sim without an id é ünïcode").is_empty());
    }

    #[test]
    fn a_device_set_lists_only_udid_named_entries() {
        let names = [A, ".DS_Store", "device_set.plist", &a_lower()];
        assert_eq!(set_udids(names), set(&[A]));
    }

    #[test]
    fn unknown_idle_old_is_the_only_removable() {
        let known = set(&[A]);
        let running = set(&[B]);
        let old = Some(NOW - 2 * DAY);
        assert_eq!(decide(A, &known, &running, old, NOW), Verdict::Live("the device exists in a device set".into()));
        assert_eq!(decide(B, &known, &running, old, NOW), Verdict::Live("a launchd_sim runs for it".into()));
        let orphan = "11111111-2222-4333-8444-555555555555";
        assert_eq!(decide(orphan, &known, &running, old, NOW), Verdict::Orphan { old: true });
        assert!(decide(orphan, &known, &running, old, NOW).removable());
    }

    #[test]
    fn a_live_device_is_never_removable_however_old() {
        let known = set(&[A]);
        let running = set(&[B]);
        for udid in [A, B, &a_lower()] {
            assert!(!decide(udid, &known, &running, Some(0), NOW).removable(), "{udid}");
        }
    }

    #[test]
    fn a_recent_or_undated_orphan_stays() {
        let none = BTreeSet::new();
        assert_eq!(decide(A, &none, &none, Some(NOW - DAY + 1), NOW), Verdict::Orphan { old: false });
        assert_eq!(decide(A, &none, &none, Some(NOW - DAY), NOW), Verdict::Orphan { old: true });
        assert_eq!(decide(A, &none, &none, None, NOW), Verdict::Orphan { old: false });
        assert_eq!(decide(A, &none, &none, Some(NOW + 5 * DAY), NOW), Verdict::Orphan { old: false }, "a clock in the future");
    }

    #[test]
    fn places_round_trip_through_their_source() {
        for p in [Place::Tmp, Place::Log] {
            assert_eq!(Place::from_source(p.source()), Some(p));
        }
        assert_eq!(Place::from_source("sim_device"), None);
    }
}
