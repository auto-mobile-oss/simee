//! What `session_open` creates when no device matches (#2465): the device type (or AVD profile)
//! and the runtime (or system image) for a [`Requirement`], picked from what the host lists as
//! installed. There is no defaults source yet, so an omitted field takes what `create` itself
//! picks: a phone, the first listed device type of the form factor the runtime runs, and the
//! newest installed release that satisfies `os`. A field the requirement names is never swapped
//! for another.

use super::{Hardware, OsSpec, Precision, Refusal, Requirement, Version, form_factor_of};
use crate::device::{DeviceTypeInfo, RuntimeInfo, runtime_runs};
use crate::form_factor::{FormFactor, Kind, runtime_fits, runtime_order};
use crate::platform::Platform;

/// What to hand `create`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provision {
    pub form_factor: FormFactor,
    /// The device type or AVD profile; `None` leaves it to `create` (Android's default for the form factor).
    pub hardware: Option<String>,
    /// The simulator runtime or system image package.
    pub runtime: String,
}

/// The Android release of an API level: `12` for 31 and 32, one per level from 33 (`13`).
/// `None` below 26, which no image simee boots has.
fn release_of_api(api: u64) -> Option<u64> {
    match api {
        26 | 27 => Some(8),
        28..=30 => Some(api - 19),
        31 | 32 => Some(12),
        33.. => Some(api - 20),
        _ => None,
    }
}

/// The release a runtime carries and how much of it that proves: a simulator runtime's own
/// version; for an Android image the release of its API level, which proves the major only.
pub fn release(r: &RuntimeInfo) -> Option<(String, Precision)> {
    match r.platform {
        Platform::Ios => Version::parse(&r.version, "version").ok().map(|v| (v.canonical(), Precision::Patch)),
        Platform::Android => {
            let api = r.version.split('.').next()?.parse().ok()?;
            release_of_api(api).map(|v| (v.to_string(), Precision::Major))
        }
    }
}

/// The device type or AVD profile `name` names, ignoring case: an identifier, else a product model,
/// else a display name. Never a device's own name.
pub fn find_type<'a>(types: &'a [DeviceTypeInfo], platform: Platform, name: &str) -> Option<&'a DeviceTypeInfo> {
    let by = |field: fn(&DeviceTypeInfo) -> &str| types.iter().find(|t| t.platform == platform && field(t).eq_ignore_ascii_case(name));
    if name.is_empty() {
        return None;
    }
    by(|t| &t.identifier).or_else(|| by(|t| &t.model)).or_else(|| by(|t| &t.name))
}

/// Whether runtime `r` satisfies `os`.
pub fn runtime_satisfies(os: &OsSpec, r: &RuntimeInfo) -> bool {
    release(r).is_some_and(|(version, precision)| match r.platform {
        Platform::Ios => os.matches(&version),
        Platform::Android => os.matches_evidence(&version, precision),
    })
}

/// The device to create for `req` from the installed `runtimes` and the host's `types`;
/// `host_abi` breaks a tie between two images of one release.
pub fn provision(req: &Requirement, runtimes: &[RuntimeInfo], types: &[DeviceTypeInfo], host_abi: &str) -> Result<Provision, Refusal> {
    let platform = req.platform;
    let exact = match &req.hardware {
        Some(Hardware::Exact(name)) => Some(find_type(types, platform, name).ok_or_else(|| {
            Refusal::unsupported(
                format!("no device here has the hardware {name:?} and no device type is called that (`device_types` lists them)"),
                Some("hardware"),
            )
        })?),
        _ => None,
    };
    let archetype = match &req.hardware {
        Some(Hardware::Archetype(a)) => Some(a.0),
        _ => None,
    };
    let form_factor = req
        .form_factor
        .or(archetype)
        .or_else(|| exact.and_then(|t| t.form_factor))
        .or_else(|| req.sub_platform.and_then(|s| form_factor_of(platform, s)))
        .unwrap_or(FormFactor::Phone);
    if archetype.is_some_and(|a| a != form_factor) || exact.and_then(|t| t.form_factor).is_some_and(|f| f != form_factor) {
        return Err(Refusal::invalid(format!("the hardware named is not a {}", form_factor.as_str()), "form_factor"));
    }
    let kind = Kind::new(platform, form_factor).map_err(|e| Refusal::invalid(e.to_string(), "form_factor"))?;
    if req.sub_platform.is_some_and(|s| s != kind.sub_platform) {
        return Err(Refusal::invalid(
            format!("a {} on {} is {}", form_factor.as_str(), platform.label(), kind.sub_platform.label()),
            "sub_platform",
        ));
    }
    let runs = |r: &RuntimeInfo| -> Option<Option<String>> {
        match (platform, exact) {
            (Platform::Android, t) => Some(t.map(|t| t.identifier.clone())),
            (Platform::Ios, Some(t)) => runtime_runs(r, Some(&t.identifier)).then(|| Some(t.identifier.clone())),
            (Platform::Ios, None) => types
                .iter()
                .find(|t| t.platform == platform && t.form_factor == Some(form_factor) && runtime_runs(r, Some(&t.identifier)))
                .map(|t| Some(t.identifier.clone())),
        }
    };
    let (runtime, hardware) = runtimes
        .iter()
        .filter(|r| r.available && r.platform == platform && runtime_fits(platform, form_factor, &r.identifier))
        .filter(|r| req.os.as_ref().is_none_or(|os| runtime_satisfies(os, r)))
        .filter_map(|r| runs(r).map(|hardware| (r, hardware)))
        .max_by(|(a, _), (b, _)| match platform {
            Platform::Android => runtime_order(platform, &a.identifier, &b.identifier, host_abi),
            // Of two runtimes of one version, the one that runs more types is the general one.
            Platform::Ios => {
                let rank = |r: &RuntimeInfo| if r.supported_device_types.is_empty() { usize::MAX } else { r.supported_device_types.len() };
                super::compare(&a.version, &b.version).unwrap_or(std::cmp::Ordering::Equal).then(rank(a).cmp(&rank(b)))
            }
        })
        .ok_or_else(|| {
            let have: Vec<&str> = runtimes.iter().filter(|r| r.platform == platform && r.available).map(|r| r.name.as_str()).collect();
            Refusal::missing_runtime(
                format!(
                    "no installed {} runtime fits a {} with {}; installed: {}",
                    platform.label(),
                    exact.map_or(form_factor.as_str(), |t| t.name.as_str()),
                    req.os.as_ref().map_or_else(|| "any release".to_owned(), describe),
                    if have.is_empty() { "none".to_owned() } else { have.join(", ") }
                ),
                Some("os"),
            )
        })?;
    Ok(Provision { form_factor, hardware, runtime: runtime.identifier.clone() })
}

fn describe(os: &OsSpec) -> String {
    match os {
        OsSpec::Exact(v) => format!("release {v}"),
        OsSpec::Major(m) => format!("major release {m}"),
        OsSpec::Minimum(v) => format!("release {v} or newer"),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::{Archetype, Code};
    use super::*;

    fn runtime(platform: Platform, identifier: &str, version: &str, types: &[&str]) -> RuntimeInfo {
        RuntimeInfo {
            identifier: identifier.into(),
            name: format!("{} {version}", platform.label()),
            version: version.into(),
            build: String::new(),
            available: true,
            platform,
            availability_error: None,
            availability_fix: None,
            supported_device_types: types.iter().map(|t| (*t).to_owned()).collect(),
        }
    }

    fn ty(platform: Platform, id: &str, name: &str, form_factor: FormFactor) -> DeviceTypeInfo {
        DeviceTypeInfo {
            identifier: id.into(),
            name: name.into(),
            model: format!("{id}-model"),
            product_family: String::new(),
            screen_width: 1.0,
            screen_height: 1.0,
            screen_scale: 1.0,
            platform,
            form_factor: Some(form_factor),
        }
    }

    const NEW: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-18-Pro";
    const OLD: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-17";
    const PAD: &str = "com.apple.CoreSimulator.SimDeviceType.iPad-Air";
    const DUO: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo";

    fn host() -> (Vec<RuntimeInfo>, Vec<DeviceTypeInfo>) {
        use Platform::{Android, Ios};
        let sim = |s: &str| format!("com.apple.CoreSimulator.SimRuntime.{s}");
        (
            vec![
                runtime(Ios, &sim("iOS-26-5"), "26.5", &[OLD, PAD]),
                runtime(Ios, &sim("iOS-27-2-iPhone19-4"), "27.2", &[DUO]),
                runtime(Ios, &sim("iOS-27-2"), "27.2", &[NEW, OLD, PAD]),
                runtime(Android, "system-images;android-35;google_apis;arm64-v8a", "35", &[]),
                runtime(Android, "system-images;android-36;google_apis;arm64-v8a", "36", &[]),
                runtime(Android, "system-images;android-37.0;android-wear-signed;arm64-v8a", "37.0", &[]),
            ],
            vec![
                ty(Ios, NEW, "iPhone 18 Pro", FormFactor::Phone),
                ty(Ios, DUO, "iPhone Duo", FormFactor::Foldable),
                ty(Ios, OLD, "iPhone 17", FormFactor::Phone),
                ty(Ios, PAD, "iPad Air", FormFactor::Tablet),
                ty(Android, "pixel_fold", "Pixel Fold", FormFactor::Foldable),
            ],
        )
    }

    fn pick(req: &Requirement) -> Result<Provision, Refusal> {
        let (runtimes, types) = host();
        provision(req, &runtimes, &types, "arm64-v8a")
    }

    fn ios() -> Requirement {
        Requirement::new(Platform::Ios)
    }

    #[test]
    fn omitted_fields_take_a_phone_on_the_newest_release_that_runs_it() {
        let p = pick(&ios()).unwrap();
        assert_eq!((p.form_factor, p.hardware.as_deref()), (FormFactor::Phone, Some(NEW)));
        assert!(p.runtime.ends_with("iOS-27-2"), "{}", p.runtime);
        let p = pick(&Requirement::new(Platform::Android)).unwrap();
        assert_eq!((p.hardware, p.runtime.as_str()), (None, "system-images;android-36;google_apis;arm64-v8a"), "not the watch image");
    }

    #[test]
    fn a_release_picks_the_runtime_and_a_type_it_runs() {
        let p = pick(&Requirement { os: Some(OsSpec::Major(26)), ..ios() }).unwrap();
        assert_eq!((p.hardware.as_deref(), p.runtime.ends_with("iOS-26-5")), (Some(OLD), true), "the newest type doesn't run on 26.5");
        let p = pick(&Requirement { os: Some(OsSpec::Exact("15".into())), ..Requirement::new(Platform::Android) }).unwrap();
        assert_eq!(p.runtime, "system-images;android-35;google_apis;arm64-v8a", "Android 15 is API 35");
        for os in [OsSpec::Exact("35".into()), OsSpec::Exact("16.1".into())] {
            let e = pick(&Requirement { os: Some(os), ..Requirement::new(Platform::Android) }).unwrap_err();
            assert_eq!(e.code, Code::MissingRuntime, "{e}");
        }
    }

    #[test]
    fn hardware_is_kept_or_refused_never_swapped() {
        let exact = |n: &str| Requirement { hardware: Some(Hardware::Exact(n.into())), ..ios() };
        for name in [OLD, "iphone 17", &format!("{OLD}-model")] {
            assert_eq!(pick(&exact(name)).unwrap().hardware.as_deref(), Some(OLD), "{name}");
        }
        let duo = pick(&exact("iPhone Duo")).unwrap();
        assert_eq!((duo.form_factor, duo.runtime.ends_with("iPhone19-4")), (FormFactor::Foldable, true), "the runtime that runs it");
        assert_eq!(pick(&exact("my phone")).unwrap_err().code, Code::UnsupportedHardware);
        let old_on_new = Requirement { os: Some(OsSpec::Major(26)), ..exact(NEW) };
        assert_eq!(pick(&old_on_new).unwrap_err().code, Code::MissingRuntime);
        let wrong = Requirement { form_factor: Some(FormFactor::Tablet), ..exact(OLD) };
        assert_eq!(pick(&wrong).unwrap_err().code, Code::InvalidRequirement);
        let pad = Requirement { hardware: Some(Hardware::Archetype(Archetype(FormFactor::Tablet))), ..ios() };
        assert_eq!(pick(&pad).unwrap().hardware.as_deref(), Some(PAD));
        assert_eq!(pick(&Requirement { form_factor: Some(FormFactor::Watch), ..ios() }).unwrap_err().code, Code::MissingRuntime);
    }

    #[test]
    fn android_releases_come_from_the_api_level() {
        for (api, release) in [(26, 8), (28, 9), (30, 11), (32, 12), (33, 13), (36, 16)] {
            assert_eq!(release_of_api(api), Some(release), "API {api}");
        }
        assert_eq!(release_of_api(25), None);
    }
}
