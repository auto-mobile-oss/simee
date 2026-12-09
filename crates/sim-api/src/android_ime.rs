//! `ime` on Android (#2438): list, enable, disable, set, current and reset the input methods.
//! Two backends (#2428): stock is adb's `ime` and `settings`; native, the app_process server's
//! `InputMethodManager` calls, isn't built yet (`backend::DECLARED` says missing), so `auto` runs
//! stock. `ime` exits 0 on a refusal, so its output is read for one and every change is read
//! back. The parameters, commands and the reading of their output are `sim_core::device_ime`'s.

use serde_json::{Value, json};
use sim_core::device_ime::{self as ime, Action, ImeRequest};
use sim_core::settings_provider::Namespace;

use crate::android_settings_provider::SettingsCmd;
use crate::android_system::get;

/// What `ime` needs of a guest: its `ime` command (one line of `sim_core::device_ime`'s words,
/// which are validated and need no quoting) and its `settings` command.
pub(crate) trait Guest: SettingsCmd {
    /// Runs `ime <args>`: its output and whether it exited 0.
    fn ime(&self, args: &[String]) -> Result<(String, bool), String>;
}

impl Guest for sim_android::apps::Adb {
    fn ime(&self, args: &[String]) -> Result<(String, bool), String> {
        let (ok, out) = self.shell_output(&ime_line(args), self.deadlines.query)?;
        Ok((out, ok))
    }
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

fn current(sh: &impl Guest) -> Result<Option<String>, String> {
    Ok(get(sh, Namespace::Secure, ime::DEFAULT_KEY)?.as_deref().and_then(ime::parse_current))
}

/// Runs `req` and returns the state after it: `{action, current, enabled, installed?, previous?,
/// commands}`. `previous` is the default before a `set`, to set again to restore it.
pub(crate) fn run_ime(sh: &impl Guest, req: &ImeRequest) -> Result<Value, String> {
    let mut ran = Vec::new();
    let before = current(sh)?;
    if let Some(argv) = req.command() {
        ime_cmd(sh, &argv, &mut ran)?;
    }
    let enabled = ids(sh, &ime::enabled_args())?;
    let now = current(sh)?;
    let id = req.id.as_deref();
    match req.action {
        Action::Enable if !enabled.iter().any(|e| Some(e.as_str()) == id) => {
            return Err(format!("{} isn't enabled after `ime enable` (is it installed? `ime list` shows what is)", id.unwrap_or_default()));
        }
        Action::Disable if enabled.iter().any(|e| Some(e.as_str()) == id) => {
            return Err(format!("{} is still enabled after `ime disable`", id.unwrap_or_default()));
        }
        Action::Set if now.as_deref() != id => {
            return Err(format!(
                "the default input method reads {} after `ime set {}` (enable it first: `ime enable`)",
                now.as_deref().unwrap_or("unset"),
                id.unwrap_or_default()
            ));
        }
        _ => {}
    }
    let mut out = json!({"action": req.action.name(), "current": now, "enabled": enabled, "commands": ran});
    if req.action == Action::List {
        out["installed"] = json!(ids(sh, &ime::installed_args())?);
    }
    if req.action == Action::Set {
        out["previous"] = json!(before);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::android_settings_provider::SettingsCmd;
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
    }

    fn fake() -> Fake {
        Fake {
            log: RefCell::default(),
            enabled: RefCell::new(vec![LATIN.into()]),
            default: RefCell::new(Some(LATIN.into())),
            ignores: false,
        }
    }

    impl SettingsCmd for Fake {
        fn settings(&self, args: &[String]) -> Result<String, String> {
            self.log.borrow_mut().push(provider::command_line(args));
            match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                ["get", "secure", "default_input_method"] => Ok(self.default.borrow().clone().unwrap_or("null".into()) + "\n"),
                other => Err(format!("fake settings: {other:?}")),
            }
        }
    }

    impl Guest for Fake {
        fn ime(&self, argv: &[String]) -> Result<(String, bool), String> {
            self.log.borrow_mut().push(format!("ime {}", argv.join(" ")));
            let w: Vec<&str> = argv.iter().map(String::as_str).collect();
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
}
