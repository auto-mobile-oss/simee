//! iOS's settings methods on Android devices (#159): `appearance` (`cmd uimode night`), `privacy`
//! (`pm grant|revoke`, `deny` and `reset` with `pm set|clear-permission-flags`, `read` from `dumpsys package`, or an app-op for an app built before runtime permissions; #2470), `content_size`
//! (`settings put system font_scale`), and Android's own `display_density` (`wm density` / `wm
//! size`). Each runs over adb's shell and reads back what it set; a reading that isn't what was set
//! is an error. `privacy`, `content_size` and `display_density` answer with that reading and the
//! commands they ran; `appearance` answers null when it sets, as on iOS (its core MCP tool stays as
//! small as it was), and `{mode}` when it reads. The mappings and the reading of the output are `sim_core::android_settings`'.

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::accessibility;
use sim_core::android_settings::{self as settings, Argv, Display, FontSize, Night};
use sim_core::device::{PrivacyAction, privacy_granted};
use sim_core::fault::refusal;
use sim_core::platform::Platform;

use crate::android_fault::Shell;
use crate::params::{need_str, opt_bool, str_param};

/// The methods this module serves.
pub(crate) const METHODS: [&str; 6] = ["appearance", "privacy", "content_size", "display_density", "accessibility", "accessibility_reset"];

/// One `privacy` call, its parameters checked.
#[derive(Debug, PartialEq)]
pub(crate) struct PrivacyCall {
    action: PrivacyAction,
    service: String,
    package: String,
}

/// One call's request, its parameters checked.
#[derive(Debug, PartialEq)]
pub(crate) enum Plan {
    Appearance(Night),
    /// `appearance` with no `mode`: the night mode in force (#4207).
    AppearanceRead,
    Privacy(PrivacyCall),
    ContentSize(FontSize),
    /// No size: the one in force, nothing set.
    ContentSizeRead,
    Display(Display),
    Accessibility(sim_core::accessibility::Request),
    AccessibilityReset,
}

/// The parameters of `method` as a [`Plan`], checked before adb is looked for, so a bad call says
/// so on a stopped device too.
pub(crate) fn parse(method: &str, p: &Value) -> Result<Plan, String> {
    Ok(match method {
        "appearance" => match str_param(p, "mode") {
            Some(mode) => Plan::Appearance(Night::parse(mode)?),
            None => Plan::AppearanceRead,
        },
        "privacy" => {
            // Every missing parameter is said before any value is checked; a read takes every service
            // by default.
            let action = need_str(p, "action")?;
            let service = match str_param(p, "service") {
                Some(s) => s,
                None if action == "read" => "all",
                None => need_str(p, "service")?,
            };
            let bundle = need_str(p, "bundle_id")?;
            let action = PrivacyAction::parse(action)?;
            if !settings::is_permission_name(service) {
                // A service name is checked here; the permissions it means depend on the API level.
                settings::service_permissions(service, u32::MAX)?;
            }
            let (service, package) = (service.to_owned(), sim_android::apps::package_name(bundle)?.to_owned());
            Plan::Privacy(PrivacyCall { action, service, package })
        }
        "content_size" => match p.get("size").filter(|v| !v.is_null()) {
            Some(size) => Plan::ContentSize(FontSize::parse(&size.as_str().map_or_else(|| size.to_string(), str::to_owned))?),
            None => Plan::ContentSizeRead,
        },
        "display_density" => {
            let dpi = match p.get("dpi").filter(|v| !v.is_null()) {
                Some(v) => Some(v.as_u64().ok_or_else(|| format!("`dpi` must be a whole number, not {v}"))?),
                None => None,
            };
            Plan::Display(Display::new(dpi, str_param(p, "resolution"), opt_bool(p, "reset")?.unwrap_or(false))?)
        }
        "accessibility" => Plan::Accessibility(sim_core::accessibility::Request::parse(p)?),
        "accessibility_reset" => Plan::AccessibilityReset,
        other => return Err(format!("`{other}` isn't an Android settings method")),
    })
}

/// Dispatches [`METHODS`].
pub(crate) fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    let plan = parse(method, p)?;
    let api = d.avd.as_ref().and_then(|a| a.api_level());
    let adb = d.adb(android)?;
    apply(&adb, api, &plan)
}

/// Whether TalkBack runs on `d` now (`screen_reader_nav`, #673).
pub(crate) fn talkback_runs(android: &Android, d: &Device) -> Result<bool, String> {
    let adb = d.adb(android)?;
    accessibility::reader_runs(&mut AdbExec { sh: &adb, ran: Vec::new() }, Platform::Android)
}

/// Runs one command that changes something; output that exited non-zero or reads as a refusal
/// is an error naming it.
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

/// The user the device is in front as: the driver's (10) on Android Automotive. 0 when it can't say.
fn current_user(sh: &impl Shell) -> Result<u32, String> {
    let out = read(sh, &vec!["am".to_owned(), "get-current-user".to_owned()])?;
    Ok(sim_core::android_users::parse_current(&out).unwrap_or(0))
}

/// Runs one command that reads; its output whatever it exited with (the parser decides).
fn read(sh: &impl Shell, argv: &Argv) -> Result<String, String> {
    sh.run(argv).map(|(out, _)| out)
}

/// The device's API level: the AVD's image's, else the guest's own `ro.build.version.sdk`.
fn api_level(sh: &impl Shell, known: Option<u32>) -> Result<u32, String> {
    if let Some(api) = known {
        return Ok(api);
    }
    let out = read(sh, &vec!["getprop".to_owned(), "ro.build.version.sdk".to_owned()])?;
    out.trim().parse().map_err(|_| format!("ro.build.version.sdk is `{}`", out.trim()))
}

/// `content_size`'s answer for the `scale` read (`None`: no setting) and the size `asked` for, if
/// one was. The sizes that share a scale read back as one: the size asked for is the answer, else
/// the smallest, and all of them are named so the collision is visible.
fn text_size(asked: Option<&str>, scale: Option<f64>, ran: &[String]) -> Value {
    let in_force = scale.unwrap_or(settings::DEFAULT_FONT_SCALE);
    let size = asked.or_else(|| settings::size_of_scale(in_force));
    let mut out = json!({"size": size, "font_scale": scale, "commands": ran});
    let same = settings::sizes_of_scale(in_force);
    if same.len() > 1 {
        out["shared_scale_with"] = json!(same);
    }
    out
}

/// Carries out a [`Plan`] and reads back what it set.
pub(crate) fn apply(sh: &impl Shell, api: Option<u32>, plan: &Plan) -> Result<Value, String> {
    let mut ran = Vec::new();
    match plan {
        Plan::Appearance(night) => {
            run(sh, &night.set(), &mut ran)?;
            let now = settings::parse_night(&read(sh, &settings::night_get())?);
            if now.as_deref() != Some(night.name()) {
                return Err(format!("the night mode reads {} after setting {}", now.as_deref().unwrap_or("nothing"), night.name()));
            }
            Ok(Value::Null)
        }
        Plan::AppearanceRead => {
            let out = read(sh, &settings::night_get())?;
            let mode = settings::parse_night(&out).ok_or_else(|| format!("the night mode wasn't readable from `{}`", out.trim()))?;
            // Read with `adb shell cmd uimode`: the stock tool's path.
            Ok(json!({"mode": mode, "backend_used": "stock"}))
        }
        Plan::ContentSize(size) => {
            let user = current_user(sh)?;
            run(sh, &settings::for_user(size.set(), user), &mut ran)?;
            let scale = settings::parse_font_scale(&read(sh, &settings::for_user(settings::font_scale_get(), user))?)?;
            let in_force = scale.unwrap_or(settings::DEFAULT_FONT_SCALE);
            if (in_force - size.scale()).abs() > 1e-6 {
                return Err(format!("font_scale reads {in_force} after setting {}", size.scale()));
            }
            Ok(text_size(size.name(), scale, &ran))
        }
        Plan::ContentSizeRead => {
            let get = settings::for_user(settings::font_scale_get(), current_user(sh)?);
            let scale = settings::parse_font_scale(&read(sh, &get)?)?;
            Ok(text_size(None, scale, &ran))
        }
        Plan::Display(want) => {
            for cmd in want.commands() {
                run(sh, &cmd, &mut ran)?;
            }
            let [density, size] = settings::display_get();
            let state = settings::parse_display(&read(sh, &density)?, &read(sh, &size)?);
            if let Some(why) = state.mismatch(want) {
                return Err(why);
            }
            let mut out = serde_json::to_value(state).map_err(|e| e.to_string())?;
            out["commands"] = json!(ran);
            Ok(out)
        }
        Plan::Privacy(call) => privacy(sh, api, call, ran),
        Plan::Accessibility(req) => {
            let mut adb = AdbExec { sh, ran: Vec::new() };
            accessibility::apply(&mut adb, Platform::Android, api_level(sh, api)?, req)
        }
        Plan::AccessibilityReset => {
            let mut adb = AdbExec { sh, ran: Vec::new() };
            accessibility::reset(&mut adb, Platform::Android, api_level(sh, api)?)
        }
    }
}

/// [`accessibility::Exec`] over the guest's shell.
struct AdbExec<'a, S: Shell> {
    sh: &'a S,
    ran: Vec<String>,
}

impl<S: Shell> accessibility::Exec for AdbExec<'_, S> {
    fn run(&mut self, argv: &Argv) -> Result<String, String> {
        run(self.sh, argv, &mut self.ran)
    }

    fn read(&mut self, argv: &Argv) -> Result<String, String> {
        read(self.sh, argv)
    }
}

fn privacy(sh: &impl Shell, api: Option<u32>, call: &PrivacyCall, mut ran: Vec<String>) -> Result<Value, String> {
    let PrivacyCall { action, service, package } = call;
    let grant = *action == PrivacyAction::Grant;
    let mut wanted = match settings::is_permission_name(service) {
        true => vec![service.clone()],
        false => settings::service_permissions(service, api_level(sh, api)?)?,
    };
    let user = current_user(sh)?;
    let before = settings::parse_package_for(&read(sh, &settings::package_get(package))?, package, user)?;
    if service == "all" && matches!(action, PrivacyAction::Read | PrivacyAction::Reset) {
        // The whole app: every runtime permission it has, its own included.
        for p in &before.runtime {
            if !wanted.contains(p) {
                wanted.push(p.clone());
            }
        }
    }
    let change = settings::privacy(package, *action, &wanted, &before, service)?;
    for cmd in &change.commands {
        run(sh, &settings::for_user(cmd.clone(), user), &mut ran)?;
    }
    let after = settings::parse_package_for(&read(sh, &settings::package_get(package))?, package, user)?;
    let mut permissions = serde_json::Map::new();
    let mut states = serde_json::Map::new();
    for p in wanted.iter().filter(|p| before.requested.contains(p)) {
        let granted = after.granted.get(p).copied();
        let flags = after.flags.get(p).cloned().unwrap_or_default();
        let state = settings::permission_state(granted, &flags);
        if change.permissions.contains(p) {
            match action.expected() {
                Some(want) if !grant && state != want => {
                    return Err(format!("{p} reads {} after `{}` (wanted {})", state.as_str(), action.as_str(), want.as_str()));
                }
                _ if matches!(action, PrivacyAction::Grant | PrivacyAction::Revoke) && granted != Some(grant) => {
                    return Err(format!(
                        "{p} reads granted={} after `pm {}`",
                        granted.map_or("nothing".into(), |g| g.to_string()),
                        verb(grant)
                    ));
                }
                _ => {}
            }
        }
        permissions.insert(p.clone(), json!(granted));
        states.insert(p.clone(), json!({"state": state.as_str(), "granted": granted, "flags": flags}));
    }
    let mut app_ops = serde_json::Map::new();
    for op in wanted.iter().filter(|p| before.requested.contains(p)).filter_map(|p| settings::app_op(p)) {
        if app_ops.contains_key(op) {
            continue;
        }
        let mode = settings::parse_app_op(&read(sh, &settings::for_user(settings::app_op_get(package, op), user))?, op);
        if let Some((_, want)) = change.app_ops.iter().find(|(o, _)| o == op)
            && mode.as_deref() != Some(want.as_str())
        {
            return Err(format!("app-op {op} reads {} after setting {want}", mode.as_deref().unwrap_or("nothing")));
        }
        app_ops.insert(op.to_owned(), json!(mode));
    }
    Ok(json!({
        "bundle_id": package,
        "service": service,
        "action": action.as_str(),
        "granted": privacy_granted(*action, states.values().filter_map(|s| s["state"].as_str())),
        "target_sdk": after.target_sdk,
        "permissions": permissions,
        "states": states,
        "app_ops": app_ops,
        "commands": ran,
    }))
}

fn verb(grant: bool) -> &'static str {
    if grant { "grant" } else { "revoke" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    /// A guest that keeps the settings each command changes and answers reads from them, the way
    /// the real tools print.
    #[derive(Default)]
    struct Guest {
        log: RefCell<Vec<String>>,
        state: RefCell<BTreeMap<String, String>>,
        target_sdk: u32,
        /// A command whose words start with this fails as `pm` does.
        refuse: Option<&'static str>,
        /// The current user; 0 for a phone's.
        user: u32,
        /// Commands that change nothing (a guest that ignores them).
        inert: bool,
    }

    impl Guest {
        fn get(&self, key: &str) -> Option<String> {
            self.state.borrow().get(key).cloned()
        }
        fn set(&self, key: &str, value: Option<&str>) {
            if self.inert {
                return;
            }
            let mut s = self.state.borrow_mut();
            match value {
                Some(v) => s.insert(key.to_owned(), v.to_owned()),
                None => s.remove(key),
            };
        }
        fn dumpsys(&self) -> String {
            let mut out = format!("Packages:\n  Package [com.example.app] (1):\n    versionCode=1 targetSdk={}\n", self.target_sdk);
            out += "    requested permissions:\n      android.permission.CAMERA\n      android.permission.ACCESS_FINE_LOCATION\n";
            out += "      android.permission.ACCESS_COARSE_LOCATION\n";
            if self.user != 0 {
                // The first user holds everything, and none of it is the current user's.
                out += "    User 0: installed=true\n      runtime permissions:\n        android.permission.CAMERA: granted=true\n";
            }
            out += &format!("    User {}: installed=true\n      runtime permissions:\n", self.user);
            for p in ["CAMERA", "ACCESS_FINE_LOCATION", "ACCESS_COARSE_LOCATION"] {
                let g = self.get(&format!("perm:{p}")).unwrap_or("false".into());
                let f = self.get(&format!("flags:{p}")).map(|f| format!(", flags=[ {f} ]")).unwrap_or_default();
                out += &format!("        android.permission.{p}: granted={g}{f}\n");
            }
            out
        }
    }

    impl Shell for Guest {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            let line = argv.join(" ");
            self.log.borrow_mut().push(line.clone());
            if self.refuse.is_some_and(|r| line.starts_with(r)) {
                return Ok(("Exception occurred while executing 'grant':\njava.lang.SecurityException: nope\n".into(), Some(255)));
            }
            let mut w: Vec<&str> = argv.iter().map(String::as_str).collect();
            // Every per-user command names the current user, or acts on the first one.
            let user = self.user.to_string();
            match w.iter().position(|a| *a == "--user") {
                Some(i) if w.get(i + 1) == Some(&user.as_str()) => drop(w.drain(i..i + 2)),
                None if self.user == 0 || !matches!(w[0], "settings" | "pm" | "appops") => {}
                _ => return Ok(("wrong user\n".into(), Some(1))),
            }
            let out = match w.as_slice() {
                ["am", "get-current-user"] => format!("{user}\n"),
                ["cmd", "uimode", "night"] => format!("Night mode: {}\n", self.get("night").unwrap_or("no".into())),
                ["cmd", "uimode", "night", m] => {
                    self.set("night", Some(m));
                    format!("Night mode: {m}\n")
                }
                ["settings", "get", "system", "font_scale"] => self.get("font_scale").unwrap_or("null".into()),
                ["settings", "put", "system", "font_scale", v] => {
                    self.set("font_scale", Some(v));
                    String::new()
                }
                ["settings", "delete", "system", "font_scale"] => {
                    self.set("font_scale", None);
                    "Deleted 1 rows\n".into()
                }
                ["settings", "get", ns, key] => self.get(&format!("{ns}/{key}")).unwrap_or("null".into()),
                ["settings", "put", ns, key, v] => {
                    self.set(&format!("{ns}/{key}"), Some(v));
                    String::new()
                }
                ["settings", "delete", ns, key] => {
                    self.set(&format!("{ns}/{key}"), None);
                    "Deleted 1 rows\n".into()
                }
                ["wm", "density"] => {
                    let o = self.get("density").map(|d| format!("Override density: {d}\n")).unwrap_or_default();
                    format!("Physical density: 420\n{o}")
                }
                ["wm", "size"] => {
                    let o = self.get("size").map(|d| format!("Override size: {d}\n")).unwrap_or_default();
                    format!("Physical size: 1080x2400\n{o}")
                }
                ["wm", "density", "reset"] => {
                    self.set("density", None);
                    String::new()
                }
                ["wm", "size", "reset"] => {
                    self.set("size", None);
                    String::new()
                }
                ["wm", "density", v] => {
                    self.set("density", Some(v));
                    String::new()
                }
                ["wm", "size", v] => {
                    self.set("size", Some(v));
                    String::new()
                }
                ["getprop", "ro.build.version.sdk"] => "34\n".into(),
                ["dumpsys", "package", "com.example.app"] => self.dumpsys(),
                ["dumpsys", "package", _] => "Unable to find package\n".into(),
                ["pm", "set-permission-flags", "com.example.app", perm, "user-set", "user-fixed"] => {
                    self.set(&format!("flags:{}", perm.trim_start_matches("android.permission.")), Some("USER_SET|USER_FIXED"));
                    String::new()
                }
                ["pm", "clear-permission-flags", "com.example.app", perm, "user-set", "user-fixed"] => {
                    self.set(&format!("flags:{}", perm.trim_start_matches("android.permission.")), None);
                    String::new()
                }
                ["pm", verb, "com.example.app", perm] => {
                    let p = perm.strip_prefix("android.permission.").unwrap_or(perm);
                    // An app built before runtime permissions keeps what pm says.
                    if self.target_sdk >= 23 {
                        self.set(&format!("perm:{p}"), Some(if *verb == "grant" { "true" } else { "false" }));
                    }
                    String::new()
                }
                ["appops", "set", "com.example.app", op, mode] => {
                    self.set(&format!("op:{op}"), Some(mode));
                    String::new()
                }
                ["appops", "get", "com.example.app", op] => match self.get(&format!("op:{op}")) {
                    Some(m) => format!("{op}: {m}; time=+1s ago\n"),
                    None => "No operations.\n".into(),
                },
                _ => return Ok((format!("fake guest: {line}\n"), Some(1))),
            };
            Ok((out, Some(0)))
        }
    }

    fn guest() -> Guest {
        Guest { target_sdk: 34, ..Guest::default() }
    }

    fn go(g: &Guest, method: &str, p: Value) -> Result<Value, String> {
        apply(g, Some(34), &parse(method, &p)?)
    }

    /// #5129: Android Automotive's apps run as the driver's user (10); user 0 has the permission here.
    #[test]
    fn privacy_and_content_size_act_on_the_current_user() {
        let g = Guest { user: 10, ..guest() };
        let camera = |action: &str| json!({"action": action, "service": "camera", "bundle_id": "com.example.app"});
        let before = go(&g, "privacy", camera("read")).expect("read");
        assert_eq!(before["permissions"]["android.permission.CAMERA"], json!(false), "{before}");
        let granted = go(&g, "privacy", camera("grant")).expect("grant");
        assert_eq!(granted["commands"], json!(["pm grant --user 10 com.example.app android.permission.CAMERA"]));
        assert_eq!(granted["permissions"]["android.permission.CAMERA"], json!(true), "{granted}");
        let size = go(&g, "content_size", json!({"size": "extra-large"})).expect("size");
        assert_eq!(size["commands"], json!(["settings --user 10 put system font_scale 1.15"]));
        assert_eq!(go(&g, "content_size", json!({})).expect("read")["font_scale"], json!(1.15));
    }

    #[test]
    fn the_settings_methods_work_on_both_platforms_and_display_density_on_android() {
        use sim_core::platform::Platform;
        for m in ["appearance", "privacy", "content_size"] {
            assert_eq!(crate::platforms(m), Platform::ALL, "{m}");
        }
        assert_eq!(crate::platforms("display_density"), [Platform::Android]);
    }

    #[test]
    fn appearance_sets_and_reads_back_the_night_mode() {
        let g = guest();
        assert_eq!(go(&g, "appearance", json!({"mode": "dark"})), Ok(Value::Null));
        assert_eq!(*g.log.borrow(), ["cmd uimode night yes", "cmd uimode night"], "each set is read back");
        assert_eq!(go(&g, "appearance", json!({"mode": "auto"})), Ok(Value::Null));
        assert_eq!(g.get("night").as_deref(), Some("auto"));
        assert_eq!(go(&g, "appearance", json!({"mode": "light"})), Ok(Value::Null));
        assert_eq!(g.get("night").as_deref(), Some("no"));
        assert!(parse("appearance", &json!({"mode": "sepia"})).expect_err("mode").starts_with("unknown mode `sepia`"));
        // No mode is a read of the night mode in force, nothing set (#4207).
        assert_eq!(parse("appearance", &json!({})), Ok(Plan::AppearanceRead));
        let g = guest();
        assert_eq!(go(&g, "appearance", json!({"mode": "dark"})), Ok(Value::Null));
        g.log.borrow_mut().clear();
        assert_eq!(go(&g, "appearance", json!({})), Ok(json!({"mode": "dark", "backend_used": "stock"})));
        assert_eq!(*g.log.borrow(), ["cmd uimode night"], "a read runs no set");
        let inert = Guest { inert: true, ..guest() };
        assert_eq!(go(&inert, "appearance", json!({"mode": "dark"})), Err("the night mode reads light after setting dark".into()));
    }

    #[test]
    fn content_size_sets_a_font_scale_and_reset_removes_it() {
        let g = guest();
        let r = go(&g, "content_size", json!({"size": "extra-extra-large"})).expect("xxl");
        assert_eq!(r, json!({"size": "extra-extra-large", "font_scale": 1.3, "commands": ["settings put system font_scale 1.3"]}));
        assert_eq!(go(&g, "content_size", json!({"size": 4})).expect("index")["font_scale"], 1.15);
        // The four largest accessibility sizes share 2.0: the size asked for is the answer, and the
        // collision is reported.
        let big = go(&g, "content_size", json!({"size": 11})).expect("11");
        assert_eq!(big["size"], "accessibility-extra-extra-extra-large", "{big}");
        assert_eq!(big["shared_scale_with"].as_array().map(Vec::len), Some(4), "{big}");
        let reset = go(&g, "content_size", json!({"size": "reset"})).expect("reset");
        assert_eq!(reset, json!({"size": "large", "font_scale": null, "commands": ["settings delete system font_scale"]}));
        assert!(parse("content_size", &json!({"size": 12})).expect_err("12").starts_with("unknown size `12`"));
        // No size is a read of the one in force, nothing set.
        assert_eq!(parse("content_size", &json!({})), Ok(Plan::ContentSizeRead));
        assert_eq!(go(&g, "content_size", json!({})), Ok(json!({"size": "large", "font_scale": null, "commands": []})));
        go(&g, "content_size", json!({"size": 11})).expect("11");
        g.log.borrow_mut().clear();
        let read = go(&g, "content_size", json!({})).expect("a read");
        assert_eq!((&read["font_scale"], &read["size"]), (&json!(2.0), &json!("accessibility-large")), "{read}");
        assert_eq!(read["shared_scale_with"].as_array().map(Vec::len), Some(4), "{read}");
        assert_eq!(*g.log.borrow(), ["am get-current-user", "settings get system font_scale"], "a read runs no set");
        let inert = Guest { inert: true, ..guest() };
        assert_eq!(go(&inert, "content_size", json!({"size": "small"})), Err("font_scale reads 1 after setting 0.85".into()));
    }

    #[test]
    fn accessibility_runs_settings_over_adb_reads_every_field_and_resets() {
        let g = Guest { target_sdk: 34, ..Guest::default() };
        let r = go(&g, "accessibility", json!({"text_size": "extra-large"})).expect("text size");
        assert_eq!(r["fields"]["text_size"]["value"], "extra-large");
        assert_eq!(r["commands"], json!(["settings put system font_scale 1.15"]));
        assert_eq!(r["fields"]["reduce_transparency"]["supported"], false);
        assert_eq!(go(&g, "accessibility", json!({"invert": "yes"})), Err("`invert` must be true or false".into()));
        let reset = go(&g, "accessibility_reset", json!({})).expect("reset");
        assert_eq!(reset["fields"]["text_size"]["value"], "large");
        assert_eq!(g.get("font_scale"), None);
    }

    #[test]
    fn display_density_sets_reads_and_resets() {
        let g = guest();
        let read = go(&g, "display_density", json!({})).expect("read");
        assert_eq!(read["dpi"], 420);
        assert_eq!(read["override_dpi"], Value::Null);
        assert_eq!(read["commands"], json!([]));
        let set = go(&g, "display_density", json!({"dpi": 320, "resolution": "720x1600"})).expect("set");
        assert_eq!(set["commands"], json!(["wm density 320", "wm size 720x1600"]));
        assert_eq!(
            (set["dpi"].clone(), set["physical_dpi"].clone(), set["resolution"].clone()),
            (json!(320), json!(420), json!("720x1600"))
        );
        let reset = go(&g, "display_density", json!({"reset": true})).expect("reset");
        assert_eq!(reset["commands"], json!(["wm density reset", "wm size reset"]));
        assert_eq!((reset["dpi"].clone(), reset["override_resolution"].clone()), (json!(420), Value::Null));
        assert!(parse("display_density", &json!({"dpi": "high"})).expect_err("dpi").contains("whole number"));
        assert!(parse("display_density", &json!({"dpi": 300, "reset": true})).expect_err("both").contains("reset takes no"));
        let inert = Guest { inert: true, ..guest() };
        assert_eq!(go(&inert, "display_density", json!({"dpi": 300})), Err("the density reads Some(420) after setting 300".into()));
    }

    #[test]
    fn privacy_grants_and_revokes_what_the_app_requests_and_reads_it_back() {
        let g = guest();
        let r = go(&g, "privacy", json!({"action": "grant", "service": "location", "bundle_id": "com.example.app"})).expect("grant");
        assert_eq!(
            r["commands"],
            json!([
                "pm grant com.example.app android.permission.ACCESS_FINE_LOCATION",
                "pm grant com.example.app android.permission.ACCESS_COARSE_LOCATION"
            ])
        );
        assert_eq!(r["permissions"]["android.permission.ACCESS_FINE_LOCATION"], true);
        assert_eq!(r["app_ops"], json!({"FINE_LOCATION": "default", "COARSE_LOCATION": "default"}));
        assert_eq!(r["target_sdk"], 34);
        let raw = go(&g, "privacy", json!({"action": "grant", "service": "android.permission.CAMERA", "bundle_id": "com.example.app"}));
        assert_eq!(raw.expect("raw")["permissions"], json!({"android.permission.CAMERA": true}));
        let off = go(&g, "privacy", json!({"action": "revoke", "service": "camera", "bundle_id": "com.example.app"})).expect("off");
        assert_eq!(off["permissions"], json!({"android.permission.CAMERA": false}));
        // `all` touches only what the app asks for.
        let all = go(&g, "privacy", json!({"action": "revoke", "service": "all", "bundle_id": "com.example.app"})).expect("all");
        assert_eq!(all["commands"].as_array().map(Vec::len), Some(3), "{all}");
        let e = go(&g, "privacy", json!({"action": "grant", "service": "microphone", "bundle_id": "com.example.app"}));
        assert!(e.expect_err("not requested").contains("doesn't request microphone"));
        let e = go(&g, "privacy", json!({"action": "grant", "service": "camera", "bundle_id": "com.missing"}));
        assert_eq!(e, Err("no package `com.missing` on the device".into()));
    }

    #[test]
    fn privacy_denies_resets_and_reads_each_permission_state() {
        let g = guest();
        let app = |action: &str, service: &str| json!({"action": action, "service": service, "bundle_id": "com.example.app"});
        let cam = "android.permission.CAMERA";
        let r = go(&g, "privacy", app("grant", "camera")).expect("grant");
        assert_eq!(r["states"][cam], json!({"state": "granted", "granted": true, "flags": []}));
        let r = go(&g, "privacy", app("deny", "camera")).expect("deny");
        assert_eq!(
            r["commands"],
            json!([
                format!("pm revoke com.example.app {cam}"),
                format!("pm set-permission-flags com.example.app {cam} user-set user-fixed")
            ])
        );
        assert_eq!(r["states"][cam], json!({"state": "denied", "granted": false, "flags": ["USER_SET", "USER_FIXED"]}));
        assert_eq!((r["action"].clone(), r["granted"].clone()), (json!("deny"), json!(false)));
        let r = go(&g, "privacy", app("reset", "camera")).expect("reset");
        assert_eq!(r["states"][cam], json!({"state": "not_determined", "granted": false, "flags": []}));
        // A read runs no command; without a service it reads every runtime permission the app has.
        let before = g.log.borrow().len();
        let r = go(&g, "privacy", json!({"action": "read", "bundle_id": "com.example.app"})).expect("read");
        assert_eq!(r["commands"], json!([]));
        assert_eq!(r["service"], "all");
        assert_eq!(r["states"].as_object().map(|o| o.len()), Some(3), "{r}");
        assert!(
            g.log.borrow()[before..]
                .iter()
                .all(|l| l == "am get-current-user" || l.starts_with("dumpsys") || l.starts_with("appops get") || l.starts_with("getprop"))
        );
        assert_eq!(r["granted"], false);
        // `granted` of a read is what it read, not what it did: one permission's, then all of them.
        go(&g, "privacy", app("grant", "camera")).expect("grant");
        assert_eq!(go(&g, "privacy", app("read", "camera")).expect("read")["granted"], true);
        assert_eq!(go(&g, "privacy", app("read", "all")).expect("read")["granted"], false, "location isn't");
        go(&g, "privacy", app("grant", "all")).expect("grant all");
        assert_eq!(go(&g, "privacy", app("read", "all")).expect("read")["granted"], true);
        // The whole app's reset reaches every runtime permission.
        let r = go(&g, "privacy", app("reset", "all")).expect("reset all");
        assert!(r["states"].as_object().expect("states").values().all(|s| s["state"] == "not_determined"), "{r}");
        // A reading that didn't change is an error.
        let inert = Guest { inert: true, ..guest() };
        let e = go(&inert, "privacy", app("deny", "camera")).expect_err("inert");
        assert_eq!(e, format!("{cam} reads not_determined after `deny` (wanted denied)"));
    }

    #[test]
    fn privacy_parameters_are_checked_before_the_device() {
        let p = |v: Value| parse("privacy", &v);
        assert!(
            p(json!({"action": "allow", "service": "camera", "bundle_id": "a.b"}))
                .expect_err("action")
                .contains("grant, revoke, deny, reset or read")
        );
        assert_eq!(p(json!({"action": "deny", "bundle_id": "a.b"})), Err("missing string parameter `service`".into()));
        assert!(p(json!({"action": "read", "bundle_id": "a.b"})).is_ok(), "a read takes every service by default");
        assert!(
            p(json!({"action": "grant", "service": "motion", "bundle_id": "a.b"})).expect_err("motion").contains("no Android equivalent")
        );
        assert!(p(json!({"action": "grant", "service": "camera", "bundle_id": "a b"})).is_err());
        // Notifications are a permission from API 33: a service name is accepted here, the level checked at the device.
        assert!(p(json!({"action": "grant", "service": "notifications", "bundle_id": "a.b"})).is_ok());
        let g = guest();
        let call = parse("privacy", &json!({"action": "grant", "service": "notifications", "bundle_id": "com.example.app"})).expect("ok");
        assert!(apply(&g, Some(32), &call).expect_err("API 32").contains("API 33"));
    }

    #[test]
    fn privacy_on_a_legacy_app_sets_its_app_ops() {
        let g = Guest { target_sdk: 22, ..guest() };
        let r = go(&g, "privacy", json!({"action": "revoke", "service": "camera", "bundle_id": "com.example.app"})).expect("legacy");
        assert_eq!(r["commands"], json!(["appops set com.example.app CAMERA ignore"]));
        assert_eq!(r["app_ops"], json!({"CAMERA": "ignore"}));
        assert_eq!(r["permissions"], json!({"android.permission.CAMERA": false}), "what dumpsys says, unchanged");
    }

    #[test]
    fn a_refused_command_or_a_reading_that_did_not_change_is_an_error() {
        let g = Guest { refuse: Some("pm grant"), ..guest() };
        let e = go(&g, "privacy", json!({"action": "grant", "service": "camera", "bundle_id": "com.example.app"})).expect_err("refused");
        assert_eq!(e, "`pm grant com.example.app android.permission.CAMERA` failed: java.lang.SecurityException: nope");
        let inert = Guest { inert: true, ..guest() };
        let e = go(&inert, "privacy", json!({"action": "grant", "service": "camera", "bundle_id": "com.example.app"})).expect_err("inert");
        assert_eq!(e, "android.permission.CAMERA reads granted=false after `pm grant`");
    }

    #[test]
    fn the_api_level_comes_from_the_guest_when_the_avd_does_not_say() {
        let g = guest();
        let call = parse("privacy", &json!({"action": "grant", "service": "camera", "bundle_id": "com.example.app"})).expect("ok");
        apply(&g, None, &call).expect("grant");
        assert_eq!(g.log.borrow().first().map(String::as_str), Some("getprop ro.build.version.sdk"));
    }

    /// The real adb path: `Adb::exec` against a fake adb whose guest `cmd` answers like uimode.
    #[cfg(unix)]
    #[test]
    fn appearance_reaches_the_guest_through_adb_exec() {
        use sim_android::{apps::Adb, testing::write_script};
        let root = sim_core::scratch::Scratch::new("sa-settings-adb");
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
            &guest.join("cmd"),
            r#"here="$(cd "$(dirname "$0")/.." && pwd)"
case "$*" in
  "uimode night") echo "Night mode: $(cat "$here/night" 2>/dev/null || echo no)";;
  "uimode night "*) echo "$3" > "$here/night"; echo "Night mode: $3";;
  *) echo "Unknown command: $*"; exit 1;;
esac"#,
        );
        let adb = Adb {
            adb: root.join("adb"),
            serial: "emulator-5554".into(),
            bundletool: None,
            pid_wait: std::time::Duration::ZERO,
            deadlines: sim_android::apps::Deadlines::default(),
            native: None,
        };
        assert_eq!(apply(&adb, Some(34), &Plan::Appearance(Night::Dark)), Ok(Value::Null));
        assert_eq!(std::fs::read_to_string(root.join("night")).expect("night").trim(), "yes");
    }
}
