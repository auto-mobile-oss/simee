//! Resolution: a normalized requirement to the exact hardware and runtime a new device would be
//! made from, against a catalog snapshot. The pool-first question ("does an existing device
//! match?") is [`super::Normalized::matches`]; this answers the miss.

use serde::Serialize;

use super::{Catalog, Defaults, Hardware, Normalized, OsDefault, OsSpec, Precision, Refusal, Version, runtime_family};
use crate::platform::Platform;

/// How the hardware was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HardwareBy {
    /// The request named it.
    Exact,
    /// The newest of the family the request named.
    FamilyNewest,
    /// The host's default for the archetype.
    ArchetypeDefault,
}

/// How the OS release was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OsBy {
    Exact,
    /// The host's preferred release, which satisfies the predicate.
    Preferred,
    HighestSatisfying,
    /// `api_level_min` takes the lowest image that satisfies it.
    LowestSatisfying,
}

/// Whether the catalog proves the device type runs on the runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Compatibility {
    Supported,
    /// No bounds and no supported list: creation is left to attempt the pair.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Resolved {
    /// The device type identifier or AVD profile id.
    pub hardware: String,
    pub hardware_by: HardwareBy,
    /// The steps from the archetype to the exact hardware.
    pub hardware_path: Vec<String>,
    /// The runtime identifier (iOS) or system image package (Android).
    pub runtime: String,
    pub os_version: String,
    pub os_by: OsBy,
    pub compatibility: Compatibility,
    /// Android image facts, for creating the AVD.
    pub api_level: Option<u32>,
    pub abi: Option<String>,
    pub flavor: Option<String>,
    pub precision: Option<Precision>,
}

struct Candidate<'a> {
    version: Version,
    os_version: &'a str,
    id: &'a str,
    /// Tie-break key after the version: lower sorts first.
    rank: String,
}

fn describe(os: &OsSpec) -> String {
    match os {
        OsSpec::Exact(v) => format!("exact {v}"),
        OsSpec::Major(m) => format!("major {m}"),
        OsSpec::Minimum(v) => format!("minimum {v}"),
        OsSpec::ApiLevel(n) => format!("API level {n}"),
        OsSpec::ApiLevelMin(n) => format!("API level {n} or higher"),
    }
}

fn sorted(mut candidates: Vec<Candidate<'_>>) -> Vec<Candidate<'_>> {
    candidates.sort_by(|a, b| b.version.cmp(&a.version).then_with(|| a.rank.cmp(&b.rank)));
    candidates
}

fn pick<'a>(os: &OsSpec, preferred: &str, ordered: &[Candidate<'a>]) -> (usize, OsBy) {
    if matches!(os, OsSpec::Exact(_)) {
        return (0, OsBy::Exact);
    }
    if matches!(os, OsSpec::ApiLevelMin(_)) {
        return (0, OsBy::LowestSatisfying);
    }
    let preferred = Version::parse(preferred, "preferred").ok();
    match ordered.iter().position(|c| Some(&c.version) == preferred.as_ref()) {
        Some(i) => (i, OsBy::Preferred),
        None => (0, OsBy::HighestSatisfying),
    }
}

fn no_runtime(os: &OsSpec, unusable: bool) -> Refusal {
    let why = if unusable { "installed release metadata is stale or incomplete for it" } else { "none is installed" };
    Refusal::missing_runtime(format!("no runtime satisfies os {}: {why}", describe(os)), Some("os"))
}

/// The refusal when runtimes satisfy `os` and none has the capabilities.
fn incapable(n: &Normalized) -> Refusal {
    let needs: Vec<&str> = n.capabilities.iter().map(|c| c.needs(n.platform)).collect();
    Refusal::missing_runtime(
        format!("no installed runtime that satisfies os {} has {}", describe(&n.os), needs.join(" and ")),
        Some("capabilities"),
    )
}

/// Resolves `requirement` to the hardware and runtime a new device is made from.
pub fn resolve(requirement: &Normalized, defaults: &Defaults, catalog: &Catalog) -> Result<Resolved, Refusal> {
    let host = defaults.platform(requirement.platform);
    let (hardware, hardware_by, hardware_path) = match &requirement.hardware {
        Hardware::Exact(id) => {
            // Read the catalog again: the normalized form may be older than this snapshot.
            let (id, _) = catalog.find_hardware(requirement.platform, id)?;
            (id, HardwareBy::Exact, Vec::new())
        }
        Hardware::Family(name) => {
            let (id, _) = catalog.newest_in_family(requirement.platform, name)?;
            let path = vec![name.clone(), id.clone()];
            (id, HardwareBy::FamilyNewest, path)
        }
        Hardware::Archetype(a) => {
            let name = host.hardware.get(&a.0).ok_or_else(|| {
                Refusal::unsupported(
                    format!(
                        "this host has no default {} hardware; configure defaults.{}.hardware.{}",
                        a.0.as_str(),
                        requirement.platform.as_str(),
                        a.0.as_str()
                    ),
                    Some("hardware.archetype"),
                )
            })?;
            let (id, ff) = catalog.find_hardware(requirement.platform, name).map_err(|e| {
                Refusal::unsupported(format!("default {} hardware: {}", a.0.as_str(), e.message), Some("hardware.archetype"))
            })?;
            if ff != a.0 {
                return Err(Refusal::unsupported(
                    format!("default {} hardware {id:?} is a {}", a.0.as_str(), ff.as_str()),
                    Some("hardware.archetype"),
                ));
            }
            let path = vec![a.0.as_str().to_owned(), id.clone()];
            (id, HardwareBy::ArchetypeDefault, path)
        }
    };
    let preferred = |policy: &OsDefault| policy.preferred.clone();
    let preferred = match requirement.provenance.os_default_form_factor {
        Some(ff) => host.os_by_form_factor.get(&ff).map(preferred).unwrap_or_else(|| preferred(&host.os)),
        None => preferred(&host.os),
    };
    match requirement.platform {
        Platform::Ios => resolve_ios(requirement, &preferred, catalog, hardware, hardware_by, hardware_path),
        Platform::Android => resolve_android(requirement, &preferred, catalog, hardware, hardware_by, hardware_path),
    }
}

fn bound(value: &Option<String>, model: &str, label: &str) -> Result<Option<Version>, Refusal> {
    value
        .as_deref()
        .map(|v| {
            Version::parse(v, label)
                .map_err(|_| Refusal::unsupported(format!("device type {model:?} has a malformed {label} runtime version"), None))
        })
        .transpose()
}

fn outside(version: &Version, min: &Option<Version>, max: &Option<Version>) -> bool {
    min.as_ref().is_some_and(|m| version < m) || max.as_ref().is_some_and(|m| version > m)
}

fn resolve_ios(
    n: &Normalized,
    preferred: &str,
    catalog: &Catalog,
    hardware: String,
    hardware_by: HardwareBy,
    hardware_path: Vec<String>,
) -> Result<Resolved, Refusal> {
    let family = runtime_family(n.sub_platform);
    let model = catalog
        .device_type(&hardware)
        .ok_or_else(|| Refusal::unsupported(format!("{hardware:?} is not an installed simulator device type"), None))?;
    let min = bound(&model.min_os, &hardware, "minimum")?;
    let max = bound(&model.max_os, &hardware, "maximum")?;
    let of_family: Vec<_> = catalog.runtimes.iter().filter(|r| r.sub_platform == family && r.installed).collect();
    let usable: Vec<_> = of_family
        .iter()
        .filter(|r| r.current)
        .filter_map(|r| Some((*r, Version::parse(r.os_version.as_deref()?, "runtime").ok()?)))
        .filter(|(_, v)| n.os.matches(&v.canonical()))
        .collect();
    if usable.is_empty() {
        let unusable = of_family.iter().any(|r| !r.current || r.os_version.as_deref().is_none_or(|v| Version::parse(v, "v").is_err()));
        return Err(no_runtime(&n.os, unusable));
    }
    let usable: Vec<_> = usable.into_iter().filter(|(r, _)| n.capable(&r.id, catalog)).collect();
    if usable.is_empty() {
        return Err(incapable(n));
    }
    let omits = |r: &super::Runtime| r.supported_device_types.as_ref().is_some_and(|l| !l.contains(&hardware));
    let mut chosen = usable;
    if !matches!(n.os, OsSpec::Exact(_)) {
        // A runtime that does not ship the model, or a release outside its bounds, is skipped
        // when another satisfying one is fine.
        let shipping: Vec<_> = chosen.iter().filter(|(r, _)| !omits(r)).cloned().collect();
        if !shipping.is_empty() {
            chosen = shipping;
        }
        let within: Vec<_> = chosen.iter().filter(|(_, v)| !outside(v, &min, &max)).cloned().collect();
        if !within.is_empty() {
            chosen = within;
        }
    }
    let candidates = chosen
        .iter()
        .map(|(r, v)| Candidate { version: v.clone(), os_version: r.os_version.as_deref().unwrap_or(""), id: &r.id, rank: r.id.clone() })
        .collect();
    let ordered = sorted(candidates);
    let (i, os_by) = pick(&n.os, preferred, &ordered);
    let c = &ordered[i];
    let runtime = chosen.iter().find(|(r, _)| r.id == c.id).map(|(r, _)| *r).expect("chosen from the same list");
    if outside(&c.version, &min, &max) {
        return Err(Refusal::incompatible(format!(
            "{hardware:?} is incompatible with {} {}; the exact pair was preserved",
            family.label(),
            c.os_version
        )));
    }
    if omits(runtime) {
        return Err(Refusal::incompatible(format!(
            "{hardware:?} is not among the supported device types of runtime {} ({}); the exact pair was preserved",
            runtime.id, c.os_version
        )));
    }
    let compatibility = if runtime.supported_device_types.is_some() || min.is_some() || max.is_some() {
        Compatibility::Supported
    } else {
        Compatibility::Unknown
    };
    Ok(Resolved {
        hardware,
        hardware_by,
        hardware_path,
        runtime: runtime.id.clone(),
        os_version: c.version.canonical(),
        os_by,
        compatibility,
        api_level: None,
        abi: None,
        flavor: None,
        precision: None,
    })
}

fn resolve_android(
    n: &Normalized,
    preferred: &str,
    catalog: &Catalog,
    hardware: String,
    hardware_by: HardwareBy,
    hardware_path: Vec<String>,
) -> Result<Resolved, Refusal> {
    let installed: Vec<_> = catalog.system_images.iter().filter(|i| i.sub_platform == n.sub_platform && i.installed).collect();
    let valid: Vec<_> = installed
        .iter()
        .filter(|i| i.current && i.api_level > 0 && !i.abi.is_empty() && !i.flavor.is_empty())
        .filter_map(|i| Some((*i, Version::parse(i.os_version.as_deref()?, "image").ok()?)))
        .collect();
    let satisfies = |i: &super::SystemImage, v: &Version| {
        n.os.matches_api(i.api_level.into()).unwrap_or_else(|| n.os.matches_evidence(&v.canonical(), i.precision))
    };
    let mut satisfying: Vec<_> = valid.iter().filter(|(i, v)| satisfies(i, v)).collect();
    let fit_os = !satisfying.is_empty();
    satisfying.retain(|(i, _)| n.capable(&i.package, catalog));
    if fit_os && satisfying.is_empty() {
        return Err(incapable(n));
    }
    if matches!(n.os, OsSpec::ApiLevelMin(_)) {
        let lowest = satisfying.iter().map(|(i, _)| i.api_level).min();
        satisfying.retain(|(i, _)| Some(i.api_level) == lowest);
    }
    if satisfying.is_empty() {
        if let OsSpec::Exact(want) = &n.os {
            let want = Version::parse(want, "os.exact")?;
            // An image that agrees with the request as far as its metadata goes, but proves less.
            let short = valid.iter().any(|(i, v)| {
                let known = i.precision as usize + 1;
                known < want.precision()
                    && v.canonical().split('.').chain(std::iter::repeat("0")).take(known).eq(want.canonical().split('.').take(known))
            });
            if short {
                return Err(Refusal::missing_runtime(
                    format!("installed Android metadata cannot prove exact release {}", want.canonical()),
                    Some("os.exact"),
                ));
            }
        }
        // `os` takes the release (16), not the API level (36).
        let requested = match &n.os {
            OsSpec::Major(m) => Some(*m),
            OsSpec::Exact(v) | OsSpec::Minimum(v) => Version::parse(v, "os").ok().map(|v| v.major()),
            OsSpec::ApiLevel(_) | OsSpec::ApiLevelMin(_) => None,
        };
        if let Some((i, v)) = valid.iter().find(|(i, v)| Some(u64::from(i.api_level)) == requested && Some(v.major()) != requested) {
            return Err(Refusal::missing_runtime(
                format!(
                    "no installed runtime satisfies {}; exact, major and minimum name a release, not an API level (os.api_level does): API level {} is Android {}",
                    describe(&n.os),
                    i.api_level,
                    v.canonical()
                ),
                Some("os"),
            ));
        }
        return Err(no_runtime(&n.os, installed.iter().any(|i| !i.current)));
    }
    let candidates = satisfying
        .iter()
        .map(|(i, v)| {
            let abi_rank = catalog.host_abis.iter().position(|a| *a == i.abi).unwrap_or(catalog.host_abis.len());
            let flavor_rank = if i.flavor == "google_apis" { 0 } else { 1 };
            Candidate {
                version: v.clone(),
                os_version: i.os_version.as_deref().unwrap_or(""),
                id: &i.package,
                rank: format!("{abi_rank:03}|{flavor_rank}|{}", i.package),
            }
        })
        .collect();
    let ordered = sorted(candidates);
    let (idx, os_by) = pick(&n.os, preferred, &ordered);
    let c = &ordered[idx];
    let image = satisfying.iter().map(|(i, _)| *i).find(|i| i.package == c.id).expect("chosen from the same list");
    Ok(Resolved {
        hardware,
        hardware_by,
        hardware_path,
        runtime: image.package.clone(),
        os_version: c.version.canonical(),
        os_by,
        compatibility: Compatibility::Supported,
        api_level: Some(image.api_level),
        abi: Some(image.abi.clone()),
        flavor: Some(image.flavor.clone()),
        precision: Some(image.precision),
    })
}
