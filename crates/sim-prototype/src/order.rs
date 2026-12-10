//! Authored member order. `serde_json` objects iterate sorted, AutoMobile's in the order the spec
//! was written, and a check that reports the first of several errors in one object depends on it.
//! Turning on the `preserve_order` feature would reorder every JSON object the other crates of the
//! workspace write, so the order is kept on the side: when a check needs it, the spec text is read
//! once more into the member names of each object, by the path the checks report.

use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use std::collections::HashMap;
use std::fmt;

/// The member names of each object in authored order, by the path of the object (`root`,
/// `root.children[0].semantics`, `root.screens["home"]`): the paths `strings.rs` scans.
pub(crate) type KeyOrder = HashMap<String, Vec<String>>;

/// A JSON document keeping the order of each object's members.
enum Ordered {
    Object(Vec<(String, Ordered)>),
    Array(Vec<Ordered>),
    Scalar,
}

impl<'de> Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Reader;
        impl<'de> Visitor<'de> for Reader {
            type Value = Ordered;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("JSON")
            }

            fn visit_bool<E>(self, _: bool) -> Result<Ordered, E> {
                Ok(Ordered::Scalar)
            }

            fn visit_i64<E>(self, _: i64) -> Result<Ordered, E> {
                Ok(Ordered::Scalar)
            }

            fn visit_u64<E>(self, _: u64) -> Result<Ordered, E> {
                Ok(Ordered::Scalar)
            }

            fn visit_f64<E>(self, _: f64) -> Result<Ordered, E> {
                Ok(Ordered::Scalar)
            }

            fn visit_str<E>(self, _: &str) -> Result<Ordered, E> {
                Ok(Ordered::Scalar)
            }

            fn visit_unit<E>(self) -> Result<Ordered, E> {
                Ok(Ordered::Scalar)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Ordered, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Ordered::Array(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered, A::Error> {
                let mut members = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    members.push((key, map.next_value()?));
                }
                Ok(Ordered::Object(members))
            }
        }
        deserializer.deserialize_any(Reader)
    }
}

fn collect(value: &Ordered, path: &str, order: &mut KeyOrder) {
    match value {
        Ordered::Object(members) => {
            order.insert(path.to_owned(), members.iter().map(|(key, _)| key.clone()).collect());
            for (key, member) in members {
                // The scan never enters opaque members (`data`, payloads), so no table entries there.
                if crate::strings::OPAQUE.contains(&key.as_str()) {
                    continue;
                }
                let at = if path.ends_with(".screens") {
                    format!("{path}[{}]", crate::json::stringify(&serde_json::Value::String(key.clone())))
                } else {
                    format!("{path}.{key}")
                };
                collect(member, &at, order);
            }
        }
        Ordered::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                collect(item, &format!("{path}[{index}]"), order);
            }
        }
        Ordered::Scalar => {}
    }
}

/// The order table of the `root` of a spec's JSON text; empty when the text does not read (the
/// caller falls back to sorted members). The text has already passed strict decoding.
pub(crate) fn key_order(text: &str) -> KeyOrder {
    let mut order = KeyOrder::new();
    let source = text.strip_prefix('\u{feff}').unwrap_or(text);
    if let Ok(Ordered::Object(members)) = serde_json::from_str::<Ordered>(source)
        && let Some((_, root)) = members.iter().find(|(key, _)| key == "root")
    {
        collect(root, "root", &mut order);
    }
    order
}
