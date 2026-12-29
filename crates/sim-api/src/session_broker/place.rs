//! The host's place for one more boot, for an open that makes a device or boots one that is off (#5918).
//! `farm_status` counts the devices that run, and one being made doesn't run yet: two callers at the
//! same moment would both be let into the last place. So each takes a place in the book opens and boots
//! share ([`crate::places`]) before it reads `farm_status`, and leaves room for the devices of those
//! that took theirs earlier.

use std::path::Path;

use serde_json::{Value, json};
use sim_api_core::Methods;
use sim_core::broker::pool::Verdict;
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;
use sim_host::farm::{Caps, Farm, Running};

use super::pool_platform;
use crate::places::{self, Coming, Place};

/// What a place's holder boots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Kind {
    pub platform: Platform,
    pub form_factor: Option<FormFactor>,
}

impl Kind {
    /// As the limits count it: an AVD whose vCPUs nobody read has the default number.
    fn counted(self) -> Running {
        Running { platform: self.platform, form_factor: self.form_factor, vcpus: None }
    }
}

/// Why the host has no place now.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Held {
    pub verdict: Verdict,
    pub by: Option<String>,
}

fn hold(by: String) -> Held {
    Held { verdict: Verdict::Hold, by: Some(by) }
}

fn unread(e: std::io::Error) -> Held {
    hold(format!("the places other callers took can't be read: {e}"))
}

/// Takes a place for a boot of `kind`: of `device`, or of one still to be made.
pub(super) fn take(t: &mut dyn Methods, state: &Path, kind: Kind, device: Option<&str>) -> Result<Place, Held> {
    let devices = device.map(str::to_owned).into_iter().collect();
    let mut place = Place::take(&places::book(state), places::SESSION_OPEN, vec![kind.counted()], devices).map_err(unread)?;
    // Before `farm_status`: an earlier caller that ends in between is then counted twice, not missed.
    let earlier = place.before().map_err(unread)?;
    judge(t, state, &earlier, kind)?;
    place.admitted();
    Ok(place)
}

/// Whether [`take`] would get one now; it takes none.
pub(super) fn look(t: &mut dyn Methods, state: &Path, kind: Kind, device: Option<&str>) -> Result<(), Held> {
    let mine: Vec<String> = device.map(str::to_owned).into_iter().collect();
    let taken = places::taken(&places::book(state), &mine).map_err(unread)?;
    judge(t, state, &taken, kind)
}

fn judge(t: &mut dyn Methods, state: &Path, earlier: &[Coming], kind: Kind) -> Result<(), Held> {
    // Before `farm_status`, for the same reason. Unread, those boots count twice.
    let started = if earlier.is_empty() { Vec::new() } else { Farm::at(state.join("farm")).booting_devices().unwrap_or_default() };
    match t.call("farm_status", &json!({})) {
        Ok(status) => room(&status, earlier, &started, kind),
        Err(e) => Err(hold(format!("farm_status: {e}"))),
    }
}

/// Whether `status` has room for a device of `kind` beside the running ones and `earlier`'s: the
/// host's verdict and how many of the platform it admits, then each limit over what it counts.
/// `started` are the devices a boots cap counted before `status` was read.
fn room(status: &Value, earlier: &[Coming], started: &[String], kind: Kind) -> Result<(), Held> {
    let host = crate::pool_runner::host_of(status, pool_platform(kind.platform));
    if host.room == Some(0) {
        return Err(Held { verdict: host.verdict, by: host.held_by });
    }
    let rows = |key: &str| status[key].as_array().into_iter().flatten();
    let platform = kind.platform.as_str();
    let form_factor = kind.form_factor.map(FormFactor::as_str);
    // A phone's row is always there; one of this form factor while one is booted.
    let of_platform = || rows("headroom").filter(|h| h["platform"] == platform);
    let Some(row) = of_platform().find(|h| form_factor.is_some_and(|f| h["form_factor"] == f)).or_else(|| of_platform().next()) else {
        return Err(Held { verdict: host.verdict, by: host.held_by });
    };
    if row["verdict"] != "admit" {
        let verdict = if row["verdict"] == "backoff" { Verdict::Backoff } else { Verdict::Hold };
        return Err(Held { verdict, by: row["reasons"][0].as_str().map(str::to_owned) });
    }
    let running: Vec<Value> = rows("devices").cloned().collect();
    let coming: Vec<&Coming> = earlier.iter().filter(|c| !places::runs(&running, c)).collect();
    // A boot in progress is in what `farm_status` counts against a boots cap already.
    let started = |c: &Coming| c.device.as_deref().is_some_and(|d| started.iter().any(|s| s.eq_ignore_ascii_case(d)));
    let weight = |scope: &str, k: &Running| match scope {
        "host" => 1,
        s => s.strip_suffix("_boots").map_or_else(|| Caps::weight(s, k), |p| usize::from(k.platform.as_str() == p)),
    };
    let taken = |scope: &str| -> usize {
        coming.iter().filter(|c| !(scope.ends_with("_boots") && started(c))).map(|c| weight(scope, &c.kind)).sum()
    };
    let me = kind.counted();
    let full = |what: &str, left: usize, taken: usize| {
        Err(hold(format!("{what}: room for {left} more, and callers before this one take {taken} for devices they make or boot")))
    };
    // A form factor's own cap lowers its row; the limits below judge that one.
    let admits = of_platform().filter_map(|h| h["admissible"].as_u64()).max().map(|n| n as usize);
    let on_their_way = taken(platform);
    if let Some(left) = admits.filter(|left| *left <= on_their_way) {
        return full(&format!("the {platform} devices the host admits"), left, on_their_way);
    }
    for limit in rows("limits") {
        let (Some(scope), Some(left)) = (limit["scope"].as_str(), limit["remaining"].as_u64()) else { continue };
        let (mine, taken) = (weight(scope, &me), taken(scope));
        if mine > 0 && taken + mine > left as usize {
            return full(&if scope == "host" { "farm_ceiling".to_owned() } else { format!("cap {scope}") }, left as usize, taken);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONE: Kind = Kind { platform: Platform::Android, form_factor: Some(FormFactor::Phone) };

    /// A device on its way: "android phone", and its id once it has one.
    fn earlier(kind: &str, device: Option<&str>) -> Coming {
        let (platform, form_factor) = kind.split_once(' ').expect("two words");
        let kind =
            Running { platform: Platform::parse(platform).expect("platform"), form_factor: FormFactor::parse(form_factor), vcpus: None };
        Coming { device: device.map(str::to_owned), kind }
    }

    fn room(status: &Value, earlier: &[Coming], kind: Kind) -> Result<(), Held> {
        super::room(status, earlier, &[], kind)
    }

    fn status(ceiling: Option<u64>, running: &[&str], admissible: u64) -> Value {
        json!({"ceiling": ceiling, "running": running.len(), "devices": running.iter().map(|id| json!({"id": id})).collect::<Vec<_>>(),
            "limits": ceiling.map(|c| json!({"scope": "host", "remaining": c.saturating_sub(running.len() as u64)})).into_iter().collect::<Vec<_>>(), "headroom": [
                {"platform": "android", "form_factor": "phone", "verdict": "admit", "admissible": admissible},
                {"platform": "ios", "form_factor": "phone", "verdict": "admit", "admissible": 9}]})
    }

    fn by(r: Result<(), Held>) -> String {
        r.expect_err("held").by.expect("why")
    }

    #[test]
    fn a_device_being_made_takes_the_last_place_until_it_runs() {
        let making = [earlier("android phone", None)];
        assert_eq!(room(&status(Some(3), &["a"], 9), &making, PHONE), Ok(()), "two places, one taken");
        assert!(by(room(&status(Some(2), &["a"], 9), &making, PHONE)).starts_with("farm_ceiling: room for 1 more"));
        let named = [earlier("android phone", Some("new"))];
        assert!(room(&status(Some(2), &["a"], 9), &named, PHONE).is_err(), "named, and not running yet");
        // Once it runs it is in the count of those that do.
        assert_eq!(room(&status(Some(3), &["a", "NEW"], 9), &named, PHONE), Ok(()));
        assert!(by(room(&status(Some(2), &["a", "new"], 9), &named, PHONE)).contains("the ceiling"));
    }

    #[test]
    fn what_a_platform_admits_is_shared_by_that_platforms_opens() {
        let ios = [earlier("ios phone", None)];
        assert_eq!(room(&status(None, &[], 1), &ios, PHONE), Ok(()));
        assert!(by(room(&status(None, &[], 1), &[earlier("android tablet", None)], PHONE)).contains("android devices"));
        assert!(room(&status(Some(1), &[], 9), &ios, PHONE).is_err(), "the ceiling is over both platforms");
    }

    #[test]
    fn a_form_factors_own_verdict_and_cap_count() {
        let tablet = Kind { form_factor: Some(FormFactor::Tablet), ..PHONE };
        let mut s = status(None, &["t"], 9);
        s["limits"] = json!([{"scope": "form_factor:tablet", "used": 1, "limit": 2, "remaining": 1}]);
        assert_eq!(room(&s, &[earlier("android phone", None)], tablet), Ok(()));
        assert!(by(room(&s, &[earlier("ios tablet", None)], tablet)).starts_with("cap form_factor:tablet: room for 1 more"));
        s["headroom"].as_array_mut().expect("rows").push(json!({"platform": "android", "form_factor": "tablet", "verdict": "hold",
            "admissible": 0, "reasons": ["cap form_factor:tablet: 2 run"]}));
        assert_eq!(room(&s, &[], tablet), Err(hold("cap form_factor:tablet: 2 run".into())));
        assert_eq!(room(&s, &[], PHONE), Ok(()));
    }

    #[test]
    fn every_cap_counts_the_devices_on_their_way() {
        let capped = |scope: &str, remaining: u64| {
            let mut s = status(None, &[], 9);
            s["limits"] = json!([{"scope": scope, "remaining": remaining}]);
            s
        };
        let making = [earlier("android phone", None)];
        for (scope, one, two) in [("android", 1, 2), ("android_boots", 1, 2), ("android_vcpus", 4, 8), ("form_factor:phone", 1, 2)] {
            assert_eq!(room(&capped(scope, one), &[], PHONE), Ok(()), "{scope}");
            assert!(by(room(&capped(scope, one), &making, PHONE)).starts_with(&format!("cap {scope}: room for {one}")));
            assert_eq!(room(&capped(scope, two), &making, PHONE), Ok(()), "{scope}");
            assert_eq!(room(&capped(scope, one), &[earlier("ios tablet", None)], PHONE), Ok(()), "{scope}");
        }
        assert!(room(&capped("android_vcpus", 3), &[], PHONE).is_err());
        assert_eq!(room(&capped("ios_boots", 0), &making, PHONE), Ok(()), "not this platform's");
        // One that is booting is in what `farm_status` counted: once, not twice.
        let booting = [earlier("android phone", Some("new"))];
        assert!(room(&capped("android_boots", 1), &booting, PHONE).is_err());
        assert_eq!(super::room(&capped("android_boots", 1), &booting, &["NEW".into()], PHONE), Ok(()));
        assert!(super::room(&capped("android", 1), &booting, &["new".into()], PHONE).is_err(), "it doesn't run yet");
    }

    #[test]
    fn a_tablet_is_not_held_for_a_phone_on_its_way_or_the_phones_cap() {
        let tablet = Kind { form_factor: Some(FormFactor::Tablet), ..PHONE };
        let mut s = status(None, &["t"], 9);
        s["limits"] = json!([{"scope": "form_factor:tablet", "remaining": 1}]);
        s["headroom"]
            .as_array_mut()
            .expect("rows")
            .push(json!({"platform": "android", "form_factor": "tablet", "verdict": "admit", "admissible": 1}));
        assert_eq!(room(&s, &[earlier("android phone", None)], tablet), Ok(()));
        s["headroom"][0]["verdict"] = json!("hold");
        assert_eq!(room(&s, &[], tablet), Ok(()), "the tablets' own row decides");
        assert!(room(&s, &[], PHONE).is_err());
    }
}
