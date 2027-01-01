//! The Android backend: device methods on AVDs and running simee instances, through
//! `sim-android`. Builds on every host; booting needs an Apple silicon Mac (the emulator does).

use std::thread::sleep;
use std::time::Duration;

use serde_json::{Value, json};
use sim_android::Android;
pub use sim_core::backend::Requested;
use sim_core::error_detail::app_failure;
use sim_core::fold::StockPosture;
use sim_core::form_factor::Posture;
use sim_core::hid::Direction;
use sim_core::textedit::{self, Extent, TypeMode};
use sim_core::xr::XrCommand;

use crate::ime_typing::ImeTyping;
use crate::params::{
    button, image_result, need_f64, need_str, opt_bool, opt_u64, reading_json, scroll_params, shaped_png_result, shaped_screen_result,
    shot_path_ready, shot_shape, str_param, swipe_samples, swipe_samples_every, tap_samples, touch_sample, vehicle_area, vehicle_value,
};

/// The SDK and AVD home, read from the environment on first use.
pub struct Session {
    android: Option<Android>,
    /// Whether `create` and `boot` refuse an image this host can't run. A session over a chosen SDK
    /// ([`Session::with`]) is a front end's test of its own code, which makes AVDs of either
    /// architecture on any host, so it doesn't. A `boot_many` worker's session copies its caller's.
    pub check_guest: bool,
}

impl Default for Session {
    fn default() -> Self {
        Session { android: None, check_guest: true }
    }
}

impl Session {
    pub fn with(android: Android) -> Session {
        Session { android: Some(android), check_guest: false }
    }

    /// Whether an image this host can't run is refused ([`Android::create_blocker`]).
    /// `SIMEE_ANY_GUEST=1` turns the refusal off, for an `emu` that runs what this host's doesn't.
    pub fn checks_guest(&self) -> bool {
        self.check_guest && std::env::var_os("SIMEE_ANY_GUEST").is_none_or(|v| v.is_empty() || v == "0")
    }

    pub fn backend(&mut self) -> &Android {
        self.android.get_or_insert_with(crate::host_android)
    }
}

/// How long `tap` and `button` hold without `hold_ms` (iOS has its own, measured: `ios.rs`).
/// 8 ms registered 30 of 30 taps on a Settings row and a Settings switch, and 30 of 30 volume
/// presses, on API 34 and 36 (twice at 8 ms; #3015, docs/benchmarks-pending.md), so the hold is
/// the shortest one measured, down from 60 and 80 ms.
pub const TAP_HOLD: Duration = Duration::from_millis(8);
pub const BUTTON_HOLD: Duration = Duration::from_millis(8);

/// `boot` and `boot_many` parameters only iOS devices take, and why.
const IOS_BOOT_PARAMS: &[(&str, &str)] = &[
    ("settle", "an Android boot waits for sys.boot_completed; call `settle` after it"),
    ("settle_cpu_pct", "it tunes the settle wait"),
    ("settle_window_s", "it tunes the settle wait"),
    ("settle_timeout_s", "it tunes the settle wait"),
    ("settle_trace", "it traces the settle wait"),
    ("profile", "on Android, call `profile` on the booted device"),
    ("shaped", "the network shaper is injected into a simulator's processes"),
    ("env", "it is a simulator launchd's environment"),
];

/// `launch` parameters only iOS devices take, and why.
const IOS_LAUNCH_PARAMS: &[(&str, &str)] = &[
    ("args", "an Android app starts from an intent, not a command line"),
    ("env", "an Android app starts from an intent, with the environment its zygote gives it"),
    ("shaped", "the network shaper is injected into a simulator's processes"),
    ("ui_trace", "the tracer is a library inserted into a simulator's SwiftUI process"),
    ("wait_alive_ms", "an iOS launch watches the new process; Android's `launch` reports the pid it waits for"),
    ("nav_reader", "the navigation reader is a library inserted into a simulator's UIKit process"),
];

/// `startup_time` parameters only iOS devices take, and why.
const IOS_STARTUP_PARAMS: &[(&str, &str)] = &[
    ("settle_ms", "Android reports the first frame itself (`am start -W`); iOS reads it off the screen"),
    ("timeout_ms", "Android reports the first frame itself (`am start -W`); iOS reads it off the screen"),
];

/// Rejects iOS-only boot parameters that ask for something (a `false`, `null`, empty or absent
/// one asks for nothing), naming the platform that has them.
fn reject_ios_boot_params(method: &str, p: &Value) -> Result<(), String> {
    reject_ios_params(method, p, IOS_BOOT_PARAMS)
}

/// `ready: "ui"` and its `backend` (#2485), which `boot` and `settle` take for iOS devices only:
/// SpringBoard's screen read through the accessibility helper or `simctl`. `ready: "booted"` asks
/// for what an Android boot does anyway.
fn reject_ios_ready(method: &str, p: &Value) -> Result<(), String> {
    match sim_core::boot_ready::Ready::parse(p.get("ready"))? {
        sim_core::boot_ready::Ready::Ui => Err(format!(
            "`{method}` takes `ready: \"ui\"` for iOS devices only (SpringBoard's screen); an Android boot waits for \
             sys.boot_completed, and `settle` for system_server"
        )),
        sim_core::boot_ready::Ready::Booted if p.get("backend").is_some_and(|v| !v.is_null()) => {
            let picks = if method == "boot" { "CoreSimulator or `simctl boot`" } else { "how `ready: \"ui\"` waits" };
            Err(format!("`{method}` takes `backend` for iOS devices only (it picks {picks})"))
        }
        sim_core::boot_ready::Ready::Booted => Ok(()),
    }
}

/// A whole-number parameter: absent or null is `None`, anything else that isn't a whole number is refused.
fn whole(p: &Value, key: &str) -> Result<Option<u64>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| format!("{key} must be a whole number")),
    }
}

/// `boot`'s hardware options on Android (#2515): `cold`, `wipe_data`, `gpu`, `memory_mb`, `cores`,
/// checked, as emu flags.
pub fn boot_hw(p: &Value) -> Result<sim_core::android_hw::BootHw, String> {
    let gpu = match p.get("gpu") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_str().ok_or("gpu must be a mode name (auto, host, swiftshader_indirect, ...)")?),
    };
    sim_core::android_hw::BootHw::new(
        opt_bool(p, "cold")?.unwrap_or(false),
        opt_bool(p, "wipe_data")?.unwrap_or(false),
        gpu,
        whole(p, "memory_mb")?,
        whole(p, "cores")?,
    )
}

/// `create`'s hardware options on Android (#2515): `lcd`, `ram_mb`, `heap_mb`, `cores`, `disk_mb`, checked.
pub fn create_hw(p: &Value) -> Result<sim_core::android_hw::CreateHw, String> {
    let lcd = match p.get("lcd") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_str().ok_or("lcd must be `WIDTHxHEIGHT` or `WIDTHxHEIGHT@DPI`")?),
    };
    sim_core::android_hw::CreateHw::new(lcd, whole(p, "ram_mb")?, whole(p, "heap_mb")?, whole(p, "cores")?, whole(p, "disk_mb")?)
}

/// The hardware options an iOS `boot` or `create` was given: refused, not dropped (#2515).
// Called by the iOS backend, which only macOS builds.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn reject_android_hw(method: &str, p: &Value) -> Result<(), String> {
    let keys: &[&str] = if method == "boot" {
        &["cold", "wipe_data", "gpu", "memory_mb", "cores"]
    } else {
        &["lcd", "ram_mb", "heap_mb", "cores", "disk_mb"]
    };
    for key in keys {
        if !matches!(p.get(*key), None | Some(Value::Null | Value::Bool(false))) {
            return Err(format!("`{method}` takes `{key}` for Android devices only (an AVD's hardware)"));
        }
    }
    Ok(())
}

/// [`reject_ios_boot_params`] for any table of iOS-only parameters.
fn reject_ios_params(method: &str, p: &Value, params: &[(&str, &str)]) -> Result<(), String> {
    for (key, why) in params {
        let asks = match p.get(*key) {
            None | Some(Value::Null | Value::Bool(false)) => false,
            Some(Value::Object(m)) => !m.is_empty(),
            Some(Value::Array(a)) => !a.is_empty(),
            Some(_) => true,
        };
        if asks {
            return Err(format!("`{method}` takes `{key}` for iOS devices only ({why})"));
        }
    }
    Ok(())
}

/// What an Android `install` call asks for (#2441), read and checked before anything runs.
struct InstallPlan {
    options: sim_core::android_install::Options,
    /// `existing`: the package another user has, to install for `options.user`.
    existing: Option<String>,
    /// `path` then `paths`: the APKs of one app, or one `.aab` or `.apks`.
    files: Vec<std::path::PathBuf>,
    /// What bundletool is told about an `.aab` or `.apks` (#4780).
    bundle: sim_core::android_install::Bundle,
    /// The `.aab`'s built APK set, or the `.apks` given: [`InstallPlan::prepare`] fills it.
    set: Option<sim_android::install::ApkSet>,
}

impl InstallPlan {
    fn read(p: &Value) -> Result<InstallPlan, String> {
        let options = sim_core::android_install::Options::from_params(p)?;
        let existing = match p.get("existing") {
            None | Some(Value::Null) => None,
            Some(Value::String(package)) => Some(sim_android::apps::package_name(package)?.to_owned()),
            Some(_) => return Err("`existing` is the package name another user has installed".into()),
        };
        let files = crate::install_guard::files(p)?;
        let bundle = sim_core::android_install::Bundle::from_params(p)?;
        if existing.is_some() {
            if !files.is_empty() {
                return Err("`existing` installs a package the device already has: it takes no `path`".into());
            }
            if options.downgrade || options.grant_all || options.test_only {
                return Err("`existing` takes `user` only (`pm install-existing` has no other option)".into());
            }
        } else if files.is_empty() {
            need_str(p, "path")?;
        }
        let built = bundle.as_ref().is_some_and(|b| b.keystore.is_some() || b.local_testing);
        let plan = InstallPlan { options, existing, files, bundle: bundle.clone().unwrap_or_default(), set: None };
        if plan.bundletool() && plan.files.len() > 1 {
            return Err("an .aab or .apks installs alone: bundletool picks its splits".into());
        }
        if plan.bundletool() && plan.options.user.is_some() {
            return Err("an .aab or .apks installs for every user (bundletool takes none): use .apk files for `user`".into());
        }
        if bundle.is_some() && !plan.bundletool() {
            return Err("`bundle` takes an .aab or .apks: an .apk is already built and signed".into());
        }
        if built && !plan.is("aab") {
            return Err("`bundle`'s keystore and local_testing take an .aab: an .apks is already built and signed".into());
        }
        Ok(plan)
    }

    fn is(&self, extension: &str) -> bool {
        self.files.iter().any(|f| f.extension().is_some_and(|e| e.eq_ignore_ascii_case(extension)))
    }

    /// Whether bundletool installs it, which is the stock path.
    fn bundletool(&self) -> bool {
        self.is("aab") || self.is("apks")
    }

    /// Builds an `.aab`'s APK set, which changes nothing on the device. Not for `backend: native`,
    /// which refuses bundletool's files.
    fn prepare(&mut self, p: &Value, d: &sim_android::Device, android: &Android) -> Result<(), String> {
        if self.bundletool() && p.get("backend").and_then(Value::as_str) != Some("native") {
            let file = &self.files[0];
            self.set = Some(if self.is("aab") {
                d.adb(android)?.build_apks(file, &self.bundle)?
            } else {
                sim_android::install::ApkSet::given(file)
            });
        }
        Ok(())
    }

    /// The package its files install, read from the base APK's manifest.
    fn package(&self) -> Result<String, String> {
        crate::install_guard::package_of(self.set.as_ref().map_or(self.files.first(), |s| Some(&s.apks)), self.set.is_some())
    }

    /// The answer: what was installed, for `backend::run` to stamp with the path that ran.
    fn answer(&self) -> Value {
        match &self.existing {
            Some(package) => json!({"existing": package, "user": self.options.user}),
            None => json!({"installed": self.files}),
        }
    }
}

/// `install`'s paths (#2441, backends #2428): native streams the files into `cmd package` over
/// simee's own adb client, as `adb install` does (#4387); stock is `adb install`, `install-multiple`
/// and `pm install-existing`.
/// An `.aab` or `.apks` is bundletool's, which is stock's.
fn install_native_check(plan: &InstallPlan, d: &sim_android::Device, android: &Android) -> Result<sim_android::apps::Adb, String> {
    let adb = d.adb(android)?;
    adb.native_client()?;
    if plan.bundletool() {
        return Err("an .aab or .apks installs through bundletool, which is the stock path".into());
    }
    Ok(adb)
}

fn install_stock_check(d: &sim_android::Device, android: &Android) -> Result<sim_android::apps::Adb, String> {
    let adb = d.adb(android)?;
    adb.binary()?;
    Ok(adb)
}

/// `install`'s two paths through `backend::run`.
fn install_with(p: &Value, plan: &mut InstallPlan, d: &sim_android::Device, android: &Android) -> Result<Value, String> {
    crate::backend::run(
        "install",
        sim_core::platform::Platform::Android,
        p,
        plan,
        |_| None,
        (
            |plan: &mut InstallPlan| install_native_check(plan, d, android),
            |plan: &mut InstallPlan, adb: sim_android::apps::Adb| {
                match &plan.existing {
                    Some(package) => adb.install_existing_native(package, plan.options.user.as_deref()),
                    None => adb.install_native(&plan.files, &plan.options),
                }
                .map(|()| plan.answer())
                .map_err(|e| app_failure("app_install_failed", e))
            },
        ),
        (
            |_: &mut InstallPlan| install_stock_check(d, android),
            |plan: &mut InstallPlan, adb: sim_android::apps::Adb| {
                match &plan.existing {
                    Some(package) => adb.install_existing_stock(package, plan.options.user.as_deref()),
                    None => match &plan.set {
                        Some(set) => adb.install_apks(&set.apks, &plan.bundle.modules, &plan.options),
                        None => adb.install_stock(&plan.files, &plan.options),
                    },
                }
                .map(|()| plan.answer())
                .map_err(|e| app_failure("app_install_failed", e))
            },
        ),
    )
}

/// The app methods, over adb: the parameters are read before anything runs, so a missing one is
/// reported whether or not the device is up. Results are iOS's: nothing for `uninstall` and
/// `terminate`, `{url, app}` for `open_url` (the package in front once the URL is opened, null if none; `install` says what it installed and which backend ran), `{pid}` for `launch` (null when the app's process
/// isn't named for its package) with the launcher `activity` it started, the package names for `apps`.
fn app(android: &Android, d: &sim_android::Device, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "install" => {
            let mut plan = InstallPlan::read(p)?;
            // The signers the installed app must have, and the uninstall that gets past a refusal (#4780).
            let guard = crate::install_guard::Guard::read(p, plan.existing.is_some(), plan.options.user.is_some())?;
            // `if_changed` and `reset_data` (#3051): skip an identical build, clear the app's data.
            let mut check = crate::install_check::Android::read(p, &plan.files, plan.existing.as_deref(), plan.options.user.is_some())?;
            if let Some(c) = check.as_mut()
                && let Some(skipped) = c.skip(&d.adb(android)?, &d.info.udid)?
            {
                return Ok(skipped);
            }
            plan.prepare(p, d, android)?;
            let answer = if guard.any() {
                let package = plan.package()?;
                guard.install(&d.adb(android)?, &package, || install_with(p, &mut plan, d, android))
            } else {
                install_with(p, &mut plan, d, android)
            };
            // What `apk_check` says of the files a device refused (#5474); bundletool picks a set's.
            let answer = answer.map_err(|e| {
                if plan.existing.is_some() || plan.bundletool() { e } else { crate::apk_check::beside(e, &plan.files, || d.adb(android)) }
            })?;
            match check {
                Some(c) => c.after(&d.adb(android)?, &d.info.udid, answer),
                None => Ok(answer),
            }
        }
        "uninstall" => {
            let (package, user) = package_user(p)?;
            let keep_data = opt_bool(p, "keep_data")?.unwrap_or(false);
            let signers = sim_core::android_install::signers(p)?;
            let adb = d.adb(android)?;
            if let Some(expected) = &signers {
                crate::install_guard::before_uninstall(&adb, package, user.as_ref(), expected)?;
            }
            // A package that isn't installed is already uninstalled (#4205).
            if !adb.uninstall_if_installed(package, user.as_ref(), keep_data)? {
                return Ok(sim_core::already::answer());
            }
            if signers.is_some() && adb.is_installed_for(package, user.as_ref())? {
                return Err(format!("`pm uninstall` said it removed `{package}`, and the device still has it"));
            }
            Ok(if keep_data { json!({"data_kept": true}) } else { Value::Null })
        }
        "launch" => {
            let LaunchRequest { package, restart, intent, backtraces } = launch_request(p)?;
            if let Some(plan) = intent {
                return launch_intent(android, d, package, restart, plan, p);
            }
            if backtraces {
                let b = d.adb(android)?.launch_with_backtraces(package).map_err(launch_failed)?;
                let mut answer = json!({"pid": b.launched.pid, "activity": b.launched.activity, "malloc_stack_logging": b.verified});
                if !b.verified {
                    answer["warnings"] = json!([
                        "the app's process doesn't map `libc_malloc_debug.so`, so `mem_leaks` may have no stacks: check that the app \
                         started and `adb shell su 0 cat /proc/<pid>/maps` (the property is cleared either way)"
                    ]);
                }
                return Ok(answer);
            }
            // A wrap property a dead malloc_stack_logging launch left behind would slow this start too.
            let warning = d.adb(android)?.clear_stale_wrap(package)?;
            let l = d.adb(android)?.launch(package, restart).map_err(launch_failed)?;
            let mut answer = json!({"pid": l.pid, "activity": l.activity});
            let warnings: Vec<String> = warning.into_iter().chain(no_process(package, l.pid)).collect();
            if !warnings.is_empty() {
                answer["warnings"] = json!(warnings);
            }
            Ok(answer)
        }
        "startup_time" => {
            let (package, kind, runs) = startup_request(p)?;
            let setup = crate::startup::android_setup(p, kind)?;
            let t = d.adb(android)?.startup_time(package, kind, runs, setup).map_err(launch_failed)?;
            let samples: Vec<f64> = t.runs.iter().map(|ms| *ms as f64).collect();
            let mut answer = crate::startup::report(kind, "am start -W TotalTime (the logcat Displayed time)", &samples)?;
            answer["activity"] = json!(t.activity);
            if !t.discarded.is_empty() {
                answer["discarded"] = json!(t.discarded);
            }
            if setup.fully_drawn.is_some() {
                answer["fully_drawn"] = crate::startup::fully_drawn(&t.fully_drawn);
            }
            if let Some(compiled) = t.compiled {
                answer["compiled"] = json!(compiled);
            }
            Ok(answer)
        }
        "terminate" => {
            let (package, user) = package_user(p)?;
            // An app that wasn't running is already stopped (#4205).
            Ok(if d.adb(android)?.terminate_reporting(package, user.as_ref())? { Value::Null } else { sim_core::already::answer() })
        }
        "apps" => {
            let all = opt_bool(p, "all")?.unwrap_or(false);
            d.adb(android)?.apps(all).map(|names| json!(names))
        }
        _ => {
            let url = url_param(p)?;
            let adb = d.adb(android)?;
            adb.open_url(url, str_param(p, "bundle_id"))?;
            // The app that received the URL (#3135): the resumed activity's package, read once
            // with no wait (`am start` returns once the activity is started). Reads that fail or
            // find nothing resumed name no app; the URL was opened either way.
            let read = || adb.foreground_package_if_any().ok().flatten();
            // Between two activities nothing is resumed: one more look, a moment later (#4868).
            let app = read().or_else(|| {
                sleep(Duration::from_millis(500));
                read()
            });
            Ok(json!({"url": url, "app": app}))
        }
    }
}

/// The URL `open_url` opens.
fn url_param(p: &Value) -> Result<&str, String> {
    need_str(p, "url")
}

/// The package and the optional `user` of `uninstall` and `terminate`.
fn package_user(p: &Value) -> Result<(&str, Option<sim_core::intent::User>), String> {
    Ok((need_str(p, "bundle_id")?, user_param(p)?))
}

/// What `launch` asks for, as its parameters say.
struct LaunchRequest<'a> {
    package: &'a str,
    restart: bool,
    /// An activity, extras, flags, a user, `wait_foreground` or a `backend` came with it: the
    /// wait for the foreground and the named component ([`intent_plan`]).
    intent: Option<(bool, Option<String>)>,
    /// `malloc_stack_logging`: start with malloc_debug backtraces on.
    backtraces: bool,
}

/// `launch`'s request, and every refusal that needs no device: the iOS-only parameters, an intent
/// with `malloc_stack_logging` (which starts the launcher activity), `malloc_stack_logging`
/// without a restart, and what a named activity, extras and flags make of an intent.
fn launch_request<'a>(p: &'a Value) -> Result<LaunchRequest<'a>, String> {
    let package = need_str(p, "bundle_id")?;
    reject_ios_params("launch", p, IOS_LAUNCH_PARAMS)?;
    let restart = opt_bool(p, "restart")?.unwrap_or(true);
    let wants_intent = sim_core::launch::wants_intent(p);
    let backtraces = opt_bool(p, "malloc_stack_logging")?.unwrap_or(false);
    let mut intent = None;
    if wants_intent {
        if backtraces {
            return Err(format!(
                "`malloc_stack_logging` starts the app's launcher activity: leave out {}",
                sim_core::launch::INTENT_KEYS.map(|k| format!("`{k}`")).join(", ")
            ));
        }
        intent = Some(intent_plan(package, p)?);
    } else if backtraces && !restart {
        return Err("`malloc_stack_logging` starts the app with malloc_debug backtraces on, which only a new process gets: leave \
                    `restart` at its default (true)"
            .into());
    }
    Ok(LaunchRequest { package, restart, intent, backtraces })
}

/// What `launch` says of an app that started and has no process left, with no crash logged (#5128).
fn no_process(package: &str, pid: Option<u32>) -> Option<String> {
    pid.is_none().then(|| {
        format!("{package} started, but has no process: it ended by itself, or runs in one that isn't named for it (`logs` may say why)")
    })
}

/// The optional `user` of `uninstall` and `terminate`: an id, `current` or `all`.
fn user_param(p: &Value) -> Result<Option<sim_core::intent::User>, String> {
    p.get("user").filter(|v| !v.is_null()).map(sim_core::intent::User::parse).transpose()
}

/// An intent launch's `wait_foreground` and named component, with the extras, flags and user read
/// before anything runs, against the component (or a stand-in for the launcher activity, which is
/// looked up on the device).
fn intent_plan(package: &str, p: &Value) -> Result<(bool, Option<String>), String> {
    let wait = sim_core::launch::wait_foreground(p)?;
    let named = sim_core::launch::activity(p)?.map(|a| sim_core::launch::component(package, a)).transpose()?;
    let probe = named.clone().unwrap_or_else(|| format!("{package}/.Launcher"));
    sim_core::intent::Intent::parse(&sim_core::launch::intent_params(&probe, p))?;
    Ok((wait, named))
}

/// `launch` with a named activity, extras, flags, a user, `wait_foreground` or a `backend` (#2439):
/// `activity` (default the launcher activity) goes into the start that `intent` builds, `restart`
/// stops the app first (`am force-stop`), and `wait_foreground` waits up to the start deadline
/// (30 s) for the app to be in front. Two backends (#2428): native sends the start through simee's
/// guest agent (`startActivityAndWait`, as `intent`'s native path), stock runs `am start -W` over
/// adb. An agent that never started (after the stop, before any start) is a refusal, so `auto` runs stock. The answer is `launch`'s, `pid` and `activity`, with `backend_used`.
fn launch_intent(
    android: &Android,
    d: &sim_android::Device,
    package: &str,
    restart: bool,
    (wait, named): (bool, Option<String>),
    p: &Value,
) -> Result<Value, String> {
    let user = user_param(p)?;
    let start = |adb: &sim_android::apps::Adb,
                 send: &dyn Fn(&sim_android::apps::Adb, &sim_core::intent::Intent) -> Result<Value, String>| {
        let (component, leanback) = match &named {
            Some(c) => (c.clone(), false),
            None => adb.launcher(package, user.as_ref()).map(|l| (l.component, l.leanback)).map_err(launch_failed)?,
        };
        let mut params = sim_core::launch::intent_params(&component, p);
        if leanback {
            params["categories"] = json!(["android.intent.category.LEANBACK_LAUNCHER"]);
        }
        let intent = sim_core::intent::Intent::parse(&params)?;
        if restart {
            adb.terminate_for(package, user.as_ref())?;
        }
        let since = std::time::Instant::now();
        send(adb, &intent)?;
        let pid = adb.started_pid(&component, since).map_err(launch_failed)?;
        if wait {
            adb.wait_foreground(package, adb.deadlines.start).map_err(launch_failed)?;
        }
        let mut answer = json!({"pid": pid, "activity": component});
        if let Some(w) = no_process(package, pid) {
            answer["warnings"] = json!([w]);
        }
        Ok(answer)
    };
    crate::backend::run(
        "launch",
        sim_core::platform::Platform::Android,
        p,
        &mut (),
        |_| d.api_level(android),
        (
            |_: &mut ()| {
                let adb = d.adb(android)?;
                sim_android::settings_agent::available(android)?;
                Ok(adb)
            },
            |_: &mut (), adb| {
                // An agent that never came up started nothing: the refusal lets `auto` run stock.
                start(&adb, &|adb, i| {
                    crate::android_intent::send_native(adb, android, i).map_err(|e| {
                        if sim_android::settings_agent::nothing_ran(&e) { sim_core::backend::refused(e) } else { launch_failed(e) }
                    })
                })
            },
        ),
        (|_: &mut ()| d.adb(android), |_: &mut (), adb| start(&adb, &|adb, i| crate::android_intent::send(adb, i).map_err(launch_failed))),
    )
}

fn launch_failed(e: String) -> String {
    app_failure("app_launch_failed", e)
}

/// The longest `exec` `timeout_s`: a day.
const MAX_EXEC_TIMEOUT_S: u64 = 86_400;

/// `startup_time`'s app, kind and runs, with no iOS-only parameter.
fn startup_request(p: &Value) -> Result<(&str, sim_core::startup::Kind, usize), String> {
    let request = crate::startup::options(p)?;
    reject_ios_params("startup_time", p, IOS_STARTUP_PARAMS)?;
    crate::startup::android_setup(p, request.1)?;
    Ok(request)
}

/// What `kill` does: stop an app, or signal a process.
enum Kill<'a> {
    Stop(&'a str),
    Signal { pid: i64, signal: i64, force: bool },
}

/// `kill`'s request: a `pid` (with a `signal`) or a `bundle_id`, not both and not neither.
fn kill_request(p: &Value) -> Result<Kill<'_>, String> {
    let pid = match p.get("pid") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().ok_or("pid must be an integer")?),
    };
    let force = opt_bool(p, "force")?.unwrap_or(false);
    match (pid, str_param(p, "bundle_id")) {
        (Some(_), Some(_)) => Err("give `pid` or `bundle_id`, not both".into()),
        // A stop ends the app, as only these two signals do: STOP or 0 must not.
        (None, Some(package)) => match sim_core::input_check::signal(p.get("signal"), sim_core::input_check::Os::Linux)? {
            9 | 15 => Ok(Kill::Stop(package)),
            _ => Err("on Android `bundle_id` stops the app: any `signal` but SIGTERM and SIGKILL goes with `pid`".into()),
        },
        (Some(pid), None) => {
            let signal = sim_core::input_check::signal(p.get("signal"), sim_core::input_check::Os::Linux)?;
            Ok(Kill::Signal { pid, signal, force })
        }
        (None, None) => Err("give `pid` (a signal) or `bundle_id` (an app stop)".into()),
    }
}

/// `exec`'s program, arguments, environment and limits.
type ExecRequest<'a> = (&'a str, Vec<String>, Vec<(String, String)>, sim_android::procs::ExecLimits);

fn exec_request(p: &Value) -> Result<ExecRequest<'_>, String> {
    let program = need_str(p, "program")?;
    // Unlike iOS's, a value that isn't a string is refused: dropping it would change the argv.
    let args = match p.get("args") {
        None | Some(Value::Null) => Vec::new(),
        Some(v) => v
            .as_array()
            .and_then(|a| a.iter().map(|w| w.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>())
            .ok_or("`args` must be a list of strings")?,
    };
    let env = match p.get("env") {
        None | Some(Value::Null) => Vec::new(),
        Some(v) => v
            .as_object()
            .and_then(|o| o.iter().map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect::<Option<Vec<_>>>())
            .ok_or("`env` must be an object of strings (names to values)")?,
    };
    let defaults = sim_android::procs::ExecLimits::default();
    let at_least_1 = |key: &str| match opt_u64(p, key) {
        Some(0) => Err(format!("{key} must be at least 1")),
        n => Ok(n),
    };
    let timeout = match at_least_1("timeout_s")? {
        Some(s) if s > MAX_EXEC_TIMEOUT_S => return Err(format!("timeout_s must be at most {MAX_EXEC_TIMEOUT_S} (a day)")),
        s => s,
    };
    let limits = sim_android::procs::ExecLimits {
        timeout: timeout.map_or(defaults.timeout, Duration::from_secs),
        max_bytes: at_least_1("max_bytes")?.map_or(defaults.max_bytes, |n| usize::try_from(n).unwrap_or(usize::MAX)),
    };
    Ok((program, args, env, limits))
}

/// `console`'s commands: the one `command`, else the strings of `commands`.
fn console_commands(p: &Value) -> Result<Vec<String>, String> {
    match (str_param(p, "command"), p.get("commands").and_then(Value::as_array)) {
        (Some(c), _) => Ok(vec![c.to_owned()]),
        (None, Some(list)) => Ok(list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()),
        (None, None) => Err("give `command` or `commands`".into()),
    }
}

/// `processes`, `kill` and `exec`, over adb, in iOS's shapes: `processes` rows with each app
/// process's `package` too, nothing for `kill` (a signal to `pid`, or with `bundle_id` an app stop:
/// `am force-stop`), and `exec`'s `{pid, stdout, stderr}` with `exit_code` and `truncated`.
fn debug(android: &Android, d: &sim_android::Device, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "processes" => Ok(d
            .adb(android)?
            .processes()?
            .into_iter()
            .map(|r| {
                json!({"pid": r.pid, "ppid": r.ppid, "cpu": r.cpu, "rss_kb": r.rss_kb, "elapsed": r.elapsed, "name": r.name,
                    "path": r.path, "package": r.package})
            })
            .collect()),
        "kill" => match kill_request(p)? {
            Kill::Stop(package) => d.adb(android)?.terminate(package).map(|()| Value::Null),
            Kill::Signal { pid, signal, force } => d.adb(android)?.kill(pid, signal, force).map(|()| Value::Null),
        },
        _ => {
            let (program, args, env, limits) = exec_request(p)?;
            // Root is asked for exactly: a flag that isn't a boolean never runs as the shell user.
            let adb = d.adb(android)?;
            let out = if opt_bool(p, "root")?.unwrap_or(false) {
                adb.exec_root(program, &args, &env, limits)?
            } else {
                adb.exec(program, &args, &env, limits)?
            };
            Ok(json!({"pid": out.pid, "stdout": out.stdout, "stderr": out.stderr, "exit_code": out.exit_code, "truncated": out.truncated}))
        }
    }
}

/// `audio_volume`'s `stream`: what apps play on by default.
fn volume_stream(p: &Value) -> Result<sim_android::audio::VolumeStream, String> {
    use sim_android::audio::VolumeStream as S;
    match str_param(p, "stream").unwrap_or("music") {
        "music" => Ok(S::Music),
        "ring" => Ok(S::Ring),
        "alarm" => Ok(S::Alarm),
        other => Err(format!("`stream` is music, ring or alarm, not `{other}`")),
    }
}

/// `audio_state`, `audio_volume` and `audio_mute` on the guest's media stream, over adb, in iOS's
/// shapes: `{settings, muted, host_devices}` (settings: the media stream's `volume` as
/// `audio_volume`'s level, every stream, the ringer mode and the focus stack; muted: the media
/// stream's; no host devices, since emu plays on the host's default output and can't be routed),
/// nothing for `audio_volume`, and `{muted}` read back after a mute. Parameters are read first.
fn audio(android: &Android, d: &sim_android::Device, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "audio_volume" => {
            let level = crate::params::volume_level(p)?;
            d.adb(android)?.set_stream_volume(volume_stream(p)?, level).map(|_| Value::Null)
        }
        "audio_mute" => {
            let on = crate::params::need_bool(p, "on")?;
            d.adb(android)?.set_media_mute(on).map(|muted| json!({"muted": muted}))
        }
        _ => {
            let state = d.adb(android)?.audio_state()?;
            let music = state.stream("music");
            let streams: Vec<Value> = state
                .streams
                .iter()
                .map(|s| json!({"stream": s.name, "volume": s.volume, "min": s.min, "max": s.max, "muted": s.muted, "devices": s.devices}))
                .collect();
            let focus: Vec<Value> =
                state.focus.iter().map(|f| json!({"package": f.package, "uid": f.uid, "gain": f.gain, "client": f.client})).collect();
            Ok(json!({
                "settings": {
                    "volume": music.and_then(|m| Some(sim_android::audio::level(m.volume?, m.min, m.max?))),
                    "streams": streams,
                    "ringer_mode": state.ringer_mode,
                    "focus": focus,
                    "focus_owner": state.focus.last().map(|f| f.package.clone()),
                },
                "muted": music.is_some_and(|m| m.muted),
                "host_devices": Value::Null,
            }))
        }
    }
}

/// `audio_capture_start` on a device simee's emu runs: its sound card's playback tap writes a WAV
/// to `path`, or to a file of simee's own that the stop measures and removes. `mute` is refused:
/// the tap can't silence the host output (a device simee boots without `audio` plays nothing on
/// the host anyway). Answers in iOS's shape: `{capture_id, started}`.
fn audio_capture_start(d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    if opt_bool(p, "mute")? == Some(true) {
        return Err("`mute` isn't available on Android: emu's tap can't silence the host output; a device booted without \
                    `audio` (simee's default) plays nothing on the host"
            .into());
    }
    let path = str_param(p, "path").map(std::path::Path::new);
    let (id, file) = d.audio_capture_start(path)?;
    Ok(json!({"capture_id": id, "started": {"device": d.info.name, "path": file.keep.then(|| file.path.display().to_string())}}))
}

/// `audio_capture_stop` for an Android capture (its id is `android-<avd>`): stops the tap and
/// measures the file in iOS's result shape (frames, sample_rate, duration_ms, rms, peak, dbfs,
/// path: null when simee chose the file), plus what Android adds: channels, dropped_frames, the
/// guest's PCM format and peak_hz, the strongest tone's frequency (null for silence).
pub fn audio_capture_stop(s: &mut Session, p: &Value) -> Result<Value, String> {
    let id = need_str(p, "capture_id")?;
    let avd = id.strip_prefix(sim_android::audio::CAPTURE_ID_PREFIX).ok_or_else(|| format!("no capture `{id}`"))?;
    let android = s.backend().clone();
    let d = android.avd_device(avd).map_err(|e| format!("capture `{id}`: {e}"))?;
    let c = d.audio_capture_stop()?;
    let mut out = json!({
        "frames": c.stats.frames,
        "sample_rate": c.sample_rate,
        "channels": c.channels,
        "duration_ms": c.stats.duration_ms,
        "rms": c.stats.rms,
        "peak": c.stats.peak,
        "dbfs": c.stats.dbfs,
        "peak_hz": c.peak_hz,
        "dropped_frames": c.tap.dropped_frames,
        "format": c.tap.format,
        "path": c.file.keep.then(|| c.file.path.display().to_string()),
    });
    if let Some(e) = c.tap.error {
        out["error"] = json!(e);
    }
    Ok(out)
}

/// A running device's ABIs and native bridge state (#3046): `abis` is `null` when it isn't
/// running or adb can't be asked. A parked guest's adb shells hang, so `info` (which leaves it
/// parked) doesn't ask: `abis_note` says to unpark.
fn abis_of(d: &sim_android::Device, android: &sim_android::Android) -> Value {
    let parked = crate::android_park::parked_states(std::slice::from_ref(d)).get(&d.info.udid).is_some_and(|&(p, _)| p);
    abis_value(d.running.is_some(), parked, || {
        let adb = d.adb(android)?;
        let limit = adb.deadlines.query;
        adb.shell_output(sim_core::native_bridge::PROPS_COMMAND, limit)
    })
}

/// `abis_of`'s reply for a device that `running` and is `parked` or not, with `read` as the one
/// adb shell (never called for a device that isn't running or is parked).
pub fn abis_value(running: bool, parked: bool, read: impl FnOnce() -> Result<(bool, String), String>) -> Value {
    if !running {
        return json!({"abis": null});
    }
    if parked {
        return json!({"abis": null, "abis_note": "parked: its guest is frozen, so adb can't be asked; `unpark` it and call `info` again"});
    }
    match read() {
        Ok((true, text)) => {
            let abis = sim_core::native_bridge::Abis::from_props(&text);
            let mut out = json!(abis);
            out["note"] = json!(abis.arm_only_note());
            json!({"abis": out})
        }
        _ => json!({"abis": null}),
    }
}

/// What `fold` asks for.
enum FoldAsk {
    Folded(bool),
    Angle(f32),
    Posture(StockPosture),
    /// The open device's outer screen (#4785): a device state, not a hinge angle.
    RearDisplay,
}

/// `fold`'s request: `folded`, else `angle` (in the hinge's range), else a `posture` by name.
fn fold_request(p: &Value) -> Result<FoldAsk, String> {
    const POSTURES: &str = "closed, half-opened, opened, flipped, tent, rear-display";
    match (opt_bool(p, "folded")?, p.get("angle").and_then(Value::as_f64), str_param(p, "posture")) {
        (Some(folded), ..) => Ok(FoldAsk::Folded(folded)),
        (None, Some(a), _) => sim_android::check_hinge_angle(a as f32).map(|()| FoldAsk::Angle(a as f32)),
        (None, None, Some("rear-display")) => Ok(FoldAsk::RearDisplay),
        (None, None, Some(name)) => {
            StockPosture::parse(name).map(FoldAsk::Posture).ok_or_else(|| format!("unknown posture `{name}` ({POSTURES})"))
        }
        (None, None, None) => Err(format!("give `folded` (true|false), `angle` (0-180; 0-360 on a dual-screen) or `posture` ({POSTURES})")),
    }
}

/// `fold`: `folded` (the console's `fold` or `unfold`), a hinge `angle`, or a `posture` (stock's
/// names or ids: closed, half-opened, opened, flipped, tent, or rear-display, a device state); a `null` one is absent. Answers
/// with the hinge as simee's emulator then has it (angle, posture, whether folded, the display
/// size the guest lays out for), or, from one that doesn't say (the stock emulator), what was
/// asked.
fn fold(android: &sim_android::Android, d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    let ask = fold_request(p)?;
    // Simee's own override of the device state, dropped before the hinge moves: it would hold the
    // layout where it is.
    let mark = d.state_dir().map(|dir| dir.join("rear_display"));
    if !matches!(ask, FoldAsk::RearDisplay)
        && let Some(mark) = mark.as_ref().filter(|m| m.exists())
    {
        device_state(&d.adb(android)?, "state reset")?;
        std::fs::remove_file(mark).map_err(|e| format!("{}: {e}", mark.display()))?;
    }
    let asked = match ask {
        FoldAsk::Folded(folded) => {
            d.fold_display(folded)?;
            json!({"folded": folded})
        }
        FoldAsk::Angle(a) => {
            d.fold(a)?;
            json!({"angle": a, "posture": Posture::from_angle(a)})
        }
        FoldAsk::Posture(posture) => {
            d.posture(posture)?;
            let name = str_param(p, "posture").unwrap_or_default();
            json!({"angle": Posture::parse(name).map(Posture::angle), "posture": posture.name()})
        }
        FoldAsk::RearDisplay => {
            let adb = d.adb(android)?;
            let (id, name) = sim_core::fold::rear_display_state(&device_state(&adb, "print-states")?)?;
            // Marked first: a mark with no override costs the next fold one reset.
            if let Some(mark) = &mark {
                let made = mark.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(mark, &name));
                made.map_err(|e| format!("{}: {e}", mark.display()))?;
            }
            device_state(&adb, &format!("state {id}"))?;
            return Ok(json!({"posture": "rear-display", "device_state": name}));
        }
    };
    Ok(match d.fold_state()? {
        Some(s) => json!({
            "angle": s.angle,
            "posture": s.posture.name(),
            "folded": s.folded,
            "width": s.width,
            "height": s.height,
            "postures": s.postures.iter().map(|p| p.name()).collect::<Vec<_>>(),
        }),
        None => asked,
    })
}

/// Runs `cmd device_state <args>`, whose output says when it failed.
fn device_state(adb: &sim_android::apps::Adb, args: &str) -> Result<String, String> {
    said(adb.shell_output(&format!("cmd device_state {args}"), adb.deadlines.query)?, "cmd device_state")
}

/// A shell command's output, or as an error when it failed: these exit 0 either way.
fn said((ok, out): (bool, String), what: &str) -> Result<String, String> {
    match sim_core::shell_error::cause(&out) {
        Some(why) => Err(format!("{what}: {why}")),
        None if !ok => Err(format!("{what} failed: {}", out.trim())),
        None => Ok(out),
    }
}

/// The first console port `boot_many` hands out: `first_port` (default the first of the range:
/// 5554, or `SIMEE_EMU_PORTS`'s), even and in the range.
fn first_port(p: &Value, ports: &std::ops::RangeInclusive<u16>) -> Result<u16, String> {
    match opt_u64(p, "first_port") {
        None => Ok(*ports.start()),
        Some(n) => u16::try_from(n)
            .ok()
            .filter(|n| ports.contains(n))
            .ok_or_else(|| format!("first_port must be a console port from {} to {}", ports.start(), ports.end())),
    }
}

/// How long a boot waits for `sys.boot_completed` (`timeout_s`, default 300 s; 900 s in software
/// mode, `software`), and whether the device plays on the host (`audio`, default false: a farm
/// booting N devices would open N host streams).
pub fn boot_options(p: &Value, software: bool) -> Result<(Duration, bool), String> {
    Ok((boot_wait(p, software), opt_bool(p, "audio")?.unwrap_or(false)))
}

/// `timeout_s`, or [`sim_android::default_boot_timeout`].
fn boot_wait(p: &Value, software: bool) -> Duration {
    opt_u64(p, "timeout_s").map_or_else(|| sim_android::default_boot_timeout(software), Duration::from_secs)
}

/// `boot_many`'s boot timeout and first console port.
pub fn boot_many_options(p: &Value, software: bool) -> Result<(Duration, u16), String> {
    boot_many_options_in(p, &sim_android::emu_ports()?, software)
}

/// [`boot_many_options`] over a given console-port range, not the process's configured one.
pub fn boot_many_options_in(p: &Value, ports: &std::ops::RangeInclusive<u16>, software: bool) -> Result<(Duration, u16), String> {
    Ok((boot_wait(p, software), first_port(p, ports)?))
}

/// `boot`'s and `boot_many`'s balloon (#2719): whether emu starts with one ([`sim_android::BALLOON_FLAG`]:
/// free page reporting from boot, its driver loaded at first stage without root) and what it holds
/// once the device settles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Balloon {
    pub on: bool,
    pub target_mib: Option<u64>,
}

impl Balloon {
    /// emu's flags for it.
    pub fn flags(&self) -> &'static [&'static str] {
        if self.on { &[sim_android::BALLOON_FLAG] } else { &[] }
    }
}

/// `balloon` (default false) and `balloon_mib` (the MiB the balloon holds once the device settles;
/// it implies `balloon`). Off by default: the stock board has no balloon. `balloon: false` with a
/// target is refused, as is a target emu would refuse.
pub fn balloon_options(p: &Value) -> Result<Balloon, String> {
    let on = opt_bool(p, "balloon")?;
    let target_mib = match p.get("balloon_mib") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let mib = v.as_u64().ok_or("balloon_mib must be a whole number of MiB: what the balloon holds once the device settles")?;
            emu_proto::memory::target_pages(mib).map_err(|e| format!("balloon_mib: {e}"))?;
            Some(mib)
        }
    };
    if on == Some(false) && target_mib.is_some() {
        return Err("balloon_mib inflates the balloon: give balloon true, or leave it out".into());
    }
    Ok(Balloon { on: on.unwrap_or(false) || target_mib.is_some(), target_mib })
}

/// Sizes the balloon of the AVD `udid`, just booted with one, to `mib` once its guest settles
/// (`settle`'s default rule): inflating a guest still starting its apps would push them into
/// low-memory kills. The result is `memory`'s report with `target_mib` and `settle_s`, or `error`
/// saying why the target wasn't set (the device stays booted either way).
fn balloon_target(android: &Android, udid: &str, mib: u64) -> Value {
    let sized = || -> Result<Value, String> {
        let d = android.device(udid)?;
        let settled = settle(android, &d, &json!({}))?;
        let mut r = crate::android_controls::memory_json(&d.memory(android, Some(mib))?);
        r["target_mib"] = json!(mib);
        r["settle_s"] = settled["settle_s"].clone();
        Ok(r)
    };
    sized().unwrap_or_else(|e| json!({"target_mib": mib, "error": format!("the balloon's target wasn't set: {e}")}))
}

/// `import`'s `allow_mismatch` (default false: only the exported revision of the system image).
pub fn import_allows_mismatch(p: &Value) -> Result<bool, String> {
    Ok(opt_bool(p, "allow_mismatch")?.unwrap_or(false))
}

/// One device's [`sim_android::BootOutcome`] in `boot_many`'s result: the same shape as an iOS
/// device's (`device`, `boot_s`, or `error`), with the console port and adb serial.
fn outcome_json(o: &sim_android::BootOutcome) -> Value {
    let serial = format!("emulator-{}", o.console_port);
    match &o.result {
        Ok(took) => {
            let mut r = json!({"device": o.avd, "boot_s": (took.as_secs_f64() * 10.0).round() / 10.0, "console_port": o.console_port, "serial": serial});
            if let Some(note) = &o.note {
                r["note"] = json!(note);
            }
            r
        }
        Err(e) => json!({"device": o.avd, "console_port": o.console_port, "error": e}),
    }
}

/// A [`crate::progress::BootHook`] as the Android window's hook: each outcome as its `devices` entry.
/// `blocked[i]` refuses AVD `i`'s launch with why this host can't boot it (#2366), as `boot` does;
/// one already running is only waited on, so never asked. The third are the AVDs.
struct Outcomes<'a>(&'a dyn crate::progress::BootHook, Vec<Option<String>>, &'a [String]);

impl Outcomes<'_> {
    fn not_undone(&self, i: usize) -> Result<(), String> {
        self.2.get(i).map_or(Ok(()), |avd| crate::undo::refuse(sim_core::platform::Platform::Android, avd))
    }
}

impl sim_android::BootHook for Outcomes<'_> {
    fn start(&self, i: usize) -> Result<(), String> {
        self.0.start(i)?;
        // One that hasn't begun has no outcome of its own to be told.
        self.not_undone(i).inspect_err(|e| self.0.finished(i, &json!({"device": self.2[i], "error": e})))
    }

    fn launching(&self, i: usize) -> Result<(), String> {
        if let Some(why) = self.1.get(i).cloned().flatten() {
            return Err(why);
        }
        self.not_undone(i)?;
        self.0.launching(i)
    }

    fn undo(&self, i: usize) -> Option<sim_core::boot_watch::Undo> {
        self.0.undo(i)
    }

    fn finished(&self, i: usize, outcome: &sim_android::BootOutcome) {
        self.0.finished(i, &outcome_json(outcome));
    }
}

/// `boot_many {park_spare}` on Android (#2717): an Android boot returns at `sys.boot_completed`,
/// before the device settles, so each of the last `n` devices that booted is settled here first,
/// all at once (`settle`'s defaults), its entry given `settled` and `settle_s` (or `settle_error`).
/// [`crate::park::park_spares`] then parks those that settled, as on iOS. A device that didn't
/// boot, and one that isn't a spare, are left as they are.
pub fn settle_spares(results: &mut [Value], n: usize, settle: impl Fn(&str) -> Result<Value, String> + Sync) {
    let first = results.len().saturating_sub(n);
    let settle = &settle;
    std::thread::scope(|scope| {
        let waits: Vec<_> = results[first..]
            .iter()
            .map(|r| {
                let udid = r.get("error").is_none().then(|| r["device"].as_str().map(str::to_owned)).flatten()?;
                Some(scope.spawn(move || settle(&udid)))
            })
            .collect();
        for (r, wait) in results[first..].iter_mut().zip(waits) {
            let Some(wait) = wait else { continue };
            match wait.join().unwrap_or_else(|_| Err("its settle wait panicked".into())) {
                Ok(settled) => {
                    r["settled"] = json!(true);
                    r["settle_s"] = settled["settle_s"].clone();
                }
                Err(e) => {
                    r["settled"] = json!(false);
                    r["settle_error"] = json!(e);
                }
            }
        }
    });
}

/// `boot_many {park_spare}`'s work after the boot window: [`settle_spares`], then
/// [`crate::park::park_spares`]; the number parked.
/// Each settle and park is told to the caller as a step (`settling`, `parking`), and a caller that
/// canceled gets no spare parked: a cancel before the settles skips them, one during them ends
/// them and skips the parks, and each spare's entry says
/// so in `park_error`.
pub fn settle_and_park_spares(
    devices: &mut [Value],
    n: usize,
    hook: &dyn crate::progress::BootHook,
    settle: impl Fn(&str) -> Result<Value, String> + Sync,
    mut park: impl FnMut(&str) -> Result<Value, String>,
) -> usize {
    const CANCELED: &str = "not parked: boot_many was canceled";
    let first = devices.len().saturating_sub(n);
    let canceled = |devices: &mut [Value]| {
        for d in devices[first..].iter_mut().filter(|d| d.get("error").is_none()) {
            d["park_error"] = json!(CANCELED);
        }
        0
    };
    if hook.canceled() {
        return canceled(devices);
    }
    let booted = devices[first..].iter().filter(|d| d.get("error").is_none()).count();
    hook.step("settling", format!("settling {booted} spares before parking them"));
    settle_spares(devices, n, |avd| {
        let r = settle(avd);
        let message = match &r {
            Ok(v) => format!("{avd} settled in {:.1} s", v["settle_s"].as_f64().unwrap_or(0.0)),
            Err(e) => format!("{avd} didn't settle: {e}"),
        };
        hook.step("settling", message);
        r
    });
    if hook.canceled() {
        return canceled(devices);
    }
    let settled = devices[first..].iter().filter(|d| d["settled"] == json!(true)).count();
    hook.step("parking", format!("parking {settled} settled spares"));
    crate::park::park_spares(devices, n, |avd| {
        if hook.canceled() {
            return Err(CANCELED.into());
        }
        let r = park(avd);
        hook.step("parking", if r.is_ok() { format!("{avd} parked") } else { format!("{avd} wasn't parked") });
        r
    })
}

/// `boot_many` for AVDs (`udids`, already resolved): [`Android::boot_many_hooked`], at most
/// `concurrency` emulators starting at once, each on its own console port, with `hook` asked and
/// told about each.
pub fn boot_many(s: &mut Session, p: &Value, udids: &[String], hook: &dyn crate::progress::BootHook) -> Result<Value, String> {
    reject_ios_boot_params("boot_many", p)?;
    for key in ["cold", "wipe_data", "gpu", "memory_mb", "cores"] {
        if !matches!(p.get(key), None | Some(Value::Null | Value::Bool(false))) {
            return Err(format!("`boot_many` doesn't take `{key}`: boot each device with `boot` to give it hardware options"));
        }
    }
    if udids.is_empty() {
        return Err("give `devices`: a list of AVD names".into());
    }
    let concurrency = crate::params::concurrency(p)?;
    let project = crate::recommend::project(p)?;
    let (timeout, first) = boot_many_options(p, sim_android::software_mode_with(&project.flags))?;
    let spares = crate::park::park_spare(p, udids.len())?;
    let balloon = balloon_options(p)?;
    let ours = balloon.flags().iter().chain(crate::lower_memory::flags(p)?).map(|f| (*f).to_owned());
    let flags: Vec<String> = ours.chain(project.flags).collect();
    let flags: Vec<&str> = flags.iter().map(String::as_str).collect();
    let start = std::time::Instant::now();
    let blocked = udids
        .iter()
        .map(|u| {
            if !s.checks_guest() {
                return None;
            }
            let d = s.backend().device(u).ok()?;
            d.boot_blocker().map(|why| format!("{} can't boot on this host: {why}", d.info.name))
        })
        .collect();
    let outcomes = s.backend().boot_many_hooked(udids, concurrency, timeout, first, &flags, &Outcomes(hook, blocked, udids))?;
    let mut devices: Vec<Value> = outcomes.iter().map(outcome_json).collect();
    if let Some(mib) = balloon.target_mib {
        // Each booted device settles and takes its target on a thread of its own.
        let android = s.backend().clone();
        let android = &android;
        std::thread::scope(|scope| {
            let sizing: Vec<_> = outcomes
                .iter()
                .enumerate()
                .filter(|(_, o)| o.result.is_ok())
                .map(|(i, o)| (i, scope.spawn(move || balloon_target(android, &o.avd, mib))))
                .collect();
            for (i, h) in sizing {
                devices[i]["balloon"] = h.join().unwrap_or_else(|_| json!({"target_mib": mib, "error": "the balloon's sizing failed"}));
            }
        });
    }
    let failed = outcomes.iter().filter(|o| o.result.is_err()).count();
    let mut parked = None;
    if spares > 0 {
        let android = s.backend().clone();
        parked = Some(settle_and_park_spares(
            &mut devices,
            spares,
            hook,
            |avd| settle_unless(&android, &android.device(avd)?, &json!({}), &|| hook.canceled()),
            // Settled just now, so park's own settle check is skipped (it would wait for quiet again).
            |avd| crate::android_park::park(&android, &android.device(avd)?, &json!({}), |_| Ok(json!({}))),
        ));
    }
    let unsettled = devices.iter().filter(|d| d["settled"] == json!(false)).count();
    let mut r = json!({"concurrency": concurrency, "all_s": (start.elapsed().as_secs_f64() * 10.0).round() / 10.0, "failed": failed,
        "unsettled": unsettled});
    if let Some(file) = project.pinned_in {
        r["project_file"] = json!(file);
    }
    if let Some(parked) = parked {
        r["parked"] = json!(parked);
    }
    r["devices"] = Value::Array(devices);
    Ok(r)
}

/// `import`: the bundle at `from` as a new AVD `name`, its system image found by content (with
/// `allow_mismatch`, another revision of it). The result says that the import keeps the exported
/// device's guest identity, which `config.ini` keys it dropped, and any revision mismatch.
pub fn import(s: &mut Session, p: &Value) -> Result<Value, String> {
    let (from, name) = (need_str(p, "from")?, need_str(p, "name")?);
    let allow_mismatch = import_allows_mismatch(p)?;
    let (info, im) = s.backend().import_avd(std::path::Path::new(from), name, allow_mismatch)?;
    Ok(json!({
        "device": info,
        "system_image": im.sysdir,
        "mismatch": im.mismatch,
        "dropped": im.dropped,
        "extracted": im.extracted,
        "exported_as": im.manifest.device.name,
        "guest_identity": im.manifest.guest_identity,
        "note": sim_android::bundle::DUPLICATED_IDENTITY,
        "resume": im.manifest.resume,
        "relink_hints": im.manifest.links,
    }))
}

/// `contrast_check` on an AVD: its screen and its density; the appearance isn't switchable yet.
struct ContrastTarget<'a>(&'a sim_android::Device);

impl crate::contrast::Target for ContrastTarget<'_> {
    fn capture(&mut self) -> Result<sim_core::frame::Frame, String> {
        self.0.screenshot()
    }

    fn scale(&mut self) -> Option<f64> {
        Some(self.0.profile().ok()?.density.scale())
    }

    fn set_appearance(&mut self, _: crate::contrast::Mode) -> Result<(), String> {
        Err("appearance switching isn't available on Android devices yet".into())
    }
}

/// `a11y_tree` and `a11y_element` on an AVD, by the `backend` asked for. `native`: one read through
/// simee's UI server (#2114), started for it and stopped after it when `observe` or `watch` doesn't
/// have it running. `stock`: `uiautomator dump` over adb (#671), a running server stopped for it and
/// started again. `auto`: native, or a dump when the server can't be started or read.
struct A11yTarget<'a> {
    android: &'a sim_android::Android,
    d: &'a sim_android::Device,
    udid: &'a str,
    reader: Requested,
    /// Why `auto` dumped.
    fell_back: &'a FellBack,
}

pub type FellBack = std::cell::RefCell<Option<String>>;

impl A11yTarget<'_> {
    /// The screen; `layers` also asks a dump for what covers what.
    fn screen(&self, layers: bool) -> Result<sim_android::a11y::Screen, String> {
        let adb = self.d.adb(self.android)?;
        let sdk = self.android.env.sdk_root.clone();
        match self.reader {
            Requested::Auto => {
                let (screen, why) = crate::observe::android_screen_auto(self.udid, &adb, sdk.as_deref(), layers)?;
                self.fell_back.replace(why);
                Ok(screen)
            }
            Requested::Native => crate::observe::android_screen_once(self.udid, &adb, sdk.as_deref()),
            Requested::Stock if layers => crate::observe::android_screen_stock(self.udid, &adb, sdk, || adb.dump_layers()),
            Requested::Stock => crate::observe::android_screen_stock(self.udid, &adb, sdk, || adb.a11y_tree())
                .map(|tree| (tree, sim_android::a11y::SOURCE_DUMP, None)),
        }
    }
}

/// Runs an accessibility method by its `backend`. `auto` falls back inside the read, not here: only
/// a server that couldn't be started or read is dumped around, never a request both paths refuse
/// (an `app` with no window), for which the stock path would stop a running server for nothing.
pub fn a11y_by(method: &str, p: &Value, read: impl Fn(Requested, &FellBack) -> Result<Value, String>) -> Result<Value, String> {
    use sim_core::backend::{Path, Report};
    let fell_back = FellBack::default();
    if Requested::parse(str_param(p, "backend"))? == Requested::Auto {
        let answer = read(Requested::Auto, &fell_back)?;
        let fallback_reason = fell_back.take();
        let used = if fallback_reason.is_some() { Path::Stock } else { Path::Native };
        return Ok(Report { used, fallback_reason }.stamp(answer));
    }
    crate::backend::run(
        method,
        sim_core::platform::Platform::Android,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| Ok(()), |_: &mut (), ()| read(Requested::Native, &fell_back)),
        (|_: &mut ()| Ok(()), |_: &mut (), ()| read(Requested::Stock, &fell_back)),
    )
}

impl crate::a11y::Target for A11yTarget<'_> {
    fn read(&mut self, app: Option<&str>) -> Result<crate::a11y::Reading, String> {
        let (mut tree, source, _) = self.screen(false)?;
        crate::a11y::select_app(&mut tree, app)?;
        Ok(crate::a11y::Reading { tree, source, scale: None, covered: None })
    }
}

/// `a11y_audit` on an AVD: `a11y_tree`'s reader and `contrast_check`'s screenshot, at the density's dp.
struct AuditTarget<'a>(A11yTarget<'a>);

impl crate::a11y_audit::Target for AuditTarget<'_> {
    fn read(&mut self, app: Option<&str>) -> Result<crate::a11y::Reading, String> {
        let (mut tree, source, layers) = self.0.screen(true)?;
        // Before an app's windows are picked: what covers them is another's.
        let covered = layers.map(|layers| sim_core::a11y_contrast::covered(&tree, &layers));
        crate::a11y::select_app(&mut tree, app)?;
        Ok(crate::a11y::Reading { tree, source, scale: None, covered })
    }

    fn capture(&mut self) -> Result<sim_core::frame::Frame, String> {
        // The stock emulator's console has no PNG screenshot; `screencap` is its path (#4868).
        self.0.d.screenshot().or_else(|native| {
            let adb = self.0.d.adb(self.0.android).map_err(|_| native.clone())?;
            let (_, _, png) = adb.screencap_png(None).map_err(|stock| format!("{native}; screencap: {stock}"))?;
            sim_core::frame::decode_png(&png)
        })
    }

    fn scale(&mut self) -> Option<f64> {
        crate::contrast::Target::scale(&mut ContrastTarget(self.0.d))
    }
}

/// The guest's processes as a settle wait reads them: each one's CPU (all of it counts as
/// foreground: Android has no QoS split a probe can read, and a guest's background work still
/// costs the host its vCPU time), with "SpringBoard running" read as the framework up:
/// `sys.boot_completed` and `system_server` running.
pub fn settle_tree(sample: &sim_android::settle::CpuSample) -> crate::settle::Tree {
    crate::settle::Tree {
        cpu: sample.procs.iter().map(|p| (p.pid, crate::settle::Cpu { total_s: p.cpu_s, background_s: 0.0 })).collect(),
        names: sample.procs.iter().map(|p| (p.pid, p.name.clone())).collect(),
        springboard: sample.boot_completed && sample.running("system_server"),
    }
}

/// `settle` on a running AVD: iOS's rule, parameters and result, over the guest's own process
/// table (one adb probe a second, timed on the guest's clock), so it measures the device and not
/// the emulator around it. A guest that settled with an "Application Not Responding" dialog in
/// front fails, naming the process (`sim_android::settle::not_ready`).
fn settle(android: &Android, d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    settle_unless(android, d, p, &|| false)
}

/// [`settle`] on a thread that doesn't hear its call's cancel itself: `canceled` ends the wait before its
/// next sample.
fn settle_unless(android: &Android, d: &sim_android::Device, p: &Value, canceled: &dyn Fn() -> bool) -> Result<Value, String> {
    reject_ios_ready("settle", p)?;
    crate::settle::options(p)?;
    if d.running.is_none() {
        return Err(format!("{} isn't booted", d.info.name));
    }
    let adb = d.adb(android)?;
    // Asked of this guest, not the host: the default CPU threshold is higher where the guest's CPU
    // is emulated (an emulated CPU runs the same idle work for a larger share of a core), and a
    // wait that times out names the busiest process it saw (#4389).
    let (rule, timeout) = crate::settle::options_for(p, adb.software_guest())?;
    let traced = crate::params::opt_bool(p, "settle_trace")?.unwrap_or(false);
    let mut clock = crate::settle::Host { start: std::time::Instant::now(), every: android.settle_every.unwrap_or(Duration::from_secs(1)) };
    let sample = || {
        let s = adb.cpu_sample().ok()?;
        Some((s.uptime_s, settle_tree(&s)))
    };
    let settler = crate::settle::settler(rule, false, traced);
    let gate = || if canceled() { crate::settle::Gate::Abandoned } else { crate::settle::Gate::Open };
    let settled = crate::settle::wait(settler, timeout, sample, &mut clock, gate);
    let Some(at) = settled.at else { return Err(settled.error(rule, timeout)) };
    let settler = settled.settler;
    let settle_s = crate::settle::round(at);
    // Quiet isn't ready while an ANR dialog has the focus: it takes the input (#2323). A focus
    // that can't be read doesn't hold the answer up.
    if let Ok(Some(process)) = adb.not_responding() {
        return Err(sim_android::settle::not_ready(&process, settle_s));
    }
    let mut result = json!({"settle_s": settle_s});
    crate::settle::put_load(&mut result, &settler);
    if traced {
        crate::settle::put_trace(&mut result, &settler, rule, 0.0);
    }
    Ok(result)
}

/// `profile` on a running AVD: the named set of packages off for user 0 (or with `undo`, on), in
/// iOS's result shape (`not_loaded`: packages this image doesn't have).
fn profile(android: &Android, d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    if p.get("name").is_none_or(Value::is_null) {
        return Err("`profile` lists the applied ones on iOS alone: name the one to turn off, or to undo (slim)".into());
    }
    let profile = sim_android::profile::profile(need_str(p, "name")?)?;
    let undo = opt_bool(p, "undo")?.unwrap_or(false);
    if d.running.is_none() {
        return Err(format!("{} isn't booted", d.info.name));
    }
    // The agent only shortens the wait for the package state's write (#4440).
    let write_now = |adb: &sim_android::apps::Adb| {
        sim_android::settings_agent::available(android)?;
        let dex = || sim_android::settings_agent::local_dex(android);
        adb.agent_request(&dex, &sim_android::profile::flush_request(), Duration::from_secs(10)).map(drop)
    };
    let a = d.adb(android)?.apply_profile(profile, undo, write_now)?;
    let key = if undo { "enabled" } else { "disabled" };
    let mut r = json!({(key): a.changed, "failed": a.failed, "name": profile.name});
    if !undo {
        r["not_loaded"] = json!(a.not_loaded);
        r["already"] = json!(a.already);
    }
    // Only a flush that isn't verified shows: `deadline` (the guest never rewrote its package
    // state: a stop now may lose it) or `blind` (no root shell to check; waited and synced).
    if let Some(unverified) = a.flush.unverified() {
        r["persist"] = json!(unverified);
    }
    Ok(r)
}

/// `screenshot`'s check, the same for both paths: the shape is valid and `path`'s directory exists.
pub fn screenshot_check(p: &Value) -> Result<(), String> {
    shot_shape(p)?;
    str_param(p, "path").map_or(Ok(()), shot_path_ready)
}

/// `screenshot`'s native path: the emulator's own PNG, passed through: with `path` it writes the
/// file itself. A scaled or JPEG one (#200) simee's emu encodes too (#5152). Where it can't, or when
/// another method wants the pixels ([`crate::params::shot_frame`]), it starts from the screen's
/// pixels, with no PNG on the way (#5153).
fn screenshot_native(d: &sim_android::Device, p: &Value) -> Result<Value, String> {
    let shape = shot_shape(p)?;
    match str_param(p, "path") {
        Some(path) if shape.is_default() => {
            d.screenshot_png_to(std::path::Path::new(path)).map(|(w, h)| json!({"path": path, "width": w, "height": h}))
        }
        _ if shape.is_default() && !crate::params::frame_wanted(p) => {
            d.screenshot_png().and_then(|(w, h, png)| shaped_png_result(w, h, png, p))
        }
        _ => {
            if !crate::params::frame_wanted(p)
                && let Some(shot) = d.screenshot_encoded(&shape)
            {
                return image_result(shot.screen.0, shot.screen.1, shot.image, shape.format, shot.bytes, p);
            }
            let shot = d.screenshot_for(&shape)?;
            crate::params::captured_at(sim_hostclock::mono_ns(), shaped_screen_result(&shot.frame, shot.screen, &shot.shape, p))
        }
    }
}

/// `screenshot`'s stock check (#2428): the device's adb, which must be the binary (the stock
/// tool, not simee's own client). No adb on the host is a path that can't run.
fn screenshot_stock_check(d: &sim_android::Device, android: &Android, p: &Value) -> Result<sim_android::apps::Adb, String> {
    screenshot_check(p)?;
    let adb = d.adb(android)?;
    adb.binary()?;
    Ok(adb)
}

/// `screenshot`'s stock path (#2428): `adb exec-out screencap -p` (of the default display: the
/// active one is all this path reaches), shaped and written as the native path's PNG is.
fn screenshot_stock(adb: &sim_android::apps::Adb, p: &Value) -> Result<Value, String> {
    // `None`: the default display. Dispatch never passes a display id here (`-d <id>` is reached
    // only by tests); wiring `display` through would make a folded foldable's fallback match native.
    let (w, h, png) = adb.screencap_png(None)?;
    crate::params::captured_at(sim_hostclock::mono_ns(), shaped_png_result(w, h, png, p))
}

/// `key {android_keycode}`'s native check (#2437): simee's emu runs the device and every key
/// has a scan code on its keyboard.
fn key_native_check(d: &sim_android::Device, p: &Value) -> Result<(crate::params::AndroidKey, Vec<u16>), String> {
    let key = crate::params::android_key(p)?.ok_or("missing `android_keycode`")?;
    d.check_console_keys()?;
    let scans = sim_core::keys::scancodes(&key.keys)?;
    Ok((key, scans))
}

/// `key`'s native path: the scan codes pressed together over the console, held as asked.
fn key_native(d: &sim_android::Device, key: &crate::params::AndroidKey, scans: &[u16]) -> Result<Value, String> {
    d.press_scancodes(scans, key.hold.unwrap_or(sim_core::keys::PRESS_HOLD))?;
    Ok(key.answer())
}

/// `key`'s stock check: the request reads and the device has adb.
fn key_stock_check(
    d: &sim_android::Device,
    android: &Android,
    p: &Value,
) -> Result<(sim_android::apps::Adb, crate::params::AndroidKey), String> {
    let key = crate::params::android_key(p)?.ok_or("missing `android_keycode`")?;
    let adb = d.adb(android)?;
    Ok((adb, key))
}

/// `key`'s stock path: `adb shell input keyevent|keycombination`.
fn key_stock(adb: &sim_android::apps::Adb, key: &crate::params::AndroidKey) -> Result<Value, String> {
    adb.input_keys(&key.stock_command(), key.hold.unwrap_or_default())?;
    Ok(key.answer())
}

/// One stock `input` run: its command and how long it blocks (a swipe lasts its duration).
struct InputRun {
    adb: sim_android::apps::Adb,
    command: String,
    lasting: Duration,
}

/// What `tap` reads from its parameters, for both paths: the touch samples and the stock command.
/// [`refuse_early`] reads it too, so a bad tap is refused alike before and after a device unparks.
pub fn tap_request(p: &Value) -> Result<(Vec<sim_core::gesture::Sample>, (String, Duration)), String> {
    Ok((tap_samples(p, TAP_HOLD)?, tap_stock_command(p)?))
}

/// Refuses a tap no rotation of the screen has a place for (#4868), as iOS refuses one off the
/// screen. The longer side bounds both coordinates: asking the guest its rotation costs every tap a
/// round trip. A device whose size isn't known is left to refuse it.
fn tap_on_screen(d: &sim_android::Device, samples: &[sim_core::gesture::Sample]) -> Result<(), String> {
    let Ok((w, h)) = d.screen_size() else { return Ok(()) };
    let side = f64::from(w.max(h));
    samples.iter().try_for_each(|s| sim_core::input_check::point_on_screen(s.point.x, s.point.y, side, side))
}

/// What `type` reads from its parameters, checked before anything reaches the device.
struct TypeRequest<'a> {
    text: &'a str,
    mode: TypeMode,
    restore: bool,
    settle: Duration,
    /// Through CtrlProxy's input method instead (`mode: ime`).
    ime: Option<ImeTyping<'a>>,
}

/// CtrlProxy's input method on one device: `ime`'s calls over adb, and its connection.
struct ProxyKeyboard<'a> {
    android: &'a Android,
    d: &'a sim_android::Device,
}

impl ProxyKeyboard<'_> {
    /// Where the keyboard to put back is noted: beside the AVD, or by serial for a physical device.
    fn notes(&self) -> Option<std::path::PathBuf> {
        self.d.state_dir().or_else(|| {
            let serial: String = self.d.info.udid.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
            Some(crate::state_dir()?.join("ime").join(serial))
        })
    }
}

impl crate::ime_typing::Keyboard for ProxyKeyboard<'_> {
    fn ime(&mut self, p: Value) -> Result<Value, String> {
        crate::android_ime::run_ime(&self.d.adb(self.android)?, &sim_core::device_ime::ImeRequest::parse(&p)?)
    }
    fn ask(&mut self, r: sim_core::ctrlproxy::Request) -> Result<serde_json::Map<String, Value>, String> {
        crate::prototype::ask(self.android, self.d, r)
    }
    fn before(&mut self) -> Option<crate::ime_typing::Before> {
        crate::ime_typing::Before::read(&self.notes()?)
    }
    fn remember(&mut self, before: Option<&crate::ime_typing::Before>) -> Result<(), String> {
        let dir = self.notes().ok_or("there is no state directory to keep it in")?;
        crate::ime_typing::Before::write(&dir, before).map_err(|e| e.to_string())
    }
    fn wait(&mut self, time: Duration) {
        sleep(time);
    }
}

/// `type`'s request. Text that can't be entered is refused here, before the clear: it must not
/// leave the field emptied.
fn type_request(p: &Value) -> Result<TypeRequest<'_>, String> {
    crate::backend::refuse_on_bypass("type", p, "on Android")?;
    let settle = opt_u64(p, "clipboard_settle_ms").map_or(sim_android::PASTE_SETTLE, Duration::from_millis);
    let restore = opt_bool(p, "restore_clipboard")?.unwrap_or(false);
    let text = need_str(p, "text")?;
    sim_core::paste::check_length(text)?;
    let ime = ImeTyping::parse(p, text)?;
    if ime.is_some() && restore {
        return Err("`restore_clipboard` goes with the modes that paste: an input method leaves the clipboard alone".into());
    }
    let mode = match ime {
        Some(_) => TypeMode::Auto,
        None => str_param(p, "mode").map_or(Ok(TypeMode::Auto), TypeMode::parse)?,
    };
    mode.check(text)?;
    Ok(TypeRequest { text, mode, restore, settle, ime })
}

/// `key` by HID `usage` (no `android_keycode`): the usage, after the refusals of a call that gave
/// anything else.
fn usage_key_request(p: &Value) -> Result<u32, String> {
    crate::backend::refuse_on_bypass("key", p, "by HID usage")?;
    if p.get("hold_ms").is_some_and(|v| !v.is_null()) {
        return Err("`hold_ms` holds an `android_keycode` press; a `usage` key is pressed and released at once".into());
    }
    let usage = opt_u64(p, "usage")
        .ok_or("missing parameter `usage` (a HID usage) or `android_keycode` (`simee key <device> <key>` takes a name or `--keycode`)")?;
    Ok(usage as u32)
}

/// `select`'s extent and count.
fn select_request(p: &Value) -> Result<(Extent, u32), String> {
    crate::backend::refuse_on_bypass("select", p, "on Android")?;
    let extent = Extent::parse(str_param(p, "extent").unwrap_or("all"))?;
    let count = textedit::select_count(opt_u64(p, "count"))?;
    Ok((extent, count))
}

/// What `rotary` turns by, or a car controller's press.
fn rotary_request(p: &Value) -> Result<(Option<i32>, Option<&str>), String> {
    match (str_param(p, "press"), p.get("ticks").is_some_and(|v| !v.is_null())) {
        (Some(_), true) => Err("`rotary` takes `ticks` or `press`, not both".into()),
        (Some(press), false) => sim_core::car_rotary::press(press).map(|_| (None, Some(press))),
        (None, _) => rotary_ticks(p).map(|t| (Some(t), None)),
    }
}

/// `rotary`: a watch's crown through the emulator, a car's controller through its car service (#4785).
fn rotary(android: &sim_android::Android, d: &sim_android::Device, p: &Value) -> Result<(), String> {
    let (ticks, press) = rotary_request(p)?;
    if d.info.kind().is_some_and(|k| k.form_factor == sim_core::form_factor::FormFactor::Auto) {
        let line = match press {
            Some(name) => sim_core::car_rotary::press(name)?.to_owned(),
            None => sim_core::car_rotary::turn(ticks.unwrap_or_default())?,
        };
        let adb = d.adb(android)?;
        return said(adb.shell_output(&line, adb.deadlines.query)?, "the car's rotary input").map(drop);
    }
    match ticks {
        Some(ticks) => d.rotary(ticks),
        None => Err(format!("`press` is an Android Automotive device's rotary controller; {} isn't one", d.info.name)),
    }
}

/// `rotary`'s ticks.
fn rotary_ticks(p: &Value) -> Result<i32, String> {
    let ticks = p.get("ticks").and_then(Value::as_i64).ok_or("missing number parameter `ticks`")?;
    i32::try_from(ticks).map_err(|e| e.to_string())
}

/// `stylus`'s samples and their duration, and with `tilt` the guest agent's request that plays them
/// instead: the emulated pen has no tilt to report (#4785).
fn stylus_request(p: &Value, step: Duration) -> Result<(Vec<sim_core::stylus::PenSample>, Duration, Option<Value>), String> {
    let (samples, duration) = crate::params::stylus_samples(p)?;
    let tilted = match p.get("tilt") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let tilt = v.as_f64().ok_or("`tilt` must be a number of radians")?;
            let samples = sim_core::stylus::finer(&samples, duration, step);
            Some(sim_core::motion_inject::tilted_pen(&samples, tilt, duration)?)
        }
    };
    Ok((samples, duration, tilted))
}

/// What `touchpad` does: a swipe between two points over a duration, or a phase at one.
enum Touchpad<'a> {
    Swipe { from: (u32, u32), to: (u32, u32), duration: Duration },
    Phase { at: (u32, u32), phase: &'a str },
}

fn touchpad_request(p: &Value) -> Result<Touchpad<'_>, String> {
    let coord = |k: &str| -> Result<Option<u32>, String> {
        p.get(k).map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or(format!("`{k}` must be a whole number"))).transpose()
    };
    let at = |k: &str| coord(k)?.ok_or(format!("missing number parameter `{k}`"));
    let (x, y) = (at("x")?, at("y")?);
    match (coord("to_x")?, coord("to_y")?) {
        (Some(tx), Some(ty)) => {
            let ms = p.get("duration_ms").and_then(Value::as_u64).unwrap_or(300);
            Ok(Touchpad::Swipe { from: (x, y), to: (tx, ty), duration: Duration::from_millis(ms) })
        }
        (None, None) => {
            let phase = str_param(p, "phase").unwrap_or("tap");
            if !["down", "move", "up", "tap"].contains(&phase) {
                return Err(format!("unknown phase `{phase}` (down, move, up, tap)"));
            }
            Ok(Touchpad::Phase { at: (x, y), phase })
        }
        _ => Err("a swipe needs both `to_x` and `to_y`".into()),
    }
}

/// `tap`'s command: a plain tap, or a held one when `hold_ms` is given.
fn tap_stock_command(p: &Value) -> Result<(String, Duration), String> {
    let hold = opt_u64(p, "hold_ms").map(Duration::from_millis);
    Ok((sim_core::input::tap_command(need_f64(p, "x")?, need_f64(p, "y")?, hold)?, hold.unwrap_or_default()))
}

/// `swipe`'s command. `settle` (a pause at the end that keeps a fling from starting) needs the
/// display socket's own pacing, which `input swipe` has no way to ask for.
pub fn swipe_stock_command(p: &Value) -> Result<(String, Duration), String> {
    if opt_bool(p, "settle")?.unwrap_or(false) {
        return Err("`settle` needs the native path: `adb shell input swipe` can't hold the finger at the end".into());
    }
    let duration = Duration::from_millis(opt_u64(p, "duration_ms").unwrap_or(300));
    if crate::params::swipe_return(p, duration)?.is_some() {
        return Err("`return` needs the native path: `adb shell input swipe` lifts the finger at the end".into());
    }
    let command =
        sim_core::input::swipe_command((need_f64(p, "x1")?, need_f64(p, "y1")?), (need_f64(p, "x2")?, need_f64(p, "y2")?), duration)?;
    Ok((command, duration))
}

/// `button`'s command: `hold_ms` only when the caller gave one (native's default is its own).
fn button_stock_command(p: &Value) -> Result<(String, Duration), String> {
    let (b, _) = button(p, BUTTON_HOLD)?;
    let hold = opt_u64(p, "hold_ms").map(Duration::from_millis);
    Ok((sim_core::input::button_command(b, hold)?, hold.unwrap_or_default()))
}

/// The stock check of `tap`, `swipe` and `button`: the request reads and the device has adb.
fn input_stock_check(
    d: &sim_android::Device,
    android: &Android,
    touch: bool,
    command: Result<(String, Duration), String>,
) -> Result<InputRun, String> {
    let (command, lasting) = command?;
    if touch {
        d.check_touch_screen()?;
    }
    Ok(InputRun { adb: d.adb(android)?, command, lasting })
}

fn input_stock(run: &InputRun) -> Result<Value, String> {
    run.adb.input(&run.command, run.lasting).map(|()| json!({}))
}

/// Whether the device `p` names shows a `status_bar` override, for the mutation journal (#2462).
pub fn demo_mode(s: &mut crate::session::Session, p: &Value) -> Result<bool, String> {
    let android = s.android.backend();
    android.device(crate::params::need_str(p, "device")?)?.adb(android)?.demo_mode()
}

/// Dispatches one device method for the AVD named `udid`.
pub fn call(s: &mut Session, method: &str, p: &Value, udid: &str) -> Result<Value, String> {
    let p = crate::params::package_alias(p)?;
    dispatch(s, method, &p, udid).map_err(|e| crate::params::bundle_id_hint(e, &p))
}

/// Why Android has no `display` of an iPhone Duo's.
fn duo_screen_refusal(screen: sim_core::duo::Screen) -> String {
    format!("display={} is an iPhone Duo's screen; an Android foldable shows the screen `fold` sets", screen.as_str())
}

/// `button`'s request as its path reads it: stock's command is built from the button and may
/// refuse what native presses, so only `backend: stock` reads it.
fn button_early(p: &Value) -> Result<(), String> {
    if str_param(p, "backend") == Some("stock") { button_stock_command(p).map(drop) } else { button(p, BUTTON_HOLD).map(drop) }
}

/// A method with no native path (`wear`, `window_mode`) reads its parameters in its stock path,
/// which a call for `backend: native` never reaches: that one is answered after the unpark.
fn unless_native(p: &Value, check: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    if str_param(p, "backend") == Some("native") { Ok(()) } else { check() }
}

/// A method's refusals by parameters alone: the functions its handler reads, run on their own.
pub type Early = fn(&Value) -> Result<(), String>;

/// The Android methods that refuse a call for its parameters before they reach the device, each
/// as its handler reads them ([`refuse_early`]).
pub const EARLY: &[(&str, Early)] = &[
    ("fold_stress", |p| crate::fold_stress::Request::parse(p).map(drop)),
    ("trace_start", |p| crate::trace::options("trace_start", sim_core::platform::Platform::Android, p).map(drop)),
    ("trace", |p| crate::trace::options("trace", sim_core::platform::Platform::Android, p).map(drop)),
    ("tap", |p| tap_request(p).map(drop)),
    ("manufacturer_profile", crate::manufacturer_profile::early),
    ("swipe", |p| swipe_samples(p).map(drop)),
    ("scroll", |p| scroll_params(p).map(drop)),
    ("pinch", |p| crate::params::pinch_request(p).map(drop)),
    ("multi_touch", |p| crate::params::multi_touch_request(p).map(drop)),
    ("drag_path", |p| crate::params::drag_path_request(p).map(drop)),
    ("drag_and_drop", |p| crate::params::drag_and_drop_request(p).map(drop)),
    ("touch", |p| touch_sample(p).map(drop)),
    ("keystore", |p| crate::android_keystore::parse(p).map(drop)),
    // `clear` is read after the device's own check (`d.check_type`), so only this reads it early.
    ("type", |p| type_request(p).and_then(|_| opt_bool(p, "clear")).map(drop)),
    ("key", |p| match crate::params::android_key(p)? {
        None => usage_key_request(p).map(drop),
        Some(_) => Ok(()),
    }),
    ("select", |p| select_request(p).map(drop)),
    ("rotary", |p| rotary_request(p).map(drop)),
    ("touchpad", |p| touchpad_request(p).map(drop)),
    ("stylus", |p| stylus_request(p, crate::params::SWIPE_STEP).map(drop)),
    ("pointer", |p| crate::android_motion::hover_request(p).map(drop)),
    ("uninstall", |p| {
        package_user(p)?;
        opt_bool(p, "keep_data")?;
        sim_core::android_install::signers(p).map(drop)
    }),
    ("terminate", |p| package_user(p).map(drop)),
    ("apk_check", |p| crate::apk_check::files(p).map(drop)),
    ("launch", |p| launch_request(p).map(drop)),
    ("open_url", |p| url_param(p).map(drop)),
    ("startup_time", |p| startup_request(p).map(drop)),
    ("kill", |p| kill_request(p).map(drop)),
    // `root` is read after the device's adb is had, so only this reads it early.
    ("exec", |p| exec_request(p).and_then(|_| opt_bool(p, "root")).map(drop)),
    ("console", |p| console_commands(p).map(drop)),
    ("location", |p| crate::refuse_early::location_request(p).map(drop)),
    ("audio_volume", |p| crate::params::volume_level(p).and_then(|_| volume_stream(p)).map(drop)),
    ("media_session", |p| crate::android_media_session::parse(p).map(drop)),
    ("audio_mute", |p| crate::params::need_bool(p, "on").map(drop)),
    ("settings", |p| crate::android_settings_provider::parse(p).map(drop)),
    ("system", |p| sim_core::device_system::SystemRequest::parse(p).map(drop)),
    ("clock", |p| sim_core::device_system::ClockRequest::parse(p).map(drop)),
    ("ime", |p| sim_core::device_ime::ImeRequest::parse(p).map(drop)),
    ("content", |p| sim_core::content_provider::Request::parse(p).map(drop)),
    ("seed", crate::content_seed::early),
    ("device_resources", crate::android_resources::early),
    ("intent", |p| sim_core::intent::Intent::parse(p).map(drop)),
    ("app_links", |p| sim_core::app_links::Call::parse(p).map(drop)),
    ("getprop", |p| crate::android_users::keys(p).map(drop)),
    ("integrity", |p| sim_core::integrity::Request::parse(p).map(drop)),
    ("setprop", |p| crate::android_users::assignment(p).map(drop)),
    ("button", button_early),
    ("focus_navigate", |p| crate::focus_navigate::early(sim_core::platform::Platform::Android, p)),
    ("screen_reader_nav", |p| crate::screen_reader_nav::early(sim_core::platform::Platform::Android, p)),
    ("device_snapshot", |p| crate::device_snapshot::params(p).map(drop)),
    ("clone", |p| crate::refuse_early::clone_name(p).map(drop)),
    ("fold", |p| fold_request(p).map(drop)),
    // With a head unit the DHU's console reads `property` and `value` only; the area is read after.
    ("vehicle", |p| crate::params::vehicle_value(p).map(drop)),
    ("wear", |p| unless_native(p, || crate::wear::request(p).map(drop))),
    ("ble_peripheral", |p| crate::ble_peripheral::request(p).map(drop)),
    ("window_mode", |p| unless_native(p, || crate::tasks::request(p).map(drop))),
    ("crash_reports", crate::android_crash::crash_reports_request),
    ("failures_watch", crate::android_crash::failures_watch_request),
    ("logs_watch", |p| crate::android_logs::watch_request(p).map(drop)),
    ("stand_ins", |p| crate::android_stand_ins::app(p).map(drop)),
    ("notification_post", |p| crate::android_app_ops::post_request(p).map(drop)),
    ("push_readiness", |p| crate::android_push_readiness::request(p).map(drop)),
    ("notifications_watch", |p| crate::android_app_ops::watch_request(p).map(drop)),
    ("port_reverse", |p| crate::android_net::reverse_request(p).map(drop)),
    ("cert_install", |p| crate::certs::android_request("cert_install", p).map(drop)),
    ("cert_remove", |p| crate::certs::android_request("cert_remove", p).map(drop)),
    ("db_list", |p| crate::db::android_early("db_list", p)),
    ("db_tables", |p| crate::db::android_early("db_tables", p)),
    ("db_query", |p| crate::db::android_early("db_query", p)),
    ("db_exec", |p| crate::db::android_early("db_exec", p)),
    ("ls", |p| crate::android_files::early("ls", p)),
    ("read", |p| crate::android_files::early("read", p)),
    ("write", |p| crate::android_files::early("write", p)),
    ("rm", |p| crate::android_files::early("rm", p)),
    ("du", |p| crate::android_files::early("du", p)),
    ("clear_container", |p| crate::android_files::early("clear_container", p)),
];

/// What an Android call is refused for by its parameters alone, read before a parked device is
/// unparked for it (#4541): the functions `call` reaches, with the same errors. A refusal that
/// needs the running device (a point off the screen, a feature the image lacks, an element that
/// isn't there) isn't made here, nor is one of a method [`EARLY`] doesn't list.
pub fn refuse_early(method: &str, p: &Value) -> Result<(), String> {
    // Only a method `EARLY` lists reaches `call` below with these header checks: `observe`'s
    // `display: all` and `sdk_events`' two names for the app are valid elsewhere.
    let Some((_, check)) = EARLY.iter().find(|(m, _)| *m == method) else { return Ok(()) };
    let p = crate::params::package_alias(p)?;
    let p = p.as_ref();
    let checked = || -> Result<(), String> {
        if let Some(name) = crate::android_displays::named(p) {
            return crate::android_displays::takes(method, name).and_then(|()| check(p));
        }
        match crate::params::display(p)? {
            sim_core::duo::Display::Active => {}
            // The head unit's screen answers four methods and decides the rest after the device.
            sim_core::duo::Display::CarPlay => return Ok(()),
            sim_core::duo::Display::External => return Err(EXTERNAL_IS_IOS.into()),
            sim_core::duo::Display::Builtin(s) => return Err(duo_screen_refusal(s)),
        }
        check(p)
    };
    checked().map_err(|e| crate::params::bundle_id_hint(e, p))
}

/// `display: external` is the iOS simulators' one (#6423).
const EXTERNAL_IS_IOS: &str =
    "display=external is an iPhone's or iPad's; on Android name an added screen by its key (`displays` lists them)";

fn dispatch(s: &mut Session, method: &str, p: &Value, udid: &str) -> Result<Value, String> {
    let android = s.backend().clone();
    let d = android.device(udid)?;
    let running = d.running.clone();
    on_device(s, method, p, udid, android, d).map_err(|e| match running {
        // The emulator that ran when the call began has exited, and not because the call asked.
        Some(r) if !matches!(method, "shutdown" | "delete" | "erase") && !r.alive() => sim_core::error_detail::lost(&r.serial(), method, e),
        _ => e,
    })
}

fn on_device(s: &mut Session, method: &str, p: &Value, udid: &str, android: Android, d: sim_android::Device) -> Result<Value, String> {
    if let Some(name) = crate::android_displays::named(p) {
        return crate::android_displays::call(&android, &d, method, p, name);
    }
    match crate::params::display(p)? {
        sim_core::duo::Display::Active => {}
        // `car` and `carplay` are one name: on an Android phone, the Android Auto head unit's screen.
        sim_core::duo::Display::CarPlay => {
            // The head unit's screen has one path: a caller who named one is told, not answered by it.
            crate::backend::refuse_on_bypass(method, p, "on display car (the head unit)")?;
            return crate::android_car::display(&d, method, p);
        }
        sim_core::duo::Display::External => return Err(EXTERNAL_IS_IOS.into()),
        sim_core::duo::Display::Builtin(s) => return Err(duo_screen_refusal(s)),
    }
    let null = |r: Result<(), String>| r.map(|()| Value::Null);
    match method {
        "delete" => {
            let out = null(android.delete(&d));
            if out.is_ok() {
                crate::android_screen_lock::forget(&d);
            }
            out
        }
        "boot" => {
            reject_ios_boot_params(method, p)?;
            reject_ios_ready(method, p)?;
            if p.get("park_spare").is_some_and(|v| !v.is_null()) {
                return Err("`boot` takes `park_spare` in `boot_many` only; to park one device, `park` it once `settle` says it has \
                            settled"
                    .into());
            }
            // The project's pins: emu reads them, and the flags below win.
            let project = crate::recommend::project(p)?;
            let (timeout, audio) = boot_options(p, sim_android::software_mode_with(&project.flags))?;
            let balloon = balloon_options(p)?;
            let hw = boot_hw(p)?;
            // Flags only reach a launch: an emulator running already keeps the ones it has.
            if d.running.is_some() && !hw.is_default() {
                return Err(format!(
                    "{} is running: `cold`, `wipe_data`, `gpu`, `memory_mb` and `cores` apply to a launch; `shutdown` it first",
                    d.info.name
                ));
            }
            // An emulator already running is waited on; only a launch needs a guest this host runs.
            if let Some(why) = d.boot_blocker().filter(|_| d.running.is_none() && s.checks_guest()) {
                return Err(format!("{} can't boot on this host: {why}", d.info.name));
            }
            let mut flags: Vec<String> = balloon.flags().iter().map(|f| (*f).to_owned()).collect();
            flags.extend(hw.flags());
            flags.extend(crate::lower_memory::flags(p)?.iter().map(|f| (*f).to_owned()));
            flags.extend(project.flags);
            let pinned_in = project.pinned_in.filter(|_| d.running.is_none());
            let flags: Vec<&str> = flags.iter().map(String::as_str).collect();
            if d.running.is_none() && hw.wipe_data {
                // A wiped userdata has no lock: forget the credential this serve session remembered.
                crate::android_screen_lock::forget(&d);
            }
            let not_undone = || crate::undo::refuse(sim_core::platform::Platform::Android, &d.info.udid);
            not_undone()?;
            let launching = || not_undone().and_then(|()| crate::progress::launching());
            let note = d.boot_canceling(&android, timeout, audio, &flags, &launching, &crate::progress::undo_asked)?;
            // adbd forgot its reverses when the device stopped: put back the recorded ones (#168).
            // `port_reverse list` shows any that didn't take as inactive.
            for failed in crate::android_net::restore_reverses(&android, &d.info.udid) {
                sim_core::serve_log::warn(
                    "sim_api",
                    &format!("simee: {}: a recorded port reverse didn't come back: {failed}", d.info.name),
                );
            }
            // An "isn't responding" dialog the boot waited out (#2403) is said; none is null as before.
            let mut r = note.map_or(Value::Null, |note| json!({"note": note}));
            if let Some(mib) = balloon.target_mib {
                if r.is_null() {
                    r = json!({});
                }
                r["balloon"] = balloon_target(&android, &d.info.udid, mib);
            }
            if let Some(file) = pinned_in {
                if r.is_null() {
                    r = json!({});
                }
                r["project_file"] = json!(file);
            }
            Ok(r)
        }
        "clone" => {
            if d.running.is_some() {
                return Err(format!("{} must be shut down to clone it", d.info.name));
            }
            let info = android.clone_avd(&d.info.udid, crate::refuse_early::clone_name(p)?)?;
            serde_json::to_value(info).map_err(|e| e.to_string())
        }
        "rename" => {
            let (info, previous) = android.rename_avd(&d, need_str(p, "name")?)?;
            let mut r = json!({"device": info.udid, "name": info.name, "previous": previous});
            if d.running.is_some() {
                r["note"] = json!("renamed while running: it takes effect at once; nothing running uses the display name");
            }
            Ok(r)
        }
        "export" => {
            let to = need_str(p, "to")?;
            let opts = sim_bundle::Options { links: crate::links::hints_in(p), ..Default::default() };
            let ex = android.export_avd(&d, std::path::Path::new(to), &opts)?;
            let m = &ex.manifest;
            Ok(json!({
                "device": d.info.udid,
                "to": to,
                "summary": ex.summary,
                "identity": m.identity,
                "captures": m.captures,
                "resume": m.resume,
                "secrets": m.secrets,
                "guest_identity": m.guest_identity,
                "dropped": m.dropped,
                "links": m.links,
            }))
        }
        "shutdown" => {
            // The guest's files first (#5618): the emulator ends the machine as a power cut does.
            let sync = opt_bool(p, "sync")?.unwrap_or(true) && d.running.is_some();
            let unsynced = if sync { android.sync_guest(&d, sim_android::SYNC_WAIT).err() } else { None };
            // A device that isn't running is already shut down (#4205).
            let out = sim_core::already::settle(null(android.shutdown(&d)), sim_core::already::not_running)?;
            crate::android_screen_lock::forget(&d);
            Ok(match unsynced {
                Some(why) if out.is_null() => json!({"synced": false, "sync_error": why}),
                _ => out,
            })
        }
        // Parking freezes the guest's clock over emu's console (#2717).
        "park" => crate::android_park::park(&android, &d, p, |check| settle(&android, &d, check)),
        "unpark" => crate::android_park::unpark(&android, &d, p),
        m if crate::android_state::is_method(m) => crate::android_state::call(&android, &d, m, p),
        // The guest's layout, which tap, swipe and touch take (a folded foldable's outer screen).
        "screen" => d.layout_size().map(|(w, h)| json!({"width": w, "height": h})),
        // The guest's own insets and cutout (#190), else simee's screen model with why.
        "safe_area" => {
            let (area, note) = match d.safe_area(&android) {
                Ok(area) => (area, None),
                Err(why) => {
                    let (panel, turn) = (d.screen_size()?, d.rotation()?);
                    let density = d.profile().ok().map(|p| p.density);
                    let model = sim_body::body::safe_area_model(&d.info, panel, turn, density)
                        .ok_or_else(|| format!("{}: no safe area: {why}, and simee has no screen model for it", d.info.name))?;
                    (model, Some(why))
                }
            };
            let mut v = area.to_json_dp();
            v["platform"] = json!("android");
            if let Some(why) = note {
                v["note"] = json!(format!("simee's screen model: {why}"));
            }
            Ok(v)
        }
        // The emulator's own PNG, passed through: with `path` it writes the file itself. A scaled
        // or JPEG one (#200) is that PNG decoded, shrunk and re-encoded here.
        // Two backends (#2428): native is the emulator's console, stock `adb exec-out screencap -p`.
        "screenshot" => crate::backend::run(
            "screenshot",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| d.adb(&android).ok()?.api_level().ok(),
            (|_: &mut ()| screenshot_check(p), |_: &mut (), ()| screenshot_native(&d, p)),
            (|_: &mut ()| screenshot_stock_check(&d, &android, p), |_: &mut (), adb| screenshot_stock(&adb, p)),
        ),
        // The settings provider (#2444). Two backends (#2428): native is simee's settings agent
        // in the guest (#2603), a provider call over its socket, from API 30; stock is `adb shell
        // settings`. Native's check needs only that this host has the agent's dex or can build
        // it; neither path needs the adb binary where simee's own adb client reaches the device.
        // What is in front (#2447). Two backends (#2428) run the same one shell of dumpsys: native
        // over simee's own adb client (no `adb` binary or server; devices simee's emu runs), stock
        // over the `adb` binary.
        "foreground" => crate::backend::run(
            "foreground",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| None,
            (|_: &mut ()| d.adb_native(), |_: &mut (), adb: sim_android::apps::Adb| adb.foreground().map(|f| f.to_json())),
            (|_: &mut ()| d.adb_stock(&android), |_: &mut (), adb: sim_android::apps::Adb| adb.foreground().map(|f| f.to_json())),
        ),
        // The settings provider (#2444). Two backends (#2428): native is simee's settings agent
        // in the guest (#2603, API 30+), a provider call over its socket; stock is `adb shell
        // settings`. Both run through `android_settings_provider::run`.
        "settings" => crate::backend::run(
            "settings",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| d.api_level(&android),
            (
                |_: &mut ()| {
                    let req = crate::android_settings_provider::parse(p)?;
                    let adb = d.adb(&android)?;
                    sim_android::settings_agent::available(&android)?;
                    Ok((req, adb))
                },
                |_: &mut (), (req, adb)| {
                    let agent = crate::android_settings_provider::Agent { adb: &adb, android: &android };
                    crate::android_settings_provider::run_native(&agent, &req)
                },
            ),
            (
                |_: &mut ()| Ok((crate::android_settings_provider::parse(p)?, d.adb(&android)?)),
                |_: &mut (), (req, adb)| crate::android_settings_provider::run(&crate::android_settings_provider::Stock(&adb), &req),
            ),
        ),
        // A device's state under a name (#2511); listing and deleting simee's own files needs no running device.
        "device_snapshot" => {
            use crate::device_snapshot as snap;
            let (dir, req) = (snap::default_dir("android")?, snap::params(p)?);
            match &req {
                snap::Request::List => return snap::list(udid, &dir),
                snap::Request::Delete { name, .. } if !snap::delete_needs_device(&dir, udid, name) => {
                    return snap::delete(udid, &dir, name);
                }
                _ => {}
            }
            let adb = d.adb(&android)?;
            let allow =
                sim_android::files::Allow { adb_root: opt_bool(p, "root")?.unwrap_or(false), pm_clear: false, offer_adb_root: true };
            let agent_ok = d.api_level(&android).is_some_and(|l| l >= 30) && sim_android::settings_agent::available(&android).is_ok();
            let mut out = if agent_ok {
                let settings = crate::android_settings_provider::Agent { adb: &adb, android: &android };
                let target = crate::device_reset::AndroidTarget { adb: &adb, settings };
                snap::run(&snap::AndroidSource { target, device: &d, allow }, "android", udid, &dir, &req)?
            } else {
                let target = crate::device_reset::AndroidTarget { adb: &adb, settings: crate::android_settings_provider::Stock(&adb) };
                snap::run(&snap::AndroidSource { target, device: &d, allow }, "android", udid, &dir, &req)?
            };
            // A saved machine holds its settings itself.
            if out["kind"] == "data" {
                out["settings_path"] = json!(if agent_ok { "agent" } else { "adb" });
            }
            Ok(out)
        }
        // A device back at its baseline (#2464): settings through the agent where it runs, else adb's.
        "reset" => {
            let adb = d.adb(&android)?;
            let dir = crate::device_reset::default_dir("android")?;
            let agent_ok = d.api_level(&android).is_some_and(|l| l >= 30) && sim_android::settings_agent::available(&android).is_ok();
            let mut out = if agent_ok {
                let settings = crate::android_settings_provider::Agent { adb: &adb, android: &android };
                crate::device_reset::run(&crate::device_reset::AndroidTarget { adb: &adb, settings }, "android", udid, &dir, p)?
            } else {
                let settings = crate::android_settings_provider::Stock(&adb);
                crate::device_reset::run(&crate::device_reset::AndroidTarget { adb: &adb, settings }, "android", udid, &dir, p)?
            };
            out["settings_path"] = json!(if agent_ok { "agent" } else { "adb" });
            Ok(out)
        }
        // Device-wide state (#2446). Two backends (#2428): native is simee's guest agent (#2661,
        // API 30+): the provider's calls and `cmd notification set_dnd` through the service's
        // shell command; stock is adb's shell.
        "system" => crate::backend::run(
            "system",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| d.api_level(&android),
            (
                |_: &mut ()| {
                    let req = sim_core::device_system::SystemRequest::parse(p)?;
                    let adb = d.adb(&android)?;
                    sim_android::settings_agent::available(&android)?;
                    Ok((req, crate::android_ime::DeviceAgent { adb, android: &android }))
                },
                |_: &mut (), (req, agent)| crate::android_system::run_native(&agent, |g| crate::android_system::system(g, &req)),
            ),
            (
                |_: &mut ()| {
                    let req = sim_core::device_system::SystemRequest::parse(p)?;
                    let adb = d.adb(&android)?;
                    adb.binary()?;
                    Ok((req, adb))
                },
                |_: &mut (), (req, adb)| crate::android_system::system(&adb, &req),
            ),
        ),
        // Keep the screen on (#2463): the same two backends. What it replaces is
        // recorded under the device's lease (`awake.rs`), and on: false puts it back.
        "screen_awake" => {
            let plan = crate::awake::android_plan(udid, crate::params::opt_bool(p, "on")?);
            // Read by the paths that need it: a reused answer of the backend's own check.
            let api = std::cell::OnceCell::new();
            let api = || *api.get_or_init(|| d.api_level(&android));
            let result = crate::backend::run(
                "screen_awake",
                sim_core::platform::Platform::Android,
                p,
                &mut (),
                |_| api(),
                (
                    |_: &mut ()| {
                        let adb = d.adb(&android)?;
                        sim_android::settings_agent::available(&android)?;
                        Ok(crate::android_ime::DeviceAgent { adb, android: &android })
                    },
                    |_: &mut (), agent| {
                        crate::android_system::run_native(&agent, |g| {
                            let (value, priors) = crate::android_system::screen_awake(g, &plan, sim_core::awake::stay_on_mask(api()))?;
                            crate::awake::recorded(udid, &priors);
                            Ok(value)
                        })
                    },
                ),
                (
                    |_: &mut ()| {
                        let adb = d.adb(&android)?;
                        adb.binary()?;
                        Ok(adb)
                    },
                    |_: &mut (), adb| {
                        let (value, priors) = crate::android_system::screen_awake(&adb, &plan, sim_core::awake::STAY_ON_ALL)?;
                        crate::awake::recorded(udid, &priors);
                        Ok(value)
                    },
                ),
            );
            if result.is_err() {
                crate::awake::put_back(udid, &plan);
            }
            result
        }
        // The guest's wall clock (#2446). Native (#2661, API 30+): simee's guest agent reads it
        // and sets it through the alarm service's `set-time`, as stock's `cmd alarm set-time` does;
        // stock is adb's shell.
        "clock" => crate::backend::run(
            "clock",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| d.api_level(&android),
            (
                |_: &mut ()| {
                    let req = sim_core::device_system::ClockRequest::parse(p)?;
                    let adb = d.adb(&android)?;
                    sim_android::settings_agent::available(&android)?;
                    Ok((req, crate::android_ime::DeviceAgent { adb, android: &android }))
                },
                |_: &mut (), (req, agent)| {
                    crate::android_system::run_native(&agent, |g| {
                        crate::android_system::clock(g, req, crate::android_system::host_epoch_s())
                    })
                },
            ),
            (
                |_: &mut ()| {
                    let req = sim_core::device_system::ClockRequest::parse(p)?;
                    let adb = d.adb(&android)?;
                    adb.binary()?;
                    Ok((req, adb))
                },
                |_: &mut (), (req, adb)| crate::android_system::clock(&adb, req, crate::android_system::host_epoch_s()),
            ),
        ),
        // Input methods (#2438): stock `ime` or the guest agent (#2770).
        "ime" => crate::backend::run(
            "ime",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| d.api_level(&android),
            (
                |_: &mut ()| crate::android_ime::native_check(&d, &android, p),
                |_: &mut (), (req, agent)| crate::android_ime::run_native(&agent, &req),
            ),
            (
                |_: &mut ()| {
                    let req = sim_core::device_ime::ImeRequest::parse(p)?;
                    let adb = d.adb(&android)?;
                    adb.binary()?;
                    Ok((req, adb))
                },
                |_: &mut (), (req, adb)| crate::android_ime::run_ime(&adb, &req),
            ),
        ),
        // A content provider's rows and calls (#2476): stock `content` or the guest agent (#2775).
        "content" => crate::backend::run(
            "content",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| d.api_level(&android),
            (
                |_: &mut ()| crate::android_content::native_check(&d, &android, p),
                |_: &mut (), (req, agent)| crate::android_content::run_native(&agent, &req),
            ),
            (
                |_: &mut ()| {
                    let req = sim_core::content_provider::Request::parse(p)?;
                    let adb = d.adb(&android)?;
                    adb.binary()?;
                    Ok((req, adb))
                },
                |_: &mut (), (req, adb)| crate::android_content::run(&adb, &req),
            ),
        ),
        "seed" => crate::content_seed::call(&android, &d, p),
        "contrast_check" => crate::contrast::run(&mut ContrastTarget(&d), p),
        "a11y_tree" | "a11y_element" => a11y_by(method, p, |reader, fell_back| {
            crate::a11y::run(&mut A11yTarget { android: &android, d: &d, udid, reader, fell_back }, method, p)
        }),
        "a11y_audit" => a11y_by(method, p, |reader, fell_back| {
            crate::a11y_audit::run_stored(&mut AuditTarget(A11yTarget { android: &android, d: &d, udid, reader, fell_back }), p)
        }),
        // Touch and buttons (#2452): native is emu's display socket and console, stock `adb shell input`.
        "tap" => {
            // Read once, before either path: a bad request is refused alike on both.
            let (samples, stock) = tap_request(p)?;
            crate::backend::run(
                "tap",
                sim_core::platform::Platform::Android,
                p,
                &mut (),
                |_| None,
                (
                    |_: &mut ()| {
                        tap_on_screen(&d, &samples)?;
                        d.check_display_input()
                    },
                    |_: &mut (), ()| d.play(&samples).map(|()| json!({})),
                ),
                (
                    |_: &mut ()| {
                        // `input` takes the points of a `wm size` override, which may be the larger.
                        let overridden = || {
                            let adb = d.adb(&android)?;
                            let (_, size) = adb.shell_output("wm size", adb.deadlines.query)?;
                            Ok::<_, String>(sim_core::android_settings::parse_display("", &size).override_resolution)
                        };
                        tap_on_screen(&d, &samples).or_else(|off| match overridden() {
                            Ok(Some(_)) => Ok(()),
                            _ => Err(off),
                        })?;
                        input_stock_check(&d, &android, true, Ok(stock))
                    },
                    |_: &mut (), c| input_stock(&c),
                ),
            )
        }
        "swipe" => {
            let (samples, stock) = (swipe_samples_every(p, d.touch_step())?, swipe_stock_command(p));
            crate::backend::run(
                "swipe",
                sim_core::platform::Platform::Android,
                p,
                &mut (),
                |_| None,
                (|_: &mut ()| d.check_display_input(), |_: &mut (), ()| d.play(&samples).map(|()| json!({}))),
                (|_: &mut ()| input_stock_check(&d, &android, true, stock), |_: &mut (), c| input_stock(&c)),
            )
        }
        // Planned touch drags (#1243), as on iOS: emu's display-socket wheel is the rotary encoder,
        // which Android sends to the focused view, vertically only, not to what is at (x, y).
        "scroll" => {
            let (at, dx, dy) = scroll_params(p)?;
            let (w, h) = d.layout_size()?;
            let plan = sim_core::scroll::plan(sim_core::geometry::Size::new(f64::from(w), f64::from(h)), at, dx, dy)?;
            // A scroller follows the finger only past the touch slop (#2221): lead past it. With
            // no density to size it by, the stroke plays as planned.
            let slop = d.profile().map_or(0.0, |p| sim_core::scroll::android_slop(p.density.scale()));
            d.play(&sim_core::scroll::samples(&plan, slop)).map(|()| json!({"strokes": plan.len(), "via": "drag"}))
        }
        // Several fingers at once (#1176) over the display socket's `touches` lines, planned on
        // the guest's layout as tap and swipe are.
        "pinch" => {
            let req = crate::params::pinch_request(p)?;
            let (w, h) = d.layout_size()?;
            let pinch = sim_core::multitouch::plan_pinch(&req, sim_core::geometry::Size::new(f64::from(w), f64::from(h)))?;
            d.play_fingers(&android, &pinch.frames())?;
            Ok(crate::params::pinch_answer(&pinch))
        }
        "multi_touch" => {
            let req = crate::params::multi_touch_request(p)?;
            let (w, h) = d.layout_size()?;
            let plan = sim_core::multitouch::plan_multi_touch(&req, sim_core::geometry::Size::new(f64::from(w), f64::from(h)))?;
            d.play_fingers(&android, &plan.frames())?;
            Ok(crate::params::multi_touch_answer(&plan))
        }
        "drag_path" => {
            let (points, hold, release) = crate::params::drag_path_request(p)?;
            let (w, h) = d.layout_size()?;
            let samples =
                sim_core::multitouch::plan_drag_path(&points, hold, release, sim_core::geometry::Size::new(f64::from(w), f64::from(h)))?;
            null(d.play(&samples))
        }
        "drag_and_drop" => {
            let req = crate::params::drag_and_drop_request(p)?;
            let (w, h) = d.layout_size()?;
            let plan = sim_core::multitouch::plan_drag_and_drop(&req, sim_core::geometry::Size::new(f64::from(w), f64::from(h)))?;
            d.play(&plan.samples)?;
            Ok(crate::params::drag_and_drop_answer(&plan))
        }
        "touch" => {
            let (at, phase) = touch_sample(p)?;
            crate::touch_check(udid, phase)?;
            let sent = d.touch(at.x, at.y, phase);
            if sent.is_ok() {
                crate::touch_sent(udid, phase);
            }
            null(sent)
        }
        "button" => crate::backend::run(
            "button",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| None,
            (
                |_: &mut ()| {
                    let (b, hold) = button(p, BUTTON_HOLD)?;
                    d.check_button(b).map(|()| (b, hold))
                },
                |_: &mut (), (b, hold)| {
                    d.button(b, Direction::Down)?;
                    sleep(hold);
                    d.button(b, Direction::Up).map(|()| json!({}))
                },
            ),
            (|_: &mut ()| input_stock_check(&d, &android, false, button_stock_command(p)), |_: &mut (), c| input_stock(&c)),
        ),
        "type" => {
            let TypeRequest { text, mode, restore, settle, ime } = type_request(p)?;
            if let Some(how) = ime {
                let clear = opt_bool(p, "clear")?.unwrap_or(false);
                return crate::ime_typing::type_text(&mut ProxyKeyboard { android: &android, d: &d }, how, text, clear);
            }
            d.check_type(&android, text, mode)?;
            // Below API 34 a field can ignore the clear's chord (#1831): say so rather than null.
            let warning = if opt_bool(p, "clear")?.unwrap_or(false) { d.clear_text(&android)?.and_then(|o| o.warning()) } else { None };
            let restored = d.type_text_as(&android, text, mode, restore, settle)?;
            let mut answer = if restored {
                json!({"clipboard_restored": true, "settle_ms": settle.as_millis() as u64, "note": "the old clipboard was put back after settle_ms; an app that reads the clip later would paste the old text"})
            } else {
                Value::Null
            };
            if let Some(w) = warning {
                if answer.is_null() {
                    answer = json!({});
                }
                answer["warning"] = Value::String(w);
            }
            Ok(answer)
        }
        // CtrlProxy's input method's typing styles (#2516).
        "keyboard_profiles" => crate::backend::run(
            "keyboard_profiles",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| None,
            (
                |_: &mut ()| Ok(()),
                |_: &mut (), ()| crate::ime_typing::profiles(&mut ProxyKeyboard { android: &android, d: &d }, str_param(p, "set")),
            ),
            (
                |_: &mut _| Err::<(), String>(crate::ime_typing::STOCK_UNSUPPORTED.into()),
                |_: &mut _, ()| Err(crate::ime_typing::STOCK_UNSUPPORTED.into()),
            ),
        ),
        // By HID usage: simee's one path, as on iOS.
        "key" if crate::params::android_key(p)?.is_none() => {
            let usage = usage_key_request(p)?;
            null(d.press_key(&android, usage, sim_core::keys::PRESS_HOLD))
        }
        // Any KEYCODE_*, combinations and long presses (#2437): emu's keyboard or `adb shell input`.
        "key" => crate::backend::run(
            "key",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| d.api_level(&android),
            (|_: &mut ()| key_native_check(&d, p), |_: &mut (), (key, scans)| key_native(&d, &key, &scans)),
            (|_: &mut ()| key_stock_check(&d, &android, p), |_: &mut (), (adb, key)| key_stock(&adb, &key)),
        ),
        // Tasks and their windowing modes (#2483): the list through the guest agent or adb; a mode
        // change through adb only so far.
        "tasks" => crate::backend::run(
            "tasks",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| d.api_level(&android),
            (|_: &mut ()| crate::tasks::native_agent(&d, &android), |_: &mut (), agent| crate::tasks::tasks_native(&agent)),
            (|_: &mut ()| crate::tasks::stock_adb(&d, &android), |_: &mut (), adb| crate::tasks::tasks_stock(&adb)),
        ),
        // A watch's ambient mode and surfaces (#2523): adb's path only so far.
        "wear" => {
            crate::wear::require_watch(&d)?;
            crate::backend::run(
                "wear",
                sim_core::platform::Platform::Android,
                p,
                &mut (),
                |_| None,
                (|_: &mut ()| Err(crate::wear::NATIVE_MISSING.to_owned()), |_: &mut (), ()| Err(crate::wear::NATIVE_MISSING.to_owned())),
                (
                    |_: &mut ()| Ok((crate::wear::request(p)?, crate::tasks::stock_adb(&d, &android)?)),
                    |_: &mut (), (req, adb)| crate::wear::wear_stock(&adb, &req),
                ),
            )
        }
        "window_mode" => crate::backend::run(
            "window_mode",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| None,
            (|_: &mut ()| Err(crate::tasks::NATIVE_MISSING.to_owned()), |_: &mut (), ()| Err(crate::tasks::NATIVE_MISSING.to_owned())),
            (
                |_: &mut ()| Ok((crate::tasks::request(p)?, crate::tasks::stock_adb(&d, &android)?)),
                |_: &mut (), (req, adb)| crate::tasks::window_mode_stock(&adb, &req, d.api_level(&android)),
            ),
        ),
        // Users and system properties (#2474): stock adb, or the guest agent (users) and simee's own
        // adb client (properties).
        "users" => crate::backend::run(
            "users",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| d.api_level(&android),
            (
                |_: &mut ()| crate::android_users::users_native_check(&d, &android),
                |_: &mut (), agent| crate::android_users::users_native(&agent),
            ),
            (|_: &mut ()| crate::android_users::stock_adb(&d, &android), |_: &mut (), adb| crate::android_users::users_stock(&adb)),
        ),
        "getprop" => crate::backend::run(
            "getprop",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| None,
            (
                |_: &mut ()| Ok((crate::android_users::keys(p)?, d.adb_native()?)),
                |_: &mut (), (keys, adb)| crate::android_users::getprop(&adb, keys.as_deref()),
            ),
            (
                |_: &mut ()| Ok((crate::android_users::keys(p)?, crate::android_users::stock_adb(&d, &android)?)),
                |_: &mut (), (keys, adb)| crate::android_users::getprop(&adb, keys.as_deref()),
            ),
        ),
        "setprop" => crate::backend::run(
            "setprop",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| None,
            (
                |_: &mut ()| Ok((crate::android_users::assignment(p)?, d.adb_native()?)),
                |_: &mut (), ((key, value), adb)| crate::android_users::setprop(&adb, &key, &value),
            ),
            (
                |_: &mut ()| Ok((crate::android_users::assignment(p)?, crate::android_users::stock_adb(&d, &android)?)),
                |_: &mut (), ((key, value), adb)| crate::android_users::setprop(&adb, &key, &value),
            ),
        ),
        // One app's version, SDKs, signing, filters and deep links (#2443): the same reads over
        // simee's own adb client (native) or the `adb` binary (stock).
        "app_info" => {
            let package = crate::app_info::package(p)?;
            crate::backend::run(
                "app_info",
                sim_core::platform::Platform::Android,
                p,
                &mut (),
                |_| d.api_level(&android),
                (|_: &mut ()| d.adb_native(), |_: &mut (), adb| crate::app_info::android(&adb, package)),
                (|_: &mut ()| d.adb_stock(&android), |_: &mut (), adb| crate::app_info::android(&adb, package)),
            )
        }
        // The files are read on the host, the device through the adb `install` uses (#5474).
        "apk_check" => {
            crate::apk_check::files(p)?;
            crate::apk_check::call(p, Some(&d.adb(&android)?))
        }
        // Names, types and versions (#4770); the ids alone are `app`'s.
        "apps" if crate::app_list::wanted(p) => crate::backend::run(
            "apps",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| d.api_level(&android),
            (
                |_: &mut ()| Ok((crate::app_list::query(p)?, crate::android_users::users_native_check(&d, &android)?)),
                |_: &mut (), (q, agent)| crate::app_list::android_native(&agent, &q),
            ),
            (
                |_: &mut ()| Ok((crate::app_list::query(p)?, crate::android_users::stock_adb(&d, &android)?)),
                |_: &mut (), (q, adb)| crate::app_list::android_stock(&adb, &q),
            ),
        ),
        "install" | "uninstall" | "launch" | "startup_time" | "terminate" | "apps" | "open_url" => app(&android, &d, method, p),
        m if crate::android_files::METHODS.contains(&m) => crate::android_files::call(&android, &d, m, p),
        m if crate::app_bundle::METHODS.contains(&m) => crate::app_bundle::android(&android, &d, m, p),
        m if crate::android_mem::METHODS.contains(&m) => crate::android_mem::call(&android, &d, m, p),
        "processes" | "kill" | "exec" => debug(&android, &d, method, p),
        "logs" => crate::android_logs::logs(&android, &d, p),
        "hang_watch" => crate::android_hang::call(&android, &d, p),
        "crash_reports" => crate::android_crash::crash_reports(&android, &d, p),
        "failures_watch" => crate::android_crash::failures_watch(&android, &d, p),
        "logs_watch" => crate::android_logs::logs_watch(&android, &d, p),
        "stand_ins" => crate::android_stand_ins::stand_ins(&android, &d, p),
        // An app's lifecycle (#2442): its state, a wait for one, Home and a kill, a crash.
        m if crate::app_state::METHODS.contains(&m) => crate::android_app_state::call(&android, &d, m, p),
        "audio_state" | "audio_volume" | "audio_mute" => audio(&android, &d, method, p),
        "audio_capture_start" => audio_capture_start(&d, p),
        "mic_source" => crate::mic_source::android(&d, p),
        "ble_peripheral" => crate::ble_peripheral::android(&d, p),
        m if crate::android_car::METHODS.contains(&m) => crate::android_car::call(&android, &d, m, p),
        "car_prepare" => crate::android_car_prepare::call(&android, &d, p),
        m if crate::android_notify::METHODS.contains(&m) => crate::android_notify::call(&android, &d, m, p),
        m if crate::android_controls::METHODS.contains(&m) => crate::android_controls::call(&android, &d, m, p),
        "network_shape"
        | "network_state"
        | "network_clear"
        | "network_flows"
        | "network_stats"
        | "network_har"
        | "network_replay"
        | "network_mock"
        | "network_mocks"
        | "network_breakpoints"
        | "network_paused"
        | "network_release"
        | "network_inspect"
        | "port_reverse"
        | "connections"
        | "traffic" => crate::android_net::call(&android, &d, method, p),
        "fault" => crate::android_fault::call(&android, &d, method, p),
        "manufacturer_profile" => {
            let dir = d.state_dir().ok_or("this device has no AVD directory to keep what the profile replaced in")?;
            // The methods it is made of choose their own backends.
            crate::manufacturer_profile::run(&dir, p, &mut |method, mut params| {
                params["device"] = json!(udid);
                dispatch(s, method, &params, udid)
            })
        }
        "fault_state" => crate::android_fault::call(&android, &d, method, p),
        // What an app's root and emulator checks find (#2514).
        "integrity" => {
            let req = sim_core::integrity::Request::parse(p)?;
            crate::integrity::call(&d.adb(&android)?, crate::android_fault::record_path(&d).as_deref(), &req)
        }
        m if crate::android_transfer::METHODS.contains(&m) => crate::android_transfer::call(&android, &d, m, p),
        m if crate::android_display_profile::METHODS.contains(&m) => crate::android_display_profile::call(&android, &d, p),
        // Wake and unlock (#2450): `sim_core::wake_unlock`'s plan over simee's adb client or the `adb` binary.
        m if crate::android_wake_unlock::METHODS.contains(&m) => crate::android_wake_unlock::call(&android, &d, p),
        m if crate::android_screen_lock::METHODS.contains(&m) => crate::android_screen_lock::call(&android, &d, p),
        // Vibrations apps asked for (#2954): `dumpsys vibrator_manager` over simee's adb client or the `adb` binary.
        m if crate::android_haptics::METHODS.contains(&m) => crate::android_haptics::call(&android, &d, p),
        // An app's KeyStore keys and an attestation chain (#2517): `keystore_cli_v2` as the app's uid, and CtrlProxy.
        m if crate::android_keystore::METHODS.contains(&m) => crate::android_keystore::call(&android, &d, p),
        // A prototype shown, patched and read over CtrlProxy's WebSocket (#3330).
        "prototype" => crate::prototype::call(&android, &d, p),
        // Audio focus taken and given back (#2953): the guest agent's AudioService calls.
        m if crate::android_audio_event::METHODS.contains(&m) => crate::android_audio_event::call(&android, &d, p),
        // Two backends (#2589): native is `cmd activity compat` over simee's adb client, stock `am compat` through adb.
        "app_compat" => crate::backend::run(
            "app_compat",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| d.api_level(&android),
            (
                |_: &mut ()| crate::android_compat::ready(&android, &d, sim_android::compat::Transport::Native, p),
                |_: &mut (), (adb, plan)| crate::android_compat::native(&adb, &plan),
            ),
            (
                |_: &mut ()| crate::android_compat::ready(&android, &d, sim_android::compat::Transport::Stock, p),
                |_: &mut (), (adb, plan)| crate::android_compat::stock(&adb, &plan),
            ),
        ),
        m if crate::android_background::METHODS.contains(&m) => crate::android_background::call(&android, &d, m, p),
        m if crate::android_app_ops::METHODS.contains(&m) => crate::android_app_ops::call(&android, &d, m, p),
        "push_readiness" => crate::android_push_readiness::call(&android, &d, p),
        "media_session" => crate::android_media_session::call(&android, &d, p),
        m if crate::android_connectivity::METHODS.contains(&m) => crate::android_connectivity::call(&android, &d, p),
        // Runtime permissions (#2470). Native (the guest agent's PackageManager calls) isn't built
        // yet; stock is adb's `pm`, `dumpsys package` and `appops`.
        "privacy" => crate::backend::run(
            "privacy",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| None,
            (
                |_: &mut ()| -> Result<(), String> { Err("no native privacy path yet".into()) },
                |_: &mut (), ()| -> Result<Value, String> { Err("no native privacy path yet".into()) },
            ),
            (|_: &mut ()| Ok(()), |_: &mut (), ()| crate::android_settings::call(&android, &d, "privacy", p)),
        ),
        m if crate::android_settings::METHODS.contains(&m) => crate::android_settings::call(&android, &d, m, p),
        // Intents and app links (#2440). Two backends (#2428): native is simee's guest agent
        // (#2617), the intent's binder calls from API 30 and DomainVerificationManager from API
        // 31; stock is adb's `am` and `pm`. Native's check needs only that this host has the
        // agent's dex or can build it, and (app_links) that the action has a native path.
        "intent" => crate::backend::run(
            "intent",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| d.api_level(&android),
            (
                |_: &mut ()| crate::android_intent::intent_native_check(&d, &android, p),
                |_: &mut (), (i, adb)| crate::android_intent::send_native(&adb, &android, &i),
            ),
            (
                |_: &mut ()| crate::android_intent::intent_check(&d, &android, p),
                |_: &mut (), (i, adb)| crate::android_intent::send(&adb, &i),
            ),
        ),
        "app_links" => crate::backend::run(
            "app_links",
            sim_core::platform::Platform::Android,
            p,
            &mut (),
            |_| d.api_level(&android),
            (
                |_: &mut ()| crate::android_intent::links_native_check(&d, &android, p),
                |_: &mut (), (call, request, adb)| crate::android_intent::links_native(&adb, &android, &call, &request),
            ),
            (
                |_: &mut ()| crate::android_intent::links_check(&d, &android, p),
                |_: &mut (), (call, adb)| crate::android_intent::links(&adb, d.api_level(&android), &call),
            ),
        ),
        m if crate::android_clipboard::METHODS.contains(&m) => crate::android_clipboard::call(&d, m, p),
        // CtrlProxy's APK and accessibility service (#3324); the row is the iOS runner's (#2458).
        "ctrlproxy" => crate::android_ctrlproxy::call(&android, &d, p),
        m if crate::android_locale::METHODS.contains(&m) => crate::android_locale::call(&android, &d, m, p),
        m if crate::android_media::METHODS.contains(&m) => crate::android_media::call(&android, &d, m, p),
        m if crate::add_files::METHODS.contains(&m) => crate::add_files::call(&android, &d, m, p),
        m if crate::certs::METHODS.contains(&m) => crate::certs::android(&android, &d, m, p),
        m if crate::frames::METHODS.contains(&m) => crate::frames::android(&android, &d, m, p),
        "settle" => settle(&android, &d, p),
        // A still screen (#2448): two backends (#2428), native emu's frame count over its console,
        // stock the app's `dumpsys gfxinfo` count. The pick proves the counter reads; the wait
        // runs after it, so a timeout never falls back and waits again. `screenshot` as on iOS.
        "wait_idle" => {
            let (_, _, with_shot) = crate::idle::android_options(p)?;
            // `criterion: jank` (#4477, #4556) reads the app's gfxinfo, through the guest agent or adb.
            let mut result = if crate::idle::Criterion::parse(p)? == crate::idle::Criterion::Jank {
                crate::idle::jank_wait(&android, &d, p)?
            } else {
                let mut picked = crate::idle::Picked::default();
                let stamp = crate::backend::run(
                    "wait_idle",
                    sim_core::platform::Platform::Android,
                    p,
                    &mut picked,
                    |_| None,
                    (|_: &mut crate::idle::Picked| crate::idle::native_check(&d), crate::idle::native_pick),
                    (
                        |_: &mut crate::idle::Picked| crate::idle::stock_check(&android, &d, p),
                        |picked: &mut crate::idle::Picked, pick| crate::idle::stock_pick(picked, p, pick),
                    ),
                )?;
                crate::idle::android_wait(picked, &crate::idle::look(&d), stamp, p, crate::idle::input_at(p, udid)?)?
            };
            // The still screen, as `screenshot` answers it (its own path's stamp left out: the
            // result's is the wait's).
            if with_shot && let Value::Object(mut shot) = dispatch(s, "screenshot", p, udid)? {
                shot.remove("backend_used");
                shot.remove("fallback_reason");
                result.as_object_mut().expect("an object").extend(shot);
            }
            Ok(result)
        }
        "ui_updates" => crate::android_ui_updates::call(&android, &d, p),
        "method_trace" => crate::android_method_trace::call(&android, &d, p),
        "profile_vm" => crate::android_vm_profile::call(&android, &d, p),
        // Touch to first changed frame (#2521): the overlay on for the run, frames off emu's display socket.
        "touch_latency" => {
            let o = crate::touch_latency::Options::parse(p)?;
            let mut rig = crate::touch_latency::android::Rig::start(&d)?;
            let adb = d.adb(&android)?;
            crate::touch_latency::with_pointer_location(&crate::touch_latency::android::Setting(&adb), || {
                crate::touch_latency::measure(&mut rig, &o)
            })
        }
        "profile" => profile(&android, &d, p),
        "device_resources" => crate::android_resources::call(&android, &d, p),
        "location" => null(match crate::refuse_early::location_request(p)? {
            Some((lat, lon)) => d.set_location(lat, lon),
            None => d.clear_location(),
        }),
        "info" => {
            let avd = d.avd.as_ref();
            let running = d
                .running
                .as_ref()
                .map(|r| json!({"serial": r.serial(), "console_port": r.console_port, "adb_port": r.adb_port, "pid": r.pid, "emulator": r.emulator()}));
            let mut out = json!({
                "device": d.info,
                "avd_dir": avd.map(|a| a.dir.display().to_string()),
                "system_image": avd.map(|a| a.sysdir.display().to_string()),
                "profile": d.profile().ok(),
                "running": running,
            });
            // `abis: false` skips the adb shell: internal lookups that only need the device.
            if opt_bool(p, "abis")?.unwrap_or(true)
                && let (Some(out), Some(abis)) = (out.as_object_mut(), abis_of(&d, &android).as_object())
            {
                out.extend(abis.clone());
                // Only while it is so: the device looks hung then, and this is why.
                let waits = d.disk_waits();
                if !waits.is_empty() {
                    out.insert("disk_full".into(), json!(waits));
                }
            }
            Ok(out)
        }
        "console" => {
            let commands = console_commands(p)?;
            d.console(&commands).map(|lines| json!(lines))
        }
        // `via` picks an iPhone Duo's turn path (#3055): an Android device has one.
        "rotate" if str_param(p, "via").is_some() => {
            Err(format!("`via` picks how an iPhone Duo turns ({}); Android's rotate turns by its console", sim_core::duo::Via::CHOICES))
        }
        // `lock` / `user_rotation` (#2484) set the rotation settings and read them back, over adb.
        "rotate" if crate::android_display_profile::rotation_request(p)?.is_some() => {
            let (lock, user) = crate::android_display_profile::rotation_request(p)?.unwrap_or_default();
            crate::android_display_profile::rotation(&d.adb(&android)?, lock, user)
        }
        "rotate" => match crate::params::opt_orientation(p)? {
            // `rotation`: degrees the guest's display turned to (null without adb); `note`: why
            // it stayed where it was, when it didn't follow the turn.
            None => d.rotate(&android).map(|r| {
                let mut out = json!({"rotation": r.rotation.map(sim_core::rotation::Rotation::degrees)});
                if let Some(note) = r.note {
                    out["note"] = json!(note);
                }
                out
            }),
            Some(_) => Err("Android's rotate turns 90° clockwise per call; `orientation` is iOS-only".into()),
        },
        "fold" => fold(&android, &d, p),
        "rotary" => null(rotary(&android, &d, p)),
        "select" => {
            let (extent, count) = select_request(p)?;
            null(d.select_text(&android, extent, count))
        }
        "touchpad" => match touchpad_request(p)? {
            Touchpad::Swipe { from, to, duration } => null(d.touchpad_swipe(from, to, duration)),
            Touchpad::Phase { at, phase } => null(d.touchpad(at.0, at.1, phase)),
        },
        "stylus" => {
            let (samples, duration, tilted) = stylus_request(p, d.touch_step())?;
            null(match tilted {
                Some(request) => crate::android_motion::send(&android, &d, "stylus", &request),
                None => d.stylus(&samples, duration),
            })
        }
        "pointer" => null(crate::android_motion::hover_request(p).and_then(|r| crate::android_motion::send(&android, &d, "pointer", &r))),
        "xr" => {
            let command: XrCommand = serde_json::from_value(p.clone()).map_err(|e| format!("xr: {e} ({})", sim_core::xr::USAGE))?;
            d.xr(&command).map(|lines| json!(lines))
        }
        "vehicle" => {
            // With a head unit running, the DHU's console takes speed, gear, night and parking-brake.
            if let Some(result) = crate::android_car::vehicle(&d, p) {
                return result;
            }
            let area = vehicle_area(p)?;
            match (str_param(p, "property"), vehicle_value(p)?) {
                (None, None) => d.vehicle_list().map(|all| all.iter().map(reading_json).collect()),
                (None, Some(_)) => Err("give the `property` to set".into()),
                (Some(prop), None) => d.vehicle_get(prop, area).map(|r| reading_json(&r)),
                (Some(prop), Some(value)) => null(d.vehicle_set(prop, area, &value)),
            }
        }
        other => Err(format!("`{other}` isn't implemented for Android devices")),
    }
}
