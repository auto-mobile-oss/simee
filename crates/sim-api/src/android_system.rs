//! `system` and `clock` on Android (#2446): do not disturb, the animation scales, brightness, the
//! screen-off timeout and the guest's wall clock, each set and read back. They sit on the
//! settings provider (`android_settings_provider`, #2444: a put reads its key back) and on
//! `cmd notification`, `cmd alarm` and `date` for what isn't a setting. Two backends (#2428): stock is
//! adb's shell; native, the guest channel's calls, isn't built yet (`backend::DECLARED` says
//! missing), so `auto` runs stock. The parameters, commands and the reading of their output are
//! `sim_core::device_system`'s.

use serde_json::{Value, json};
use sim_core::awake::{self, Setting};
use sim_core::device_system::{self as sys, ClockRequest, Dnd, SystemRequest};
use sim_core::fault::refusal;
use sim_core::settings_provider::{Namespace, Request};

use crate::android_fault::Shell;
use crate::android_settings_provider::{SettingsCmd, Stock, run as run_settings};

/// What `system` and `clock` need of a guest: its shell and its `settings` command.
pub(crate) trait Guest: Shell + SettingsCmd {}
impl<T: Shell + SettingsCmd> Guest for T {}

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

/// `settings get` of one key.
pub(crate) fn get(sh: &impl SettingsCmd, ns: Namespace, key: &str) -> Result<Option<String>, String> {
    let req = Request::parse("get", ns.as_str(), Some(key), None, None)?;
    Ok(sim_core::settings_provider::parse_get(&sh.settings(&req.args())?))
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
        run_settings(&Stock(sh), &SystemRequest::put_request(ns, key, &value)?)?;
        ran.push(format!("settings put {} {key} {value}", ns.as_str()));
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
/// timeout has none: `settings put` can't write null back).
pub(crate) fn screen_awake(sh: &impl Guest, plan: &Awake) -> Result<(Value, Vec<(Setting, String)>), String> {
    let mut ran = Vec::new();
    let stay = || -> Result<u32, String> { Ok(awake::parse_stay_on(get(sh, Namespace::Global, awake::STAY_ON_KEY)?.as_deref())) };
    let put = |ns: Namespace, key: &str, value: &str, ran: &mut Vec<String>| -> Result<(), String> {
        run_settings(&Stock(sh), &SystemRequest::put_request(ns, key, value)?)?;
        ran.push(format!("settings put {} {key} {value}", ns.as_str()));
        Ok(())
    };
    let mut priors = Vec::new();
    let mut restored = Vec::new();
    match plan {
        Awake::Read => {}
        Awake::On => {
            let prior_stay = stay()?;
            let prior_timeout = get(sh, Namespace::System, sys::TIMEOUT_KEY)?.filter(|v| v.trim().parse::<u64>().is_ok());
            run(sh, &awake::stayon_args(true), &mut ran)?;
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
            run(sh, &awake::stayon_args(false), &mut ran)?;
        }
        Awake::Off(back) => {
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
    let mut state = json!({"on": plugs != 0, "stay_on_while_plugged_in": plugs, "screen_timeout_ms": timeout, "commands": ran});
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
    let read = |argv: &[String]| sh.run(argv).map(|(out, _)| out);
    let epoch = sys::parse_epoch(&read(&sys::read_args())?).ok_or("the guest's `date +%s` printed no time")?;
    let offset = sys::parse_utc_offset(&read(&sys::offset_args())?);
    let (zone, code) = sh.run(&["getprop".to_owned(), "persist.sys.timezone".to_owned()])?;
    let zone = if code == Some(0) { zone.trim() } else { "" };
    // With automatic time on, the network or the host's NITZ may move a set clock back.
    let auto = get(sh, Namespace::Global, "auto_time")?.map(|v| v.trim() == "1");
    Ok(json!({
        "auto_time": auto,
        "epoch_s": epoch,
        "time_zone": (!zone.is_empty()).then_some(zone),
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
        let (state, priors) = screen_awake(&g, &Awake::On).expect("on");
        assert_eq!(
            (&state["on"], &state["stay_on_while_plugged_in"], &state["screen_timeout_ms"]),
            (&json!(true), &json!(7), &json!(2_147_483_647i64))
        );
        assert_eq!(state["prior"], json!({"stay_on_while_plugged_in": 0, "screen_timeout_ms": 60000}));
        assert_eq!(priors, vec![(Setting::StayOn, "0".to_owned()), (Setting::ScreenTimeout, "60000".to_owned())]);
        assert!(g.log.borrow().contains(&"svc power stayon true".to_owned()), "{:?}", g.log.borrow());
        // The undo puts both back.
        let (state, _) = screen_awake(&g, &Awake::Off(priors)).expect("off");
        assert_eq!((&state["on"], &state["screen_timeout_ms"]), (&json!(false), &json!(60000)));
        assert_eq!(
            (row(&g, "global", "stay_on_while_plugged_in"), row(&g, "system", "screen_off_timeout")),
            (Some("0".into()), Some("60000".into()))
        );
        assert_eq!(state["restored"], json!(["stay_on_while_plugged_in", "screen_off_timeout"]));
    }

    #[test]
    fn screen_awake_falls_back_to_the_setting_when_svc_changes_nothing() {
        let g = Fake { stayon_ignored: true, ..fake(0) };
        let (state, priors) = screen_awake(&g, &Awake::On).expect("on");
        assert_eq!(state["stay_on_while_plugged_in"], 7);
        assert!(g.log.borrow().contains(&"settings put global stay_on_while_plugged_in 7".to_owned()), "{:?}", g.log.borrow());
        assert_eq!(priors[0], (Setting::StayOn, "0".to_owned()));
        assert_eq!(priors.len(), 1, "an unset timeout has no prior to put back");
    }

    #[test]
    fn screen_awake_off_with_no_priors_turns_stay_on_off_and_a_read_changes_nothing() {
        let g = fake(0);
        g.rows.borrow_mut().insert(("global".into(), "stay_on_while_plugged_in".into()), "3".into());
        let (state, _) = screen_awake(&g, &Awake::Read).expect("read");
        assert_eq!((&state["on"], &state["stay_on_while_plugged_in"], &state["commands"]), (&json!(true), &json!(3), &json!([])));
        let (state, _) = screen_awake(&g, &Awake::Off(Vec::new())).expect("off");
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
