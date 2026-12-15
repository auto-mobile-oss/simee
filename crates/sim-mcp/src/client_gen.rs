//! The generated half of the official clients (#4126): `clients/methods.json`, the method table
//! with each method's input schema (what a client in any language reads), and
//! `clients/python/src/simee/_methods.py`, a typed wrapper per method built from it. Both come from
//! `METHODS`, `input_schema` and `platforms`; `cargo xtask clients` rewrites them and a test fails
//! when one is stale, so a new API method needs no client work.
use std::fmt::Write as _;

use serde_json::{Value, json};
use sim_api::{METHODS, deprecation, input_schema, platforms};

/// Words a Python parameter or method can't be named: the language's keywords, and the names the
/// hand-written client already uses. A parameter gets a trailing `_` (the wire name stays in the
/// params dict); a method is left to `call` and listed in `UNWRAPPED`.
const PY_RESERVED: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except",
    "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try",
    "while", "with", "yield", "self", "extra",
];
const PY_CLIENT_NAMES: &[&str] = &["call", "call_binary", "close", "connect", "socket_path"];

/// `clients/methods.json`: every method, in `METHODS`' order, as a client reads it.
fn methods_json() -> String {
    let methods: Vec<Value> = METHODS
        .iter()
        .map(|(name, params, doc)| {
            let labels: Vec<&str> = platforms(name).iter().map(|p| p.label()).collect();
            json!({
                "name": name,
                "description": doc,
                "parameters": params,
                "platforms": labels,
                "deprecated": deprecation(name),
                "input_schema": input_schema(name).unwrap_or_else(|| json!({"type": "object"})),
            })
        })
        .collect();
    let mut text = serde_json::to_string_pretty(&json!({"methods": methods})).expect("methods serialize");
    text.push('\n');
    text
}

/// The annotation of one schema property: a string enum is a `Literal`, a JSON type its Python one.
fn py_type(prop: &Value) -> String {
    if let Some(choices) = prop["enum"].as_array()
        && !choices.is_empty()
        && choices.iter().all(Value::is_string)
    {
        let names: Vec<String> = choices.iter().map(|c| format!("{c}")).collect();
        return format!("Literal[{}]", names.join(", "));
    }
    match prop["type"].as_str() {
        Some("string") => "str".into(),
        Some("integer") => "int".into(),
        Some("number") => "float".into(),
        Some("boolean") => "bool".into(),
        Some("array") => "List[Any]".into(),
        Some("object") => "Dict[str, Any]".into(),
        _ => "Any".into(),
    }
}

/// Text safe inside a Python triple-quoted docstring.
fn py_doc(text: &str) -> String {
    text.replace('\\', "\\\\").replace("\"\"\"", "\\\"\\\"\\\"").replace('\n', " ")
}

fn py_param(name: &str) -> String {
    let ident: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    if PY_RESERVED.contains(&ident.as_str()) || ident.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("{ident}_")
    } else {
        ident
    }
}

/// `_methods.py`: the `Methods` mixin the client class inherits.
fn python_methods() -> String {
    let mut out = String::from(
        "\"\"\"Typed wrappers for every API method, generated from the method table.\n\n\
         Do not edit: `cargo xtask clients` rewrites this file from `sim-api`'s `METHODS` and input\n\
         schemas, and a test fails when it is stale. Every wrapper takes keyword arguments, leaves out\n\
         the ones that are `None` and passes `**extra` through, so a parameter newer than this file\n\
         still works.\n\"\"\"\n\
         from typing import Any, Dict, List, Literal, Optional  # noqa: F401\n\n\n\
         class Methods:\n    \"\"\"One wrapper per API method; `call` is the transport.\"\"\"\n\n\
         \x20   def call(self, method: str, params: Optional[Dict[str, Any]] = None) -> Any:\n        raise NotImplementedError\n",
    );
    let mut unwrapped = Vec::new();
    for (name, _, doc) in METHODS {
        if PY_RESERVED.contains(name) || PY_CLIENT_NAMES.contains(name) || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            unwrapped.push(*name);
            continue;
        }
        let schema = input_schema(name).unwrap_or_else(|| json!({"type": "object"}));
        let props = schema["properties"].as_object().cloned().unwrap_or_default();
        let required: Vec<&str> = schema["required"].as_array().map(|r| r.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let mut args = Vec::new();
        let mut entries = Vec::new();
        // Required parameters first, the rest in the schema's order.
        let ordered = props
            .iter()
            .filter(|(k, _)| required.contains(&k.as_str()))
            .chain(props.iter().filter(|(k, _)| !required.contains(&k.as_str())));
        for (wire, prop) in ordered {
            let var = py_param(wire);
            let ty = py_type(prop);
            if required.contains(&wire.as_str()) {
                args.push(format!("{var}: {ty}"));
            } else {
                args.push(format!("{var}: Optional[{ty}] = None"));
            }
            entries.push(format!("\"{}\": {var}", wire.replace('"', "\\\"")));
        }
        let named = if args.is_empty() { "" } else { "*, " };
        args.push("**extra: Any".into());
        let _ = write!(out, "\n    def {name}(self, {named}{}) -> Any:\n", args.join(", "));
        let note = deprecation(name).map(|d| format!(" Deprecated: {}.", py_doc(d))).unwrap_or_default();
        let labels: Vec<&str> = platforms(name).iter().map(|p| p.label()).collect();
        let _ = writeln!(out, "        \"\"\"{} Platforms: {}.{note}\"\"\"", py_doc(doc), labels.join(", "));
        let _ = writeln!(out, "        params: Dict[str, Any] = {{{}}}", entries.join(", "));
        let _ = writeln!(out, "        params.update(extra)");
        let _ = writeln!(out, "        return self.call(\"{name}\", {{k: v for k, v in params.items() if v is not None}})");
    }
    let names: Vec<String> = METHODS.iter().map(|(n, ..)| format!("    \"{n}\",\n")).collect();
    let skipped: Vec<String> = unwrapped.iter().map(|n| format!("    \"{n}\",\n")).collect();
    let _ = write!(out, "\n\nMETHOD_NAMES = (\n{})\n\nUNWRAPPED = (\n{})\n", names.concat(), skipped.concat());
    out
}

/// Each generated file under the repository root and its text.
fn files() -> Vec<(&'static str, String)> {
    vec![("clients/methods.json", methods_json()), ("clients/python/src/simee/_methods.py", python_methods())]
}

/// The files rewritten (`SIMEE_BLESS=1`, `cargo xtask clients`), or the names of the stale ones.
#[test]
fn generated_clients_are_current() {
    let root = crate::docs_gen::repo_root();
    if !root.join("crates/sim-mcp/Cargo.toml").is_file() {
        eprintln!("skipped: not in the simee workspace, so clients/ isn't here");
        return;
    }
    let bless = std::env::var_os("SIMEE_BLESS").is_some_and(|v| v == "1");
    let mut stale = Vec::new();
    for (file, text) in files() {
        let path = root.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() == Some(text.as_str()) {
            continue;
        }
        if bless {
            std::fs::create_dir_all(path.parent().expect("a parent")).unwrap_or_else(|e| panic!("{file}: {e}"));
            std::fs::write(&path, text).unwrap_or_else(|e| panic!("{file}: {e}"));
        } else {
            stale.push(file);
        }
    }
    assert!(stale.is_empty(), "{stale:?} differ from the method table; run `cargo xtask clients` and commit the result");
}

#[test]
fn every_method_is_in_the_table_and_a_wrapper_or_listed_as_unwrapped() {
    let json: Value = serde_json::from_str(&methods_json()).expect("json");
    assert_eq!(json["methods"].as_array().map(Vec::len), Some(METHODS.len()));
    let py = python_methods();
    for (name, ..) in METHODS {
        assert!(
            py.contains(&format!("def {name}(self")) || py.contains(&format!("    \"{name}\",\n)")),
            "`{name}` has no wrapper and isn't listed"
        );
    }
}

#[test]
fn parameters_named_like_python_words_keep_their_wire_name() {
    assert_eq!(py_param("from"), "from_");
    assert_eq!(py_param("device"), "device");
    assert_eq!(py_param("x-y"), "x_y");
    assert_eq!(py_doc("a \"\"\" b\\c"), "a \\\"\\\"\\\" b\\\\c");
    assert_eq!(py_type(&json!({"type": "string", "enum": ["a", "b"]})), "Literal[\"a\", \"b\"]");
    assert_eq!(py_type(&json!({"enum": [true, "x"]})), "Any");
}
