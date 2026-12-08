//! Android's settings provider through the stock `settings` command (#2444): `settings [--user
//! <id>] get|put|delete|list <namespace> [<key> [<value>]]`. This is the pure part: the request
//! with its parameters checked, the command line (each word quoted for the guest's shell only
//! where it needs it), and the reading of what the command prints.
//!
//! What the command prints, from an API 36 guest (`testdata/settings-list-*-api36.txt`):
//! - `get` prints the value and a newline, or `null` when the key has no row.
//! - `list` prints one `key=value` line per row, sorted by key; a row whose value is null prints
//!   `key=null`. A value holding a newline runs onto the next lines as it is, so a line that
//!   doesn't start with a key is the previous value's continuation (a continuation line that
//!   itself looks like `key=value` can't be told apart: `get` reads such a value exactly).
//! - `delete` prints `Deleted <n> rows` (0 when there was no such key).
//! - A bad namespace or user prints `Invalid namespace '<ns>'` or `Invalid user: <id>` and exits 255.
//!
//! A value of `null` can't be told from no row by `get` or `list`, so both read it as JSON null.

use std::collections::BTreeMap;

/// The settings table a key lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Namespace {
    System,
    Secure,
    Global,
}

impl Namespace {
    /// The method table's choices.
    pub const CHOICES: &'static str = "system|secure|global";

    pub fn parse(s: &str) -> Result<Namespace, String> {
        match s {
            "system" => Ok(Namespace::System),
            "secure" => Ok(Namespace::Secure),
            "global" => Ok(Namespace::Global),
            other => Err(format!("namespace must be one of {}, not `{other}`", Self::CHOICES)),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Namespace::System => "system",
            Namespace::Secure => "secure",
            Namespace::Global => "global",
        }
    }
}

/// Whose settings: an Android user id, or the user in the foreground. None given is the
/// command's own default (the system user, 0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum User {
    Id(u32),
    Current,
}

impl User {
    /// `user` as given: a whole number (or its digits as a string) or `current`.
    pub fn parse(v: &serde_json::Value) -> Result<User, String> {
        let bad = || format!("user must be a user id (0, 10, ...) or `current`, not {v}");
        match v {
            serde_json::Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()).map(User::Id).ok_or_else(bad),
            serde_json::Value::String(s) if s == "current" => Ok(User::Current),
            serde_json::Value::String(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => {
                s.parse().map(User::Id).map_err(|_| bad())
            }
            _ => Err(bad()),
        }
    }

    /// The word `--user` takes.
    pub fn arg(&self) -> String {
        match self {
            User::Id(n) => n.to_string(),
            User::Current => "current".to_owned(),
        }
    }

    /// How a result names it: the id as a number, `current` as a string.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            User::Id(n) => serde_json::Value::from(*n),
            User::Current => serde_json::Value::from("current"),
        }
    }
}

/// What a call does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Get { key: String },
    Put { key: String, value: String },
    Delete { key: String },
    List,
}

/// One `settings` call, its parameters checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub namespace: Namespace,
    pub user: Option<User>,
    pub action: Action,
}

impl Request {
    /// The method table's choices for `action`.
    pub const ACTIONS: &'static str = "get|put|delete|list";

    /// Checks a call's parameters: `action` and `namespace` always, `key` for all but list,
    /// `value` for put only (a string, number or boolean, sent as its text).
    pub fn parse(
        action: &str,
        namespace: &str,
        key: Option<&str>,
        value: Option<&serde_json::Value>,
        user: Option<User>,
    ) -> Result<Request, String> {
        let namespace = Namespace::parse(namespace)?;
        let key = |what: &str| -> Result<String, String> {
            let key = key.ok_or_else(|| format!("settings {what} needs a `key`"))?;
            check_key(key).map(|()| key.to_owned())
        };
        let action = match action {
            "get" => Action::Get { key: key("get")? },
            "delete" => Action::Delete { key: key("delete")? },
            "list" => Action::List,
            "put" => {
                let key = key("put")?;
                let value = match value {
                    Some(serde_json::Value::String(s)) => s.clone(),
                    Some(v @ (serde_json::Value::Number(_) | serde_json::Value::Bool(_))) => v.to_string(),
                    None | Some(serde_json::Value::Null) => {
                        return Err("settings put needs a `value` (to remove a key, use action delete)".into());
                    }
                    Some(other) => return Err(format!("value must be a string, number or boolean, not {other}")),
                };
                if value.contains('\0') {
                    return Err("value can't hold a NUL character".into());
                }
                Action::Put { key, value }
            }
            other => return Err(format!("action must be one of {}, not `{other}`", Self::ACTIONS)),
        };
        if matches!(action, Action::List | Action::Get { .. } | Action::Delete { .. }) && value.is_some_and(|v| !v.is_null()) {
            return Err(format!("`value` is put's only: action {} takes none", action_name(&action)));
        }
        Ok(Request { namespace, user, action })
    }

    /// The key a get, put or delete names.
    pub fn key(&self) -> Option<&str> {
        match &self.action {
            Action::Get { key } | Action::Put { key, .. } | Action::Delete { key } => Some(key),
            Action::List => None,
        }
    }

    /// The `settings` command's arguments for this call.
    pub fn args(&self) -> Vec<String> {
        let (verb, rest): (&str, Vec<&str>) = match &self.action {
            Action::Get { key } => ("get", vec![key]),
            Action::Put { key, value } => ("put", vec![key, value]),
            Action::Delete { key } => ("delete", vec![key]),
            Action::List => ("list", vec![]),
        };
        self.with(verb, &rest)
    }

    /// The arguments of a `get` of this call's key, which put and delete read back with.
    pub fn read_back_args(&self) -> Option<Vec<String>> {
        self.key().map(|key| self.with("get", &[key]))
    }

    fn with(&self, verb: &str, rest: &[&str]) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(user) = &self.user {
            args.extend(["--user".to_owned(), user.arg()]);
        }
        args.extend([verb.to_owned(), self.namespace.as_str().to_owned()]);
        args.extend(rest.iter().map(|s| (*s).to_owned()));
        args
    }
}

fn action_name(a: &Action) -> &'static str {
    match a {
        Action::Get { .. } => "get",
        Action::Put { .. } => "put",
        Action::Delete { .. } => "delete",
        Action::List => "list",
    }
}

/// A key: not empty, and no whitespace, `=` or control character (`list` couldn't print it back).
fn check_key(key: &str) -> Result<(), String> {
    if key.is_empty() {
        return Err("key is empty".into());
    }
    if key.starts_with('-') {
        return Err(format!("key `{}` starts with `-`, which the device's settings command reads as an option", key.escape_debug()));
    }
    if let Some(c) = key.chars().find(|c| c.is_whitespace() || c.is_control() || *c == '=') {
        return Err(format!("key `{}` can't hold {c:?}", key.escape_debug()));
    }
    Ok(())
}

/// The guest shell line that runs `settings` with exactly `args`.
pub fn command_line(args: &[String]) -> String {
    let mut words = vec!["settings".to_owned()];
    words.extend(args.iter().map(|a| crate::apple_setup::quote(a)));
    words.join(" ")
}

/// The command's own refusal in its output, for adb before protocol v2, which drops the exit
/// status (a current adb reports the 255 and this is never needed). Only a whole output of one
/// line that is exactly the command's usage message counts: a value (or a `list` row) that
/// merely says `Error:` or `Exception:` is data.
pub fn refusal(out: &str) -> Option<&str> {
    let mut lines = out.lines().map(str::trim).filter(|l| !l.is_empty());
    let line = lines.next().filter(|_| lines.next().is_none())?;
    (line.starts_with("Invalid namespace '") || line.starts_with("Invalid user: ") || line.starts_with("Invalid command: ")).then_some(line)
}

/// A `get`'s value: what it printed less the newline it ends with; `null` (no row) is `None`.
pub fn parse_get(out: &str) -> Option<String> {
    let value = out.strip_suffix('\n').unwrap_or(out);
    let value = value.strip_suffix('\r').unwrap_or(value);
    (value != "null").then(|| value.to_owned())
}

/// `list`'s rows by key; a `null` value is `None`. A line that doesn't start with a key is the
/// previous value's continuation (see the module's notes).
pub fn parse_list(out: &str) -> BTreeMap<String, Option<String>> {
    let mut rows: Vec<(String, String)> = Vec::new();
    let body = out.strip_suffix('\n').unwrap_or(out);
    if body.is_empty() {
        return BTreeMap::new();
    }
    for line in body.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        match line.split_once('=') {
            Some((key, value)) if check_key(key).is_ok() => rows.push((key.to_owned(), value.to_owned())),
            // Text before the first row (a warning) isn't a setting.
            _ => {
                if let Some((_, value)) = rows.last_mut() {
                    value.push('\n');
                    value.push_str(line);
                }
            }
        }
    }
    rows.into_iter().map(|(k, v)| (k, (v != "null").then_some(v))).collect()
}

/// `delete`'s count of rows removed (`Deleted 1 rows`), when it printed one.
pub fn parse_deleted(out: &str) -> Option<u64> {
    out.lines().find_map(|l| l.trim().strip_prefix("Deleted ")?.strip_suffix(" rows")?.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn req(action: &str, ns: &str, key: Option<&str>, value: Option<serde_json::Value>) -> Result<Request, String> {
        Request::parse(action, ns, key, value.as_ref(), None)
    }

    #[test]
    fn namespaces_and_actions_are_checked() {
        assert_eq!(Namespace::parse("secure"), Ok(Namespace::Secure));
        assert!(Namespace::parse("Global").expect_err("case").contains("system|secure|global"));
        assert!(req("set", "global", Some("k"), None).expect_err("action").contains("get|put|delete|list"));
        assert_eq!(req("get", "global", None, None), Err("settings get needs a `key`".into()));
        assert_eq!(req("delete", "system", None, None), Err("settings delete needs a `key`".into()));
        assert!(req("put", "global", Some("k"), None).expect_err("value").contains("needs a `value`"));
        assert!(req("put", "global", Some("k"), Some(json!([1]))).expect_err("array").contains("string, number or boolean"));
        assert!(req("get", "global", Some("k"), Some(json!("v"))).expect_err("stray").contains("put's only"));
        assert!(req("get", "global", Some("a b"), None).expect_err("space").contains("can't hold"));
        assert!(req("get", "global", Some("a=b"), None).is_err());
        assert!(req("get", "global", Some(""), None).is_err());
        assert!(req("list", "global", None, None).is_ok(), "list needs no key");
    }

    #[test]
    fn users_are_ids_or_current() {
        assert_eq!(User::parse(&json!(0)), Ok(User::Id(0)));
        assert_eq!(User::parse(&json!("10")), Ok(User::Id(10)));
        assert_eq!(User::parse(&json!("current")), Ok(User::Current));
        for bad in [json!(-1), json!("all"), json!(""), json!(1.5), json!(true), json!(u64::MAX)] {
            assert!(User::parse(&bad).is_err(), "{bad}");
        }
        assert_eq!((User::Id(10).to_json(), User::Current.to_json()), (json!(10), json!("current")));
    }

    #[test]
    fn the_command_line_puts_the_user_first_and_quotes_only_what_needs_it() {
        let put = Request::parse("put", "global", Some("simee_t"), Some(&json!("a b's")), Some(User::Id(0))).expect("put");
        assert_eq!(put.args(), ["--user", "0", "put", "global", "simee_t", "a b's"]);
        assert_eq!(command_line(&put.args()), r"settings --user 0 put global simee_t 'a b'\''s'");
        assert_eq!(put.read_back_args().expect("get"), ["--user", "0", "get", "global", "simee_t"]);
        let n = req("put", "system", Some("font_scale"), Some(json!(1.15))).expect("number");
        assert_eq!(command_line(&n.args()), "settings put system font_scale 1.15");
        let b = req("put", "secure", Some("k"), Some(json!(true))).expect("bool");
        assert_eq!(b.args().last().map(String::as_str), Some("true"));
        let empty = req("put", "global", Some("k"), Some(json!(""))).expect("empty");
        assert_eq!(command_line(&empty.args()), "settings put global k ''");
        let list = Request::parse("list", "secure", None, None, Some(User::Current)).expect("list");
        assert_eq!(command_line(&list.args()), "settings --user current list secure");
        assert_eq!(list.read_back_args(), None);
    }

    #[test]
    fn get_reads_null_as_no_row_and_keeps_inner_text() {
        assert_eq!(parse_get("null\n"), None);
        assert_eq!(parse_get("0\n"), Some("0".into()));
        assert_eq!(parse_get("\n"), Some(String::new()));
        assert_eq!(parse_get("line1\nline2=x\n"), Some("line1\nline2=x".into()));
        assert_eq!(parse_get(" a b \r\n"), Some(" a b ".into()));
    }

    #[test]
    fn refusals_and_delete_counts_are_read() {
        assert_eq!(refusal("Invalid namespace 'bogus'\n"), Some("Invalid namespace 'bogus'"));
        assert_eq!(refusal("Invalid user: 10\n"), Some("Invalid user: 10"));
        // Values and rows that say `Error:` or `Exception:` are data, not refusals.
        assert_eq!(refusal("Error: x\n"), None);
        assert_eq!(refusal("a=java.lang.SecurityException: x\nb=1\n"), None);
        assert_eq!(refusal("a=1\nInvalid user: 10\n"), None);
        assert_eq!(refusal("0\n"), None);
        assert_eq!(parse_deleted("Deleted 1 rows\n"), Some(1));
        assert_eq!(parse_deleted("Deleted 0 rows\n"), Some(0));
        assert_eq!(parse_deleted(""), None);
    }

    #[test]
    fn list_and_get_keep_values_that_say_error_or_exception() {
        let rows = parse_list("a=Error: x\nb=java.lang.RuntimeException: boom\nc=1\n");
        assert_eq!(rows.len(), 3);
        assert_eq!(rows["a"].as_deref(), Some("Error: x"));
        assert_eq!(rows["b"].as_deref(), Some("java.lang.RuntimeException: boom"));
        assert_eq!(parse_get("Error: x\n"), Some("Error: x".into()));
    }

    #[test]
    fn a_key_starting_with_a_dash_is_refused() {
        assert!(check_key("-h").expect_err("refused").contains("option"));
        assert!(check_key("--user").is_err());
        assert!(check_key("a-b").is_ok());
    }

    #[test]
    fn list_reads_an_api_36_guests_three_tables() {
        let system = parse_list(include_str!("../testdata/settings-list-system-api36.txt"));
        assert_eq!(system.len(), 37);
        assert_eq!(system["accelerometer_rotation"].as_deref(), Some("1"));
        assert_eq!(
            system["alarm_alert"].as_deref(),
            Some("content://media/internal/audio/media/13?title=Cesium&canonical=1"),
            "a value keeps its own `=`"
        );
        let secure = parse_list(include_str!("../testdata/settings-list-secure-api36.txt"));
        assert_eq!(secure.len(), 137);
        let global = parse_list(include_str!("../testdata/settings-list-global-api36.txt"));
        assert_eq!(global.len(), 186);
        assert_eq!(global["airplane_mode_on"].as_deref(), Some("0"));
        assert_eq!(global["alarm_manager_dummy_flags"], None, "a null value");
        assert_eq!(global["_boot_Phenotype_flags"].as_deref(), Some(""), "an empty value isn't null");
    }

    #[test]
    fn list_joins_a_multi_line_value_and_skips_text_before_the_first_row() {
        let rows = parse_list("note: something\nalpha=1\nsecond line\nthird: x\nbeta=null\n");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows["alpha"].as_deref(), Some("1\nsecond line\nthird: x"));
        assert_eq!(rows["beta"], None);
        assert!(parse_list("").is_empty() && parse_list("\n").is_empty());
    }
}
