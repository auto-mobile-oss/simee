//! The shared prototype spec contract (`contract/prototype-spec-contract.json`): the rule tree
//! every validator walks, its limits and the regex patterns its string rules name.

use fancy_regex::Regex;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

const CONTRACT_JSON: &str = include_str!("../contract/prototype-spec-contract.json");

/// One field of an `object` rule.
#[derive(Debug)]
pub struct Field {
    pub rule: Rule,
    pub optional: bool,
}

/// A node of the contract's rule tree. `kind` selects the walker; the other members are the
/// kind's parameters, absent when the contract does not set them.
#[derive(Debug, Default)]
pub struct Rule {
    pub kind: String,
    pub name: Option<String>,
    pub fields: BTreeMap<String, Field>,
    pub variants: BTreeMap<String, Rule>,
    pub item: Option<Box<Rule>>,
    pub options: Vec<Rule>,
    pub values: Vec<Value>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub max_limit: Option<String>,
    pub integer: bool,
    pub unique: bool,
    pub nonblank: bool,
    pub empty: bool,
    pub pattern: Option<String>,
    pub max_bytes: Option<f64>,
    pub max_entries: Option<usize>,
    pub min_entries: Option<usize>,
    pub key_pattern: Option<String>,
    pub prefer_matching_fields: bool,
    pub exactly_one: Vec<String>,
    pub exactly_one_at_object: bool,
    pub at_most_one: Vec<String>,
    pub at_least_one: bool,
    pub binding: bool,
    pub exclusive: Vec<String>,
    pub dependents: BTreeMap<String, Vec<String>>,
    pub optional_dependent_groups: Vec<String>,
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

fn flag(map: &Map<String, Value>, key: &str) -> bool {
    map.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn count(map: &Map<String, Value>, key: &str) -> Option<usize> {
    map.get(key).and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok())
}

impl Rule {
    fn parse(value: &Value) -> Rule {
        let Some(map) = value.as_object() else {
            return Rule::default();
        };
        let rules = |key: &str| -> BTreeMap<String, Rule> {
            map.get(key)
                .and_then(Value::as_object)
                .map(|m| m.iter().map(|(k, v)| (k.clone(), Rule::parse(v))).collect())
                .unwrap_or_default()
        };
        Rule {
            kind: map.get("kind").and_then(Value::as_str).unwrap_or_default().to_owned(),
            name: map.get("name").and_then(Value::as_str).map(str::to_owned),
            fields: map
                .get("fields")
                .and_then(Value::as_object)
                .map(|fields| {
                    fields
                        .iter()
                        .map(|(key, field)| {
                            let rule = field.get("rule").map(Rule::parse).unwrap_or_default();
                            (key.clone(), Field { rule, optional: flag_of(field, "optional") })
                        })
                        .collect()
                })
                .unwrap_or_default(),
            variants: rules("variants"),
            item: map.get("item").map(|item| Box::new(Rule::parse(item))),
            options: map.get("options").and_then(Value::as_array).map(|items| items.iter().map(Rule::parse).collect()).unwrap_or_default(),
            values: map.get("values").and_then(Value::as_array).cloned().unwrap_or_default(),
            min: map.get("min").and_then(Value::as_f64),
            max: map.get("max").and_then(Value::as_f64),
            max_limit: map.get("maxLimit").and_then(Value::as_str).map(str::to_owned),
            integer: flag(map, "integer"),
            unique: flag(map, "unique"),
            nonblank: flag(map, "nonblank"),
            empty: flag(map, "empty"),
            pattern: map.get("pattern").and_then(Value::as_str).map(str::to_owned),
            max_bytes: map.get("maxBytes").and_then(Value::as_f64),
            max_entries: count(map, "maxEntries"),
            min_entries: count(map, "minEntries"),
            key_pattern: map.get("keyPattern").and_then(Value::as_str).map(str::to_owned),
            prefer_matching_fields: flag(map, "preferMatchingFields"),
            exactly_one: strings(map.get("exactlyOne")),
            exactly_one_at_object: flag(map, "exactlyOneAtObject"),
            at_most_one: strings(map.get("atMostOne")),
            at_least_one: flag(map, "atLeastOne"),
            binding: flag(map, "binding"),
            exclusive: strings(map.get("exclusive")),
            dependents: map
                .get("dependents")
                .and_then(Value::as_object)
                .map(|m| m.iter().map(|(k, v)| (k.clone(), strings(Some(v)))).collect())
                .unwrap_or_default(),
            optional_dependent_groups: strings(map.get("optionalDependentGroups")),
        }
    }
}

fn flag_of(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// The contract's numeric limits (`limits`), by their contract names.
#[derive(Debug, Clone)]
pub struct Limits(HashMap<String, f64>);

impl Limits {
    /// A limit by contract name (`MAX_PROTOTYPE_NODES`); a name the contract lacks is a bug in
    /// this crate, so it reads as zero rather than panicking, and a test pins every name used.
    pub fn get(&self, name: &str) -> f64 {
        self.0.get(name).copied().unwrap_or(0.0)
    }

    pub fn count(&self, name: &str) -> usize {
        self.get(name) as usize
    }
}

/// The parsed contract: definitions, limits, runtime budgets and compiled patterns.
#[derive(Debug)]
pub struct Contract {
    pub definitions: HashMap<String, Rule>,
    pub limits: Limits,
    /// Limits a runtime that advertises `prototype_large_budget_v1` raises.
    pub large_budget: Limits,
    pub patterns: HashMap<String, Regex>,
    pub raw: Value,
}

impl Contract {
    pub fn definition(&self, name: &str) -> Option<&Rule> {
        self.definitions.get(name)
    }

    /// A named pattern from the contract; absent names never match.
    pub fn pattern_matches(&self, name: &str, text: &str) -> bool {
        self.patterns.get(name).is_some_and(|re| re.is_match(text).unwrap_or(false))
    }
}

fn numbers(value: Option<&Value>) -> HashMap<String, f64> {
    value.and_then(Value::as_object).map(|m| m.iter().filter_map(|(k, v)| v.as_f64().map(|n| (k.clone(), n))).collect()).unwrap_or_default()
}

fn load() -> Contract {
    // The contract is committed and tested; a parse failure is a broken checkout, not input.
    let raw: Value = serde_json::from_str(CONTRACT_JSON).unwrap_or(Value::Null);
    let definitions = raw
        .get("definitions")
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), Rule::parse(v))).collect())
        .unwrap_or_default();
    let limits = Limits(numbers(raw.get("limits")));
    let mut large = limits.0.clone();
    large.extend(numbers(raw.get("runtimeBudgets").and_then(|b| b.get("prototype_large_budget_v1"))));
    let patterns = raw
        .get("patterns")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(name, source)| {
                    let source = source.as_str()?;
                    Some((name.clone(), Regex::new(&js_pattern(source)).ok()?))
                })
                .collect()
        })
        .unwrap_or_default();
    Contract { definitions, limits, large_budget: Limits(large), patterns, raw }
}

/// JavaScript's `$` without the multiline flag matches only at the end; the contract spells that
/// `(?![\s\S])`. Pattern syntax is otherwise shared with fancy-regex.
fn js_pattern(source: &str) -> String {
    source.replace(r"(?![\s\S])", r"\z")
}

/// The embedded contract, parsed once.
pub fn contract() -> &'static Contract {
    static CONTRACT: OnceLock<Contract> = OnceLock::new();
    CONTRACT.get_or_init(load)
}
