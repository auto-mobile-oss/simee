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

use serde_json::Value;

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
}

impl ImeRequest {
    /// `action` (default `list`) and `id` from `p`. A null is not given.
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
        Ok(ImeRequest { action, id })
    }

    /// The arguments to `ime` the action runs; none for `list` and `current`, which only read.
    pub fn command(&self) -> Option<Vec<String>> {
        let verb = match self.action {
            Action::Enable => "enable",
            Action::Disable => "disable",
            Action::Set => "set",
            Action::Reset => "reset",
            Action::List | Action::Current => return None,
        };
        let mut argv = vec![verb.to_owned()];
        argv.extend(self.id.clone());
        Some(argv)
    }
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
        assert_eq!(ImeRequest::parse(&json!({})).expect("list"), ImeRequest { action: Action::List, id: None });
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
}
