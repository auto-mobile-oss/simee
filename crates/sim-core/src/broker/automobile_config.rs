//! AutoMobile's session broker operator configuration (`AUTOMOBILE_SESSION_BROKER_CONFIG`) as
//! simee's broker settings (docs/design/session-broker.md "Migration").
//!
//! [`from_automobile_host_config`] parses the JSON as strictly as AutoMobile's schema does
//! (`hostConfig.ts`: unknown keys, wrong types, out-of-range numbers and the cross-field rules
//! are refused with the field named) and returns the requirement [`Defaults`] (per platform, since
//! AutoMobile may configure one), the `broker_config` limits, the `pool_set` calls for iOS and
//! Android reuse, and every key it does not convert with the reason. Hardware named by
//! `{namespace, value}` resolves through the [`Catalog`]; a name nothing matches is refused. Pure:
//! the caller reads the file.
//!
//! Decisions:
//! - `defaults.android` may be absent, so [`HostDefaults`] holds an `Option` per platform and
//!   [`HostDefaults::into_defaults`] refuses, naming the missing block, when simee's [`Defaults`]
//!   (both platforms) is wanted. Nothing is invented.
//! - `idlePoolCap` is a host-wide cap on idle devices; a pool's `max` counts every member, in use
//!   included, so pools get no `max` and a cap above 0 is listed as unconverted. A cap of 0 keeps
//!   nothing, so no pool is set.
//! - Hardware defaults resolve as AutoMobile's `findUnique` does on each request: an archetype
//!   listed twice, an archetype whose `modelType` has no `modelTypes` entry, or a `modelType` listed
//!   twice fails every request for that archetype there, so it is refused here. A `modelTypes`
//!   entry no archetype uses is never resolved there; it is listed as unconverted, not resolved.
//! - Reuse modes pick where a pool's ladder starts (`reset`): iOS `erase` and Android `snapshot`
//!   restore the baseline; iOS `keep-booted` and Android `keep-booted` revert the journal, with
//!   the baseline as their `snapshot` / `erase` fallback; iOS `minimal` starts at `clean_apps`.
//!   A `destroy` fallback (or Android keep-booted with none) skips the baseline in AutoMobile and
//!   simee's ladder has no way to; it is listed as unconverted.
//! - `androidIdleTtlMs` is `idle_ttl_s`, rounded up to whole seconds. Without it (and always on
//!   iOS) AutoMobile keeps an idle device until it is evicted; a pool has no such setting, so it
//!   takes `pool_set`'s default and the difference is listed as unconverted.
//! - `max_uses` follows what the N-th release does in AutoMobile: iOS `minimal` and Android
//!   keep-booted without the snapshot fallback destroy the device, which is simee's retirement;
//!   iOS `erase` and Android `snapshot` have no limit (`0`). iOS keep-booted erases and keeps the
//!   device, and Android keep-booted with the snapshot fallback restores it; simee retires it
//!   instead, which is listed as unconverted.

use serde_json::{Map, Value};

use super::disposition::Rung;
use super::requirement::{Catalog, Defaults, OsDefault, OsSpec, PlatformDefaults, Refusal, Requirement};
use crate::form_factor::FormFactor;
use crate::platform::Platform;

#[cfg(test)]
mod tests;

/// `Number.MAX_SAFE_INTEGER`, the bound of every AutoMobile cap.
const MAX_SAFE: u64 = (1 << 53) - 1;
/// `MAX_SETTIMEOUT_DELAY_MS`, the bound of `androidResetTimeoutMs`.
const MAX_SETTIMEOUT_MS: u64 = 2_147_483_647;
/// `MIN_AVD_RAM_MB`, the floor of an Android profile's `memoryMb`.
const MIN_AVD_RAM_MB: u64 = 2048;
const IOS_KEEP_BOOTED_MAX_USES: u64 = 10;
const IOS_MINIMAL_MAX_USES: u64 = 5;
const ANDROID_KEEP_BOOTED_MAX_USES: u64 = 20;

/// One platform's converted defaults and the policy version AutoMobile gave them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlatformPolicy {
    pub policy_version: String,
    pub defaults: PlatformDefaults,
}

/// The defaults of the platforms the config names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostDefaults {
    pub ios: Option<PlatformPolicy>,
    pub android: Option<PlatformPolicy>,
}

impl HostDefaults {
    /// simee's [`Defaults`], which needs both platforms: a missing block is refused by name.
    /// Both policy versions equal stay as they are; otherwise they are joined `ios=…;android=…`.
    pub fn into_defaults(self) -> Result<Defaults, Refusal> {
        let ios =
            self.ios.ok_or_else(|| Refusal::invalid("defaults.ios is missing: simee's defaults need both platforms", "defaults.ios"))?;
        let android = self
            .android
            .ok_or_else(|| Refusal::invalid("defaults.android is missing: simee's defaults need both platforms", "defaults.android"))?;
        let policy_version = if ios.policy_version == android.policy_version {
            ios.policy_version
        } else {
            format!("ios={};android={}", ios.policy_version, android.policy_version)
        };
        Ok(Defaults { policy_version, ios: ios.defaults, android: android.defaults })
    }
}

/// `broker_config`'s `limits`; `None` leaves the setting alone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BrokerLimits {
    /// `sessionCap`.
    pub session_cap: Option<u64>,
    /// `totalDeviceCap`.
    pub device_cap: Option<u64>,
    /// `maxConcurrentResetBoots`.
    pub reset_boots: Option<u64>,
}

/// One `pool_set` call; a `None` takes the method's default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolSet {
    pub name: String,
    pub requirements: Vec<Requirement>,
    pub max: Option<u64>,
    pub idle_ttl_s: Option<u64>,
    pub reset: Rung,
    pub max_uses: Option<u64>,
}

/// A key (a dotted path) that did not convert, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unconverted {
    pub key: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Converted {
    pub defaults: HostDefaults,
    pub limits: BrokerLimits,
    pub pools: Vec<PoolSet>,
    pub unconverted: Vec<Unconverted>,
}

type Obj = Map<String, Value>;

fn invalid(message: impl Into<String>, field: &str) -> Refusal {
    Refusal::invalid(message, field)
}

fn object<'a>(value: &'a Value, field: &str) -> Result<&'a Obj, Refusal> {
    value.as_object().ok_or_else(|| invalid(format!("{field} must be an object"), field))
}

/// Refuses a key outside `allowed`.
fn only(map: &Obj, allowed: &[&str], field: &str) -> Result<(), Refusal> {
    match map.keys().find(|k| !allowed.contains(&k.as_str())) {
        None => Ok(()),
        Some(k) => Err(invalid(format!("unrecognized key {k:?} in {field}"), &join(field, k))),
    }
}

fn join(field: &str, key: &str) -> String {
    if field.is_empty() { key.to_owned() } else { format!("{field}.{key}") }
}

fn required<'a>(map: &'a Obj, key: &str, field: &str) -> Result<&'a Value, Refusal> {
    map.get(key).ok_or_else(|| invalid(format!("{} is required", join(field, key)), &join(field, key)))
}

fn string<'a>(map: &'a Obj, key: &str, field: &str) -> Result<&'a str, Refusal> {
    let at = join(field, key);
    match required(map, key, field)?.as_str() {
        Some(s) if !s.is_empty() => Ok(s),
        _ => Err(invalid(format!("{at} must be a non-empty string"), &at)),
    }
}

fn one_of<'a>(map: &'a Obj, key: &str, field: &str, allowed: &[&str]) -> Result<&'a str, Refusal> {
    let at = join(field, key);
    match required(map, key, field)?.as_str() {
        Some(s) if allowed.contains(&s) => Ok(s),
        _ => Err(invalid(format!("{at} must be one of {}", allowed.join(", ")), &at)),
    }
}

fn boolean(map: &Obj, key: &str) -> Result<bool, Refusal> {
    match map.get(key) {
        None => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(invalid(format!("{key} must be true or false"), key)),
    }
}

/// An integer in `min..=max`; JSON `600000.0` is the integer JavaScript reads it as.
fn integer(value: &Value, field: &str, min: u64, max: u64) -> Result<u64, Refusal> {
    let n = value.as_u64().or_else(|| value.as_f64().filter(|f| f.fract() == 0.0 && *f >= 0.0 && *f <= MAX_SAFE as f64).map(|f| f as u64));
    match n {
        Some(n) if (min..=max).contains(&n) => Ok(n),
        _ => Err(invalid(format!("{field} must be a whole number from {min} to {max}"), field)),
    }
}

fn optional_integer(map: &Obj, key: &str, min: u64, max: u64) -> Result<Option<u64>, Refusal> {
    map.get(key).map(|v| integer(v, key, min, max)).transpose()
}

/// A dotted version, `27.2`.
fn version(map: &Obj, key: &str, field: &str) -> Result<String, Refusal> {
    let at = join(field, key);
    let s = string(map, key, field)?;
    if s.split('.').all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())) {
        Ok(s.to_owned())
    } else {
        Err(invalid(format!("{at} must be a dotted version such as 27.2"), &at))
    }
}

fn os_selector(value: &Value, field: &str) -> Result<OsSpec, Refusal> {
    let map = object(value, field)?;
    match one_of(map, "kind", field, &["exact", "major", "minimum"])? {
        "exact" => {
            only(map, &["kind", "version"], field)?;
            Ok(OsSpec::Exact(version(map, "version", field)?))
        }
        "minimum" => {
            only(map, &["kind", "version"], field)?;
            Ok(OsSpec::Minimum(version(map, "version", field)?))
        }
        _ => {
            only(map, &["kind", "major"], field)?;
            let at = join(field, "major");
            Ok(OsSpec::Major(integer(required(map, "major", field)?, &at, 1, MAX_SAFE)?))
        }
    }
}

/// `{selector, preferredVersion}` read from `map`; the caller checks the other keys.
fn os_default(map: &Obj, field: &str) -> Result<OsDefault, Refusal> {
    let selector = os_selector(required(map, "selector", field)?, &join(field, "selector"))?;
    Ok(OsDefault { selector, preferred: version(map, "preferredVersion", field)? })
}

/// A `modelType`, kept as the validated JSON so two can be compared.
pub(super) fn model_type(value: &Value, field: &str) -> Result<Value, Refusal> {
    let map = object(value, field)?;
    match one_of(map, "family", field, &["iphone", "ipad", "duo"])? {
        "iphone" => {
            only(map, &["family", "variant"], field)?;
            one_of(map, "variant", field, &["standard", "pro", "pro-max", "air"])?;
        }
        "ipad" => {
            only(map, &["family", "variant", "sizeInches"], field)?;
            one_of(map, "variant", field, &["standard", "mini", "air", "pro"])?;
            if let Some(size) = map.get("sizeInches") {
                let at = join(field, "sizeInches");
                let ok = size.as_str().is_some_and(|s| {
                    let (whole, frac) = s.split_once('.').map_or((s, None), |(w, f)| (w, Some(f)));
                    let digits = |d: &str| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit());
                    digits(whole) && frac.is_none_or(digits)
                });
                if !ok {
                    return Err(invalid(format!("{at} must be a number such as 11 or 12.9"), &at));
                }
            }
        }
        _ => {
            only(map, &["family", "variant"], field)?;
            one_of(map, "variant", field, &["duo"])?;
        }
    }
    Ok(value.clone())
}

fn array<'a>(map: &'a Obj, key: &str, field: &str) -> Result<&'a Vec<Value>, Refusal> {
    let at = join(field, key);
    required(map, key, field)?.as_array().ok_or_else(|| invalid(format!("{at} must be an array"), &at))
}

fn policy_version(map: &Obj, field: &str) -> Result<String, Refusal> {
    Ok(string(map, "policyVersion", field)?.to_owned())
}

fn form_factor(archetype: &str) -> FormFactor {
    match archetype {
        "tablet" => FormFactor::Tablet,
        "duo" | "foldable" => FormFactor::Foldable,
        _ => FormFactor::Phone,
    }
}

fn insert_once(
    hardware: &mut std::collections::BTreeMap<FormFactor, String>,
    archetype: &str,
    value: String,
    field: &str,
) -> Result<(), Refusal> {
    if hardware.insert(form_factor(archetype), value).is_some() {
        return Err(invalid(format!("{field} lists the {archetype:?} archetype more than once"), field));
    }
    Ok(())
}

/// The device type a `{namespace, value}` model names, through the catalog.
fn resolve_model(catalog: &Catalog, model: &Obj, field: &str) -> Result<String, Refusal> {
    only(model, &["namespace", "value"], field)?;
    let namespace = one_of(model, "namespace", field, &["product-model", "simulator-device-type", "alias"])?;
    let value = string(model, "value", field)?;
    let current = catalog.device_types.iter().filter(|d| d.current);
    let mut found: Vec<&str> = match namespace {
        "product-model" => current.filter(|d| d.model_identifier.as_deref() == Some(value)).map(|d| d.id.as_str()).collect(),
        "simulator-device-type" => current.filter(|d| d.id == value).map(|d| d.id.as_str()).collect(),
        _ => current.filter(|d| d.aliases.iter().any(|a| a == value)).map(|d| d.id.as_str()).collect(),
    };
    found.dedup();
    match found.as_slice() {
        [one] => Ok((*one).to_owned()),
        [] => Err(Refusal::unsupported(format!("{field}: no current simulator device type matches {namespace} {value:?}"), Some(field))),
        many => Err(Refusal::unsupported(
            format!("{field}: {namespace} {value:?} matches several device types ({})", many.join(", ")),
            Some(field),
        )),
    }
}

fn ios_defaults(value: &Value, catalog: &Catalog, unconverted: &mut Vec<Unconverted>) -> Result<PlatformPolicy, Refusal> {
    let field = "defaults.ios";
    let map = object(value, field)?;
    only(map, &["platform", "policyVersion", "hardware", "os"], field)?;
    one_of(map, "platform", field, &["ios"])?;
    let policy_version = policy_version(map, field)?;

    let hw_field = "defaults.ios.hardware";
    let hw = object(required(map, "hardware", field)?, hw_field)?;
    only(hw, &["omitted", "archetypes", "modelTypes"], hw_field)?;
    let omitted = form_factor(one_of(hw, "omitted", hw_field, &["phone", "tablet", "duo"])?);
    let mut classified = Vec::new();
    for (i, entry) in array(hw, "archetypes", hw_field)?.iter().enumerate() {
        let at = format!("{hw_field}.archetypes[{i}]");
        let e = object(entry, &at)?;
        only(e, &["archetype", "modelType"], &at)?;
        let archetype = one_of(e, "archetype", &at, &["phone", "tablet", "duo"])?;
        classified.push((archetype, model_type(required(e, "modelType", &at)?, &join(&at, "modelType"))?, at));
    }
    let mut models = Vec::new();
    for (i, entry) in array(hw, "modelTypes", hw_field)?.iter().enumerate() {
        let at = format!("{hw_field}.modelTypes[{i}]");
        let e = object(entry, &at)?;
        only(e, &["modelType", "model"], &at)?;
        let kind = model_type(required(e, "modelType", &at)?, &join(&at, "modelType"))?;
        let model_at = join(&at, "model");
        let model = object(required(e, "model", &at)?, &model_at)?;
        only(model, &["namespace", "value"], &model_at)?;
        one_of(model, "namespace", &model_at, &["product-model", "simulator-device-type", "alias"])?;
        string(model, "value", &model_at)?;
        models.push((kind, model, model_at, at));
    }
    let mut hardware = std::collections::BTreeMap::new();
    let mut used = vec![false; models.len()];
    for (archetype, kind, at) in &classified {
        let mut matching = models.iter().enumerate().filter(|(_, (k, ..))| k == kind);
        let Some((i, (_, model, model_at, _))) = matching.next() else {
            return Err(invalid(format!("{at}: its modelType has no entry in {hw_field}.modelTypes"), &join(at, "modelType")));
        };
        if matching.next().is_some() {
            return Err(invalid(
                format!("{at}: its modelType has more than one entry in {hw_field}.modelTypes"),
                &join(hw_field, "modelTypes"),
            ));
        }
        used[i] = true;
        insert_once(&mut hardware, archetype, resolve_model(catalog, model, model_at)?, &join(hw_field, "archetypes"))?;
    }
    for (_, _, _, at) in models.iter().zip(&used).filter(|(_, u)| !**u).map(|(m, _)| m) {
        unconverted.push(Unconverted {
            key: at.clone(),
            reason: "no archetype uses this modelType; simee's defaults map archetypes to device types".into(),
        });
    }

    let os_field = "defaults.ios.os";
    let os_map = object(required(map, "os", field)?, os_field)?;
    only(os_map, &["selector", "preferredVersion", "archetypes"], os_field)?;
    let os = os_default(os_map, os_field)?;
    let mut os_by_form_factor = std::collections::BTreeMap::new();
    if let Some(list) = os_map.get("archetypes") {
        let list_at = join(os_field, "archetypes");
        let list = list.as_array().ok_or_else(|| invalid(format!("{list_at} must be an array"), &list_at))?;
        for (i, entry) in list.iter().enumerate() {
            let at = format!("{list_at}[{i}]");
            let e = object(entry, &at)?;
            only(e, &["archetype", "selector", "preferredVersion"], &at)?;
            let archetype = one_of(e, "archetype", &at, &["phone", "tablet", "duo"])?;
            if os_by_form_factor.insert(form_factor(archetype), os_default(e, &at)?).is_some() {
                return Err(invalid("defaults.ios.os.archetypes must list each archetype at most once", &list_at));
            }
        }
    }
    Ok(PlatformPolicy { policy_version, defaults: PlatformDefaults { form_factor: omitted, hardware, os, os_by_form_factor } })
}

fn android_defaults(value: &Value, unconverted: &mut Vec<Unconverted>) -> Result<PlatformPolicy, Refusal> {
    let field = "defaults.android";
    let map = object(value, field)?;
    only(map, &["platform", "policyVersion", "hardware", "os"], field)?;
    one_of(map, "platform", field, &["android"])?;
    let policy_version = policy_version(map, field)?;

    let hw_field = "defaults.android.hardware";
    let hw = object(required(map, "hardware", field)?, hw_field)?;
    only(hw, &["omitted", "profiles"], hw_field)?;
    let omitted = form_factor(one_of(hw, "omitted", hw_field, &["phone", "tablet", "foldable"])?);
    let mut hardware = std::collections::BTreeMap::new();
    for (i, entry) in array(hw, "profiles", hw_field)?.iter().enumerate() {
        let at = format!("{hw_field}.profiles[{i}]");
        let e = object(entry, &at)?;
        only(e, &["archetype", "profileId", "memoryMb"], &at)?;
        let archetype = one_of(e, "archetype", &at, &["phone", "tablet", "foldable"])?;
        let profile = string(e, "profileId", &at)?.to_owned();
        if let Some(mb) = e.get("memoryMb") {
            let key = join(&at, "memoryMb");
            integer(mb, &key, MIN_AVD_RAM_MB, MAX_SAFE)?;
            unconverted.push(Unconverted {
                key,
                reason: "simee's defaults name a profile, not its memory; set the AVD's RAM on the profile".into(),
            });
        }
        insert_once(&mut hardware, archetype, profile, &join(hw_field, "profiles"))?;
    }

    let os_field = "defaults.android.os";
    let os_map = object(required(map, "os", field)?, os_field)?;
    only(os_map, &["selector", "preferredVersion"], os_field)?;
    let os = os_default(os_map, os_field)?;
    Ok(PlatformPolicy {
        policy_version,
        defaults: PlatformDefaults { form_factor: omitted, hardware, os, os_by_form_factor: Default::default() },
    })
}

/// AutoMobile's `iosReusePolicy`, after its defaults.
enum IosReuse {
    Off,
    Erase,
    KeepBooted { max_uses: u64, fallback_destroy: bool },
    Minimal { max_uses: u64 },
}

fn ios_reuse(value: &Value) -> Result<IosReuse, Refusal> {
    let field = "reuse";
    let outer = object(value, field)?;
    only(outer, &["ios"], field)?;
    let ios_at = "reuse.ios";
    let map = object(required(outer, "ios", field)?, ios_at)?;
    let max_uses = |default: u64| -> Result<u64, Refusal> {
        map.get("maxUses").map(|v| integer(v, "reuse.ios.maxUses", 1, MAX_SAFE)).transpose().map(|n| n.unwrap_or(default))
    };
    let fallback = |allowed: &[&str]| -> Result<Option<String>, Refusal> {
        match map.get("fallback") {
            None => Ok(None),
            Some(_) => one_of(map, "fallback", ios_at, allowed).map(|s| Some(s.to_owned())),
        }
    };
    match one_of(map, "mode", ios_at, &["off", "erase", "keep-booted", "minimal"])? {
        "off" => {
            only(map, &["mode"], ios_at)?;
            Ok(IosReuse::Off)
        }
        "erase" => {
            only(map, &["mode", "maxUses", "fallback"], ios_at)?;
            fallback(&["erase"])?;
            // Validated, but it does nothing in erase mode.
            max_uses(0)?;
            Ok(IosReuse::Erase)
        }
        "keep-booted" => {
            only(map, &["mode", "maxUses", "fallback"], ios_at)?;
            let fallback_destroy = fallback(&["erase", "destroy"])?.as_deref() == Some("destroy");
            Ok(IosReuse::KeepBooted { max_uses: max_uses(IOS_KEEP_BOOTED_MAX_USES)?, fallback_destroy })
        }
        _ => {
            only(map, &["mode", "maxUses"], ios_at)?;
            Ok(IosReuse::Minimal { max_uses: max_uses(IOS_MINIMAL_MAX_USES)? })
        }
    }
}

/// `capabilities`: an empty object; the retired `iosDuo` is dropped, as AutoMobile does.
fn capabilities(value: &Value, unconverted: &mut Vec<Unconverted>) -> Result<(), Refusal> {
    let map = object(value, "capabilities")?;
    only(map, &["iosDuo"], "capabilities")?;
    if map.contains_key("iosDuo") {
        unconverted.push(Unconverted {
            key: "capabilities.iosDuo".into(),
            reason: "retired in AutoMobile and ignored there; Duo support follows the installed hardware".into(),
        });
    }
    Ok(())
}

/// Reads AutoMobile's operator configuration. Refuses, naming the field, what AutoMobile's schema
/// refuses and a hardware reference the `catalog` cannot resolve.
pub fn from_automobile_host_config(value: &Value, catalog: &Catalog) -> Result<Converted, Refusal> {
    let top = object(value, "config")?;
    only(
        top,
        &[
            "contractVersion",
            "limits",
            "defaults",
            "androidProfileArchetypes",
            "iosClassifications",
            "reuseCleanDevices",
            "reuseAndroidCleanDevices",
            "androidResetMode",
            "androidResetTimeoutMs",
            "androidKeepBootedMaxUses",
            "androidKeepBootedFallback",
            "androidIdleTtlMs",
            "reuse",
            "capabilities",
        ],
        "",
    )?;
    integer(required(top, "contractVersion", "")?, "contractVersion", 1, 1)
        .map_err(|_| invalid("contractVersion must be 1", "contractVersion"))?;
    let mut unconverted = Vec::new();

    let limits_map = object(required(top, "limits", "")?, "limits")?;
    only(limits_map, &["totalDeviceCap", "sessionCap", "idlePoolCap", "maxConcurrentResetBoots"], "limits")?;
    let cap = |key: &str, min: u64| limits_map.get(key).map(|v| integer(v, &join("limits", key), min, MAX_SAFE)).transpose();
    let limits = BrokerLimits {
        session_cap: cap("sessionCap", 0)?,
        device_cap: cap("totalDeviceCap", 0)?,
        reset_boots: cap("maxConcurrentResetBoots", 1)?,
    };
    let idle_pool_cap = cap("idlePoolCap", 0)?;

    let defaults_map = object(required(top, "defaults", "")?, "defaults")?;
    only(defaults_map, &["ios", "android"], "defaults")?;
    let ios = defaults_map.get("ios").map(|v| ios_defaults(v, catalog, &mut unconverted)).transpose()?;
    let android = defaults_map.get("android").map(|v| android_defaults(v, &mut unconverted)).transpose()?;

    match top.get("androidProfileArchetypes") {
        None => {}
        Some(v) => {
            let map = object(v, "androidProfileArchetypes")?;
            for (profile, archetype) in map {
                let at = join("androidProfileArchetypes", profile);
                if !matches!(archetype.as_str(), Some("phone" | "tablet" | "foldable")) {
                    return Err(invalid(format!("{at} must be one of phone, tablet, foldable"), &at));
                }
            }
            if !map.is_empty() {
                unconverted.push(Unconverted {
                    key: "androidProfileArchetypes".into(),
                    reason: "simee classifies AVD profiles in its catalog (AvdProfile.form_factor), not in this config".into(),
                });
            }
        }
    }
    if let Some(v) = top.get("iosClassifications") {
        let list = v.as_array().ok_or_else(|| invalid("iosClassifications must be an array", "iosClassifications"))?;
        for (i, entry) in list.iter().enumerate() {
            let at = format!("iosClassifications[{i}]");
            let e = object(entry, &at)?;
            only(e, &["simulatorDeviceTypeIdentifier", "modelType", "aliases"], &at)?;
            string(e, "simulatorDeviceTypeIdentifier", &at)?;
            model_type(required(e, "modelType", &at)?, &join(&at, "modelType"))?;
            if let Some(aliases) = e.get("aliases") {
                let alias_at = join(&at, "aliases");
                let ok = aliases.as_array().is_some_and(|a| a.iter().all(|s| s.as_str().is_some_and(|s| !s.is_empty())));
                if !ok {
                    return Err(invalid(format!("{alias_at} must be an array of non-empty strings"), &alias_at));
                }
            }
        }
        if !list.is_empty() {
            unconverted.push(Unconverted {
                key: "iosClassifications".into(),
                reason: "simee classifies simulator device types in its catalog (DeviceType.form_factor), not in this config".into(),
            });
        }
    }

    let reuse_clean = boolean(top, "reuseCleanDevices")?;
    let reuse_android = boolean(top, "reuseAndroidCleanDevices")?;
    let reset_mode = match top.get("androidResetMode") {
        None => None,
        Some(_) => Some(one_of(top, "androidResetMode", "", &["snapshot", "keep-booted"])?),
    };
    let reset_timeout = optional_integer(top, "androidResetTimeoutMs", 1, MAX_SETTIMEOUT_MS)?;
    let keep_max_uses = optional_integer(top, "androidKeepBootedMaxUses", 1, MAX_SAFE)?;
    let keep_fallback = match top.get("androidKeepBootedFallback") {
        None => None,
        Some(_) => Some(one_of(top, "androidKeepBootedFallback", "", &["snapshot", "destroy"])?),
    };
    let idle_ttl_ms = match top.get("androidIdleTtlMs") {
        None => None,
        Some(v) => Some(
            integer(v, "androidIdleTtlMs", 1, MAX_SAFE)
                .map_err(|_| invalid("androidIdleTtlMs must be a positive whole number of milliseconds", "androidIdleTtlMs"))?,
        ),
    };
    let reuse = top.get("reuse").map(ios_reuse).transpose()?;
    if let Some(v) = top.get("capabilities") {
        capabilities(v, &mut unconverted)?;
    }

    if ios.is_none() && android.is_none() {
        return Err(invalid("At least one platform must have an explicit default policy", "defaults"));
    }
    if reset_mode.is_some() && !(reuse_android && android.is_some()) {
        return Err(invalid("Android reset mode requires Android defaults and reuseAndroidCleanDevices", "androidResetMode"));
    }
    if (keep_max_uses.is_some() || keep_fallback.is_some()) && reset_mode != Some("keep-booted") {
        let key = if keep_max_uses.is_some() { "androidKeepBootedMaxUses" } else { "androidKeepBootedFallback" };
        return Err(invalid("Android keep-booted keys require keep-booted mode", key));
    }
    if idle_ttl_ms.is_some() && reset_mode.is_none() {
        return Err(invalid(
            "androidIdleTtlMs requires androidResetMode; without a reset mode no Android device is pooled",
            "androidIdleTtlMs",
        ));
    }
    if reset_timeout.is_some()
        && !(reset_mode == Some("snapshot") || (reset_mode == Some("keep-booted") && keep_fallback == Some("snapshot")))
    {
        return Err(invalid("androidResetTimeoutMs requires snapshot mode or keep-booted snapshot fallback", "androidResetTimeoutMs"));
    }
    if reuse_clean && reuse.as_ref().is_some_and(|r| !matches!(r, IosReuse::Erase)) {
        return Err(invalid(
            "reuseCleanDevices: true selects iOS erase; remove it to select minimal, keep-booted or off",
            "reuseCleanDevices",
        ));
    }
    if ios.is_none() && reuse.as_ref().is_some_and(|r| !matches!(r, IosReuse::Off)) {
        return Err(invalid("iOS reuse requires an explicit defaults.ios policy", "reuse.ios"));
    }

    let mut pools = Vec::new();
    // A cap of 0 keeps no idle device, so there is nothing to pool.
    let pooled = idle_pool_cap != Some(0);
    let ios_policy = if ios.is_none() {
        IosReuse::Off
    } else {
        match reuse {
            Some(r) => r,
            None if reuse_clean => IosReuse::Erase,
            None => IosReuse::Off,
        }
    };
    if reuse_clean {
        let reason = if ios.is_some() {
            "the legacy flag for reuse.ios erase; its effect is the iOS pool_set"
        } else {
            "inert in AutoMobile without defaults.ios: no iOS device is pooled"
        };
        unconverted.push(Unconverted { key: "reuseCleanDevices".into(), reason: reason.into() });
    }
    let mut pool = |platform: Platform, name: &str, reset: Rung, max_uses: Option<u64>, idle_ttl_s: Option<u64>| {
        pools.push(PoolSet { name: name.into(), requirements: vec![Requirement::new(platform)], max: None, idle_ttl_s, reset, max_uses });
    };
    if let Some(cap) = idle_pool_cap.filter(|n| *n > 0) {
        unconverted.push(Unconverted {
            key: "limits.idlePoolCap".into(),
            reason: format!("a host-wide cap of {cap} idle devices; a pool's max counts its members in use too, so pools get no max"),
        });
    }
    let ios_pooled = pooled && !matches!(ios_policy, IosReuse::Off);
    match ios_policy {
        IosReuse::Off => {}
        _ if !pooled => unconverted.push(Unconverted {
            key: "limits.idlePoolCap".into(),
            reason: "0 keeps no idle iOS simulator, so no pool_set is made for iOS reuse".into(),
        }),
        IosReuse::Erase => pool(Platform::Ios, "automobile-ios", Rung::Baseline, Some(0), None),
        IosReuse::KeepBooted { max_uses, fallback_destroy } => {
            if fallback_destroy {
                unconverted.push(Unconverted {
                    key: "reuse.ios.fallback".into(),
                    reason: "destroy skips the baseline restore on a failed clean; simee's ladder tries baseline before destroy".into(),
                });
            }
            unconverted.push(Unconverted {
                key: "reuse.ios.maxUses".into(),
                reason: format!(
                    "AutoMobile erases the simulator once every {max_uses} releases and keeps it; simee's max_uses retires it and a new one replaces it"
                ),
            });
            pool(Platform::Ios, "automobile-ios", Rung::Journal, Some(max_uses), None);
        }
        IosReuse::Minimal { max_uses } => {
            unconverted.push(Unconverted {
                key: "reuse.ios.mode".into(),
                reason: "minimal destroys the simulator when a step fails; simee's ladder tries baseline first".into(),
            });
            pool(Platform::Ios, "automobile-ios", Rung::CleanApps, Some(max_uses), None);
        }
    }
    if ios_pooled {
        unconverted.push(Unconverted {
            key: "reuse.ios".into(),
            reason: "AutoMobile keeps an idle simulator until it is evicted; the pool reaps it after pool_set's default idle_ttl_s".into(),
        });
    }
    if reuse_android {
        match reset_mode {
            None => unconverted.push(Unconverted {
                key: "reuseAndroidCleanDevices".into(),
                reason: "without androidResetMode no Android device is pooled".into(),
            }),
            Some(_) if !pooled => unconverted.push(Unconverted {
                key: "limits.idlePoolCap".into(),
                reason: "0 keeps no idle Android device, so no pool_set is made for Android reuse".into(),
            }),
            Some(mode) => {
                let ttl = idle_ttl_ms.map(|ms| ms.div_ceil(1000));
                if ttl.is_none() {
                    unconverted.push(Unconverted {
                        key: "androidIdleTtlMs".into(),
                        reason: "omitted, AutoMobile keeps an idle device until it is evicted; the pool reaps it after pool_set's default idle_ttl_s".into(),
                    });
                }
                if mode == "snapshot" {
                    pool(Platform::Android, "automobile-android", Rung::Baseline, Some(0), ttl);
                } else {
                    let max_uses = keep_max_uses.unwrap_or(ANDROID_KEEP_BOOTED_MAX_USES);
                    if keep_fallback != Some("snapshot") {
                        unconverted.push(Unconverted {
                            key: "androidKeepBootedFallback".into(),
                            reason: "without the snapshot fallback AutoMobile destroys a device it cannot clean; simee's ladder tries baseline before destroy".into(),
                        });
                    } else {
                        unconverted.push(Unconverted {
                            key: "androidKeepBootedMaxUses".into(),
                            reason: format!(
                                "AutoMobile restores the snapshot once every {max_uses} releases and keeps the device; simee's max_uses retires it and a new one replaces it"
                            ),
                        });
                    }
                    pool(Platform::Android, "automobile-android", Rung::Journal, Some(max_uses), ttl);
                }
            }
        }
    }
    if reset_timeout.is_some() {
        unconverted.push(Unconverted {
            key: "androidResetTimeoutMs".into(),
            reason: "a pool has no per-reset time budget; simee's resets are bounded by their own step deadlines".into(),
        });
    }

    Ok(Converted { defaults: HostDefaults { ios, android }, limits, pools, unconverted })
}
