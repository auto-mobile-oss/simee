//! What `session_open` creates when no device matches (#2465): the device type (or AVD profile)
//! and the runtime (or system image) for a [`Requirement`], picked from what the host lists as
//! installed. There is no defaults source yet, so an omitted field takes what `create` itself
//! picks: a phone, the first listed device type of the form factor the runtime runs, and the
//! newest installed release that satisfies `os` and has the `capabilities` asked for. A family is its newest type an installed runtime
//! runs, and `api_level_min` the lowest image that satisfies it. A field the requirement names is
//! never swapped for another.

use super::family::{find_family, generation, unknown};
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

/// The API level a system image's package (`system-images;android-35;google_apis;arm64-v8a`) or a
/// device row's `android-35` names; `None` for a preview's letter and on iOS.
pub fn api_of(runtime: &str) -> Option<u64> {
    let level = |s: &str| s.strip_prefix("android-")?.split('.').next()?.parse().ok();
    runtime.split(';').find_map(level)
}

/// The types of the family called `name`, the newest first.
fn family_types<'a>(types: &'a [DeviceTypeInfo], platform: Platform, name: &str) -> Result<Vec<&'a DeviceTypeInfo>, Refusal> {
    let here = || types.iter().filter(|t| t.platform == platform);
    let mut found: Vec<_> = here().filter(|t| find_family(platform, &t.identifier, name).is_some()).collect();
    if found.is_empty() {
        return Err(unknown(platform, name, here().map(|t| t.identifier.as_str())));
    }
    found.sort_by_key(|t| std::cmp::Reverse(generation(platform, &t.identifier, &t.model)));
    Ok(found)
}

/// Whether runtime `r` satisfies `os`.
pub fn runtime_satisfies(os: &OsSpec, r: &RuntimeInfo) -> bool {
    if let Some(ok) = api_of(&r.identifier).and_then(|api| os.matches_api(api)) {
        return ok;
    }
    release(r).is_some_and(|(version, precision)| match r.platform {
        Platform::Ios => os.matches(&version),
        Platform::Android => os.matches_evidence(&version, precision),
    })
}

/// Orders two runtimes, the one to prefer last.
fn preferred(platform: Platform, a: &RuntimeInfo, b: &RuntimeInfo, host_abi: &str) -> std::cmp::Ordering {
    match platform {
        Platform::Android => runtime_order(platform, &a.identifier, &b.identifier, host_abi),
        // Of two runtimes of one version, the one that runs more types is the general one.
        Platform::Ios => {
            let rank = |r: &RuntimeInfo| if r.supported_device_types.is_empty() { usize::MAX } else { r.supported_device_types.len() };
            super::compare(&a.version, &b.version).unwrap_or(std::cmp::Ordering::Equal).then(rank(a).cmp(&rank(b)))
        }
    }
}

/// Every one of the installed `runtimes` that would run the hardware [`provision`] picks for `req`,
/// whatever `req.os` says (#5919): newest first, an Android image of another ABI than `host_abi`
/// after the host's own. With an `os` nothing installed satisfies, the hardware is what it would
/// pick for any release. Empty when it picks none.
pub fn runtimes_for<'a>(
    req: &Requirement,
    runtimes: &'a [RuntimeInfo],
    types: &[DeviceTypeInfo],
    host_abi: &str,
    ios_push: bool,
) -> Vec<&'a RuntimeInfo> {
    let any = Requirement { os: None, ..req.clone() };
    let Ok(plan) = provision(req, runtimes, types, host_abi, ios_push).or_else(|_| provision(&any, runtimes, types, host_abi, ios_push))
    else {
        return Vec::new();
    };
    let platform = req.platform;
    let runs = |r: &RuntimeInfo| platform == Platform::Android || runtime_runs(r, plan.hardware.as_deref());
    let mut found: Vec<&RuntimeInfo> = runtimes
        .iter()
        .filter(|r| {
            r.available
                && r.platform == platform
                && runtime_fits(platform, plan.form_factor, &r.identifier)
                && req.capable(&r.identifier, ios_push)
                && runs(r)
        })
        .collect();
    found.sort_by(|a, b| preferred(platform, b, a, host_abi));
    found
}

/// The device to create for `req` from the installed `runtimes` and the host's `types`;
/// `host_abi` breaks a tie between two images of one release.
pub fn provision(
    req: &Requirement,
    runtimes: &[RuntimeInfo],
    types: &[DeviceTypeInfo],
    host_abi: &str,
    ios_push: bool,
) -> Result<Provision, Refusal> {
    let platform = req.platform;
    req.os.as_ref().map_or(Ok(()), |os| os.check(platform))?;
    // What the requirement names, best first.
    let named = match &req.hardware {
        Some(Hardware::Family(name)) => Some(family_types(types, platform, name)?),
        Some(Hardware::Exact(name)) => Some(vec![find_type(types, platform, name).ok_or_else(|| {
            Refusal::unsupported(
                format!("no device here has the hardware {name:?} and no device type is called that (`device_types` lists them)"),
                Some("hardware"),
            )
        })?]),
        _ => None,
    };
    let best = named.as_ref().and_then(|types| types.first().copied());
    let archetype = match &req.hardware {
        Some(Hardware::Archetype(a)) => Some(a.0),
        _ => None,
    };
    let form_factor = req
        .form_factor
        .or(archetype)
        .or_else(|| best.and_then(|t| t.form_factor))
        .or_else(|| req.sub_platform.and_then(|s| form_factor_of(platform, s)))
        .unwrap_or(FormFactor::Phone);
    if archetype.is_some_and(|a| a != form_factor) || best.and_then(|t| t.form_factor).is_some_and(|f| f != form_factor) {
        return Err(Refusal::invalid(format!("the hardware named is not a {}", form_factor.as_str()), "form_factor"));
    }
    let kind = Kind::new(platform, form_factor).map_err(|e| Refusal::invalid(e.to_string(), "form_factor"))?;
    if req.sub_platform.is_some_and(|s| s != kind.sub_platform) {
        return Err(Refusal::invalid(
            format!("a {} on {} is {}", form_factor.as_str(), platform.label(), kind.sub_platform.label()),
            "sub_platform",
        ));
    }
    // The hardware a runtime would run, and its place among those named.
    let runs = |r: &RuntimeInfo| -> Option<(usize, Option<String>)> {
        match (platform, &named) {
            (Platform::Android, _) => Some((0, best.map(|t| t.identifier.clone()))),
            (Platform::Ios, Some(named)) => {
                let i = named.iter().position(|t| runtime_runs(r, Some(&t.identifier)))?;
                Some((i, Some(named[i].identifier.clone())))
            }
            (Platform::Ios, None) => types
                .iter()
                .find(|t| t.platform == platform && t.form_factor == Some(form_factor) && runtime_runs(r, Some(&t.identifier)))
                .map(|t| (0, Some(t.identifier.clone()))),
        }
    };
    let lowest = matches!(req.os, Some(OsSpec::ApiLevelMin(_)));
    let (runtime, (_, hardware)) = runtimes
        .iter()
        .filter(|r| r.available && r.platform == platform && runtime_fits(platform, form_factor, &r.identifier))
        .filter(|r| req.os.as_ref().is_none_or(|os| runtime_satisfies(os, r)))
        .filter(|r| req.capable(&r.identifier, ios_push))
        .filter_map(|r| runs(r).map(|hardware| (r, hardware)))
        .max_by(|(a, (i, _)), (b, (j, _))| {
            j.cmp(i).then_with(|| match platform {
                Platform::Android if lowest && api_of(&a.identifier) != api_of(&b.identifier) => {
                    api_of(&b.identifier).cmp(&api_of(&a.identifier))
                }
                _ => preferred(platform, a, b, host_abi),
            })
        })
        .ok_or_else(|| {
            let have: Vec<&str> = runtimes.iter().filter(|r| r.platform == platform && r.available).map(|r| r.name.as_str()).collect();
            Refusal::missing_runtime(
                format!(
                    "no installed {} runtime fits a {} with {}{}; installed: {}",
                    platform.label(),
                    match &req.hardware {
                        Some(Hardware::Family(name)) => name,
                        _ => best.map_or(form_factor.as_str(), |t| t.name.as_str()),
                    },
                    req.os.as_ref().map_or_else(|| "any release".to_owned(), describe),
                    req.capabilities.iter().map(|c| format!(" and {}", c.needs(platform))).collect::<String>(),
                    if have.is_empty() { "none".to_owned() } else { have.join(", ") }
                ),
                Some(if req.capabilities.is_empty() { "os" } else { "capabilities" }),
            )
        })?;
    Ok(Provision { form_factor, hardware, runtime: runtime.identifier.clone() })
}

fn describe(os: &OsSpec) -> String {
    match os {
        OsSpec::Exact(v) => format!("release {v}"),
        OsSpec::Major(m) => format!("major release {m}"),
        OsSpec::Minimum(v) => format!("release {v} or newer"),
        OsSpec::ApiLevel(n) => format!("API level {n}"),
        OsSpec::ApiLevelMin(n) => format!("API level {n} or higher"),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::{Archetype, Capability, Code};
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
        provision(req, &runtimes, &types, "arm64-v8a", true)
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
    fn a_family_is_the_newest_type_a_runtime_runs() {
        const MINI: &str = "com.apple.CoreSimulator.SimDeviceType.iPad-mini-6th-generation";
        const NEWER: &str = "com.apple.CoreSimulator.SimDeviceType.iPad-mini-A17-Pro";
        let (mut runtimes, mut types) = host();
        for (id, model) in [(MINI, "iPad14,1"), (NEWER, "iPad16,1")] {
            types.push(DeviceTypeInfo { model: model.into(), ..ty(Platform::Ios, id, id, FormFactor::Tablet) });
        }
        let mini = |os| Requirement { hardware: Some(Hardware::Family("ipad MINI".into())), os, ..ios() };
        runtimes[0].supported_device_types.push(MINI.into());
        runtimes[2].supported_device_types.push(MINI.into());
        let pick = |req: &Requirement, runtimes: &[RuntimeInfo]| provision(req, runtimes, &types, "arm64-v8a", true);
        let p = pick(&mini(None), &runtimes).unwrap();
        assert_eq!(
            (p.form_factor, p.hardware.as_deref(), p.runtime.ends_with("iOS-27-2")),
            (FormFactor::Tablet, Some(MINI), true),
            "nothing runs the newer"
        );
        runtimes[0].supported_device_types.push(NEWER.into());
        let p = pick(&mini(None), &runtimes).unwrap();
        assert_eq!((p.hardware.as_deref(), p.runtime.ends_with("iOS-26-5")), (Some(NEWER), true), "the type before the release");
        assert_eq!(pick(&mini(Some(OsSpec::Major(27))), &runtimes).unwrap().hardware.as_deref(), Some(MINI));
        let phone = Requirement { form_factor: Some(FormFactor::Phone), ..mini(None) };
        assert_eq!(pick(&phone, &runtimes).unwrap_err().code, Code::InvalidRequirement);
        let e = pick(&Requirement { hardware: Some(Hardware::Family("iPad nano".into())), ..ios() }, &runtimes).unwrap_err();
        assert!(e.code == Code::UnsupportedHardware && e.message.contains("iPad Air, iPad mini, iPhone, iPhone Duo, iPhone Pro"), "{e}");
    }

    #[test]
    fn an_api_level_picks_its_image_and_a_minimum_the_lowest() {
        let os = |os| pick(&Requirement { os: Some(os), ..Requirement::new(Platform::Android) });
        for (spec, api) in [(OsSpec::ApiLevel(36), 36), (OsSpec::ApiLevelMin(34), 35), (OsSpec::ApiLevelMin(36), 36)] {
            assert_eq!(os(spec).unwrap().runtime, format!("system-images;android-{api};google_apis;arm64-v8a"));
        }
        let e = os(OsSpec::ApiLevel(34)).unwrap_err();
        assert!(e.code == Code::MissingRuntime && e.message.contains("API level 34"), "{e}");
        assert_eq!(pick(&Requirement { os: Some(OsSpec::ApiLevel(36)), ..ios() }).unwrap_err().code, Code::InvalidRequirement);
        assert_eq!(api_of("system-images;android-37.0;android-wear-signed;arm64-v8a"), Some(37));
        assert_eq!((api_of("android-34"), api_of("system-images;android-Baklava;google_apis;arm64-v8a")), (Some(34), None));
    }

    #[test]
    fn real_push_skips_a_runtime_that_cannot_and_changes_nothing_unasked() {
        let (mut runtimes, types) = host();
        let bare = "system-images;android-37;default;arm64-v8a";
        runtimes.push(runtime(Platform::Android, bare, "37", &[]));
        let pick = |req: &Requirement, runtimes: &[RuntimeInfo], ios_push| provision(req, runtimes, &types, "arm64-v8a", ios_push);
        let push = |platform| Requirement { capabilities: vec![Capability::RealPush], ..Requirement::new(platform) };
        assert_eq!(pick(&Requirement::new(Platform::Android), &runtimes, true).unwrap().runtime, bare, "the newest, as before");
        let p = pick(&push(Platform::Android), &runtimes, true).unwrap();
        assert_eq!(p.runtime, "system-images;android-36;google_apis;arm64-v8a");
        let listed = runtimes_for(&push(Platform::Android), &runtimes, &types, "arm64-v8a", true);
        assert!(listed.iter().all(|r| r.identifier != bare), "{listed:?}");
        let e = pick(&Requirement { os: Some(OsSpec::ApiLevel(37)), ..push(Platform::Android) }, &runtimes, true).unwrap_err();
        assert_eq!((e.code, e.field.as_deref()), (Code::MissingRuntime, Some("capabilities")), "{e}");
        assert!(e.message.contains("API level 37 and real_push (a google_apis"), "{e}");
        assert!(pick(&push(Platform::Ios), &runtimes, true).unwrap().runtime.ends_with("iOS-27-2"));
        assert_eq!(
            pick(&push(Platform::Ios), &runtimes, false).unwrap_err().code,
            Code::MissingRuntime,
            "a host whose simulators get none"
        );
    }

    #[test]
    fn every_runtime_of_the_picked_hardware_is_listed_newest_first() {
        let (mut runtimes, types) = host();
        let ids = |req: &Requirement, runtimes: &[RuntimeInfo]| -> Vec<String> {
            let of = |r: &RuntimeInfo| r.identifier.rsplit(['.', ';']).next().unwrap().to_owned();
            let found = runtimes_for(req, runtimes, &types, "arm64-v8a", true);
            found.into_iter().map(|r| if req.platform == Platform::Ios { of(r) } else { r.identifier.clone() }).collect()
        };
        let exact = |n: &str| Requirement { hardware: Some(Hardware::Exact(n.into())), ..ios() };
        assert_eq!(ids(&exact("iPhone Duo"), &runtimes), ["iOS-27-2-iPhone19-4"], "only the Duo's");
        assert_eq!(ids(&Requirement { form_factor: Some(FormFactor::Foldable), ..ios() }, &runtimes), ["iOS-27-2-iPhone19-4"]);
        assert_eq!(ids(&exact("iPhone 17"), &runtimes), ["iOS-27-2", "iOS-26-5"]);
        assert_eq!(ids(&ios(), &runtimes), ["iOS-27-2"], "the newest phone doesn't run on 26.5");
        // `os` picks the hardware and doesn't narrow the list; one nothing satisfies changes nothing.
        assert_eq!(ids(&Requirement { os: Some(OsSpec::Major(26)), ..ios() }, &runtimes), ["iOS-27-2", "iOS-26-5"]);
        assert_eq!(ids(&Requirement { os: Some(OsSpec::Exact("27.1".into())), ..exact(OLD) }, &runtimes), ["iOS-27-2", "iOS-26-5"]);
        assert!(ids(&exact("my phone"), &runtimes).is_empty());
        // Android: the form factor's images, the host's own ABI first, none that isn't available.
        let image = |rest: &str| format!("system-images;android-{rest}");
        runtimes.push(runtime(Platform::Android, &image("37.0;google_apis;x86_64"), "37.0", &[]));
        runtimes.push(RuntimeInfo { available: false, ..runtime(Platform::Android, &image("34;google_apis;arm64-v8a"), "34", &[]) });
        let android = Requirement::new(Platform::Android);
        let phone = [image("36;google_apis;arm64-v8a"), image("35;google_apis;arm64-v8a"), image("37.0;google_apis;x86_64")];
        for os in [None, Some(OsSpec::ApiLevelMin(35)), Some(OsSpec::ApiLevel(34))] {
            assert_eq!(ids(&Requirement { os, ..android.clone() }, &runtimes), phone);
        }
        let watch = Requirement { form_factor: Some(FormFactor::Watch), ..android };
        assert_eq!(ids(&watch, &runtimes), [image("37.0;android-wear-signed;arm64-v8a")]);
    }

    #[test]
    fn android_releases_come_from_the_api_level() {
        for (api, release) in [(26, 8), (28, 9), (30, 11), (32, 12), (33, 13), (36, 16)] {
            assert_eq!(release_of_api(api), Some(release), "API {api}");
        }
        assert_eq!(release_of_api(25), None);
    }
}
