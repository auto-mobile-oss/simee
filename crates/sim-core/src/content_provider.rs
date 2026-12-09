//! `content` on Android (#2476): a content provider's `query`, `insert`, `update`, `delete` and
//! `call` through the guest's `content` command. This is the request (every caller value checked
//! before it reaches the shell), the command's argument words, and the reading of its output:
//! `Row: N col=value, col=value` lines for a query and `Result: Bundle[{k=v, ...}]` for a call.
//!
//! `content` prints rows as text, so a value is a string (`NULL` is null) and a value that itself
//! contains `, name=` is ambiguous. A query that names its `projection` is read against those
//! names in order, which settles it; without one the columns are the words before `=` after a
//! `, ` outside a matched pair of brackets. The command often exits 0 on failure, so [`failure`]
//! reads its output for one.
//!
//! The native path (#2775) is simee's guest agent calling the provider's `IContentProvider`:
//! [`Request::agent_request`] is its request and [`agent_json`] reads its reply into the same
//! shape, each row whole.

use serde_json::{Map, Value, json};

use crate::settings_provider::User;

/// What a call does; the method table's choices.
pub const ACTIONS: &str = "query|insert|update|delete|call";

/// One typed value for `--bind` or `--extra`.
#[derive(Clone, Debug, PartialEq)]
pub enum Typed {
    Str(String),
    Int(i64),
    Long(i64),
    Double(f64),
    Bool(bool),
    Null,
}

impl Typed {
    /// `content`'s type letter.
    fn letter(&self) -> char {
        match self {
            Typed::Str(_) => 's',
            Typed::Int(_) => 'i',
            Typed::Long(_) => 'l',
            Typed::Double(_) => 'd',
            Typed::Bool(_) => 'b',
            Typed::Null => 'n',
        }
    }

    fn text(&self) -> String {
        match self {
            Typed::Str(s) => s.clone(),
            Typed::Int(n) | Typed::Long(n) => n.to_string(),
            Typed::Double(f) => f.to_string(),
            Typed::Bool(b) => b.to_string(),
            Typed::Null => String::new(),
        }
    }

    /// A JSON value as the type it reads as: a string, a whole number (a long past 32 bits), a
    /// fraction, a boolean or null. `{"type": "l", "value": 5}` names the type: `s`, `i`, `l`,
    /// `d`, `b` (`n` takes no value; extras take no null).
    fn parse(v: &Value, nulls: bool) -> Result<Typed, String> {
        let bad = |what: &str| format!("{what}: {v}");
        match v {
            Value::String(s) if s.contains('\0') => Err("a value can't contain a NUL".into()),
            Value::String(s) => Ok(Typed::Str(s.clone())),
            Value::Bool(b) => Ok(Typed::Bool(*b)),
            Value::Null if nulls => Ok(Typed::Null),
            Value::Null => Err("an extra can't be null".into()),
            Value::Number(n) => match n.as_i64() {
                Some(i) if i32::try_from(i).is_ok() => Ok(Typed::Int(i)),
                Some(i) => Ok(Typed::Long(i)),
                None => n.as_f64().map(Typed::Double).ok_or_else(|| bad("a number out of range")),
            },
            Value::Object(o) => {
                let ty = o.get("type").and_then(Value::as_str).ok_or_else(|| bad("a typed value needs a string `type`"))?;
                let value = o.get("value").unwrap_or(&Value::Null);
                match (ty, value) {
                    ("s", Value::String(_)) | ("b", Value::Bool(_)) => Typed::parse(value, false),
                    ("n", _) if nulls => Ok(Typed::Null),
                    ("i" | "l", Value::Number(n)) => match n.as_i64() {
                        Some(i) if ty == "i" && i32::try_from(i).is_ok() => Ok(Typed::Int(i)),
                        Some(i) if ty == "l" => Ok(Typed::Long(i)),
                        _ => Err(bad(&format!("not a whole number that fits type {ty}"))),
                    },
                    ("d", Value::Number(n)) => n.as_f64().map(Typed::Double).ok_or_else(|| bad("a number out of range")),
                    _ => Err(bad("a typed value is {type: s|i|l|d|b, value} (n for a null bind)")),
                }
            }
            Value::Array(_) => Err(bad("a value is a string, number, boolean or null, not a list")),
        }
    }
}

/// A column or key name: nothing that breaks `name:type:value` or a projection's `a:b`.
fn check_name(name: &str, what: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 128 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b'$')) {
        return Err(format!("{what} {name:?} must be letters, digits, `_`, `.`, `-` or `$` (at most 128)"));
    }
    Ok(())
}

fn typed_map(p: Option<&Value>, what: &str, nulls: bool) -> Result<Vec<(String, Typed)>, String> {
    match p {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Object(o)) => o
            .iter()
            .map(|(k, v)| {
                check_name(k, what)?;
                Ok((k.clone(), Typed::parse(v, nulls).map_err(|e| format!("{what} {k}: {e}"))?))
            })
            .collect(),
        Some(other) => Err(format!("{what}s must be an object of name to value, not {other}")),
    }
}

/// What `content` is asked to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Query { projection: Vec<String>, selection: Option<String>, sort: Option<String> },
    Insert { values: Vec<(String, Typed)> },
    Update { values: Vec<(String, Typed)>, selection: Option<String> },
    Delete { selection: Option<String> },
    Call { method: String, arg: Option<String>, extras: Vec<(String, Typed)> },
}

/// One call, its parameters checked.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub uri: String,
    pub user: Option<User>,
    pub action: Action,
}

fn text(p: &Value, key: &str) -> Result<Option<String>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.contains('\0') => Err(format!("{key} can't contain a NUL")),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(format!("{key} must be a string, not {other}")),
    }
}

impl Request {
    /// Checks a call's parameters: `action` and a `content://` `uri` always; `projection` (a list
    /// of column names), `where` and `sort` for query; `values` (name to string, number, boolean
    /// or null) for insert, and for update with an optional `where`; `where` for delete; `method`,
    /// `arg` and `extras` for call; `user` for any.
    pub fn parse(p: &Value) -> Result<Request, String> {
        let action = p.get("action").and_then(Value::as_str).ok_or_else(|| format!("content: missing `action` ({ACTIONS})"))?;
        let uri = text(p, "uri")?.ok_or("content: missing `uri` (content://authority[/path])")?;
        let rest = uri.strip_prefix("content://").unwrap_or("");
        if rest.is_empty() || rest.starts_with('/') || uri.bytes().any(|b| b.is_ascii_control() || b == b' ') {
            return Err(format!("uri must be content://authority[/path] with no spaces, not {uri:?}"));
        }
        let user = p.get("user").filter(|v| !v.is_null()).map(User::parse).transpose()?;
        let (selection, sort) = (text(p, "where")?, text(p, "sort")?);
        let only = |keys: &[&str]| -> Result<(), String> {
            let stray: Vec<&str> = keys.iter().copied().filter(|k| p.get(*k).is_some_and(|v| !v.is_null())).collect();
            if stray.is_empty() { Ok(()) } else { Err(format!("{} don't apply to content {action}", stray.join(", "))) }
        };
        let action = match action {
            "query" => {
                only(&["values", "method", "arg", "extras"])?;
                let projection = match p.get("projection") {
                    None | Some(Value::Null) => Vec::new(),
                    Some(Value::Array(a)) => a
                        .iter()
                        .map(|c| c.as_str().ok_or_else(|| format!("a projection column must be a string, not {c}")))
                        .map(|c| c.and_then(|c| check_name(c, "projection column").map(|()| c.to_owned())))
                        .collect::<Result<_, _>>()?,
                    Some(other) => return Err(format!("projection must be a list of column names, not {other}")),
                };
                Action::Query { projection, selection, sort }
            }
            "insert" | "update" => {
                only(&["projection", "sort", "method", "arg", "extras"])?;
                let values = typed_map(p.get("values"), "value", true)?;
                if values.is_empty() {
                    return Err(format!("content {action}: missing `values` (a column name to value object)"));
                }
                if action == "insert" {
                    only(&["where"])?;
                    Action::Insert { values }
                } else {
                    Action::Update { values, selection }
                }
            }
            "delete" => {
                only(&["projection", "sort", "values", "method", "arg", "extras"])?;
                Action::Delete { selection }
            }
            "call" => {
                only(&["projection", "where", "sort", "values"])?;
                let method = text(p, "method")?.ok_or("content call: missing `method`")?;
                if method.is_empty() {
                    return Err("method can't be empty".into());
                }
                Action::Call { method, arg: text(p, "arg")?, extras: typed_map(p.get("extras"), "extra", false)? }
            }
            other => return Err(format!("unknown content action {other:?} ({ACTIONS})")),
        };
        Ok(Request { uri, user, action })
    }

    /// The command's words, each to be one shell word (quote them for a shell line).
    pub fn argv(&self) -> Vec<String> {
        let mut v = vec!["content".to_owned()];
        let flag = |v: &mut Vec<String>, f: &str, value: String| v.extend([f.to_owned(), value]);
        let typed = |v: &mut Vec<String>, f: &str, items: &[(String, Typed)]| {
            for (k, t) in items {
                v.extend([f.to_owned(), format!("{k}:{}:{}", t.letter(), t.text())]);
            }
        };
        v.push(self.action_name().to_owned());
        flag(&mut v, "--uri", self.uri.clone());
        if let Some(user) = &self.user {
            flag(&mut v, "--user", user.arg());
        }
        match &self.action {
            Action::Query { projection, selection, sort } => {
                if !projection.is_empty() {
                    flag(&mut v, "--projection", projection.join(":"));
                }
                if let Some(w) = selection {
                    flag(&mut v, "--where", w.clone());
                }
                if let Some(s) = sort {
                    flag(&mut v, "--sort", s.clone());
                }
            }
            Action::Insert { values } => typed(&mut v, "--bind", values),
            Action::Update { values, selection } => {
                typed(&mut v, "--bind", values);
                if let Some(w) = selection {
                    flag(&mut v, "--where", w.clone());
                }
            }
            Action::Delete { selection } => {
                if let Some(w) = selection {
                    flag(&mut v, "--where", w.clone());
                }
            }
            Action::Call { method, arg, extras } => {
                flag(&mut v, "--method", method.clone());
                if let Some(a) = arg {
                    flag(&mut v, "--arg", a.clone());
                }
                typed(&mut v, "--extra", extras);
            }
        }
        v
    }

    /// The columns a query asked for, by name; empty when it left them to the provider.
    pub fn columns(&self) -> &[String] {
        match &self.action {
            Action::Query { projection, .. } => projection,
            _ => &[],
        }
    }
}

/// Why a call failed, from what `content` printed (it exits 0 on most failures): a provider that
/// threw, a refused permission, an unknown URI or the usage text. A query's rows and a call's
/// `Result:` line are never a failure, whatever they contain.
pub fn failure(action: &str, out: &str) -> Option<String> {
    let lines: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let Some(&first) = lines.first() else {
        return matches!(action, "query" | "call").then(|| "the command printed nothing".to_owned());
    };
    let data = match action {
        "query" => first.starts_with("Row: ") || first == "No result found.",
        "call" => first.starts_with("Result: "),
        _ => false,
    };
    if data {
        return None;
    }
    let marked = lines.iter().any(|l| {
        l.starts_with("Error")
            || l.starts_with("usage:")
            || l.starts_with("Exception")
            || l.starts_with("Permission Denial")
            || l.starts_with("Unknown")
            || l.starts_with("java.lang.")
            || l.starts_with("android.")
            || l.contains("Exception:")
    });
    // `insert`, `update` and `delete` print nothing on success; a query or call that printed
    // neither rows nor a result didn't run.
    (marked || matches!(action, "query" | "call")).then(|| first.to_owned())
}

/// A word that starts a column or key: `name=` at the front of `s`.
fn name_len(s: &str) -> Option<usize> {
    let end = s.find('=')?;
    let name = &s[..end];
    let ok = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'$' | b'-'));
    ok.then_some(end)
}

/// Which bytes of `text` lie between a bracket and the one that closes it (`{`, `[` or `(` and any
/// of `}`, `]`, `)`). A bracket with no partner encloses nothing (#2775): a value such as `a [draft`
/// or `b)` must not hide the columns after it.
fn enclosed(text: &[u8]) -> Vec<bool> {
    let mut depth = vec![0i32; text.len() + 1];
    let mut open: Vec<usize> = Vec::new();
    for (i, b) in text.iter().enumerate() {
        match b {
            b'{' | b'[' | b'(' => open.push(i),
            b'}' | b']' | b')' => {
                if let Some(o) = open.pop() {
                    depth[o] += 1;
                    depth[i] -= 1;
                }
            }
            _ => {}
        }
    }
    let mut level = 0;
    depth[..text.len()]
        .iter()
        .map(|d| {
            level += d;
            level > 0
        })
        .collect()
}

/// Splits `text` (`a=1, b=x, c=`) into its entries. With `names`, they are those words in order;
/// without, an entry starts after each `, ` that is followed by `word=` outside a matched bracket pair.
fn split_entries(text: &str, names: &[String]) -> Vec<(String, String)> {
    let mut starts: Vec<usize> = Vec::new();
    if !names.is_empty() {
        let mut at = 0;
        for (i, name) in names.iter().enumerate() {
            let want = format!("{name}=");
            if !text[at..].starts_with(&want) {
                return Vec::new();
            }
            starts.push(at);
            let next = names.get(i + 1).map(|n| format!(", {n}="));
            at = match next.and_then(|n| text[at + want.len()..].find(&n).map(|p| at + want.len() + p + 2)) {
                Some(p) => p,
                None => break,
            };
        }
        if starts.len() != names.len() {
            return Vec::new();
        }
    } else {
        if name_len(text).is_none() {
            return Vec::new();
        }
        starts.push(0);
        let bytes = text.as_bytes();
        let inside = enclosed(bytes);
        for i in 0..bytes.len() {
            if bytes[i] == b',' && !inside[i] && bytes.get(i + 1) == Some(&b' ') && name_len(&text[i + 2..]).is_some() {
                starts.push(i + 2);
            }
        }
    }
    let mut out = Vec::new();
    for (i, &s) in starts.iter().enumerate() {
        let end = starts.get(i + 1).map_or(text.len(), |&n| n - 2);
        let entry = &text[s..end];
        if let Some(eq) = name_len(entry) {
            out.push((entry[..eq].to_owned(), entry[eq + 1..].to_owned()));
        }
    }
    out
}

/// `content`'s value text as JSON: `NULL` is null, anything else a string.
fn value(v: String) -> Value {
    if v == "NULL" { Value::Null } else { Value::String(v) }
}

/// A query's rows, each an object of column to string (or null), in the order printed. A line that
/// doesn't start with `Row: N ` continues the previous row's last value (a value with a newline).
pub fn parse_rows(out: &str, columns: &[String]) -> Vec<Value> {
    let mut texts: Vec<String> = Vec::new();
    for line in out.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        match line.strip_prefix("Row: ").and_then(|r| r.split_once(' ').filter(|(n, _)| n.bytes().all(|b| b.is_ascii_digit()))) {
            Some((_, rest)) => texts.push(rest.to_owned()),
            None => match texts.last_mut() {
                Some(last) if line != "No result found." => {
                    last.push('\n');
                    last.push_str(line);
                }
                _ => {}
            },
        }
    }
    texts
        .iter()
        .map(|t| {
            let mut row = Map::new();
            for (k, v) in split_entries(t, columns) {
                row.insert(k, value(v));
            }
            Value::Object(row)
        })
        .collect()
}

/// A query's result: `{columns, count, rows}`.
pub fn query_json(out: &str, columns: &[String]) -> Value {
    let rows = parse_rows(out, columns);
    let named: Vec<String> = if columns.is_empty() {
        rows.first().and_then(Value::as_object).map(|o| o.keys().cloned().collect()).unwrap_or_default()
    } else {
        columns.to_vec()
    };
    json!({"columns": named, "count": rows.len(), "rows": rows})
}

/// A call's reply: the text after `Result: `, and for a printed Bundle (`Bundle[{k=v, ...}]`) its
/// top-level entries as strings. `Result: null` is a null reply.
pub fn call_json(out: &str) -> Value {
    // The bundle may print on several lines; take everything after the first `Result: `.
    let full = out.split_once("Result: ").map_or("", |(_, r)| r.trim_end());
    if full == "null" {
        return json!({"result": null, "bundle": null});
    }
    let bundle = full
        .strip_prefix("Bundle[{")
        .and_then(|b| b.strip_suffix("}]"))
        .map(|inner| split_entries(inner, &[]).into_iter().map(|(k, v)| (k, value(v))).collect::<Map<_, _>>());
    json!({"result": full, "bundle": bundle})
}

// ---- The native path (#2775) -------------------------------------------------------------------

impl Typed {
    /// The agent's `{type, value}` for this value: the same letters `content` takes.
    fn agent(&self) -> Value {
        let value = match self {
            Typed::Str(s) => json!(s),
            Typed::Int(n) | Typed::Long(n) => json!(n),
            Typed::Double(f) => json!(f),
            Typed::Bool(b) => json!(b),
            Typed::Null => Value::Null,
        };
        json!({"type": self.letter().to_string(), "value": value})
    }
}

fn agent_typed(items: &[(String, Typed)]) -> Vec<Value> {
    items
        .iter()
        .map(|(k, t)| {
            let mut v = t.agent();
            v["key"] = json!(k);
            v
        })
        .collect()
}

impl Request {
    /// The action's word: `query`, `insert`, `update`, `delete` or `call`.
    pub fn action_name(&self) -> &'static str {
        match &self.action {
            Action::Query { .. } => "query",
            Action::Insert { .. } => "insert",
            Action::Update { .. } => "update",
            Action::Delete { .. } => "delete",
            Action::Call { .. } => "call",
        }
    }

    /// The settings agent's request for the native path (`{"op": "content", ..}`, without its
    /// version): the same fields `content` takes, typed. `user` is the id, `-2` for the current
    /// user, and the system user (0) when none was given, as `content` defaults.
    pub fn agent_request(&self) -> Value {
        let mut o = json!({
            "op": "content",
            "action": self.action_name(),
            "uri": self.uri,
            "user": crate::settings_provider::agent_user(self.user.as_ref()),
        });
        match &self.action {
            Action::Query { projection, selection, sort } => {
                o["projection"] = if projection.is_empty() { Value::Null } else { json!(projection) };
                o["where"] = json!(selection);
                o["sort"] = json!(sort);
            }
            Action::Insert { values } => o["values"] = json!(agent_typed(values)),
            Action::Update { values, selection } => {
                o["values"] = json!(agent_typed(values));
                o["where"] = json!(selection);
            }
            Action::Delete { selection } => o["where"] = json!(selection),
            Action::Call { method, arg, extras } => {
                o["method"] = json!(method);
                o["arg"] = json!(arg);
                o["extras"] = json!(agent_typed(extras));
            }
        }
        o
    }

    /// What the native path reports as its `command`: the provider call it made, in place of the
    /// `content` command line.
    pub fn agent_call(&self) -> String {
        format!("IContentProvider.{}({})", self.action_name(), self.uri)
    }
}

/// The agent's reply to a [`Request::agent_request`] as the stock path answers: a query's
/// `{columns, count, rows}` (every value a string or null, as `content` prints it, but each row
/// whole however its values read), a call's `{result, bundle}` read from the Bundle's own text
/// exactly as `content` prints it, and a write's `{output}` (`content` prints nothing for one).
pub fn agent_json(req: &Request, reply: &Value) -> Result<Value, String> {
    let bad = |what: &str| format!("the agent's {} reply {what}", req.action_name());
    match &req.action {
        Action::Query { projection, .. } => {
            let names: Vec<&str> = reply
                .get("columns")
                .and_then(Value::as_array)
                .ok_or_else(|| bad("has no `columns`"))?
                .iter()
                .map(|c| c.as_str().ok_or_else(|| bad("names a column that isn't a string")))
                .collect::<Result<_, _>>()?;
            let rows = reply
                .get("rows")
                .and_then(Value::as_array)
                .ok_or_else(|| bad("has no `rows`"))?
                .iter()
                .map(|row| {
                    let cells =
                        row.as_array().filter(|c| c.len() == names.len()).ok_or_else(|| bad("has a row that isn't one cell per column"))?;
                    let mut out = Map::new();
                    for (name, cell) in names.iter().zip(cells) {
                        if !(cell.is_string() || cell.is_null()) {
                            return Err(bad("has a cell that isn't a string or null"));
                        }
                        out.insert((*name).to_owned(), cell.clone());
                    }
                    Ok(Value::Object(out))
                })
                .collect::<Result<Vec<_>, _>>()?;
            // The stock path's columns: the projection asked for, else the first row's.
            let columns: Vec<String> = if projection.is_empty() {
                rows.first().and_then(Value::as_object).map(|o| o.keys().cloned().collect()).unwrap_or_default()
            } else {
                projection.clone()
            };
            Ok(json!({"columns": columns, "count": rows.len(), "rows": rows}))
        }
        Action::Call { .. } => match reply.get("result") {
            Some(Value::Null) => Ok(json!({"result": null, "bundle": null})),
            Some(Value::String(text)) => Ok(call_json(&format!("Result: {text}"))),
            _ => Err(bad("has no string or null `result`")),
        },
        _ => Ok(json!({"output": ""})),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(p: Value) -> Result<Request, String> {
        Request::parse(&p)
    }

    #[test]
    fn a_query_becomes_content_query_words() {
        let r = req(json!({"action": "query", "uri": "content://settings/system", "projection": ["name", "value"], "where": "name='a b'", "sort": "name ASC", "user": "current"}))
            .expect("parses");
        assert_eq!(
            r.argv(),
            [
                "content",
                "query",
                "--uri",
                "content://settings/system",
                "--user",
                "current",
                "--projection",
                "name:value",
                "--where",
                "name='a b'",
                "--sort",
                "name ASC"
            ]
        );
        assert_eq!(r.columns(), ["name", "value"]);
    }

    #[test]
    fn insert_and_update_type_their_values() {
        let r = req(json!({"action": "insert", "uri": "content://x/y", "values": {"a": "s", "b": 3, "c": 5000000000i64, "d": 1.5, "e": true, "f": null, "g": {"type": "l", "value": 7}}}))
            .expect("parses");
        let argv = r.argv().join(" ");
        for bind in ["a:s:s", "b:i:3", "c:l:5000000000", "d:d:1.5", "e:b:true", "f:n:", "g:l:7"] {
            assert!(argv.contains(&format!("--bind {bind}")), "{bind} in {argv}");
        }
        let u = req(json!({"action": "update", "uri": "content://x/y", "values": {"a": 1}, "where": "_id=2"})).expect("parses");
        assert_eq!(u.argv()[1..], ["update", "--uri", "content://x/y", "--bind", "a:i:1", "--where", "_id=2"]);
    }

    #[test]
    fn a_call_carries_its_arg_and_extras() {
        let r = req(
            json!({"action": "call", "uri": "content://p", "method": "getX", "arg": "k", "extras": {"databasePath": "/data/a.db", "n": 2}}),
        )
        .expect("parses");
        assert_eq!(
            r.argv()[1..],
            ["call", "--uri", "content://p", "--method", "getX", "--arg", "k", "--extra", "databasePath:s:/data/a.db", "--extra", "n:i:2"]
        );
    }

    #[test]
    fn parameters_are_checked_before_the_shell() {
        let bad = |p: Value| req(p).expect_err("refused");
        assert!(bad(json!({"uri": "content://x"})).contains("action"));
        assert!(bad(json!({"action": "query"})).contains("uri"));
        assert!(bad(json!({"action": "query", "uri": "file:///x"})).contains("content://"));
        assert!(bad(json!({"action": "query", "uri": "content://"})).contains("content://"));
        assert!(bad(json!({"action": "query", "uri": "content://a b"})).contains("spaces"));
        assert!(bad(json!({"action": "drop", "uri": "content://x"})).contains("unknown content action"));
        assert!(bad(json!({"action": "insert", "uri": "content://x"})).contains("values"));
        assert!(bad(json!({"action": "insert", "uri": "content://x", "values": {"a:b": 1}})).contains("must be letters"));
        assert!(bad(json!({"action": "insert", "uri": "content://x", "values": {"a": [1]}})).contains("not a list"));
        assert!(bad(json!({"action": "insert", "uri": "content://x", "values": {"a": 1}, "where": "1"})).contains("where"));
        assert!(bad(json!({"action": "query", "uri": "content://x", "values": {"a": 1}})).contains("values"));
        assert!(bad(json!({"action": "query", "uri": "content://x", "projection": ["a:b"]})).contains("projection column"));
        assert!(bad(json!({"action": "query", "uri": "content://x", "user": "me"})).contains("user"));
        assert!(bad(json!({"action": "call", "uri": "content://x"})).contains("method"));
        assert!(bad(json!({"action": "call", "uri": "content://x", "method": "m", "extras": {"a": null}})).contains("null"));
        assert!(bad(json!({"action": "delete", "uri": "content://x", "values": {"a": 1}})).contains("values"));
    }

    #[test]
    fn a_hostile_value_stays_one_word() {
        // Quoting is the caller's; here every value is one argv word however it looks.
        let r = req(json!({"action": "delete", "uri": "content://x/y", "where": "a'; reboot; '"})).expect("parses");
        assert_eq!(r.argv().len(), 6);
        assert_eq!(r.argv()[5], "a'; reboot; '");
    }

    #[test]
    fn rows_split_by_the_projection_when_given() {
        let out = "Row: 0 name=a, b, value=x=1, y\nRow: 1 name=c, value=NULL\n";
        let cols = ["name".to_owned(), "value".to_owned()];
        let rows = parse_rows(out, &cols);
        assert_eq!(rows, [json!({"name": "a, b", "value": "x=1, y"}), json!({"name": "c", "value": null})]);
    }

    #[test]
    fn rows_without_a_projection_split_at_the_next_word_and_equals() {
        let out = "Row: 0 _id=1, name=foo, value=bar baz\nRow: 1 _id=2, name=, value=NULL\n";
        let rows = parse_rows(out, &[]);
        assert_eq!(rows[0], json!({"_id": "1", "name": "foo", "value": "bar baz"}));
        assert_eq!(rows[1], json!({"_id": "2", "name": "", "value": null}));
        assert_eq!(query_json(out, &[])["columns"], json!(["_id", "name", "value"]));
    }

    #[test]
    fn a_value_with_an_unmatched_bracket_does_not_swallow_the_next_columns() {
        // #2775: an opening bracket with no close kept every later `, name=` inside it.
        let rows = parse_rows("Row: 0 _id=1, title=a [draft, value=x, note=(y\nRow: 1 _id=2, title=b), value=z\n", &[]);
        assert_eq!(rows[0], json!({"_id": "1", "title": "a [draft", "value": "x", "note": "(y"}));
        assert_eq!(rows[1], json!({"_id": "2", "title": "b)", "value": "z"}));
        // A matched pair still keeps what's inside it whole, beside an unmatched one.
        let rows = parse_rows("Row: 0 a={x=1, y=2}, b=[open, c=3\n", &[]);
        assert_eq!(rows[0], json!({"a": "{x=1, y=2}", "b": "[open", "c": "3"}));
        let call = call_json("Result: Bundle[{a=[1, b=2}]\n");
        assert_eq!(call["bundle"], json!({"a": "[1", "b": "2"}));
    }

    #[test]
    fn a_value_with_a_newline_continues_its_row() {
        let rows = parse_rows("Row: 0 _id=1, note=line one\nline two\nRow: 1 _id=2, note=x\n", &[]);
        assert_eq!(rows[0]["note"], "line one\nline two");
        assert_eq!(rows[1]["note"], "x");
    }

    #[test]
    fn no_rows_is_an_empty_result() {
        assert_eq!(parse_rows("No result found.\n", &[]), Vec::<Value>::new());
        let q = query_json("No result found.\n", &["a".to_owned()]);
        assert_eq!(q, json!({"columns": ["a"], "count": 0, "rows": []}));
        assert_eq!(failure("query", "No result found.\n"), None);
    }

    #[test]
    fn a_projection_the_rows_dont_match_gives_no_columns_rather_than_wrong_ones() {
        assert_eq!(parse_rows("Row: 0 other=1\n", &["name".to_owned()]), [json!({})]);
    }

    #[test]
    fn a_call_reply_is_read_as_its_bundle() {
        let out = "Result: Bundle[{success=true, result={\"databases\":[{\"a\":1,\"b\":\"x, y=2\"}]}, error=NULL}]\n";
        let r = call_json(out);
        assert_eq!(r["bundle"]["success"], "true");
        assert_eq!(r["bundle"]["result"], "{\"databases\":[{\"a\":1,\"b\":\"x, y=2\"}]}");
        assert_eq!(r["bundle"]["error"], Value::Null);
        assert!(r["result"].as_str().expect("text").starts_with("Bundle[{success=true"));
        assert_eq!(call_json("Result: null\n"), json!({"result": null, "bundle": null}));
        assert_eq!(call_json("Result: Bundle[{}]\n")["bundle"], json!({}));
        assert_eq!(call_json("Result: plain\n"), json!({"result": "plain", "bundle": null}));
    }

    #[test]
    fn failures_that_exit_zero_are_read_from_the_output() {
        let denied = "java.lang.SecurityException: Permission Denial: reading X uri content://x from pid=1\n\tat a.b(C.java:1)\n";
        assert!(failure("query", denied).expect("fails").starts_with("java.lang.SecurityException"));
        assert!(failure("call", "Error while accessing provider:com.x\njava.lang.IllegalArgumentException: Unknown URL\n").is_some());
        assert!(failure("insert", "Error: unknown option --bogus\n").is_some());
        assert!(failure("query", "usage: adb shell content query --uri <URI>\n").is_some());
        assert!(failure("query", "something odd").is_some(), "a query that printed no rows didn't run");
        assert!(failure("call", "").is_some(), "a call that printed nothing didn't run");
        assert_eq!(failure("insert", ""), None);
        assert_eq!(failure("delete", "Deleted 1 rows\n"), None);
        assert_eq!(failure("query", "Row: 0 name=Exception: not an error\n"), None, "data is data");
        assert_eq!(failure("call", "Result: Bundle[{error=java.lang.X: y}]\n"), None);
    }

    #[test]
    fn the_agent_request_carries_each_field_typed() {
        let q = req(
            json!({"action": "query", "uri": "content://settings/system", "projection": ["name"], "where": "name='a'", "user": "current"}),
        )
        .expect("parses")
        .agent_request();
        assert_eq!(
            q,
            json!({"op": "content", "action": "query", "uri": "content://settings/system", "user": -2,
                   "projection": ["name"], "where": "name='a'", "sort": null})
        );
        let i = req(json!({"action": "insert", "uri": "content://x/y", "values": {"a": "s", "b": 5000000000i64, "c": null, "d": {"type": "d", "value": 1}}}))
            .expect("parses")
            .agent_request();
        assert_eq!(i["user"], 0, "the system user when none is given, as `content` defaults");
        assert_eq!(
            i["values"],
            json!([{"key": "a", "type": "s", "value": "s"}, {"key": "b", "type": "l", "value": 5000000000i64},
                   {"key": "c", "type": "n", "value": null}, {"key": "d", "type": "d", "value": 1.0}])
        );
        let c = req(json!({"action": "call", "uri": "content://p", "method": "m", "extras": {"k": true}, "user": 10})).expect("parses");
        assert_eq!(c.agent_request()["extras"], json!([{"key": "k", "type": "b", "value": true}]));
        assert_eq!((c.agent_request()["user"].as_i64(), c.agent_request()["arg"].is_null()), (Some(10), true));
        assert_eq!(c.agent_call(), "IContentProvider.call(content://p)");
    }

    #[test]
    fn the_agents_rows_read_as_the_stock_paths() {
        let r = req(json!({"action": "query", "uri": "content://x/y", "projection": ["name", "value"]})).expect("parses");
        let reply = json!({"ok": true, "columns": ["name", "value"], "rows": [["a, value=b", "x\ny"], ["c", null]]});
        let out = agent_json(&r, &reply).expect("reads");
        assert_eq!(out["count"], 2);
        assert_eq!(out["columns"], json!(["name", "value"]));
        assert_eq!(out["rows"][0], json!({"name": "a, value=b", "value": "x\ny"}), "a row stays whole");
        assert_eq!(out["rows"][1], json!({"name": "c", "value": null}));
        // Without a projection the columns are the first row's, as stock reads them.
        let all = req(json!({"action": "query", "uri": "content://x/y"})).expect("parses");
        let out = agent_json(&all, &json!({"columns": ["_id", "b"], "rows": [["1", "2"]]})).expect("reads");
        assert_eq!(out["columns"], json!(["_id", "b"]));
        assert_eq!(
            agent_json(&all, &json!({"columns": ["a"], "rows": []})).expect("reads"),
            json!({"columns": [], "count": 0, "rows": []})
        );
        assert!(agent_json(&all, &json!({"columns": ["a"], "rows": [["1", "2"]]})).expect_err("ragged").contains("one cell per column"));
        assert!(agent_json(&all, &json!({"rows": []})).expect_err("no columns").contains("columns"));
        assert!(agent_json(&all, &json!({"columns": ["a"], "rows": [[1]]})).expect_err("a number").contains("string or null"));
    }

    #[test]
    fn the_agents_call_and_writes_read_as_the_stock_paths() {
        let c = req(json!({"action": "call", "uri": "content://p", "method": "m"})).expect("parses");
        let text = "Bundle[{success=true, result=[1]}]";
        assert_eq!(agent_json(&c, &json!({"result": text})).expect("reads"), call_json(&format!("Result: {text}\n")));
        assert_eq!(agent_json(&c, &json!({"result": null})).expect("reads"), json!({"result": null, "bundle": null}));
        assert!(agent_json(&c, &json!({})).is_err());
        let d = req(json!({"action": "delete", "uri": "content://x/y"})).expect("parses");
        assert_eq!(agent_json(&d, &json!({"ok": true})).expect("reads"), json!({"output": ""}));
    }
}
