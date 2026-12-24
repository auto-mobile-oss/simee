//! `screen_awake` and `appearance {follow_host}` (#2463): what a lease puts back when it ends. The
//! pure part: the ledger of prior values (the first value read before a change wins, so a second
//! change doesn't overwrite what the device had), which drains a device's entries once the owner
//! that made them no longer holds its lease; the devices following the host's appearance; the
//! host's light or dark setting as macOS's `defaults read -g AppleInterfaceStyle` prints it; and
//! iOS's stored interface style.
//!
//! - Android keeps the screen on with `svc power stayon true`, which sets the global
//!   `stay_on_while_plugged_in` to every plug (15 on API 36, with the dock; an emulator is on
//!   AC), and a long `system screen_off_timeout`. Both priors are put back with `settings put`.
//! - A simulator never locks itself: SpringBoard's idle timer doesn't run on one (its profile's
//!   Auto-Lock, `maxInactivity`, is 60 s, and a booted simulator left idle stays unlocked), so
//!   iOS has nothing to change and no prior.
//! - iOS's appearance is `UserInterfaceStyleMode` in `com.apple.uikitservices.userInterfaceStyleMode`
//!   (1 light, 2 dark; absent until first set, which is light).

use std::collections::{BTreeMap, BTreeSet};

/// The `defaults` domain and key of iOS's interface style.
pub const IOS_STYLE_DOMAIN: &str = "com.apple.uikitservices.userInterfaceStyleMode";
pub const IOS_STYLE_KEY: &str = "UserInterfaceStyleMode";
/// The global setting `svc power stayon` writes: a bit per plug (1 AC, 2 USB, 4 wireless).
pub const STAY_ON_KEY: &str = "stay_on_while_plugged_in";
/// AC, USB and wireless: what the fallback writes where `svc power stayon` changes nothing.
pub const STAY_ON_ALL: u32 = 7;

/// A setting the ledger puts back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Setting {
    /// The light or dark UI (Android's `auto` too): `appearance`'s mode.
    Appearance,
    /// Android's `stay_on_while_plugged_in`.
    StayOn,
    /// Android's `screen_off_timeout`, in milliseconds.
    ScreenTimeout,
}

impl Setting {
    pub fn name(self) -> &'static str {
        match self {
            Setting::Appearance => "appearance",
            Setting::StayOn => STAY_ON_KEY,
            Setting::ScreenTimeout => "screen_off_timeout",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Prior {
    /// The lease owner whose change this was; `None`: made with no lease held (only an explicit
    /// undo, `screen_awake {on: false}`, puts it back).
    owner: Option<String>,
    value: String,
}

/// Every device's priors, and the devices following the host's appearance, by device key (the
/// lease table's key).
#[derive(Default)]
pub struct Ledger {
    priors: BTreeMap<String, BTreeMap<Setting, Prior>>,
    /// Device key and the owner whose lease the following lasts for.
    following: BTreeSet<(String, String)>,
}

/// What ended for one device: the priors to put back, and whether it stopped following the host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ended {
    pub priors: Vec<(Setting, String)>,
    pub unfollowed: bool,
}

impl Ledger {
    pub const fn new() -> Ledger {
        Ledger { priors: BTreeMap::new(), following: BTreeSet::new() }
    }

    /// Records `value` as what `setting` held on `device` before a change by `owner`. The first
    /// recorded value stays (it is what the device had); a later change by a lease holder makes
    /// the entry theirs, so their lease's end puts the first value back. Whether it was new.
    pub fn record(&mut self, device: &str, setting: Setting, owner: Option<&str>, value: &str) -> bool {
        let entries = self.priors.entry(device.to_owned()).or_default();
        match entries.get_mut(&setting) {
            Some(prior) => {
                if owner.is_some() {
                    prior.owner = owner.map(str::to_owned);
                }
                false
            }
            None => {
                entries.insert(setting, Prior { owner: owner.map(str::to_owned), value: value.to_owned() });
                true
            }
        }
    }

    /// Whether `device` has a prior of `setting`.
    pub fn has(&self, device: &str, setting: Setting) -> bool {
        self.priors.get(device).is_some_and(|e| e.contains_key(&setting))
    }

    /// Takes `device`'s priors of `settings`, whoever made them: an explicit undo.
    pub fn take(&mut self, device: &str, settings: &[Setting]) -> Vec<(Setting, String)> {
        let Some(entries) = self.priors.get_mut(device) else { return Vec::new() };
        let taken: Vec<(Setting, String)> = settings.iter().filter_map(|s| entries.remove(s).map(|p| (*s, p.value))).collect();
        if entries.is_empty() {
            self.priors.remove(device);
        }
        taken
    }

    /// The devices holding a prior of any of `settings`, whoever recorded it.
    pub fn holding(&self, settings: &[Setting]) -> Vec<String> {
        self.priors.iter().filter(|(_, e)| settings.iter().any(|s| e.contains_key(s))).map(|(d, _)| d.clone()).collect()
    }

    /// Makes `device` follow the host's appearance for as long as `owner` holds its lease.
    pub fn follow(&mut self, device: &str, owner: &str) {
        self.following.retain(|(d, _)| d != device);
        self.following.insert((device.to_owned(), owner.to_owned()));
    }

    /// Stops `device` following the host; whether it was.
    pub fn unfollow(&mut self, device: &str) -> bool {
        let before = self.following.len();
        self.following.retain(|(d, _)| d != device);
        before != self.following.len()
    }

    /// The devices following the host.
    pub fn followers(&self) -> Vec<String> {
        self.following.iter().map(|(d, _)| d.clone()).collect()
    }

    /// Whether anything waits on a lease's end: a prior a lease owner made, or a follower.
    pub fn waits_on_leases(&self) -> bool {
        !self.following.is_empty() || self.priors.values().flat_map(BTreeMap::values).any(|p| p.owner.is_some())
    }

    /// Drains what ended: each device's priors made by an owner that no longer holds its lease
    /// (`holder` names the device's holder now), and its following. Priors made with no lease stay.
    pub fn ended(&mut self, holder: impl Fn(&str) -> Option<String>) -> Vec<(String, Ended)> {
        self.ended_where(|_| true, holder)
    }

    /// [`Ledger::ended`] for the devices `device` picks; the others' entries stay.
    pub fn ended_where(&mut self, device: impl Fn(&str) -> bool, holder: impl Fn(&str) -> Option<String>) -> Vec<(String, Ended)> {
        let mut out: BTreeMap<String, Ended> = BTreeMap::new();
        let gone = |d: &str, owner: &str| device(d) && holder(d).as_deref() != Some(owner);
        for (device, entries) in &mut self.priors {
            let mut drained = Vec::new();
            entries.retain(|setting, prior| match &prior.owner {
                Some(owner) if gone(device, owner) => {
                    drained.push((*setting, prior.value.clone()));
                    false
                }
                _ => true,
            });
            if !drained.is_empty() {
                out.entry(device.clone()).or_default().priors = drained;
            }
        }
        self.priors.retain(|_, e| !e.is_empty());
        let stopped: Vec<(String, String)> = self.following.iter().filter(|(d, o)| gone(d, o)).cloned().collect();
        for f in stopped {
            self.following.remove(&f);
            out.entry(f.0).or_default().unfollowed = true;
        }
        out.into_iter().collect()
    }
}

/// The host's appearance from `defaults read -g AppleInterfaceStyle`: `Dark` is dark; the key
/// missing (light mode removes it; `defaults` exits 1 saying it does not exist) is light. Any
/// other failure is an error.
pub fn host_style(stdout: &str, stderr: &str, exit_ok: bool) -> Result<&'static str, String> {
    if exit_ok {
        return Ok(if stdout.trim().eq_ignore_ascii_case("dark") { "dark" } else { "light" });
    }
    if stderr.contains("does not exist") {
        return Ok("light");
    }
    Err(format!("`defaults read -g AppleInterfaceStyle` failed: {}", stderr.trim()))
}

/// iOS's appearance from `defaults read <IOS_STYLE_DOMAIN> <IOS_STYLE_KEY>`'s output: `2` is
/// dark; `1`, or nothing (never set), is light.
pub fn ios_style(out: &str) -> &'static str {
    if out.trim() == "2" { "dark" } else { "light" }
}

/// `stay_on_while_plugged_in` as `settings get` printed it: its plugs, 0 (off) when unset.
pub fn parse_stay_on(value: Option<&str>) -> u32 {
    value.and_then(|v| v.trim().parse().ok()).unwrap_or(0)
}
/// What `svc power stayon true` writes to [`STAY_ON_KEY`] on a guest of `api`: every plug, the
/// dock (8) among them from API 33. For a path that can't run `svc`.
pub fn stay_on_mask(api: Option<u32>) -> u32 {
    if api.is_none_or(|a| a >= 33) { STAY_ON_ALL | 8 } else { STAY_ON_ALL }
}

/// `svc power stayon true|false`.
pub fn stayon_args(on: bool) -> Vec<String> {
    ["svc", "power", "stayon", if on { "true" } else { "false" }].map(str::to_owned).to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: &str = "emulator-5554";

    #[test]
    fn holding_names_the_devices_with_a_prior_whoever_recorded_it() {
        let mut l = Ledger::new();
        l.record(D, Setting::StayOn, None, "0");
        l.record("leased", Setting::ScreenTimeout, Some("a"), "60000");
        l.record("dark", Setting::Appearance, Some("a"), "light");
        assert_eq!(l.holding(&[Setting::StayOn, Setting::ScreenTimeout]), [D, "leased"]);
        assert_eq!((stay_on_mask(Some(32)), stay_on_mask(Some(33)), stay_on_mask(None)), (7, 15, 15));
    }

    #[test]
    fn ended_where_drains_only_the_devices_it_picks() {
        let mut l = Ledger::new();
        l.record(D, Setting::StayOn, Some("gone"), "0");
        l.record("other", Setting::StayOn, Some("gone"), "1");
        let ended = l.ended_where(|d| d == "other", |_| None);
        assert_eq!(ended, vec![("other".to_owned(), Ended { priors: vec![(Setting::StayOn, "1".to_owned())], unfollowed: false })]);
        assert!(l.has(D, Setting::StayOn) && !l.has("other", Setting::StayOn));
    }

    #[test]
    fn the_first_prior_stays_and_a_lease_holder_takes_it_over() {
        let mut l = Ledger::new();
        assert!(l.record(D, Setting::StayOn, None, "0"));
        assert!(!l.record(D, Setting::StayOn, Some("ci"), "7"), "a second change keeps the first value");
        let ended = l.ended(|_| None);
        assert_eq!(ended, vec![(D.to_owned(), Ended { priors: vec![(Setting::StayOn, "0".into())], unfollowed: false })]);
        assert!(!l.has(D, Setting::StayOn));
    }

    #[test]
    fn a_held_lease_keeps_its_priors_and_its_end_drains_them() {
        let mut l = Ledger::new();
        l.record(D, Setting::Appearance, Some("ci"), "light");
        l.record(D, Setting::ScreenTimeout, Some("ci"), "60000");
        l.follow(D, "ci");
        assert!(l.waits_on_leases());
        assert!(l.ended(|_| Some("ci".into())).is_empty(), "still held");
        let ended = l.ended(|_| Some("other".into()));
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].1.priors, vec![(Setting::Appearance, "light".into()), (Setting::ScreenTimeout, "60000".into())]);
        assert!(ended[0].1.unfollowed);
        assert!(!l.waits_on_leases());
        assert!(l.followers().is_empty());
    }

    #[test]
    fn priors_made_with_no_lease_wait_for_an_explicit_undo() {
        let mut l = Ledger::new();
        l.record(D, Setting::StayOn, None, "0");
        l.record(D, Setting::ScreenTimeout, None, "30000");
        assert!(!l.waits_on_leases());
        assert!(l.ended(|_| None).is_empty());
        assert_eq!(
            l.take(D, &[Setting::StayOn, Setting::ScreenTimeout]),
            vec![(Setting::StayOn, "0".into()), (Setting::ScreenTimeout, "30000".into())]
        );
        assert!(l.take(D, &[Setting::StayOn]).is_empty());
    }

    #[test]
    fn following_is_one_entry_per_device() {
        let mut l = Ledger::new();
        l.follow(D, "a");
        l.follow(D, "b");
        assert_eq!(l.followers(), vec![D.to_owned()]);
        assert!(l.ended(|_| Some("b".into())).is_empty());
        assert!(l.unfollow(D));
        assert!(!l.unfollow(D));
    }

    #[test]
    fn host_style_reads_dark_and_a_missing_key_as_light() {
        assert_eq!(host_style("Dark\n", "", true), Ok("dark"));
        let missing = "The domain/default pair of (kCFPreferencesAnyApplication, AppleInterfaceStyle) does not exist";
        assert_eq!(host_style("", missing, false), Ok("light"));
        assert!(host_style("", "defaults: permission denied", false).is_err());
    }

    #[test]
    fn ios_style_and_stay_on_read_their_outputs() {
        assert_eq!(ios_style("2\n"), "dark");
        assert_eq!(ios_style("1"), "light");
        assert_eq!(ios_style(""), "light");
        assert_eq!(parse_stay_on(Some("7\n")), 7);
        assert_eq!(parse_stay_on(None), 0);
        assert_eq!(parse_stay_on(Some("null")), 0);
        assert_eq!(stayon_args(true).join(" "), "svc power stayon true");
        assert_eq!(stayon_args(false).join(" "), "svc power stayon false");
    }
}
