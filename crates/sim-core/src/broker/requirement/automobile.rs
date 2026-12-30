//! AutoMobile's `SessionDeviceRequirement` (`schemaVersion: 1`) as a simee [`Requirement`].
//!
//! Parsed as strictly as AutoMobile parses it: an explicit selector `kind` everywhere, unknown
//! fields refused. A `model-type` is a hardware family. What simee's model has no spelling for is
//! refused rather than dropped: `deviceProfile` (a simulated OEM effect, not a device choice) and
//! `watchos` specs (a runtime and device type, no version).

use serde_json::{Map, Value};

use super::{Archetype, Hardware, OsSpec, Refusal, Requirement};
use crate::broker::automobile_config::model_type;
use crate::form_factor::FormFactor;
use crate::platform::Platform;

fn object<'a>(value: &'a Value, field: &str) -> Result<&'a Map<String, Value>, Refusal> {
    value.as_object().ok_or_else(|| Refusal::invalid(format!("{field} must be an object"), field))
}

fn only_keys(map: &Map<String, Value>, keys: &[&str], field: &str) -> Result<(), Refusal> {
    let extra: Vec<&str> = map.keys().map(String::as_str).filter(|k| !keys.contains(k)).collect();
    if extra.is_empty() { Ok(()) } else { Err(Refusal::invalid(format!("unexpected field(s) in {field}: {}", extra.join(", ")), field)) }
}

fn kind<'a>(map: &'a Map<String, Value>, field: &str) -> Result<&'a str, Refusal> {
    map.get("kind").and_then(Value::as_str).ok_or_else(|| Refusal::invalid(format!("{field} must have an explicit selector kind"), field))
}

fn string(map: &Map<String, Value>, key: &str, field: &str) -> Result<String, Refusal> {
    match map.get(key).and_then(Value::as_str) {
        Some(s) if !s.is_empty() => Ok(s.to_owned()),
        _ => Err(Refusal::invalid(format!("{field}.{key} must be a non-empty string"), &format!("{field}.{key}"))),
    }
}

fn hardware(platform: Platform, value: Option<&Value>) -> Result<Option<Hardware>, Refusal> {
    let value = value.ok_or_else(|| Refusal::invalid("hardware must have an explicit selector kind", "hardware"))?;
    let map = object(value, "hardware")?;
    match (kind(map, "hardware")?, platform) {
        ("omitted", _) => {
            only_keys(map, &["kind"], "hardware")?;
            Ok(None)
        }
        ("archetype", _) => {
            only_keys(map, &["kind", "archetype"], "hardware")?;
            let name = string(map, "archetype", "hardware")?;
            let ff = match (platform, name.as_str()) {
                (Platform::Ios, "phone") => FormFactor::Phone,
                (Platform::Ios, "tablet") => FormFactor::Tablet,
                (Platform::Ios, "duo") | (Platform::Android, "foldable") => FormFactor::Foldable,
                (Platform::Android, "phone") => FormFactor::Phone,
                (Platform::Android, "tablet") => FormFactor::Tablet,
                _ => {
                    return Err(Refusal::invalid(
                        format!("unsupported {} hardware archetype {name:?}", platform.label()),
                        "hardware.archetype",
                    ));
                }
            };
            Ok(Some(Hardware::Archetype(Archetype(ff))))
        }
        ("exact-model", Platform::Ios) => {
            only_keys(map, &["kind", "model"], "hardware")?;
            let model = object(map.get("model").unwrap_or(&Value::Null), "hardware.model")?;
            only_keys(model, &["namespace", "value"], "hardware.model")?;
            if !matches!(model.get("namespace").and_then(Value::as_str), Some("product-model" | "simulator-device-type" | "alias")) {
                return Err(Refusal::invalid(
                    "hardware.model.namespace must be product-model, simulator-device-type or alias",
                    "hardware.model.namespace",
                ));
            }
            // The catalog resolves the name whichever namespace it came from.
            Ok(Some(Hardware::Exact(string(model, "value", "hardware.model")?)))
        }
        ("exact-profile", Platform::Android) => {
            only_keys(map, &["kind", "profileId"], "hardware")?;
            Ok(Some(Hardware::Exact(string(map, "profileId", "hardware")?)))
        }
        ("model-type", Platform::Ios) => {
            only_keys(map, &["kind", "modelType"], "hardware")?;
            Ok(Some(Hardware::Family(family(&model_type(map.get("modelType").unwrap_or(&Value::Null), "hardware.modelType")?))))
        }
        (other, _) => Err(Refusal::invalid(format!("unsupported {} hardware selector {other:?}", platform.label()), "hardware.kind")),
    }
}

/// The family ([`super::families`]) a checked `modelType` {family, variant, sizeInches?} names.
fn family(model: &Value) -> String {
    let text = |key: &str| model[key].as_str().unwrap_or_default();
    let line = match (text("family"), text("variant")) {
        ("ipad", "standard") => "iPad",
        ("ipad", "mini") => "iPad mini",
        ("ipad", "air") => "iPad Air",
        ("ipad", _) => "iPad Pro",
        ("duo", _) => "iPhone Duo",
        (_, "pro") => "iPhone Pro",
        (_, "pro-max") => "iPhone Pro Max",
        (_, "air") => "iPhone Air",
        _ => "iPhone",
    };
    match text("sizeInches") {
        "" => line.to_owned(),
        size => format!("{line} {size}-inch"),
    }
}

fn os(value: Option<&Value>) -> Result<Option<OsSpec>, Refusal> {
    let value = value.ok_or_else(|| Refusal::invalid("os must have an explicit selector kind", "os"))?;
    let map = object(value, "os")?;
    let spec = match kind(map, "os")? {
        "omitted" => {
            only_keys(map, &["kind"], "os")?;
            return Ok(None);
        }
        "major" => {
            only_keys(map, &["kind", "major"], "os")?;
            match map.get("major").and_then(Value::as_u64) {
                Some(m) => OsSpec::Major(m),
                None => return Err(Refusal::invalid("os.major must be a positive integer", "os.major")),
            }
        }
        k @ ("exact" | "minimum") => {
            only_keys(map, &["kind", "version"], "os")?;
            let version =
                map.get("version").and_then(Value::as_str).ok_or_else(|| Refusal::invalid("os.version must be a string", "os.version"))?;
            if k == "exact" { OsSpec::Exact(version.to_owned()) } else { OsSpec::Minimum(version.to_owned()) }
        }
        other => return Err(Refusal::invalid(format!("unsupported OS selector {other:?}"), "os.kind")),
    };
    // Validate the spelling now; the original (`27.0.0`) is kept, as AutoMobile keeps it.
    spec.canonical().map_err(|e| Refusal::invalid(e.message, e.field.as_deref().unwrap_or("os")))?;
    Ok(Some(spec))
}

/// Converts AutoMobile's `SessionDeviceRequirement` to a simee [`Requirement`]. An archetype
/// names the form factor too (`duo` is the iOS foldable).
pub fn from_automobile_v1(value: &Value) -> Result<Requirement, Refusal> {
    let map = object(value, "requirement")?;
    let platform = map.get("platform").and_then(Value::as_str);
    let allowed: &[&str] = match platform {
        Some("android") => &["schemaVersion", "platform", "hardware", "os", "deviceProfile"],
        Some("watchos") => &["schemaVersion", "platform", "spec"],
        _ => &["schemaVersion", "platform", "hardware", "os"],
    };
    only_keys(map, allowed, "requirement")?;
    if map.get("schemaVersion").and_then(Value::as_u64) != Some(1) {
        return Err(Refusal::invalid("schemaVersion must be 1", "schemaVersion"));
    }
    let platform = match platform {
        Some("ios") => Platform::Ios,
        Some("android") => Platform::Android,
        Some("watchos") => {
            return Err(Refusal::unsupported(
                "a watchos spec names a runtime and device type, not a version; use platform ios with form_factor watch",
                Some("platform"),
            ));
        }
        _ => return Err(Refusal::invalid("platform must be ios, android or watchos", "platform")),
    };
    let hardware = hardware(platform, map.get("hardware"))?;
    let os = os(map.get("os"))?;
    if map.contains_key("deviceProfile") {
        return Err(Refusal::invalid(
            "deviceProfile (a simulated OEM profile) is not part of a simee requirement: it never selects a device",
            "deviceProfile",
        ));
    }
    let form_factor = match &hardware {
        Some(Hardware::Archetype(a)) => Some(a.0),
        _ => None,
    };
    Ok(Requirement { form_factor, hardware, os, ..Requirement::new(platform) })
}
