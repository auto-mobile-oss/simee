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
    /// A whole number (`integer` in `outputs.rs`).
    Integer,
    Number,
    Text,
    /// One of the strings of an [`Types::choices`] entry, by its name.
    Choice(Choice),
    /// An object whose keys no schema names.
    Object,
    List(Box<Ty>),
    /// An object of one value type, its keys unknown.
    Map(Box<Ty>),
    /// A [`Record`], by name.
    Record(String),
    Union(Vec<Ty>),
}

/// A closed set of strings and the name of its type.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Choice {
    pub name: String,
    pub values: Vec<String>,
}

/// Sets of strings that mean the same wherever they are answered, and the one type they share. A field
/// with exactly these values gets it, and one with some of them (`"native"` alone) where `partly` is set.
/// Every other set is named for the path to its field, so that a value it gains doesn't rename it.
const SHARED: &[(&str, &[&str], bool)] = &[
    ("Backend", &["native", "stock"], true),
    ("Platform", &["ios", "android"], true),
    ("Verdict", &["admit", "hold", "backoff"], false),
    ("SessionAdmission", &["reuse", "create"], false),
    ("ResetReason", &["no_baseline", "baseline_mismatch", "reset_failed", "reset_incomplete", "device_gone", "remote"], false),
    ("AppProcessState", &["foreground", "background", "suspended", "terminated"], false),
];

/// The fields that may be missing or null and mean another thing by each, by record and field: what
/// each says. For every other field both only say that there is no value.
const ABSENT_DIFFERS: &[(&str, &str, &str)] = &[("DevicesResultItem", "lease", LEASE), ("DevicesPartialResultDevicesItem", "lease", LEASE)];
const LEASE: &str = "Null: nobody holds the device. Absent: the leases couldn't be read, so take it as held.";

/// What a field that may be missing and may be null says by it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Absent {
    /// It is never both.
    No,
    /// Either says that there is no value.
    SameAsNull,
    /// Each says its own thing.
    Differs(&'static str),
}

#[derive(Debug, PartialEq)]
pub(crate) struct Field {
    /// Its name on the wire.
    pub name: String,
    pub ty: Ty,
    /// Whether every result has it.
    pub required: bool,
    pub absent: Absent,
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
    /// The closed sets of strings, by type name, each with its values in the schema's order.
    pub choices: BTreeMap<String, Vec<String>>,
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
        let mut types = Types { records: BTreeMap::new(), choices: BTreeMap::new(), results: Vec::new(), defs: Map::new() };
        for (method, ..) in METHODS {
            if let Some(schema) = output_schema_with_refs(method) {
                let ty = types.ty(&schema, &format!("{}Result", pascal(method)));
                types.results.push((method, ty));
            }
        }
        types.name_choices();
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
            return union(types.collect());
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
            Some("integer") => Ty::Integer,
            Some("number") => Ty::Number,
            Some("string") => match schema["enum"].as_array() {
                Some(choices) => {
                    let values = choices.iter().filter_map(|c| c.as_str().map(str::to_owned)).collect();
                    Ty::Choice(Choice { name: name.to_owned(), values })
                }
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
        let fields = props.iter().map(|(field, schema)| {
            let ty = self.ty(schema, &format!("{name}{}", pascal(field)));
            let required = required.as_array().is_some_and(|r| r.iter().any(|r| r == field));
            let absent = match &ty {
                Ty::Union(types) if !required && types.contains(&Ty::Null) => {
                    let differs = ABSENT_DIFFERS.iter().find(|(r, f, _)| *r == name && f == field);
                    differs.map_or(Absent::SameAsNull, |(.., says)| Absent::Differs(says))
                }
                _ => Absent::No,
            };
            Field { name: field.clone(), ty, required, absent }
        });
        let record = Record { name: name.to_owned(), fields: fields.collect() };
        let before = self.records.insert(name.to_owned(), record);
        assert!(before.is_none(), "two result types are named `{name}`: rename the shared type or the field");
        Ty::Record(name.to_owned())
    }

    /// Lists every [`Choice`] a record or a result has in `choices`, the ones of [`SHARED`] under its name.
    fn name_choices(&mut self) {
        let Types { records, results, choices, .. } = self;
        let fields = records.values_mut().flat_map(|r| r.fields.iter_mut().map(|f| &mut f.ty));
        for ty in fields.chain(results.iter_mut().map(|(_, ty)| ty)) {
            each_choice(ty, &mut |choice| {
                let shared = SHARED.iter().find(|(_, values, partly)| {
                    (*partly || values.len() == choice.values.len()) && choice.values.iter().all(|v| values.contains(&v.as_str()))
                });
                if let Some((name, values, _)) = shared {
                    choice.name = (*name).to_owned();
                    choices.insert(choice.name.clone(), values.iter().map(|v| (*v).to_owned()).collect());
                } else {
                    let before = choices.insert(choice.name.clone(), choice.values.clone());
                    assert!(before.is_none(), "two sets of strings are named `{}`: rename a field", choice.name);
                }
            });
        }
        for name in choices.keys() {
            assert!(
                !records.contains_key(name),
                "a set of strings and an object are both named `{name}`: rename a field, or the set in SHARED"
            );
        }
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

/// The union of `types`, its sets of strings made one: `"a"|"b"|{…}` is a string or an object.
fn union(types: Vec<Ty>) -> Ty {
    let mut out: Vec<Ty> = Vec::new();
    for ty in types {
        match ty {
            Ty::Choice(more) => match out.iter_mut().find_map(|t| if let Ty::Choice(c) = t { Some(c) } else { None }) {
                Some(first) => first.values.extend(more.values),
                None => out.push(Ty::Choice(more)),
            },
            ty => out.push(ty),
        }
    }
    if out.len() == 1 { out.remove(0) } else { Ty::Union(out) }
}

fn each_choice(ty: &mut Ty, f: &mut impl FnMut(&mut Choice)) {
    match ty {
        Ty::Choice(choice) => f(choice),
        Ty::List(ty) | Ty::Map(ty) => each_choice(ty, f),
        Ty::Union(types) => types.iter_mut().for_each(|ty| each_choice(ty, f)),
        Ty::Any | Ty::Null | Ty::Bool | Ty::Integer | Ty::Number | Ty::Text | Ty::Object | Ty::Record(_) => {}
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

#[test]
fn a_set_of_strings_is_shared_or_named_for_its_field() {
    let types = Types::read();
    let ty = |record: &str, field: &str| types.records[record].fields.iter().find(|f| f.name == field).expect("a field").ty.clone();
    let name = |ty: Ty| if let Ty::Choice(c) = ty { c.name } else { panic!("{ty:?}") };
    assert_eq!(name(ty("SessionCloseResult", "reset_reason")), "ResetReason");
    assert_eq!(name(ty("FarmStatusResultHeadroomItem", "verdict")), "Verdict");
    assert_eq!(name(ty("ObserveResult", "backend_used")), "Backend");
    assert_eq!(types.choices["Backend"], ["native", "stock"]);
    let state = name(ty("FarmStatusResultQueueItem", "state"));
    assert_eq!((state.as_str(), &types.choices[&state]), ("FarmStatusResultQueueItemState", &vec!["waiting".into(), "booting".into()]));
    // Alternatives that are each one string are one set.
    let merged = union(vec![
        Ty::Choice(Choice { name: "A".into(), values: vec!["x".into()] }),
        Ty::Choice(Choice { name: "A".into(), values: vec!["y".into()] }),
    ]);
    assert_eq!(merged, Ty::Choice(Choice { name: "A".into(), values: vec!["x".into(), "y".into()] }));
    for (shared, ..) in SHARED {
        assert!(
            types.choices.contains_key(*shared),
            "no result has the values of SHARED's `{shared}` any more: update it, or its Go type is gone"
        );
    }
}

#[test]
fn a_field_that_can_be_missing_or_null_says_whether_that_differs() {
    let types = Types::read();
    let absent = |record: &str, field: &str| types.records[record].fields.iter().find(|f| f.name == field).map(|f| f.absent);
    for (record, field, says) in ABSENT_DIFFERS {
        assert_eq!(
            absent(record, field),
            Some(Absent::Differs(says)),
            "ABSENT_DIFFERS names `{record}.{field}`, which isn't both optional and nullable"
        );
    }
    assert_eq!(absent("SettingsResult", "value"), Some(Absent::SameAsNull));
    assert_eq!(absent("SettingsResult", "count"), Some(Absent::No));
}
