//! `ime` on Android (#2438, #2770): list, enable, disable, set, current and reset the input
//! methods. Two backends (#2428): stock is adb's `ime` and `settings`; native is simee's guest
//! agent (`sim_android::settings_agent`, the app_process server `settings` and `content` use),
//! which lists through IInputMethodManager and runs the changes through the input_method service's
//! own shell command, from API 30 (the agent's floor). `ime` exits 0 on a refusal, so its output is
//! read for one and every change is read back, on both paths, into one result
//! (`sim_core::device_ime::outcome`). The parameters, commands, the agent's request and the reading
//! of each path's output are `sim_core::device_ime`'s.

use std::time::Duration;

use serde_json::Value;
use sim_core::device_ime::{self as ime, Action, ImeRequest};
use sim_core::settings_provider::{self as provider, Namespace, User};

use crate::android_settings_provider::SettingsCmd;

/// How long one native call may take: the agent's shell command is one synchronous transaction.
const LIMIT: Duration = Duration::from_secs(30);

/// What `ime` needs of a guest: its `ime` command (one line of `sim_core::device_ime`'s words,
/// which are validated and need no quoting), its `settings` command and `am get-current-user`.
pub(crate) trait Guest: SettingsCmd {
    /// Runs `ime <args>`: its output and whether it exited 0.
    fn ime(&self, args: &[String]) -> Result<(String, bool), String>;
    /// The user in the foreground.
    fn current_user(&self) -> Result<u32, String>;
}

impl Guest for sim_android::apps::Adb {
    fn ime(&self, args: &[String]) -> Result<(String, bool), String> {
        let (ok, out) = self.shell_output(&ime_line(args), self.deadlines.query)?;
        Ok((out, ok))
    }

    fn current_user(&self) -> Result<u32, String> {
        let (_, out) = self.shell_output("am get-current-user", self.deadlines.query)?;
        sim_core::android_users::parse_current(&out)
            .ok_or_else(|| format!("`am get-current-user` didn't name the current user: {}", out.trim()))
    }
}

/// Sends one request to simee's guest agent and returns its reply's fields (an `ok: false` reply
/// is an error with the agent's words).
pub(crate) trait Agent {
    fn request(&self, req: &Value) -> Result<Value, String>;
}

/// The native path's agent on a device: its adb, and the Android settings that say where its dex
/// comes from.
pub(crate) struct DeviceAgent<'a> {
    pub adb: sim_android::apps::Adb,
    pub android: &'a sim_android::Android,
}

impl Agent for DeviceAgent<'_> {
    fn request(&self, req: &Value) -> Result<Value, String> {
        self.adb.agent_request(&|| sim_android::settings_agent::local_dex(self.android), req, LIMIT)
    }
}

/// `ime`'s native check: the request reads, the device has adb, and this host can supply the
/// agent. Touches no device.
pub(crate) fn native_check<'a>(
    d: &sim_android::Device,
    android: &'a sim_android::Android,
    p: &Value,
) -> Result<(ImeRequest, DeviceAgent<'a>), String> {
    let req = ImeRequest::parse(p)?;
    let adb = d.adb(android)?;
    sim_android::settings_agent::available(android)?;
    Ok((req, DeviceAgent { adb, android }))
}

/// Runs `req` through the agent: the same result as [`run_ime`], with the input_method shell
/// command it ran as its `commands`. A SecurityException, an agent that never started and one whose
/// binders stayed dead after a restart (#4183) all stopped before it acted, so `auto` may run
/// stock for it.
pub(crate) fn run_native(agent: &impl Agent, req: &ImeRequest) -> Result<Value, String> {
    let denied = format!("{}: java.lang.SecurityException", req.action.name());
    let reply = agent.request(&req.agent_request()).map_err(|e| {
        let why = format!("ime {}: {e}", req.action.name());
        if e.contains(&denied) || sim_android::settings_agent::nothing_ran(&e) { sim_core::backend::refused(why) } else { why }
    })?;
    let state = ime::agent_state(&reply)?;
    let ran = req.agent_commands();
    if let Some(line) = ran.first() {
        if let Some(why) = sim_core::fault::refusal(&state.output) {
            return Err(format!("`{line}` failed: {why}"));
        }
        if state.code.is_some_and(|c| c != 0) {
            return Err(format!("`{line}` failed: {}", state.output.trim()));
        }
    }
    ime::outcome(req, state.before, state.enabled, state.current, state.installed, ran)
}

/// `ime <args>` as one shell line, each word single-quoted: an id may hold `$` (a nested class).
fn ime_line(args: &[String]) -> String {
    let words: Vec<String> = args.iter().map(|a| sim_core::intent::quote(a)).collect();
    format!("ime {}", words.join(" "))
}

/// Runs one `ime` command: its output, or why it failed (it exits 0 on a refusal, so the output
/// is read too).
fn ime_cmd(sh: &impl Guest, argv: &[String], ran: &mut Vec<String>) -> Result<String, String> {
    let line = format!("ime {}", argv.join(" "));
    let (out, ok) = sh.ime(argv)?;
    ran.push(line.clone());
    if let Some(why) = sim_core::fault::refusal(&out) {
        return Err(format!("`{line}` failed: {why}"));
    }
    if !ok {
        return Err(format!("`{line}` failed: {}", out.trim()));
    }
    Ok(out)
}

/// The ids `argv` prints (`ime list -s`, `-a -s`).
fn ids(sh: &impl Guest, argv: &[String]) -> Result<Vec<String>, String> {
    Ok(ime::parse_ids(&ime_cmd(sh, argv, &mut Vec::new())?))
}

/// The default method of `user` (the current user's when none is named, the user `ime` acts on).
fn current(sh: &impl Guest, user: Option<&User>) -> Result<Option<String>, String> {
    let req = provider::Request::parse(
        "get",
        Namespace::Secure.as_str(),
        Some(ime::DEFAULT_KEY),
        None,
        Some(user.cloned().unwrap_or(User::Current)),
    )?;
    Ok(provider::parse_get(&sh.settings(&req.args())?).as_deref().and_then(ime::parse_current))
}

/// `req` with the user it names as an id the stock commands take. `ime list` has no `--user`: it
/// lists the current user's methods, so a request for another user is refused before anything runs
/// (the native path lists any user's).
fn stock_request(sh: &impl Guest, req: &ImeRequest) -> Result<ImeRequest, String> {
    let Some(user) = &req.user else { return Ok(req.clone()) };
    let now = sh.current_user()?;
    let asked = match user {
        User::Id(n) => *n,
        User::Current => now,
    };
    if asked != now {
        return Err(format!(
            "stock `ime list` lists only the current user's input methods (user {now}), not user {asked}'s: use backend native"
        ));
    }
    Ok(ImeRequest { user: Some(User::Id(asked)), ..req.clone() })
}

/// Runs `req` and returns the state after it: `{action, current, enabled, installed?, previous?,
/// commands}`. `previous` is the default before a `set`, to set again to restore it.
pub(crate) fn run_ime(sh: &impl Guest, req: &ImeRequest) -> Result<Value, String> {
    let req = &stock_request(sh, req)?;
    let mut ran = Vec::new();
    let before = current(sh, req.user.as_ref())?;
    if let Some(argv) = req.command() {
        ime_cmd(sh, &argv, &mut ran)?;
    }
    let enabled = ids(sh, &ime::enabled_args())?;
    let now = current(sh, req.user.as_ref())?;
    let installed = if req.action == Action::List { Some(ids(sh, &ime::installed_args())?) } else { None };
    ime::outcome(req, before, enabled, now, installed, ran)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::android_settings_provider::SettingsCmd;
    use serde_json::json;
    use sim_core::settings_provider as provider;
    use std::cell::RefCell;

    const LATIN: &str = "com.google.android.inputmethod.latin/com.android.inputmethod.latin.LatinIME";
    const CUSTOM: &str = "com.example.ime/.Service";

    /// A guest with two installed methods, the first enabled and the default.
    struct Fake {
        log: RefCell<Vec<String>>,
        enabled: RefCell<Vec<String>>,
        default: RefCell<Option<String>>,
        /// `ime set` and `ime enable` exit 0 and change nothing.
        ignores: bool,
        /// The user in the foreground.
        foreground: u32,
        /// What user 0 (a read with no `--user`) has as its default, when it isn't the foreground
        /// user's: the one state above belongs to the foreground user.
        system_default: Option<String>,
    }

    fn fake() -> Fake {
        Fake {
            log: RefCell::default(),
            enabled: RefCell::new(vec![LATIN.into()]),
            default: RefCell::new(Some(LATIN.into())),
            ignores: false,
            foreground: 0,
            system_default: None,
        }
    }

    impl SettingsCmd for Fake {
        fn settings(&self, args: &[String]) -> Result<String, String> {
            self.log.borrow_mut().push(provider::command_line(args));
            match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                ["get", "secure", "default_input_method"] if self.system_default.is_some() => {
                    Ok(self.system_default.clone().unwrap_or_default() + "\n")
                }
                ["get", "secure", "default_input_method"] | ["--user", _, "get", "secure", "default_input_method"] => {
                    Ok(self.default.borrow().clone().unwrap_or("null".into()) + "\n")
                }
                other => Err(format!("fake settings: {other:?}")),
            }
        }
    }

    impl Guest for Fake {
        fn current_user(&self) -> Result<u32, String> {
            Ok(self.foreground)
        }

        fn ime(&self, argv: &[String]) -> Result<(String, bool), String> {
            self.log.borrow_mut().push(format!("ime {}", argv.join(" ")));
            // `--user N` names a user the fake's one state belongs to.
            let words: Vec<&str> = argv.iter().map(String::as_str).collect();
            let w: Vec<&str> = match words.as_slice() {
                [verb, "--user", _, rest @ ..] => std::iter::once(*verb).chain(rest.iter().copied()).collect(),
                other => other.to_vec(),
            };
            let installed = [LATIN, CUSTOM];
            Ok(match w.as_slice() {
                ["list", "-s"] => (self.enabled.borrow().join("\n") + "\n", true),
                ["list", "-a", "-s"] => (installed.join("\n") + "\n", true),
                [verb @ ("enable" | "disable" | "set"), id] => {
                    if !installed.contains(id) {
                        return Ok((format!("Unknown input method {id}\n"), true));
                    }
                    if !self.ignores {
                        match *verb {
                            "enable" => self.enabled.borrow_mut().push((*id).into()),
                            "disable" => self.enabled.borrow_mut().retain(|e| e != id),
                            _ => *self.default.borrow_mut() = Some((*id).into()),
                        }
                    }
                    (format!("Input method {id}: done\n"), true)
                }
                ["reset"] => {
                    *self.enabled.borrow_mut() = vec![LATIN.into()];
                    *self.default.borrow_mut() = Some(LATIN.into());
                    ("Reset\n".into(), true)
                }
                other => return Err(format!("fake guest: {other:?}")),
            })
        }
    }

    fn call(g: &Fake, p: Value) -> Result<Value, String> {
        run_ime(g, &ImeRequest::parse(&p)?)
    }

    #[test]
    fn every_word_reaches_the_shell_single_quoted() {
        let args = ["set".to_owned(), "com.x/.Ime$Inner".to_owned()];
        assert_eq!(ime_line(&args), "ime 'set' 'com.x/.Ime$Inner'");
    }

    #[test]
    fn a_nested_class_id_is_set_and_read_back() {
        let g = fake();
        let nested = "com.x/.Ime$Inner";
        g.enabled.borrow_mut().push(nested.into());
        *g.default.borrow_mut() = Some(nested.into());
        assert_eq!(call(&g, json!({"action": "current"})).expect("current")["current"], nested);
        let s = call(&g, json!({"action": "set", "id": nested})).expect_err("fake doesn't install it");
        assert!(s.contains("Unknown input method com.x/.Ime$Inner"), "{s}");
    }

    #[test]
    fn list_and_current_only_read() {
        let g = fake();
        let l = call(&g, json!({})).expect("list");
        assert_eq!((&l["installed"], &l["enabled"], &l["current"]), (&json!([LATIN, CUSTOM]), &json!([LATIN]), &json!(LATIN)));
        let c = call(&g, json!({"action": "current"})).expect("current");
        assert_eq!((&c["current"], c.get("installed"), &c["commands"]), (&json!(LATIN), None, &json!([])));
        assert!(g.log.borrow().iter().all(|l| !l.starts_with("ime enable") && !l.starts_with("ime set")), "{:?}", g.log.borrow());
    }

    #[test]
    fn set_reports_the_previous_method_so_it_can_be_restored() {
        let g = fake();
        call(&g, json!({"action": "enable", "id": CUSTOM})).expect("enable");
        let s = call(&g, json!({"action": "set", "id": CUSTOM})).expect("set");
        assert_eq!((&s["current"], &s["previous"], &s["commands"]), (&json!(CUSTOM), &json!(LATIN), &json!([format!("ime set {CUSTOM}")])));
        let back = call(&g, json!({"action": "set", "id": s["previous"].as_str().expect("previous")})).expect("restore");
        assert_eq!(back["current"], LATIN);
        call(&g, json!({"action": "disable", "id": CUSTOM})).expect("disable");
        assert_eq!(call(&g, json!({"action": "current"})).expect("current")["enabled"], json!([LATIN]));
    }

    #[test]
    fn reset_restores_the_defaults() {
        let g = fake();
        call(&g, json!({"action": "enable", "id": CUSTOM})).expect("enable");
        call(&g, json!({"action": "set", "id": CUSTOM})).expect("set");
        let r = call(&g, json!({"action": "reset"})).expect("reset");
        assert_eq!((&r["current"], &r["enabled"]), (&json!(LATIN), &json!([LATIN])));
    }

    #[test]
    fn a_refusal_that_exits_zero_is_an_error() {
        let e = call(&fake(), json!({"action": "set", "id": "no.such/.Ime"})).expect_err("unknown");
        assert!(e.contains("ime set no.such/.Ime") && e.contains("Unknown input method"), "{e}");
    }

    #[test]
    fn a_change_the_guest_ignores_is_an_error() {
        let g = Fake { ignores: true, ..fake() };
        let e = call(&g, json!({"action": "enable", "id": CUSTOM})).expect_err("not enabled");
        assert!(e.contains("isn't enabled"), "{e}");
        let e = call(&g, json!({"action": "set", "id": CUSTOM})).expect_err("not default");
        assert!(e.contains("reads") && e.contains("enable it first"), "{e}");
        let e = call(&g, json!({"action": "disable", "id": LATIN})).expect_err("still enabled");
        assert!(e.contains("still enabled"), "{e}");
    }

    /// The agent on the same logical device as a [`Fake`]: what `native/SimeeSettings.java`'s `ime`
    /// op does (the service's own command for a change, then the lists and the default read back),
    /// asked of the fake's state. Every request is kept.
    struct Bridge<'a> {
        guest: &'a Fake,
        asked: RefCell<Vec<Value>>,
    }

    impl Agent for Bridge<'_> {
        fn request(&self, req: &Value) -> Result<Value, String> {
            self.asked.borrow_mut().push(req.clone());
            let parsed = ImeRequest::parse(&json!({"action": req["action"], "id": req["id"]}))?;
            let g = self.guest;
            let read = |argv: &[&str]| -> String {
                let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
                g.ime(&argv).expect("fake ime").0
            };
            let default = |g: &Fake| g.default.borrow().clone();
            let before = default(g);
            let output = parsed.command().map(|argv| g.ime(&argv).expect("fake ime").0).unwrap_or_default();
            let ids = |text: String| text.lines().map(str::to_owned).collect::<Vec<_>>();
            let mut reply = json!({
                "ok": true, "before": before, "output": output, "code": parsed.command().map(|_| 0),
                "enabled": ids(read(&["list", "-s"])), "current": default(g),
            });
            if parsed.action == Action::List {
                reply["installed"] = json!(ids(read(&["list", "-a", "-s"])));
            }
            Ok(reply)
        }
    }

    fn both(setup: impl Fn(&Fake), p: Value) -> (Result<Value, String>, Result<Value, String>, Vec<Value>) {
        let (stock, native) = (fake(), fake());
        setup(&stock);
        setup(&native);
        let req = ImeRequest::parse(&p).expect("parses");
        let bridge = Bridge { guest: &native, asked: RefCell::new(Vec::new()) };
        (run_ime(&stock, &req), run_native(&bridge, &req), bridge.asked.into_inner())
    }

    #[test]
    fn the_native_path_answers_as_stock_does_for_every_action() {
        let with_custom = |g: &Fake| g.enabled.borrow_mut().push(CUSTOM.into());
        for (p, setup) in [
            (json!({}), &with_custom as &dyn Fn(&Fake)),
            (json!({"action": "list"}), &|_: &Fake| {}),
            (json!({"action": "current"}), &|_: &Fake| {}),
            (json!({"action": "enable", "id": CUSTOM}), &|_: &Fake| {}),
            (json!({"action": "disable", "id": CUSTOM}), &with_custom),
            (json!({"action": "set", "id": CUSTOM}), &with_custom),
            (json!({"action": "reset"}), &with_custom),
        ] {
            let (stock, native, _) = both(setup, p.clone());
            let (stock, native) =
                (stock.unwrap_or_else(|e| panic!("{p}: stock: {e}")), native.unwrap_or_else(|e| panic!("{p}: native: {e}")));
            let diffs = sim_core::backend::parity_diff(&native, &stock, crate::backend::parity_ignored("ime"));
            assert!(diffs.is_empty(), "{p}: {diffs:?}\nnative {native}\nstock {stock}");
        }
        let (_, native, asked) = both(with_custom, json!({"action": "set", "id": CUSTOM}));
        let native = native.expect("set");
        assert_eq!(native["commands"], json!([format!("input_method ime set {CUSTOM}")]), "{native}");
        assert_eq!(native["previous"], LATIN);
        assert_eq!((&asked[0]["op"], &asked[0]["user"], &asked[0]["id"]), (&json!("ime"), &json!(-2), &json!(CUSTOM)), "{asked:?}");
    }

    #[test]
    fn a_native_refusal_or_ignored_change_is_the_same_error_as_stock() {
        let (stock, native, _) = both(|_| {}, json!({"action": "set", "id": "no.such/.Ime"}));
        let (stock, native) = (stock.expect_err("stock"), native.expect_err("native"));
        assert!(native.contains("Unknown input method") && native.contains("set no.such/.Ime"), "{native}");
        assert!(stock.contains("Unknown input method"), "{stock}");
        let agent = FakeAgent(Ok(json!({"ok": true, "before": LATIN, "output": "", "code": 0, "enabled": [LATIN], "current": LATIN})));
        let e = run_native(&agent, &ImeRequest::parse(&json!({"action": "set", "id": CUSTOM})).expect("parses")).expect_err("not default");
        assert!(e.contains("reads") && e.contains("enable it first"), "{e}");
        let e =
            run_native(&agent, &ImeRequest::parse(&json!({"action": "enable", "id": CUSTOM})).expect("parses")).expect_err("not enabled");
        assert!(e.contains("isn't enabled"), "{e}");
        let exit = FakeAgent(Ok(json!({"ok": true, "output": "boom\n", "code": -1, "enabled": [], "current": null})));
        let e = run_native(&exit, &ImeRequest::parse(&json!({"action": "reset"})).expect("parses")).expect_err("exit code");
        assert!(e.starts_with("`input_method ime reset` failed: boom"), "{e}");
    }

    /// An agent that answers every request with one canned reply.
    struct FakeAgent(Result<Value, String>);

    impl Agent for FakeAgent {
        fn request(&self, _: &Value) -> Result<Value, String> {
            self.0.clone()
        }
    }

    #[test]
    fn only_a_security_exception_is_a_refusal_before_acting() {
        let set = ImeRequest::parse(&json!({"action": "set", "id": CUSTOM})).expect("parses");
        let denied = FakeAgent(Err("the settings agent: set: java.lang.SecurityException: Permission Denial".into()));
        let e = run_native(&denied, &set).expect_err("denied");
        assert_eq!(
            e,
            sim_core::backend::refused("ime set: the settings agent: set: java.lang.SecurityException: Permission Denial"),
            "auto may run stock: nothing changed"
        );
        let busy = FakeAgent(Err("the settings agent: set: java.lang.IllegalStateException: busy".into()));
        let e = run_native(&busy, &set).expect_err("failed");
        assert!(e.starts_with("ime set: ") && !e.contains('\u{0}'), "a failure that may have run is never retried: {e}");
        // The same exception after the command ran (the lists or the read-back) is not a refusal:
        // stock would run the change a second time.
        let after = FakeAgent(Err("the settings agent: set (after the command ran): java.lang.SecurityException: gone".into()));
        let e = run_native(&after, &set).expect_err("failed after the change");
        assert_eq!(e, "ime set: the settings agent: set (after the command ran): java.lang.SecurityException: gone");
        assert_ne!(e, sim_core::backend::refused(e.clone()), "not marked refused");
        let malformed = FakeAgent(Ok(json!({"ok": true})));
        assert!(run_native(&malformed, &set).expect_err("no lists").contains("enabled"));
    }

    /// A dead binder reading back after `ime set` ran: the change was made, so it is neither
    /// retried by the agent's host nor sent to stock.
    #[test]
    fn a_dead_binder_after_the_command_ran_is_not_a_refusal() {
        let set = ImeRequest::parse(&json!({"action": "set", "id": CUSTOM})).expect("parses");
        let after = FakeAgent(Err("the settings agent: set (after the command ran): android.os.DeadObjectException".into()));
        let e = run_native(&after, &set).expect_err("failed after the change");
        assert!(!e.starts_with('\u{0}') && !sim_android::settings_agent::nothing_ran(&e), "{e:?}");
    }

    #[test]
    fn a_dead_agent_after_its_restart_is_a_refusal() {
        let set = ImeRequest::parse(&json!({"action": "set", "id": CUSTOM})).expect("parses");
        for why in [sim_android::settings_agent::STALE, sim_android::settings_agent::START_FAILED] {
            let dead = FakeAgent(Err(format!("{why}the settings agent: set: DeadObjectException")));
            let e = run_native(&dead, &set).expect_err("dead");
            assert!(e.starts_with(&sim_core::backend::refused("")), "{why}: {e:?}");
        }
    }

    #[test]
    fn a_user_reaches_stock_as_an_id_and_only_the_foreground_users_lists_can_be_read() {
        let g = Fake { foreground: 10, ..fake() };
        let set = |user: Value| call(&g, json!({"action": "set", "id": LATIN, "user": user}));
        set(json!("current")).expect("current resolves to the foreground user");
        set(json!(10)).expect("the same user by id");
        let ran = g.log.borrow().clone();
        assert!(
            ran.iter().any(|l| l == "ime set --user 10 com.google.android.inputmethod.latin/com.android.inputmethod.latin.LatinIME"),
            "{ran:?}"
        );
        assert!(ran.iter().any(|l| l.contains("--user 10 get secure default_input_method")), "{ran:?}");
        g.log.borrow_mut().clear();
        let e = set(json!(0)).expect_err("another user");
        assert!(e.contains("lists only the current user's") && e.contains("user 10") && e.contains("backend native"), "{e}");
        assert!(g.log.borrow().iter().all(|l| !l.starts_with("ime set")), "nothing ran: {:?}", g.log.borrow());
        // No user is the current user for the commands, and for the reads too.
        let plain = Fake { foreground: 10, ..fake() };
        call(&plain, json!({"action": "set", "id": LATIN})).expect("no user");
        assert!(plain.log.borrow().iter().all(|l| !l.starts_with("ime") || !l.contains("--user")), "{:?}", plain.log.borrow());
        assert!(
            plain.log.borrow().iter().any(|l| l.contains("--user current get secure default_input_method")),
            "{:?}",
            plain.log.borrow()
        );
    }

    #[test]
    fn with_no_user_both_paths_act_on_and_read_the_current_user_where_it_is_not_user_0() {
        // User 10 is in the foreground; user 0 (what a read with no `--user` sees) has another default.
        let setup = |g: &Fake| {
            g.enabled.borrow_mut().push(CUSTOM.into());
            *g.default.borrow_mut() = Some(LATIN.into());
        };
        let (stock, native) = (Fake { foreground: 10, system_default: Some("com.sys/.Other".into()), ..fake() }, fake());
        setup(&stock);
        setup(&native);
        let req = ImeRequest::parse(&json!({"action": "set", "id": CUSTOM})).expect("parses");
        let bridge = Bridge { guest: &native, asked: RefCell::new(Vec::new()) };
        let (stock, native) = (run_ime(&stock, &req).expect("stock set"), run_native(&bridge, &req).expect("native set"));
        assert_eq!((stock["previous"].as_str(), stock["current"].as_str()), (Some(LATIN), Some(CUSTOM)), "{stock}");
        let diffs = sim_core::backend::parity_diff(&native, &stock, crate::backend::parity_ignored("ime"));
        assert!(diffs.is_empty(), "{diffs:?}\nnative {native}\nstock {stock}");
    }

    /// The captured output of `ime list -s` and `ime list -a -s` on real API 30 and API 36 images
    /// reads as the ids it prints: the enabled methods and every installed one, in the order the
    /// image gave (enabled in the order they were enabled, installed in the package manager's).
    #[test]
    fn a_real_images_lists_read_into_the_same_result() {
        let enabled = include_str!("../../sim-core/testdata/ime-list-s-api36.txt");
        let installed = include_str!("../../sim-core/testdata/ime-list-a-s-api36.txt");
        let default = include_str!("../../sim-core/testdata/ime-default-api36.txt");
        let latin = "com.google.android.inputmethod.latin/com.android.inputmethod.latin.LatinIME";
        let tts = "com.google.android.tts/com.google.android.apps.speech.tts.googletts.settings.asr.voiceime.VoiceInputMethodService";
        assert_eq!(ime::parse_ids(enabled), [latin, tts]);
        assert_eq!(ime::parse_ids(installed), [tts, latin]);
        assert_eq!(ime::parse_current(default).as_deref(), Some(latin));
        let latin30 = "com.google.android.inputmethod.latin/com.android.inputmethod.latin.LatinIME";
        let voice30 = "com.google.android.googlequicksearchbox/com.google.android.voicesearch.ime.VoiceInputMethodService";
        assert_eq!(ime::parse_ids(include_str!("../../sim-core/testdata/ime-list-s-api30.txt")), [latin30, voice30]);
        assert_eq!(ime::parse_ids(include_str!("../../sim-core/testdata/ime-list-a-s-api30.txt")), [voice30, latin30]);
        assert_eq!(ime::parse_current(include_str!("../../sim-core/testdata/ime-default-api30.txt")).as_deref(), Some(latin30));
        let req = ImeRequest::parse(&json!({})).expect("list");
        let listed =
            ime::outcome(&req, None, ime::parse_ids(enabled), ime::parse_current(default), Some(ime::parse_ids(installed)), vec![]);
        let listed = listed.expect("list");
        assert_eq!(
            (&listed["installed"], &listed["enabled"], &listed["current"]),
            (&json!([tts, latin]), &json!([latin, tts]), &json!(latin))
        );
    }
}
