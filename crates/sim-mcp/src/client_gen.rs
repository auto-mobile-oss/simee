//! The generated half of the official clients (#4126): `clients/methods.json`, the method table
//! with each method's input and output schema, the shared types and the error codes
//! (what a client in any language reads), and the Python client's typed wrapper per method
//! (`_methods.py`) and result types (`results.py`). `client_go` prints the Go client's, `client_examples` the
//! schemas and example replies both check a reply with. `cargo xtask docs` rewrites them and a test
//! fails when one is stale, so a new API method needs no client work.
use std::fmt::Write as _;

use serde_json::{Value, json};
use sim_api::{METHODS, deprecation, input_schema, method_hashes, output_schema_with_refs, platforms};
use sim_core::error_detail;

use crate::client_examples::schemas_json;
use crate::client_go::{go_enums, go_methods, go_results, go_table};
use crate::client_types::{Absent, Field, Record, Ty, Types};

/// Words a Python parameter or method can't be named: the language's keywords, and the names the
/// hand-written client already uses. A parameter gets a trailing `_` (the wire name stays in the
/// params dict); a method is left to `call` and listed in `UNWRAPPED`.
const PY_RESERVED: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except",
    "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try",
    "while", "with", "yield", "self", "extra",
];
const PY_CLIENT_NAMES: &[&str] = &["call", "call_binary", "close", "connect", "follow", "session", "socket_path"];

/// `clients/methods.json`: every method, in `METHODS`' order, as a client reads it. A method with no
/// line in `OUTPUTS` has a null `output_schema`.
fn methods_json(types: &Types) -> String {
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
                "output_schema": output_schema_with_refs(name),
                "toolsets": crate::docs_gen::toolsets_of(name),
            })
        })
        .collect();
    let table = json!({"methods": methods, "defs": types.defs, "errors": error_detail::table_json()});
    let mut text = serde_json::to_string_pretty(&table).expect("methods serialize");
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

/// The annotation of a result type; `at` is what comes before a record's name (`results.`).
fn py_result(ty: &Ty, at: &str) -> String {
    match ty {
        Ty::Any => "Any".into(),
        Ty::Null => "None".into(),
        Ty::Bool => "bool".into(),
        Ty::Integer => "int".into(),
        Ty::Number => "float".into(),
        Ty::Text => "str".into(),
        Ty::Choice(choice) => format!("Literal[{}]", choice.values.iter().map(|n| format!("{n:?}")).collect::<Vec<_>>().join(", ")),
        Ty::Object => "Dict[str, Any]".into(),
        Ty::List(item) => format!("List[{}]", py_result(item, at)),
        Ty::Map(value) => format!("Dict[str, {}]", py_result(value, at)),
        Ty::Record(name) => format!("{at}{name}"),
        Ty::Union(types) => {
            let some: Vec<String> = types.iter().filter(|t| **t != Ty::Null).map(|t| py_result(t, at)).collect();
            let one = if some.len() == 1 { some[0].clone() } else { format!("Union[{}]", some.join(", ")) };
            if some.len() < types.len() { format!("Optional[{one}]") } else { one }
        }
    }
}

/// The comment behind a key that may be missing and may be `None`.
fn py_absent(f: &Field) -> String {
    match f.absent {
        Absent::No => String::new(),
        Absent::SameAsNull => "  # None or absent: no value".into(),
        Absent::Differs(says) => format!("  # {}", says.replacen("Null", "None", 1)),
    }
}

/// One record as a `TypedDict`. Keys that differ from the last class's go in a base class each: the ones
/// every result has (Python 3.9 has no `NotRequired`), and optional ones that aren't Python names (`from`),
/// which need the call form.
fn py_record(record: &Record) -> String {
    let name = &record.name;
    let named = |f: &str| py_param(f) == f;
    let class = |name: &str, bases: &[String], total: &str, fields: &[&Field]| {
        if fields.iter().all(|f| named(&f.name)) {
            let bases = if bases.is_empty() { "TypedDict".to_owned() } else { bases.join(", ") };
            let mut keys: String = fields.iter().map(|f| format!("    {}: {}{}\n", f.name, py_result(&f.ty, ""), py_absent(f))).collect();
            if keys.is_empty() {
                keys = "    pass\n".into();
            }
            return format!("\n\nclass {name}({bases}{total}):\n{keys}");
        }
        let keys: String = fields.iter().map(|f| format!("    \"{}\": {:?},{}\n", f.name, py_result(&f.ty, ""), py_absent(f))).collect();
        format!("\n\n{name} = TypedDict(\"{name}\", {{\n{keys}}}{total})\n")
    };
    let (required, optional): (Vec<&Field>, Vec<&Field>) = record.fields.iter().partition(|f| f.required);
    if optional.is_empty() {
        return class(name, &[], "", &required);
    }
    let (mut out, mut bases) = (String::new(), Vec::new());
    let (plain, odd): (Vec<&Field>, Vec<&Field>) = optional.into_iter().partition(|f| named(&f.name));
    for (base, total, fields) in [(format!("_{name}"), "", &required), (format!("_{name}Optional"), ", total=False", &odd)] {
        if !fields.is_empty() {
            out += &class(&base, &[], total, fields);
            bases.push(base);
        }
    }
    out + &class(name, &bases, ", total=False", &plain)
}

/// `results.py`: a `TypedDict` for each object a method answers with.
fn python_results(types: &Types) -> String {
    let mut out = String::from(
        "\"\"\"What each API method answers, generated from the method table's output schemas.\n\n\
         Do not edit: `cargo xtask docs` rewrites this file, and a test fails when it is stale. A result is a\n\
         plain dict; these types name its keys for a type checker and an editor. A newer server may add keys, and\n\
         strings to a `Literal`. An `int` is a number the server keeps as an integer.\n\"\"\"\n\
         from __future__ import annotations\n\n\
         from typing import Any, Dict, List, Literal, Optional, TypedDict, Union  # noqa: F401\n",
    );
    out.extend(types.records.values().map(py_record));
    out
}

/// `_methods.py`: the `Methods` mixin the client class inherits, and the error codes.
fn python_methods(types: &Types) -> String {
    let mut out = String::from(
        "\"\"\"Typed wrappers for every API method, generated from the method table.\n\n\
         Do not edit: `cargo xtask docs` rewrites this file from `sim-api`'s `METHODS` and input\n\
         schemas, and a test fails when it is stale. Every wrapper takes keyword arguments, leaves out\n\
         the ones that are `None` and passes `**extra` through, so a parameter newer than this file\n\
         still works.\n\"\"\"\n\
         from __future__ import annotations\n\n\
         from typing import TYPE_CHECKING, Any, Dict, List, Literal, Optional, Tuple, Union  # noqa: F401\n\n\
         if TYPE_CHECKING:\n    from . import results as _r\n\n\n\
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
        let result = types.results.iter().find(|(m, _)| m == name).map_or_else(|| "Any".into(), |(_, ty)| py_result(ty, "_r."));
        let _ = write!(out, "\n    def {name}(self, {named}{}) -> {result}:\n", args.join(", "));
        let note = deprecation(name).map(|d| format!(" Deprecated: {}.", py_doc(d))).unwrap_or_default();
        let labels: Vec<&str> = platforms(name).iter().map(|p| p.label()).collect();
        let _ = writeln!(out, "        \"\"\"{} Platforms: {}.{note}\"\"\"", py_doc(doc), labels.join(", "));
        // An argument can have the local's name (mypy: `no-redef`).
        let local = if props.contains_key("params") { "_params" } else { "params" };
        let _ = writeln!(out, "        {local}: Dict[str, Any] = {{{}}}", entries.join(", "));
        let _ = writeln!(out, "        {local}.update(extra)");
        let _ = writeln!(out, "        return self.call(\"{name}\", {{k: v for k, v in {local}.items() if v is not None}})");
    }
    let names: Vec<String> = METHODS.iter().map(|(n, ..)| format!("    \"{n}\",\n")).collect();
    let skipped: Vec<String> = unwrapped.iter().map(|n| format!("    \"{n}\",\n")).collect();
    let _ = write!(out, "\n\nMETHOD_NAMES = (\n{})\n\nUNWRAPPED = (\n{})\n", names.concat(), skipped.concat());
    let hashes: String = method_hashes().iter().map(|(name, hash)| format!("    \"{name}\": 0x{hash:016x},\n")).collect();
    let _ = write!(
        out,
        "\n# The hash of what each method takes and answers. `simee.TABLE_HASH` adds them up: one hash of the whole\n# table here would make every two changes to it conflict.\nMETHOD_HASHES: Dict[str, int] = {{\n{hashes}}}\n"
    );
    let codes = error_detail::CODES.iter().map(|c| {
        let retryable = if c.retryable { "True" } else { "False" };
        format!("    \"{}\": (\"{}\", {retryable}),\n", c.code, c.class.as_str())
    });
    let _ = write!(out, "\n# Each error code's class and whether the same call can succeed later (docs/api.md \"Typed errors\").\n");
    let _ = write!(out, "ERROR_CODES: Dict[str, Tuple[str, bool]] = {{\n{}}}\n", codes.collect::<String>());
    out
}

/// Each generated file under the repository root and its text.
fn files() -> Vec<(&'static str, String)> {
    let types = Types::read();
    vec![
        ("clients/methods.json", methods_json(&types)),
        ("clients/python/src/simee/_methods.py", python_methods(&types)),
        ("clients/python/src/simee/results.py", python_results(&types)),
        ("clients/python/src/simee/schemas.json", schemas_json(&types)),
        ("clients/go/methods.go", go_methods(&types)),
        ("clients/go/results.go", go_results(&types)),
        ("clients/go/enums.go", go_enums(&types)),
        ("clients/go/table.go", go_table()),
        ("clients/go/schema/schemas.json", schemas_json(&types)),
    ]
}

/// The files rewritten (`SIMEE_BLESS=1`, `cargo xtask docs`), or the names of the stale ones.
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
    assert!(stale.is_empty(), "{stale:?} differ from the method table; run `cargo xtask docs` and commit the result");
}

#[test]
fn every_method_is_in_the_table_and_a_wrapper_or_listed_as_unwrapped() {
    let types = Types::read();
    let json: Value = serde_json::from_str(&methods_json(&types)).expect("json");
    assert_eq!(json["methods"].as_array().map(Vec::len), Some(METHODS.len()));
    let py = python_methods(&types);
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

#[test]
fn the_table_carries_results_shared_types_and_error_codes_and_no_whole_file_value() {
    let json: Value = serde_json::from_str(&methods_json(&Types::read())).expect("json");
    let method = |name: &str| json["methods"].as_array().and_then(|m| m.iter().find(|m| m["name"] == name)).expect("a method");
    assert_eq!(method("devices")["output_schema"]["items"]["properties"]["udid"]["type"], "string");
    assert!(method("session_open")["toolsets"].as_array().is_some_and(|t| !t.is_empty()));
    for (name, ..) in METHODS {
        assert_eq!(method(name)["output_schema"].is_null(), sim_api::output_schema(name).is_none(), "{name}");
    }
    assert_eq!(json["defs"]["rate"]["type"], "object");
    assert!(json["errors"].as_array().is_some_and(|e| e.iter().any(|e| e["code"] == "device_lost" && e["retryable"] == true)));
    // A count or a hash of the whole table would make every two open changes to it conflict.
    let keys: Vec<&String> = json.as_object().expect("an object").keys().collect();
    assert_eq!(keys, ["defs", "errors", "methods"]);
}

#[test]
fn a_record_keeps_required_optional_and_odd_keys_apart() {
    let field = |name: &str, ty: Ty, required: bool| Field { name: name.into(), ty, required, absent: Absent::No };
    let both = Record {
        name: "R".into(),
        fields: vec![field("a", Ty::Text, true), field("b", Ty::List(Box::new(Ty::Record("S".into()))), false)],
    };
    assert_eq!(py_record(&both), "\n\nclass _R(TypedDict):\n    a: str\n\n\nclass R(_R, total=False):\n    b: List[S]\n");
    let odd =
        Record { name: "O".into(), fields: vec![field("1s", Ty::Union(vec![Ty::Number, Ty::Null]), true), field("vp-9", Ty::Bool, true)] };
    assert_eq!(py_record(&odd), "\n\nO = TypedDict(\"O\", {\n    \"1s\": \"Optional[float]\",\n    \"vp-9\": \"bool\",\n})\n");
    let mixed = Record { name: "M".into(), fields: vec![field("a", Ty::Text, true), field("from", Ty::Object, false)] };
    let want = "\n\nclass _M(TypedDict):\n    a: str\n\n\n_MOptional = TypedDict(\"_MOptional\", {\n    \"from\": \"Dict[str, Any]\",\n}, total=False)\n\n\nclass M(_M, _MOptional, total=False):\n    pass\n";
    assert_eq!(py_record(&mixed), want);
    let nullable =
        |absent| Record { name: "N".into(), fields: vec![Field { absent, ..field("a", Ty::Union(vec![Ty::Integer, Ty::Null]), false) }] };
    let want = |says: &str| format!("\n\nclass N(TypedDict, total=False):\n    a: Optional[int]  # {says}\n");
    assert_eq!(py_record(&nullable(Absent::SameAsNull)), want("None or absent: no value"));
    assert_eq!(py_record(&nullable(Absent::Differs("Null: free. Absent: unknown."))), want("None: free. Absent: unknown."));
    let choice = Ty::Union(vec![
        Ty::Choice(crate::client_types::Choice { name: "C".into(), values: vec!["a".into()] }),
        Ty::Record("S".into()),
        Ty::Null,
    ]);
    assert_eq!(py_result(&choice, "_r."), "Optional[Union[Literal[\"a\"], _r.S]]");
}
