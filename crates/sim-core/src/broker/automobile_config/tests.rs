#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};

use super::*;
use crate::broker::requirement::{Catalog, DeviceType};

const FULL: &str = include_str!("../../../testdata/broker/automobile-config/full-ios.json");
const KEEP_BOOTED_LIMITS: &str = include_str!("../../../testdata/broker/automobile-config/reuse-ios-keep-booted-limits.json");
const MINIMAL: &str = include_str!("../../../testdata/broker/automobile-config/reuse-ios-minimal.json");
const ANDROID_SNAPSHOT: &str = include_str!("../../../testdata/broker/automobile-config/android-snapshot.json");
const ANDROID_KEEP_BOOTED: &str = include_str!("../../../testdata/broker/automobile-config/android-keep-booted.json");
const IOS_RESET: &str = include_str!("../../../testdata/broker/automobile-config/ios-keep-booted-reset.json");
const ANDROID_DEFAULTS: &str = include_str!("../../../testdata/broker/automobile-config/android-defaults.json");

const PRO: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro";

fn catalog() -> Catalog {
    Catalog {
        revision: "test".into(),
        device_types: vec![DeviceType {
            id: PRO.into(),
            model_identifier: Some("iPhone18,1".into()),
            aliases: vec!["current-pro".into()],
            form_factor: FormFactor::Phone,
            min_os: None,
            max_os: None,
            current: true,
        }],
        ..Catalog::default()
    }
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

/// A fragment merged over the full config as the documents say: its keys replace the config's.
fn merged(fragment: &str, android: bool) -> Value {
    let mut config = json(FULL);
    for (key, value) in json(fragment).as_object().unwrap() {
        config[key] = value.clone();
    }
    pooling(&mut config);
    if android {
        config["defaults"]["android"] = json(ANDROID_DEFAULTS);
    }
    config
}

/// The full config's `idlePoolCap` is 0, which keeps no idle device; the reuse fragments say
/// nothing about it, so a test that wants pools gives the cap they would need.
fn pooling(config: &mut Value) {
    if config["limits"].get("idlePoolCap") == Some(&json!(0)) {
        config["limits"]["idlePoolCap"] = json!(2);
    }
}

fn convert(value: &Value) -> Result<Converted, Refusal> {
    from_automobile_host_config(value, &catalog())
}

fn refused(value: &Value) -> Refusal {
    convert(value).expect_err("must be refused")
}

fn base() -> Value {
    json(FULL)
}

fn with(overrides: Value) -> Value {
    let mut config = base();
    for (key, value) in overrides.as_object().unwrap() {
        config[key] = value.clone();
    }
    pooling(&mut config);
    config
}

fn android_with(overrides: Value) -> Value {
    let mut config = with(overrides);
    config["defaults"]["android"] = json(ANDROID_DEFAULTS);
    config
}

fn unconverted_keys(c: &Converted) -> Vec<&str> {
    c.unconverted.iter().map(|u| u.key.as_str()).collect()
}

#[test]
fn full_config_converts_with_the_product_model_resolved() {
    let c = convert(&base()).unwrap();
    let ios = c.defaults.ios.as_ref().unwrap();
    assert_eq!(ios.policy_version, "local-ios-27.2-v1");
    assert_eq!(ios.defaults.form_factor, FormFactor::Phone);
    assert_eq!(ios.defaults.hardware.get(&FormFactor::Phone).map(String::as_str), Some(PRO));
    assert_eq!(ios.defaults.os, OsDefault { selector: OsSpec::Exact("27.2".into()), preferred: "27.2".into() });
    assert!(c.defaults.android.is_none());
    assert_eq!(c.limits, BrokerLimits { session_cap: Some(2), device_cap: Some(2), reset_boots: None });
    assert!(c.pools.is_empty());
    assert!(c.unconverted.is_empty());
}

#[test]
fn an_unmatched_product_model_is_refused_by_name() {
    let mut config = base();
    config["defaults"]["ios"]["hardware"]["modelTypes"][0]["model"]["value"] = json!("iPhone99,9");
    let r = convert(&config).unwrap_err();
    assert_eq!(r.code, crate::broker::requirement::Code::UnsupportedHardware);
    assert!(r.message.contains("iPhone99,9"), "{}", r.message);
    assert_eq!(r.field.as_deref(), Some("defaults.ios.hardware.modelTypes[0].model"));
}

#[test]
fn device_type_and_alias_namespaces_resolve_and_a_stale_type_matches_nothing() {
    for (namespace, value) in [("simulator-device-type", PRO), ("alias", "current-pro")] {
        let mut config = base();
        config["defaults"]["ios"]["hardware"]["modelTypes"][0]["model"] = json!({"namespace": namespace, "value": value});
        let c = convert(&config).unwrap();
        assert_eq!(c.defaults.ios.unwrap().defaults.hardware[&FormFactor::Phone], PRO, "{namespace}");
    }
    let mut stale = catalog();
    stale.device_types[0].current = false;
    assert!(from_automobile_host_config(&base(), &stale).unwrap_err().message.contains("iPhone18,1"));
}

#[test]
fn an_archetype_without_a_model_type_entry_is_refused() {
    let mut config = base();
    config["defaults"]["ios"]["hardware"]["modelTypes"] = json!([]);
    assert_eq!(refused(&config).field.as_deref(), Some("defaults.ios.hardware.archetypes[0].modelType"));
}

#[test]
fn ios_keep_booted_fragments_convert_to_a_journal_pool() {
    for fragment in [KEEP_BOOTED_LIMITS, IOS_RESET] {
        let c = convert(&merged(fragment, false)).unwrap();
        let pool = &c.pools[0];
        assert_eq!((pool.name.as_str(), pool.reset, pool.max_uses), ("automobile-ios", Rung::Journal, Some(10)));
        assert_eq!(pool.requirements, vec![Requirement::new(Platform::Ios)]);
    }
    let c = convert(&merged(KEEP_BOOTED_LIMITS, false)).unwrap();
    assert_eq!((c.pools[0].max, c.pools[0].idle_ttl_s), (None, None));
    assert_eq!(c.limits, BrokerLimits { session_cap: Some(6), device_cap: Some(10), reset_boots: Some(2) });
    assert_eq!(unconverted_keys(&c), ["limits.idlePoolCap", "reuse.ios.maxUses", "reuse.ios"]);
    assert!(c.unconverted[1].reason.contains("once every 10 releases"), "{}", c.unconverted[1].reason);
}

#[test]
fn ios_minimal_starts_at_clean_apps_and_says_what_differs() {
    let c = convert(&merged(MINIMAL, false)).unwrap();
    assert_eq!((c.pools[0].reset, c.pools[0].max_uses), (Rung::CleanApps, Some(5)));
    assert_eq!(unconverted_keys(&c), ["limits.idlePoolCap", "reuse.ios.mode", "reuse.ios"]);
}

#[test]
fn android_snapshot_and_keep_booted_convert() {
    let c = convert(&merged(ANDROID_SNAPSHOT, true)).unwrap();
    let pool = &c.pools[0];
    assert_eq!(
        (pool.name.as_str(), pool.reset, pool.max, pool.max_uses, pool.idle_ttl_s),
        ("automobile-android", Rung::Baseline, None, Some(0), None)
    );
    assert_eq!(c.limits, BrokerLimits { session_cap: Some(4), device_cap: Some(7), reset_boots: None });
    assert_eq!(unconverted_keys(&c), ["limits.idlePoolCap", "androidIdleTtlMs", "androidResetTimeoutMs"]);
    let android = c.defaults.android.unwrap();
    assert_eq!(android.defaults.hardware[&FormFactor::Tablet], "pixel_tablet");

    let c = convert(&merged(ANDROID_KEEP_BOOTED, true)).unwrap();
    let pool = &c.pools[0];
    assert_eq!((pool.reset, pool.max_uses, pool.idle_ttl_s), (Rung::Journal, Some(20), Some(900)));
    assert_eq!(unconverted_keys(&c), ["limits.idlePoolCap", "androidKeepBootedMaxUses"]);
}

#[test]
fn android_keep_booted_without_the_snapshot_fallback_retires_as_automobile_destroys() {
    let c = convert(&android_with(json!({
        "reuseAndroidCleanDevices": true,
        "androidResetMode": "keep-booted",
        "androidKeepBootedMaxUses": 7,
        "androidKeepBootedFallback": "destroy",
        "androidIdleTtlMs": 60000
    })))
    .unwrap();
    assert_eq!((c.pools[0].max_uses, c.pools[0].idle_ttl_s), (Some(7), Some(60)));
    assert_eq!(unconverted_keys(&c), ["limits.idlePoolCap", "androidKeepBootedFallback"]);
}

#[test]
fn an_idle_pool_cap_with_nothing_pooled_is_still_listed() {
    let c = convert(&with(json!({"limits": {"idlePoolCap": 3}}))).unwrap();
    assert!(c.pools.is_empty());
    assert_eq!(unconverted_keys(&c), ["limits.idlePoolCap"]);
    assert!(c.unconverted[0].reason.contains("cap of 3"), "{}", c.unconverted[0].reason);
}

#[test]
fn idle_ttl_rounds_up_to_whole_seconds() {
    let config = android_with(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "snapshot", "androidIdleTtlMs": 1500}));
    assert_eq!(convert(&config).unwrap().pools[0].idle_ttl_s, Some(2));
}

#[test]
fn defaults_need_both_platforms_to_become_simees_defaults() {
    let ios_only = convert(&base()).unwrap().defaults;
    let r = ios_only.into_defaults().unwrap_err();
    assert_eq!(r.field.as_deref(), Some("defaults.android"));

    let both = android_with(json!({}));
    let defaults = convert(&both).unwrap().defaults.into_defaults().unwrap();
    assert_eq!(defaults.policy_version, "ios=local-ios-27.2-v1;android=defaults-android-1");
    assert_eq!(defaults.android.form_factor, FormFactor::Phone);

    let android_only = json!({"contractVersion": 1, "limits": {}, "defaults": {"android": json(ANDROID_DEFAULTS)}});
    assert_eq!(convert(&android_only).unwrap().defaults.into_defaults().unwrap_err().field.as_deref(), Some("defaults.ios"));
}

#[test]
fn ios_reuse_defaults_and_the_legacy_flag() {
    let pool = |reuse: Value| convert(&with(json!({ "reuse": { "ios": reuse } }))).unwrap().pools.remove(0);
    assert_eq!(pool(json!({"mode": "keep-booted"})).max_uses, Some(10));
    // maxUses does nothing in erase mode, so the pool has no limit.
    assert_eq!(pool(json!({"mode": "erase"})).max_uses, Some(0));
    assert_eq!(pool(json!({"mode": "erase", "maxUses": 3})).max_uses, Some(0));
    assert_eq!(pool(json!({"mode": "erase"})).reset, Rung::Baseline);
    assert_eq!(pool(json!({"mode": "minimal"})).max_uses, Some(5));
    assert_eq!(pool(json!({"mode": "minimal", "maxUses": 2})).max_uses, Some(2));
    assert!(convert(&with(json!({"reuse": {"ios": {"mode": "off"}}}))).unwrap().pools.is_empty());

    let legacy = convert(&with(json!({"reuseCleanDevices": true}))).unwrap();
    assert_eq!((legacy.pools[0].reset, legacy.pools[0].max_uses), (Rung::Baseline, Some(0)));
    assert_eq!(unconverted_keys(&legacy), ["reuseCleanDevices", "limits.idlePoolCap", "reuse.ios"]);

    // Inert on an Android-only host.
    let android_only =
        json!({"contractVersion": 1, "limits": {}, "defaults": {"android": json(ANDROID_DEFAULTS)}, "reuseCleanDevices": true});
    assert!(convert(&android_only).unwrap().pools.is_empty());
}

#[test]
fn keys_that_do_not_convert_are_listed_with_a_reason() {
    let mut config = android_with(json!({
        "androidProfileArchetypes": {"pixel_phone": "phone"},
        "iosClassifications": [{
            "simulatorDeviceTypeIdentifier": PRO,
            "modelType": {"family": "iphone", "variant": "pro"},
            "aliases": ["current-pro"]
        }],
        "capabilities": {"iosDuo": true},
        "reuse": {"ios": {"mode": "keep-booted", "fallback": "destroy"}},
        "reuseAndroidCleanDevices": true,
        "androidResetMode": "keep-booted",
        "androidResetTimeoutMs": 1000,
        "androidKeepBootedFallback": "snapshot"
    }));
    config["defaults"]["android"]["hardware"]["profiles"][0]["memoryMb"] = json!(4096);
    let c = convert(&config).unwrap();
    let mut keys = unconverted_keys(&c);
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "androidIdleTtlMs",
            "androidKeepBootedMaxUses",
            "androidProfileArchetypes",
            "androidResetTimeoutMs",
            "capabilities.iosDuo",
            "defaults.android.hardware.profiles[0].memoryMb",
            "iosClassifications",
            "limits.idlePoolCap",
            "reuse.ios",
            "reuse.ios.fallback",
            "reuse.ios.maxUses",
        ]
    );
    assert!(c.unconverted.iter().all(|u| !u.reason.is_empty()));

    let no_snapshot = android_with(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "keep-booted"}));
    assert_eq!(unconverted_keys(&convert(&no_snapshot).unwrap()), ["limits.idlePoolCap", "androidIdleTtlMs", "androidKeepBootedFallback"]);
}

#[test]
fn a_zero_idle_pool_cap_sets_no_pool() {
    let mut config = android_with(json!({
        "limits": {"idlePoolCap": 0},
        "reuse": {"ios": {"mode": "erase"}},
        "reuseAndroidCleanDevices": true,
        "androidResetMode": "snapshot"
    }));
    config["limits"] = json!({"idlePoolCap": 0});
    let c = convert(&config).unwrap();
    assert!(c.pools.is_empty());
    assert_eq!(unconverted_keys(&c), ["limits.idlePoolCap", "limits.idlePoolCap"]);
}

#[test]
fn reuse_without_a_reset_mode_pools_nothing() {
    let c = convert(&android_with(json!({"reuseAndroidCleanDevices": true}))).unwrap();
    assert!(c.pools.is_empty());
    assert_eq!(unconverted_keys(&c), ["limits.idlePoolCap", "reuseAndroidCleanDevices"]);
}

#[test]
fn ios_os_archetypes_become_per_form_factor_defaults() {
    let mut config = base();
    config["defaults"]["ios"]["os"]["archetypes"] = json!([
        {"archetype": "duo", "selector": {"kind": "exact", "version": "27.1"}, "preferredVersion": "27.1"},
        {"archetype": "tablet", "selector": {"kind": "major", "major": 27}, "preferredVersion": "27.2"},
    ]);
    let by = convert(&config).unwrap().defaults.ios.unwrap().defaults.os_by_form_factor;
    assert_eq!(by[&FormFactor::Foldable], OsDefault { selector: OsSpec::Exact("27.1".into()), preferred: "27.1".into() });
    assert_eq!(by[&FormFactor::Tablet].selector, OsSpec::Major(27));

    let duplicate = config["defaults"]["ios"]["os"]["archetypes"][0].clone();
    config["defaults"]["ios"]["os"]["archetypes"].as_array_mut().unwrap().push(duplicate);
    let r = refused(&config);
    assert_eq!(r.field.as_deref(), Some("defaults.ios.os.archetypes"));
    assert!(r.message.contains("at most once"));

    // The archetypes list is iOS only, and each entry needs its selector kind.
    let mut android = android_with(json!({}));
    android["defaults"]["android"]["os"]["archetypes"] = json!([]);
    assert_eq!(refused(&android).field.as_deref(), Some("defaults.android.os.archetypes"));
    let mut no_kind = base();
    no_kind["defaults"]["ios"]["os"]["archetypes"] =
        json!([{"archetype": "duo", "selector": {"version": "27.1"}, "preferredVersion": "27.1"}]);
    refused(&no_kind);
}

/// Each rejection of AutoMobile's `hostConfig.test.ts`, with the field it names.
#[test]
fn the_schemas_rejections_are_refused_with_their_field() {
    let android = |o: Value| android_with(o);
    let cases: Vec<(&str, Value, &str)> = vec![
        (
            "reset mode without Android defaults",
            with(json!({"androidResetMode": "keep-booted", "reuseAndroidCleanDevices": true})),
            "androidResetMode",
        ),
        ("reset mode without reuse", android(json!({"androidResetMode": "snapshot"})), "androidResetMode"),
        ("reset mode with neither", with(json!({"androidResetMode": "snapshot"})), "androidResetMode"),
        ("unknown reset mode", android(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "unknown"})), "androidResetMode"),
        (
            "keep-booted fallback without a mode",
            android(json!({"reuseAndroidCleanDevices": true, "androidKeepBootedFallback": "snapshot"})),
            "androidKeepBootedFallback",
        ),
        (
            "keep-booted fallback on snapshot",
            android(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "snapshot", "androidKeepBootedFallback": "destroy"})),
            "androidKeepBootedFallback",
        ),
        (
            "unknown fallback",
            android(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "keep-booted", "androidKeepBootedFallback": "unknown"})),
            "androidKeepBootedFallback",
        ),
        (
            "maxUses on snapshot",
            android(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "snapshot", "androidKeepBootedMaxUses": 5})),
            "androidKeepBootedMaxUses",
        ),
        (
            "maxUses without mode",
            android(json!({"reuseAndroidCleanDevices": true, "androidKeepBootedMaxUses": 2})),
            "androidKeepBootedMaxUses",
        ),
        (
            "zero maxUses",
            android(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "keep-booted", "androidKeepBootedMaxUses": 0})),
            "androidKeepBootedMaxUses",
        ),
        ("timeout with no mode", with(json!({"androidResetTimeoutMs": 1000})), "androidResetTimeoutMs"),
        (
            "timeout on keep-booted without snapshot",
            android(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "keep-booted", "androidResetTimeoutMs": 1000})),
            "androidResetTimeoutMs",
        ),
        (
            "timeout on keep-booted destroy",
            android(
                json!({"reuseAndroidCleanDevices": true, "androidResetMode": "keep-booted", "androidKeepBootedFallback": "destroy", "androidResetTimeoutMs": 1000}),
            ),
            "androidResetTimeoutMs",
        ),
        (
            "timeout of 0",
            android(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "snapshot", "androidResetTimeoutMs": 0})),
            "androidResetTimeoutMs",
        ),
        (
            "negative timeout",
            android(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "snapshot", "androidResetTimeoutMs": -1})),
            "androidResetTimeoutMs",
        ),
        (
            "fractional timeout",
            android(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "snapshot", "androidResetTimeoutMs": 1.5})),
            "androidResetTimeoutMs",
        ),
        (
            "timeout past setTimeout",
            android(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "snapshot", "androidResetTimeoutMs": 2_147_483_648u64})),
            "androidResetTimeoutMs",
        ),
        ("idle ttl without a mode", android(json!({"reuseAndroidCleanDevices": true, "androidIdleTtlMs": 600_000})), "androidIdleTtlMs"),
        (
            "idle ttl of 0",
            android(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "keep-booted", "androidIdleTtlMs": 0})),
            "androidIdleTtlMs",
        ),
        (
            "negative idle ttl",
            android(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "keep-booted", "androidIdleTtlMs": -1})),
            "androidIdleTtlMs",
        ),
        (
            "fractional idle ttl",
            android(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "keep-booted", "androidIdleTtlMs": 1.5})),
            "androidIdleTtlMs",
        ),
        (
            "string idle ttl",
            android(json!({"reuseAndroidCleanDevices": true, "androidResetMode": "keep-booted", "androidIdleTtlMs": "600000"})),
            "androidIdleTtlMs",
        ),
        (
            "unsafe idle ttl",
            android(
                json!({"reuseAndroidCleanDevices": true, "androidResetMode": "keep-booted", "androidIdleTtlMs": 9_007_199_254_740_993u64}),
            ),
            "androidIdleTtlMs",
        ),
        ("string reuse flag", with(json!({"reuseAndroidCleanDevices": "true"})), "reuseAndroidCleanDevices"),
        (
            "legacy flag with keep-booted",
            with(json!({"reuseCleanDevices": true, "reuse": {"ios": {"mode": "keep-booted"}}})),
            "reuseCleanDevices",
        ),
        ("legacy flag with minimal", with(json!({"reuseCleanDevices": true, "reuse": {"ios": {"mode": "minimal"}}})), "reuseCleanDevices"),
        ("legacy flag with off", with(json!({"reuseCleanDevices": true, "reuse": {"ios": {"mode": "off"}}})), "reuseCleanDevices"),
        ("minimal with a fallback", with(json!({"reuse": {"ios": {"mode": "minimal", "fallback": "erase"}}})), "reuse.ios.fallback"),
        ("minimal with zero maxUses", with(json!({"reuse": {"ios": {"mode": "minimal", "maxUses": 0}}})), "reuse.ios.maxUses"),
        ("keep-booted with zero maxUses", with(json!({"reuse": {"ios": {"mode": "keep-booted", "maxUses": 0}}})), "reuse.ios.maxUses"),
        (
            "keep-booted with fractional maxUses",
            with(json!({"reuse": {"ios": {"mode": "keep-booted", "maxUses": 1.5}}})),
            "reuse.ios.maxUses",
        ),
        (
            "keep-booted with unsafe maxUses",
            with(json!({"reuse": {"ios": {"mode": "keep-booted", "maxUses": 9_007_199_254_740_992u64}}})),
            "reuse.ios.maxUses",
        ),
        ("keep-booted fallback off", with(json!({"reuse": {"ios": {"mode": "keep-booted", "fallback": "off"}}})), "reuse.ios.fallback"),
        (
            "keep-booted fallback snapshot",
            with(json!({"reuse": {"ios": {"mode": "keep-booted", "fallback": "snapshot"}}})),
            "reuse.ios.fallback",
        ),
        ("erase with a destroy fallback", with(json!({"reuse": {"ios": {"mode": "erase", "fallback": "destroy"}}})), "reuse.ios.fallback"),
        ("off with maxUses", with(json!({"reuse": {"ios": {"mode": "off", "maxUses": 20}}})), "reuse.ios.maxUses"),
        ("off with a fallback", with(json!({"reuse": {"ios": {"mode": "off", "fallback": "erase"}}})), "reuse.ios.fallback"),
        ("snapshot as an iOS mode", with(json!({"reuse": {"ios": {"mode": "snapshot"}}})), "reuse.ios.mode"),
        ("an Android reuse block", with(json!({"reuse": {"ios": {"mode": "erase"}, "android": {"mode": "erase"}}})), "reuse.android"),
        (
            "iOS reuse without defaults.ios",
            json!({"contractVersion": 1, "limits": {}, "defaults": {"android": json(ANDROID_DEFAULTS)}, "reuse": {"ios": {"mode": "keep-booted"}}}),
            "reuse.ios",
        ),
        ("zero reset boots", with(json!({"limits": {"maxConcurrentResetBoots": 0}})), "limits.maxConcurrentResetBoots"),
        ("negative reset boots", with(json!({"limits": {"maxConcurrentResetBoots": -1}})), "limits.maxConcurrentResetBoots"),
        ("fractional reset boots", with(json!({"limits": {"maxConcurrentResetBoots": 1.5}})), "limits.maxConcurrentResetBoots"),
        (
            "unsafe reset boots",
            with(json!({"limits": {"maxConcurrentResetBoots": 9_007_199_254_740_992u64}})),
            "limits.maxConcurrentResetBoots",
        ),
        ("negative device cap", with(json!({"limits": {"totalDeviceCap": -1}})), "limits.totalDeviceCap"),
        ("fractional session cap", with(json!({"limits": {"sessionCap": 1.5}})), "limits.sessionCap"),
        ("unsafe idle cap", with(json!({"limits": {"idlePoolCap": 9_007_199_254_740_992u64}})), "limits.idlePoolCap"),
        ("no defaults", with(json!({"defaults": {}})), "defaults"),
        ("unrelated capability", with(json!({"capabilities": {"androidFold": true}})), "capabilities.androidFold"),
        ("unknown allocation control", with(json!({"runnerNamespace": "consumer-chosen"})), "runnerNamespace"),
        ("wrong contract version", with(json!({"contractVersion": 2})), "contractVersion"),
        ("fractional contract version", with(json!({"contractVersion": 1.5})), "contractVersion"),
    ];
    for (name, config, field) in cases {
        let r = convert(&config).expect_err(name);
        assert_eq!(r.code, crate::broker::requirement::Code::InvalidRequirement, "{name}");
        assert_eq!(r.field.as_deref(), Some(field), "{name}: {}", r.message);
    }
}

#[test]
fn a_malformed_preferred_version_and_a_short_android_ram_are_refused() {
    let mut config = base();
    config["defaults"]["ios"]["os"]["preferredVersion"] = json!("latest");
    assert_eq!(refused(&config).field.as_deref(), Some("defaults.ios.os.preferredVersion"));

    let mut config = android_with(json!({}));
    config["defaults"]["android"]["hardware"]["profiles"][0]["memoryMb"] = json!(1024);
    assert_eq!(refused(&config).field.as_deref(), Some("defaults.android.hardware.profiles[0].memoryMb"));
}

#[test]
fn ignored_values_of_the_retired_capability_never_warn_or_refuse() {
    for value in [json!(true), json!(false), json!("legacy")] {
        let config =
            json!({"contractVersion": 1, "limits": {}, "defaults": {"android": json(ANDROID_DEFAULTS)}, "capabilities": {"iosDuo": value}});
        assert_eq!(unconverted_keys(&convert(&config).unwrap()), ["capabilities.iosDuo"]);
    }
    let empty = json!({"contractVersion": 1, "limits": {}, "defaults": {"android": json(ANDROID_DEFAULTS)}, "capabilities": {}});
    assert!(convert(&empty).unwrap().unconverted.is_empty());
}

#[test]
fn zero_and_bounded_caps_are_kept() {
    let c = convert(&with(json!({"limits": {"totalDeviceCap": 9_007_199_254_740_991u64, "sessionCap": 0, "idlePoolCap": 7}}))).unwrap();
    assert_eq!(c.limits, BrokerLimits { session_cap: Some(0), device_cap: Some(MAX_SAFE), reset_boots: None });
    assert_eq!(convert(&with(json!({"limits": {"maxConcurrentResetBoots": 2}}))).unwrap().limits.reset_boots, Some(2));
}

#[test]
fn a_duplicate_archetype_is_refused_rather_than_guessed() {
    let mut config = android_with(json!({}));
    let profiles = config["defaults"]["android"]["hardware"]["profiles"].as_array_mut().unwrap();
    profiles.push(json!({"archetype": "phone", "profileId": "other"}));
    assert_eq!(refused(&config).field.as_deref(), Some("defaults.android.hardware.profiles"));
}

#[test]
fn contract_version_one_point_zero_is_the_integer_javascript_reads() {
    assert!(convert(&with(json!({"contractVersion": 1.0}))).is_ok());
}

#[test]
fn a_model_type_listed_twice_for_an_archetype_is_refused() {
    let mut config = base();
    let models = config["defaults"]["ios"]["hardware"]["modelTypes"].as_array_mut().unwrap();
    let again = models[0].clone();
    models.push(again);
    assert_eq!(refused(&config).field.as_deref(), Some("defaults.ios.hardware.modelTypes"));
}

#[test]
fn an_unused_model_type_is_listed_not_resolved() {
    let mut config = base();
    let models = config["defaults"]["ios"]["hardware"]["modelTypes"].as_array_mut().unwrap();
    // Hardware the catalog lacks: resolving it would refuse the config, as AutoMobile never does.
    models.push(json!({
        "modelType": {"family": "ipad", "variant": "pro"},
        "model": {"namespace": "product-model", "value": "iPad99,9"}
    }));
    let c = convert(&config).unwrap();
    assert_eq!(unconverted_keys(&c), ["defaults.ios.hardware.modelTypes[1]"]);
    assert_eq!(c.defaults.ios.unwrap().defaults.hardware[&FormFactor::Phone], PRO);

    // An unused entry is still checked against the schema.
    config["defaults"]["ios"]["hardware"]["modelTypes"][1]["model"]["namespace"] = json!("serial");
    assert_eq!(refused(&config).field.as_deref(), Some("defaults.ios.hardware.modelTypes[1].model.namespace"));
}
