//! The result types of the generated clients (#4126), read from each method's output schema: what a
//! language's printer (`client_gen`) turns into its own declarations.
use std::collections::BTreeMap;

use serde_json::{Map, Value};
use sim_api::{METHODS, output_def, output_schema_with_refs};

/// A type a result is made of.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Ty {
    Any,
    Null,
    Bool,
    Number,
    Text,
    /// One of these strings.
    Choice(Vec<String>),
    /// An object whose keys no schema names.
    Object,
    List(Box<Ty>),
    /// An object of one value type, its keys unknown.
    Map(Box<Ty>),
    /// A [`Record`], by name.
    Record(String),
    Union(Vec<Ty>),
}

#[derive(Debug, PartialEq)]
pub(crate) struct Field {
    /// Its name on the wire.
    pub name: String,
    pub ty: Ty,
    /// Whether every result has it.
    pub required: bool,
}

/// An object with named fields.
#[derive(Debug, PartialEq)]
pub(crate) struct Record {
    pub name: String,
    pub fields: Vec<Field>,
}

/// Every method's result type and the records they name.
pub(crate) struct Types {
    /// By name. A shared type is named for itself (`device`: `Device`), a method's result for the
    /// method (`DevicesResult`), and an object inside another for the path to it.
    pub records: BTreeMap<String, Record>,
    /// (method, its result), for the methods with an output schema, in `METHODS`' order.
    pub results: Vec<(&'static str, Ty)>,
    /// The shared types' schemas, by name (`defs` in `clients/methods.json`).
    pub defs: Map<String, Value>,
}

/// `session_open`, `x-y`: `SessionOpen`, `XY`.
pub(crate) fn pascal(name: &str) -> String {
    let words = name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty());
    words.map(|w| format!("{}{}", w[..1].to_ascii_uppercase(), &w[1..])).collect()
}

impl Types {
    pub(crate) fn read() -> Types {
        let mut types = Types { records: BTreeMap::new(), results: Vec::new(), defs: Map::new() };
        for (method, ..) in METHODS {
            if let Some(schema) = output_schema_with_refs(method) {
                let ty = types.ty(&schema, &format!("{}Result", pascal(method)));
                types.results.push((method, ty));
            }
        }
        types
    }

    /// The type of `schema`; the objects in it become records named `name` and `name` with the path
    /// to them.
    fn ty(&mut self, schema: &Value, name: &str) -> Ty {
        if let Some(def) = schema["$ref"].as_str().and_then(|r| r.strip_prefix("#/defs/")) {
            return self.shared(def);
        }
        if let Some(any) = schema["anyOf"].as_array() {
            let named = |v: &Value| v["properties"].as_object().is_some_and(|p| !p.is_empty());
            let (mut objects, mut lists) = (0, 0);
            let types = any.iter().map(|alt| {
                // The second object of a union is `Name2`, the items of its second list of objects `Name2Item`.
                let n = if named(alt) {
                    objects += 1;
                    objects
                } else if named(&alt["items"]) {
                    lists += 1;
                    lists
                } else {
                    1
                };
                if n == 1 { self.ty(alt, name) } else { self.ty(alt, &format!("{name}{n}")) }
            });
            return Ty::Union(types.collect());
        }
        if let Some(kinds) = schema["type"].as_array() {
            let types = kinds.iter().map(|kind| {
                let mut one = schema.clone();
                one["type"] = kind.clone();
                self.ty(&one, name)
            });
            return Ty::Union(types.collect());
        }
        match schema["type"].as_str() {
            Some("null") => Ty::Null,
            Some("boolean") => Ty::Bool,
            Some("number") => Ty::Number,
            Some("string") => match schema["enum"].as_array() {
                Some(choices) => Ty::Choice(choices.iter().filter_map(|c| c.as_str().map(str::to_owned)).collect()),
                None => Ty::Text,
            },
            Some("array") => Ty::List(Box::new(self.ty(&schema["items"], &format!("{name}Item")))),
            Some("object") => match (&schema["additionalProperties"], schema["properties"].as_object()) {
                (_, Some(props)) if !props.is_empty() => self.record(props, &schema["required"], name),
                (values @ Value::Object(_), _) => Ty::Map(Box::new(self.ty(values, &format!("{name}Value")))),
                _ => Ty::Object,
            },
            _ => Ty::Any,
        }
    }

    fn record(&mut self, props: &Map<String, Value>, required: &Value, name: &str) -> Ty {
        let fields = props.iter().map(|(field, schema)| Field {
            name: field.clone(),
            ty: self.ty(schema, &format!("{name}{}", pascal(field))),
            required: required.as_array().is_some_and(|r| r.iter().any(|r| r == field)),
        });
        let record = Record { name: name.to_owned(), fields: fields.collect() };
        let before = self.records.insert(name.to_owned(), record);
        assert!(before.is_none(), "two result types are named `{name}`: rename the shared type or the field");
        Ty::Record(name.to_owned())
    }

    /// The shared type `def`, read on its first use.
    fn shared(&mut self, def: &str) -> Ty {
        let name = pascal(def);
        if !self.defs.contains_key(def) {
            let schema = output_def(def).unwrap_or_else(|| panic!("no shared type `{def}`"));
            self.defs.insert(def.to_owned(), schema.clone());
            let ty = self.ty(&schema, &name);
            assert_eq!(ty, Ty::Record(name.clone()), "`@{def}` is not an object with fields: write it out where it is used");
        }
        Ty::Record(name)
    }
}

#[test]
fn names_are_joined_in_pascal_case() {
    assert_eq!(pascal("session_open"), "SessionOpen");
    assert_eq!(pascal("1s"), "1s");
    assert_eq!(pascal("x-y"), "XY");
}

#[test]
fn a_results_objects_become_named_records() {
    let types = Types::read();
    let result = |method: &str| types.results.iter().find(|(m, _)| *m == method).map(|(_, ty)| ty.clone()).expect(method);
    assert_eq!(result("session_open"), Ty::Record("SessionOpenResult".into()));
    let open = &types.records["SessionOpenResult"];
    let field = |name: &str| open.fields.iter().find(|f| f.name == name).expect("a field");
    assert_eq!((&field("device").ty, field("device").required), (&Ty::Text, true));
    assert!(!field("created").required);
    assert_eq!(field("lease").ty, Ty::Record("SessionOpenResultLease".into()));
    assert_eq!(result("prefs_watch"), Ty::Record("PrefsWatchResult".into()));
    assert!(types.records.contains_key("PrefsWatchResultEventsItem"));
    // `help` is one of two lists.
    let items = |name: &str| Ty::List(Box::new(Ty::Record(name.into())));
    assert_eq!(result("help"), Ty::Union(vec![items("HelpResultItem"), items("HelpResult2Item")]));
    // `usage` is shared, and its nullable `@rate` is the shared type or null.
    let energy = types.records["Usage"].fields.iter().find(|f| f.name == "energy_w").expect("energy_w");
    assert_eq!(energy.ty, Ty::Union(vec![Ty::Record("Rate".into()), Ty::Null]));
    assert!(types.defs.contains_key("usage") && types.defs.contains_key("rate"));
}
