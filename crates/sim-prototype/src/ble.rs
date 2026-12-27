//! A host's simulated Bluetooth Low Energy events (`ble.adapter`, `ble.notification`, `ble.connection`;
//! #4095), checked before they reach a device. `PrototypeBleEvents.kt` and `.swift` are the twins that
//! read them there: all three replay `testdata/prototype-spec/ble/events.json` and refuse with the same
//! words. What only the device knows (which peripherals there are) is checked there.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use crate::contract::contract;

const PROPERTIES: [&str; 5] = ["read", "write", "write_no_response", "notify", "indicate"];
const MAX_ID: usize = 64;
const MAX_NAME_BYTES: usize = 29;

type Checked<T = ()> = Result<T, String>;

fn limit(name: &str) -> usize {
    contract().limits.count(&format!("MAX_PROTOTYPE_BLE_{name}"))
}

/// Whether `ble.*` event `event` takes `data`. Any other module's event passes.
pub(crate) fn check_event(event: &str, data: &Map<String, Value>) -> Checked {
    match event {
        "ble.adapter" => adapter(data),
        "ble.notification" => {
            takes(data, event, &["characteristic", "device", "value"])?;
            id(data.get("device"), "device")?;
            uuid(data.get("characteristic"), "characteristic")?;
            bytes(data.get("value"), "value")
        }
        "ble.connection" => {
            takes(data, event, &["connection", "device"])?;
            id(data.get("device"), "device")?;
            match data.get("connection").and_then(Value::as_str) {
                Some("disconnected") => Ok(()),
                _ => Err("connection must be disconnected".into()),
            }
        }
        _ => Ok(()),
    }
}

fn adapter(data: &Map<String, Value>) -> Checked {
    takes(data, "ble.adapter", &["peripherals", "state"])?;
    if data.get("state").is_some_and(|s| !matches!(s.as_str(), Some("on" | "off" | "unauthorized"))) {
        return Err("state must be on, off or unauthorized".into());
    }
    let mut seen = BTreeSet::new();
    items(data.get("peripherals"), "peripherals", limit("PERIPHERALS"), |value, path| peripheral(value, path, &mut seen))
}

fn peripheral(value: &Value, path: &str, seen: &mut BTreeSet<String>) -> Checked {
    let fields = object(value, path)?;
    takes(fields, path, &["connectable", "id", "name", "rssi", "services"])?;
    let id = id(fields.get("id"), &format!("{path}.id"))?;
    if !seen.insert(id) {
        return Err(format!("{path}.id is given twice"));
    }
    if !fields.get("name").and_then(Value::as_str).is_some_and(|n| (1..=MAX_NAME_BYTES).contains(&n.len())) {
        return Err(format!("{path}.name must be 1 to {MAX_NAME_BYTES} bytes"));
    }
    let whole = |v: &Value| v.as_f64().is_some_and(|n| n.fract() == 0.0 && (-127.0..=20.0).contains(&n));
    if fields.get("rssi").is_some_and(|v| !whole(v)) {
        return Err(format!("{path}.rssi must be a whole number from -127 to 20"));
    }
    if fields.get("connectable").is_some_and(|v| !v.is_boolean()) {
        return Err(format!("{path}.connectable must be true or false"));
    }
    let (mut services, mut characteristics) = (BTreeSet::new(), BTreeSet::new());
    items(fields.get("services"), &format!("{path}.services"), limit("SERVICES"), |value, path| {
        service(value, path, &mut services, &mut characteristics)
    })
}

fn service(value: &Value, path: &str, services: &mut BTreeSet<String>, characteristics: &mut BTreeSet<String>) -> Checked {
    let fields = object(value, path)?;
    takes(fields, path, &["characteristics", "uuid"])?;
    once(fields, path, services)?;
    items(fields.get("characteristics"), &format!("{path}.characteristics"), limit("CHARACTERISTICS"), |value, path| {
        characteristic(value, path, characteristics)
    })
}

fn characteristic(value: &Value, path: &str, seen: &mut BTreeSet<String>) -> Checked {
    let fields = object(value, path)?;
    takes(fields, path, &["properties", "uuid", "value"])?;
    once(fields, path, seen)?;
    let known = |v: &Value| v.as_str().is_some_and(|p| PROPERTIES.contains(&p));
    if !fields.get("properties").and_then(Value::as_array).is_some_and(|p| !p.is_empty() && p.iter().all(known)) {
        return Err(format!("{path}.properties must name some of {}", PROPERTIES.join(", ")));
    }
    if fields.contains_key("value") { bytes(fields.get("value"), &format!("{path}.value")) } else { Ok(()) }
}

/// `uuid` of `fields`, which nothing in `seen` has yet.
fn once(fields: &Map<String, Value>, path: &str, seen: &mut BTreeSet<String>) -> Checked {
    let uuid = uuid(fields.get("uuid"), &format!("{path}.uuid"))?;
    if seen.insert(uuid) { Ok(()) } else { Err(format!("{path}.uuid is given twice")) }
}

fn id(value: Option<&Value>, path: &str) -> Checked<String> {
    let text = value.and_then(Value::as_str).filter(|t| (1..=MAX_ID).contains(&t.encode_utf16().count()));
    text.map(str::to_owned).ok_or_else(|| format!("{path} must be 1 to {MAX_ID} characters"))
}

/// All 128 bits of the UUID, in lower case.
fn uuid(value: Option<&Value>, path: &str) -> Checked<String> {
    let text = value.and_then(Value::as_str).filter(|t| contract().pattern_matches("bleUuid", t));
    let text = text.ok_or_else(|| format!("{path} must be a UUID of 4 or 8 hex digits, or 8-4-4-4-12"))?.to_ascii_lowercase();
    Ok(if text.len() <= 8 { format!("{text:0>8}-0000-1000-8000-00805f9b34fb") } else { text })
}

fn bytes(value: Option<&Value>, path: &str) -> Checked {
    let most = limit("VALUE_BYTES");
    let hex = |t: &str| t.len().is_multiple_of(2) && t.len() / 2 <= most && t.bytes().all(|b| b.is_ascii_hexdigit());
    if value.and_then(Value::as_str).is_some_and(hex) { Ok(()) } else { Err(format!("{path} must be hex, at most {most} bytes")) }
}

fn items(value: Option<&Value>, path: &str, most: usize, mut check: impl FnMut(&Value, &str) -> Checked) -> Checked {
    let Some(value) = value else { return Ok(()) };
    let list = value.as_array().filter(|l| l.len() <= most).ok_or_else(|| format!("{path} must be a list of at most {most}"))?;
    list.iter().enumerate().try_for_each(|(i, item)| check(item, &format!("{path}[{i}]")))
}

fn object<'a>(value: &'a Value, path: &str) -> Checked<&'a Map<String, Value>> {
    value.as_object().ok_or_else(|| format!("{path} must be an object"))
}

fn takes(fields: &Map<String, Value>, path: &str, known: &[&str]) -> Checked {
    let mut unknown: Vec<&str> = fields.keys().map(String::as_str).filter(|k| !known.contains(k)).collect();
    unknown.sort_unstable();
    if unknown.is_empty() { Ok(()) } else { Err(format!("{path} has no {}; it takes {}", unknown.join(", "), known.join(", "))) }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn fixture(text: &str, key: &str) -> Vec<Value> {
        serde_json::from_str::<Value>(text).unwrap()[key].as_array().unwrap().clone()
    }

    #[test]
    fn shared_events_are_taken_or_refused_with_the_same_words() {
        let cases = fixture(include_str!("../testdata/prototype-spec/ble/events.json"), "cases");
        for case in &cases {
            let refused = check_event(case["event"].as_str().unwrap(), case["data"].as_object().unwrap()).err();
            assert_eq!(refused.as_deref(), case["error"].as_str(), "{}", case["name"]);
        }
        assert!(cases.len() > 40);
    }

    /// The simulator the scripts drive is on the device; its events must be ones this lets through.
    #[test]
    fn shared_scripts_use_events_the_host_sends() {
        for script in fixture(include_str!("../testdata/prototype-spec/ble/simulator.json"), "scripts") {
            for step in script["steps"].as_array().unwrap() {
                let Some(event) = step["simulate"].as_str() else { continue };
                if let Err(e) = check_event(event, step["data"].as_object().unwrap()) {
                    assert_eq!(step["refused"].as_str(), Some(e.as_str()), "{}", script["name"]);
                }
            }
        }
    }
}
