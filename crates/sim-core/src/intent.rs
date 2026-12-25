//! Android intents (#2440): the request `intent {kind, action, data, type, categories, component,
//! extras, flags, user}` reads, the `am start|broadcast|startservice` command line it builds
//! (every extra by its `am` flag, every argument quoted for the guest's shell) and the reading of
//! what `am` printed. The native path (#2617) sends the same intent as typed fields to simee's
//! guest agent ([`Intent::agent_request`]) and reads its reply into the same [`Outcome`], with
//! `am`'s own words for each result ([`agent_outcome`]). Pure: running either is `sim_android`'s.

use serde_json::{Map, Value, json};

/// Which `am` command sends the intent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `am start`: an activity.
    Start,
    /// `am broadcast`.
    Broadcast,
    /// `am startservice`.
    Service,
}

impl Kind {
    pub const CHOICES: &'static str = "start|broadcast|service";

    pub fn parse(s: &str) -> Result<Kind, String> {
        match s {
            "start" => Ok(Kind::Start),
            "broadcast" => Ok(Kind::Broadcast),
            "service" => Ok(Kind::Service),
            other => Err(format!("unknown kind `{other}` ({})", Kind::CHOICES)),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Start => "start",
            Kind::Broadcast => "broadcast",
            Kind::Service => "service",
        }
    }

    fn am(self) -> &'static str {
        match self {
            Kind::Start => "start",
            Kind::Broadcast => "broadcast",
            Kind::Service => "startservice",
        }
    }
}

/// One extra's value, by the `am` flag that sends it.
#[derive(Clone, Debug, PartialEq)]
pub enum Extra {
    /// `--es`.
    Str(String),
    /// `--esn`: a null string.
    Null,
    /// `--ez`.
    Bool(bool),
    /// `--ei`.
    Int(i32),
    /// `--el`.
    Long(i64),
    /// `--ef`.
    Float(f64),
    /// `--eu`: a URI.
    Uri(String),
    /// `--ecn`: a component name.
    Component(String),
    /// `--eia`.
    IntArray(Vec<i32>),
    /// `--ela`.
    LongArray(Vec<i64>),
    /// `--efa`.
    FloatArray(Vec<f64>),
    /// `--esa`.
    StrArray(Vec<String>),
    /// `--eial`.
    IntList(Vec<i32>),
    /// `--elal`.
    LongList(Vec<i64>),
    /// `--efal`.
    FloatList(Vec<f64>),
    /// `--esal`.
    StrList(Vec<String>),
}

/// The user an intent is sent as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum User {
    Current,
    All,
    Id(u32),
}

impl User {
    pub fn parse(v: &Value) -> Result<User, String> {
        match v {
            Value::Number(n) => {
                n.as_u64().and_then(|n| u32::try_from(n).ok()).map(User::Id).ok_or_else(|| format!("`user` {n} isn't a user id"))
            }
            Value::String(s) => match s.as_str() {
                "current" => Ok(User::Current),
                "all" => Ok(User::All),
                digits => digits.parse().map(User::Id).map_err(|_| format!("`user` must be a user id, `current` or `all`, not `{s}`")),
            },
            other => Err(format!("`user` must be a user id, `current` or `all`, not {other}")),
        }
    }

    /// The word `am` and `pm` take after `--user`.
    pub fn arg(&self) -> String {
        match self {
            User::Current => "current".into(),
            User::All => "all".into(),
            User::Id(n) => n.to_string(),
        }
    }
}

/// One intent, its fields checked.
#[derive(Clone, Debug, PartialEq)]
pub struct Intent {
    pub kind: Kind,
    pub action: Option<String>,
    pub data: Option<String>,
    pub mime: Option<String>,
    pub categories: Vec<String>,
    pub component: Option<String>,
    pub package: Option<String>,
    pub extras: Vec<(String, Extra)>,
    pub flags: u32,
    pub user: Option<User>,
    /// `am start -W`: wait for the launch and report it.
    pub wait: bool,
    /// Send nothing: say who would take it ([`crate::intent_query`], #4966).
    pub dry_run: bool,
}

/// `Intent` flag names and their values (`android.content.Intent`), with or without the `FLAG_`
/// prefix.
const FLAGS: &[(&str, u32)] = &[
    ("GRANT_READ_URI_PERMISSION", 0x1),
    ("GRANT_WRITE_URI_PERMISSION", 0x2),
    ("FROM_BACKGROUND", 0x4),
    ("DEBUG_LOG_RESOLUTION", 0x8),
    ("EXCLUDE_STOPPED_PACKAGES", 0x10),
    ("INCLUDE_STOPPED_PACKAGES", 0x20),
    ("ACTIVITY_LAUNCH_ADJACENT", 0x1000),
    ("ACTIVITY_CLEAR_TASK", 0x8000),
    ("ACTIVITY_NO_ANIMATION", 0x10000),
    ("ACTIVITY_REORDER_TO_FRONT", 0x20000),
    ("ACTIVITY_BROUGHT_TO_FRONT", 0x400000),
    ("ACTIVITY_RESET_TASK_IF_NEEDED", 0x200000),
    ("ACTIVITY_EXCLUDE_FROM_RECENTS", 0x800000),
    ("ACTIVITY_PREVIOUS_IS_TOP", 0x1000000),
    ("ACTIVITY_CLEAR_TOP", 0x4000000),
    ("ACTIVITY_MULTIPLE_TASK", 0x8000000),
    ("ACTIVITY_NEW_TASK", 0x10000000),
    ("ACTIVITY_SINGLE_TOP", 0x20000000),
    ("ACTIVITY_NO_HISTORY", 0x40000000),
    ("RECEIVER_VISIBLE_TO_INSTANT_APPS", 0x200000),
    ("RECEIVER_NO_ABORT", 0x8000000),
    ("RECEIVER_FOREGROUND", 0x10000000),
    ("RECEIVER_REPLACE_PENDING", 0x20000000),
    ("RECEIVER_REGISTERED_ONLY", 0x40000000),
];

/// One flag: a name (`ACTIVITY_NEW_TASK`, `FLAG_ACTIVITY_NEW_TASK`) or a number (`268435456`,
/// `0x10000000`).
pub fn parse_flag(v: &Value) -> Result<u32, String> {
    match v {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| format!("flag {n} isn't a 32-bit value")),
        Value::String(s) => {
            let t = s.trim();
            if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                return u32::from_str_radix(hex, 16).map_err(|_| format!("flag `{s}` isn't a 32-bit value"));
            }
            if t.chars().all(|c| c.is_ascii_digit()) && !t.is_empty() {
                return t.parse().map_err(|_| format!("flag `{s}` isn't a 32-bit value"));
            }
            let name = t.strip_prefix("FLAG_").unwrap_or(t);
            FLAGS
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| *v)
                .ok_or_else(|| format!("unknown flag `{s}` (a FLAG_ACTIVITY_* or FLAG_RECEIVER_* name, or a number)"))
        }
        other => Err(format!("a flag is a name or a number, not {other}")),
    }
}

fn bad_text(s: &str) -> bool {
    s.is_empty() || s.contains(['\n', '\r', '\0'])
}

/// A name `am` takes as an option's value: no empty text, control characters or leading dash (it
/// would read as another option).
fn checked<'a>(what: &str, s: &'a str) -> Result<&'a str, String> {
    if bad_text(s) || s.starts_with('-') {
        return Err(format!("`{s}` isn't {what}"));
    }
    Ok(s)
}

fn strings(p: &Value, key: &str) -> Result<Vec<String>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(s)) => Ok(vec![s.clone()]),
        Some(Value::Array(a)) => {
            a.iter().map(|v| v.as_str().map(str::to_owned).ok_or_else(|| format!("`{key}` holds strings, not {v}"))).collect()
        }
        Some(other) => Err(format!("`{key}` must be a list of strings, not {other}")),
    }
}

fn opt(p: &Value, key: &str) -> Result<Option<String>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(format!("`{key}` must be a string, not {other}")),
    }
}

fn int32(n: &serde_json::Number) -> Option<i32> {
    n.as_i64().and_then(|n| i32::try_from(n).ok())
}

fn string_of(v: &Value, what: &str) -> Result<String, String> {
    v.as_str().map(str::to_owned).ok_or_else(|| format!("{what} must be a string, not {v}"))
}

/// An array extra's elements all of one number type: `ints` (32-bit), else `longs`, else `floats`.
fn numbers(a: &[Value], key: &str) -> Result<Extra, String> {
    if a.is_empty() {
        return Err(format!(
            "extra `{key}` is an empty array: give its type, {{\"type\": \"int_array\", \"value\": []}} names none either, so send no extra"
        ));
    }
    if a.iter().all(|v| matches!(v, Value::Number(n) if n.is_i64() || n.is_u64())) {
        let longs: Vec<i64> = a.iter().filter_map(Value::as_i64).collect();
        if longs.len() != a.len() {
            return Err(format!("extra `{key}` has a number past 64 bits"));
        }
        return Ok(match longs.iter().map(|n| i32::try_from(*n)).collect::<Result<Vec<_>, _>>() {
            Ok(ints) => Extra::IntArray(ints),
            Err(_) => Extra::LongArray(longs),
        });
    }
    if a.iter().all(Value::is_number) {
        return Ok(Extra::FloatArray(a.iter().filter_map(Value::as_f64).collect()));
    }
    if a.iter().all(Value::is_string) {
        return Ok(Extra::StrArray(a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()));
    }
    Err(format!("extra `{key}` is an array of mixed or unsupported elements (numbers or strings only)"))
}

/// `am`'s array flags can't send an empty array (an empty value reads as no argument).
fn nonempty<T>(key: &str, a: Vec<T>) -> Result<Vec<T>, String> {
    if a.is_empty() { Err(format!("extra `{key}` is an empty array, which `am` can't send")) } else { Ok(a) }
}

fn typed(key: &str, ty: &str, v: &Value) -> Result<Extra, String> {
    if let Some(s) = v.as_str().filter(|s| s.contains('\0')) {
        return Err(format!("extra `{key}` holds a NUL: {s:?}"));
    }
    let ints = |v: &Value| -> Result<Vec<i32>, String> {
        let a = v.as_array().ok_or_else(|| format!("extra `{key}` ({ty}) needs an array"))?;
        a.iter()
            .map(|e| e.as_i64().and_then(|n| i32::try_from(n).ok()).ok_or_else(|| format!("extra `{key}`: {e} isn't a 32-bit integer")))
            .collect()
    };
    let longs = |v: &Value| -> Result<Vec<i64>, String> {
        let a = v.as_array().ok_or_else(|| format!("extra `{key}` ({ty}) needs an array"))?;
        a.iter().map(|e| e.as_i64().ok_or_else(|| format!("extra `{key}`: {e} isn't an integer"))).collect()
    };
    let floats = |v: &Value| -> Result<Vec<f64>, String> {
        let a = v.as_array().ok_or_else(|| format!("extra `{key}` ({ty}) needs an array"))?;
        a.iter().map(|e| e.as_f64().ok_or_else(|| format!("extra `{key}`: {e} isn't a number"))).collect()
    };
    let strs = |v: &Value| -> Result<Vec<String>, String> {
        let a = v.as_array().ok_or_else(|| format!("extra `{key}` ({ty}) needs an array"))?;
        a.iter().map(|e| string_of(e, &format!("extra `{key}`'s element"))).collect()
    };
    Ok(match ty {
        "string" => Extra::Str(string_of(v, &format!("extra `{key}`"))?),
        "null" => Extra::Null,
        "bool" | "boolean" => Extra::Bool(v.as_bool().ok_or_else(|| format!("extra `{key}` (bool) must be true or false, not {v}"))?),
        "int" => Extra::Int(
            v.as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| format!("extra `{key}` (int) must be a 32-bit integer, not {v}"))?,
        ),
        "long" => Extra::Long(v.as_i64().ok_or_else(|| format!("extra `{key}` (long) must be an integer, not {v}"))?),
        "float" | "double" => Extra::Float(v.as_f64().ok_or_else(|| format!("extra `{key}` (float) must be a number, not {v}"))?),
        "uri" => Extra::Uri(string_of(v, &format!("extra `{key}`"))?),
        "component" => Extra::Component(string_of(v, &format!("extra `{key}`"))?),
        "int_array" => Extra::IntArray(nonempty(key, ints(v)?)?),
        "long_array" => Extra::LongArray(nonempty(key, longs(v)?)?),
        "float_array" => Extra::FloatArray(nonempty(key, floats(v)?)?),
        "string_array" => Extra::StrArray(nonempty(key, strs(v)?)?),
        "int_list" => Extra::IntList(ints(v)?),
        "long_list" => Extra::LongList(longs(v)?),
        "float_list" => Extra::FloatList(floats(v)?),
        "string_list" => Extra::StrList(strs(v)?),
        other => {
            return Err(format!(
                "extra `{key}` has unknown type `{other}` (string, null, bool, int, long, float, uri, component, int_array, long_array, \
                 float_array, string_array, int_list, long_list, float_list, string_list)"
            ));
        }
    })
}

/// One extra by its JSON value: a string, null, boolean, integer (int, or long past 32 bits),
/// other number (float) or array of one of those; or `{"type": ..., "value": ...}` for the rest.
pub fn parse_extra(key: &str, v: &Value) -> Result<Extra, String> {
    Ok(match v {
        Value::String(s) if s.contains('\0') => return Err(format!("extra `{key}` holds a NUL")),
        Value::String(s) => Extra::Str(s.clone()),
        Value::Null => Extra::Null,
        Value::Bool(b) => Extra::Bool(*b),
        Value::Number(n) if n.is_i64() || n.is_u64() => match int32(n) {
            Some(i) => Extra::Int(i),
            None => Extra::Long(n.as_i64().ok_or_else(|| format!("extra `{key}`: {n} is past 64 bits"))?),
        },
        Value::Number(n) => Extra::Float(n.as_f64().ok_or_else(|| format!("extra `{key}`: {n} isn't a number"))?),
        Value::Array(a) => numbers(a, key)?,
        Value::Object(o) => {
            let ty = o
                .get("type")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("extra `{key}` is an object: it needs a string `type` and a `value`"))?;
            if let Some(extra) = o.keys().find(|k| !matches!(k.as_str(), "type" | "value")) {
                return Err(format!("extra `{key}` has `{extra}`: a typed extra is {{type, value}}"));
            }
            typed(key, ty, o.get("value").unwrap_or(&Value::Null))?
        }
    })
}

impl Intent {
    /// The intent `p` describes (`kind`, `action`, `data`, `type`, `categories`, `component`,
    /// `bundle_id` as the package, `extras`, `flags`, `user`, `wait`), checked.
    pub fn parse(p: &Value) -> Result<Intent, String> {
        let kind = Kind::parse(p.get("kind").and_then(Value::as_str).unwrap_or("start"))?;
        let action = opt(p, "action")?;
        let data = opt(p, "data")?;
        let mime = opt(p, "type")?;
        let component = opt(p, "component")?;
        let package = opt(p, "bundle_id")?;
        let categories = strings(p, "categories")?;
        if action.is_none() && data.is_none() && component.is_none() {
            return Err("give `action`, `data` or `component`: an intent with none of them names nothing to send to".into());
        }
        if let Some(a) = &action {
            checked("an intent action", a)?;
        }
        if let Some(d) = &data
            && bad_text(d)
        {
            return Err(format!("`{d}` isn't intent data (a URI)"));
        }
        if let Some(t) = &mime {
            checked("a MIME type", t)?;
            if !t.contains('/') {
                return Err(format!("`{t}` isn't a MIME type (type/subtype)"));
            }
        }
        for c in &categories {
            checked("an intent category", c)?;
        }
        if let Some(c) = &component {
            let (pkg, class) = c.split_once('/').ok_or_else(|| format!("component `{c}` is package/class (com.example/.Main)"))?;
            checked("a component's package", pkg)?;
            if bad_text(class) || class.contains(['/', ' ', '\'', '"']) {
                return Err(format!("component `{c}` is package/class (com.example/.Main)"));
            }
        }
        if let Some(pkg) = &package
            && (pkg.is_empty() || !pkg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.'))
        {
            return Err(format!("`{pkg}` isn't a package name"));
        }
        let extras = match p.get("extras") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Object(m)) => extras_of(m)?,
            Some(other) => return Err(format!("`extras` must be an object, not {other}")),
        };
        let flags = match p.get("flags") {
            None | Some(Value::Null) => 0,
            Some(Value::Array(a)) => a.iter().try_fold(0u32, |acc, v| parse_flag(v).map(|f| acc | f))?,
            Some(one) => parse_flag(one)?,
        };
        let user = match p.get("user") {
            None | Some(Value::Null) => None,
            Some(v) => Some(User::parse(v)?),
        };
        let wait = match p.get("wait") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(other) => return Err(format!("`wait` must be true or false, not {other}")),
        };
        let dry_run = match p.get("dry_run") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(other) => return Err(format!("`dry_run` must be true or false, not {other}")),
        };
        if wait && kind != Kind::Start {
            return Err("`wait` (am start -W) goes with kind `start`".into());
        }
        let intent = Intent { kind, action, data, mime, categories, component, package, extras, flags, user, wait, dry_run };
        if dry_run {
            crate::intent_query::queries(&intent)?;
        }
        Ok(intent)
    }

    /// The command's words, each with whether it is `am`'s own (a command or option name, never
    /// quoted) rather than a value.
    fn words(&self) -> Vec<(String, bool)> {
        let mut v = vec![("am".to_owned(), true), (self.kind.am().to_owned(), true)];
        if self.wait {
            v.push(("-W".into(), true));
        }
        fn pair(v: &mut Vec<(String, bool)>, flag: &str, value: &str) {
            v.push((flag.to_owned(), true));
            v.push((value.to_owned(), false));
        }
        if let Some(a) = &self.action {
            pair(&mut v, "-a", a);
        }
        if let Some(d) = &self.data {
            pair(&mut v, "-d", d);
        }
        if let Some(t) = &self.mime {
            pair(&mut v, "-t", t);
        }
        for c in &self.categories {
            pair(&mut v, "-c", c);
        }
        if let Some(c) = &self.component {
            pair(&mut v, "-n", c);
        }
        if let Some(p) = &self.package {
            pair(&mut v, "-p", p);
        }
        for (key, extra) in &self.extras {
            extra_args(key, extra, &mut v);
        }
        if self.flags != 0 {
            pair(&mut v, "-f", &(self.flags as i32).to_string());
        }
        if let Some(u) = &self.user {
            pair(&mut v, "--user", &u.arg());
        }
        v
    }

    /// The `am` command's arguments, unquoted.
    pub fn argv(&self) -> Vec<String> {
        self.words().into_iter().map(|(w, _)| w).collect()
    }

    /// One command line for the guest's shell: every value quoted, `am`'s own words bare.
    pub fn command(&self) -> String {
        self.words().into_iter().map(|(w, own)| if own { w } else { quote(&w) }).collect::<Vec<_>>().join(" ")
    }
}

fn extras_of(m: &Map<String, Value>) -> Result<Vec<(String, Extra)>, String> {
    m.iter()
        .map(|(k, v)| {
            if bad_text(k) {
                return Err(format!("`{k}` isn't an extra's name"));
            }
            parse_extra(k, v).map(|e| (k.clone(), e))
        })
        .collect()
}

/// `s` as one word for a POSIX shell.
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// `am`'s string arrays split on commas; a comma in an element is escaped.
fn escape_commas(s: &str) -> String {
    s.replace(',', "\\,")
}

fn join_nums<T: ToString>(a: &[T]) -> String {
    a.iter().map(T::to_string).collect::<Vec<_>>().join(",")
}

fn extra_args(key: &str, extra: &Extra, v: &mut Vec<(String, bool)>) {
    let mut put = |flag: &str, value: Option<String>| {
        v.push((flag.to_owned(), true));
        v.push((key.to_owned(), false));
        v.extend(value.map(|s| (s, false)));
    };
    match extra {
        Extra::Str(s) => put("--es", Some(s.clone())),
        Extra::Null => put("--esn", None),
        Extra::Bool(b) => put("--ez", Some(b.to_string())),
        Extra::Int(n) => put("--ei", Some(n.to_string())),
        Extra::Long(n) => put("--el", Some(n.to_string())),
        Extra::Float(f) => put("--ef", Some(f.to_string())),
        Extra::Uri(s) => put("--eu", Some(s.clone())),
        Extra::Component(s) => put("--ecn", Some(s.clone())),
        Extra::IntArray(a) => put("--eia", Some(join_nums(a))),
        Extra::LongArray(a) => put("--ela", Some(join_nums(a))),
        Extra::FloatArray(a) => put("--efa", Some(join_nums(a))),
        Extra::StrArray(a) => put("--esa", Some(a.iter().map(|s| escape_commas(s)).collect::<Vec<_>>().join(","))),
        Extra::IntList(a) => put("--eial", Some(join_nums(a))),
        Extra::LongList(a) => put("--elal", Some(join_nums(a))),
        Extra::FloatList(a) => put("--efal", Some(join_nums(a))),
        Extra::StrList(a) => put("--esal", Some(a.iter().map(|s| escape_commas(s)).collect::<Vec<_>>().join(","))),
    }
}

/// What `am` reported for one intent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outcome {
    /// `Intent { ... }` as `am` echoed it.
    pub intent: Option<String>,
    /// A broadcast's result code.
    pub result: Option<i32>,
    /// `am start -W`: `Status`, `Activity`, `LaunchState`, `TotalTime`.
    pub status: Option<String>,
    pub activity: Option<String>,
    pub launch_state: Option<String>,
    pub total_time_ms: Option<u64>,
    /// A `Warning:` line: the call worked, with a caveat (the task was brought to the front).
    pub warning: Option<String>,
}

/// Reads `am`'s output: an `Error:` line, an exception or `Status: error` is an error naming it
/// (`am` exits 0 for these), anything else an [`Outcome`].
pub fn parse_output(kind: Kind, out: &str) -> Result<Outcome, String> {
    let mut o = Outcome::default();
    for line in out.lines().map(str::trim) {
        if line.starts_with("Error type") {
            continue;
        }
        if line.starts_with("Error")
            || line.starts_with("java.lang.")
            || line.starts_with("Exception")
            || line.contains("SecurityException")
        {
            return Err(line.to_owned());
        }
        if let Some(rest) = line.strip_prefix("Warning:") {
            o.warning = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("Starting:").or_else(|| line.strip_prefix("Starting service:")) {
            o.intent = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("Broadcasting:") {
            o.intent.get_or_insert_with(|| rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("Broadcast completed:") {
            o.result = rest.split(',').find_map(|f| f.trim().strip_prefix("result=")).and_then(|n| n.trim().parse().ok());
        } else if let Some(rest) = line.strip_prefix("Status:") {
            o.status = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("Activity:") {
            o.activity = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("LaunchState:") {
            o.launch_state = Some(rest.trim().to_owned());
        } else if let Some(rest) = line.strip_prefix("TotalTime:") {
            o.total_time_ms = rest.trim().parse().ok();
        }
    }
    if o.status.as_deref().is_some_and(|s| s != "ok") {
        return Err(format!("am start -W: Status: {}", o.status.as_deref().unwrap_or_default()));
    }
    if kind == Kind::Broadcast && o.result.is_none() && o.intent.is_none() {
        return Err(format!("am broadcast printed no result: {}", out.trim()));
    }
    Ok(o)
}

impl Outcome {
    pub fn to_json(&self, kind: Kind, command: &str) -> Value {
        let mut v = json!({"kind": kind.name(), "command": command});
        let m = v.as_object_mut().expect("an object");
        for (k, val) in [
            ("intent", self.intent.as_ref().map(|s| json!(s))),
            ("result", self.result.map(|n| json!(n))),
            ("status", self.status.as_ref().map(|s| json!(s))),
            ("activity", self.activity.as_ref().map(|s| json!(s))),
            ("launch_state", self.launch_state.as_ref().map(|s| json!(s))),
            ("total_time_ms", self.total_time_ms.map(|n| json!(n))),
            ("warning", self.warning.as_ref().map(|s| json!(s))),
        ] {
            if let Some(val) = val {
                m.insert(k.to_owned(), val);
            }
        }
        v
    }
}

// ---- The native path (#2617) ------------------------------------------------------------------

impl User {
    /// The user id the system services take: `current` is `UserHandle.USER_CURRENT` (-2), `all`
    /// `USER_ALL` (-1).
    pub fn id(&self) -> i64 {
        match self {
            User::Current => -2,
            User::All => -1,
            User::Id(n) => i64::from(*n),
        }
    }
}

impl Extra {
    /// The agent's `{type, value}` for this extra: the type names `parse_extra` reads.
    fn agent(&self) -> (&'static str, Value) {
        match self {
            Extra::Str(s) => ("string", json!(s)),
            Extra::Null => ("null", Value::Null),
            Extra::Bool(b) => ("bool", json!(b)),
            Extra::Int(n) => ("int", json!(n)),
            Extra::Long(n) => ("long", json!(n)),
            Extra::Float(f) => ("float", json!(f)),
            Extra::Uri(s) => ("uri", json!(s)),
            Extra::Component(s) => ("component", json!(s)),
            Extra::IntArray(a) => ("int_array", json!(a)),
            Extra::LongArray(a) => ("long_array", json!(a)),
            Extra::FloatArray(a) => ("float_array", json!(a)),
            Extra::StrArray(a) => ("string_array", json!(a)),
            Extra::IntList(a) => ("int_list", json!(a)),
            Extra::LongList(a) => ("long_list", json!(a)),
            Extra::FloatList(a) => ("float_list", json!(a)),
            Extra::StrList(a) => ("string_list", json!(a)),
        }
    }
}

impl Intent {
    /// The agent's request for this intent (`{"op": "intent", ..}`, without the agent version):
    /// every field typed, nothing quoted, the user as the system services number it (`am`'s
    /// default, the current user, when none is given).
    pub fn agent_request(&self) -> Value {
        let extras: Vec<Value> = self
            .extras
            .iter()
            .map(|(key, e)| {
                let (ty, value) = e.agent();
                json!({"key": key, "type": ty, "value": value})
            })
            .collect();
        json!({
            "op": "intent",
            "kind": self.kind.name(),
            "action": self.action,
            "data": self.data,
            "type": self.mime,
            "categories": self.categories,
            "component": self.component,
            "package": self.package,
            "extras": extras,
            "flags": self.flags as i32,
            "user": self.user.as_ref().map_or(-2, User::id),
            "wait": self.wait,
        })
    }

    /// What the native path reports as its `command`: the call it made, in place of `am`'s line.
    pub fn agent_call(&self) -> &'static str {
        match (self.kind, self.wait) {
            (Kind::Start, false) => "IActivityTaskManager.startActivityAsUser",
            (Kind::Start, true) => "IActivityTaskManager.startActivityAndWait",
            (Kind::Broadcast, _) => "IActivityManager.broadcastIntent",
            (Kind::Service, _) => "IActivityManager.startService",
        }
    }
}

/// `ActivityManager`'s `START_*` codes, with what `am start` prints for each: `Ok(None)` when it
/// started, `Ok(Some(warning))` when it worked with a caveat, `Err` when it didn't start.
/// `intent` is the intent as sent and `cmp` its component's short form (`{pkg/cls}`).
fn start_result(code: i64, intent: &str, cmp: Option<&str>) -> Result<Option<String>, String> {
    Ok(Some(
        match code {
            0 => return Ok(None),
            1 => "Activity not started because intent should be handled by the caller",
            2 => "Activity not started, its current task has been brought to the front",
            3 => "Activity not started, intent has been delivered to currently running top-most instance.",
            100 => "Activity not started because the  current activity is being kept for the user.",
            -91 => return Err(format!("Error: Activity not started, unable to resolve {intent}")),
            -92 => return Err(format!("Error: Activity class {} does not exist.", cmp.unwrap_or("{}"))),
            -93 => return Err("Error: Activity not started, you requested to both forward and receive its result".into()),
            -94 => return Err("Error: Activity not started, you do not have permission to access it.".into()),
            -97 => return Err(format!("Error: Activity not started, voice control not allowed for: {intent}")),
            -98 => {
                return Err("Error: Not allowed to start background user activity that shouldn't be displayed for all users.".into());
            }
            other => return Err(format!("Error: Activity not started, unknown error code {other}")),
        }
        .to_owned(),
    ))
}

/// `WaitResult.launchState` as `am start -W` prints it.
fn launch_state(n: i64) -> String {
    match n {
        1 => "COLD".into(),
        2 => "WARM".into(),
        3 => "HOT".into(),
        4 => "RELAUNCH".into(),
        other => format!("UNKNOWN ({other})"),
    }
}

/// The agent's reply to an intent, read as `am`'s output is read ([`parse_output`]): the same
/// [`Outcome`], and the same errors (`am`'s words) where `am` would have printed one.
pub fn agent_outcome(kind: Kind, reply: &Value) -> Result<Outcome, String> {
    let text = |k: &str| reply.get(k).and_then(Value::as_str).map(str::to_owned);
    let mut o = Outcome { intent: text("intent"), ..Outcome::default() };
    match kind {
        Kind::Start => {
            let code = reply.get("code").and_then(Value::as_i64).ok_or("the agent's start reply has no `code`")?;
            let sent = text("sent").or_else(|| o.intent.clone()).unwrap_or_default();
            o.warning = start_result(code, &sent, reply.get("cmp").and_then(Value::as_str))?;
            if let Some(w) = reply.get("wait").filter(|w| w.is_object()) {
                if w["timeout"].as_bool() == Some(true) {
                    return Err("am start -W: Status: timeout".into());
                }
                o.status = Some("ok".into());
                o.launch_state = Some(launch_state(w["launch_state"].as_i64().unwrap_or(0)));
                o.activity = w["activity"].as_str().map(str::to_owned);
                o.total_time_ms = w["total_time"].as_i64().and_then(|n| u64::try_from(n).ok());
            }
        }
        Kind::Broadcast => {
            let result = reply.get("result").and_then(Value::as_i64).ok_or("the agent's broadcast reply has no `result`")?;
            o.result = Some(i32::try_from(result).map_err(|_| format!("a broadcast result {result} past 32 bits"))?);
        }
        Kind::Service => match reply.get("component").and_then(Value::as_array).map(Vec::as_slice) {
            None => return Err("Error: Not found; no service started.".into()),
            Some([pkg, cls]) => match (pkg.as_str(), cls.as_str().unwrap_or_default()) {
                (Some("!"), why) => return Err(format!("Error: Requires permission {why}")),
                (Some("!!" | "?"), why) => return Err(format!("Error: {why}")),
                _ => {}
            },
            Some(other) => return Err(format!("the agent's service reply names no component: {other:?}")),
        },
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(p: Value) -> Vec<String> {
        Intent::parse(&p).expect("parses").argv()
    }

    fn extra(key: &str, v: Value) -> Vec<String> {
        argv(json!({"action": "a.B", "extras": {key: v}}))[4..].to_vec()
    }

    #[test]
    fn a_start_builds_every_field_in_order() {
        let p = json!({"kind": "start", "action": "android.intent.action.VIEW", "data": "https://example.com/a?b=c", "type": "text/html",
            "categories": ["android.intent.category.BROWSABLE", "android.intent.category.DEFAULT"], "component": "com.example/.Main",
            "bundle_id": "com.example", "flags": ["ACTIVITY_NEW_TASK", "FLAG_ACTIVITY_CLEAR_TOP"], "user": 10, "wait": true});
        assert_eq!(
            argv(p),
            [
                "am",
                "start",
                "-W",
                "-a",
                "android.intent.action.VIEW",
                "-d",
                "https://example.com/a?b=c",
                "-t",
                "text/html",
                "-c",
                "android.intent.category.BROWSABLE",
                "-c",
                "android.intent.category.DEFAULT",
                "-n",
                "com.example/.Main",
                "-p",
                "com.example",
                "-f",
                "335544320",
                "--user",
                "10"
            ]
        );
    }

    #[test]
    fn kind_picks_the_am_command_and_defaults_to_start() {
        assert_eq!(argv(json!({"action": "x.Y"}))[..2], ["am", "start"]);
        assert_eq!(argv(json!({"kind": "broadcast", "action": "x.Y"}))[..2], ["am", "broadcast"]);
        assert_eq!(argv(json!({"kind": "service", "component": "a.b/.S"}))[..2], ["am", "startservice"]);
        assert!(Intent::parse(&json!({"kind": "activity", "action": "x"})).expect_err("kind").contains("start|broadcast|service"));
    }

    #[test]
    fn every_extra_type_has_its_am_flag() {
        assert_eq!(extra("k", json!("v")), ["--es", "k", "v"]);
        assert_eq!(extra("k", Value::Null), ["--esn", "k"]);
        assert_eq!(extra("k", json!(true)), ["--ez", "k", "true"]);
        assert_eq!(extra("k", json!(7)), ["--ei", "k", "7"]);
        assert_eq!(extra("k", json!(-2147483648i64)), ["--ei", "k", "-2147483648"]);
        assert_eq!(extra("k", json!(2147483648i64)), ["--el", "k", "2147483648"]);
        assert_eq!(extra("k", json!(1.5)), ["--ef", "k", "1.5"]);
        assert_eq!(extra("k", json!([1, 2, 3])), ["--eia", "k", "1,2,3"]);
        assert_eq!(extra("k", json!([1, 5000000000i64])), ["--ela", "k", "1,5000000000"]);
        assert_eq!(extra("k", json!([1.5, 2])), ["--efa", "k", "1.5,2"]);
        assert_eq!(extra("k", json!(["a", "b,c"])), ["--esa", "k", "a,b\\,c"]);
        let typed = |ty: &str, v: Value| extra("k", json!({"type": ty, "value": v}));
        assert_eq!(typed("string", json!("1")), ["--es", "k", "1"]);
        assert_eq!(typed("int", json!(3)), ["--ei", "k", "3"]);
        assert_eq!(typed("long", json!(3)), ["--el", "k", "3"]);
        assert_eq!(typed("float", json!(3)), ["--ef", "k", "3"]);
        assert_eq!(typed("bool", json!(false)), ["--ez", "k", "false"]);
        assert_eq!(typed("null", Value::Null), ["--esn", "k"]);
        assert_eq!(typed("uri", json!("content://x/1")), ["--eu", "k", "content://x/1"]);
        assert_eq!(typed("component", json!("a.b/.C")), ["--ecn", "k", "a.b/.C"]);
        assert_eq!(typed("int_array", json!([1, 2])), ["--eia", "k", "1,2"]);
        assert_eq!(typed("long_array", json!([1, 2])), ["--ela", "k", "1,2"]);
        assert_eq!(typed("float_array", json!([1, 2.5])), ["--efa", "k", "1,2.5"]);
        assert_eq!(typed("string_array", json!(["x", "y"])), ["--esa", "k", "x,y"]);
        assert_eq!(typed("int_list", json!([1, 2])), ["--eial", "k", "1,2"]);
        assert_eq!(typed("long_list", json!([1, 2])), ["--elal", "k", "1,2"]);
        assert_eq!(typed("float_list", json!([1.5])), ["--efal", "k", "1.5"]);
        assert_eq!(typed("string_list", json!(["a,b"])), ["--esal", "k", "a\\,b"]);
    }

    #[test]
    fn bad_extras_say_which() {
        let e = |v: Value| Intent::parse(&json!({"action": "a.B", "extras": {"k": v}})).expect_err("refused");
        assert!(e(json!({"type": "nope", "value": 1})).contains("unknown type `nope`"));
        assert!(e(json!({"value": 1})).contains("needs a string `type`"));
        assert!(e(json!({"type": "int", "value": 5000000000i64})).contains("32-bit"));
        assert!(e(json!({"type": "bool", "value": "yes"})).contains("true or false"));
        assert!(e(json!({"type": "int_array", "value": 3})).contains("needs an array"));
        assert!(e(json!({"type": "int", "value": 1, "extra": 2})).contains("`extra`"));
        assert!(e(json!([])).contains("empty array"));
        assert!(e(json!([1, "a"])).contains("mixed"));
        assert!(Intent::parse(&json!({"action": "a.B", "extras": [1]})).expect_err("shape").contains("must be an object"));
        assert!(Intent::parse(&json!({"action": "a.B", "extras": {"": 1}})).expect_err("name").contains("extra's name"));
    }

    #[test]
    fn flags_read_names_hex_and_numbers() {
        assert_eq!(parse_flag(&json!("ACTIVITY_NEW_TASK")), Ok(0x10000000));
        assert_eq!(parse_flag(&json!("FLAG_RECEIVER_FOREGROUND")), Ok(0x10000000));
        assert_eq!(parse_flag(&json!("0x20")), Ok(0x20));
        assert_eq!(parse_flag(&json!("32")), Ok(32));
        assert_eq!(parse_flag(&json!(8)), Ok(8));
        assert!(parse_flag(&json!("FLAG_NOPE")).expect_err("unknown").contains("unknown flag"));
        assert!(parse_flag(&json!(-1)).is_err());
        assert!(parse_flag(&json!(5000000000u64)).is_err());
        assert!(parse_flag(&json!(true)).is_err());
        assert_eq!(argv(json!({"action": "a.B", "flags": "ACTIVITY_NEW_TASK"}))[4..], ["-f", "268435456"]);
        assert_eq!(argv(json!({"action": "a.B", "flags": "0x80000000"}))[4..], ["-f", "-2147483648"], "past 0x7fffffff as am's signed int");
        let e = Intent::parse(&json!({"action": "a.B", "extras": {"k": "a\u{0}b"}})).expect_err("NUL");
        assert!(e.contains("NUL"), "{e}");
        let e = Intent::parse(&json!({"action": "a.B", "extras": {"k": {"type": "int_array", "value": []}}})).expect_err("empty");
        assert!(e.contains("empty array"), "{e}");
    }

    #[test]
    fn users_read_ids_current_and_all() {
        assert_eq!(User::parse(&json!("current")), Ok(User::Current));
        assert_eq!(User::parse(&json!("all")), Ok(User::All));
        assert_eq!(User::parse(&json!("11")), Ok(User::Id(11)));
        assert_eq!(User::parse(&json!(0)), Ok(User::Id(0)));
        assert!(User::parse(&json!(-1)).is_err());
        assert!(User::parse(&json!("me")).is_err());
        assert_eq!(argv(json!({"kind": "broadcast", "action": "a.B", "user": "all"}))[4..], ["--user", "all"]);
    }

    #[test]
    fn a_request_must_name_something_and_every_field_is_checked() {
        let e = |p: Value| Intent::parse(&p).expect_err("refused");
        assert!(e(json!({})).contains("names nothing"));
        assert!(e(json!({"bundle_id": "com.a"})).contains("names nothing"), "a package alone is no intent");
        assert!(e(json!({"action": "-n"})).contains("isn't an intent action"));
        assert!(e(json!({"action": "a\nb"})).contains("isn't an intent action"));
        assert!(e(json!({"data": ""})).contains("isn't intent data"));
        assert!(e(json!({"action": "a.B", "type": "html"})).contains("MIME"));
        assert!(e(json!({"component": "Main"})).contains("package/class"));
        assert!(e(json!({"component": "a.b/Main c"})).contains("package/class"));
        assert!(e(json!({"action": "a.B", "bundle_id": "a b"})).contains("package name"));
        assert!(e(json!({"action": "a.B", "wait": true, "kind": "broadcast"})).contains("goes with kind `start`"));
        assert!(e(json!({"action": "a.B", "categories": [1]})).contains("holds strings"));
        assert!(e(json!({"action": 5})).contains("must be a string"));
    }

    #[test]
    fn the_command_line_quotes_every_value_for_the_shell() {
        let i = Intent::parse(&json!({"action": "a.B", "data": "http://x/?a=1&b=2;rm -rf /", "extras": {"it's": "O'Brien $(id)"}}))
            .expect("ok");
        assert_eq!(i.command(), "am start -a 'a.B' -d 'http://x/?a=1&b=2;rm -rf /' --es 'it'\\''s' 'O'\\''Brien $(id)'");
        // A value that looks like an option is still one word.
        let i = Intent::parse(&json!({"action": "a.B", "extras": {"k": "-x"}})).expect("ok");
        assert!(i.command().ends_with("--es 'k' '-x'"), "{}", i.command());
    }

    #[test]
    fn am_start_output_reads_the_launch_report() {
        let out = "Starting: Intent { act=android.intent.action.VIEW dat=https://example.com/... }\nStatus: ok\nLaunchState: COLD\nActivity: com.example/.Main\nTotalTime: 412\nWaitTime: 420\nComplete\n";
        let o = parse_output(Kind::Start, out).expect("ok");
        assert_eq!(o.status.as_deref(), Some("ok"));
        assert_eq!(o.activity.as_deref(), Some("com.example/.Main"));
        assert_eq!((o.launch_state.as_deref(), o.total_time_ms), (Some("COLD"), Some(412)));
        let j = o.to_json(Kind::Start, "am start");
        assert_eq!((j["total_time_ms"].as_u64(), j["kind"].as_str()), (Some(412), Some("start")));
        let warn = parse_output(
            Kind::Start,
            "Starting: Intent { x }\nWarning: Activity not started, its current task has been brought to the front\n",
        )
        .expect("ok");
        assert!(warn.warning.as_deref().is_some_and(|w| w.starts_with("Activity not started")));
    }

    #[test]
    fn am_errors_are_errors_though_am_exits_zero() {
        let e = parse_output(
            Kind::Start,
            "Starting: Intent { act=x }\nError type 3\nError: Activity not started, unable to resolve Intent { act=x }\n",
        )
        .expect_err("error");
        assert!(e.starts_with("Error: Activity not started"), "{e}");
        let e = parse_output(Kind::Service, "Error: Not found; no service started.\n").expect_err("error");
        assert!(e.contains("no service started"));
        let e = parse_output(Kind::Broadcast, "java.lang.SecurityException: Permission Denial: not allowed to send broadcast x\n")
            .expect_err("error");
        assert!(e.contains("Permission Denial"));
        assert!(parse_output(Kind::Start, "Status: timeout\n").expect_err("timeout").contains("Status: timeout"));
    }

    #[test]
    fn am_broadcast_output_reads_the_result_code() {
        let o =
            parse_output(Kind::Broadcast, "Broadcasting: Intent { act=a.B flg=0x400000 }\nBroadcast completed: result=0\n").expect("ok");
        assert_eq!((o.result, o.intent.as_deref()), (Some(0), Some("Intent { act=a.B flg=0x400000 }")));
        let o = parse_output(Kind::Broadcast, "Broadcast completed: result=-1, data=\"x\"\n").expect("ok");
        assert_eq!(o.result, Some(-1));
        assert!(parse_output(Kind::Broadcast, "").expect_err("nothing").contains("no result"));
        let s = parse_output(Kind::Service, "Starting service: Intent { cmp=a.b/.S }\n").expect("ok");
        assert_eq!(s.intent.as_deref(), Some("Intent { cmp=a.b/.S }"));
    }

    #[test]
    fn the_agent_request_carries_every_field_typed_and_unquoted() {
        let i = Intent::parse(&json!({"kind": "broadcast", "action": "a.B", "bundle_id": "com.x", "categories": ["c.D"],
            "extras": {"s": "it's -x", "n": null, "l": 5000000000i64, "u": {"type": "uri", "value": "content://x/1"},
                "sl": {"type": "string_list", "value": ["a,b"]}},
            "flags": ["ACTIVITY_NEW_TASK", "0x1"], "user": "all"}))
        .expect("ok");
        let r = i.agent_request();
        assert_eq!(
            (&r["op"], &r["kind"], &r["action"], &r["package"]),
            (&json!("intent"), &json!("broadcast"), &json!("a.B"), &json!("com.x"))
        );
        assert_eq!((&r["flags"], &r["user"], &r["wait"], &r["component"]), (&json!(0x10000001), &json!(-1), &json!(false), &Value::Null));
        let extras = r["extras"].as_array().expect("extras");
        let find = |k: &str| extras.iter().find(|e| e["key"] == k).cloned().expect(k);
        assert_eq!(find("s"), json!({"key": "s", "type": "string", "value": "it's -x"}), "a value is never quoted");
        assert_eq!(find("n"), json!({"key": "n", "type": "null", "value": null}));
        assert_eq!(find("l")["type"], "long");
        assert_eq!(find("u"), json!({"key": "u", "type": "uri", "value": "content://x/1"}));
        assert_eq!(find("sl")["value"], json!(["a,b"]), "a comma stays in its element");
        let start = Intent::parse(&json!({"component": "a.b/.M"})).expect("ok").agent_request();
        assert_eq!((&start["user"], &start["kind"]), (&json!(-2), &json!("start")), "the current user, as am's default");
        let flags = Intent::parse(&json!({"action": "a", "flags": "0x80000000"})).expect("ok").agent_request();
        assert_eq!(flags["flags"], json!(i32::MIN), "Intent's flags are a Java int");
    }

    #[test]
    fn agent_replies_read_as_ams_output_does() {
        let ok =
            agent_outcome(Kind::Start, &json!({"intent": "Intent { cmp=a/.M }", "sent": "Intent { flg=0x10000000 cmp=a/.M }", "code": 0}))
                .expect("started");
        assert_eq!((ok.intent.as_deref(), ok.warning.as_deref()), (Some("Intent { cmp=a/.M }"), None));
        let top = agent_outcome(Kind::Start, &json!({"intent": "Intent { cmp=a/.M }", "code": 3})).expect("delivered");
        assert!(top.warning.as_deref().is_some_and(|w| w.starts_with("Activity not started, intent has been delivered")), "{top:?}");
        let gone =
            agent_outcome(Kind::Start, &json!({"intent": "Intent { cmp=a/.G }", "cmp": "{a/a.G}", "code": -92})).expect_err("no class");
        assert_eq!(gone, "Error: Activity class {a/a.G} does not exist.");
        let unresolved =
            agent_outcome(Kind::Start, &json!({"intent": "Intent { act=x }", "sent": "Intent { act=x flg=0x10000000 }", "code": -91}))
                .expect_err("unresolved");
        assert_eq!(unresolved, "Error: Activity not started, unable to resolve Intent { act=x flg=0x10000000 }");
        let wait = agent_outcome(
            Kind::Start,
            &json!({"intent": "Intent { cmp=a/.M }", "code": 0, "wait": {"timeout": false, "activity": "a/.Home", "total_time": 412, "launch_state": 1}}),
        )
        .expect("waited");
        assert_eq!(
            (wait.status.as_deref(), wait.activity.as_deref(), wait.launch_state.as_deref(), wait.total_time_ms),
            (Some("ok"), Some("a/.Home"), Some("COLD"), Some(412))
        );
        let unknown = agent_outcome(
            Kind::Start,
            &json!({"code": 0, "wait": {"timeout": false, "activity": null, "total_time": -1, "launch_state": 0}}),
        )
        .expect("waited");
        assert_eq!((unknown.launch_state.as_deref(), unknown.total_time_ms), (Some("UNKNOWN (0)"), None));
        let timeout = agent_outcome(Kind::Start, &json!({"code": 0, "wait": {"timeout": true}})).expect_err("timeout");
        assert!(timeout.contains("Status: timeout"));
        let b = agent_outcome(Kind::Broadcast, &json!({"intent": "Intent { act=a flg=0x400000 }", "result": -1})).expect("broadcast");
        assert_eq!((b.result, b.intent.as_deref()), (Some(-1), Some("Intent { act=a flg=0x400000 }")));
        let svc = agent_outcome(Kind::Service, &json!({"intent": "Intent { cmp=a/.S }", "component": ["a", "a.S"]})).expect("service");
        assert_eq!(svc.intent.as_deref(), Some("Intent { cmp=a/.S }"));
        assert_eq!(agent_outcome(Kind::Service, &json!({"component": null})).expect_err("none"), "Error: Not found; no service started.");
        assert_eq!(
            agent_outcome(Kind::Service, &json!({"component": ["!", "a.PERM"]})).expect_err("permission"),
            "Error: Requires permission a.PERM"
        );
        assert_eq!(agent_outcome(Kind::Service, &json!({"component": ["!!", "not allowed"]})).expect_err("refused"), "Error: not allowed");
        let same = |kind: Kind, reply: Value| agent_outcome(kind, &reply).expect("ok").to_json(kind, "x");
        assert_eq!(
            same(Kind::Broadcast, json!({"intent": "Intent { act=a.B flg=0x400000 }", "result": 0})),
            parse_output(Kind::Broadcast, "Broadcasting: Intent { act=a.B flg=0x400000 }\nBroadcast completed: result=0\n")
                .expect("am")
                .to_json(Kind::Broadcast, "x"),
            "the same outcome as am's for the same broadcast"
        );
    }
}
