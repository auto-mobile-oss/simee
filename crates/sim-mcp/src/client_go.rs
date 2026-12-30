//! The generated half of the Go client (#4126): a method of `Client` and a parameter struct per API
//! method (`clients/go/methods.go`), the result types (`clients/go/results.go`), the types of their
//! closed sets of strings (`clients/go/enums.go`) and the method table's hashes (`clients/go/table.go`).
//! The text is as `gofmt` leaves it, which CI checks.
use std::fmt::Write as _;

use serde_json::{Value, json};
use sim_api::{METHODS, deprecation, input_schema, method_hashes, platforms};
use sim_core::error_detail;

use crate::client_types::{Absent, Field, Record, Ty, Types, pascal};

/// One struct field: the line above it, its name, type and tag.
struct Line {
    comment: String,
    name: String,
    ty: String,
    tag: String,
}

/// The words a Go name writes in capitals throughout, as Go's own packages and the client's hand-written
/// half do (`Session.ID`, `Options.ReleaseURL`, `Options.AVDDir`).
const INITIALISMS: &[&str] = &[
    "ABI", "ADB", "ANR", "API", "ART", "AVD", "CPU", "DNS", "DPI", "FPS", "GPS", "GPU", "HTML", "HTTP", "HTTPS", "ID", "IOS", "IP", "JSON",
    "MCP", "OS", "PID", "PNG", "SDK", "TCP", "TLS", "UDID", "UDP", "UI", "UID", "URI", "URL", "UUID", "VM", "XML",
];

/// `DeviceIds` as Go writes it: `DeviceIDs`.
fn initialisms(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while !rest.is_empty() {
        let end = rest.char_indices().skip(1).find(|(_, c)| c.is_ascii_uppercase()).map_or(rest.len(), |(i, _)| i);
        let word = &rest[..end];
        let upper = word.to_ascii_uppercase();
        let plural = upper.strip_suffix('S').filter(|one| INITIALISMS.contains(one));
        match plural {
            _ if INITIALISMS.contains(&upper.as_str()) => out.push_str(&upper),
            Some(one) => {
                out.push_str(one);
                out.push('s');
            }
            None => out.push_str(word),
        }
        rest = &rest[end..];
    }
    out
}

/// An exported Go name: `1s` is `X1s`, `device_id` is `DeviceID`.
fn go_name(wire: &str) -> String {
    let name = initialisms(&pascal(wire));
    if name.starts_with(|c: char| c.is_ascii_digit()) { format!("X{name}") } else { name }
}

/// `ty` as one that can be nil.
fn nilable(ty: &str) -> String {
    let nil = ["*", "[]", "map[", "any", "json.RawMessage"];
    if nil.iter().any(|t| ty.starts_with(t)) { ty.to_owned() } else { format!("*{ty}") }
}

fn go_type(ty: &Ty) -> String {
    match ty {
        Ty::Any | Ty::Null => "any".into(),
        Ty::Bool => "bool".into(),
        Ty::Integer => "int64".into(),
        Ty::Number => "float64".into(),
        Ty::Text => "string".into(),
        Ty::Choice(choice) => initialisms(&choice.name),
        Ty::Object => "map[string]any".into(),
        Ty::List(item) => format!("[]{}", go_type(item)),
        Ty::Map(value) => format!("map[string]{}", go_type(value)),
        Ty::Record(name) => initialisms(name),
        Ty::Union(types) => {
            let mut some: Vec<String> = types.iter().filter(|t| **t != Ty::Null).map(go_type).collect();
            let null = some.len() < types.len();
            // A set of strings, or any other string: a string.
            if some.iter().any(|t| t == "string") {
                some = types.iter().filter(|t| !matches!(t, Ty::Null | Ty::Choice(_))).map(go_type).collect();
            }
            some.dedup();
            match some.as_slice() {
                [one] if null => nilable(one),
                [one] => one.clone(),
                // Go has no unions: the caller decodes it.
                _ => "json.RawMessage".into(),
            }
        }
    }
}

/// The comment above a field: the strings it may hold where its type doesn't say, and what null and absent mean.
fn field_comment(f: &Field, ty: &str) -> String {
    fn strings(ty: &Ty) -> Vec<String> {
        match ty {
            Ty::Choice(choice) => choice.values.iter().map(|v| format!("{v:?}")).collect(),
            Ty::Union(types) => types.iter().flat_map(strings).collect(),
            _ => Vec::new(),
        }
    }
    let known = if ty == "json.RawMessage" { strings(&f.ty) } else { Vec::new() };
    let known = if known.is_empty() { String::new() } else { format!("A string is one of {}.", known.join(", ")) };
    let absent = match f.absent {
        Absent::No => "",
        Absent::SameAsNull => "Nil is null or absent: both mean no value.",
        Absent::Differs(says) => says,
    };
    [known.as_str(), absent].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

/// A value's word in a constant's name: `brought up` is `BroughtUp`.
fn go_value_name(value: &str) -> String {
    match value {
        "<" => "Below".into(),
        "<=" => "AtMost".into(),
        ">" => "Above".into(),
        ">=" => "AtLeast".into(),
        _ => initialisms(&pascal(value)),
    }
}

/// `enums.go`: a string type with its constants for each closed set of strings a result may hold.
pub(crate) fn go_enums(types: &Types) -> String {
    let mut out = String::from(
        "// Code generated by `cargo xtask docs` from the method table's output schemas. DO NOT EDIT.\n\n\
         package simee\n\n\
         // A type below is a string the server picks from a closed set. A newer server may have added one: it\n\
         // decodes all the same, the value is the string it sent, and IsKnown is false.\n",
    );
    // A constant and a type share Go's one namespace.
    let mut taken: std::collections::BTreeMap<String, String> =
        types.records.keys().chain(types.choices.keys()).map(|n| (initialisms(n), format!("the type `{n}`"))).collect();
    for (name, values) in &types.choices {
        let ty = initialisms(name);
        let consts: Vec<String> = values.iter().map(|v| format!("{ty}{}", go_value_name(v))).collect();
        for (constant, value) in consts.iter().zip(values) {
            assert_ne!(*constant, ty, "{value:?} of `{name}` has no letter: give it a word in go_value_name");
            let before = taken.insert(constant.clone(), format!("{value:?} of `{name}`"));
            assert!(before.is_none(), "`{constant}` is {} and {value:?} of `{name}`: rename one", before.unwrap_or_default());
        }
        let widest = consts.iter().map(String::len).max().unwrap_or(0);
        let _ = write!(out, "\n// {ty} is part of a result.\ntype {ty} string\n\nconst (\n");
        for (constant, value) in consts.iter().zip(values) {
            let _ = writeln!(out, "\t{constant:widest$} {ty} = {value:?}");
        }
        let _ = write!(
            out,
            ")\n\n// IsKnown reports whether v is one of the constants above.\nfunc (v {ty}) IsKnown() bool {{\n\tswitch v {{\n\tcase {}:\n\t\treturn true\n\t}}\n\treturn false\n}}\n",
            consts.join(", ")
        );
    }
    out
}

/// `table.go`: the hash of each method this client was generated from (`sim_api::method_hashes`).
pub(crate) fn go_table() -> String {
    let mut out = String::from(
        "// Code generated by `cargo xtask docs` from the method table. DO NOT EDIT.\n\n\
         package simee\n\n\
         // methodHashes are the hashes of what each method takes and answers. TableHash adds them up: one hash of\n\
         // the whole table here would make every two changes to it conflict.\n\
         var methodHashes = [...]uint64{\n",
    );
    for (name, hash) in method_hashes() {
        let _ = writeln!(out, "\t0x{hash:016x}, // {name}");
    }
    out + "}\n"
}

/// A struct as `gofmt` writes it: names and types padded to a column, in each run of fields no comment
/// interrupts.
fn go_struct(doc: &str, name: &str, lines: &[Line]) -> String {
    let mut seen = std::collections::BTreeSet::new();
    let mut out = format!("\n// {doc}\ntype {name} struct {{\n");
    let mut at = 0;
    while at < lines.len() {
        let run = 1 + lines[at + 1..].iter().take_while(|l| l.comment.is_empty()).count();
        let run = &lines[at..at + run];
        let widest = |of: fn(&Line) -> usize| run.iter().map(of).max().unwrap_or(0);
        let (names, types) = (widest(|l| l.name.len()), widest(|l| l.ty.len()));
        for line in run {
            assert!(seen.insert(&line.name), "`{name}` has two fields named `{}`", line.name);
            if !line.comment.is_empty() {
                let _ = writeln!(out, "\t// {}", line.comment);
            }
            let _ = writeln!(out, "\t{:names$} {:types$} `json:\"{}\"`", line.name, line.ty, line.tag);
        }
        at += run.len();
    }
    out + "}\n"
}

fn go_record(record: &Record) -> String {
    let lines = record.fields.iter().map(|f| {
        let ty = go_type(&f.ty);
        let comment = field_comment(f, &ty);
        let (ty, tag) = match f.absent {
            Absent::Differs(_) => (format!("Nullable[{}]", ty.trim_start_matches('*')), format!("{},omitzero", f.name)),
            _ if f.required => (ty, f.name.clone()),
            _ => (nilable(&ty), format!("{},omitzero", f.name)),
        };
        Line { comment, name: go_name(&f.name), ty, tag }
    });
    let name = initialisms(&record.name);
    go_struct(&format!("{name} is part of a result."), &name, &lines.collect::<Vec<_>>())
}

/// `results.go`: a struct for each object a method answers with.
pub(crate) fn go_results(types: &Types) -> String {
    let mut out = String::from(
        "// Code generated by `cargo xtask docs` from the method table's output schemas. DO NOT EDIT.\n\n\
         package simee\n\n\
         import \"encoding/json\"\n\n\
         // What the API methods answer. A field a result may lack, or that may be null, is a pointer (or a nil\n\
         // slice or map), and one that says different things by the two is a Nullable. An int64 is a number the server\n\
         // keeps as an integer; a float64 may have a fraction. A json.RawMessage is one of several types: decode it\n\
         // into the one that fits.\n",
    );
    out.extend(types.records.values().map(go_record));
    out
}

/// The type of one parameter.
fn param_type(prop: &Value) -> String {
    match prop["type"].as_str() {
        Some("string") => "string".into(),
        Some("integer") => "int".into(),
        Some("number") => "float64".into(),
        Some("boolean") => "bool".into(),
        Some("array") => format!("[]{}", param_type(&prop["items"])),
        Some("object") => "map[string]any".into(),
        _ => "any".into(),
    }
}

/// The parameter struct of `method`: required ones by value, the others left out when nil.
fn go_params(name: &str, schema: &Value) -> String {
    let props = schema["properties"].as_object().cloned().unwrap_or_default();
    let is_required = |k: &str| schema["required"].as_array().is_some_and(|r| r.iter().any(|r| r == k));
    let line = |(wire, prop): (&String, &Value)| {
        let ty = param_type(prop);
        let names: Vec<String> = prop["enum"].as_array().into_iter().flatten().map(Value::to_string).collect();
        let comment = if names.is_empty() { String::new() } else { format!("One of {}.", names.join(", ")) };
        let (ty, tag) = if is_required(wire) { (ty, wire.clone()) } else { (nilable(&ty), format!("{wire},omitzero")) };
        Line { comment, name: go_name(wire), ty, tag }
    };
    let mut lines: Vec<Line> = props.iter().filter(|(k, _)| is_required(k)).map(line).collect();
    lines.extend(props.iter().filter(|(k, _)| !is_required(k)).map(line));
    let extra = "Extra holds parameters by their wire names: `owner`, or one newer than this file.";
    lines.push(Line { comment: extra.into(), name: "Extra".into(), ty: "map[string]any".into(), tag: "-".into() });
    go_struct(&format!("{name}Params is what Client.{name} takes."), &format!("{name}Params"), &lines)
}

/// `methods.go`: a method of `Client` for each API method, and the error codes.
pub(crate) fn go_methods(types: &Types) -> String {
    let mut out = String::from(
        "// Code generated by `cargo xtask docs` from the method table. DO NOT EDIT.\n\n\
         package simee\n\n\
         import (\n\t\"context\"\n\t\"encoding/json\"\n\t\"iter\"\n)\n\n",
    );
    out.push_str(
        "// ErrorCodes is every error code the server answers with (docs/api.md \"Typed errors\").\nvar ErrorCodes = []ErrorCode{\n",
    );
    for c in error_detail::CODES {
        let _ = writeln!(out, "\t{{\"{}\", \"{}\", {}}},", c.code, c.class.as_str(), c.retryable);
    }
    out.push_str("}\n");
    for (method, _, doc) in METHODS {
        let name = go_name(method);
        let schema = input_schema(method).unwrap_or_else(|| json!({"type": "object"}));
        let has = |param: &str| schema["properties"].get(param).is_some();
        let result = types.results.iter().find(|(m, _)| m == method).map(|(_, ty)| ty);
        out.push_str(&go_params(&name, &schema));
        let labels: Vec<&str> = platforms(method).iter().map(|p| p.label()).collect();
        let _ = writeln!(out, "\n// {name} calls `{method}`: {} Platforms: {}.", doc.replace('\n', " "), labels.join(", "));
        if let Some(note) = deprecation(method) {
            let _ = writeln!(out, "//\n// Deprecated: {}.", note.replace('\n', " "));
        }
        let call = format!("c.do(ctx, \"{method}\", params, params.Extra, {}", has("device"));
        if result == Some(&Ty::Null) {
            let _ = write!(out, "func (c *Client) {name}(ctx context.Context, params {name}Params) error {{\n\treturn {call}, nil)\n}}\n");
            continue;
        }
        let ty = result.map_or_else(|| "json.RawMessage".into(), go_type);
        let _ = write!(
            out,
            "func (c *Client) {name}(ctx context.Context, params {name}Params) (result {ty}, err error) {{\n\terr = {call}, &result)\n\treturn result, err\n}}\n"
        );
        // A feed: a long poll with a cursor.
        if has("cursor") && has("wait_ms") {
            let _ = write!(
                out,
                "\n// Follow{name} follows `{method}` until it ends, an error (the last pair) or the loop is left. The first\n\
                 // answer says where the feed stands; each later one holds what came since. It has a connection of its\n\
                 // own, so the client's other calls go on meanwhile.\n\
                 func (c *Client) Follow{name}(ctx context.Context, params {name}Params) iter.Seq2[{ty}, error] {{\n\
                 \treturn follow[{ty}](ctx, c, \"{method}\", params, params.Extra)\n}}\n"
            );
        }
    }
    out
}

#[test]
fn go_types_say_what_may_be_missing() {
    assert_eq!(go_name("1s"), "X1s");
    let names = [
        ("open_url", "OpenURL"),
        ("device_ids", "DeviceIDs"),
        ("bundleId", "BundleID"),
        ("ui", "UI"),
        ("identity", "Identity"),
        ("os", "OS"),
    ];
    for (wire, go) in names {
        assert_eq!(go_name(wire), go);
    }
    assert_eq!(go_type(&Ty::Union(vec![Ty::Number, Ty::Null])), "*float64");
    assert_eq!(go_type(&Ty::Union(vec![Ty::Integer, Ty::Null])), "*int64");
    let state = || Ty::Choice(crate::client_types::Choice { name: "UiState".into(), values: vec!["on".into()] });
    assert_eq!((go_type(&state()), go_type(&Ty::Union(vec![state(), Ty::Null]))), ("UIState".into(), "*UIState".into()));
    assert_eq!(go_type(&Ty::Union(vec![state(), Ty::Text, Ty::Null])), "*string", "one of these, or any other");
    assert_eq!(
        (go_value_name("brought up").as_str(), go_value_name("<=").as_str(), go_value_name("ios").as_str()),
        ("BroughtUp", "AtMost", "IOS")
    );
    assert_eq!(go_type(&Ty::Union(vec![Ty::Object, Ty::Null])), "map[string]any");
    assert_eq!(go_type(&Ty::Union(vec![Ty::List(Box::new(Ty::Text)), Ty::Record("R".into())])), "json.RawMessage");
    assert_eq!(param_type(&json!({"type": "array", "items": {"type": "string"}})), "[]string");
    assert_eq!(param_type(&json!({"type": "array"})), "[]any");
}

#[test]
fn a_struct_is_padded_as_gofmt_pads_it() {
    let line =
        |comment: &str, name: &str, ty: &str| Line { comment: comment.into(), name: name.into(), ty: ty.into(), tag: name.to_lowercase() };
    let lines = [line("", "A", "string"), line("", "Long", "int"), line("One of \"x\".", "B", "*bool")];
    let want = "\n// T is one.\ntype T struct {\n\tA    string `json:\"a\"`\n\tLong int    `json:\"long\"`\n\t// One of \"x\".\n\tB *bool `json:\"b\"`\n}\n";
    assert_eq!(go_struct("T is one.", "T", &lines), want);
}
