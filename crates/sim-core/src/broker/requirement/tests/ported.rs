//! AutoMobile's `test/devices/sessionRequirements/{resolution,foldable,exactProfile,matching,watch,
//! capability}.test.ts` cases that build on its `fixtures.ts`, mapped onto simee's model. The
//! fixtures (`fixtures.ts`'s iOS models and releases, Android profiles and images) are the shared
//! `catalog()` and `defaults()` above. A case simee refuses by design is pinned as the refusal.

use super::*;

/// A simee-shaped case written in AutoMobile's v1 spelling and converted by `from_automobile_v1`,
/// so every case here goes through the conversion. `s` names `platform`, `form_factor`, `hardware`
/// and `os` the simee way; the v1 document is built from them (an iOS foldable is a `duo`).
fn am_v1(s: &Value) -> Value {
    let platform = s["platform"].as_str().unwrap();
    let ios = platform == "ios";
    let archetype = |name: &str| json!({"kind": "archetype", "archetype": if ios && name == "foldable" { "duo" } else { name }});
    let hardware = match (&s["hardware"], &s["form_factor"]) {
        (Value::Object(h), _) if h.contains_key("exact") => {
            let name = h["exact"].as_str().unwrap();
            if !ios {
                json!({"kind": "exact-profile", "profileId": name})
            } else {
                let namespace = if name.starts_with("com.") {
                    "simulator-device-type"
                } else if name.contains(',') {
                    "product-model"
                } else {
                    "alias"
                };
                json!({"kind": "exact-model", "model": {"namespace": namespace, "value": name}})
            }
        }
        (Value::Object(h), _) => archetype(h["archetype"].as_str().unwrap()),
        (_, Value::String(f)) => archetype(f),
        _ => json!({"kind": "omitted"}),
    };
    let os = match &s["os"] {
        Value::Object(o) if o.contains_key("major") => json!({"kind": "major", "major": o["major"]}),
        Value::Object(o) if o.contains_key("minimum") => json!({"kind": "minimum", "version": o["minimum"]}),
        Value::Object(o) => json!({"kind": "exact", "version": o["exact"]}),
        _ => json!({"kind": "omitted"}),
    };
    json!({"schemaVersion": 1, "platform": platform, "hardware": hardware, "os": os})
}

fn am(s: Value) -> Value {
    serde_json::to_value(from_automobile_v1(&am_v1(&s)).unwrap()).unwrap()
}

const PRO_MAX_ALIAS: &str = "current-pro-max";

fn resolved(value: Value) -> Result<Resolved, Refusal> {
    resolve(&norm(value)?, &defaults(), &catalog())
}

fn android_device(profile: Option<&str>, ff: Option<F>, version: &str) -> DeviceProfile {
    DeviceProfile {
        form_factor: ff,
        hardware: profile.map(Into::into),
        os_version: Some(version.into()),
        precision: Some(Precision::Major),
        ..DeviceProfile::new(Platform::Android)
    }
}

// resolution.test.ts: "normalization and hardware defaults".

#[test]
fn only_omitted_predicates_take_defaults() {
    // "applies only omitted predicates before pool matching"
    let n = norm(am(json!({"platform": "ios", "os": {"major": 28}}))).unwrap();
    assert_eq!(n.provenance.defaulted, [Defaulted::FormFactor, Defaulted::Hardware]);
    assert_eq!(n.os, OsSpec::Major(28), "a requested OS is never replaced by the default");
    let n = norm(am(json!({"platform": "ios", "hardware": {"archetype": "tablet"}}))).unwrap();
    assert_eq!(n.provenance.defaulted, [Defaulted::Os]);
    assert_eq!(n.form_factor, F::Tablet, "the archetype names the form factor");
}

#[test]
fn archetype_descends_to_a_model_only_on_resolution() {
    // "descends archetype to type to exact model only on creation resolution"
    let n = norm(am(json!({"platform": "ios"}))).unwrap();
    assert_eq!(n.hardware, Hardware::Archetype(Archetype(F::Phone)), "normalization stays at the archetype");
    let r = resolve(&n, &defaults(), &catalog()).unwrap();
    assert_eq!(
        (r.hardware_by, r.hardware_path.as_slice()),
        (HardwareBy::ArchetypeDefault, ["phone", PRO_MAX].map(String::from).as_slice())
    );
}

#[test]
fn an_explicit_model_skips_the_archetype_default() {
    // "explicit model skips archetype and model-type defaults", by every spelling.
    for name in [PRO, "iPhone18,1", "current-pro"] {
        let r = resolved(am(json!({"platform": "ios", "hardware": {"exact": name}}))).unwrap();
        assert_eq!((r.hardware.as_str(), r.hardware_by, r.hardware_path.is_empty()), (PRO, HardwareBy::Exact, true), "{name}");
    }
    let mut d = defaults();
    d.ios.hardware.clear();
    let n = norm(am(json!({"platform": "ios", "hardware": {"exact": PRO_MAX_ALIAS}}))).unwrap();
    assert_eq!(resolve(&n, &d, &catalog()).unwrap().hardware, PRO_MAX, "no archetype mapping is read");
}

#[test]
fn missing_and_conflicting_defaults_are_typed() {
    // "reports missing and conflicting defaults as typed config errors"
    let n = norm(am(json!({"platform": "ios", "form_factor": "tablet"}))).unwrap();
    let mut d = defaults();
    d.ios.hardware.remove(&F::Tablet);
    let e = resolve(&n, &d, &catalog()).unwrap_err();
    assert_eq!((e.code, e.retryable()), (Code::UnsupportedHardware, false));
    assert!(e.message.contains("defaults.ios.hardware.tablet"), "names the field to configure: {e}");
    // A default naming a phone for the tablet archetype.
    d.ios.hardware.insert(F::Tablet, PRO.into());
    assert_eq!(resolve(&n, &d, &catalog()).unwrap_err().code, Code::UnsupportedHardware);
    // A default naming nothing installed.
    d.ios.hardware.insert(F::Tablet, "com.apple.CoreSimulator.SimDeviceType.iPad-Missing".into());
    assert_eq!(resolve(&n, &d, &catalog()).unwrap_err().code, Code::UnsupportedHardware);
    // A preferred release outside its own predicate is an invalid default.
    let mut d = defaults();
    d.ios.os.preferred = "28".into();
    let e = normalize(&req(am(json!({"platform": "ios"}))), &d, &catalog()).unwrap_err();
    assert_eq!((e.code, e.field.as_deref()), (Code::InvalidRequirement, Some("defaults.os")));
}

// resolution.test.ts: "Duo normalization" and "installed Duo resolution".

#[test]
fn an_omitted_duo_default_needs_no_installed_device_type() {
    // "normalizing an omitted Duo default needs no installed profile"
    let mut c = catalog();
    c.device_types.retain(|d| d.id != DUO);
    let n = normalize(&req(am(json!({"platform": "ios", "form_factor": "foldable"}))), &defaults(), &c).unwrap();
    assert_eq!((&n.os, &n.hardware), (&OsSpec::Minimum("27".into()), &Hardware::Archetype(Archetype(F::Foldable))));
    assert_eq!(resolve(&n, &defaults(), &c).unwrap_err().code, Code::UnsupportedHardware, "resolution is where it fails");
}

#[test]
fn duo_os_defaults_follow_the_form_factor_entry() {
    // "an explicit exact OS on Duo stays exact and ignores the Duo entry"
    let n = norm(am(json!({"platform": "ios", "form_factor": "foldable", "os": {"exact": "28"}}))).unwrap();
    assert_eq!((n.os.clone(), n.provenance.os_default_form_factor), (OsSpec::Exact("28".into()), None));
    assert_eq!(resolve(&n, &defaults(), &catalog()).unwrap().os_by, OsBy::Exact);
    // "Duo without an entry keeps runtime_incompatible": 26 is below the Duo's minimum.
    let mut d = defaults();
    d.ios.os_by_form_factor.clear();
    d.ios.os = OsDefault { selector: OsSpec::Exact("26".into()), preferred: "26".into() };
    let mut c = catalog();
    c.runtimes.push(runtime("com.apple.CoreSimulator.SimRuntime.iOS-26-0", "26.0"));
    let n = normalize(&req(am(json!({"platform": "ios", "form_factor": "foldable"}))), &d, &c).unwrap();
    assert_eq!(resolve(&n, &d, &c).unwrap_err().code, Code::RuntimeIncompatible);
    // "an entry whose preferred version misses its selector is invalid config"
    let mut d = defaults();
    d.ios.os_by_form_factor.insert(F::Foldable, OsDefault { selector: OsSpec::Minimum("27".into()), preferred: "26".into() });
    assert_eq!(code(normalize(&req(am(json!({"platform": "ios", "form_factor": "foldable"}))), &d, &catalog())), Code::InvalidRequirement);
}

#[test]
fn a_missing_duo_or_runtime_uses_the_normal_failures() {
    // "a missing exact Duo model uses the normal hardware failure"
    let mut c = catalog();
    c.device_types.retain(|d| d.id != DUO);
    assert_eq!(
        code(normalize(&req(am(json!({"platform": "ios", "hardware": {"exact": "duo-preview"}}))), &defaults(), &c)),
        Code::UnsupportedHardware
    );
    // "an installed Duo without an installed runtime uses the normal runtime failure"
    let mut c = catalog();
    for r in &mut c.runtimes {
        r.installed = false;
    }
    let n = normalize(&req(am(json!({"platform": "ios", "form_factor": "foldable"}))), &defaults(), &c).unwrap();
    let e = resolve(&n, &defaults(), &c).unwrap_err();
    assert_eq!((e.code, e.field.as_deref()), (Code::MissingRuntime, Some("os")));
}

// resolution.test.ts: "iOS catalog and OS resolution".

#[test]
fn model_bounds_are_checked_on_both_sides() {
    // "minOsVersion"/"maxOsVersion" as an exact pair.
    let mut c = catalog();
    c.device_types[0].max_os = Some("27.0".into());
    let n = normalize(&req(am(json!({"platform": "ios", "hardware": {"exact": PRO}, "os": {"exact": "28"}}))), &defaults(), &c).unwrap();
    assert_eq!(resolve(&n, &defaults(), &c).unwrap_err().code, Code::RuntimeIncompatible, "above max");
    let mut c = catalog();
    c.device_types[3].min_os = Some("28".into());
    let n = normalize(&req(am(json!({"platform": "ios", "hardware": {"exact": DUO}, "os": {"exact": "27.0"}}))), &defaults(), &c).unwrap();
    assert_eq!(resolve(&n, &defaults(), &c).unwrap_err().code, Code::RuntimeIncompatible, "below min");
    // A malformed bound is refused, not ignored.
    let mut c = catalog();
    c.device_types[0].min_os = Some("api-26".into());
    let n = normalize(&req(am(json!({"platform": "ios", "hardware": {"exact": PRO}}))), &defaults(), &c).unwrap();
    assert_eq!(resolve(&n, &defaults(), &c).unwrap_err().code, Code::UnsupportedHardware);
}

#[test]
fn exact_model_metadata_is_ambiguous_stale_or_missing() {
    // "reports missing, ambiguous, stale, and unclassified exact model metadata"
    let by = |c: &Catalog, name: &str| normalize(&req(am(json!({"platform": "ios", "hardware": {"exact": name}}))), &defaults(), c);
    assert_eq!(by(&catalog(), PRO).unwrap().hardware, Hardware::Exact(PRO.into()), "an unambiguous device type id");
    assert_eq!(code(by(&catalog(), "iPhone99,9")), Code::UnsupportedHardware);
    let mut c = catalog();
    c.device_types[1].aliases.push("current-pro".into());
    let e = by(&c, "current-pro").unwrap_err();
    assert_eq!(e.code, Code::UnsupportedHardware);
    assert!(e.message.contains("more than one"), "{e}");
    let mut c = catalog();
    c.device_types[0].current = false;
    assert!(by(&c, PRO).unwrap_err().message.contains("stale"));
    // `pixel_unclassified` has no form factor in the shared catalog.
    let e = normalize(&req(am(json!({"platform": "android", "hardware": {"exact": "pixel_unclassified"}}))), &defaults(), &catalog())
        .unwrap_err();
    assert_eq!(e.code, Code::UnsupportedHardware);
    assert!(e.message.contains("no form factor"), "{e}");
}

#[test]
fn an_empty_or_stale_catalog_is_not_a_default() {
    // "keeps unavailable catalogs and invalid default policy distinct"
    let c = Catalog { revision: "empty".into(), ..Catalog::default() };
    let n = normalize(&req(am(json!({"platform": "ios"}))), &defaults(), &c).unwrap();
    assert_eq!(resolve(&n, &defaults(), &c).unwrap_err().code, Code::UnsupportedHardware, "no device types");
    let mut d = defaults();
    d.policy_version.clear();
    let e = normalize(&req(am(json!({"platform": "ios"}))), &d, &catalog()).unwrap_err();
    assert_eq!((e.code, e.field.as_deref()), (Code::InvalidRequirement, Some("defaults.policy_version")));
}

#[test]
fn preferred_release_then_highest_satisfying() {
    // "prefers configured release for major/minimum then falls back to highest satisfying"
    let r = resolved(am(json!({"platform": "ios", "os": {"major": 27}}))).unwrap();
    assert_eq!((r.os_version.as_str(), r.os_by), ("27", OsBy::Preferred), "27.0 beats the newer 27.0.1");
    let r = resolved(am(json!({"platform": "ios", "os": {"minimum": "27"}}))).unwrap();
    assert_eq!((r.os_version.as_str(), r.os_by), ("27", OsBy::Preferred));
    let mut d = defaults();
    d.ios.os.preferred = "99".into();
    d.ios.os.selector = OsSpec::Minimum("27".into());
    let n = normalize(&req(am(json!({"platform": "ios", "os": {"major": 27}}))), &d, &catalog()).unwrap();
    let r = resolve(&n, &d, &catalog()).unwrap();
    assert_eq!((r.os_version.as_str(), r.os_by), ("27.0.1", OsBy::HighestSatisfying));
}

#[test]
fn resolution_is_independent_of_catalog_order() {
    // "resolution is independent of catalog ordering"
    let requests = [
        am(json!({"platform": "ios"})),
        am(json!({"platform": "ios", "os": {"minimum": "27.0.1"}})),
        am(json!({"platform": "ios", "form_factor": "foldable"})),
        am(json!({"platform": "android", "os": {"minimum": "15"}})),
        am(json!({"platform": "android", "os": {"major": 16}})),
    ];
    let mut reversed = catalog();
    reversed.runtimes.reverse();
    reversed.system_images.reverse();
    reversed.device_types.reverse();
    reversed.profiles.reverse();
    for request in requests {
        let n = norm(request.clone()).unwrap();
        assert_eq!(resolve(&n, &defaults(), &catalog()).unwrap(), resolve(&n, &defaults(), &reversed).unwrap(), "{request}");
    }
}

#[test]
fn an_exact_os_is_never_widened_or_repaired() {
    // "never widens exact OS or repairs an incompatible exact pair"
    assert_eq!(resolved(am(json!({"platform": "ios", "os": {"exact": "27.1"}}))).unwrap_err().code, Code::MissingRuntime);
    assert_eq!(
        resolved(am(json!({"platform": "ios", "os": {"exact": "27"}}))).unwrap().runtime,
        "com.apple.CoreSimulator.SimRuntime.iOS-27-0"
    );
    let mut c = catalog();
    c.runtimes[2].supported_device_types = Some(vec![PRO.into()]);
    let n = norm(am(json!({"platform": "ios", "os": {"exact": "28"}}))).unwrap();
    assert_eq!(resolve(&n, &defaults(), &c).unwrap_err().code, Code::RuntimeIncompatible, "the exact pair is kept, not moved to 27");
}

#[test]
fn provenance_keeps_the_effective_release_and_the_one_that_ran() {
    // "preserves original, effective, and resolved provenance"
    let original = req(am(json!({"platform": "ios", "hardware": {"archetype": "phone"}, "os": {"exact": "27.0"}})));
    assert_eq!(original.os, Some(OsSpec::Exact("27.0".into())), "original: the spelling as written");
    let n = normalize(&original, &defaults(), &catalog()).unwrap();
    assert_eq!(n.os, OsSpec::Exact("27".into()), "effective: canonical");
    assert!(n.provenance.defaulted.is_empty(), "nothing was defaulted: {:?}", n.provenance.defaulted);
    let r = resolve(&n, &defaults(), &catalog()).unwrap();
    assert_eq!((r.os_version.as_str(), r.os_by), ("27", OsBy::Exact), "resolved: the release that ran");
}

#[test]
fn an_unreadable_release_is_unusable_not_empty() {
    // "an installed iOS runtime with malformed version metadata stays catalog_metadata_invalid"
    let mut c = catalog();
    for r in &mut c.runtimes {
        r.os_version = Some("iOS-27".into());
    }
    let n = normalize(&req(am(json!({"platform": "ios"}))), &defaults(), &c).unwrap();
    let e = resolve(&n, &defaults(), &c).unwrap_err();
    assert_eq!(e.code, Code::MissingRuntime);
    assert!(e.message.contains("stale or incomplete"), "{e}");
}

// resolution.test.ts: "Android catalog and default resolution" and "image selection".

#[test]
fn android_resolves_configured_profiles_with_explicit_precision() {
    // "resolves only configured phone/tablet profiles with explicit image policy"
    let r = resolved(am(json!({"platform": "android"}))).unwrap();
    assert_eq!((r.hardware.as_str(), r.os_version.as_str(), r.api_level), ("pixel_phone", "15", Some(35)));
    let r = resolved(am(json!({"platform": "android", "form_factor": "tablet"}))).unwrap();
    assert_eq!(r.hardware, "pixel_tablet");
    assert_eq!(resolved(am(json!({"platform": "android", "form_factor": "foldable"}))).unwrap_err().code, Code::UnsupportedHardware);
}

#[test]
fn android_exact_precision_and_patch_metadata() {
    // "fails honestly when Android metadata cannot prove requested exact precision"
    for os in [json!({"exact": "15.1"}), json!({"exact": "16.0.1"})] {
        let e = resolved(am(json!({"platform": "android", "os": os}))).unwrap_err();
        assert_eq!(e.code, Code::MissingRuntime, "{os}");
    }
    // "uses exact patch metadata and keeps selection catalog-order independent"
    let r = resolved(am(json!({"platform": "android", "os": {"exact": "15.0.1"}}))).unwrap();
    assert_eq!((r.runtime.as_str(), r.precision), ("system-images;android-35.1;google_apis;arm64-v8a", Some(Precision::Patch)));
    let mut c = catalog();
    c.system_images.reverse();
    let n = norm(am(json!({"platform": "android", "os": {"exact": "15.0.1"}}))).unwrap();
    assert_eq!(resolve(&n, &defaults(), &c).unwrap().runtime, "system-images;android-35.1;google_apis;arm64-v8a");
}

#[test]
fn android_missing_defaults_and_stale_sources_differ() {
    // "reports missing defaults and stale source metadata distinctly"
    let mut d = defaults();
    d.android.hardware.clear();
    let n = norm(am(json!({"platform": "android"}))).unwrap();
    let e = resolve(&n, &d, &catalog()).unwrap_err();
    assert_eq!(e.code, Code::UnsupportedHardware);
    assert!(e.message.contains("defaults.android.hardware.phone"), "{e}");
    let mut c = catalog();
    c.system_images.iter_mut().for_each(|i| i.current = false);
    let e = resolve(&n, &defaults(), &c).unwrap_err();
    assert_eq!(e.code, Code::MissingRuntime);
    assert!(e.message.contains("stale"), "{e}");
    let mut c = catalog();
    c.profiles[0].current = false;
    assert!(resolve(&n, &defaults(), &c).unwrap_err().message.contains("stale"));
}

#[test]
fn android_flavor_abi_and_package_order() {
    let mut c = catalog();
    let mut play = image(36, "16", Precision::Major, "system-images;android-36;google_apis_playstore;arm64-v8a");
    play.flavor = "google_apis_playstore".into();
    let plain = c.system_images[2].clone();
    let n = norm(am(json!({"platform": "android", "os": {"exact": "16"}}))).unwrap();
    // "prefers google_apis over google_apis_playstore regardless of catalog order"
    c.system_images = vec![play.clone(), plain.clone()];
    assert_eq!(resolve(&n, &defaults(), &c).unwrap().flavor.as_deref(), Some("google_apis"));
    // "falls back to package order when no google_apis image is installed"
    let mut other = play.clone();
    other.flavor = "default".into();
    other.package = "system-images;android-36;default;arm64-v8a".into();
    c.system_images = vec![play, other];
    assert_eq!(resolve(&n, &defaults(), &c).unwrap().runtime, "system-images;android-36;default;arm64-v8a");
}

#[test]
fn an_unrecognized_release_does_not_poison_other_selectors() {
    // "an installed image with an unrecognized release does not poison other selectors (#12788)"
    let mut c = catalog();
    let mut future = image(99, "16", Precision::Major, "system-images;android-99;google_apis;arm64-v8a");
    future.os_version = None;
    c.system_images.push(future);
    assert_eq!(resolve(&norm(am(json!({"platform": "android"}))).unwrap(), &defaults(), &c).unwrap().os_version, "15");
    let n = norm(am(json!({"platform": "android", "os": {"major": 99}}))).unwrap();
    assert_eq!(resolve(&n, &defaults(), &c).unwrap_err().code, Code::MissingRuntime);
}

#[test]
fn an_api_level_as_os_names_the_release() {
    // "an API level used as os names the release version in the error"
    for os in [json!({"major": 35}), json!({"exact": "35"}), json!({"minimum": "36"})] {
        let e = resolved(am(json!({"platform": "android", "os": os}))).unwrap_err();
        assert_eq!(e.code, Code::MissingRuntime, "{os}");
        assert!(e.message.contains("API level"), "{os}: {e}");
    }
    let e = resolved(am(json!({"platform": "android", "os": {"exact": "35"}}))).unwrap_err();
    assert!(e.message.contains("API level 35 is Android 15"), "{e}");
    // The release spelling resolves; the QPR and API spellings are not versions at all.
    assert_eq!(resolved(am(json!({"platform": "android", "os": {"exact": "16"}}))).unwrap().api_level, Some(36));
    for os in [json!({"exact": "16 QPR2"}), json!({"exact": "API-36"})] {
        assert_eq!(code(from_automobile_v1(&am_v1(&json!({"platform": "android", "os": os})))), Code::InvalidRequirement, "{os}");
    }
}

// foldable.test.ts.

fn foldable_catalog() -> Catalog {
    let mut c = catalog();
    c.profiles = vec![AvdProfile { id: "pixel_9_pro_fold".into(), form_factor: Some(F::Foldable), current: true }];
    c
}

fn foldable_defaults() -> Defaults {
    let mut d = defaults();
    d.android.hardware.insert(F::Foldable, "pixel_9_pro_fold".into());
    d
}

#[test]
fn android_foldable_resolves_through_the_host_mapping() {
    // "foldable parsing, omitted normalization, host mapping and RAM resolution" (RAM sizing is
    // the host's `memoryMb`, which simee does not carry).
    let (c, d) = (foldable_catalog(), foldable_defaults());
    let v1 = from_automobile_v1(&json!({"schemaVersion": 1, "platform": "android", "hardware": {"kind": "archetype", "archetype": "foldable"}, "os": {"kind": "omitted"}})).unwrap();
    let n = normalize(&v1, &d, &c).unwrap();
    assert_eq!((n.form_factor, n.sub_platform), (F::Foldable, ANDROID));
    assert_eq!(resolve(&n, &d, &c).unwrap().hardware, "pixel_9_pro_fold");
    // The omitted selector and the explicit foldable archetype are one requirement.
    let omitted = normalize(&req(am(json!({"platform": "android", "form_factor": "foldable"}))), &d, &c).unwrap();
    assert_eq!(omitted.digest(), n.digest());
    // A watch archetype is not an Android hardware archetype.
    let watch = json!({"schemaVersion": 1, "platform": "android", "hardware": {"kind": "archetype", "archetype": "watch"}, "os": {"kind": "omitted"}});
    assert_eq!(code(from_automobile_v1(&watch)), Code::InvalidRequirement);
}

#[test]
fn unmapped_uninstalled_and_misclassified_foldables_fail_closed() {
    let n =
        normalize(&req(am(json!({"platform": "android", "form_factor": "foldable"}))), &foldable_defaults(), &foldable_catalog()).unwrap();
    let e = resolve(&n, &defaults(), &foldable_catalog()).unwrap_err();
    assert_eq!((e.code, e.retryable()), (Code::UnsupportedHardware, false));
    assert!(e.message.contains("defaults.android.hardware.foldable"), "{e}");
    assert_eq!(resolve(&n, &foldable_defaults(), &catalog()).unwrap_err().code, Code::UnsupportedHardware, "not installed");
    let mut phone = foldable_catalog();
    phone.profiles[0].form_factor = Some(F::Phone);
    let e = resolve(&n, &foldable_defaults(), &phone).unwrap_err();
    assert_eq!((e.code, e.retryable()), (Code::UnsupportedHardware, false));
}

#[test]
fn android_archetype_matching_is_strict_in_both_directions() {
    let d = foldable_defaults();
    for requested in [F::Phone, F::Tablet, F::Foldable] {
        let n = normalize(&req(am(json!({"platform": "android", "form_factor": requested.as_str()}))), &d, &foldable_catalog()).unwrap();
        for archetype in [F::Phone, F::Tablet, F::Foldable] {
            let m = n.matches(&android_device(None, Some(archetype), "15"));
            assert_eq!(m == Match::Match, requested == archetype, "{requested:?} vs {archetype:?}");
        }
    }
}

// exactProfile.test.ts.

fn profile_catalog() -> Catalog {
    let mut c = catalog();
    let profile = |id: &str, ff: Option<F>, current| AvdProfile { id: id.into(), form_factor: ff, current };
    c.profiles = vec![
        profile("pixel_phone", Some(F::Phone), true),
        profile("pixel_9", Some(F::Phone), true),
        profile("pixel_tablet", Some(F::Tablet), true),
        profile("pixel_9_pro_fold", Some(F::Foldable), true),
        profile("unclassified", None, true),
        profile("stale_profile", Some(F::Phone), false),
    ];
    c
}

fn profile_req(id: &str, os: Option<Value>) -> Requirement {
    req(am(json!({"platform": "android", "hardware": {"exact": id}, "os": os.unwrap_or(Value::Null)})))
}

#[test]
fn an_exact_profile_resolves_to_exactly_that_profile() {
    let (c, d) = (profile_catalog(), defaults());
    let parsed = from_automobile_v1(&json!({"schemaVersion": 1, "platform": "android", "hardware": {"kind": "exact-profile", "profileId": "pixel_9"}, "os": {"kind": "omitted"}})).unwrap();
    assert_eq!(parsed, profile_req("pixel_9", None));
    for bad in
        [json!({"kind": "exact-profile", "profileId": ""}), json!({"kind": "exact-profile", "profileId": "pixel_9", "archetype": "phone"})]
    {
        let v1 = json!({"schemaVersion": 1, "platform": "android", "hardware": bad, "os": {"kind": "omitted"}});
        assert_eq!(code(from_automobile_v1(&v1)), Code::InvalidRequirement, "{bad}");
    }
    let n = normalize(&parsed, &d, &c).unwrap();
    assert_eq!(
        (n.form_factor, n.provenance.defaulted.as_slice()),
        (F::Phone, [Defaulted::Os].as_slice()),
        "the profile carries its form factor"
    );
    let r = resolve(&n, &d, &c).unwrap();
    assert_eq!((r.hardware.as_str(), r.hardware_by, r.os_version.as_str()), ("pixel_9", HardwareBy::Exact, "15"));
    assert!(r.hardware_path.is_empty());
    // "a mapping naming the profile wins": a host mapping to another profile never replaces it.
    let fold = normalize(&profile_req("pixel_9_pro_fold", None), &d, &c).unwrap();
    assert_eq!(resolve(&fold, &d, &c).unwrap().hardware, "pixel_9_pro_fold", "served though the host maps no foldable");
}

#[test]
fn an_exact_profile_combines_with_os_selectors() {
    let (c, d) = (profile_catalog(), defaults());
    let n = normalize(&profile_req("pixel_tablet", Some(json!({"major": 16}))), &d, &c).unwrap();
    let r = resolve(&n, &d, &c).unwrap();
    assert_eq!((r.hardware.as_str(), r.os_version.as_str(), r.api_level), ("pixel_tablet", "16", Some(36)));
    assert_eq!(n.form_factor, F::Tablet);
}

#[test]
fn an_exact_profile_that_cannot_be_served_is_refused_up_front() {
    let (c, d) = (profile_catalog(), defaults());
    let e = normalize(&profile_req("pixel_10", None), &d, &c).unwrap_err();
    assert_eq!((e.code, e.retryable()), (Code::UnsupportedHardware, false));
    assert!(e.message.contains("pixel_10"), "{e}");
    let e = normalize(&profile_req("unclassified", None), &d, &c).unwrap_err();
    assert_eq!(e.code, Code::UnsupportedHardware);
    assert!(e.message.contains("no form factor"), "{e}");
    // AutoMobile answers `catalog_metadata_invalid` for a stale profile; simee has four codes.
    let e = normalize(&profile_req("stale_profile", None), &d, &c).unwrap_err();
    assert_eq!(e.code, Code::UnsupportedHardware);
    assert!(e.message.contains("stale"), "{e}");
}

#[test]
fn pool_reuse_needs_the_same_profile() {
    let (c, d) = (profile_catalog(), defaults());
    let n = normalize(&profile_req("pixel_9", None), &d, &c).unwrap();
    assert_eq!(n.matches(&android_device(Some("pixel_9"), Some(F::Phone), "15")), Match::Match);
    assert_eq!(n.matches(&android_device(Some("pixel_phone"), Some(F::Phone), "15")), Match::Mismatch(Mismatch::Hardware));
    assert_eq!(n.matches(&android_device(None, Some(F::Phone), "15")), Match::Mismatch(Mismatch::UnknownHardwareMetadata));
    // Sizing (`memoryMb`) is not part of simee's match: it is never a requirement field.
    // An archetype request still matches any profile of that archetype.
    let any = normalize(&req(am(json!({"platform": "android"}))), &d, &c).unwrap();
    assert_eq!(any.matches(&android_device(Some("pixel_9"), Some(F::Phone), "15")), Match::Match);
    assert_eq!(any.matches(&android_device(Some("pixel_tablet"), Some(F::Tablet), "15")), Match::Mismatch(Mismatch::Hardware));
}

// matching.test.ts.

#[test]
fn pro_and_pro_max_stay_distinct_without_display_names() {
    let pro = norm(am(json!({"platform": "ios", "hardware": {"exact": "iPhone18,1"}}))).unwrap();
    let pro_max = norm(am(json!({"platform": "ios", "hardware": {"exact": "iPhone18,2"}}))).unwrap();
    let device = |id| ios_device(Some(id), Some(F::Phone), Some("27.0"));
    assert_eq!(pro.matches(&device(PRO)), Match::Match);
    assert_eq!(pro.matches(&device(PRO_MAX)), Match::Mismatch(Mismatch::Hardware));
    assert_eq!(pro_max.matches(&device(PRO_MAX)), Match::Match);
    assert_eq!(pro_max.matches(&device(PRO)), Match::Mismatch(Mismatch::Hardware));
    assert_ne!(pro.digest(), pro_max.digest());
}

#[test]
fn ipad_sizes_are_distinct_device_types_and_a_family_matches_any() {
    // "keeps iPad family size in model-type membership" / "an omitted iPad size accepts any size":
    // simee names the size by device type; the tablet archetype is the any-size request.
    let mut c = catalog();
    let ipad13 = "com.apple.CoreSimulator.SimDeviceType.iPad-Air-13-M4";
    c.device_types.push(device_type(ipad13, "iPad16,2", "current-ipad-air-13", F::Tablet, "26"));
    let n11 = normalize(&req(am(json!({"platform": "ios", "hardware": {"exact": "iPad16,1"}}))), &defaults(), &c).unwrap();
    let any = normalize(&req(am(json!({"platform": "ios", "form_factor": "tablet"}))), &defaults(), &c).unwrap();
    let device = |id| ios_device(Some(id), Some(F::Tablet), Some("27.0"));
    assert_eq!(n11.matches(&device(IPAD_11)), Match::Match);
    assert_eq!(n11.matches(&device(ipad13)), Match::Mismatch(Mismatch::Hardware));
    assert_eq!((any.matches(&device(IPAD_11)), any.matches(&device(ipad13))), (Match::Match, Match::Match));
    assert_eq!(any.matches(&ios_device(Some(PRO), Some(F::Phone), Some("27.0"))), Match::Mismatch(Mismatch::Hardware));
}

#[test]
fn coarse_archetypes_match_classified_devices_only() {
    // "coarse explicit phone accepts any classified phone"
    let phone = norm(am(json!({"platform": "ios", "hardware": {"archetype": "phone"}}))).unwrap();
    for id in [PRO, PRO_MAX] {
        assert_eq!(phone.matches(&ios_device(Some(id), Some(F::Phone), Some("27.0"))), Match::Match);
    }
    assert_eq!(phone.matches(&ios_device(Some(DUO), Some(F::Foldable), Some("27.0"))), Match::Mismatch(Mismatch::Hardware));
    assert_eq!(phone.matches(&ios_device(Some(PRO), None, Some("27.0"))), Match::Mismatch(Mismatch::UnknownHardwareMetadata));
}

#[test]
fn os_predicates_compare_numeric_releases() {
    // "major and minimum predicates compare numeric releases"
    let at = |os: Value, version: &str| {
        norm(am(json!({"platform": "ios", "os": os}))).unwrap().matches(&ios_device(None, Some(F::Phone), Some(version)))
    };
    assert_eq!(at(json!({"major": 27}), "27.0.1"), Match::Match);
    assert_eq!(at(json!({"major": 27}), "28.0"), Match::Mismatch(Mismatch::Os));
    assert_eq!(at(json!({"major": 27}), "270"), Match::Mismatch(Mismatch::Os), "not a string prefix");
    assert_eq!(at(json!({"minimum": "27.0.1"}), "27.0"), Match::Mismatch(Mismatch::Os));
    assert_eq!(at(json!({"minimum": "27"}), "27.0.0"), Match::Match);
    assert_eq!(at(json!({"minimum": "26.4"}), "26.10"), Match::Match, "10 is above 4");
    assert_eq!(at(json!({"exact": "27.0"}), "27.0.0"), Match::Match);
}

#[test]
fn stale_and_unknown_candidates_never_match() {
    // "rejects stale and unknown candidate metadata"
    let n = norm(am(json!({"platform": "ios"}))).unwrap();
    let stale = DeviceProfile { current: false, ..ios_device(Some(PRO), Some(F::Phone), Some("27.0")) };
    assert_eq!(n.matches(&stale), Match::Mismatch(Mismatch::StaleMetadata));
    for version in [None, Some("27L"), Some("")] {
        assert_eq!(n.matches(&ios_device(Some(PRO), Some(F::Phone), version)), Match::Mismatch(Mismatch::UnknownOsMetadata), "{version:?}");
    }
}

#[test]
fn android_matching_ignores_profile_names() {
    // "matches Android phone/tablet predicates without profile-name semantics"
    let phone = norm(am(json!({"platform": "android"}))).unwrap();
    assert_eq!(phone.matches(&android_device(Some("pixel_tablet"), Some(F::Phone), "15")), Match::Match, "the form factor decides");
    assert_eq!(phone.matches(&android_device(Some("pixel_phone"), Some(F::Tablet), "15")), Match::Mismatch(Mismatch::Hardware));
    let major = norm(am(json!({"platform": "android", "os": {"major": 15}}))).unwrap();
    assert_eq!(major.matches(&android_device(None, Some(F::Phone), "15")), Match::Match);
    assert_eq!(major.matches(&android_device(None, Some(F::Phone), "16")), Match::Mismatch(Mismatch::Os));
    assert_eq!(major.matches(&ios_device(None, Some(F::Phone), Some("15"))), Match::Mismatch(Mismatch::Platform));
}

// watch.test.ts: simee has no watch spec (a runtime and a device type, no version).

#[test]
fn a_watch_spec_is_refused_with_its_reason() {
    // "iOS and Android requests keep their shapes and refuse a watch spec"
    let watch = json!({"schemaVersion": 1, "platform": "watchos", "spec": {"runtime": "com.apple.CoreSimulator.SimRuntime.watchOS-11-0", "deviceType": "com.apple.CoreSimulator.SimDeviceType.Apple-Watch-Series-10-46mm"}});
    let e = from_automobile_v1(&watch).unwrap_err();
    assert_eq!((e.code, e.retryable()), (Code::UnsupportedHardware, false));
    assert!(e.message.contains("form_factor watch"), "{e}");
    for platform in ["ios", "android"] {
        let mut v = json!({"schemaVersion": 1, "platform": platform, "hardware": {"kind": "omitted"}, "os": {"kind": "omitted"}});
        v["spec"] = watch["spec"].clone();
        assert_eq!(code(from_automobile_v1(&v)), Code::InvalidRequirement, "{platform}");
    }
    // "a watch request never resolves through iOS/Android host defaults": no defaults are read.
    let e = from_automobile_v1(&json!({"schemaVersion": 1, "platform": "watchos"})).unwrap_err();
    assert_eq!(e.code, Code::UnsupportedHardware);
}

// capability.test.ts.

#[test]
fn a_host_with_only_an_old_runtime_serves_a_named_os_only() {
    // "a 26.5-only host can run a Duo with a named OS but not with the OS omitted"
    let mut c = catalog();
    c.runtimes = vec![runtime("com.apple.CoreSimulator.SimRuntime.iOS-26-5", "26.5")];
    c.device_types[3].min_os = Some("26".into());
    let d = defaults();
    let named = normalize(&req(am(json!({"platform": "ios", "form_factor": "foldable", "os": {"exact": "26.5"}}))), &d, &c).unwrap();
    assert_eq!(resolve(&named, &d, &c).unwrap().os_version, "26.5");
    let omitted = normalize(&req(am(json!({"platform": "ios", "form_factor": "foldable"}))), &d, &c).unwrap();
    assert_eq!(resolve(&omitted, &d, &c).unwrap_err().code, Code::MissingRuntime, "the Duo default needs 27 or later");
}

#[test]
fn a_host_with_the_default_runtime_resolves_an_omitted_os_to_it() {
    // "a host with the default runtime resolves an omitted Duo OS to it" / "a phone with the OS
    // omitted reports the platform default"
    let r = resolved(am(json!({"platform": "ios", "form_factor": "foldable"}))).unwrap();
    assert_eq!((r.os_version.as_str(), r.os_by), ("28", OsBy::Preferred));
    let r = resolved(am(json!({"platform": "ios"}))).unwrap();
    assert_eq!((r.os_version.as_str(), r.os_by), ("27", OsBy::Exact));
}

#[test]
fn hardware_the_catalog_cannot_serve_has_no_resolved_os() {
    // "hardware the catalog cannot serve answers unsatisfiable with no resolved OS"
    let c = Catalog { runtimes: catalog().runtimes, revision: "r".into(), ..Catalog::default() };
    let n = normalize(&req(am(json!({"platform": "ios"}))), &defaults(), &c).unwrap();
    assert_eq!(resolve(&n, &defaults(), &c).unwrap_err().code, Code::UnsupportedHardware);
}

// resolution.test.ts: a Duo is not a phone or a tablet.

#[test]
fn a_foldable_default_on_the_phone_path_fails_resolution() {
    // "a known Duo farther down a phone default path fails normal resolution"
    let mut d = defaults();
    d.ios.hardware.insert(F::Phone, DUO.into());
    let n = normalize(&req(am(json!({"platform": "ios"}))), &d, &catalog()).unwrap();
    let e = resolve(&n, &d, &catalog()).unwrap_err();
    assert_eq!((e.code, e.retryable()), (Code::UnsupportedHardware, false));
    assert!(e.message.contains("is a foldable"), "{e}");
}

#[test]
fn a_duo_is_distinct_from_phone_and_tablet() {
    // "Duo remains distinct from %s even when its name starts with iPhone"
    for archetype in ["phone", "tablet"] {
        let n = norm(am(json!({"platform": "ios", "hardware": {"archetype": archetype}, "os": {"major": 27}}))).unwrap();
        assert_eq!(n.matches(&ios_device(Some(DUO), Some(F::Foldable), Some("27"))), Match::Mismatch(Mismatch::Hardware), "{archetype}");
    }
}

// capability.test.ts: request errors.

#[test]
fn malformed_and_watch_requests_are_refused() {
    // "malformed and watch requests fail as invalid_request": a malformed one does; a watch spec
    // is `unsupported_hardware` here, since it is a real device kind simee has no spelling for.
    assert_eq!(code(from_automobile_v1(&json!({}))), Code::InvalidRequirement);
    assert_eq!(
        code(from_automobile_v1(
            &json!({"schemaVersion": 1, "platform": "watchos", "spec": {"runtime": "watchOS-11", "deviceType": "Apple-Watch"}})
        )),
        Code::UnsupportedHardware
    );
}
