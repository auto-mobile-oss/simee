//! `system` and `clock` on Android (#2446): do not disturb, the animation scales, brightness, the
//! screen-off timeout and the guest's wall clock, each set and read back. They sit on the
//! settings provider (`android_settings_provider`, #2444: a put reads its key back) and on
//! `cmd notification set_dnd` and `cmd alarm set-time` for what isn't a setting. Two backends
//! (#2428, #2661), one procedure over a [`Guest`]: stock is adb's shell (`settings`, `cmd`, `date`
//! and `getprop`); native is simee's guest agent (`sim_android::settings_agent`, from API 30): the
//! provider's own calls, the notification and alarm services' shell commands through
//! `IBinder.shellCommand` (the same arguments, no shell), and the clock read in the agent. The
//! wall clock is set the way stock sets it, through AlarmManagerService's `set-time`, not through
//! the emulator: neither the stock emulator's console nor the goldfish RTC sets a running guest's
//! wall time (the kernel reads the RTC once, at boot). The parameters, commands and the reading
//! of their output are `sim_core::device_system`'s.

use std::cell::Cell;

use serde_json::{Value, json};
use sim_core::awake::{self, Setting};
use sim_core::device_system::{self as sys, ClockRequest, Dnd, SystemRequest};
use sim_core::fault::refusal;
use sim_core::settings_provider::{self as provider, Namespace, Request};

use crate::android_fault::Shell;
use crate::android_ime::Agent;
use crate::android_settings_provider::{Provider, SettingsCmd, Stock, run as run_settings};

/// The guest's wall clock and zone.
#[derive(Debug, PartialEq)]
pub(crate) struct WallClock {
    pub epoch_s: i64,
    pub zone: Option<String>,
    pub utc_offset_s: Option<i64>,
}

/// What `system`, `clock` and `screen_awake` need of a guest: a command (a service's shell
/// command, or on stock any shell command), the settings provider, and the wall clock.
pub(crate) trait Guest: Shell {
    /// One settings request on this path, as `settings` runs it (a put reads its key back).
    fn setting(&self, req: &Request) -> Result<Value, String>;
    fn wall_clock(&self) -> Result<WallClock, String>;
    /// Whether [`Shell::run`] runs `svc`, a program of the guest and no service's command.
    fn runs_svc(&self) -> bool {
        true
    }
}

/// Stock: adb's shell.
impl<T: Shell + SettingsCmd> Guest for T {
    fn setting(&self, req: &Request) -> Result<Value, String> {
        run_settings(&Stock(self), req)
    }

    fn wall_clock(&self) -> Result<WallClock, String> {
        let read = |argv: &[String]| self.run(argv).map(|(out, _)| out);
        let epoch_s = sys::parse_epoch(&read(&sys::read_args())?).ok_or("the guest's `date +%s` printed no time")?;
        let utc_offset_s = sys::parse_utc_offset(&read(&sys::offset_args())?);
        let (zone, code) = self.run(&["getprop".to_owned(), "persist.sys.timezone".to_owned()])?;
        let zone = Some(zone.trim().to_owned()).filter(|z| code == Some(0) && !z.is_empty());
        Ok(WallClock { epoch_s, zone, utc_offset_s })
    }
}

/// Native (#2661): simee's guest agent. A command is a service's shell command (`cmd <service>
/// <args>`), sent as its words; anything else isn't the agent's to run.
pub(crate) struct Native<'a, A: Agent>(pub &'a A);

impl<A: Agent> Shell for Native<'_, A> {
    fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
        let line = argv.join(" ");
        let (service, args) = match argv {
            [cmd, service, args @ ..] if cmd == "cmd" && !args.is_empty() => (service, args),
            _ => return Err(format!("simee's guest agent runs a service's command, not `{line}`")),
        };
        let reply = self.0.request(&json!({"op": "svc", "call": "shell", "service": service, "args": args}))?;
        let output =
            reply.get("output").and_then(Value::as_str).ok_or_else(|| format!("the agent's reply to `{line}` has no output: {reply}"))?;
        // A result that trailed the reply past the agent's wait is null: the read back decides.
        let code = match reply.get("code") {
            None | Some(Value::Null) => Some(0),
            Some(c) => {
                Some(c.as_i64().and_then(|c| i32::try_from(c).ok()).ok_or_else(|| format!("the agent's reply to `{line}` has code {c}"))?)
            }
        };
        Ok((output.to_owned(), code))
    }
}

impl<A: Agent> Native<'_, A> {
    fn provider_call(&self, req: &Request, op: &str, key: Option<&str>, value: Option<&str>) -> Result<Value, String> {
        let mut r = json!({"op": op, "ns": req.namespace.as_str(), "user": provider::agent_user(req.user.as_ref())});
        if let Some(k) = key {
            r["key"] = json!(k);
        }
        if let Some(v) = value {
            r["value"] = json!(v);
        }
        self.0.request(&r)
    }
}

impl<A: Agent> Provider for Native<'_, A> {
    fn get(&self, req: &Request, key: &str) -> Result<Option<String>, String> {
        provider::agent_value(&self.provider_call(req, "get", Some(key), None)?).map_err(|e| e.to_string())
    }

    fn put(&self, req: &Request, key: &str, value: &str) -> Result<(), String> {
        self.provider_call(req, "put", Some(key), Some(value)).map(|_| ())
    }

    fn delete(&self, req: &Request, key: &str) -> Result<Option<u64>, String> {
        self.provider_call(req, "delete", Some(key), None).map(|r| provider::agent_deleted(&r))
    }

    fn list(&self, req: &Request) -> Result<std::collections::BTreeMap<String, Option<String>>, String> {
        provider::agent_rows(&self.provider_call(req, "list", None, None)?).map_err(|e| e.to_string())
    }
}

/// The agent with a record of what was sent: whether a change may have run, and whether the
/// request that failed was refused first. A read fails with nothing changed; a write fails
/// before changing anything only when the agent didn't start or a service threw
/// SecurityException. Any other failure of a write (a timeout, a lost connection) may have run.
pub(crate) struct Tracked<'a, A: Agent> {
    agent: &'a A,
    acted: Cell<bool>,
    refused: Cell<bool>,
}

impl<A: Agent> Agent for Tracked<'_, A> {
    fn request(&self, req: &Value) -> Result<Value, String> {
        let read = matches!(req.get("op").and_then(Value::as_str), Some("get" | "list" | "clock"));
        match self.agent.request(req) {
            Ok(reply) => {
                self.acted.set(self.acted.get() || !read);
                Ok(reply)
            }
            Err(e) => {
                let before_any_change = read || sim_android::settings_agent::nothing_ran(&e) || e.contains("java.lang.SecurityException");
                if before_any_change && !self.acted.get() {
                    self.refused.set(true);
                } else if !before_any_change {
                    self.acted.set(true);
                }
                Err(e)
            }
        }
    }
}

/// Runs `procedure` on the agent: its result, with an error that ended while nothing had changed
/// (a read, or a write the agent never started for or a service refused) marked refused, so
/// `backend: auto` runs stock for that call. A failure after a change may have run is never
/// marked: stock would run it again.
pub(crate) fn run_native<A: Agent>(
    agent: &A,
    procedure: impl FnOnce(&Native<'_, Tracked<'_, A>>) -> Result<Value, String>,
) -> Result<Value, String> {
    let tracked = Tracked { agent, acted: Cell::new(false), refused: Cell::new(false) };
    let result = procedure(&Native(&tracked));
    result.map_err(|e| if tracked.refused.get() && !tracked.acted.get() { sim_core::backend::refused(e) } else { e })
}

impl<A: Agent> Guest for Native<'_, A> {
    fn runs_svc(&self) -> bool {
        false
    }

    fn setting(&self, req: &Request) -> Result<Value, String> {
        run_settings(self, req)
    }

    fn wall_clock(&self) -> Result<WallClock, String> {
        let r = self.0.request(&json!({"op": "clock"}))?;
        let epoch_ms = r.get("epoch_ms").and_then(Value::as_i64).ok_or_else(|| format!("the agent's clock reply has no epoch_ms: {r}"))?;
        Ok(WallClock {
            epoch_s: epoch_ms.div_euclid(1000),
            zone: r.get("time_zone").and_then(Value::as_str).filter(|z| !z.is_empty()).map(str::to_owned),
            utc_offset_s: r.get("utc_offset_s").and_then(Value::as_i64),
        })
    }
}

/// Runs one command that changes something: its output, or why it failed.
fn run(sh: &impl Shell, argv: &[String], ran: &mut Vec<String>) -> Result<String, String> {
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

/// One key's value.
pub(crate) fn get(sh: &impl Guest, ns: Namespace, key: &str) -> Result<Option<String>, String> {
    let req = Request::parse("get", ns.as_str(), Some(key), None, None)?;
    Ok(sh.setting(&req)?.get("value").and_then(Value::as_str).map(str::to_owned))
}

/// Puts one key and reads it back.
fn put(sh: &impl Guest, ns: Namespace, key: &str, value: &str, ran: &mut Vec<String>) -> Result<(), String> {
    sh.setting(&SystemRequest::put_request(ns, key, value)?)?;
    ran.push(format!("settings put {} {key} {value}", ns.as_str()));
    Ok(())
}

/// Applies `req` (each change read back) and returns the state, whatever was asked.
pub(crate) fn system(sh: &impl Guest, req: &SystemRequest) -> Result<Value, String> {
    let mut ran = Vec::new();
    if let Some(dnd) = req.dnd {
        run(sh, &dnd.command(), &mut ran).map_err(|e| format!("{e} (`cmd notification set_dnd` needs API 30 or newer)"))?;
        let now = get(sh, Namespace::Global, sys::ZEN_KEY)?.as_deref().and_then(Dnd::from_zen);
        if now != Some(dnd) {
            return Err(format!("do not disturb reads {} after setting {}", now.map_or("unknown", Dnd::name), dnd.name()));
        }
    }
    for (ns, key, value) in req.puts() {
        put(sh, ns, key, &value, &mut ran)?;
    }
    system_state(sh, ran)
}

/// What the guest holds now.
fn system_state(sh: &impl Guest, commands: Vec<String>) -> Result<Value, String> {
    let scales: Vec<Option<String>> = sys::ANIMATION_KEYS.iter().map(|k| get(sh, Namespace::Global, k)).collect::<Result<_, _>>()?;
    let num = |v: &Option<String>| v.as_deref().and_then(sys::parse_scale);
    let all_alike = scales.windows(2).all(|w| num(&w[0]) == num(&w[1]));
    let int = |ns, key| -> Result<Option<i64>, String> { Ok(get(sh, ns, key)?.and_then(|v| v.trim().parse::<i64>().ok())) };
    let mode = int(Namespace::System, sys::BRIGHTNESS_MODE_KEY)?;
    Ok(json!({
        "dnd": get(sh, Namespace::Global, sys::ZEN_KEY)?.as_deref().and_then(Dnd::from_zen).map(Dnd::name),
        "animation_scale": if all_alike { num(&scales[0]) } else { None },
        "animation_scales": {"window": num(&scales[0]), "transition": num(&scales[1]), "animator": num(&scales[2])},
        "brightness": int(Namespace::System, sys::BRIGHTNESS_KEY)?,
        "brightness_auto": mode.map(|m| m == 1),
        "screen_timeout_ms": int(Namespace::System, sys::TIMEOUT_KEY)?,
        "commands": commands,
    }))
}

/// What `screen_awake` does on Android (#2463).
#[derive(Debug, PartialEq)]
pub(crate) enum Awake {
    Read,
    /// Stay on: `svc power stayon true` (every plug) and the longest screen-off timeout.
    On,
    /// Put these priors back; none: `svc power stayon false`.
    Off(Vec<(Setting, String)>),
}

/// Applies `plan`: the state after it, and with [`Awake::On`] the priors it read first (an unset
/// timeout has none: `settings put` can't write null back). Where `svc` can't run, its setting is
/// written as it writes it: `every_plug` ([`awake::stay_on_mask`]) for on, 0 for off, which the
/// power manager watches.
pub(crate) fn screen_awake(sh: &impl Guest, plan: &Awake, every_plug: u32) -> Result<(Value, Vec<(Setting, String)>), String> {
    let mut ran = Vec::new();
    let stay = || -> Result<u32, String> { Ok(awake::parse_stay_on(get(sh, Namespace::Global, awake::STAY_ON_KEY)?.as_deref())) };
    let put = |ns: Namespace, key: &str, value: &str, ran: &mut Vec<String>| put(sh, ns, key, value, ran);
    let mut priors = Vec::new();
    let mut restored = Vec::new();
    match plan {
        Awake::Read => {}
        Awake::On => {
            let prior_stay = stay()?;
            let prior_timeout = get(sh, Namespace::System, sys::TIMEOUT_KEY)?.filter(|v| v.trim().parse::<u64>().is_ok());
            if sh.runs_svc() {
                run(sh, &awake::stayon_args(true), &mut ran)?;
            } else {
                put(Namespace::Global, awake::STAY_ON_KEY, &every_plug.to_string(), &mut ran)?;
            }
            // An image whose `svc power` has no stayon (or ignores it) gets the setting itself.
            if stay()? == 0 {
                put(Namespace::Global, awake::STAY_ON_KEY, &awake::STAY_ON_ALL.to_string(), &mut ran)?;
            }
            put(Namespace::System, sys::TIMEOUT_KEY, &sys::MAX_TIMEOUT_MS.to_string(), &mut ran)?;
            priors.push((Setting::StayOn, prior_stay.to_string()));
            if let Some(ms) = prior_timeout {
                priors.push((Setting::ScreenTimeout, ms.trim().to_owned()));
            }
        }
        Awake::Off(back) if back.is_empty() => {
            if sh.runs_svc() {
                run(sh, &awake::stayon_args(false), &mut ran)?;
            } else {
                put(Namespace::Global, awake::STAY_ON_KEY, "0", &mut ran)?;
            }
        }
        Awake::Off(back) => {
            // A timeout that was unset before `on: true` has no prior to put back: the row `on`
            // wrote is deleted instead, so the screen times out again (#4208).
            if !back.iter().any(|(s, _)| *s == Setting::ScreenTimeout)
                && get(sh, Namespace::System, sys::TIMEOUT_KEY)?.and_then(|v| v.trim().parse::<u64>().ok()) == Some(sys::MAX_TIMEOUT_MS)
            {
                sh.setting(&Request::parse("delete", Namespace::System.as_str(), Some(sys::TIMEOUT_KEY), None, None)?)?;
                ran.push(format!("settings delete system {}", sys::TIMEOUT_KEY));
                restored.push(Setting::ScreenTimeout.name());
            }
            for (setting, value) in back {
                match setting {
                    Setting::StayOn => put(Namespace::Global, awake::STAY_ON_KEY, value, &mut ran)?,
                    Setting::ScreenTimeout => put(Namespace::System, sys::TIMEOUT_KEY, value, &mut ran)?,
                    Setting::Appearance => continue,
                }
                restored.push(setting.name());
            }
        }
    }
    let plugs = stay()?;
    let timeout = get(sh, Namespace::System, sys::TIMEOUT_KEY)?.and_then(|v| v.trim().parse::<i64>().ok());
    // `on: false` answers off: simee's hold is gone, whatever stay-on the device's own setting
    // brought back (still reported as stay_on_while_plugged_in) (#4208).
    let on = plugs != 0 && !matches!(plan, Awake::Off(_));
    let mut state = json!({"on": on, "stay_on_while_plugged_in": plugs, "screen_timeout_ms": timeout, "commands": ran});
    if matches!(plan, Awake::Off(_)) && plugs != 0 {
        state["note"] = json!(format!(
            "simee's hold is released; the device's own stay-on setting ({plugs}) is back, so the screen still stays on while plugged in"
        ));
    }
    if *plan == Awake::On {
        let prior_ms = priors.iter().find(|(s, _)| *s == Setting::ScreenTimeout).and_then(|(_, v)| v.parse::<i64>().ok());
        let prior_plugs = priors.iter().find(|(s, _)| *s == Setting::StayOn).map(|(_, v)| awake::parse_stay_on(Some(v)));
        state["prior"] = json!({"stay_on_while_plugged_in": prior_plugs, "screen_timeout_ms": prior_ms});
    }
    if matches!(plan, Awake::Off(_)) {
        state["restored"] = json!(restored);
    }
    Ok((state, priors))
}

/// The guest's wall clock and zone against the host's `host_s`.
fn clock_state(sh: &impl Guest, host_s: i64, commands: Vec<String>) -> Result<Value, String> {
    let WallClock { epoch_s: epoch, zone, utc_offset_s: offset } = sh.wall_clock()?;
    // With automatic time on, the network or the host's NITZ may move a set clock back.
    let auto = get(sh, Namespace::Global, "auto_time")?.map(|v| v.trim() == "1");
    Ok(json!({
        "auto_time": auto,
        "epoch_s": epoch,
        "time_zone": zone,
        "utc_offset": offset.map(sys::offset_text),
        "utc_offset_s": offset,
        "host_epoch_s": host_s,
        "skew_s": epoch - host_s,
        "commands": commands,
    }))
}

/// The host's Unix time now, in seconds.
pub(crate) fn host_epoch_s() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Reads or sets the clock; `host_s` is the host's Unix time now.
pub(crate) fn clock(sh: &impl Guest, req: ClockRequest, host_s: i64) -> Result<Value, String> {
    let mut ran = Vec::new();
    let target_ms = match req {
        ClockRequest::Read => return clock_state(sh, host_s, ran),
        ClockRequest::Set { epoch_ms } => epoch_ms,
        ClockRequest::Host => host_s * 1000,
        ClockRequest::Offset { ms } => {
            let now = clock_state(sh, host_s, Vec::new())?;
            now["epoch_s"].as_i64().unwrap_or(host_s) * 1000 + ms
        }
    };
    if target_ms < 0 {
        return Err(format!("the clock would be set before 1970 ({target_ms} ms)"));
    }
    // `cmd alarm set-time` first (the shell user may); `date -u` where that has no such command.
    let first = run(sh, &sys::set_time_args(target_ms), &mut ran);
    if let Err(first) = first {
        run(sh, &sys::date_set_args(target_ms / 1000), &mut ran).map_err(|second| format!("{first}; then {second}"))?;
    }
    let state = clock_state(sh, host_s, ran)?;
    let now = state["epoch_s"].as_i64().unwrap_or(0);
    if (now - target_ms / 1000).abs() > sys::READ_BACK_TOLERANCE_S {
        return Err(format!("the guest's clock reads {now} after setting {}", target_ms / 1000));
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::settings_provider as provider;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    /// A guest with a settings provider, a notification service and a wall clock.
    #[derive(Default)]
    struct Fake {
        log: RefCell<Vec<String>>,
        rows: RefCell<BTreeMap<(String, String), String>>,
        epoch: RefCell<i64>,
        /// `cmd alarm set-time` answers `Unknown command` (an older image).
        no_alarm_set_time: bool,
        /// The shell isn't root: `date -u` can't set the time.
        not_root: bool,
        /// The guest ignores a time set.
        frozen: bool,
        /// `svc power stayon` changes nothing.
        stayon_ignored: bool,
    }

    impl SettingsCmd for Fake {
        fn settings(&self, args: &[String]) -> Result<String, String> {
            self.log.borrow_mut().push(provider::command_line(args));
            let w: Vec<&str> = args.iter().map(String::as_str).collect();
            let mut rows = self.rows.borrow_mut();
            Ok(match w.as_slice() {
                ["get", ns, k] => rows.get(&((*ns).into(), (*k).into())).cloned().unwrap_or("null".into()) + "\n",
                ["put", ns, k, v] => {
                    rows.insert(((*ns).into(), (*k).into()), (*v).into());
                    String::new()
                }
                ["delete", ns, k] => {
                    let gone = rows.remove(&((*ns).into(), (*k).into())).is_some();
                    format!("Deleted {} rows\n", u8::from(gone))
                }
                other => return Err(format!("fake settings: {other:?}")),
            })
        }
    }

    impl Shell for Fake {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            self.log.borrow_mut().push(argv.join(" "));
            let w: Vec<&str> = argv.iter().map(String::as_str).collect();
            Ok(match w.as_slice() {
                ["cmd", "notification", "set_dnd", mode] => {
                    let zen = match *mode {
                        "off" => "0",
                        "priority" => "1",
                        "none" => "2",
                        "alarms" => "3",
                        _ => return Ok((format!("Unknown dnd mode {mode}\n"), Some(1))),
                    };
                    self.rows.borrow_mut().insert(("global".into(), "zen_mode".into()), zen.into());
                    (String::new(), Some(0))
                }
                ["cmd", "alarm", "set-time", ms] => {
                    if self.no_alarm_set_time {
                        return Ok(("Unknown command: set-time\n".into(), Some(255)));
                    }
                    if !self.frozen {
                        *self.epoch.borrow_mut() = ms.parse::<i64>().expect("ms") / 1000;
                    }
                    ("true\n".into(), Some(0))
                }
                ["date", "-u", _] if self.not_root => ("date: Operation not permitted\n".into(), Some(1)),
                ["date", "-u", _] => {
                    *self.epoch.borrow_mut() = 1_800_000_000;
                    (String::new(), Some(0))
                }
                ["svc", "power", "stayon", on] => {
                    if !self.stayon_ignored {
                        let plugs = if *on == "true" { "7" } else { "0" };
                        self.rows.borrow_mut().insert(("global".into(), "stay_on_while_plugged_in".into()), plugs.into());
                    }
                    (String::new(), Some(0))
                }
                ["date", "+%s"] => (format!("{}\n", self.epoch.borrow()), Some(0)),
                ["date", "+%z"] => ("-0800\n".into(), Some(0)),
                ["getprop", "persist.sys.timezone"] => ("America/Los_Angeles\n".into(), Some(0)),
                other => return Err(format!("fake guest: {other:?}")),
            })
        }
    }

    /// simee's guest agent on a fake guest (#2661), serving only what `SimeeSettings.java` serves
    /// these methods: `svc` runs `cmd notification set_dnd` and `cmd alarm set-time` as the
    /// service's own command, a provider get or put acts on the guest's rows (the system user's,
    /// as `settings` with no `--user`), and `clock` reads the guest's clock. It keeps each request.
    struct FakeAgent<'a> {
        guest: &'a Fake,
        asked: RefCell<Vec<Value>>,
    }

    impl Agent for FakeAgent<'_> {
        fn request(&self, req: &Value) -> Result<Value, String> {
            self.asked.borrow_mut().push(req.clone());
            let g = self.guest;
            let word = |k: &str| req[k].as_str().map(str::to_owned).ok_or_else(|| format!("no {k}: {req}"));
            match req["op"].as_str() {
                Some("svc") => {
                    let args: Vec<String> =
                        req["args"].as_array().expect("args").iter().map(|a| a.as_str().expect("word").to_owned()).collect();
                    let served = matches!(
                        (req["service"].as_str(), args.first().map(String::as_str)),
                        (Some("notification"), Some("set_dnd")) | (Some("alarm"), Some("set-time"))
                    );
                    if req["call"] != "shell" || !served {
                        return Err(format!("this agent doesn't serve {req}"));
                    }
                    let mut argv = vec!["cmd".to_owned(), word("service")?];
                    argv.extend(args);
                    let (output, code) = g.run(&argv)?;
                    Ok(json!({"ok": true, "output": output, "code": code}))
                }
                Some(op @ ("get" | "put")) => {
                    assert_eq!(req["user"], 0, "the system user's, as `settings` with no --user: {req}");
                    let mut args = vec![op.to_owned(), word("ns")?, word("key")?];
                    if op == "put" {
                        args.push(word("value")?);
                    }
                    let out = g.settings(&args)?;
                    Ok(if op == "get" { json!({"ok": true, "value": provider::parse_get(&out)}) } else { json!({"ok": true}) })
                }
                Some("clock") => Ok(
                    json!({"ok": true, "epoch_ms": *g.epoch.borrow() * 1000 + 999, "time_zone": "America/Los_Angeles", "utc_offset_s": -28_800}),
                ),
                _ => Err(format!("fake agent: {req}")),
            }
        }
    }

    fn agent(guest: &Fake) -> FakeAgent<'_> {
        FakeAgent { guest, asked: RefCell::default() }
    }

    /// `system`'s two paths (#2661) on alike guests: the same result, commands included, and the
    /// same state after; native sent the service command's words and no shell line.
    #[test]
    fn system_by_the_agent_matches_stock() {
        let (stock, native) = (fake(0), fake(0));
        let a = agent(&native);
        let req = SystemRequest::parse(&json!({"dnd": "priority", "animation_scale": 0.5, "brightness": 12, "screen_timeout_ms": 60000}))
            .expect("req");
        let (s, n) = (system(&stock, &req).expect("stock"), system(&Native(&a), &req).expect("native"));
        assert_eq!(s, n);
        assert_eq!(n["dnd"], "priority", "{n}");
        assert_eq!(*stock.rows.borrow(), *native.rows.borrow(), "the same state after");
        let read = |g: &Fake| system(g, &SystemRequest::default()).expect("read");
        assert_eq!(read(&stock), system(&Native(&a), &SystemRequest::default()).expect("native read"));
        let asked = a.asked.borrow().clone();
        assert_eq!(asked[0], json!({"op": "svc", "call": "shell", "service": "notification", "args": ["set_dnd", "priority"]}));
        assert!(asked.iter().all(|r| r["op"] != "svc" || r["service"] == "notification"), "{asked:?}");
        assert!(
            native.log.borrow().iter().all(|l| l.starts_with("settings ") || l.starts_with("cmd notification ")),
            "{:?}",
            native.log.borrow()
        );
        // A mode the service refuses is the same error on both paths.
        let (s, n) = (run(&stock, &Dnd::Off.command(), &mut Vec::new()), run(&Native(&a), &Dnd::Off.command(), &mut Vec::new()));
        assert_eq!(s, n);
        let bad = ["cmd", "notification", "set_dnd", "quiet"].map(str::to_owned);
        let (s, n) = (run(&stock, &bad, &mut Vec::new()), run(&Native(&a), &bad, &mut Vec::new()));
        assert!(n.as_ref().is_err_and(|e| e.contains("Unknown dnd mode")) && s == n, "{s:?} {n:?}");
    }

    /// `clock`'s two paths (#2661): native reads the clock in the agent and sets it through the
    /// alarm service's `set-time`, as stock's `cmd alarm set-time` does, with the same result.
    #[test]
    fn clock_by_the_agent_matches_stock() {
        let (stock, native) = (fake(1_800_000_030), fake(1_800_000_030));
        let a = agent(&native);
        let host = 1_800_000_000;
        assert_eq!(clock(&stock, ClockRequest::Read, host).expect("stock"), clock(&Native(&a), ClockRequest::Read, host).expect("native"));
        for p in [json!({"time_s": 1_900_000_000}), json!({"offset_s": -3600})] {
            let req = ClockRequest::parse(&p).expect("req");
            let (s, n) = (clock(&stock, req, host).expect("stock"), clock(&Native(&a), req, host).expect("native"));
            assert_eq!(s, n, "{p}");
        }
        assert_eq!(*native.epoch.borrow(), 1_899_996_400);
        assert!(
            a.asked
                .borrow()
                .iter()
                .any(|r| *r == json!({"op": "svc", "call": "shell", "service": "alarm", "args": ["set-time", "1900000000000"]})),
            "{:?}",
            a.asked.borrow()
        );
        assert!(
            !native.log.borrow().iter().any(|l| l.starts_with("date") || l.starts_with("getprop")),
            "no shell: {:?}",
            native.log.borrow()
        );
    }

    /// The agent runs a service's command and nothing else: an image whose alarm service has no
    /// `set-time` is an error naming both, not a `date` run some other way.
    #[test]
    fn the_agent_never_runs_a_shell_command() {
        let g = Fake { no_alarm_set_time: true, ..fake(5) };
        let a = agent(&g);
        let e = clock(&Native(&a), ClockRequest::Set { epoch_ms: 1_800_000_000_000 }, 0).expect_err("no set-time");
        assert!(e.contains("Unknown command: set-time") && e.contains("runs a service's command, not `date -u"), "{e}");
        let frozen = Fake { frozen: true, ..fake(5) };
        let e = clock(&Native(&agent(&frozen)), ClockRequest::Set { epoch_ms: 1_800_000_000_000 }, 0).expect_err("ignored");
        assert_eq!(e, "the guest's clock reads 5 after setting 1800000000");
    }

    /// An agent that fails as `fail` says (for requests matching `when`) and otherwise serves
    /// through `inner`, counting what reached it.
    struct Failing<'a> {
        inner: FakeAgent<'a>,
        when: fn(&Value) -> bool,
        why: String,
    }

    impl Agent for Failing<'_> {
        fn request(&self, req: &Value) -> Result<Value, String> {
            if (self.when)(req) { Err(self.why.clone()) } else { self.inner.request(req) }
        }
    }

    fn failing<'a>(guest: &'a Fake, when: fn(&Value) -> bool, why: &str) -> Failing<'a> {
        Failing { inner: agent(guest), when, why: why.to_owned() }
    }

    const SECURITY: &str = "cmd notification: java.lang.SecurityException: Permission Denial: shell";

    /// A read the agent can't serve (it won't start) changed nothing: refused, so `auto` runs stock.
    #[test]
    fn a_read_the_agent_cant_serve_is_a_refusal() {
        let g = fake(0);
        let down = format!("{}the dex won't push", sim_android::settings_agent::START_FAILED);
        let a = failing(&g, |_| true, &down);
        let e = run_native(&a, |n| system(n, &SystemRequest::default())).expect_err("agent down");
        assert_eq!(e, sim_core::backend::refused(&down));
        let e = run_native(&a, |n| clock(n, ClockRequest::Read, 0)).expect_err("agent down");
        assert_eq!(e, sim_core::backend::refused(&down));
        // Any failure of a read is one: nothing was changed, so stock may read again.
        let a = failing(&g, |r| r["op"] == "get", "the guest socket @simee: connection reset");
        let e = run_native(&a, |n| system(n, &SystemRequest::default())).expect_err("lost");
        assert!(e.starts_with(&sim_core::backend::refused("")), "{e:?}");
    }

    /// A write the agent never started for, or a service refused with SecurityException, changed
    /// nothing: refused. The same write failing any other way may have run: never marked.
    #[test]
    fn a_write_that_failed_before_changing_anything_is_a_refusal() {
        let req = SystemRequest::parse(&json!({"dnd": "priority"})).expect("req");
        let g = fake(0);
        let down = format!("{}no d8", sim_android::settings_agent::START_FAILED);
        let e = run_native(&failing(&g, |_| true, &down), |n| system(n, &req)).expect_err("down");
        assert!(e.starts_with(&sim_core::backend::refused(&down)), "{e:?}");
        let svc: fn(&Value) -> bool = |r| r["op"] == "svc";
        let e = run_native(&failing(&g, svc, SECURITY), |n| system(n, &req)).expect_err("denied");
        assert!(e.starts_with(&sim_core::backend::refused("")) && e.contains("SecurityException"), "{e:?}");
        assert!(g.log.borrow().is_empty(), "nothing ran: {:?}", g.log.borrow());
        let e = run_native(&failing(&g, svc, "the guest socket @simee: timed out"), |n| system(n, &req)).expect_err("timed out");
        assert!(!e.contains('\u{0}'), "a timed out write may have run: {e:?}");
    }

    /// An agent whose binders stayed dead after its restart ran nothing (#4183): refused.
    #[test]
    fn a_dead_agent_after_its_restart_is_a_refusal() {
        let req = SystemRequest::parse(&json!({"dnd": "priority"})).expect("req");
        let g = fake(0);
        let dead = format!("{}the settings agent: svc: DeadObjectException", sim_android::settings_agent::STALE);
        let e = run_native(&failing(&g, |_| true, &dead), |n| system(n, &req)).expect_err("dead");
        assert!(e.starts_with(&sim_core::backend::refused(&dead)), "{e:?}");
        assert!(g.log.borrow().is_empty(), "nothing ran: {:?}", g.log.borrow());
    }

    /// A write that applied some of its changes and then failed is never retried on stock, a
    /// SecurityException on the later one included.
    #[test]
    fn a_partly_applied_write_is_not_a_refusal() {
        let req = SystemRequest::parse(&json!({"dnd": "priority", "brightness": 12})).expect("req");
        let g = fake(0);
        let a = failing(&g, |r| r["op"] == "put", SECURITY);
        let e = run_native(&a, |n| system(n, &req)).expect_err("second change denied");
        assert!(e.contains("SecurityException") && !e.contains('\u{0}'), "{e:?}");
        assert_eq!(g.rows.borrow().get(&("global".to_owned(), "zen_mode".to_owned())).map(String::as_str), Some("1"), "dnd did change");
        // And a read that fails after the change is not one either.
        let a = failing(&g, |r| r["op"] == "get" && r["key"] == "zen_mode", "the guest socket @simee: reset");
        let e = run_native(&a, |n| system(n, &req)).expect_err("read back lost");
        assert!(!e.contains('\u{0}'), "{e:?}");
    }

    fn fake(epoch: i64) -> Fake {
        Fake { epoch: RefCell::new(epoch), ..Fake::default() }
    }

    fn row(g: &Fake, ns: &str, key: &str) -> Option<String> {
        g.rows.borrow().get(&(ns.into(), key.into())).cloned()
    }

    #[test]
    fn screen_awake_keeps_the_screen_on_and_hands_back_the_priors() {
        let g = fake(0);
        g.rows.borrow_mut().insert(("system".into(), "screen_off_timeout".into()), "60000".into());
        let (state, priors) = screen_awake(&g, &Awake::On, 7).expect("on");
        assert_eq!(
            (&state["on"], &state["stay_on_while_plugged_in"], &state["screen_timeout_ms"]),
            (&json!(true), &json!(7), &json!(2_147_483_647i64))
        );
        assert_eq!(state["prior"], json!({"stay_on_while_plugged_in": 0, "screen_timeout_ms": 60000}));
        assert_eq!(priors, vec![(Setting::StayOn, "0".to_owned()), (Setting::ScreenTimeout, "60000".to_owned())]);
        assert!(g.log.borrow().contains(&"svc power stayon true".to_owned()), "{:?}", g.log.borrow());
        // The undo puts both back.
        let (state, _) = screen_awake(&g, &Awake::Off(priors), 7).expect("off");
        assert_eq!((&state["on"], &state["screen_timeout_ms"]), (&json!(false), &json!(60000)));
        assert_eq!(
            (row(&g, "global", "stay_on_while_plugged_in"), row(&g, "system", "screen_off_timeout")),
            (Some("0".into()), Some("60000".into()))
        );
        assert_eq!(state["restored"], json!(["stay_on_while_plugged_in", "screen_off_timeout"]));
    }

    /// `on: false` answers off and an unset timeout comes back unset (#4208): the max timeout `on`
    /// wrote doesn't stay behind, and a stay-on setting the device had is named, not called `on`.
    #[test]
    fn screen_awake_off_answers_off_and_unsets_the_timeout_it_set() {
        let g = fake(0);
        g.rows.borrow_mut().insert(("global".into(), "stay_on_while_plugged_in".into()), "1".into());
        let (on, priors) = screen_awake(&g, &Awake::On, 7).expect("on");
        assert_eq!(on["on"], true);
        let (off, _) = screen_awake(&g, &Awake::Off(priors), 7).expect("off");
        assert_eq!(
            (&off["on"], &off["stay_on_while_plugged_in"], &off["screen_timeout_ms"]),
            (&json!(false), &json!(1), &json!(null)),
            "{off}"
        );
        assert!(off["note"].as_str().is_some_and(|n| n.contains("plugged in")), "{off}");
        assert_eq!(row(&g, "system", "screen_off_timeout"), None);
        assert!(off["restored"].as_array().is_some_and(|r| r.contains(&json!("screen_off_timeout"))), "{off}");
    }

    #[test]
    fn screen_awake_falls_back_to_the_setting_when_svc_changes_nothing() {
        let g = Fake { stayon_ignored: true, ..fake(0) };
        let (state, priors) = screen_awake(&g, &Awake::On, 7).expect("on");
        assert_eq!(state["stay_on_while_plugged_in"], 7);
        assert!(g.log.borrow().contains(&"settings put global stay_on_while_plugged_in 7".to_owned()), "{:?}", g.log.borrow());
        assert_eq!(priors[0], (Setting::StayOn, "0".to_owned()));
        assert_eq!(priors.len(), 1, "an unset timeout has no prior to put back");
    }

    #[test]
    fn screen_awake_off_with_no_priors_turns_stay_on_off_and_a_read_changes_nothing() {
        let g = fake(0);
        g.rows.borrow_mut().insert(("global".into(), "stay_on_while_plugged_in".into()), "3".into());
        let (state, _) = screen_awake(&g, &Awake::Read, 7).expect("read");
        assert_eq!((&state["on"], &state["stay_on_while_plugged_in"], &state["commands"]), (&json!(true), &json!(3), &json!([])));
        let (state, _) = screen_awake(&g, &Awake::Off(Vec::new()), 7).expect("off");
        assert_eq!((&state["on"], &state["commands"]), (&json!(false), &json!(["svc power stayon false"])));
    }

    #[test]
    fn each_field_is_set_through_its_command_and_read_back() {
        let g = fake(0);
        let req = SystemRequest::parse(&json!({"dnd": "alarms", "animation_scale": 0, "brightness": 40, "screen_timeout_ms": 1800000}))
            .expect("req");
        let s = system(&g, &req).expect("system");
        assert_eq!(s["dnd"], "alarms");
        assert_eq!(
            (&s["animation_scale"], &s["brightness"], &s["brightness_auto"], &s["screen_timeout_ms"]),
            (&json!(0.0), &json!(40), &json!(false), &json!(1_800_000))
        );
        assert_eq!(s["animation_scales"], json!({"window": 0.0, "transition": 0.0, "animator": 0.0}));
        let log = g.log.borrow();
        assert_eq!(
            &log[..9],
            [
                "cmd notification set_dnd alarms",
                "settings get global zen_mode",
                "settings put global window_animation_scale 0.0",
                "settings get global window_animation_scale",
                "settings put global transition_animation_scale 0.0",
                "settings get global transition_animation_scale",
                "settings put global animator_duration_scale 0.0",
                "settings get global animator_duration_scale",
                "settings put system screen_brightness_mode 0",
            ]
        );
        assert!(
            log.contains(&"settings put system screen_brightness 40".to_owned())
                && log.contains(&"settings put system screen_off_timeout 1800000".to_owned())
        );
        assert_eq!(s["commands"].as_array().map(Vec::len), Some(7), "{s}");
    }

    #[test]
    fn a_read_changes_nothing_and_says_what_is_unset() {
        let g = fake(0);
        let s = system(&g, &SystemRequest::default()).expect("read");
        assert_eq!(
            (&s["dnd"], &s["animation_scale"], &s["brightness"], &s["screen_timeout_ms"], &s["commands"]),
            (&Value::Null, &Value::Null, &Value::Null, &Value::Null, &json!([]))
        );
        assert!(g.log.borrow().iter().all(|l| l.starts_with("settings get ")), "{:?}", g.log.borrow());
        // Back to one scale each: a mixed state reads as no single scale.
        g.rows.borrow_mut().insert(("global".into(), "window_animation_scale".into()), "1.0".into());
        g.rows.borrow_mut().insert(("global".into(), "transition_animation_scale".into()), "0.5".into());
        let mixed = system(&g, &SystemRequest::default()).expect("mixed");
        assert_eq!((&mixed["animation_scale"], &mixed["animation_scales"]["transition"]), (&Value::Null, &json!(0.5)));
        g.rows.borrow_mut().insert(("system".into(), "screen_brightness_mode".into()), "1".into());
        assert_eq!(system(&g, &SystemRequest::default()).expect("auto")["brightness_auto"], true);
    }

    #[test]
    fn a_refused_dnd_is_an_error_naming_the_command() {
        let g = fake(0);
        let e = run(&g, &["cmd".into(), "notification".into(), "set_dnd".into(), "quiet".into()], &mut Vec::new()).expect_err("unknown");
        assert!(e.contains("set_dnd quiet") && e.contains("Unknown dnd mode"), "{e}");
    }

    #[test]
    fn the_clock_reads_with_its_zone_and_skew() {
        let g = fake(1_800_000_030);
        let c = clock(&g, ClockRequest::Read, 1_800_000_000).expect("read");
        assert_eq!(
            c,
            json!({"auto_time": null, "epoch_s": 1_800_000_030i64, "time_zone": "America/Los_Angeles", "utc_offset": "-08:00", "utc_offset_s": -28_800, "host_epoch_s": 1_800_000_000i64, "skew_s": 30, "commands": []})
        );
    }

    #[test]
    fn the_clock_is_set_by_cmd_alarm_and_read_back() {
        let g = fake(1_700_000_000);
        let c = clock(&g, ClockRequest::parse(&json!({"time_s": 1_900_000_000})).expect("req"), 1_800_000_000).expect("set");
        assert_eq!((&c["epoch_s"], &c["commands"]), (&json!(1_900_000_000i64), &json!(["cmd alarm set-time 1900000000000"])));
        let c = clock(&g, ClockRequest::Host, 1_800_000_000).expect("host");
        assert_eq!((c["epoch_s"].as_i64(), c["skew_s"].as_i64()), (Some(1_800_000_000), Some(0)));
        clock(&g, ClockRequest::Set { epoch_ms: 1_900_000_000_000 }, 1_800_000_000).expect("off again");
        let c = clock(&g, ClockRequest::parse(&json!({"offset_s": -86_400})).expect("req"), 1_800_000_000).expect("offset");
        assert_eq!(c["epoch_s"], 1_899_913_600i64, "a day back from what the guest read");
    }

    #[test]
    fn an_image_without_set_time_falls_back_to_date_and_says_when_neither_works() {
        let g = Fake { no_alarm_set_time: true, ..fake(5) };
        let c = clock(&g, ClockRequest::Set { epoch_ms: 1_800_000_000_000 }, 1_800_000_000).expect("date");
        assert_eq!(c["commands"], json!(["cmd alarm set-time 1800000000000", "date -u 011508002027.00"]));
        let g = Fake { no_alarm_set_time: true, not_root: true, ..fake(5) };
        let e = clock(&g, ClockRequest::Set { epoch_ms: 1_800_000_000_000 }, 0).expect_err("neither");
        assert!(e.contains("Unknown command: set-time") && e.contains("then") && e.contains("Operation not permitted"), "{e}");
    }

    #[test]
    fn a_clock_that_ignores_the_set_is_an_error() {
        let g = Fake { frozen: true, ..fake(5) };
        let e = clock(&g, ClockRequest::Set { epoch_ms: 1_800_000_000_000 }, 0).expect_err("ignored");
        assert_eq!(e, "the guest's clock reads 5 after setting 1800000000");
        let e = clock(&fake(5), ClockRequest::Offset { ms: -10_000_000 }, 0).expect_err("before 1970");
        assert!(e.contains("before 1970"), "{e}");
    }
}
