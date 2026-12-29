//! The host's place for one more boot, for an open that makes a device or boots one that is off (#5918).
//! `farm_status` counts the devices that run, and one being made doesn't run yet: two opens at the
//! same moment would both be let into the last place. So each takes a ticket in
//! `<state dir>/broker/places` before it reads `farm_status`, and leaves room for those that took
//! theirs earlier and whose device isn't running yet. The kernel drops a dead process's ticket.

use std::path::Path;

use serde_json::{Value, json};
use sim_api_core::Methods;
use sim_core::broker::pool::Verdict;
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;
use sim_host::farm::{DEFAULT_ANDROID_VCPUS, Entry, Farm, Ticket};

use super::pool_platform;

/// What a ticket's holder boots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Kind {
    pub platform: Platform,
    pub form_factor: Option<FormFactor>,
}

impl Kind {
    fn subject(self) -> String {
        format!("{} {}", self.platform.as_str(), self.form_factor.map_or("", FormFactor::as_str))
    }
}

/// A place another open took earlier.
struct Earlier {
    subject: String,
    /// Its device, once it is known.
    devices: Vec<String>,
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

/// The open's place, until it drops: its device runs then, or was given back.
pub(super) struct Place(Ticket);

impl Place {
    /// Says which device it is for: it counts as running once `farm_status` lists it.
    pub fn is_for(&mut self, device: &str) {
        // One that can't be rewritten is counted beside its device: too many, never too few.
        let _ = self.0.wait_for_host(vec![device.to_owned()]);
    }
}

fn places(state: &Path) -> Farm {
    Farm::at(state.join("broker").join("places"))
}

/// Takes a place for a boot of `kind`.
pub(super) fn take(t: &mut dyn Methods, state: &Path, kind: Kind) -> Result<Place, Held> {
    let entry = Entry { pid: std::process::id(), method: "session_open".into(), subject: kind.subject(), devices: Vec::new() };
    let unread = |e: std::io::Error| hold(format!("the places opens took can't be read: {e}"));
    let ticket = places(state).join(entry).map_err(unread)?;
    // Before `farm_status`: an earlier open that ends in between is then counted twice, not missed.
    let earlier =
        ticket.ahead().map_err(unread)?.into_iter().map(|q| Earlier { subject: q.subject, devices: q.devices }).collect::<Vec<_>>();
    judge(t, &earlier, kind)?;
    Ok(Place(ticket))
}

/// Whether [`take`] would get one now; it takes none.
pub(super) fn look(t: &mut dyn Methods, state: &Path, kind: Kind) -> Result<(), Held> {
    let taken = places(state).queue().map_err(|e| hold(format!("the places opens took can't be read: {e}")))?;
    let taken = taken.into_iter().map(|q| Earlier { subject: q.subject, devices: q.devices }).collect::<Vec<_>>();
    judge(t, &taken, kind)
}

fn judge(t: &mut dyn Methods, earlier: &[Earlier], kind: Kind) -> Result<(), Held> {
    match t.call("farm_status", &json!({})) {
        Ok(status) => room(&status, earlier, kind),
        Err(e) => Err(hold(format!("farm_status: {e}"))),
    }
}

/// Whether `status` has room for a device of `kind` beside the running ones and `earlier`'s: the
/// host's verdict and how many of the platform it admits, then each limit over what it counts.
fn room(status: &Value, earlier: &[Earlier], kind: Kind) -> Result<(), Held> {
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
    let running = |id: &String| rows("devices").any(|d| d["id"].as_str().is_some_and(|r| r.eq_ignore_ascii_case(id)));
    let coming: Vec<[Option<&str>; 2]> = earlier
        .iter()
        .filter(|e| e.devices.is_empty() || !e.devices.iter().all(running))
        .map(|e| {
            let mut words = e.subject.split_whitespace();
            [words.next(), words.next()]
        })
        .collect();
    // What a device counts against a limit; a new AVD, or one whose vCPUs nobody read, as `farm_status` counts it.
    let weight = |scope: &str, [p, f]: [Option<&str>; 2]| match scope {
        "host" => 1,
        "android_vcpus" => {
            if p == Some("android") {
                DEFAULT_ANDROID_VCPUS as usize
            } else {
                0
            }
        }
        s => match s.strip_prefix("form_factor:") {
            Some(of) => usize::from(f == Some(of)),
            None => usize::from(p == Some(s.strip_suffix("_boots").unwrap_or(s))),
        },
    };
    let me = [Some(platform), form_factor];
    let full = |what: &str, left: usize, taken: usize| {
        Err(hold(format!("{what}: room for {left} more, and sessions opened earlier take {taken} for devices they make or boot")))
    };
    // A form factor's own cap lowers its row; the limits below judge that one.
    let admits = of_platform().filter_map(|h| h["admissible"].as_u64()).max().map(|n| n as usize);
    let taken: usize = coming.iter().map(|c| weight(platform, *c)).sum();
    if let Some(left) = admits.filter(|left| *left <= taken) {
        return full(&format!("the {platform} devices the host admits"), left, taken);
    }
    for limit in rows("limits") {
        let (Some(scope), Some(left)) = (limit["scope"].as_str(), limit["remaining"].as_u64()) else { continue };
        let (mine, taken) = (weight(scope, me), coming.iter().map(|c| weight(scope, *c)).sum::<usize>());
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

    fn earlier(subject: &str, devices: &[&str]) -> Earlier {
        Earlier { subject: subject.into(), devices: devices.iter().map(|d| (*d).to_owned()).collect() }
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
        let making = [earlier("android phone", &[])];
        assert_eq!(room(&status(Some(3), &["a"], 9), &making, PHONE), Ok(()), "two places, one taken");
        assert!(by(room(&status(Some(2), &["a"], 9), &making, PHONE)).starts_with("farm_ceiling: room for 1 more"));
        let named = [earlier("android phone", &["new"])];
        assert!(room(&status(Some(2), &["a"], 9), &named, PHONE).is_err(), "named, and not running yet");
        // Once it runs it is in the count of those that do.
        assert_eq!(room(&status(Some(3), &["a", "NEW"], 9), &named, PHONE), Ok(()));
        assert!(by(room(&status(Some(2), &["a", "new"], 9), &named, PHONE)).contains("the ceiling"));
    }

    #[test]
    fn what_a_platform_admits_is_shared_by_that_platforms_opens() {
        let ios = [earlier("ios phone", &[])];
        assert_eq!(room(&status(None, &[], 1), &ios, PHONE), Ok(()));
        assert!(by(room(&status(None, &[], 1), &[earlier("android tablet", &[])], PHONE)).contains("android devices"));
        assert!(room(&status(Some(1), &[], 9), &ios, PHONE).is_err(), "the ceiling is over both platforms");
    }

    #[test]
    fn a_form_factors_own_verdict_and_cap_count() {
        let tablet = Kind { form_factor: Some(FormFactor::Tablet), ..PHONE };
        let mut s = status(None, &["t"], 9);
        s["limits"] = json!([{"scope": "form_factor:tablet", "used": 1, "limit": 2, "remaining": 1}]);
        assert_eq!(room(&s, &[earlier("android phone", &[])], tablet), Ok(()));
        assert!(by(room(&s, &[earlier("ios tablet", &[])], tablet)).starts_with("cap form_factor:tablet: room for 1 more"));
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
        let making = [earlier("android phone", &[])];
        for (scope, one, two) in [("android", 1, 2), ("android_boots", 1, 2), ("android_vcpus", 4, 8), ("form_factor:phone", 1, 2)] {
            assert_eq!(room(&capped(scope, one), &[], PHONE), Ok(()), "{scope}");
            assert!(by(room(&capped(scope, one), &making, PHONE)).starts_with(&format!("cap {scope}: room for {one}")));
            assert_eq!(room(&capped(scope, two), &making, PHONE), Ok(()), "{scope}");
            assert_eq!(room(&capped(scope, one), &[earlier("ios tablet", &[])], PHONE), Ok(()), "{scope}");
        }
        assert!(room(&capped("android_vcpus", 3), &[], PHONE).is_err());
        assert_eq!(room(&capped("ios_boots", 0), &making, PHONE), Ok(()), "not this platform's");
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
        assert_eq!(room(&s, &[earlier("android phone", &[])], tablet), Ok(()));
        s["headroom"][0]["verdict"] = json!("hold");
        assert_eq!(room(&s, &[], tablet), Ok(()), "the tablets' own row decides");
        assert!(room(&s, &[], PHONE).is_err());
    }
}
