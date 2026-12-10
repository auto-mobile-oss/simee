//! `screen_awake` and `appearance`'s `follow_host` (#2463), and what a lease's end puts back. A
//! change made under a lease records the value it replaced (`sim_core::awake::Ledger`: the first
//! one wins); when the lease ends (`release`, `force`, its connection closing, its ttl) the
//! device gets those values back. `follow_host` sets the host's light or dark now and, under a
//! lease, keeps following the host until the lease ends. A thread of this process (the
//! maintainer) watches for ttl ends and host changes while anything waits on a lease; nothing is
//! kept across a server restart, so a server that exits leaves the device as it was set.
//!
//! - Android: `svc power stayon true` and the longest `screen_off_timeout` (`android_system`),
//!   and `appearance`'s `cmd uimode night`. Two backends for `screen_awake` (#2428): stock is
//!   adb's shell; native (the guest channel's settings call) isn't built yet, so auto runs stock.
//! - iOS: a simulator never locks itself, so `screen_awake` changes nothing there; the appearance
//!   prior is the device's `UserInterfaceStyleMode`, read through cfprefsd in the device.
//! - The host's appearance is macOS's `AppleInterfaceStyle`; Linux and Windows hosts refuse
//!   `follow_host`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Value, json};
use sim_core::awake::{Ended, Ledger, Setting};
use sim_core::platform::Platform;

use crate::methods::Session;
use crate::params::{opt_bool, str_param};

/// The methods this module serves: `appearance` passes through it for its prior and `follow_host`.
pub const METHODS: &[&str] = &["screen_awake", "appearance"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The ledger, and each device key's platform and the id its backend takes.
struct State {
    ledger: Ledger,
    targets: BTreeMap<String, (Platform, String)>,
    /// The appearance last applied to each follower.
    applied: BTreeMap<String, &'static str>,
}

static STATE: Mutex<State> = Mutex::new(State { ledger: Ledger::new(), targets: BTreeMap::new(), applied: BTreeMap::new() });

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// How often the maintainer looks for ended leases and a changed host appearance.
const TICK: Duration = Duration::from_secs(2);
static MAINTAINING: AtomicBool = AtomicBool::new(false);

pub fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let (platform, id) = crate::methods::resolve(s, p)?;
    let key = crate::lease::device_key(s, p)?;
    // The gate let this call through, so a lease on the device is the caller's.
    state().targets.insert(key.clone(), (platform, id.clone()));
    let result = match method {
        "screen_awake" => screen_awake(s, platform, &id, p),
        _ => appearance(s, platform, &id, &key, crate::lease::holder(&key).as_deref(), p),
    };
    maintain();
    result
}

/// `screen_awake {device, on?, backend?}`: with `on` true keeps the screen on, recording what it
/// replaced; false puts that back (or turns stay-on off); without `on` reads. Android's arm
/// (`android.rs`, through `backend::run`) builds its plan with [`android_plan`].
fn screen_awake(s: &mut Session, platform: Platform, id: &str, p: &Value) -> Result<Value, String> {
    let mut q = p.clone();
    q["device"] = json!(id);
    match platform {
        Platform::Ios => {
            crate::backend::refuse_on_bypass("screen_awake", p, "on iOS (a simulator never locks itself)")?;
            crate::ios::call(&mut s.ios, "screen_awake", &q)
        }
        Platform::Android => crate::android::call(&mut s.android, "screen_awake", &q, id),
    }
}

/// What Android's `screen_awake` does on the device `key` (Android's lease key is its id): with
/// `on: false`, the stay-on and timeout recorded for it, taken from the ledger.
pub(crate) fn android_plan(key: &str, on: Option<bool>) -> crate::android_system::Awake {
    use crate::android_system::Awake;
    match on {
        None => Awake::Read,
        Some(true) => Awake::On,
        Some(false) => Awake::Off(state().ledger.take(key, &[Setting::StayOn, Setting::ScreenTimeout])),
    }
}

/// Records the priors `screen_awake {on: true}` read on `key`, as its lease holder's (if any).
pub(crate) fn recorded(key: &str, priors: &[(Setting, String)]) {
    let owner = crate::lease::holder(key);
    {
        let mut st = state();
        st.targets.insert(key.to_owned(), (Platform::Android, key.to_owned()));
        for (setting, prior) in priors {
            st.ledger.record(key, *setting, owner.as_deref(), prior);
        }
    }
    maintain();
}

/// A failed undo keeps what it was to put back.
pub(crate) fn put_back(key: &str, plan: &crate::android_system::Awake) {
    if let crate::android_system::Awake::Off(back) = plan {
        let mut st = state();
        for (setting, prior) in back {
            st.ledger.record(key, *setting, None, prior);
        }
    }
}

/// `appearance {device, mode | follow_host}`: the platform's own call, with the prior recorded
/// under a lease and the host's mode for `follow_host`.
fn appearance(s: &mut Session, platform: Platform, id: &str, key: &str, owner: Option<&str>, p: &Value) -> Result<Value, String> {
    let follow = opt_bool(p, "follow_host")?.unwrap_or(false);
    let mode = match (str_param(p, "mode"), follow) {
        (Some(_), true) => return Err("`mode` and `follow_host` are alternatives: give one".into()),
        (Some(mode), false) => mode.to_owned(),
        (None, true) => host_appearance()?.to_owned(),
        (None, false) => return Err("give `mode` (light or dark) or `follow_host`".into()),
    };
    if let Some(owner) = owner
        && !state().ledger.has(key, Setting::Appearance)
        && let Some(prior) = appearance_now(s, platform, id, p)?
    {
        state().ledger.record(key, Setting::Appearance, Some(owner), &prior);
    }
    let result = set_appearance(s, platform, id, &mode, p)?;
    // An explicit mode ends following; follow_host under a lease follows until it ends.
    let following = {
        let mut st = state();
        match (follow, owner) {
            (true, Some(owner)) => {
                st.ledger.follow(key, owner);
                st.applied.insert(key.to_owned(), if mode == "dark" { "dark" } else { "light" });
                true
            }
            _ => {
                st.ledger.unfollow(key);
                st.applied.remove(key);
                false
            }
        }
    };
    if follow { Ok(json!({"mode": mode, "following": following})) } else { Ok(result) }
}

/// The platform's `appearance` with `mode`.
fn set_appearance(s: &mut Session, platform: Platform, id: &str, mode: &str, p: &Value) -> Result<Value, String> {
    let mut q = p.clone();
    if let Some(o) = q.as_object_mut() {
        o.remove("follow_host");
        o.insert("mode".into(), json!(mode));
        o.insert("device".into(), json!(id));
    }
    match platform {
        Platform::Ios => crate::ios::call(&mut s.ios, "appearance", &q),
        Platform::Android => crate::android::call(&mut s.android, "appearance", &q, id),
    }
}

/// The device's appearance now, as `appearance` takes it back; `None` for one it can't (Android's
/// `custom`, a schedule set in Settings).
fn appearance_now(s: &mut Session, platform: Platform, id: &str, p: &Value) -> Result<Option<String>, String> {
    match platform {
        Platform::Ios => {
            let mut q = p.clone();
            q["device"] = json!(id);
            crate::ios::appearance_now(&mut s.ios, &q).map(|m| Some(m.to_owned()))
        }
        Platform::Android => {
            use crate::android_fault::Shell;
            let android = s.android.backend().clone();
            let adb = android.device(id)?.adb(&android)?;
            let (out, _) = adb.run(&sim_core::android_settings::night_get())?;
            Ok(sim_core::android_settings::parse_night(&out).filter(|m| matches!(m.as_str(), "light" | "dark" | "auto")))
        }
    }
}

/// The host's appearance: macOS's `AppleInterfaceStyle`.
#[cfg(target_os = "macos")]
pub(crate) fn host_appearance() -> Result<&'static str, String> {
    let out = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleInterfaceStyle"])
        .output()
        .map_err(|e| format!("couldn't run `defaults` to read the host's appearance: {e}"))?;
    sim_core::awake::host_style(&String::from_utf8_lossy(&out.stdout), &String::from_utf8_lossy(&out.stderr), out.status.success())
}

/// The host's appearance: read on macOS only.
#[cfg(not(target_os = "macos"))]
pub(crate) fn host_appearance() -> Result<&'static str, String> {
    Err("follow_host is unsupported on this host: simee reads the host's appearance on macOS only (AppleInterfaceStyle); \
         give `mode` instead"
        .into())
}

/// Puts back what ended leases changed, with `s` reaching the devices: one row per device,
/// {device, restored: [setting names], unfollowed, error?}.
pub(crate) fn settle(s: &mut Session) -> Vec<Value> {
    let (ended, targets) = {
        let mut st = state();
        let ended = st.ledger.ended(crate::lease::holder);
        for (key, e) in &ended {
            if e.unfollowed {
                st.applied.remove(key);
            }
        }
        (ended, st.targets.clone())
    };
    ended.into_iter().map(|(key, e)| restore(s, targets.get(&key), &key, e)).collect()
}

fn restore(s: &mut Session, target: Option<&(Platform, String)>, key: &str, e: Ended) -> Value {
    let names: Vec<&str> = e.priors.iter().map(|(setting, _)| setting.name()).collect();
    let mut row = json!({"device": key, "restored": names, "unfollowed": e.unfollowed});
    let Some((platform, id)) = target else {
        row["error"] = json!("the device's platform isn't known");
        return row;
    };
    let mut errors = Vec::new();
    let android_back: Vec<(Setting, String)> = e.priors.iter().filter(|(s, _)| *s != Setting::Appearance).cloned().collect();
    if let Some((_, mode)) = e.priors.iter().find(|(s, _)| *s == Setting::Appearance)
        && let Err(err) = set_appearance(s, *platform, id, mode, &json!({}))
    {
        errors.push(format!("appearance: {err}"));
    }
    if *platform == Platform::Android && !android_back.is_empty() {
        let android = s.android.backend().clone();
        let done = android
            .device(id)
            .and_then(|d| d.adb(&android))
            .and_then(|adb| crate::android_system::screen_awake(&adb, &crate::android_system::Awake::Off(android_back)));
        if let Err(err) = done {
            errors.push(format!("screen_awake: {err}"));
        }
    }
    if !errors.is_empty() {
        row["error"] = json!(errors.join("; "));
    }
    row
}

/// Follows the host on every follower whose last applied appearance differs from the host's.
fn follow_host(s: &mut Session) {
    let followers = state().ledger.followers();
    if followers.is_empty() {
        return;
    }
    let Ok(host) = host_appearance() else { return };
    for key in followers {
        let target = {
            let st = state();
            if st.applied.get(&key) == Some(&host) {
                continue;
            }
            st.targets.get(&key).cloned()
        };
        let Some((platform, id)) = target else { continue };
        if set_appearance(s, platform, &id, host, &json!({})).is_ok() {
            state().applied.insert(key, host);
        }
    }
}

/// Starts the maintainer while anything waits on a lease's end: it puts back what a lease ending
/// by its ttl changed, and follows the host. It stops when nothing waits.
pub(crate) fn maintain() {
    if !state().ledger.waits_on_leases() || MAINTAINING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("simee-awake".into()).spawn(|| {
        let mut s = Session::default();
        loop {
            std::thread::sleep(TICK);
            settle(&mut s);
            follow_host(&mut s);
            if !state().ledger.waits_on_leases() {
                MAINTAINING.store(false, Ordering::SeqCst);
                // Something recorded between the look and the store starts its own maintainer
                // unless this one carries on.
                if !state().ledger.waits_on_leases() || MAINTAINING.swap(true, Ordering::SeqCst) {
                    return;
                }
            }
        }
    });
    if spawned.is_err() {
        MAINTAINING.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appearance_takes_mode_or_follow_host_but_not_both() {
        let mut s = Session::default();
        let both = appearance(&mut s, Platform::Android, "x", "x", None, &json!({"mode": "dark", "follow_host": true}));
        assert_eq!(both.expect_err("both"), "`mode` and `follow_host` are alternatives: give one");
        let neither = appearance(&mut s, Platform::Android, "x", "x", None, &json!({}));
        assert!(neither.expect_err("neither").contains("follow_host"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn follow_host_is_unsupported_off_macos() {
        assert!(host_appearance().expect_err("unsupported").contains("macOS only"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_host_appearance_reads_on_macos() {
        assert!(matches!(host_appearance(), Ok("light" | "dark")));
    }

    #[test]
    fn an_ended_lease_with_an_unknown_device_reports_it_and_drops_the_priors() {
        let key = "awake-test-unknown";
        {
            let mut st = state();
            st.ledger.record(key, Setting::StayOn, Some("gone-owner"), "0");
            st.targets.remove(key);
        }
        let mut s = Session::default();
        let rows = settle(&mut s);
        let row = rows.iter().find(|r| r["device"] == key).expect("its row");
        assert_eq!(row["restored"], json!(["stay_on_while_plugged_in"]));
        assert!(row["error"].as_str().is_some_and(|e| e.contains("platform")), "{row}");
        assert!(!state().ledger.has(key, Setting::StayOn));
    }
}
