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
//!
//! The native path (#2603) is simee's settings agent in the guest: its wire is the `agent_*`
//! items here (one JSON request line, one reply line, the provider's own `key=value` list rows).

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
    words.extend(args.iter().map(|a| sim_core::shell::quote(a)));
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

// ---- The settings agent (#2603) ---------------------------------------------------------------

/// The abstract socket simee's settings agent (`sim-android`'s `native/SimeeSettings.java`)
/// serves: one request line of JSON per connection, one reply line.
pub const AGENT_SOCKET: &str = "simee-settings";

/// The `_user` the provider takes: the id, `-2` (`UserHandle.USER_CURRENT`) for the user in the
/// foreground, and the system user (0) when none was given, as the `settings` command defaults.
pub fn agent_user(user: Option<&User>) -> i64 {
    match user {
        None => 0,
        Some(User::Id(n)) => i64::from(*n),
        Some(User::Current) => -2,
    }
}

/// The agent's request line for one provider call: `op` (get, put, delete or list) on `ns` for
/// `user`, with the agent `version` it is meant for (an agent of another version refuses it before
/// acting).
pub fn agent_request(op: &str, ns: Namespace, user: Option<&User>, key: Option<&str>, value: Option<&str>, version: &str) -> String {
    let mut o = serde_json::json!({"v": version, "op": op, "ns": ns.as_str(), "user": agent_user(user)});
    if let Some(k) = key {
        o["key"] = serde_json::json!(k);
    }
    if let Some(v) = value {
        o["value"] = serde_json::json!(v);
    }
    format!("{o}\n")
}

/// Why the agent didn't answer a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentError {
    /// It is another version and acted on nothing: start this one and send the request again.
    Version(String),
    /// It refused or the provider failed: its words.
    Refused(String),
    /// Its reply wasn't one line of the agent's JSON.
    Malformed(String),
}

impl std::fmt::Display for AgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AgentError::Version(m) => write!(f, "the settings agent is another version: {m}"),
            AgentError::Refused(m) => write!(f, "the settings agent: {m}"),
            AgentError::Malformed(m) => write!(f, "the settings agent's reply isn't its JSON: {m}"),
        }
    }
}

impl AgentError {
    /// Whether the agent's cached binders are dead (#4183): the system server restarted under it (a
    /// `locale` change does that), so a call answers `DeadObjectException` (or the `DeadSystemException` a framework call makes of it) before any service ran
    /// it, and a fresh agent can send the request again. A failure the agent says came after the
    /// command ran (`(after the command ran)`) is never stale: the change was made, and sending it
    /// again, or running stock, would make it twice.
    pub fn is_stale(&self) -> bool {
        matches!(self, AgentError::Refused(m) if is_stale_text(m))
    }
}

/// [`AgentError::is_stale`] for an error's text.
pub fn is_stale_text(text: &str) -> bool {
    (text.contains("DeadObjectException") || text.contains("DeadSystemException")) && !text.contains(RAN)
}

/// What the agent's error says when the command had already run.
const RAN: &str = "(after the command ran)";

/// The agent's reply, checked: its fields on `"ok": true`, else why not.
pub fn agent_reply(text: &str) -> Result<serde_json::Value, AgentError> {
    let line = text.trim_end_matches(['\n', '\r']);
    let v: serde_json::Value = serde_json::from_str(line).map_err(|e| AgentError::Malformed(format!("{e}: {}", clip(line))))?;
    match v.get("ok").and_then(serde_json::Value::as_bool) {
        Some(true) => Ok(v),
        Some(false) => {
            let why = v.get("error").and_then(serde_json::Value::as_str).unwrap_or("(no reason)").to_owned();
            Err(if v.get("code").and_then(serde_json::Value::as_str) == Some("version") {
                AgentError::Version(why)
            } else {
                AgentError::Refused(why)
            })
        }
        None => Err(AgentError::Malformed(format!("no `ok`: {}", clip(line)))),
    }
}

/// Whether an agent request may be sent again after its connection dropped with no whole reply
/// (#4276): the agent may have run it, so only a request whose second run leaves the device as
/// one run would is repeated. Those are the reads (a provider `get` or `list`, `ping`, `clock`,
/// `users`, a service dump, `appops get`, `ime list`, `ime current` and `ime editor`), a provider `put` or
/// `delete` (the row ends with the value either way), and the service commands that set a state
/// rather than add to one: `appops set`, `cmd notification allow_dnd`, `disallow_dnd`,
/// `allow_listener` and `disallow_listener`, `cmd package grant` and `revoke`, and its queries, and writing the
/// package state out (`flush_packages`). Anything else
/// (an intent, a notification post, a content insert or call, a log read that clears, `quit`) is
/// never repeated.
pub fn agent_repeatable(request: &serde_json::Value) -> bool {
    let field = |k: &str| request.get(k).and_then(serde_json::Value::as_str).unwrap_or("");
    let verb = request.get("args").and_then(|a| a.get(0)).and_then(serde_json::Value::as_str).unwrap_or("");
    match field("op") {
        "get" | "list" | "ping" | "clock" | "users" | "put" | "delete" | "capture" | "flush_packages" => true,
        "ime" => matches!(field("action"), "list" | "current" | "editor"),
        "svc" => match (field("call"), field("service")) {
            ("dump", _) => true,
            ("shell", "appops") => matches!(verb, "get" | "set"),
            ("shell", "notification") => matches!(verb, "allow_dnd" | "disallow_dnd" | "allow_listener" | "disallow_listener"),
            ("shell", "package") => {
                matches!(verb, "grant" | "revoke" | "query-activities" | "resolve-activity" | "query-services" | "query-receivers")
            }
            _ => false,
        },
        _ => false,
    }
}

fn clip(s: &str) -> String {
    let mut out: String = s.chars().take(120).collect();
    if out.len() < s.len() {
        out.push('…');
    }
    out
}

/// A get's `value`: a string, or null for no row. Like `get` over adb, the text `null` is no row.
pub fn agent_value(reply: &serde_json::Value) -> Result<Option<String>, AgentError> {
    match reply.get("value") {
        Some(serde_json::Value::String(s)) => Ok((s != "null").then(|| s.clone())),
        Some(serde_json::Value::Null) => Ok(None),
        _ => Err(AgentError::Malformed("a get's reply has no string or null `value`".into())),
    }
}

/// A delete's count of rows removed, when the provider gave one.
pub fn agent_deleted(reply: &serde_json::Value) -> Option<u64> {
    reply.get("deleted").and_then(serde_json::Value::as_u64)
}

/// A list's rows by key, from the provider's `key=value` strings (one per row, so a value with a
/// newline in it stays whole); a `null` value is `None`, as `list` over adb reads it.
pub fn agent_rows(reply: &serde_json::Value) -> Result<BTreeMap<String, Option<String>>, AgentError> {
    let rows = reply
        .get("rows")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| AgentError::Malformed("a list's reply has no `rows`".into()))?;
    let mut out = BTreeMap::new();
    for row in rows {
        let row = row.as_str().ok_or_else(|| AgentError::Malformed(format!("a row that isn't a string: {row}")))?;
        let (key, value) = row.split_once('=').ok_or_else(|| AgentError::Malformed(format!("a row with no `=`: {}", clip(row))))?;
        out.insert(key.to_owned(), (value != "null").then(|| value.to_owned()));
    }
    Ok(out)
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

    #[test]
    fn agent_requests_carry_the_version_and_the_providers_user() {
        let line = agent_request("put", Namespace::Secure, Some(&User::Current), Some("k"), Some("a\nb"), "v1");
        assert!(line.ends_with('\n') && line.matches('\n').count() == 1, "one line: {line:?}");
        let v: serde_json::Value = serde_json::from_str(line.trim_end()).expect("json");
        assert_eq!(v, json!({"v": "v1", "op": "put", "ns": "secure", "user": -2, "key": "k", "value": "a\nb"}));
        let list = agent_request("list", Namespace::Global, None, None, None, "v1");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(list.trim_end()).expect("json"),
            json!({"v": "v1", "op": "list", "ns": "global", "user": 0})
        );
        assert_eq!(agent_user(Some(&User::Id(10))), 10);
    }

    #[test]
    fn agent_replies_are_read_or_say_why_not() {
        let get = agent_reply("{\"ok\":true,\"value\":\"1.0\"}\n").expect("ok");
        assert_eq!(agent_value(&get), Ok(Some("1.0".into())));
        assert_eq!(agent_value(&json!({"ok": true, "value": null})), Ok(None));
        assert_eq!(agent_value(&json!({"ok": true, "value": "null"})), Ok(None), "as get over adb reads it");
        assert!(matches!(agent_value(&json!({"ok": true})), Err(AgentError::Malformed(_))));
        assert_eq!(agent_deleted(&json!({"ok": true, "deleted": 1})), Some(1));
        assert_eq!(agent_deleted(&json!({"ok": true, "deleted": null})), None);
        let old = agent_reply(r#"{"ok":false,"code":"version","error":"this agent is version a"}"#);
        assert_eq!(old, Err(AgentError::Version("this agent is version a".into())));
        let refused = agent_reply(r#"{"ok":false,"code":"failed","error":"SecurityException: no"}"#).expect_err("refused");
        assert_eq!(refused.to_string(), "the settings agent: SecurityException: no");
        assert!(matches!(agent_reply(""), Err(AgentError::Malformed(_))));
        assert!(matches!(agent_reply("{}"), Err(AgentError::Malformed(_))));
        for dead in [
            "DeadObjectException",
            "put: android.os.DeadObjectException: null",
            "current: android.os.DeadSystemException: The system died; earlier logs will point to the root cause",
            "ime: android.os.DeadObjectException",
        ] {
            assert!(AgentError::Refused(dead.into()).is_stale(), "{dead}");
        }
        // A call that raised isn't a dead binder, and a change that ran is never sent again.
        for not in [
            "ime: java.lang.reflect.InvocationTargetException",
            "binder: dead object",
            "set (after the command ran): android.os.DeadObjectException",
        ] {
            assert!(!AgentError::Refused(not.into()).is_stale(), "{not}");
        }
        assert!(!refused.is_stale(), "a refusal isn't a dead binder");
        assert!(!AgentError::Version("DeadObjectException".into()).is_stale());
    }

    #[test]
    fn agent_rows_split_at_the_first_equals_and_keep_newlines() {
        let reply = json!({"ok": true, "rows": ["a=1", "b=x=y", "c=null", "d=line1\nline2=z", "e="]});
        let rows = agent_rows(&reply).expect("rows");
        assert_eq!(rows.len(), 5);
        assert_eq!(rows["b"].as_deref(), Some("x=y"));
        assert_eq!(rows["c"], None);
        assert_eq!(rows["d"].as_deref(), Some("line1\nline2=z"), "a multi-line value stays one row");
        assert_eq!(rows["e"].as_deref(), Some(""));
        assert!(agent_rows(&json!({"ok": true, "rows": ["noequals"]})).is_err());
        assert!(agent_rows(&json!({"ok": true})).is_err());
    }

    /// Only reads and requests that set a state are repeated after a dropped connection (#4276);
    /// a post, an intent or a content insert would run twice.
    #[test]
    fn only_requests_safe_to_run_twice_are_repeatable() {
        use crate::app_ops::Command;
        let line = |op: &str| -> serde_json::Value {
            serde_json::from_str(&agent_request(op, Namespace::Global, None, Some("k"), Some("v"), "x")).expect("json")
        };
        for op in ["get", "list", "put", "delete"] {
            assert!(agent_repeatable(&line(op)), "{op}");
        }
        let repeatable = [
            Command::OpsGet { package: "p".into(), op: None },
            Command::OpsSet { package: "p".into(), op: "o".into(), mode: "allow".into() },
            Command::Setting { key: "k".into() },
            Command::Listener { component: "p/.S".into(), allow: true },
            Command::Listener { component: "p/.S".into(), allow: false },
            Command::Dnd { package: "p".into(), allow: true },
            Command::Dnd { package: "p".into(), allow: false },
            Command::Permission { package: "p".into(), grant: true },
            Command::Permission { package: "p".into(), grant: false },
            Command::DumpPackage { package: "p".into() },
            Command::DumpNotification,
            Command::Sdk,
        ];
        for c in &repeatable {
            assert!(agent_repeatable(&c.agent_request()), "{c:?}");
        }
        let post = Command::Post { tag: "t".into(), title: None, text: "x".into(), picture: None };
        assert!(!agent_repeatable(&post.agent_request()), "a second post is a second notification");
        for once in [
            serde_json::json!({"op": "intent", "action": "start"}),
            serde_json::json!({"op": "content", "action": "insert"}),
            serde_json::json!({"op": "logs", "clear": true}),
            serde_json::json!({"op": "quit"}),
            serde_json::json!({"op": "ime", "action": "set", "id": "a/.B"}),
            serde_json::json!({"op": "svc", "call": "shell", "service": "notification", "args": ["set_dnd", "on"]}),
            serde_json::json!({"op": "svc", "call": "shell", "service": "appops", "args": ["reset"]}),
            serde_json::json!({}),
        ] {
            assert!(!agent_repeatable(&once), "{once}");
        }
        assert!(agent_repeatable(&serde_json::json!({"op": "ime", "action": "list", "user": -2})));
    }
}
