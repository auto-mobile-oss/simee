//! A device requirement: what a client needs, never which device (docs/design/session-broker.md
//! "Requirement"). `{platform, form_factor?, sub_platform?, hardware?, os?, capabilities?, apps?, state?}`.
//!
//! [`normalize`] fills omitted fields from the host's [`Defaults`] and records which it defaulted
//! ([`Provenance`]); the result has a canonical JSON encoding and a [`Normalized::digest`], which
//! names the requirement's default pool. [`resolve`](resolve::resolve) turns a normalized
//! requirement into the exact device type and runtime a new device would be made from, and
//! [`Normalized::matches`] tests an existing device's [`DeviceProfile`]. [`from_automobile_v1`]
//! reads AutoMobile's `SessionDeviceRequirement`. Pure: the [`Catalog`] is a snapshot the caller
//! fills.

mod automobile;
mod capability;
mod catalog;
mod family;
mod provision;
mod resolve;
mod version;

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Digest as _;

pub use automobile::from_automobile_v1;
pub use capability::{Capability, REAL_PUSH_IOS};
pub use catalog::{AvdProfile, Catalog, DeviceType, Runtime, SystemImage};
pub use family::{families, find_family};
pub use provision::{Provision, api_of, find_type, provision, release, runtime_satisfies, runtimes_for};
pub use resolve::{Compatibility, HardwareBy, OsBy, Resolved, resolve};
pub use version::{Precision, Version, compare};

use crate::form_factor::{FormFactor, Kind};
use crate::platform::{AppleOs, Platform, SubPlatform};

/// Why a requirement was refused. None is retryable: the same request fails the same way until the
/// request, the host's defaults or the installed catalog changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    InvalidRequirement,
    UnsupportedHardware,
    MissingRuntime,
    RuntimeIncompatible,
}

impl Code {
    pub const ALL: [Code; 4] = [Code::InvalidRequirement, Code::UnsupportedHardware, Code::MissingRuntime, Code::RuntimeIncompatible];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequirement => "invalid_requirement",
            Self::UnsupportedHardware => "unsupported_hardware",
            Self::MissingRuntime => "missing_runtime",
            Self::RuntimeIncompatible => "runtime_incompatible",
        }
    }

    pub fn retryable(self) -> bool {
        false
    }
}

/// A refusal: the code, what to change, and the request field it is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: Code,
    pub message: String,
    pub field: Option<String>,
}

impl Refusal {
    fn new(code: Code, message: impl Into<String>, field: Option<&str>) -> Refusal {
        Refusal { code, message: message.into(), field: field.map(str::to_owned) }
    }

    pub(crate) fn invalid(message: impl Into<String>, field: &str) -> Refusal {
        Refusal::new(Code::InvalidRequirement, message, Some(field))
    }

    pub(crate) fn unsupported(message: impl Into<String>, field: Option<&str>) -> Refusal {
        Refusal::new(Code::UnsupportedHardware, message, field)
    }

    pub(crate) fn missing_runtime(message: impl Into<String>, field: Option<&str>) -> Refusal {
        Refusal::new(Code::MissingRuntime, message, field)
    }

    pub(crate) fn incompatible(message: impl Into<String>) -> Refusal {
        Refusal::new(Code::RuntimeIncompatible, message, None)
    }

    pub fn retryable(&self) -> bool {
        self.code.retryable()
    }

    /// The error body an API answers with: `{code, message, retryable, field?}`.
    pub fn to_json(&self) -> Value {
        let mut v = json!({"code": self.code.as_str(), "message": self.message, "retryable": self.retryable()});
        if let Some(field) = &self.field {
            v["field"] = json!(field);
        }
        v
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for Refusal {}

/// A form factor named as an archetype. `duo` is the iOS foldable's other name (the iPhone Duo).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Archetype(pub FormFactor);

impl Serialize for Archetype {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.0.as_str())
    }
}

impl<'de> Deserialize<'de> for Archetype {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        let ff = if s.eq_ignore_ascii_case("duo") { Some(FormFactor::Foldable) } else { FormFactor::parse(&s) };
        ff.map(Archetype).ok_or_else(|| serde::de::Error::custom(format!("unknown archetype {s:?}")))
    }
}

/// Which hardware: one device type or AVD profile by name, any generation of a family, or any device of a form factor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Hardware {
    /// A simulator device type (its identifier, product model or alias) or an AVD profile id.
    Exact(String),
    /// Any device type or profile of a family ([`families`]), such as `iPad mini` (#5566).
    Family(String),
    Archetype(Archetype),
}

/// Which OS release: exactly one, any of a major, or at least one. Versions are dotted numbers. On
/// Android an image's API level may say it instead (#5466).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OsSpec {
    Exact(String),
    Major(u64),
    Minimum(String),
    #[serde(rename = "api_level")]
    ApiLevel(u64),
    /// At least this level; a new device gets the lowest installed one that is.
    #[serde(rename = "api_level_min")]
    ApiLevelMin(u64),
}

/// The request as a client writes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirement {
    pub platform: Platform,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form_factor: Option<FormFactor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_platform: Option<SubPlatform>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hardware: Option<Hardware>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<OsSpec>,
    /// What the device's image or runtime has to offer (#5634).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<Capability>,
    /// Installed after acquisition; not part of the digest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apps: Vec<String>,
    /// A baseline (a golden or snapshot) the device starts from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

impl Requirement {
    pub fn new(platform: Platform) -> Requirement {
        Requirement {
            platform,
            form_factor: None,
            sub_platform: None,
            hardware: None,
            os: None,
            capabilities: Vec::new(),
            apps: Vec::new(),
            state: None,
        }
    }

    /// Whether a device of `runtime` on a host that runs `host_abi` has every capability asked for.
    pub fn capable(&self, runtime: &str, host_abi: &str) -> bool {
        self.capabilities.iter().all(|c| c.met(self.platform, runtime, host_abi))
    }

    /// Reads a request body; a malformed one is `invalid_requirement`.
    pub fn from_json(value: &Value) -> Result<Requirement, Refusal> {
        let request: Requirement = serde_json::from_value(value.clone()).map_err(|e| {
            let text = e.to_string();
            // The field a request can't do without, named as the caller writes it (#4205).
            if text.starts_with("missing field `platform`") {
                return Refusal::invalid(
                    "requirements needs a `platform` (android or ios), and may add form_factor, hardware, os, capabilities, apps and state",
                    "platform",
                );
            }
            Refusal::invalid(format!("requirement: {text}"), "requirement")
        })?;
        request.os.as_ref().map_or(Ok(()), |os| os.check(request.platform))?;
        Ok(request)
    }
}

/// The OS predicate for omitted `os`, and the release a new device prefers among those satisfying
/// any predicate. Never "the newest installed".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OsDefault {
    pub selector: OsSpec,
    pub preferred: String,
}

/// One platform's defaults.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformDefaults {
    /// The form factor of a request that names neither a form factor nor hardware.
    pub form_factor: FormFactor,
    /// The exact device type or profile a new device of each form factor is made from.
    pub hardware: BTreeMap<FormFactor, String>,
    pub os: OsDefault,
    /// Overrides `os` for omitted-OS requests of one form factor (a foldable that needs a newer OS).
    #[serde(default)]
    pub os_by_form_factor: BTreeMap<FormFactor, OsDefault>,
}

/// The host's defaults (`broker_config`'s `defaults`), versioned so a stored requirement says
/// which it was normalized under.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Defaults {
    pub policy_version: String,
    pub ios: PlatformDefaults,
    pub android: PlatformDefaults,
}

impl Defaults {
    pub fn platform(&self, platform: Platform) -> &PlatformDefaults {
        match platform {
            Platform::Ios => &self.ios,
            Platform::Android => &self.android,
        }
    }
}

impl PlatformDefaults {
    /// The OS default for an omitted `os` on `form_factor`, validated: its preferred release must
    /// satisfy its predicate.
    fn os_for(&self, form_factor: FormFactor) -> Result<(OsSpec, Option<FormFactor>), Refusal> {
        let (policy, by) = match self.os_by_form_factor.get(&form_factor) {
            Some(p) => (p, Some(form_factor)),
            None => (&self.os, None),
        };
        let selector = policy.selector.canonical().map_err(|e| Refusal::invalid(format!("defaults.os: {}", e.message), "defaults.os"))?;
        if !selector.matches(&policy.preferred) {
            return Err(Refusal::invalid(
                format!("defaults.os preferred release {:?} does not satisfy {:?}", policy.preferred, selector),
                "defaults.os",
            ));
        }
        Ok((selector, by))
    }
}

/// A field the host's defaults filled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Defaulted {
    FormFactor,
    Hardware,
    Os,
}

/// What a normalized requirement was made from, stored beside it (never part of its digest).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    pub policy_version: String,
    pub catalog_revision: String,
    pub defaulted: Vec<Defaulted>,
    /// Set when an omitted OS took the `os_by_form_factor` entry for this form factor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_default_form_factor: Option<FormFactor>,
}

/// A requirement with every field effective: the kind validated, hardware and OS never omitted,
/// an exact hardware name made canonical, versions in canonical spelling.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Normalized {
    pub platform: Platform,
    pub form_factor: FormFactor,
    pub sub_platform: SubPlatform,
    pub hardware: Hardware,
    pub os: OsSpec,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<Capability>,
    pub apps: Vec<String>,
    pub state: Option<String>,
    pub provenance: Provenance,
}

/// The sub-platform's form factor when a request names only that (`tvos` is a TV).
fn form_factor_of(platform: Platform, sub: SubPlatform) -> Option<FormFactor> {
    FormFactor::ALL.into_iter().find(|ff| Kind::new(platform, *ff).is_ok_and(|k| k.sub_platform == sub))
}

/// Normalizes a request with the host's defaults against a catalog snapshot.
pub fn normalize(request: &Requirement, defaults: &Defaults, catalog: &Catalog) -> Result<Normalized, Refusal> {
    let platform = request.platform;
    let host = defaults.platform(platform);
    if defaults.policy_version.is_empty() {
        return Err(Refusal::invalid("defaults.policy_version must be non-empty", "defaults.policy_version"));
    }
    if let Some(sub) = request.sub_platform
        && sub.platform() != platform
    {
        return Err(Refusal::invalid(format!("sub_platform {} is not a {} platform", sub.as_str(), platform.label()), "sub_platform"));
    }
    let mut defaulted = Vec::new();
    // The hardware first: a name carries its own form factor.
    let exact = match &request.hardware {
        Some(Hardware::Exact(name)) => {
            let (id, ff) = catalog.find_hardware(platform, name)?;
            Some((Hardware::Exact(id), ff))
        }
        Some(Hardware::Family(name)) => {
            let (id, ff) = catalog.newest_in_family(platform, name)?;
            Some((Hardware::Family(find_family(platform, &id, name).unwrap_or_else(|| name.clone())), ff))
        }
        _ => None,
    };
    let named = request.form_factor.or(match &request.hardware {
        Some(Hardware::Archetype(a)) => Some(a.0),
        _ => exact.as_ref().map(|(_, ff)| *ff),
    });
    let form_factor = match named.or_else(|| request.sub_platform.and_then(|s| form_factor_of(platform, s))) {
        Some(ff) => ff,
        None => {
            defaulted.push(Defaulted::FormFactor);
            host.form_factor
        }
    };
    if let Some((Hardware::Exact(name) | Hardware::Family(name), ff)) = &exact
        && *ff != form_factor
    {
        return Err(Refusal::invalid(format!("hardware {name:?} is a {}, not a {}", ff.as_str(), form_factor.as_str()), "form_factor"));
    }
    if let Some(Hardware::Archetype(a)) = &request.hardware
        && a.0 != form_factor
    {
        return Err(Refusal::invalid(
            format!("hardware archetype {} contradicts form_factor {}", a.0.as_str(), form_factor.as_str()),
            "hardware.archetype",
        ));
    }
    let kind = Kind::new(platform, form_factor).map_err(|e| Refusal::invalid(e.to_string(), "form_factor"))?;
    if let Some(sub) = request.sub_platform
        && sub != kind.sub_platform
    {
        let (ff, on) = (form_factor.as_str(), platform.label());
        return Err(Refusal::invalid(
            format!("{ff} is not a {} device: a {ff} on {on} is {}", sub.label(), kind.sub_platform.label()),
            "sub_platform",
        ));
    }
    let hardware = match (&request.hardware, exact) {
        (_, Some((hardware, _))) => hardware,
        (Some(h), None) => h.clone(),
        (None, None) => {
            defaulted.push(Defaulted::Hardware);
            Hardware::Archetype(Archetype(form_factor))
        }
    };
    let (os, os_default_form_factor) = match &request.os {
        Some(os) => {
            os.check(platform)?;
            (os.canonical()?, None)
        }
        None => {
            defaulted.push(Defaulted::Os);
            host.os_for(form_factor)?
        }
    };
    let mut apps = request.apps.clone();
    if apps.iter().any(String::is_empty) {
        return Err(Refusal::invalid("apps must be non-empty bundle or package ids", "apps"));
    }
    apps.sort();
    apps.dedup();
    if request.state.as_deref() == Some("") {
        return Err(Refusal::invalid("state must name a baseline", "state"));
    }
    let mut capabilities = request.capabilities.clone();
    capabilities.sort();
    capabilities.dedup();
    Ok(Normalized {
        platform,
        form_factor,
        sub_platform: kind.sub_platform,
        hardware,
        os,
        capabilities,
        apps,
        state: request.state.clone(),
        provenance: Provenance {
            policy_version: defaults.policy_version.clone(),
            catalog_revision: catalog.revision.clone(),
            defaulted,
            os_default_form_factor,
        },
    })
}

impl Normalized {
    /// Whether `runtime` has every capability asked for, on the host `catalog` describes.
    fn capable(&self, runtime: &str, catalog: &Catalog) -> bool {
        let abi = catalog.host_abis.first().map_or("", String::as_str);
        self.capabilities.iter().all(|c| c.met(self.platform, runtime, abi))
    }

    /// The canonical JSON a digest is taken over: what the device must be, with object keys
    /// sorted. Provenance is left out (two spellings of one requirement share a digest) and so
    /// are `apps` (installed after acquisition, so they must not split a pool). `capabilities` are
    /// in it only when there are any, so a requirement without them keeps the digest it had.
    pub fn canonical_json(&self) -> String {
        let mut value = json!({
            "platform": self.platform,
            "form_factor": self.form_factor,
            "sub_platform": self.sub_platform,
            "hardware": self.hardware,
            "os": self.os,
            "state": self.state,
        });
        if !self.capabilities.is_empty() {
            value["capabilities"] = json!(self.capabilities);
        }
        let mut out = String::new();
        write_canonical(&value, &mut out);
        out
    }

    /// SHA-256 of [`Normalized::canonical_json`], lowercase hex: the default pool's name.
    pub fn digest(&self) -> String {
        sha2::Sha256::digest(self.canonical_json().as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Whether a device's profile satisfies this requirement. Stale or unknown metadata never
    /// does; display names are not consulted.
    pub fn matches(&self, device: &DeviceProfile) -> Match {
        use Mismatch as M;
        if device.platform != self.platform {
            return Match::Mismatch(M::Platform);
        }
        if !device.current {
            return Match::Mismatch(M::StaleMetadata);
        }
        if self.capabilities.iter().any(|c| !device.capabilities.contains(c)) {
            return Match::Mismatch(M::Capability);
        }
        match &self.hardware {
            Hardware::Exact(id) => match &device.hardware {
                None => return Match::Mismatch(M::UnknownHardwareMetadata),
                Some(h) if h != id => return Match::Mismatch(M::Hardware),
                Some(_) => {}
            },
            Hardware::Family(name) => match &device.hardware {
                None => return Match::Mismatch(M::UnknownHardwareMetadata),
                Some(h) if find_family(self.platform, h, name).is_none() => return Match::Mismatch(M::Hardware),
                Some(_) => {}
            },
            Hardware::Archetype(a) => match device.form_factor {
                None => return Match::Mismatch(M::UnknownHardwareMetadata),
                Some(ff) if ff != a.0 => return Match::Mismatch(M::Hardware),
                Some(_) => {}
            },
        }
        if matches!(self.os, OsSpec::ApiLevel(_) | OsSpec::ApiLevelMin(_)) {
            return match device.api_level.and_then(|api| self.os.matches_api(api)) {
                None => Match::Mismatch(M::UnknownOsMetadata),
                Some(false) => Match::Mismatch(M::Os),
                Some(true) => Match::Match,
            };
        }
        let Some(version) = device.os_version.as_deref().filter(|v| Version::parse(v, "v").is_ok()) else {
            return Match::Mismatch(M::UnknownOsMetadata);
        };
        let ok = match self.platform {
            Platform::Android => match device.precision {
                None => return Match::Mismatch(M::UnknownOsMetadata),
                Some(p) => self.os.matches_evidence(version, p),
            },
            Platform::Ios => self.os.matches(version),
        };
        if ok { Match::Match } else { Match::Mismatch(M::Os) }
    }
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                write_canonical(&map[k], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// What a device reports about itself, for [`Normalized::matches`]. [`DeviceProfile::new`] starts
/// with nothing known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceProfile {
    pub platform: Platform,
    pub form_factor: Option<FormFactor>,
    /// The metadata is current (not stale).
    pub current: bool,
    /// The canonical device type or AVD profile id it was made from.
    pub hardware: Option<String>,
    pub os_version: Option<String>,
    /// Android only: how much of `os_version` its image proves.
    pub precision: Option<Precision>,
    /// Android only: its image's API level.
    pub api_level: Option<u64>,
    /// Those it is known to have ([`Capability::met`]).
    pub capabilities: Vec<Capability>,
}

impl DeviceProfile {
    pub fn new(platform: Platform) -> DeviceProfile {
        DeviceProfile {
            platform,
            form_factor: None,
            current: true,
            hardware: None,
            os_version: None,
            precision: None,
            api_level: None,
            capabilities: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Match {
    Match,
    Mismatch(Mismatch),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mismatch {
    Platform,
    StaleMetadata,
    UnknownHardwareMetadata,
    UnknownOsMetadata,
    Hardware,
    Os,
    Capability,
}

/// The sub-platforms a runtime of `sub` serves: iPads and CarPlay run iOS runtimes.
pub(crate) fn runtime_family(sub: SubPlatform) -> SubPlatform {
    match sub {
        SubPlatform::Apple(AppleOs::IpadOs | AppleOs::CarPlay) => SubPlatform::Apple(AppleOs::Ios),
        other => other,
    }
}

#[cfg(test)]
mod tests;
