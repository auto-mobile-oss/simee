//! Android's input methods behind the `ime` method (#2438): the request checked, the `ime`
//! shell commands it runs and the reading of their output. Pure logic; the runner in `sim-api`
//! executes the commands over adb.
//!
//! - `ime list -s` prints the enabled methods' ids, one per line; `ime list -a -s` every
//!   installed method's. An id is `package/class`, as `ime list` and `dumpsys input_method` show it.
//! - `ime enable|disable <id>` and `ime set <id>` change the enabled set and the default;
//!   `ime reset` restores the image's defaults. All exit 0 on a refusal, so the runner reads the
//!   output (`sim_core::fault::refusal`) and reads the state back.
//! - The default method is `settings get secure default_input_method`; it is read the same
//!   way on every API level (`ime` has no command that prints it).
//!
//! The native path (#2770) is simee's guest agent: [`ImeRequest::agent_request`] is its request,
//! [`agent_state`] reads its reply, and [`outcome`] turns either path's reads into the one
//! result, so the two answer in the same shape.

use serde_json::{Value, json};

use crate::settings_provider::User;

/// The settings key holding the default method, in the secure table.
pub const DEFAULT_KEY: &str = "default_input_method";

/// What an `ime` call does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    List,
    Enable,
    Disable,
    Set,
    Current,
    Reset,
}

impl Action {
    pub const CHOICES: &'static str = "list|enable|disable|set|current|reset";

    fn parse(s: &str) -> Result<Action, String> {
        Ok(match s {
            "list" => Action::List,
            "enable" => Action::Enable,
            "disable" => Action::Disable,
            "set" => Action::Set,
            "current" => Action::Current,
            "reset" => Action::Reset,
            other => return Err(format!("action must be one of {}, not `{other}`", Self::CHOICES)),
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Action::List => "list",
            Action::Enable => "enable",
            Action::Disable => "disable",
            Action::Set => "set",
            Action::Current => "current",
            Action::Reset => "reset",
        }
    }

    fn needs_id(self) -> bool {
        matches!(self, Action::Enable | Action::Disable | Action::Set)
    }
}

/// One `ime` call's parameters, checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImeRequest {
    pub action: Action,
    pub id: Option<String>,
    /// Whose methods: an id or the user in the foreground; none given is the current user, as
    /// `ime` defaults.
    pub user: Option<User>,
}

impl ImeRequest {
    /// `action` (default `list`), `id` and `user` from `p`. A null is not given.
    pub fn parse(p: &Value) -> Result<ImeRequest, String> {
        let given = |k: &str| p.get(k).filter(|v| !v.is_null());
        let action = match given("action") {
            None => Action::List,
            Some(v) => Action::parse(v.as_str().ok_or_else(|| format!("action must be one of {}, not {v}", Action::CHOICES))?)?,
        };
        let id = match given("id") {
            None => None,
            Some(v) => {
                let id = v.as_str().ok_or_else(|| format!("id must be an input method id (`package/class`), not {v}"))?;
                if !is_id(id) {
                    return Err(format!("id must be an input method id such as `com.example.ime/.Service` (see `ime list`), not `{id}`"));
                }
                Some(id.to_owned())
            }
        };
        if action.needs_id() && id.is_none() {
            return Err(format!("`{}` needs an id (`package/class`; `ime list` shows them)", action.name()));
        }
        if !action.needs_id() && id.is_some() {
            return Err(format!("`{}` takes no id", action.name()));
        }
        let user = given("user").map(User::parse).transpose()?;
        Ok(ImeRequest { action, id, user })
    }

    /// The arguments to `ime` the action runs; none for `list` and `current`, which only read. A
    /// user named by id goes as `--user <id>`; `current` is the command's own default, so the
    /// runner resolves it to an id first where it needs one.
    pub fn command(&self) -> Option<Vec<String>> {
        let verb = match self.action {
            Action::Enable => "enable",
            Action::Disable => "disable",
            Action::Set => "set",
            Action::Reset => "reset",
            Action::List | Action::Current => return None,
        };
        let mut argv = vec![verb.to_owned()];
        if let Some(User::Id(n)) = &self.user {
            argv.extend(["--user".to_owned(), n.to_string()]);
        }
        argv.extend(self.id.clone());
        Some(argv)
    }

    /// Whether the action changes anything.
    pub fn changes(&self) -> bool {
        self.command().is_some()
    }

    /// The agent's request for the native path (`{"op": "ime", ..}`, without its version): the
    /// action, the id, and the user as an id, `-2` for the current user (also when none was given).
    pub fn agent_request(&self) -> Value {
        let user = match &self.user {
            Some(User::Id(n)) => i64::from(*n),
            _ => -2,
        };
        let mut o = json!({"op": "ime", "action": self.action.name(), "user": user});
        if let Some(id) = &self.id {
            o["id"] = json!(id);
        }
        o
    }

    /// What the native path reports as the commands it ran: the input_method service's shell
    /// command (what `ime` itself is), none for the reads.
    pub fn agent_commands(&self) -> Vec<String> {
        self.command().map(|argv| vec![format!("input_method ime {}", argv.join(" "))]).unwrap_or_default()
    }
}

/// What the guest agent read and did for one `ime` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentState {
    /// The default method before the change.
    pub before: Option<String>,
    /// What the change's command printed (empty when it printed nothing or nothing ran).
    pub output: String,
    /// The change's exit code; none when nothing ran or the service gave none.
    pub code: Option<i64>,
    pub enabled: Vec<String>,
    /// Every installed method: `list` only.
    pub installed: Option<Vec<String>>,
    /// The default method after the change.
    pub current: Option<String>,
}

/// The agent's reply to [`ImeRequest::agent_request`], read.
pub fn agent_state(reply: &Value) -> Result<AgentState, String> {
    let bad = |what: &str| format!("the agent's ime reply {what}");
    let ids = |key: &str| -> Result<Option<Vec<String>>, String> {
        let Some(v) = reply.get(key).filter(|v| !v.is_null()) else { return Ok(None) };
        let list = v.as_array().ok_or_else(|| bad(&format!("has a `{key}` that isn't a list")))?;
        let words: Option<Vec<&str>> = list.iter().map(Value::as_str).collect();
        Ok(Some(parse_ids(&words.ok_or_else(|| bad(&format!("has a `{key}` entry that isn't a string")))?.join("\n"))))
    };
    let one = |key: &str| -> Result<Option<String>, String> {
        match reply.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(parse_current(s)),
            Some(_) => Err(bad(&format!("has a `{key}` that isn't a string"))),
        }
    };
    Ok(AgentState {
        before: one("before")?,
        output: reply.get("output").and_then(Value::as_str).unwrap_or_default().to_owned(),
        code: reply.get("code").and_then(Value::as_i64),
        enabled: ids("enabled")?.ok_or_else(|| bad("has no `enabled`"))?,
        installed: ids("installed")?,
        current: one("current")?,
    })
}

/// The result both paths answer once the change (if any) ran and the state was read back:
/// `{action, current, enabled, installed? (list), previous? (set), commands}`, or why the change
/// didn't take: each check is on what was read back, never on what the command printed.
pub fn outcome(
    req: &ImeRequest,
    before: Option<String>,
    enabled: Vec<String>,
    now: Option<String>,
    installed: Option<Vec<String>>,
    ran: Vec<String>,
) -> Result<Value, String> {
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
        out["installed"] = json!(installed.unwrap_or_default());
    }
    if req.action == Action::Set {
        out["previous"] = json!(before);
    }
    Ok(out)
}

/// `ime list -s`: the enabled methods.
pub fn enabled_args() -> Vec<String> {
    ["list", "-s"].map(str::to_owned).to_vec()
}

/// `ime list -a -s`: every installed method.
pub fn installed_args() -> Vec<String> {
    ["list", "-a", "-s"].map(str::to_owned).to_vec()
}

/// Whether `s` is `package/class`: dotted identifiers, with `$` for a nested class. It reaches
/// the guest's shell (quoted by the adb client) so nothing else is taken.
pub fn is_id(s: &str) -> bool {
    let word = |w: &str| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '$'));
    s.split_once('/').is_some_and(|(pkg, class)| word(pkg) && word(class) && !class.contains('/'))
}

/// The ids in `ime list -s` output: the lines that are ids, in order, once each. Anything else
/// (a notice such as `No input methods enabled`) is skipped.
pub fn parse_ids(output: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for line in output.lines().map(str::trim).filter(|l| is_id(l)) {
        if !ids.iter().any(|i| i == line) {
            ids.push(line.to_owned());
        }
    }
    ids
}

/// The default method in `settings get secure default_input_method`'s output: none when it is
/// unset (`null` or empty).
pub fn parse_current(output: &str) -> Option<String> {
    let v = output.trim();
    (is_id(v)).then(|| v.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_call_defaults_to_list_and_checks_its_id() {
        assert_eq!(ImeRequest::parse(&json!({})).expect("list"), ImeRequest { action: Action::List, id: None, user: None });
        let r = ImeRequest::parse(&json!({"action": "set", "id": "com.example.ime/.Svc$Inner"})).expect("set");
        assert_eq!(r.command().expect("cmd"), ["set", "com.example.ime/.Svc$Inner"]);
        assert_eq!(ImeRequest::parse(&json!({"action": "reset"})).expect("reset").command().expect("cmd"), ["reset"]);
        assert_eq!(ImeRequest::parse(&json!({"action": "current", "id": null})).expect("null id").command(), None);
    }

    #[test]
    fn a_bad_request_says_what_to_give() {
        for (p, want) in [
            (json!({"action": "swap"}), "action must be one of"),
            (json!({"action": 3}), "action must be one of"),
            (json!({"action": "enable"}), "needs an id"),
            (json!({"action": "list", "id": "a.b/.C"}), "takes no id"),
            (json!({"action": "set", "id": "a.b/.C; reboot"}), "input method id"),
            (json!({"action": "set", "id": "$(id)/x"}), "input method id"),
            (json!({"action": "set", "id": "nopackage"}), "input method id"),
            (json!({"action": "set", "id": 5}), "input method id"),
        ] {
            let e = ImeRequest::parse(&p).expect_err("refused");
            assert!(e.contains(want), "{p}: {e}");
        }
    }

    #[test]
    fn ids_are_read_from_ime_list_output_once_each() {
        let out = "com.google.android.inputmethod.latin/com.android.inputmethod.latin.LatinIME\n\
                   com.example.ime/.Service\r\n\
                   com.example.ime/.Service\n\
                   No input methods enabled\n\n";
        assert_eq!(
            parse_ids(out),
            ["com.google.android.inputmethod.latin/com.android.inputmethod.latin.LatinIME", "com.example.ime/.Service"]
        );
        assert!(parse_ids("").is_empty());
    }

    #[test]
    fn the_default_is_an_id_or_none() {
        assert_eq!(parse_current("com.example.ime/.Service\n").as_deref(), Some("com.example.ime/.Service"));
        assert_eq!(parse_current("null\n"), None);
        assert_eq!(parse_current(""), None);
    }

    #[test]
    fn a_user_is_an_id_or_current_and_reaches_each_path_its_own_way() {
        let r = ImeRequest::parse(&json!({"action": "set", "id": "a.b/.C", "user": 10})).expect("id");
        assert_eq!(r.user, Some(User::Id(10)));
        assert_eq!(r.command().expect("cmd"), ["set", "--user", "10", "a.b/.C"]);
        assert_eq!(r.agent_request(), json!({"op": "ime", "action": "set", "id": "a.b/.C", "user": 10}));
        assert_eq!(r.agent_commands(), ["input_method ime set --user 10 a.b/.C"]);
        let c = ImeRequest::parse(&json!({"action": "reset", "user": "current"})).expect("current");
        assert_eq!(c.agent_request()["user"], -2, "the agent resolves the foreground user");
        assert_eq!(ImeRequest::parse(&json!({})).expect("none").agent_request(), json!({"op": "ime", "action": "list", "user": -2}));
        assert!(ImeRequest::parse(&json!({"user": "me"})).expect_err("bad").contains("user must be"));
        let read = ImeRequest::parse(&json!({"action": "current"})).expect("current");
        assert!((read.changes(), read.agent_commands().is_empty()) == (false, true));
    }

    #[test]
    fn the_agents_reply_is_read_into_ids_once_each() {
        let reply = json!({
            "ok": true, "before": "a.b/.C", "output": "done\n", "code": 0, "current": "null",
            "enabled": ["a.b/.C", "a.b/.C", "d.e/.F", "not an id"], "installed": ["d.e/.F", "a.b/.C"],
        });
        let s = agent_state(&reply).expect("reads");
        assert_eq!(s.before.as_deref(), Some("a.b/.C"));
        assert_eq!(
            (s.enabled, s.installed, s.current, s.code),
            (vec!["a.b/.C".into(), "d.e/.F".into()], Some(vec!["d.e/.F".into(), "a.b/.C".into()]), None, Some(0))
        );
        for (bad, want) in [
            (json!({"ok": true}), "no `enabled`"),
            (json!({"enabled": "a.b/.C"}), "isn't a list"),
            (json!({"enabled": [1]}), "isn't a string"),
            (json!({"enabled": [], "current": 4}), "isn't a string"),
        ] {
            let e = agent_state(&bad).expect_err("refused");
            assert!(e.contains(want), "{bad}: {e}");
        }
    }

    #[test]
    fn the_outcome_checks_what_was_read_back_and_names_the_same_fields_on_every_path() {
        let ids = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let set = ImeRequest::parse(&json!({"action": "set", "id": "d.e/.F"})).expect("set");
        let out = outcome(&set, Some("a.b/.C".into()), ids(&["a.b/.C", "d.e/.F"]), Some("d.e/.F".into()), None, ids(&["ime set d.e/.F"]))
            .expect("took");
        assert_eq!(
            out,
            json!({"action": "set", "current": "d.e/.F", "enabled": ["a.b/.C", "d.e/.F"], "commands": ["ime set d.e/.F"], "previous": "a.b/.C"})
        );
        let e = outcome(&set, None, ids(&["a.b/.C"]), Some("a.b/.C".into()), None, vec![]).expect_err("not default");
        assert!(e.contains("reads a.b/.C after `ime set d.e/.F`"), "{e}");
        let list = ImeRequest::parse(&json!({})).expect("list");
        let out = outcome(&list, None, ids(&["a.b/.C"]), None, Some(ids(&["a.b/.C", "d.e/.F"])), vec![]).expect("list");
        assert_eq!((&out["installed"], &out["current"], out.get("previous")), (&json!(["a.b/.C", "d.e/.F"]), &json!(null), None));
    }
}
