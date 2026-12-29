#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};

use super::*;
use crate::form_factor::FormFactor as F;
use crate::platform::{AndroidOs, AppleOs, SubPlatform};

const PRO: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro";
const PRO_MAX: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro-Max";
const IPAD_11: &str = "com.apple.CoreSimulator.SimDeviceType.iPad-Air-11-M4";
const DUO: &str = "com.example.CoreSimulator.SimDeviceType.iPhone-Duo";
const IOS: SubPlatform = SubPlatform::Apple(AppleOs::Ios);
const ANDROID: SubPlatform = SubPlatform::Android(AndroidOs::Mobile);

fn device_type(id: &str, model: &str, alias: &str, form_factor: F, min: &str) -> DeviceType {
    DeviceType {
        id: id.into(),
        model_identifier: Some(model.into()),
        aliases: vec![alias.into()],
        form_factor,
        min_os: Some(min.into()),
        max_os: None,
        current: true,
    }
}

fn runtime(id: &str, version: &str) -> Runtime {
    Runtime {
        id: id.into(),
        sub_platform: IOS,
        os_version: Some(version.into()),
        installed: true,
        current: true,
        supported_device_types: None,
    }
}

fn image(api: u32, version: &str, precision: Precision, package: &str) -> SystemImage {
    SystemImage {
        package: package.into(),
        sub_platform: ANDROID,
        os_version: Some(version.into()),
        precision,
        api_level: api,
        abi: "arm64-v8a".into(),
        flavor: "google_apis".into(),
        installed: true,
        current: true,
    }
}

fn catalog() -> Catalog {
    Catalog {
        revision: "catalog-1".into(),
        device_types: vec![
            device_type(PRO, "iPhone18,1", "current-pro", F::Phone, "26"),
            device_type(PRO_MAX, "iPhone18,2", "current-pro-max", F::Phone, "26"),
            device_type(IPAD_11, "iPad16,1", "current-ipad-air-11", F::Tablet, "26"),
            device_type(DUO, "iPhoneDuo1,1", "duo-preview", F::Foldable, "27"),
        ],
        profiles: vec![
            AvdProfile { id: "pixel_phone".into(), form_factor: Some(F::Phone), current: true },
            AvdProfile { id: "pixel_tablet".into(), form_factor: Some(F::Tablet), current: true },
            AvdProfile { id: "pixel_unclassified".into(), form_factor: None, current: true },
        ],
        runtimes: vec![
            runtime("com.apple.CoreSimulator.SimRuntime.iOS-27-0", "27.0"),
            runtime("com.apple.CoreSimulator.SimRuntime.iOS-27-0-1", "27.0.1"),
            runtime("com.apple.CoreSimulator.SimRuntime.iOS-28-0", "28"),
        ],
        system_images: vec![
            image(35, "15", Precision::Major, "system-images;android-35;google_apis;arm64-v8a"),
            image(35, "15.0.1", Precision::Patch, "system-images;android-35.1;google_apis;arm64-v8a"),
            image(36, "16", Precision::Major, "system-images;android-36;google_apis;arm64-v8a"),
        ],
        host_abis: vec!["arm64-v8a".into()],
        ios_push: true,
    }
}

fn platform_defaults(form_factor: F, hardware: &[(F, &str)], os: OsSpec, preferred: &str) -> PlatformDefaults {
    PlatformDefaults {
        form_factor,
        hardware: hardware.iter().map(|(f, h)| (*f, (*h).to_owned())).collect(),
        os: OsDefault { selector: os, preferred: preferred.into() },
        os_by_form_factor: BTreeMap::new(),
    }
}

fn defaults() -> Defaults {
    let mut ios =
        platform_defaults(F::Phone, &[(F::Phone, PRO_MAX), (F::Tablet, IPAD_11), (F::Foldable, DUO)], OsSpec::Exact("27.0".into()), "27.0");
    ios.os_by_form_factor.insert(F::Foldable, OsDefault { selector: OsSpec::Minimum("27".into()), preferred: "28".into() });
    Defaults {
        policy_version: "defaults-1".into(),
        ios,
        android: platform_defaults(F::Phone, &[(F::Phone, "pixel_phone"), (F::Tablet, "pixel_tablet")], OsSpec::Exact("15".into()), "15"),
    }
}

fn req(value: Value) -> Requirement {
    Requirement::from_json(&value).unwrap()
}

fn norm(value: Value) -> Result<Normalized, Refusal> {
    normalize(&req(value), &defaults(), &catalog())
}

fn code<T: std::fmt::Debug>(r: Result<T, Refusal>) -> Code {
    r.unwrap_err().code
}

// Defaulting and provenance.

#[test]
fn defaulting_records_provenance() {
    let n = norm(json!({"platform": "ios"})).unwrap();
    assert_eq!((n.form_factor, n.sub_platform), (F::Phone, IOS));
    assert_eq!(n.hardware, Hardware::Archetype(Archetype(F::Phone)));
    assert_eq!(n.os, OsSpec::Exact("27".into()), "27.0 is canonicalized");
    assert_eq!(n.provenance.defaulted, [Defaulted::FormFactor, Defaulted::Hardware, Defaulted::Os]);
    assert_eq!((n.provenance.policy_version.as_str(), n.provenance.catalog_revision.as_str()), ("defaults-1", "catalog-1"));

    let n = norm(json!({"platform": "android", "form_factor": "tablet", "os": {"major": 16}})).unwrap();
    assert_eq!(n.provenance.defaulted, [Defaulted::Hardware], "the form factor and OS were requested");
    assert_eq!(n.sub_platform, ANDROID);

    let n = norm(json!({"platform": "ios", "hardware": {"exact": "current-pro"}, "os": {"minimum": "26.4"}})).unwrap();
    assert!(n.provenance.defaulted.is_empty());
    assert_eq!(n.hardware, Hardware::Exact(PRO.into()), "an alias becomes the device type");
}

#[test]
fn an_omitted_os_takes_the_form_factor_default() {
    let n = norm(json!({"platform": "ios", "form_factor": "foldable"})).unwrap();
    assert_eq!(n.os, OsSpec::Minimum("27".into()));
    assert_eq!(n.provenance.os_default_form_factor, Some(F::Foldable));
    let n = norm(json!({"platform": "ios", "form_factor": "foldable", "os": {"exact": "27.0.1"}})).unwrap();
    assert_eq!((n.os, n.provenance.os_default_form_factor), (OsSpec::Exact("27.0.1".into()), None), "a requested OS is kept");
}

#[test]
fn a_default_os_that_misses_its_own_predicate_is_refused() {
    let mut d = defaults();
    d.android.os.preferred = "16".into();
    assert_eq!(code(normalize(&req(json!({"platform": "android"})), &d, &catalog())), Code::InvalidRequirement);
    d.policy_version.clear();
    assert_eq!(code(normalize(&req(json!({"platform": "ios"})), &d, &catalog())), Code::InvalidRequirement);
}

#[test]
fn two_spellings_share_a_digest() {
    let spellings = [
        json!({"platform": "ios"}),
        json!({"platform": "ios", "form_factor": "phone"}),
        json!({"platform": "ios", "sub_platform": "ios", "hardware": {"archetype": "phone"}, "os": {"exact": "27.0.0"}}),
        json!({"platform": "ios", "hardware": {"archetype": "phone"}, "os": {"exact": "027.0"}, "apps": ["com.a", "com.b"]}),
        json!({"platform": "ios", "os": {"exact": "27"}, "apps": ["com.b", "com.a", "com.a"]}),
    ];
    let digests: Vec<String> = spellings.into_iter().map(|s| norm(s).unwrap().digest()).collect();
    assert!(digests.iter().all(|d| *d == digests[0]), "{digests:?}");
    assert_eq!(digests[0].len(), 64);

    let alias = norm(json!({"platform": "ios", "hardware": {"exact": "iPhone18,2"}})).unwrap();
    let id = norm(json!({"platform": "ios", "hardware": {"exact": PRO_MAX}})).unwrap();
    assert_eq!(alias.digest(), id.digest(), "a model and its device type id are one hardware");
    assert_ne!(alias.digest(), norm(json!({"platform": "ios"})).unwrap().digest(), "an exact model is not the archetype");
    assert_ne!(norm(json!({"platform": "ios", "state": "golden"})).unwrap().digest(), digests[0]);
    assert_ne!(norm(json!({"platform": "ios", "os": {"minimum": "27"}})).unwrap().digest(), digests[0]);
}

#[test]
fn canonical_json_is_sorted_and_stable() {
    let n = norm(json!({"platform": "android", "os": {"major": 16}, "apps": ["x"]})).unwrap();
    assert_eq!(
        n.canonical_json(),
        r#"{"form_factor":"phone","hardware":{"archetype":"phone"},"os":{"major":16},"platform":"android","state":null,"sub_platform":"android"}"#
    );
}

// Refusals.

#[test]
fn every_refusal_code_fires_and_none_is_retryable() {
    let invalid = norm(json!({"platform": "ios", "os": {"exact": "api-36"}})).unwrap_err();
    assert_eq!((invalid.code, invalid.field.as_deref()), (Code::InvalidRequirement, Some("os.exact")));

    let hardware = norm(json!({"platform": "ios", "hardware": {"exact": "iPhone-99"}})).unwrap_err();
    assert_eq!(hardware.code, Code::UnsupportedHardware);

    let n = norm(json!({"platform": "ios", "os": {"major": 30}})).unwrap();
    let missing = resolve(&n, &defaults(), &catalog()).unwrap_err();
    assert_eq!(missing.code, Code::MissingRuntime);

    // The Duo needs 27; a 26.5 runtime is installed and the request pins it.
    let mut c = catalog();
    c.runtimes = vec![runtime("com.apple.CoreSimulator.SimRuntime.iOS-26-5", "26.5")];
    let n = normalize(&req(json!({"platform": "ios", "hardware": {"exact": "duo-preview"}, "os": {"exact": "26.5"}})), &defaults(), &c)
        .unwrap();
    let incompatible = resolve(&n, &defaults(), &c).unwrap_err();
    assert_eq!(incompatible.code, Code::RuntimeIncompatible);

    for e in [&invalid, &hardware, &missing, &incompatible] {
        assert!(!e.retryable());
        assert_eq!(e.to_json()["retryable"], false);
        assert_eq!(e.to_json()["code"], e.code.as_str());
    }
    let names: Vec<&str> = Code::ALL.iter().map(|c| c.as_str()).collect();
    assert_eq!(names, ["invalid_requirement", "unsupported_hardware", "missing_runtime", "runtime_incompatible"]);
}

#[test]
fn malformed_requests_are_invalid() {
    for bad in [
        json!({"platform": "windows"}),
        json!({"platform": "ios", "slot": 3}),
        json!({"platform": "ios", "hardware": {"exact": "x", "archetype": "phone"}}),
        json!({"platform": "ios", "os": {"minimum": 27}}),
        json!({"platform": "ios", "os": {"major": 27, "minimum": "26"}}),
        json!({"platform": "ios", "os": {"api": 36}}),
        json!({"platform": "ios", "hardware": {"archetype": "laptop"}}),
        json!("ios"),
    ] {
        assert_eq!(code(Requirement::from_json(&bad)), Code::InvalidRequirement, "{bad}");
    }
    for bad in [
        json!({"platform": "ios", "os": {"major": 0}}),
        json!({"platform": "ios", "os": {"minimum": "26.0-qpr1"}}),
        json!({"platform": "ios", "apps": [""]}),
        json!({"platform": "ios", "state": ""}),
        json!({"platform": "ios", "sub_platform": "wearos"}),
        json!({"platform": "ios", "form_factor": "tablet", "hardware": {"archetype": "phone"}}),
        json!({"platform": "ios", "form_factor": "tablet", "hardware": {"exact": PRO}}),
    ] {
        assert_eq!(code(norm(bad.clone())), Code::InvalidRequirement, "{bad}");
    }
}

#[test]
fn an_unsupported_kind_is_rejected() {
    // No tvOS foldable: a foldable is an iOS device (the iPhone Duo), whatever sub-platform is named.
    let e = norm(json!({"platform": "ios", "sub_platform": "tvos", "form_factor": "foldable"})).unwrap_err();
    assert_eq!((e.code, e.field.as_deref()), (Code::InvalidRequirement, Some("sub_platform")));
    assert_eq!(code(norm(json!({"platform": "android", "sub_platform": "wearos", "form_factor": "tablet"}))), Code::InvalidRequirement);
    // A sub-platform alone names its form factor.
    let n = norm(json!({"platform": "ios", "sub_platform": "tvos"}));
    assert_eq!(n.unwrap().form_factor, F::Tv);
    // The pair Kind::new refuses is refused here, whatever the reason.
    for (p, f, ok) in crate::form_factor::matrix().into_iter().map(|(f, p, k)| (p, f, k.is_ok())) {
        let r = norm(json!({"platform": p, "form_factor": f}));
        assert_eq!(ok, !matches!(&r, Err(e) if e.field.as_deref() == Some("form_factor")), "{p:?} {f:?}");
    }
}

// Catalog resolution.

#[test]
fn resolution_descends_from_the_archetype_to_exact_hardware_and_runtime() {
    let r = resolve(&norm(json!({"platform": "ios"})).unwrap(), &defaults(), &catalog()).unwrap();
    assert_eq!((r.hardware.as_str(), r.hardware_by), (PRO_MAX, HardwareBy::ArchetypeDefault));
    assert_eq!(r.hardware_path, ["phone", PRO_MAX]);
    assert_eq!((r.runtime.as_str(), r.os_version.as_str(), r.os_by), ("com.apple.CoreSimulator.SimRuntime.iOS-27-0", "27", OsBy::Exact));
    assert_eq!(r.compatibility, Compatibility::Supported, "the model's bounds are evidence");

    let r = resolve(
        &norm(json!({"platform": "ios", "hardware": {"exact": "iPhone18,1"}, "os": {"major": 27}})).unwrap(),
        &defaults(),
        &catalog(),
    )
    .unwrap();
    assert_eq!((r.hardware.as_str(), r.hardware_by), (PRO, HardwareBy::Exact));
    assert_eq!(r.os_by, OsBy::Preferred, "27.0 is the host's preferred release");

    let r = resolve(&norm(json!({"platform": "ios", "os": {"minimum": "27.0.1"}})).unwrap(), &defaults(), &catalog()).unwrap();
    assert_eq!((r.os_version.as_str(), r.os_by), ("28", OsBy::HighestSatisfying), "never silently the newest unless nothing is preferred");
}

#[test]
fn a_form_factor_os_default_resolves_with_its_own_preferred_release() {
    let r = resolve(&norm(json!({"platform": "ios", "form_factor": "foldable"})).unwrap(), &defaults(), &catalog()).unwrap();
    assert_eq!((r.hardware.as_str(), r.os_version.as_str(), r.os_by), (DUO, "28", OsBy::Preferred));
}

#[test]
fn an_exact_os_considers_only_numerically_equal_releases() {
    let r = resolve(&norm(json!({"platform": "ios", "os": {"exact": "27.0.1"}})).unwrap(), &defaults(), &catalog()).unwrap();
    assert_eq!(r.runtime, "com.apple.CoreSimulator.SimRuntime.iOS-27-0-1");
    let e = resolve(&norm(json!({"platform": "ios", "os": {"exact": "27.1"}})).unwrap(), &defaults(), &catalog()).unwrap_err();
    assert_eq!(e.code, Code::MissingRuntime);
}

#[test]
fn a_runtime_that_lacks_the_model_is_skipped_unless_pinned() {
    let mut c = catalog();
    c.runtimes[2].supported_device_types = Some(vec![PRO.into()]);
    let n = norm(json!({"platform": "ios", "os": {"minimum": "27"}})).unwrap();
    let r = resolve(&n, &defaults(), &c).unwrap();
    assert_eq!(r.os_version, "27", "28 omits the Pro Max");
    let pinned = norm(json!({"platform": "ios", "os": {"exact": "28"}})).unwrap();
    assert_eq!(resolve(&pinned, &defaults(), &c).unwrap_err().code, Code::RuntimeIncompatible);
}

#[test]
fn unknown_compatibility_when_nothing_bounds_the_pair() {
    let mut c = catalog();
    c.device_types[1].min_os = None;
    let r = resolve(&norm(json!({"platform": "ios"})).unwrap(), &defaults(), &c).unwrap();
    assert_eq!(r.compatibility, Compatibility::Unknown);
}

#[test]
fn stale_or_missing_metadata_is_not_a_runtime() {
    let mut c = catalog();
    for r in &mut c.runtimes {
        r.current = false;
    }
    let e = resolve(&norm(json!({"platform": "ios"})).unwrap(), &defaults(), &c).unwrap_err();
    assert_eq!(e.code, Code::MissingRuntime);
    assert!(e.message.contains("stale"), "{e}");
    c.device_types[1].current = false;
    assert_eq!(
        code(normalize(&req(json!({"platform": "ios", "hardware": {"exact": PRO_MAX}})), &defaults(), &c)),
        Code::UnsupportedHardware
    );
}

#[test]
fn a_form_factor_with_no_default_hardware_is_unsupported() {
    let n = norm(json!({"platform": "android", "form_factor": "foldable"})).unwrap();
    let e = resolve(&n, &defaults(), &catalog()).unwrap_err();
    assert_eq!(e.code, Code::UnsupportedHardware);
    assert!(e.message.contains("foldable"));
    let mut d = defaults();
    d.android.hardware.insert(F::Foldable, "pixel_phone".into());
    assert_eq!(resolve(&n, &d, &catalog()).unwrap_err().code, Code::UnsupportedHardware, "a phone profile is no foldable");
}

#[test]
fn android_profiles_and_images() {
    let n = norm(json!({"platform": "android", "hardware": {"exact": "pixel_tablet"}, "os": {"major": 15}})).unwrap();
    let r = resolve(&n, &defaults(), &catalog()).unwrap();
    assert_eq!((r.hardware.as_str(), r.hardware_by), ("pixel_tablet", HardwareBy::Exact));
    assert_eq!(r.runtime, "system-images;android-35;google_apis;arm64-v8a", "15 is preferred over 15.0.1");
    assert_eq!((r.api_level, r.precision), (Some(35), Some(Precision::Major)));

    assert_eq!(code(norm(json!({"platform": "android", "hardware": {"exact": "pixel_unclassified"}}))), Code::UnsupportedHardware);
    assert_eq!(code(norm(json!({"platform": "android", "hardware": {"exact": "nope"}}))), Code::UnsupportedHardware);

    let n = norm(json!({"platform": "android", "os": {"minimum": "15.0.1"}})).unwrap();
    let r = resolve(&n, &defaults(), &catalog()).unwrap();
    assert_eq!(r.os_version, "16", "the major-only 16 proves a later major");
}

#[test]
fn android_precision_and_api_level_hints() {
    let n = norm(json!({"platform": "android", "os": {"exact": "16.1"}})).unwrap();
    let e = resolve(&n, &defaults(), &catalog()).unwrap_err();
    assert_eq!(e.code, Code::MissingRuntime);
    assert!(e.message.contains("cannot prove"), "{e}");
    let n = norm(json!({"platform": "android", "os": {"major": 36}})).unwrap();
    let e = resolve(&n, &defaults(), &catalog()).unwrap_err();
    assert!(e.message.contains("API level 36 is Android 16"), "{e}");
}

#[test]
fn android_ties_prefer_runnable_abis_then_plain_google_apis() {
    let mut c = catalog();
    let mut x86 = image(36, "16", Precision::Major, "system-images;android-36;google_apis;x86_64");
    x86.abi = "x86_64".into();
    let mut play = image(36, "16", Precision::Major, "system-images;android-36;google_apis_playstore;arm64-v8a");
    play.flavor = "google_apis_playstore".into();
    c.system_images.extend([x86, play]);
    let n = norm(json!({"platform": "android", "os": {"major": 16}})).unwrap();
    let mut d = defaults();
    d.android.os.preferred = "16".into();
    d.android.os.selector = OsSpec::Major(16);
    assert_eq!(resolve(&n, &d, &c).unwrap().runtime, "system-images;android-36;google_apis;arm64-v8a");
    c.system_images.remove(2);
    assert_eq!(resolve(&n, &d, &c).unwrap().abi.as_deref(), Some("arm64-v8a"));
    c.host_abis = vec!["x86_64".into(), "arm64-v8a".into()];
    assert_eq!(resolve(&n, &d, &c).unwrap().abi.as_deref(), Some("x86_64"));
}

#[test]
fn real_push_picks_a_play_services_image_and_is_its_own_pool() {
    let mut c = catalog();
    let mut bare = image(36, "16", Precision::Major, "system-images;android-36;default;arm64-v8a");
    bare.flavor = "default".into();
    c.system_images = vec![bare];
    let plain = norm(json!({"platform": "android", "os": {"major": 16}})).unwrap();
    let push = norm(json!({"platform": "android", "os": {"major": 16}, "capabilities": ["real_push", "real_push"]})).unwrap();
    assert_eq!(push.capabilities, [Capability::RealPush]);
    assert!(!plain.canonical_json().contains("capabilities"), "a requirement without them keeps its digest");
    assert_ne!(plain.digest(), push.digest());
    assert_eq!(resolve(&plain, &defaults(), &c).unwrap().flavor.as_deref(), Some("default"));
    let e = resolve(&push, &defaults(), &c).unwrap_err();
    assert_eq!((e.code, e.field.as_deref()), (Code::MissingRuntime, Some("capabilities")), "{e}");
    let play = "system-images;android-36;google_apis_playstore;arm64-v8a";
    c.system_images.push(SystemImage { flavor: "google_apis_playstore".into(), ..image(36, "16", Precision::Major, play) });
    assert_eq!(resolve(&push, &defaults(), &c).unwrap().runtime, play);
    let ios = norm(json!({"platform": "ios", "capabilities": ["real_push"]})).unwrap();
    assert!(resolve(&ios, &defaults(), &c).is_ok());
    c.ios_push = false;
    assert_eq!(code(resolve(&ios, &defaults(), &c)), Code::MissingRuntime, "an Intel Mac");
    assert_eq!(code(Requirement::from_json(&json!({"platform": "ios", "capabilities": ["telepathy"]}))), Code::InvalidRequirement);
    // A device has it only when it is known to.
    let device = DeviceProfile { form_factor: Some(F::Phone), api_level: Some(36), ..DeviceProfile::new(Platform::Android) };
    let any = Normalized { os: OsSpec::ApiLevel(36), ..push };
    assert_eq!(any.matches(&device), Match::Mismatch(Mismatch::Capability));
    assert_eq!(any.matches(&DeviceProfile { capabilities: vec![Capability::RealPush], ..device }), Match::Match);
}

// Matching.

fn ios_device(hardware: Option<&str>, ff: Option<F>, version: Option<&str>) -> DeviceProfile {
    DeviceProfile {
        form_factor: ff,
        hardware: hardware.map(Into::into),
        os_version: version.map(Into::into),
        ..DeviceProfile::new(Platform::Ios)
    }
}

#[test]
fn matching_a_device_profile() {
    let phone = norm(json!({"platform": "ios", "os": {"major": 27}})).unwrap();
    assert_eq!(phone.matches(&ios_device(Some(PRO), Some(F::Phone), Some("27.9.4"))), Match::Match, "any phone of the major");
    assert_eq!(phone.matches(&ios_device(Some(PRO), Some(F::Phone), Some("28.0"))), Match::Mismatch(Mismatch::Os));
    assert_eq!(phone.matches(&ios_device(None, Some(F::Tablet), Some("27.0"))), Match::Mismatch(Mismatch::Hardware));
    assert_eq!(phone.matches(&ios_device(None, None, Some("27.0"))), Match::Mismatch(Mismatch::UnknownHardwareMetadata));
    assert_eq!(phone.matches(&ios_device(None, Some(F::Phone), None)), Match::Mismatch(Mismatch::UnknownOsMetadata));
    assert_eq!(phone.matches(&ios_device(None, Some(F::Phone), Some("api-36"))), Match::Mismatch(Mismatch::UnknownOsMetadata));
    let stale = DeviceProfile { current: false, ..ios_device(None, Some(F::Phone), Some("27.0")) };
    assert_eq!(phone.matches(&stale), Match::Mismatch(Mismatch::StaleMetadata));
    assert_eq!(phone.matches(&DeviceProfile::new(Platform::Android)), Match::Mismatch(Mismatch::Platform));

    let exact = norm(json!({"platform": "ios", "hardware": {"exact": "iPhone18,1"}, "os": {"exact": "27.0"}})).unwrap();
    assert_eq!(exact.matches(&ios_device(Some(PRO), Some(F::Phone), Some("27.0.0"))), Match::Match);
    assert_eq!(exact.matches(&ios_device(Some(PRO_MAX), Some(F::Phone), Some("27.0"))), Match::Mismatch(Mismatch::Hardware));
    assert_eq!(exact.matches(&ios_device(None, Some(F::Phone), Some("27.0"))), Match::Mismatch(Mismatch::UnknownHardwareMetadata));
}

#[test]
fn android_matching_needs_precision_evidence() {
    let n = norm(json!({"platform": "android", "os": {"minimum": "15.1"}})).unwrap();
    let device = |version: &str, precision| DeviceProfile {
        form_factor: Some(F::Phone),
        os_version: Some(version.into()),
        precision,
        ..DeviceProfile::new(Platform::Android)
    };
    assert_eq!(n.matches(&device("16", Some(Precision::Major))), Match::Match);
    assert_eq!(n.matches(&device("15.1", Some(Precision::Major))), Match::Mismatch(Mismatch::Os));
    assert_eq!(n.matches(&device("15.1", Some(Precision::Minor))), Match::Match);
    assert_eq!(n.matches(&device("16", None)), Match::Mismatch(Mismatch::UnknownOsMetadata));
}

// AutoMobile v1 (docs/how-it-works/session-requirements.md and its tests).

fn v1(value: Value) -> Result<Requirement, Refusal> {
    from_automobile_v1(&value)
}

fn normalized_v1(value: Value) -> Normalized {
    normalize(&v1(value).unwrap(), &defaults(), &catalog()).unwrap()
}

#[test]
fn documented_ios_requirements_convert() {
    let omitted = json!({"kind": "omitted"});
    let cases: Vec<(Value, Value)> = vec![
        (json!({"schemaVersion": 1, "platform": "ios", "hardware": omitted, "os": omitted}), json!({"platform": "ios"})),
        (
            json!({"schemaVersion": 1, "platform": "ios", "hardware": {"kind": "archetype", "archetype": "tablet"}, "os": omitted}),
            json!({"platform": "ios", "form_factor": "tablet", "hardware": {"archetype": "tablet"}}),
        ),
        (
            json!({"schemaVersion": 1, "platform": "ios", "hardware": {"kind": "archetype", "archetype": "duo"}, "os": {"kind": "minimum", "version": "27"}}),
            json!({"platform": "ios", "form_factor": "foldable", "hardware": {"archetype": "foldable"}, "os": {"minimum": "27"}}),
        ),
        (
            json!({"schemaVersion": 1, "platform": "ios", "hardware": {"kind": "exact-model", "model": {"namespace": "product-model", "value": "iPhone18,1"}}, "os": {"kind": "exact", "version": "27.0"}}),
            json!({"platform": "ios", "hardware": {"exact": "iPhone18,1"}, "os": {"exact": "27.0"}}),
        ),
        (
            json!({"schemaVersion": 1, "platform": "ios", "hardware": {"kind": "exact-model", "model": {"namespace": "alias", "value": "current-pro-max"}}, "os": {"kind": "major", "major": 27}}),
            json!({"platform": "ios", "hardware": {"exact": "current-pro-max"}, "os": {"major": 27}}),
        ),
        (
            json!({"schemaVersion": 1, "platform": "ios", "hardware": {"kind": "exact-model", "model": {"namespace": "simulator-device-type", "value": PRO}}, "os": omitted}),
            json!({"platform": "ios", "hardware": {"exact": PRO}}),
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(v1(input.clone()).unwrap(), req(expected), "{input}");
    }
}

#[test]
fn documented_android_requirements_convert() {
    let omitted = json!({"kind": "omitted"});
    let a = |hardware: Value, os: Value| json!({"schemaVersion": 1, "platform": "android", "hardware": hardware, "os": os});
    assert_eq!(v1(a(omitted.clone(), omitted.clone())).unwrap(), req(json!({"platform": "android"})));
    assert_eq!(
        v1(a(json!({"kind": "archetype", "archetype": "foldable"}), json!({"kind": "major", "major": 16}))).unwrap(),
        req(json!({"platform": "android", "form_factor": "foldable", "hardware": {"archetype": "foldable"}, "os": {"major": 16}}))
    );
    assert_eq!(
        v1(a(json!({"kind": "exact-profile", "profileId": "pixel_9"}), json!({"kind": "exact", "version": "15"}))).unwrap(),
        req(json!({"platform": "android", "hardware": {"exact": "pixel_9"}, "os": {"exact": "15"}}))
    );
}

#[test]
fn converted_requirements_normalize_to_the_expected_form() {
    let n = normalized_v1(
        json!({"schemaVersion": 1, "platform": "ios", "hardware": {"kind": "exact-model", "model": {"namespace": "alias", "value": "current-pro-max"}}, "os": {"kind": "exact", "version": "27.0.0"}}),
    );
    assert_eq!((n.platform, n.form_factor, n.sub_platform), (Platform::Ios, F::Phone, IOS));
    assert_eq!((n.hardware, n.os), (Hardware::Exact(PRO_MAX.into()), OsSpec::Exact("27".into())));
    assert!(n.provenance.defaulted.is_empty());

    let n = normalized_v1(
        json!({"schemaVersion": 1, "platform": "ios", "hardware": {"kind": "archetype", "archetype": "duo"}, "os": {"kind": "omitted"}}),
    );
    assert_eq!((n.form_factor, n.os), (F::Foldable, OsSpec::Minimum("27".into())));
    assert_eq!(n.provenance.defaulted, [Defaulted::Os]);

    // An omitted selector and the host default it becomes are one requirement.
    let a = normalized_v1(json!({"schemaVersion": 1, "platform": "android", "hardware": {"kind": "omitted"}, "os": {"kind": "omitted"}}));
    let b = normalized_v1(
        json!({"schemaVersion": 1, "platform": "android", "hardware": {"kind": "archetype", "archetype": "phone"}, "os": {"kind": "exact", "version": "15.0"}}),
    );
    assert_eq!(a.digest(), b.digest());
    assert_eq!(a.provenance.defaulted, [Defaulted::FormFactor, Defaulted::Hardware, Defaulted::Os]);
}

#[test]
fn automobile_parsing_matches_its_tests() {
    let ok = json!({"schemaVersion": 1, "platform": "ios", "hardware": {"kind": "omitted"}, "os": {"kind": "omitted"}});
    assert!(v1(ok.clone()).is_ok());
    let with = |k: &str, v: Value| {
        let mut o = ok.clone();
        o[k] = v;
        o
    };
    let invalid = [
        with("schemaVersion", json!(2)),
        with("slot", json!(1)),
        with("pool", json!("a")),
        with("platform", json!("windows")),
        with("hardware", json!({"archetype": "phone"})),
        with("hardware", json!({"kind": "archetype", "archetype": "foldable"})),
        with("hardware", json!({"kind": "archetype", "archetype": "phone", "extra": 1})),
        with("hardware", json!({"kind": "exact-model", "model": {"namespace": "name", "value": "x"}})),
        with("hardware", json!({"kind": "exact-model", "model": {"namespace": "alias", "value": ""}})),
        with("hardware", json!({"kind": "exact-profile", "profileId": "pixel_9"})),
        with("os", json!({"kind": "exact", "version": "27.0-beta"})),
        with("os", json!({"kind": "exact", "version": "api-36"})),
        with("os", json!({"kind": "minimum", "version": "0"})),
        with("os", json!({"kind": "major", "major": 0})),
        with("os", json!({"kind": "major", "major": "27"})),
        with("os", json!({"kind": "latest"})),
        with("os", json!("27")),
        json!({"schemaVersion": 1, "platform": "ios", "os": {"kind": "omitted"}}),
        json!({"schemaVersion": 1, "platform": "ios", "hardware": {"kind": "omitted"}, "os": {"kind": "omitted"}, "deviceProfile": {}}),
        json!([]),
    ];
    for bad in invalid {
        assert_eq!(code(v1(bad.clone())), Code::InvalidRequirement, "{bad}");
    }
}

#[test]
fn a_model_type_is_a_family() {
    let of = |model: serde_json::Value| {
        v1(
            json!({"schemaVersion": 1, "platform": "ios", "hardware": {"kind": "model-type", "modelType": model}, "os": {"kind": "omitted"}}),
        )
    };
    for (family, variant, want) in [
        ("iphone", "standard", "iPhone"),
        ("iphone", "pro", "iPhone Pro"),
        ("iphone", "pro-max", "iPhone Pro Max"),
        ("iphone", "air", "iPhone Air"),
        ("ipad", "standard", "iPad"),
        ("ipad", "mini", "iPad mini"),
        ("ipad", "air", "iPad Air"),
        ("ipad", "pro", "iPad Pro"),
        ("duo", "duo", "iPhone Duo"),
    ] {
        assert_eq!(of(json!({"family": family, "variant": variant})).unwrap().hardware, Some(Hardware::Family(want.into())));
    }
    let sized = of(json!({"family": "ipad", "variant": "pro", "sizeInches": "12.9"})).unwrap();
    assert_eq!(sized.hardware, Some(Hardware::Family("iPad Pro 12.9-inch".into())));
    for bad in [
        json!({"family": "ipad", "variant": "max"}),
        json!({"family": "ipad"}),
        json!(null),
        json!({"family": "iphone", "variant": "pro", "size": 6}),
    ] {
        assert_eq!(code(of(bad.clone())), Code::InvalidRequirement, "{bad}");
    }
}

#[test]
fn a_family_is_normalized_matched_and_resolved_to_its_newest() {
    let n = norm(json!({"platform": "ios", "hardware": {"family": "iphone pro"}, "os": {"major": 27}})).unwrap();
    assert_eq!((&n.hardware, n.form_factor), (&Hardware::Family("iPhone Pro".into()), F::Phone));
    assert_eq!(n.matches(&ios_device(Some(PRO), Some(F::Phone), Some("27.1"))), Match::Match);
    assert_eq!(n.matches(&ios_device(Some(PRO_MAX), Some(F::Phone), Some("27.1"))), Match::Mismatch(Mismatch::Hardware));
    assert_eq!(n.matches(&ios_device(None, Some(F::Phone), Some("27.1"))), Match::Mismatch(Mismatch::UnknownHardwareMetadata));
    let none = norm(json!({"platform": "ios", "hardware": {"family": "iPhone Mega"}}));
    assert_eq!(code(none), Code::UnsupportedHardware);
}

#[test]
fn an_api_level_is_androids_and_matched_on_the_image() {
    let n = norm(json!({"platform": "android", "os": {"api_level_min": 34}})).unwrap();
    assert_eq!(serde_json::to_value(&n.os).unwrap(), json!({"api_level_min": 34}));
    let phone = |api| DeviceProfile { form_factor: Some(F::Phone), api_level: api, ..DeviceProfile::new(Platform::Android) };
    assert_eq!(n.matches(&phone(Some(35))), Match::Match);
    assert_eq!(n.matches(&phone(Some(33))), Match::Mismatch(Mismatch::Os));
    assert_eq!(n.matches(&phone(None)), Match::Mismatch(Mismatch::UnknownOsMetadata));
    let on_ios = Requirement::from_json(&json!({"platform": "ios", "os": {"api_level": 34}}));
    assert_eq!(on_ios.unwrap_err().code, Code::InvalidRequirement);
    assert_eq!(code(norm(json!({"platform": "android", "os": {"api_level": 0}}))), Code::InvalidRequirement);
}

#[test]
fn what_simee_cannot_spell_is_refused_not_dropped() {
    let watch = json!({"schemaVersion": 1, "platform": "watchos", "spec": {"runtime": "r", "deviceType": "d"}});
    assert_eq!(code(v1(watch)), Code::UnsupportedHardware);
    let oem = json!({"schemaVersion": 1, "platform": "android", "hardware": {"kind": "omitted"}, "os": {"kind": "omitted"}, "deviceProfile": {"manufacturerProfile": "samsung"}});
    assert_eq!(code(v1(oem)), Code::InvalidRequirement);
}

#[test]
fn requirements_round_trip_through_json() {
    let r = req(
        json!({"platform": "ios", "form_factor": "foldable", "hardware": {"archetype": "duo"}, "os": {"minimum": "27"}, "apps": ["a"], "state": "golden"}),
    );
    assert_eq!(r.hardware, Some(Hardware::Archetype(Archetype(F::Foldable))));
    assert_eq!(req(serde_json::to_value(&r).unwrap()), r);
    let n = normalize(&r, &defaults(), &catalog()).unwrap();
    let back: Normalized = serde_json::from_value(serde_json::to_value(&n).unwrap()).unwrap();
    assert_eq!(back, n);
}

// AutoMobile's parsing.test.ts, case by case.

#[test]
fn parsing_test_forbidden_allocation_fields_and_android_selectors() {
    let base = json!({"schemaVersion": 1, "platform": "ios", "hardware": {"kind": "exact-model", "model": {"namespace": "product-model", "value": "iPhone18,1"}}, "os": {"kind": "major", "major": 27}});
    let parsed = v1(base.clone()).unwrap();
    assert_eq!(parsed, req(json!({"platform": "ios", "hardware": {"exact": "iPhone18,1"}, "os": {"major": 27}})));
    for forbidden in ["slot", "lane", "capacity", "priorDevice"] {
        let mut bad = base.clone();
        bad[forbidden] = json!("caller-owned");
        assert_eq!(code(v1(bad)), Code::InvalidRequirement, "{forbidden}");
    }
    for hardware in [
        json!({"kind": "exact-model", "model": {"namespace": "alias", "value": "pixel"}}),
        json!({"kind": "model-type", "modelType": {"family": "iphone", "variant": "pro"}}),
        json!({"kind": "archetype", "archetype": "duo"}),
        json!({"kind": "archetype", "archetype": "watch"}),
    ] {
        let android = json!({"schemaVersion": 1, "platform": "android", "hardware": hardware, "os": {"kind": "omitted"}});
        assert_eq!(code(v1(android)), Code::InvalidRequirement, "{hardware}");
    }
}

#[test]
fn parsing_test_malformed_releases() {
    for version in ["27L", "27-QPR1", "API-35", " 27.0", "27.0 ", "27..1", "-27", "0"] {
        assert_eq!(code(Version::parse(version, "os.version")), Code::InvalidRequirement, "{version:?}");
    }
}

#[test]
fn parsing_test_original_spelling_is_kept_until_normalization() {
    for (kind, spec) in [("exact", OsSpec::Exact("027.0.0".into())), ("minimum", OsSpec::Minimum("027.0.0".into()))] {
        let r =
            v1(json!({"schemaVersion": 1, "platform": "ios", "hardware": {"kind": "omitted"}, "os": {"kind": kind, "version": "027.0.0"}}))
                .unwrap();
        assert_eq!(r.os.as_ref(), Some(&spec));
        assert_eq!(normalize(&r, &defaults(), &catalog()).unwrap().os.canonical().unwrap(), spec.canonical().unwrap());
    }
}

#[test]
fn parsing_test_model_types_are_families() {
    for (model_type, want) in [
        (json!({"family": "iphone", "variant": "pro"}), "iPhone Pro"),
        (json!({"family": "iphone", "variant": "pro-max"}), "iPhone Pro Max"),
        (json!({"family": "iphone", "variant": "air"}), "iPhone Air"),
        (json!({"family": "ipad", "variant": "air", "sizeInches": "11"}), "iPad Air 11-inch"),
        (json!({"family": "ipad", "variant": "air", "sizeInches": "13"}), "iPad Air 13-inch"),
        (json!({"family": "duo", "variant": "duo"}), "iPhone Duo"),
    ] {
        let r = v1(json!({"schemaVersion": 1, "platform": "ios", "hardware": {"kind": "model-type", "modelType": model_type}, "os": {"kind": "omitted"}})).unwrap();
        assert_eq!(r.hardware, Some(Hardware::Family(want.into())));
    }
}

#[test]
fn parsing_test_device_profile_is_refused_not_dropped() {
    let android = json!({"schemaVersion": 1, "platform": "android", "hardware": {"kind": "omitted"}, "os": {"kind": "omitted"}});
    let with = |profile: Value| {
        let mut r = android.clone();
        r["deviceProfile"] = profile;
        r
    };
    // AutoMobile accepts the first; the rest it rejects. Simee refuses every one: an OEM profile never selects a device.
    for profile in [
        json!({"manufacturerProfile": "samsung-oneui", "requires": ["knox"]}),
        json!({"manufacturerProfile": "unknown-oem-fixture"}),
        json!({"manufacturerProfile": "samsung-oneui", "requires": ["dex"]}),
        json!({"manufacturerProfile": "samsung-oneui", "skin": "galaxy"}),
        json!("samsung-oneui"),
    ] {
        let e = v1(with(profile.clone())).unwrap_err();
        assert_eq!((e.code, e.field.as_deref()), (Code::InvalidRequirement, Some("deviceProfile")), "{profile}");
    }
    let mut ios = with(json!({"manufacturerProfile": "pixel-baseline"}));
    ios["platform"] = json!("ios");
    assert!(v1(ios).unwrap_err().message.contains("deviceProfile"));
}

mod ported;

#[test]
fn a_request_without_a_platform_says_what_to_add() {
    let e = Requirement::from_json(&json!({})).unwrap_err();
    assert_eq!(e.code, Code::InvalidRequirement);
    assert!(e.message.starts_with("requirements needs a `platform` (android or ios)") && !e.message.contains("missing field"), "{e:?}");
    // A neighbor: another malformed field keeps the parser's text.
    let e = Requirement::from_json(&json!({"platform": "ios", "bogus": 1})).unwrap_err();
    assert!(e.message.starts_with("requirement: unknown field `bogus`"), "{e:?}");
}
