//! `locale` on Android devices (#164): the system locales, one app's language, the time zone,
//! forced right-to-left and the 12 or 24-hour clock, each set, read back and reset over adb's shell. The device's locales are
//! put in force by simee's guest agent, as Settings does; without it by a framework restart (every
//! app stops), whose cost the result says. Neither runs when the configuration in force is already
//! what was asked for. The commands and the
//! reading of their output are `sim_core::locale`'s.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::backend::Requested;
use sim_core::fault::refusal;
use sim_core::locale::{self as locale, Argv, Change, Request, Setting, Wanted, android as cmd};
use sim_core::platform::Platform;

use crate::android_fault::Shell;
use crate::params::{need_str, opt_bool, str_param};

/// The methods this module serves.
pub(crate) const METHODS: [&str; 1] = ["locale"];

/// How long a framework restart may take to come back with the new locales.
const RESTART_TIMEOUT: Duration = Duration::from_secs(90);
/// How long the restarted framework gets to open apps again; a device with a PIN waits for it.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);
const NOT_READY: &str = "the new locales are in force, but the device can't open apps yet: unlock it if it has a PIN (wake_and_unlock), else wait until `launch` works";
/// What the agent's change means for apps.
const IN_FORCE: &str = "in force now: open apps keep running and show their screens again, as after a change in Settings";
/// How often the configuration is asked for while the framework restarts.
const RESTART_POLL: Duration = Duration::from_millis(500);

/// The time the framework restart's deadline is measured on, and the wait between its reads: the
/// host's own in production, a fake in tests (whose shell can take time too, as adb does).
pub(crate) trait Clock {
    fn now(&self) -> Instant;
    fn sleep(&self, d: Duration);
}

/// The host's monotonic clock and a real sleep.
pub(crate) struct HostClock;

impl Clock for HostClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// The request in `p`, checked before adb is looked for, so a bad call says so on a stopped device too.
pub(crate) fn parse(p: &Value) -> Result<Request, String> {
    let bundle = str_param(p, "bundle_id").or_else(|| str_param(p, "package"));
    let req = Request::new(Platform::Android, need_str(p, "setting")?, p.get("value"), opt_bool(p, "reset")?.unwrap_or(false), bundle)?;
    if let Some(b) = &req.bundle_id {
        sim_android::apps::package_name(b)?;
    }
    Ok(req)
}

/// Dispatches [`METHODS`].
pub(crate) fn call(android: &Android, d: &Device, _method: &str, p: &Value) -> Result<Value, String> {
    let req = parse(p)?;
    let api = d.avd.as_ref().and_then(|a| a.api_level());
    let adb = d.adb(android)?;
    // The restart ends the framework the UI server's UiAutomation connection is to (#4524): the
    // server is stopped as the restart is issued, marked as leaving with the framework so an open
    // `watch` follows it to the server that replaces it, and before anything waits for the new
    // locales, so that server isn't stopped in turn. A server that already ended itself, or can't
    // be asked, is as good: the read that finds it gone starts one.
    let sh = OnDevice { adb: &adb, android };
    let invalidate = || {
        let _ = adb.ui_stop_for_restart();
    };
    by_backend(p, &req, |backend| apply_invalidating(&sh, api, &req, backend, &HostClock, &invalidate))
}

/// Runs `locale` by its `backend`: native is the guest agent's change of the configuration, stock
/// adb's commands, a framework restart among them. `auto` picks inside the change
/// ([`system_locales`], [`apply_direction`]): only a change the agent couldn't make is made by the
/// restart, and the answer says which it was.
fn by_backend(p: &Value, req: &Request, apply: impl Fn(Requested) -> Result<Value, String>) -> Result<Value, String> {
    if Requested::parse(str_param(p, "backend"))? == Requested::Auto {
        return apply(Requested::Auto);
    }
    crate::backend::run(
        "locale",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (|_: &mut ()| native_check(req), |_: &mut (), ()| apply(Requested::Native)),
        (|_: &mut ()| Ok(()), |_: &mut (), ()| apply(Requested::Stock)),
    )
}

/// Whether the agent has a part in `req`.
fn native_check(req: &Request) -> Result<(), String> {
    match req.setting {
        Setting::Language | Setting::Locale | Setting::Rtl => Ok(()),
        other => Err(format!("`{}` has only the stock path (adb's commands, which apply it at once): leave out `backend`", other.name())),
    }
}

/// The device: its adb, and simee's guest agent where this host can supply it.
struct OnDevice<'a> {
    adb: &'a sim_android::apps::Adb,
    android: &'a Android,
}

impl Shell for OnDevice<'_> {
    fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
        self.adb.run(argv)
    }
    fn root_prefix(&self) -> Result<Vec<String>, String> {
        Shell::root_prefix(self.adb)
    }
    fn agent(&self, request: &Value) -> Result<Value, String> {
        sim_android::settings_agent::available(self.android)?;
        self.adb.agent_request(&|| sim_android::settings_agent::local_dex(self.android), request, self.adb.deadlines.query)
    }
}

/// [`apply`], with `invalidate` called once as soon as the framework restart has been issued and
/// accepted, before the wait for the new locales, so a call that then fails (a restart that came
/// back with the wrong locales ended the framework too) has invalidated as much as one that
/// succeeds. A restart that is refused invalidates nothing.
fn apply_invalidating(
    sh: &impl Shell,
    api: Option<u32>,
    req: &Request,
    backend: Requested,
    clock: &dyn Clock,
    invalidate: &dyn Fn(),
) -> Result<Value, String> {
    struct Watching<'a, S> {
        sh: &'a S,
        invalidate: &'a dyn Fn(),
        done: std::cell::Cell<bool>,
    }
    impl<S: Shell> Shell for Watching<'_, S> {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            let out = self.sh.run(argv)?;
            let restart = argv == cmd::restart().as_slice() || argv.ends_with(&cmd::restart_as_root());
            if restart && out.1 == Some(0) && refusal(&out.0).is_none() && !self.done.replace(true) {
                (self.invalidate)();
            }
            Ok(out)
        }
        fn root_prefix(&self) -> Result<Vec<String>, String> {
            self.sh.root_prefix()
        }
        fn agent(&self, request: &Value) -> Result<Value, String> {
            self.sh.agent(request)
        }
    }
    apply(&Watching { sh, invalidate, done: std::cell::Cell::new(false) }, api, req, backend, clock)
}

/// Runs one command that changes something; output that exited non-zero or reads as a refusal is
/// an error naming it.
fn run(sh: &impl Shell, argv: &Argv, ran: &mut Vec<String>) -> Result<String, String> {
    let line = argv.join(" ");
    let (out, code) = sh.run(argv)?;
    ran.push(line.clone());
    if let Some(why) = refusal(&out) {
        return Err(format!("`{line}` failed: {why}"));
    }
    match code {
        Some(0) => Ok(out),
        Some(n) => Err(format!("`{line}` failed (exit {n}): {}", out.trim())),
        None => Err(format!("`{line}` printed too much and was stopped")),
    }
}

/// Runs one command that reads; its output whatever it exited with (the parser decides).
fn read(sh: &impl Shell, argv: &Argv) -> Result<String, String> {
    sh.run(argv).map(|(out, _)| out)
}

fn prop(sh: &impl Shell, name: &str) -> Result<Option<String>, String> {
    read(sh, &cmd::getprop(name)).map(|out| locale::parse_prop(&out))
}

/// The device's API level: the AVD's image's, else the guest's own `ro.build.version.sdk`.
fn api_level(sh: &impl Shell, known: Option<u32>) -> Result<u32, String> {
    if let Some(api) = known {
        return Ok(api);
    }
    let out = read(sh, &cmd::getprop("ro.build.version.sdk"))?;
    out.trim().parse().map_err(|_| format!("ro.build.version.sdk is `{}`", out.trim()))
}

/// How the shell becomes root: adbd already is, `su 0` works, or neither (a Play Store image).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Root {
    Adbd,
    Su,
    None,
}

fn root(sh: &impl Shell) -> Result<Root, String> {
    if read(sh, &cmd::id())?.trim() == "0" {
        return Ok(Root::Adbd);
    }
    let mut su = vec!["su".to_owned(), "0".to_owned()];
    su.extend(cmd::id());
    Ok(if read(sh, &su)?.trim() == "0" { Root::Su } else { Root::None })
}

fn as_root(root: Root, argv: Argv) -> Option<Argv> {
    match root {
        Root::Adbd => Some(argv),
        Root::Su => Some(["su".to_owned(), "0".to_owned()].into_iter().chain(argv).collect()),
        Root::None => None,
    }
}

/// Carries out `req` and reads back what it set: {setting, value, bundle_id?, commands,
/// restarted, restart_ms?, note}. `clock` times the framework restart and waits between its reads.
fn apply(sh: &impl Shell, api: Option<u32>, req: &Request, backend: Requested, clock: &dyn Clock) -> Result<Value, String> {
    // Reading needs no particular level; a change needs the command for it.
    if req.change != Change::Read && matches!(req.setting, Setting::AppLanguage | Setting::TimeZone) {
        locale::android_gate(req.setting, api_level(sh, api)?)?;
    }
    let mut ran = Vec::new();
    let mut out =
        json!({"setting": req.setting.name(), "restarted": false, "backend_used": "stock", "note": locale::android_note(req.setting)});
    let value = match req.setting {
        Setting::Language | Setting::Locale => system_locales(sh, req, backend, &mut ran, &mut out, clock)?,
        Setting::AppLanguage => {
            let package = req.bundle_id.as_deref().ok_or("`app_language` needs `bundle_id`")?;
            let wanted = match &req.change {
                Change::Read => None,
                Change::Set(Wanted::Tags(tags)) => Some(tags.clone()),
                Change::Reset => Some(Vec::new()),
                Change::Set(other) => return Err(format!("an app's language isn't {other:?}")),
            };
            if let Some(tags) = &wanted {
                run(sh, &cmd::app_locales_set(package, tags), &mut ran)?;
            }
            let now = locale::parse_app_locales(&read(sh, &cmd::app_locales_get(package))?)?;
            if let Some(want) = wanted
                && !same(&now, &want)
            {
                return Err(format!("{package}'s locales read [{}] after setting [{}]", now.join(","), want.join(",")));
            }
            out["bundle_id"] = json!(package);
            if now.is_empty() { Value::Null } else { json!(now) }
        }
        Setting::TimeZone => {
            let wanted = match &req.change {
                Change::Read => None,
                Change::Set(Wanted::Zone(zone)) => Some(zone.clone()),
                Change::Reset => Some(boot_zone(sh)?),
                Change::Set(other) => return Err(format!("a time zone isn't {other:?}")),
            };
            if let Some(zone) = &wanted {
                run(sh, &cmd::set_timezone(zone), &mut ran)?;
            }
            let now = prop(sh, cmd::TIMEZONE_PROP)?;
            if let Some(want) = wanted
                && now.as_deref() != Some(want.as_str())
            {
                return Err(format!("{} reads {} after setting {want}", cmd::TIMEZONE_PROP, now.as_deref().unwrap_or("nothing")));
            }
            json!(now)
        }
        Setting::Rtl => {
            let wanted = match &req.change {
                Change::Read => None,
                Change::Set(Wanted::Rtl(on)) => {
                    run(sh, &cmd::rtl_put(*on), &mut ran)?;
                    run(sh, &cmd::setprop(cmd::FORCE_RTL, if *on { "1" } else { "0" }), &mut ran)?;
                    Some(Some(*on))
                }
                Change::Reset => {
                    run(sh, &cmd::rtl_delete(), &mut ran)?;
                    run(sh, &cmd::setprop(cmd::FORCE_RTL, "0"), &mut ran)?;
                    Some(None)
                }
                Change::Set(other) => return Err(format!("rtl isn't {other:?}")),
            };
            if let Some(want) = wanted {
                apply_direction(sh, want == Some(true), backend, &mut ran, &mut out, clock)?;
            }
            let now = locale::parse_rtl(&read(sh, &cmd::rtl_get())?);
            if let Some(want) = wanted
                && now != want
            {
                let show = |v: Option<bool>| v.map_or("nothing", |on| if on { "1" } else { "0" });
                return Err(format!("{} reads {} after setting {}", cmd::FORCE_RTL, show(now), show(want)));
            }
            json!(now)
        }
        Setting::HourCycle => {
            let wanted = match &req.change {
                Change::Read => None,
                Change::Set(Wanted::Hours(hours)) => {
                    run(sh, &cmd::hours_put(hours), &mut ran)?;
                    Some(Some(*hours))
                }
                Change::Reset => {
                    run(sh, &cmd::hours_delete(), &mut ran)?;
                    Some(None)
                }
                Change::Set(other) => return Err(format!("the clock isn't {other:?}")),
            };
            let now = locale::parse_hours(&read(sh, &cmd::hours_get())?);
            if let Some(want) = wanted
                && now != want
            {
                let show = |v: Option<&'static str>| v.unwrap_or("nothing");
                return Err(format!("{} reads {} after setting {}", cmd::TIME_12_24, show(now), show(want)));
            }
            json!(now)
        }
    };
    out["value"] = value;
    out["commands"] = json!(ran);
    Ok(out)
}

fn same(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.eq_ignore_ascii_case(y))
}

/// The zone the emulator gave the guest at boot (the host's), which a reset puts back.
fn boot_zone(sh: &impl Shell) -> Result<String, String> {
    for name in cmd::BOOT_ZONE_PROPS {
        if let Some(zone) = prop(sh, name)? {
            return Ok(zone);
        }
    }
    Err("the emulator gave this device no time zone at boot (qemu.timezone), so there is none to put back: set one with `value`".into())
}

/// How long the configuration gets to read back what the agent put in force.
const AGENT_SETTLE: Duration = Duration::from_secs(2);

/// Has simee's guest agent put `want` in force, and waits until the configuration reads it: that
/// configuration, or why a restart is needed.
fn by_agent(sh: &impl Shell, want: &[String], store: bool, clock: &dyn Clock) -> Result<locale::Config, String> {
    sh.agent(&cmd::locales_request(want, store))?;
    let deadline = clock.now() + AGENT_SETTLE;
    loop {
        match locale::parse_config(&read(sh, &cmd::get_config())?) {
            Some(config) if locale::config_has(Some(&config), want) => return Ok(config),
            now if clock.now() >= deadline => {
                let now = now.map_or_else(|| "nothing".to_owned(), |c| c.locales.join(","));
                return Err(format!("the agent set them, but the locales in force read {now}"));
            }
            _ => clock.sleep(WRITTEN_POLL),
        }
    }
}

/// `language` and `locale`: the stored system locales, then, when the configuration in force isn't
/// what was asked for, the guest agent's change of it, or a framework restart where the agent
/// can't. Returns the locales in force.
fn system_locales(
    sh: &impl Shell,
    req: &Request,
    backend: Requested,
    ran: &mut Vec<String>,
    out: &mut Value,
    clock: &dyn Clock,
) -> Result<Value, String> {
    // A change takes the settings file's write time first: the framework restart below must wait
    // until the provider has written the change, or the restarted framework reads the old list.
    let mut written = None;
    let wanted = match &req.change {
        Change::Read => None,
        Change::Set(Wanted::Tags(tags)) => {
            let root = root(sh)?;
            written = Some(Written { root, stamp: stamp(sh, root)?, at: clock.now() });
            run(sh, &cmd::system_locales_put(tags), ran)?;
            // persist.sys.locale too, when the shell can be root: what native code and the next
            // boot's early stages read (the framework rewrites it from the setting otherwise).
            // The first tag only: the framework keeps one tag there (zygote passes it as
            // -Duser.locale); the whole list lives in the `system_locales` setting written above.
            if let Some(set) = as_root(root, cmd::setprop(cmd::LOCALE_PROP, &tags[0])) {
                run(sh, &set, ran)?;
            }
            Some(tags.clone())
        }
        Change::Reset => {
            let root = root(sh)?;
            written = Some(Written { root, stamp: stamp(sh, root)?, at: clock.now() });
            run(sh, &cmd::system_locales_delete(), ran)?;
            if let Some(clear) = as_root(root, cmd::setprop(cmd::LOCALE_PROP, "")) {
                run(sh, &clear, ran)?;
            }
            let (persist, product) = (prop(sh, cmd::LOCALE_PROP)?, prop(sh, cmd::PRODUCT_LOCALE_PROP)?);
            Some(locale::default_locales(persist.as_deref(), product.as_deref()))
        }
        Change::Set(other) => return Err(format!("the system locales aren't {other:?}")),
    };
    let mut config = locale::parse_config(&read(sh, &cmd::get_config())?);
    if let Some(want) = &wanted
        && !want.is_empty()
        && !locale::config_has(config.as_ref(), want)
        && backend != Requested::Stock
    {
        match by_agent(sh, want, req.change != Change::Reset, clock) {
            Ok(now) => {
                config = Some(now);
                out["backend_used"] = json!("native");
                // The framework writes the setting with every such change: a reset leaves none.
                if req.change == Change::Reset {
                    run(sh, &cmd::system_locales_delete(), ran)?;
                }
                out["note"] = json!(format!("{}; {}", locale::android_note(req.setting), IN_FORCE));
            }
            Err(why) if backend == Requested::Native => {
                return Err(format!("{why}; the languages are stored, and in force after the device restarts or with `backend: stock`"));
            }
            Err(why) => {
                out["fallback_reason"] = json!(format!("native failed: {why}"));
                config = None;
            }
        }
    }
    if let Some(want) = &wanted
        && !want.is_empty()
        && !locale::config_has(config.as_ref(), want)
    {
        if let Some(w) = &written {
            wait_written(sh, w, clock)?;
        }
        // `restart_ms` is timed from the restart command itself: the wait for the settings write
        // before it isn't the restart's, and the UI server's stop after it (`apply_invalidating`)
        // happens while the framework restarts, so it is inside it, not subtracted from it.
        let started = clock.now();
        restart(sh, ran)?;
        config = Some(wait_restarted(sh, req.setting, started, out, clock, &|c| locale::config_has(c, want), &|now| {
            let now = now.map_or_else(|| "nothing (the framework isn't back)".to_owned(), |c| c.locales.join(","));
            format!("its locales read {now} after {}s, not {}", RESTART_TIMEOUT.as_secs(), want.join(","))
        })?);
    }
    let config = config.ok_or("`am get-config` printed no configuration")?;
    Ok(match req.setting {
        Setting::Locale => config.locales.first().map_or(Value::Null, |t| json!(t)),
        _ => json!(config.locales),
    })
}

/// Waits, after the framework restart issued at `started`, until `ok` says the configuration in
/// force is the wanted one, then until apps open again; `out` says what it cost. `wrong` says what a configuration that never
/// became the wanted one reads.
fn wait_restarted(
    sh: &impl Shell,
    setting: Setting,
    started: Instant,
    out: &mut Value,
    clock: &dyn Clock,
    ok: &dyn Fn(Option<&locale::Config>) -> bool,
    wrong: &dyn Fn(Option<&locale::Config>) -> String,
) -> Result<locale::Config, String> {
    // A deadline on the clock, not a count of reads: each read is an adb round trip, which a
    // loaded host or a restarting framework can make slow.
    let deadline = clock.now() + RESTART_TIMEOUT;
    let config = loop {
        clock.sleep(RESTART_POLL);
        match locale::parse_config(&read(sh, &cmd::get_config())?) {
            Some(config) if ok(Some(&config)) => break config,
            now if clock.now() >= deadline => return Err(format!("the framework restarted but {}", wrong(now.as_ref()))),
            _ => {}
        }
    };
    // The configuration is back seconds before the framework can start anything (#4866).
    let ms = clock.now().saturating_duration_since(started).as_millis();
    let ready_by = clock.now() + LAUNCH_TIMEOUT;
    while !can_launch(sh)? {
        if clock.now() >= ready_by {
            out["warning"] = json!(NOT_READY);
            break;
        }
        clock.sleep(RESTART_POLL);
    }
    out["restarted"] = json!(true);
    out["restart_ms"] = json!(ms);
    out["note"] = json!(format!("{}; {}", locale::android_note(setting), locale::restart_note(ms)));
    Ok(config)
}

/// Brings the layout direction in force in line with `debug.force_rtl`, which on its own moves
/// nothing (#164): Android works the direction out only when its configuration gets locales.
/// simee's guest agent hands it its own again, as Developer options does; without the agent the
/// framework is restarted, which reads the setting as it starts. Where neither can be done, the
/// result warns that the setting isn't in force.
fn apply_direction(
    sh: &impl Shell,
    force: bool,
    backend: Requested,
    ran: &mut Vec<String>,
    out: &mut Value,
    clock: &dyn Clock,
) -> Result<(), String> {
    let config = || read(sh, &cmd::get_config()).map(|c| locale::parse_config(&c));
    let right = |c: Option<&locale::Config>| c.is_some_and(|c| c.rtl == (force || c.locales.first().is_some_and(|t| locale::is_rtl(t))));
    let asked = if backend == Requested::Stock { Err("`backend: stock`".to_owned()) } else { sh.agent(&cmd::direction_request()) };
    let no_agent = match asked {
        Ok(_) if right(config()?.as_ref()) => {
            out["backend_used"] = json!("native");
            return Ok(());
        }
        Ok(reply) => format!("the direction in force didn't follow (the agent answered {reply})"),
        Err(e) => e,
    };
    if right(config()?.as_ref()) {
        return Ok(());
    }
    if backend == Requested::Native {
        return Err(format!("stored, but not in force: {no_agent}"));
    }
    if backend == Requested::Auto {
        out["fallback_reason"] = json!(format!("native failed: {no_agent}"));
    }
    // The provider's longest delay before it writes the setting, or the restart loses it (#4183).
    wait_written(sh, &Written { root: Root::None, stamp: None, at: clock.now() }, clock)?;
    let started = clock.now();
    if let Err(e) = restart(sh, ran) {
        // Nothing else to try: the framework reads the stored setting when it next starts.
        out["warning"] = json!(format!("stored, but not in force until the device restarts: {no_agent}; {e}"));
        return Ok(());
    }
    wait_restarted(sh, Setting::Rtl, started, out, clock, &right, &|now| {
        let now = now.map_or("nothing (the framework isn't back)", |c| if c.rtl { "right to left" } else { "left to right" });
        format!("its layout direction reads {now} after {}s", RESTART_TIMEOUT.as_secs())
    })
    .map(drop)
}

/// Whether the framework resolves and starts activities again after its restart: the user is
/// unlocked (before that only direct-boot aware apps exist to the package manager) and Home resolves to the
/// real launcher, not Settings' stand-in for the time before it.
fn can_launch(sh: &impl Shell) -> Result<bool, String> {
    let unlocked = read(sh, &cmd::user_state())?;
    if !unlocked.trim().starts_with("RUNNING_UNLOCKED") {
        return Ok(false);
    }
    Ok(cmd::has_launcher(&read(sh, &cmd::resolve_home())?))
}

/// The settings file's write time before a change to `system_locales`, and when it was taken.
struct Written {
    root: Root,
    stamp: Option<String>,
    at: Instant,
}

/// The settings file's write time, as root; `None` when the shell can't be root or `stat` fails.
fn stamp(sh: &impl Shell, root: Root) -> Result<Option<String>, String> {
    match as_root(root, cmd::settings_stamp()) {
        Some(argv) => read(sh, &argv).map(|out| locale::parse_stamp(&out)),
        None => Ok(None),
    }
}

/// How often the settings file's write time is read while waiting for the provider to write.
const WRITTEN_POLL: Duration = Duration::from_millis(100);

/// Waits until the settings provider has written the change to its file, so the framework
/// restart that follows can't lose it (#4183): the provider keeps a change in memory for up to
/// [`cmd::SETTINGS_WRITE_MAX`] before it writes, and a restart within that time starts the
/// framework from the file's old list. As root that is the file's write time moving; otherwise
/// (or when it doesn't move) the provider's longest delay, counted from the change.
fn wait_written(sh: &impl Shell, w: &Written, clock: &dyn Clock) -> Result<(), String> {
    let deadline = w.at + cmd::SETTINGS_WRITE_MAX;
    if let Some(before) = &w.stamp {
        while clock.now() < deadline {
            if stamp(sh, w.root)?.is_some_and(|now| now != *before) {
                return Ok(());
            }
            clock.sleep(WRITTEN_POLL);
        }
        return Ok(());
    }
    let now = clock.now();
    if now < deadline {
        clock.sleep(deadline - now);
    }
    Ok(())
}

/// Restarts the framework: `am restart`, or as root `setprop ctl.restart zygote` when it is refused.
fn restart(sh: &impl Shell, ran: &mut Vec<String>) -> Result<(), String> {
    let refused = match run(sh, &cmd::restart(), ran) {
        Ok(_) => return Ok(()),
        Err(e) => e,
    };
    match as_root(root(sh)?, cmd::restart_as_root()) {
        Some(argv) => run(sh, &argv, ran).map(drop),
        None => Err(format!("{refused}, and the shell can't be root to restart the framework another way")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;

    /// A guest that keeps what each command changes and answers reads the way the real tools print.
    struct Guest {
        log: RefCell<Vec<String>>,
        state: RefCell<BTreeMap<String, String>>,
        /// The locales in force: the stored ones are taken on a restart.
        running: RefCell<String>,
        /// Reads of the configuration that fail after a restart, as while system_server is down.
        down: Cell<u32>,
        /// Reads of the user's state until apps can be opened after a restart.
        starting: Cell<u32>,
        root: bool,
        refuse_restart: bool,
        /// Whether simee's guest agent answers, and whether right-to-left is forced in the configuration in
        /// force: `debug.force_rtl` gets there through the agent or a restart, never by itself (#164).
        agent: bool,
        /// Whether the agent can put locales in force, so that nothing restarts.
        sets_locales: bool,
        forced: Cell<bool>,
        /// The settings provider's file: the `system_locales` it holds, how many times it was
        /// written, and how many reads of its write time a change waits in memory before it is
        /// written (0: at once). A restart drops what wasn't written, as on a device (#4183).
        disk: RefCell<Option<String>>,
        writes: Cell<u32>,
        lazy: u32,
        pending: Cell<Option<u32>>,
    }

    impl Default for Guest {
        fn default() -> Guest {
            let state = [("ro.product.locale", "en-US"), ("ro.boot.qemu.timezone", "America/Los_Angeles")];
            Guest {
                log: RefCell::default(),
                state: RefCell::new(state.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()),
                running: RefCell::new("en-rUS".into()),
                down: Cell::new(0),
                starting: Cell::new(0),
                root: false,
                refuse_restart: false,
                agent: true,
                sets_locales: false,
                forced: Cell::new(false),
                disk: RefCell::default(),
                writes: Cell::new(0),
                lazy: 0,
                pending: Cell::new(None),
            }
        }
    }

    impl Guest {
        fn get(&self, key: &str) -> Option<String> {
            self.state.borrow().get(key).cloned()
        }
        fn set(&self, key: &str, value: Option<&str>) {
            let mut s = self.state.borrow_mut();
            match value {
                Some(v) if !v.is_empty() => s.insert(key.to_owned(), v.to_owned()),
                _ => s.remove(key),
            };
        }
        /// A change to `system_locales` in the provider's memory, written now or later.
        fn changed(&self) {
            if self.lazy == 0 {
                self.write();
            } else {
                self.pending.set(Some(self.lazy));
            }
        }
        fn write(&self) {
            *self.disk.borrow_mut() = self.get("system_locales");
            self.writes.set(self.writes.get() + 1);
            self.pending.set(None);
        }
        fn configured(&self) {
            self.forced.set(self.get("prop:debug.force_rtl").as_deref() == Some("1"));
        }
        fn restarted(&self) {
            self.configured();
            // The provider starts again from its file: a change not written yet is gone.
            self.pending.set(None);
            let disk = self.disk.borrow().clone();
            self.set("system:system_locales", disk.as_deref());
            self.set("system_locales", disk.as_deref());
            let tags = self.get("system_locales").or_else(|| self.get("persist.sys.locale")).or_else(|| self.get("ro.product.locale"));
            *self.running.borrow_mut() = Self::qualifiers(&tags.unwrap_or_default());
            self.down.set(3);
            self.starting.set(3);
        }
        /// `tags` as `am get-config` prints them.
        fn qualifiers(tags: &str) -> String {
            let quals: Vec<String> = locale::split_tags(tags)
                .iter()
                .map(|t| match t.split_once('-') {
                    Some((l, r)) => format!("{l}-r{r}"),
                    None => t.clone(),
                })
                .collect();
            quals.join(",")
        }
    }

    impl Shell for Guest {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            let line = argv.join(" ");
            self.log.borrow_mut().push(line.clone());
            let w: Vec<&str> = argv.iter().map(String::as_str).collect();
            let (w, as_root) = match w.as_slice() {
                ["su", "0", rest @ ..] if self.root => (rest.to_vec(), true),
                ["su", ..] => return Ok(("su: not found\n".into(), Some(127))),
                _ => (w, false),
            };
            let out = match w.as_slice() {
                ["id", "-u"] => if as_root { "0\n" } else { "2000\n" }.to_owned(),
                ["stat", "-c", "%y", "/data/system/users/0/settings_system.xml"] if !as_root => {
                    return Ok(("stat: '/data/system/users/0/settings_system.xml': Permission denied\n".into(), Some(1)));
                }
                ["stat", "-c", "%y", "/data/system/users/0/settings_system.xml"] => {
                    match self.pending.get() {
                        Some(n) if n <= 1 => self.write(),
                        Some(n) => self.pending.set(Some(n - 1)),
                        None => {}
                    }
                    format!("2026-12-15 01:00:{:02}.000000000 -0600\n", self.writes.get())
                }
                ["getprop", name] => format!("{}\n", self.get(name).unwrap_or_default()),
                ["setprop", "debug.force_rtl", v] => {
                    self.set("prop:debug.force_rtl", Some(v));
                    String::new()
                }
                ["setprop", name, _] if !as_root => return Ok((format!("Failed to set property '{name}'\n"), Some(1))),
                ["setprop", "ctl.restart", "zygote"] => {
                    self.restarted();
                    String::new()
                }
                ["setprop", name, v] => {
                    self.set(name, Some(v));
                    String::new()
                }
                ["am", "get-config"] => {
                    if self.down.get() > 0 {
                        self.down.set(self.down.get() - 1);
                        return Ok(("cmd: Can't find service: activity\n".into(), Some(20)));
                    }
                    let dir = if self.forced.get() || self.running.borrow().starts_with("ar") { "ldrtl" } else { "ldltr" };
                    format!("config: mcc310-mnc260-{}-{dir}-sw411dp-w411dp-h842dp-normal-long-port-finger-v34\n", self.running.borrow())
                }
                // The user unlocks, then the launcher answers, one read each after the configuration.
                ["am", "get-started-user-state", "0"] => {
                    self.starting.set(self.starting.get().saturating_sub(1));
                    if self.starting.get() > 1 { "RUNNING_LOCKED\n" } else { "RUNNING_UNLOCKED\n" }.into()
                }
                ["cmd", "package", "resolve-activity", ..] => match self.starting.get() {
                    0 => "priority=0 preferredOrder=0 match=0x108000 specificIndex=-1 isDefault=true\ncom.android.launcher3/.uioverrides.QuickstepLauncher\n",
                    _ => "priority=-1000 preferredOrder=0 match=0x108000 specificIndex=-1 isDefault=true\ncom.android.settings/.FallbackHome\n",
                }
                .into(),
                ["am", "restart"] if self.refuse_restart => "Security exception: Permission Denial: restart()\n".into(),
                ["am", "restart"] => {
                    self.restarted();
                    String::new()
                }
                ["settings", "get", ns, key] => self.get(&format!("{ns}:{key}")).unwrap_or("null".into()) + "\n",
                ["settings", "put", ns, key, v] => {
                    self.set(&format!("{ns}:{key}"), Some(v));
                    if *key == "system_locales" {
                        self.set("system_locales", Some(v));
                        self.changed();
                    }
                    String::new()
                }
                ["settings", "delete", ns, key] => {
                    self.set(&format!("{ns}:{key}"), None);
                    if *key == "system_locales" {
                        self.set("system_locales", None);
                        self.changed();
                    }
                    "Deleted 1 rows\n".into()
                }
                ["cmd", "locale", "set-app-locales", "com.example.app", rest @ ..] => {
                    self.set("app", rest.get(1).copied());
                    String::new()
                }
                ["cmd", "locale", "set-app-locales", pkg, ..] => format!("Unknown package name {pkg}\n"),
                ["cmd", "locale", "get-app-locales", pkg] => {
                    format!("Locales for {pkg} for user 0 are [{}]\n", self.get("app").unwrap_or_default())
                }
                ["cmd", "alarm", "set-timezone", zone] if zone.contains('/') || *zone == "UTC" => {
                    self.set("persist.sys.timezone", Some(zone));
                    String::new()
                }
                ["cmd", "alarm", "set-timezone", zone] => {
                    format!("Exception occurred while executing 'set-timezone':\njava.lang.IllegalArgumentException: {zone}\n")
                }
                _ => return Ok((format!("fake guest: {line}\n"), Some(1))),
            };
            Ok((out, Some(0)))
        }
        fn agent(&self, request: &Value) -> Result<Value, String> {
            if !self.agent {
                return Err("no d8".into());
            }
            assert_eq!(request["op"], "direction");
            if let Some(tags) = request["locales"].as_str() {
                if !self.sets_locales {
                    return Err("direction: java.lang.SecurityException".into());
                }
                *self.running.borrow_mut() = Self::qualifiers(tags);
                self.set("system:system_locales", Some(tags));
                return Ok(json!({"ok": true, "rtl": false}));
            }
            self.configured();
            Ok(json!({"ok": true, "rtl": self.forced.get()}))
        }
    }

    /// A clock that moves only when the code sleeps or a test's shell takes time.
    struct Fake(Cell<Instant>);

    impl Default for Fake {
        fn default() -> Self {
            Fake(Cell::new(Instant::now()))
        }
    }

    impl Fake {
        fn advance(&self, d: Duration) {
            self.0.set(self.0.get() + d);
        }
    }

    impl Clock for Fake {
        fn now(&self) -> Instant {
            self.0.get()
        }
        fn sleep(&self, d: Duration) {
            self.advance(d);
        }
    }

    fn go(g: &Guest, api: u32, p: Value) -> Result<Value, String> {
        apply(g, Some(api), &parse(&p)?, Requested::Auto, &Fake::default())
    }

    #[test]
    fn locale_is_on_both_platforms() {
        assert_eq!(crate::platforms("locale"), Platform::ALL);
    }

    #[test]
    fn the_device_language_restarts_the_framework_only_when_it_is_not_in_force() {
        let g = Guest::default();
        let read = go(&g, 34, json!({"setting": "language"})).expect("read");
        assert_eq!(
            (read["value"].clone(), read["restarted"].clone(), read["commands"].clone()),
            (json!(["en-US"]), json!(false), json!([]))
        );

        let set = go(&g, 34, json!({"setting": "language", "value": "fr-FR,en-US"})).expect("set");
        assert_eq!(set["value"], json!(["fr-FR", "en-US"]));
        assert_eq!(set["commands"], json!(["settings put system system_locales fr-FR,en-US", "am restart"]));
        assert_eq!(set["restarted"], true);
        assert!(set["restart_ms"].is_u64(), "{set}");
        assert!(set["note"].as_str().expect("note").contains("every app was stopped"), "{set}");
        assert!(g.log.borrow().iter().filter(|l| *l == "am get-config").count() > 3, "it waits for the framework to come back");

        // The same again: already in force, so no restart.
        let again = go(&g, 34, json!({"setting": "language", "value": "fr-fr,en-us"})).expect("again");
        assert_eq!((again["restarted"].clone(), again.get("restart_ms")), (json!(false), None));

        let locale = go(&g, 34, json!({"setting": "locale"})).expect("locale");
        assert_eq!(locale["value"], "fr-FR");

        let reset = go(&g, 34, json!({"setting": "locale", "reset": true})).expect("reset");
        assert_eq!(reset["value"], "en-US", "the image's own locale");
        assert_eq!(reset["commands"], json!(["settings delete system system_locales", "am restart"]));
    }

    /// #5160: as Settings does it. Nothing restarts, so no app stops and nothing is invalidated.
    #[test]
    fn the_agent_puts_the_language_in_force_without_a_restart() {
        let g = Guest { sets_locales: true, ..Guest::default() };
        let run = |p: Value| {
            let gone = || panic!("the UI server lives on");
            apply_invalidating(&g, Some(34), &parse(&p).expect("req"), Requested::Auto, &Fake::default(), &gone).expect("applied")
        };
        let set = run(json!({"setting": "language", "value": "fr-FR,en-US"}));
        assert_eq!((set["value"].clone(), set["restarted"].clone()), (json!(["fr-FR", "en-US"]), json!(false)));
        assert_eq!(set["commands"], json!(["settings put system system_locales fr-FR,en-US"]));
        assert!(set["note"].as_str().is_some_and(|n| n.contains("keep running")), "{set}");
        let reset = run(json!({"setting": "language", "reset": true}));
        assert_eq!((reset["value"].clone(), reset["restarted"].clone()), (json!(["en-US"]), json!(false)));
        assert_eq!(g.get("system:system_locales"), None, "the framework's own write of it is gone too");
        // An agent that can't: the restart, and why.
        let set = go(&Guest::default(), 34, json!({"setting": "language", "value": "fr-FR"})).expect("set");
        assert_eq!(set["restarted"], true);
        assert!(set["fallback_reason"].as_str().is_some_and(|w| w.contains("SecurityException")), "{set}");
    }

    /// Stock restarts the framework though the agent could do it, and comes to the same locales;
    /// native never restarts, and says so where it has no part.
    #[test]
    fn each_backend_changes_the_language_its_own_way() {
        let by = |g: &Guest, p: Value| {
            let req = parse(&p).expect("req");
            by_backend(&p, &req, |b| apply(g, Some(34), &req, b, &Fake::default()))
        };
        let to = |backend: &str| json!({"setting": "language", "value": "fr-FR,en-US", "backend": backend});
        let able = || Guest { sets_locales: true, ..Guest::default() };
        let got = |backend: &str| {
            let out = by(&able(), to(backend)).expect(backend);
            (out["value"].clone(), out["restarted"] == true, out["backend_used"].clone())
        };
        let want = json!(["fr-FR", "en-US"]);
        assert_eq!(got("native"), (want.clone(), false, json!("native")));
        assert_eq!(got("auto"), (want.clone(), false, json!("native")));
        assert_eq!(got("stock"), (want, true, json!("stock")));
        let unable = Guest::default();
        assert!(by(&unable, to("native")).expect_err("no restart").contains("backend: stock"));
        assert!(!unable.log.borrow().iter().any(|l| l == "am restart"));
        assert!(by(&able(), json!({"setting": "time_zone", "backend": "native"})).expect_err("adb only").contains("only the stock path"));
    }

    #[test]
    fn with_root_the_locale_property_is_set_and_a_refused_restart_goes_through_init() {
        let g = Guest { root: true, refuse_restart: true, ..Guest::default() };
        let set = go(&g, 34, json!({"setting": "language", "value": "de-DE"})).expect("set");
        assert_eq!(
            set["commands"],
            json!([
                "settings put system system_locales de-DE",
                "su 0 setprop persist.sys.locale de-DE",
                "am restart",
                "su 0 setprop ctl.restart zygote"
            ])
        );
        assert_eq!(g.get("persist.sys.locale").as_deref(), Some("de-DE"));
        let reset = go(&g, 34, json!({"setting": "language", "reset": true})).expect("reset");
        assert_eq!(reset["value"], json!(["en-US"]));
        assert_eq!(g.get("persist.sys.locale"), None);

        let e = go(&Guest { refuse_restart: true, ..Guest::default() }, 34, json!({"setting": "language", "value": "de"}));
        assert!(e.expect_err("no root").contains("the shell can't be root"));
    }

    /// A list keeps its first tag in the property and all of it in the setting, and is read back
    /// from the running configuration after the restart (#4183).
    #[test]
    fn a_locale_list_is_stored_by_the_framework_and_read_back_from_the_running_configuration() {
        let g = Guest { root: true, ..Guest::default() };
        let set = go(&g, 34, json!({"setting": "language", "value": "de-DE,en-US"})).expect("set");
        assert_eq!(
            set["commands"],
            json!(["settings put system system_locales de-DE,en-US", "su 0 setprop persist.sys.locale de-DE", "am restart"])
        );
        assert_eq!(g.get("persist.sys.locale").as_deref(), Some("de-DE"));
        assert_eq!(set["value"], json!(["de-DE", "en-US"]), "what `am get-config` reads after the restart");
        assert_eq!(*g.running.borrow(), "de-rDE,en-rUS");
        let again = go(&g, 34, json!({"setting": "language", "value": "de-DE,en-US"})).expect("again");
        assert_eq!(again["restarted"], false);
        let reset = go(&g, 34, json!({"setting": "language", "reset": true})).expect("reset");
        assert_eq!(reset["value"], json!(["en-US"]));
        assert_eq!(*g.running.borrow(), "en-rUS", "the device left German too, not only the report");
    }

    /// The settings provider writes a change to its file a moment after it answers; a framework
    /// restart before that starts from the file's old list, so a list after another list never
    /// took and a reset left the device in the old language (#4183, seen on android-36). The
    /// restart waits for the file's write time to move.
    #[test]
    fn the_restart_waits_until_the_settings_provider_has_written_the_change() {
        let g = Guest { root: true, lazy: 3, ..Guest::default() };
        let clock = Fake::default();
        let req = |p: Value| parse(&p).expect("req");
        let fr = apply(&g, Some(36), &req(json!({"setting": "language", "value": "fr-FR,en-US"})), Requested::Auto, &clock).expect("fr");
        assert_eq!(fr["value"], json!(["fr-FR", "en-US"]));
        assert_eq!(g.disk.borrow().as_deref(), Some("fr-FR,en-US"), "written before the restart");

        let start = clock.now();
        let de = apply(&g, Some(36), &req(json!({"setting": "language", "value": "de-DE,en-US"})), Requested::Auto, &clock).expect("de");
        assert_eq!(de["value"], json!(["de-DE", "en-US"]));
        assert_eq!(*g.running.borrow(), "de-rDE,en-rUS");
        assert!(
            clock.now() - start < cmd::SETTINGS_WRITE_MAX + Duration::from_secs(1),
            "it saw the write and didn't wait out the longest delay"
        );
        assert!(g.log.borrow().iter().any(|l| l == "su 0 stat -c %y /data/system/users/0/settings_system.xml"));

        let reset = apply(&g, Some(36), &req(json!({"setting": "language", "reset": true})), Requested::Auto, &clock).expect("reset");
        assert_eq!(reset["value"], json!(["en-US"]));
        assert_eq!(*g.running.borrow(), "en-rUS", "the device left German too, not only the report");
        assert_eq!(*g.disk.borrow(), None);
    }

    /// A provider whose file never moves (the setting already held the value) costs its longest
    /// write delay, then the restart goes ahead.
    #[test]
    fn a_settings_file_that_never_moves_waits_out_the_longest_write_delay() {
        let g = Guest { root: true, lazy: u32::MAX, ..Guest::default() };
        let clock = Fake::default();
        let start = clock.now();
        let set = apply(&g, Some(36), &parse(&json!({"setting": "language", "value": "ja-JP"})).expect("req"), Requested::Auto, &clock)
            .expect("set");
        assert_eq!(set["value"], json!(["ja-JP"]), "persist.sys.locale carries one tag through the restart");
        assert!(clock.now() - start >= cmd::SETTINGS_WRITE_MAX);
        assert!(set["restart_ms"].as_u64().expect("restart_ms") < 2500, "the wait before the restart command isn't the restart's: {set}");
    }

    /// #4565: `restart_ms` is timed from the restart command, so the UI server's stop (which runs
    /// while the framework restarts) is inside it. It was once subtracted, which read short by the
    /// whole stop whenever the restart outlasted it.
    #[test]
    fn restart_ms_is_timed_from_the_restart_command() {
        let req = parse(&json!({"setting": "language", "value": "fr-FR"})).expect("req");
        let ms = |stop: Duration| {
            let clock = Fake::default();
            let out = apply_invalidating(&Guest::default(), Some(34), &req, Requested::Auto, &clock, &|| clock.advance(stop)).expect("set");
            out["restart_ms"].as_u64().expect("restart_ms")
        };
        let alone = ms(Duration::ZERO);
        assert!(alone < 7000, "the restart alone is quick on a fake clock: {alone}");
        assert_eq!(ms(Duration::from_secs(7)), alone + 7000, "a 7 s stop is part of the restart's time");
    }

    #[test]
    fn a_framework_that_never_comes_back_with_the_locales_is_an_error() {
        // `am restart` here leaves the framework down for good.
        struct Stuck(Guest);
        impl Shell for Stuck {
            fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
                let out = self.0.run(argv);
                if argv.join(" ") == "am restart" {
                    self.0.down.set(u32::MAX);
                }
                out
            }
        }
        let g = Stuck(Guest::default());
        let e =
            apply(&g, Some(34), &parse(&json!({"setting": "language", "value": "ja-JP"})).expect("req"), Requested::Auto, &Fake::default());
        assert_eq!(e, Err("the framework restarted but its locales read nothing (the framework isn't back) after 90s, not ja-JP".into()));
    }

    /// #4866: the configuration is back seconds before apps can be opened. The call waits for that,
    /// and one that never comes (a device locked by a PIN) is a warning, not a failed change.
    #[test]
    fn it_answers_once_apps_can_be_opened_again() {
        struct Locked(Guest);
        impl Shell for Locked {
            fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
                if argv.get(1).is_some_and(|a| a == "get-started-user-state") {
                    return Ok(("RUNNING_LOCKED\n".into(), Some(0)));
                }
                self.0.run(argv)
            }
        }
        let req = parse(&json!({"setting": "language", "value": "fr-FR"})).expect("req");
        let g = Guest::default();
        let set = apply(&g, Some(34), &req, Requested::Auto, &Fake::default()).expect("set");
        assert_eq!(set.get("warning"), None);
        assert_eq!(g.starting.get(), 0, "asked until the launcher answered");
        let clock = Fake::default();
        let start = clock.now();
        let set = apply(&Locked(Guest::default()), Some(34), &req, Requested::Auto, &clock).expect("set");
        assert!(set["warning"].as_str().is_some_and(|w| w.contains("PIN")), "{set}");
        assert_eq!(set["value"], json!(["fr-FR"]));
        assert!(clock.now() - start < LAUNCH_TIMEOUT + cmd::SETTINGS_WRITE_MAX + Duration::from_secs(5));
    }

    /// The restart's limit is 90 s of time, not a number of reads: with each `am get-config` an
    /// adb round trip of a second, it gives up after 90 s, not after 180 reads (270 s).
    #[test]
    fn the_restart_limit_is_time_with_slow_reads() {
        struct Slow<'a> {
            guest: Guest,
            clock: &'a Fake,
            reads: Cell<u32>,
        }
        impl Shell for Slow<'_> {
            fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
                let out = self.guest.run(argv);
                match argv.join(" ").as_str() {
                    "am restart" => self.guest.down.set(u32::MAX),
                    "am get-config" => {
                        self.clock.advance(Duration::from_secs(1));
                        self.reads.set(self.reads.get() + 1);
                    }
                    _ => {}
                }
                out
            }
        }
        let clock = Fake::default();
        let start = clock.now();
        let g = Slow { guest: Guest::default(), clock: &clock, reads: Cell::new(0) };
        let e = apply(&g, Some(34), &parse(&json!({"setting": "language", "value": "ja-JP"})).expect("req"), Requested::Auto, &clock);
        assert!(e.expect_err("stuck").contains("after 90s"));
        let took = clock.now() - start;
        // Before the restart, the settings provider's longest write delay: this shell can't be
        // root to see the file written (#4183).
        let limit = RESTART_TIMEOUT + cmd::SETTINGS_WRITE_MAX;
        assert!(took >= limit && took < limit + Duration::from_secs(3), "{took:?}");
        // One read before the restart, then one per 1.5 s (a 0.5 s wait and a 1 s read).
        assert_eq!(g.reads.get(), 1 + 60);
    }

    /// A shell behind a reference, for a test that picks its guest at run time.
    struct Dyn<'a>(&'a dyn Shell);
    impl Shell for Dyn<'_> {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            self.0.run(argv)
        }
        fn root_prefix(&self) -> Result<Vec<String>, String> {
            self.0.root_prefix()
        }
    }

    /// #4524: the UI server is invalidated whenever the framework restart ran, whether the call
    /// then succeeded or not, and never when nothing was restarted.
    #[test]
    fn the_ui_server_is_invalidated_whenever_the_framework_restart_ran() {
        let invalidated = Cell::new(0);
        let go_with = |g: &dyn Shell, p: Value, clock: &Fake| {
            invalidated.set(0);
            let out = apply_invalidating(&Dyn(g), Some(34), &parse(&p).expect("req"), Requested::Auto, clock, &|| {
                invalidated.set(invalidated.get() + 1)
            });
            (out, invalidated.get())
        };
        let go = |g: &Guest, p: Value, clock: &Fake| go_with(g, p, clock);
        let (out, n) = go(&Guest::default(), json!({"setting": "language", "value": "ja-JP"}), &Fake::default());
        assert_eq!((out.expect("set")["restarted"].clone(), n), (json!(true), 1));
        // Already in force: no restart, nothing to invalidate.
        let g = Guest::default();
        assert!(go(&g, json!({"setting": "language", "value": "ja-JP"}), &Fake::default()).0.is_ok());
        let (out, n) = go(&g, json!({"setting": "language", "value": "ja-JP"}), &Fake::default());
        assert_eq!((out.expect("again")["restarted"].clone(), n), (json!(false), 0));
        let (out, n) = go(&Guest::default(), json!({"setting": "language"}), &Fake::default());
        assert_eq!((out.is_ok(), n), (true, 0));
        // A restart whose framework never comes back with the locales: the call fails, the server goes.
        struct Stuck(Guest);
        impl Shell for Stuck {
            fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
                let out = self.0.run(argv);
                if argv.join(" ") == "am restart" {
                    self.0.down.set(u32::MAX);
                }
                out
            }
        }
        let g = Stuck(Guest::default());
        let (out, n) = go_with(&g, json!({"setting": "language", "value": "ja-JP"}), &Fake::default());
        assert!(out.is_err(), "{out:?}");
        assert_eq!(n, 1, "the restart ran");
        // A restart `am` refused and root ran instead.
        let g = Guest { root: true, refuse_restart: true, ..Guest::default() };
        let (out, n) = go(&g, json!({"setting": "language", "value": "de-DE"}), &Fake::default());
        assert_eq!((out.is_ok(), n), (true, 1));
    }

    /// #4524: the server is invalidated as the restart is issued, before the wait for the new
    /// locales reads anything, and a restart that was refused (root ran it instead) invalidates once.
    #[test]
    fn the_ui_server_is_invalidated_as_the_restart_is_issued() {
        for (guest, restart) in [
            (Guest::default(), "am restart"),
            (Guest { root: true, refuse_restart: true, ..Guest::default() }, "setprop ctl.restart zygote"),
        ] {
            let seen = RefCell::new(Vec::new());
            let out = apply_invalidating(
                &Dyn(&guest),
                Some(34),
                &parse(&json!({"setting": "language", "value": "ja-JP"})).expect("req"),
                Requested::Auto,
                &Fake::default(),
                &|| {
                    seen.borrow_mut().push(guest.log.borrow().last().cloned().expect("a command"));
                },
            );
            assert!(out.is_ok(), "{out:?}");
            let seen = seen.into_inner();
            assert_eq!(seen.len(), 1, "once: {seen:?}");
            assert!(seen[0].ends_with(restart), "the restart was the last command run: {seen:?}");
            assert!(guest.log.borrow().len() > guest.log.borrow().iter().position(|c| c == &seen[0]).expect("logged") + 1, "reads follow");
        }
    }

    /// #4524: a watch open while `locale` restarts the framework keeps delivering, with the server
    /// told of the restart or not: it follows the server to its replacement once, and nothing stops
    /// that replacement when the call goes on to wait for the locales.
    #[test]
    fn an_open_watch_keeps_delivering_through_a_locale_restart() {
        use crate::observe::{Change, Stream};
        use crate::observe_handoff::Resuming;
        use crate::observe_handoff::tests::{Device, Step, label, serial};
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
        use std::sync::{Arc, Mutex};

        /// The guest, polling the watch before each command that follows the restart, and telling
        /// the server (when it can be told) that the framework died.
        struct Polling<'a> {
            guest: &'a Guest,
            stream: &'a Mutex<Resuming<crate::observe_handoff::tests::FakeWatch>>,
            device: &'a Device,
            told: bool,
            restarted: Cell<bool>,
            polled: &'a Mutex<Vec<Result<Option<Change>, String>>>,
        }
        impl Shell for Polling<'_> {
            fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
                if self.restarted.get() {
                    let got = self.stream.lock().expect("lock").next(Duration::from_millis(20));
                    self.polled.lock().expect("lock").push(got);
                }
                let out = self.guest.run(argv);
                if argv.join(" ") == "am restart" {
                    self.restarted.set(true);
                    if self.told {
                        self.device.send(Step::Fail("the UI server's watch failed (restarted): system_server restarted".into()));
                    }
                }
                out
            }
            fn root_prefix(&self) -> Result<Vec<String>, String> {
                self.guest.root_prefix()
            }
        }

        for told in [true, false] {
            let device = Device::default();
            *device.label.lock().expect("lock") = "before".into();
            let on = Arc::new(AtomicU32::new(1));
            let marked = Arc::new(Mutex::new(Vec::<u32>::new()));
            let stream = {
                let (device, on, marked) = (device.clone(), on.clone(), marked.clone());
                let reopen = {
                    let (device, on) = (device.clone(), on.clone());
                    move |_: &AtomicBool| {
                        on.fetch_add(1, Ordering::SeqCst);
                        device.open()
                    }
                };
                Resuming::new(device.open().expect("watch"), &serial("locale"), Box::new(reopen))
                    .after_restart(Box::new(move || marked.lock().expect("lock").contains(&on.load(Ordering::SeqCst))))
            };
            let stream = Mutex::new(stream);
            let polled = Mutex::new(Vec::new());
            let guest = Guest::default();
            let shell = Polling { guest: &guest, stream: &stream, device: &device, told, restarted: Cell::new(false), polled: &polled };
            *device.label.lock().expect("lock") = "after".into();
            // What `ui_stop_for_restart` does to the server that runs: marks it as leaving with the
            // framework, then stops it (its connection closes).
            let invalidate = || {
                marked.lock().expect("lock").push(on.load(Ordering::SeqCst));
                device.send(Step::Fail("extract: the UI server closed the connection (is it running? `ui_start` starts it)".into()));
            };
            let req = parse(&json!({"setting": "language", "value": "ja-JP"})).expect("req");
            assert!(apply_invalidating(&shell, Some(34), &req, Requested::Auto, &Fake::default(), &invalidate).is_ok());
            let mut stream = stream.into_inner().expect("lock");
            let polled = polled.into_inner().expect("lock");
            let resets = polled.iter().filter(|p| matches!(p, Ok(Some(Change::Reset)))).count();
            assert_eq!((resets, polled.iter().filter(|p| p.is_err()).count()), (1, 0), "told: {told}: {polled:?}");
            assert_eq!((device.opened(), on.load(Ordering::SeqCst)), (2, 2), "told: {told}: watched the replacement once");
            assert_eq!(*marked.lock().expect("lock"), [1], "told: {told}: only the old server was stopped");
            assert_eq!(label(&stream).as_deref(), Some("after"));
            device.send(Step::Diff(json!({"seq": 5})));
            assert_eq!(
                stream.next(Duration::from_secs(1)),
                Ok(Some(Change::Diff(json!({"seq": 5})))),
                "told: {told}: and it keeps delivering"
            );
        }
    }

    #[test]
    fn an_app_language_sets_reads_and_resets_from_api_33() {
        let g = Guest::default();
        let set = go(&g, 33, json!({"setting": "app_language", "value": "ar", "bundle_id": "com.example.app"})).expect("set");
        assert_eq!(set["value"], json!(["ar"]));
        assert_eq!(set["bundle_id"], "com.example.app");
        assert_eq!(set["commands"], json!(["cmd locale set-app-locales com.example.app --locales ar"]));
        assert_eq!(set["restarted"], false);
        let reset = go(&g, 33, json!({"setting": "app_language", "reset": true, "package": "com.example.app"})).expect("reset");
        assert_eq!(
            (reset["value"].clone(), reset["commands"].clone()),
            (Value::Null, json!(["cmd locale set-app-locales com.example.app"]))
        );
        let e = go(&g, 32, json!({"setting": "app_language", "value": "ar", "bundle_id": "com.example.app"}));
        assert!(e.expect_err("32").contains("needs API 33"));
        let e = go(&g, 34, json!({"setting": "app_language", "value": "ar", "bundle_id": "com.missing"}));
        assert_eq!(e, Err("`cmd locale set-app-locales com.missing --locales ar` failed: Unknown package name com.missing".into()));
        assert!(parse(&json!({"setting": "app_language", "value": "ar", "bundle_id": "not a package"})).is_err());
    }

    #[test]
    fn the_time_zone_sets_reads_and_resets_to_the_boot_zone() {
        let g = Guest::default();
        let set = go(&g, 34, json!({"setting": "time_zone", "value": "Asia/Tokyo"})).expect("set");
        assert_eq!((set["value"].clone(), set["commands"].clone()), (json!("Asia/Tokyo"), json!(["cmd alarm set-timezone Asia/Tokyo"])));
        let reset = go(&g, 34, json!({"setting": "time_zone", "reset": true})).expect("reset");
        assert_eq!(reset["value"], "America/Los_Angeles");
        let e = go(&g, 34, json!({"setting": "time_zone", "value": "Mars"}));
        assert!(e.expect_err("unknown").contains("failed: java.lang.IllegalArgumentException: Mars"));
        assert!(go(&g, 28, json!({"setting": "time_zone", "value": "UTC"})).expect_err("28").contains("needs API 29"));
        // Reading needs no level.
        assert_eq!(go(&g, 21, json!({"setting": "time_zone"})).expect("read")["value"], "America/Los_Angeles");
        let none = Guest::default();
        none.set("ro.boot.qemu.timezone", None);
        assert!(go(&none, 34, json!({"setting": "time_zone", "reset": true})).expect_err("no boot zone").contains("no time zone at boot"));
    }

    #[test]
    fn the_time_zone_reset_finds_the_vendor_boot_zone_of_newer_images() {
        // API 34+ images have the emulator's zone only as vendor.qemu.timezone (#1790).
        let g = Guest::default();
        g.set("ro.boot.qemu.timezone", None);
        g.set("vendor.qemu.timezone", Some("Europe/Berlin"));
        go(&g, 34, json!({"setting": "time_zone", "value": "Asia/Tokyo"})).expect("set");
        assert_eq!(go(&g, 34, json!({"setting": "time_zone", "reset": true})).expect("reset")["value"], "Europe/Berlin");
        // The boot property still wins when a guest has both.
        let both = Guest::default();
        both.set("vendor.qemu.timezone", Some("Europe/Berlin"));
        go(&both, 34, json!({"setting": "time_zone", "value": "Asia/Tokyo"})).expect("set");
        assert_eq!(go(&both, 34, json!({"setting": "time_zone", "reset": true})).expect("reset")["value"], "America/Los_Angeles");
    }

    #[test]
    fn rtl_is_forced_device_wide_and_reset_removes_it() {
        let g = Guest::default();
        let on = go(&g, 34, json!({"setting": "rtl", "value": true})).expect("on");
        assert_eq!(on["value"], true);
        assert_eq!(on["commands"], json!(["settings put global debug.force_rtl 1", "setprop debug.force_rtl 1"]));
        assert!(on["note"].as_str().expect("note").contains("in force now"));
        assert_eq!((g.forced.get(), &on["restarted"]), (true, &json!(false)), "the configuration has it, and nothing restarted");
        assert_eq!(go(&g, 34, json!({"setting": "rtl"})).expect("read")["value"], true);
        let reset = go(&g, 34, json!({"setting": "rtl", "reset": true})).expect("reset");
        assert_eq!((reset["value"].clone(), g.get("prop:debug.force_rtl")), (Value::Null, Some("0".into())));
        assert!(!g.forced.get());
        assert!(
            parse(&json!({"setting": "rtl", "value": true, "bundle_id": "com.example.app"})).expect_err("app").contains("whole device")
        );
    }

    #[test]
    fn rtl_without_the_agent_restarts_the_framework_and_says_when_it_can_not() {
        let set = json!({"setting": "rtl", "value": true});
        let g = Guest { agent: false, root: true, refuse_restart: true, ..Guest::default() };
        let on = go(&g, 36, set.clone()).expect("on");
        assert_eq!((g.forced.get(), &on["value"], &on["restarted"]), (true, &json!(true), &json!(true)));
        assert!(on["commands"].as_array().expect("ran").contains(&json!("su 0 setprop ctl.restart zygote")), "{on}");
        // In force already: no second restart.
        assert_eq!(go(&g, 36, set.clone()).expect("again")["restarted"], false);
        let off = go(&g, 36, json!({"setting": "rtl", "reset": true})).expect("off");
        assert_eq!((g.forced.get(), &off["restarted"]), (false, &json!(true)));
        // A Play Store image without the agent: stored, and the answer says it isn't in force.
        let g = Guest { agent: false, refuse_restart: true, ..Guest::default() };
        let on = go(&g, 36, set).expect("stored");
        assert_eq!((g.forced.get(), &on["value"], &on["restarted"]), (false, &json!(true), &json!(false)));
        let warning = on["warning"].as_str().expect("warning");
        assert!(warning.contains("not in force") && warning.contains("no d8"), "{warning}");
    }

    #[test]
    fn rtl_waits_for_the_setting_to_be_written_before_it_restarts_the_framework() {
        /// When the setting was put and when the framework was restarted, on the test's clock.
        struct Timed<'a>(Guest, &'a Fake, Cell<Option<Instant>>, Cell<Option<Instant>>);
        impl Shell for Timed<'_> {
            fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
                match argv.join(" ").as_str() {
                    "settings put global debug.force_rtl 1" => self.2.set(Some(self.1.now())),
                    "am restart" => self.3.set(Some(self.1.now())),
                    _ => {}
                }
                self.0.run(argv)
            }
        }
        let clock = Fake::default();
        let sh = Timed(Guest::default(), &clock, Cell::new(None), Cell::new(None));
        let req = parse(&json!({"setting": "rtl", "value": true})).expect("req");
        assert_eq!(apply(&sh, Some(36), &req, Requested::Auto, &clock).expect("on")["restarted"], true);
        let (put, restarted) = (sh.2.get().expect("put"), sh.3.get().expect("restarted"));
        assert!(restarted - put >= cmd::SETTINGS_WRITE_MAX, "a restart {:?} after the change can lose it", restarted - put);
    }

    #[test]
    fn rtl_reset_leaves_an_arabic_device_right_to_left_without_a_restart() {
        let g = Guest { agent: false, ..Guest::default() };
        *g.running.borrow_mut() = "ar-rEG".into();
        let off = go(&g, 36, json!({"setting": "rtl", "reset": true})).expect("off");
        assert_eq!((&off["restarted"], &off["warning"]), (&json!(false), &Value::Null));
    }

    #[test]
    fn the_api_level_comes_from_the_guest_when_the_avd_does_not_say() {
        let g = Guest::default();
        g.set("ro.build.version.sdk", Some("32"));
        let req = parse(&json!({"setting": "app_language", "value": "ar", "bundle_id": "com.example.app"})).expect("req");
        assert!(apply(&g, None, &req, Requested::Auto, &Fake::default()).expect_err("32").contains("this device is API 32"));
    }

    /// The real adb path: `Adb::exec` against a fake adb whose guest `settings` keeps debug.force_rtl.
    #[cfg(unix)]
    #[test]
    fn rtl_reaches_the_guest_through_adb_exec() {
        use sim_android::{apps::Adb, testing::write_script};
        let root = sim_core::scratch::Scratch::new("sa-locale-adb");
        let guest = root.join("guest");
        std::fs::create_dir_all(&guest).expect("guest dir");
        write_script(
            &root.join("adb"),
            r#"here="$(cd "$(dirname "$0")" && pwd)"
[ "$1" = "-s" ] && shift 2
[ "$1" = "shell" ] || { echo "fake adb: $*" >&2; exit 2; }
PATH="$here/guest:$PATH" /bin/sh -c "$2""#,
        );
        write_script(
            &guest.join("settings"),
            r#"here="$(cd "$(dirname "$0")/.." && pwd)"
case "$*" in
  "put global debug.force_rtl "*) echo "$4" > "$here/rtl";;
  "get global debug.force_rtl") cat "$here/rtl" 2>/dev/null || echo null;;
  *) echo "Unknown command: $*"; exit 1;;
esac"#,
        );
        write_script(&guest.join("setprop"), r#"echo "$2" > "$(cd "$(dirname "$0")/.." && pwd)/prop""#);
        // The configuration follows the property, as after the agent's call: no restart is tried.
        write_script(&guest.join("am"), r#"[ "$*" = "get-config" ] && echo "config: en-rUS-ldrtl-sw360dp-v34""#);
        let adb = Adb {
            adb: root.join("adb"),
            serial: "emulator-5554".into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: sim_android::apps::Deadlines::default(),
            native: None,
        };
        let req = parse(&json!({"setting": "rtl", "value": true})).expect("req");
        let r = apply(&adb, Some(34), &req, Requested::Auto, &Fake::default()).expect("rtl");
        assert_eq!(r["value"], true);
        assert_eq!(std::fs::read_to_string(root.join("rtl")).expect("rtl").trim(), "1");
        assert_eq!(std::fs::read_to_string(root.join("prop")).expect("prop").trim(), "1");
    }
}
