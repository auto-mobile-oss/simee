//! `screen_awake` and `appearance`'s `follow_host` (#2463), and what a lease's end puts back. A
//! change made under a lease records the value it replaced (`sim_core::awake::Ledger`: the first
//! one wins); when the lease ends (`release`, `force`, its connection closing, its ttl) the
//! device gets those values back. `follow_host` sets the host's light or dark now and, under a
//! lease, keeps following the host until the lease ends. A thread of this process (the
//! maintainer) watches for ttl ends and host changes while anything waits on a lease. Nothing is
//! kept across a server restart, so a server that a signal stops first puts back what the leases ending
//! with it changed and every `screen_awake` it turned on ([`restore_on_exit`]); an `appearance` under a
//! lease that goes on (`persist`), or set without one, stays.
//!
//! - Android: `svc power stayon true` and the longest `screen_off_timeout` (`android_system`),
//!   and `appearance`'s `cmd uimode night`. Two backends for `screen_awake` (#2428): stock is
//!   adb's shell; native writes the same two settings through simee's guest agent (API 30+).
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

use crate::params::{opt_bool, str_param};
use crate::session::Session;

/// The methods this module serves: `appearance` passes through it for its prior and `follow_host`.
pub const METHODS: &[&str] = &["screen_awake", "appearance"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// Where a device key's restores and host-following go: its platform, the id its backend takes,
/// and (iOS) the device set the call that named it used, `None` for the default set.
#[derive(Clone, Debug, PartialEq)]
struct Target {
    platform: Platform,
    id: String,
    set: Option<String>,
}

/// The ledger, and each device key's [`Target`].
struct State {
    ledger: Ledger,
    targets: BTreeMap<String, Target>,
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
    // A lease that ended by its ttl or its connection closing gets its values back before this
    // call records anything, so the maintainer's next tick can't undo this call's change.
    log_failed(&settle(s));
    let (platform, id) = crate::table::resolve(s, p)?;
    let key = crate::lease::device_key(s, p)?;
    // The gate let this call through, so a lease on the device is the caller's.
    let set = s.ios.set().ok().flatten();
    state().targets.insert(key.clone(), Target { platform, id: id.clone(), set });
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
pub fn android_plan(key: &str, on: Option<bool>) -> crate::android_system::Awake {
    use crate::android_system::Awake;
    match on {
        None => Awake::Read,
        Some(true) => Awake::On,
        Some(false) => Awake::Off(state().ledger.take(key, &[Setting::StayOn, Setting::ScreenTimeout])),
    }
}

/// Records the priors `screen_awake {on: true}` read on `key`, as its lease holder's (if any).
pub fn recorded(key: &str, priors: &[(Setting, String)]) {
    let owner = crate::lease::holder(key);
    {
        let mut st = state();
        st.targets.insert(key.to_owned(), Target { platform: Platform::Android, id: key.to_owned(), set: None });
        for (setting, prior) in priors {
            st.ledger.record(key, *setting, owner.as_deref(), prior);
        }
    }
    maintain();
}

/// A failed undo keeps what it was to put back.
pub fn put_back(key: &str, plan: &crate::android_system::Awake) {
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
        // Neither: a read of the mode in force, nothing changed (#4207).
        (None, false) => return read_appearance(s, platform, id, p),
    };
    if let Some(owner) = owner {
        // A prior already recorded stays, and becomes this owner's (as `screen_awake`'s do), so
        // this lease's end puts it back and an ended one's no longer does.
        let has = state().ledger.has(key, Setting::Appearance);
        if has {
            state().ledger.record(key, Setting::Appearance, Some(owner), "");
        } else if let Some(prior) = appearance_now(s, platform, id, p)? {
            state().ledger.record(key, Setting::Appearance, Some(owner), &prior);
        }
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

/// `appearance` with neither `mode` nor `follow_host`: the mode in force, `light` or `dark` (Android
/// also `auto`, or the night mode's own word for a schedule set in Settings).
fn read_appearance(s: &mut Session, platform: Platform, id: &str, p: &Value) -> Result<Value, String> {
    match platform {
        Platform::Ios => {
            let mut q = p.clone();
            q["device"] = json!(id);
            if let Some(o) = q.as_object_mut() {
                o.remove("mode");
                o.remove("follow_host");
            }
            crate::ios::call(&mut s.ios, "appearance", &q)
        }
        // The settings module's own read, which says the path it ran (adb, so `stock`).
        Platform::Android => {
            let mut q = p.clone();
            if let Some(o) = q.as_object_mut() {
                o.remove("mode");
                o.remove("follow_host");
            }
            crate::android::call(&mut s.android, "appearance", &q, id)
        }
    }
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
pub fn host_appearance() -> Result<&'static str, String> {
    let out = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "-g", "AppleInterfaceStyle"])
        .output()
        .map_err(|e| format!("couldn't run `defaults` to read the host's appearance: {e}"))?;
    sim_core::awake::host_style(&String::from_utf8_lossy(&out.stdout), &String::from_utf8_lossy(&out.stderr), out.status.success())
}

/// The host's appearance: read on macOS only.
#[cfg(not(target_os = "macos"))]
pub fn host_appearance() -> Result<&'static str, String> {
    Err("follow_host is unsupported on this host: simee reads the host's appearance on macOS only (AppleInterfaceStyle); \
         give `mode` instead"
        .into())
}

/// Puts back what ended leases changed, with `s` reaching the devices: one row per device,
/// {device, restored: [setting names], unfollowed, error?}.
pub fn settle(s: &mut Session) -> Vec<Value> {
    settle_where(s, |key| !tests_own(key), crate::lease::holder)
}

/// Whether a test of this module settles `key` itself: another test's `settle` (or the
/// maintainer's), on another thread, leaves it alone. `awake-test-` keys are settled by their
/// test through [`settle_where`]; a key in [`OWNED`] is settled by `settle` on its owner's thread.
#[cfg(any(test, feature = "testing"))]
fn tests_own(key: &str) -> bool {
    key.starts_with("awake-test-")
        || OWNED.lock().unwrap_or_else(|e| e.into_inner()).get(key).is_some_and(|t| *t != std::thread::current().id())
}

/// The device keys whose settling a test keeps to its own thread, and that thread.
#[cfg(any(test, feature = "testing"))]
static OWNED: Mutex<BTreeMap<String, std::thread::ThreadId>> = Mutex::new(BTreeMap::new());

/// Keeps another thread's `settle` (the maintainer's) from settling `key` in a test: its own does.
#[cfg(all(any(test, feature = "testing"), unix))]
pub fn own_key_for_test(key: &str) {
    OWNED.lock().expect("owned").insert(key.to_owned(), std::thread::current().id());
}

#[cfg(not(any(test, feature = "testing")))]
fn tests_own(_: &str) -> bool {
    false
}

/// [`settle`] for the device keys `device` picks, their leases held by whom `holder` says.
fn settle_where(s: &mut Session, device: impl Fn(&str) -> bool, holder: impl Fn(&str) -> Option<String>) -> Vec<Value> {
    // What the mutation journal recorded (#2462) goes back first, as the later changes were made last.
    let journaled = crate::journal::settle_where(s, &device, &holder);
    let (ended, targets) = {
        let mut st = state();
        let ended = st.ledger.ended_where(device, holder);
        for (key, e) in &ended {
            if e.unfollowed {
                st.applied.remove(key);
            }
        }
        (ended, st.targets.clone())
    };
    journaled.into_iter().chain(ended.into_iter().map(|(key, e)| restore(s, targets.get(&key), &key, e))).collect()
}

/// Runs `f` with `s`'s iOS calls in the device set `set`, then gives `s` back its own.
fn in_set<T>(s: &mut Session, set: Option<String>, f: impl FnOnce(&mut Session) -> T) -> T {
    let own = s.ios.set();
    s.ios.use_set(Ok(set));
    let out = f(s);
    s.ios.use_set(own);
    out
}

/// Logs which of [`settle`]'s rows failed: a restore no caller answers for (the
/// maintainer's, one settled before another call, an exiting server's) is otherwise lost.
pub fn log_failed(rows: &[Value]) {
    for row in rows {
        if let Some(error) = row["error"].as_str() {
            sim_core::serve_log::warn("sim_api", &format!("simee: {}: {} wasn't put back: {error}", row["device"], row["restored"]));
        }
    }
}

fn restore(s: &mut Session, target: Option<&Target>, key: &str, e: Ended) -> Value {
    let names: Vec<&str> = e.priors.iter().map(|(setting, _)| setting.name()).collect();
    let mut row = json!({"device": key, "restored": names, "unfollowed": e.unfollowed});
    let Some(Target { platform, id, set }) = target else {
        row["error"] = json!("the device's platform isn't known");
        return row;
    };
    let mut errors = Vec::new();
    let android_back: Vec<(Setting, String)> = e.priors.iter().filter(|(s, _)| *s != Setting::Appearance).cloned().collect();
    if let Some((_, mode)) = e.priors.iter().find(|(s, _)| *s == Setting::Appearance)
        && let Err(err) = in_set(s, set.clone(), |s| set_appearance(s, *platform, id, mode, &json!({})))
    {
        errors.push(format!("appearance: {err}"));
    }
    if *platform == Platform::Android && !android_back.is_empty() {
        let android = s.android.backend().clone();
        let done = android.device(id).and_then(|d| d.adb(&android)).and_then(|adb| {
            crate::android_system::screen_awake(&adb, &crate::android_system::Awake::Off(android_back), sim_core::awake::STAY_ON_ALL)
        });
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
            // A release since the snapshot put its mode back: leave it.
            if st.applied.get(&key) == Some(&host) || !st.ledger.followers().contains(&key) {
                continue;
            }
            st.targets.get(&key).cloned()
        };
        let Some(Target { platform, id, set }) = target else { continue };
        if in_set(s, set, |s| set_appearance(s, platform, &id, host, &json!({}))).is_ok() {
            let mut st = state();
            if st.ledger.followers().contains(&key) {
                st.applied.insert(key, host);
            }
        }
    }
}

/// What `screen_awake` changes.
#[cfg(unix)]
const HOLD: [Setting; 2] = [Setting::StayOn, Setting::ScreenTimeout];

/// [`restore_on_exit`] for the device keys `device` picks, with a row per device put back.
#[cfg(unix)]
pub fn put_back_at_exit(s: &mut Session, device: impl Fn(&str) -> bool) -> Vec<Value> {
    let mut rows = settle_where(s, &device, crate::lease::holder_after_exit);
    let held: Vec<_> = {
        let mut st = state();
        let keys: Vec<String> = st.ledger.holding(&HOLD).into_iter().filter(|k| device(k)).collect();
        let mut take = |key: String| {
            let ended = Ended { priors: st.ledger.take(&key, &HOLD), unfollowed: false };
            (st.targets.get(&key).cloned(), ended, key)
        };
        keys.into_iter().map(&mut take).collect()
    };
    rows.extend(held.into_iter().map(|(target, ended, key)| restore(s, target.as_ref(), &key, ended)));
    rows
}

/// How long an exiting server waits for [`restore_on_exit`]: a device that doesn't answer keeps
/// what it was set to rather than keeping the server.
#[cfg(unix)]
const EXIT_LIMIT: Duration = Duration::from_secs(10);

/// What a server puts back before it exits: what the leases ending with it changed, and every
/// `screen_awake` it turned on, under a lease that goes on (`persist`) or none at all. The values it
/// would put back are this process's: nobody can after it.
#[cfg(unix)]
pub fn restore_on_exit(make: impl FnOnce() -> Session + Send + 'static) {
    let holds = {
        let st = state();
        st.ledger.waits_on_leases() || !st.ledger.holding(&HOLD).is_empty()
    };
    if !holds && !crate::journal::waits() {
        return;
    }
    let (done, finished) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("simee-exit-restore".into()).spawn(move || {
        log_failed(&put_back_at_exit(&mut make(), |_| true));
        let _ = done.send(());
    });
    if spawned.is_err() || finished.recv_timeout(EXIT_LIMIT).is_err() {
        sim_core::serve_log::warn(
            "sim_api",
            &format!("simee: stopped before every device had its settings back ({} s)", EXIT_LIMIT.as_secs()),
        );
    }
}

/// Starts the maintainer while anything waits on a lease's end: it puts back what a lease ending
/// by its ttl changed, and follows the host. It stops when nothing waits.
pub fn maintain() {
    if !(state().ledger.waits_on_leases() || crate::journal::waits()) || MAINTAINING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("simee-awake".into()).spawn(|| {
        let mut s = Session::default();
        loop {
            std::thread::sleep(TICK);
            log_failed(&settle(&mut s));
            follow_host(&mut s);
            if !(state().ledger.waits_on_leases() || crate::journal::waits()) {
                MAINTAINING.store(false, Ordering::SeqCst);
                // Something recorded between the look and the store starts its own maintainer
                // unless this one carries on.
                if !(state().ledger.waits_on_leases() || crate::journal::waits()) || MAINTAINING.swap(true, Ordering::SeqCst) {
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

    /// A lease ended by its ttl, then a new holder's `appearance` before the maintainer's tick:
    /// the old lease's mode is put back first, so the tick undoes nothing, and the new holder's
    /// release puts back what the device had.
    #[cfg(unix)]
    #[test]
    fn a_new_lease_keeps_its_appearance_over_an_ended_leases_restore() {
        use sim_android::testing::{fake_adb, fake_emulator};
        let dir = sim_core::scratch::Scratch::short("sa-awake-relet");
        let image = dir.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(dir.join("sdk")), avd_home: dir.join("avd") });
        android.running_dir = Some(dir.join("running"));
        android.create("awake-relet", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let _adb = fake_adb(&android);
        let _emulator = fake_emulator(&android, "awake-relet");
        let night = dir.join("sdk/platform-tools/shims/night");
        let backend = android.clone();
        let mut s = Session::with_android(android);
        let key = crate::lease::device_key(&mut s, &json!({"device": "awake-relet", "platform": "android"})).expect("key");
        // Another test's `settle`, or the maintainer's with a session that doesn't know this
        // device, would end a's lease first and drop its prior.
        OWNED.lock().expect("owned").insert(key.clone(), std::thread::current().id());
        let mut run = |method: &str, p: Value| {
            let mut p = p;
            p["device"] = json!("awake-relet");
            p["platform"] = json!("android");
            crate::table::call(&mut s, method, &p)
        };
        run("device_lease", json!({"action": "acquire", "owner": "a", "ttl_s": 30})).expect("a acquires");
        // No mode and no follow_host reads the mode in force (#4207).
        assert_eq!(run("appearance", json!({"owner": "a"})).expect("read")["mode"], "light");
        run("appearance", json!({"mode": "dark", "owner": "a"})).expect("a's dark");
        assert_eq!(run("appearance", json!({"owner": "a"})).expect("read")["mode"], "dark");
        // Shorten the lease only after a's change is recorded, so a slow runner can't end it first.
        run("device_lease", json!({"action": "renew", "owner": "a", "ttl_s": 0.05})).expect("a renews");
        std::thread::sleep(Duration::from_millis(100));
        run("device_lease", json!({"action": "acquire", "owner": "b"})).expect("b acquires");
        assert_eq!(std::fs::read_to_string(&night).expect("night").trim(), "no", "b's acquire put back a's dark");
        run("appearance", json!({"mode": "dark", "owner": "b"})).expect("b's dark");
        // The maintainer's tick, reaching the same AVDs.
        let mut tick = Session::with_android(backend);
        log_failed(&settle_where(&mut tick, |k| k == key, crate::lease::holder));
        assert_eq!(std::fs::read_to_string(&night).expect("night").trim(), "yes", "b's dark was undone");
        let released = run("device_lease", json!({"action": "release", "owner": "b"})).expect("b releases");
        assert_eq!(released["restored"][0]["restored"], json!(["appearance"]), "{released}");
        assert_eq!(std::fs::read_to_string(&night).expect("night").trim(), "no");
    }

    /// A restore runs in the device set the change was made in, not the caller's (nor the
    /// default), and leaves the caller's set as it was.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_restore_runs_in_the_devices_own_set() {
        let key = "awake-test-set";
        let dir = sim_core::scratch::Scratch::short("sa-awake-set");
        {
            let mut st = state();
            st.ledger.record(key, Setting::Appearance, Some("gone-owner"), "light");
            let set = Some(dir.to_string_lossy().into_owned());
            st.targets.insert(key.into(), Target { platform: Platform::Ios, id: "no-such-udid".into(), set });
        }
        let mut s = Session::default();
        s.ios.use_set(Err("the caller's set, not the device's".into()));
        let rows = settle_where(&mut s, |k| k == key, crate::lease::holder);
        let row = rows.iter().find(|r| r["device"] == key).expect("its row");
        assert!(!row["error"].as_str().unwrap_or_default().contains("the caller's set"), "{row}");
        assert_eq!(s.ios.set(), Err("the caller's set, not the device's".into()));
        state().targets.remove(key);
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
        let rows = settle_where(&mut s, |k| k == key, crate::lease::holder);
        let row = rows.iter().find(|r| r["device"] == key).expect("its row");
        assert_eq!(row["restored"], json!(["stay_on_while_plugged_in"]));
        assert!(row["error"].as_str().is_some_and(|e| e.contains("platform")), "{row}");
        assert!(!state().ledger.has(key, Setting::StayOn));
    }
}
