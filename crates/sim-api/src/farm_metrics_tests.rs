use std::time::Duration;

use serde_json::json;

use super::*;
use crate::metrics::tests::{check, value};

const RUNS: &str = "0A0B0C0D-0000-0000-0000-000000000001";
const PARKED: &str = "0A0B0C0D-0000-0000-0000-000000000002";
const OFF: &str = "0A0B0C0D-0000-0000-0000-000000000003";

fn write(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().expect("a directory")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

#[test]
fn simulators_are_counted_from_their_directories_the_process_table_and_the_ledgers() {
    let dir = sim_core::scratch::Scratch::new("simee-farm-metrics-ios");
    let (set, state) = (dir.join("set"), dir.join("state"));
    for udid in [RUNS, PARKED, OFF] {
        write(set.join(udid).join("device.plist"), "");
    }
    write(set.join("device_set.plist"), "");
    std::fs::create_dir_all(set.join("0A0B0C0D-0000-0000-0000-000000000004")).expect("a deleted device's leftover");
    // The device that is off has a stale ledger: it is off.
    for udid in [PARKED, OFF] {
        write(state.join(sim_core::park::PARKED_DIR).join(format!("{udid}.json")), "{}");
    }
    let running = HashSet::from([RUNS.to_owned(), PARKED.to_owned()]);
    let mut r = Registry::default();
    devices(&mut r, "ios", ios_states(&set, Some(&state), &running));
    let text = r.render();
    check(&text).expect("valid");
    for (s, n) in [("booted", 1.0), ("parked", 1.0), ("shutdown", 1.0)] {
        assert_eq!(value(&text, &format!("simee_devices{{platform=\"ios\",state=\"{s}\"}}")), Some(n), "{text}");
    }
}

#[test]
fn a_scrape_reads_the_farm_from_its_state_files() {
    let dir = sim_core::scratch::Scratch::new("simee-farm-metrics-state");
    let state = dir.join("state");
    let android = Android::new(emu_avd::Env { sdk_root: Some(dir.join("sdk")), avd_home: dir.join("avd") });
    write(state.join("broker/pools/phones.json"), "{}");
    write(state.join("broker/pools/empty.json"), "{}");
    let member = |id: &str, s: &str| json!({"id": id, "state": s, "platform": "android", "uses": 0, "idle_since_s": 0, "parked": true, "lost": false, "failures": 0});
    let book = json!({"members": [member("a", "idle"), member("b", "idle"), member("c", "assigned")]});
    write(state.join("broker/pool-members/phones.json"), &book.to_string());
    let farm = sim_host::farm::Farm::at(state.join("farm"));
    farm.set_ceiling(Some(6)).expect("ceiling");
    farm.set_caps(&sim_host::farm::Caps { android: Some(4), ..Default::default() }).expect("caps");

    // A lease table of this test's own: other tests in the process lease devices in the shared one.
    crate::lease::use_table_in_test(Some(Box::leak(Box::new(sim_core::device_lease_store::Store::new(dir.join("leases"))))));
    let mut r = Registry::default();
    start_cpu();
    gauges(&mut r, &Sources { state: Some(state), ios_set: None, android: Some(android) });
    let text = r.render();
    check(&text).expect("valid");
    for (series, want) in [
        ("simee_devices{platform=\"android\",state=\"booted\"}", Some(0.0)),
        ("simee_leases_active", Some(0.0)),
        ("simee_sessions{state=\"open\"}", Some(0.0)),
        ("simee_sessions{state=\"closed\"}", Some(0.0)),
        ("simee_pool_warm{pool=\"phones\"}", Some(2.0)),
        ("simee_pool_warm{pool=\"empty\"}", Some(0.0)),
        ("simee_ceiling{platform=\"all\"}", Some(6.0)),
        ("simee_ceiling{platform=\"android\"}", Some(4.0)),
        ("simee_ceiling{platform=\"ios\"}", None),
    ] {
        assert_eq!(value(&text, series), want, "{series}: {text}");
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    assert!(value(&text, "simee_host_mem_free_bytes").is_some_and(|b| b > 0.0), "{text}");
}

struct Quiet;

impl BootHook for Quiet {
    fn start(&self, _: usize) -> Result<(), String> {
        Ok(())
    }

    fn launching(&self, i: usize) -> Result<(), String> {
        if i == 3 { Err("canceled".into()) } else { Ok(()) }
    }

    fn finished(&self, _: usize, _: &Value) {}
}

#[test]
fn boots_are_timed_by_kind_and_only_the_ones_that_were_launched_and_worked() {
    let addr = crate::metrics::start("127.0.0.1:0").expect("bind");
    assert_eq!(addr.ip(), std::net::Ipv4Addr::LOCALHOST);
    let dir = sim_core::scratch::Scratch::new("simee-farm-metrics-boots");
    let set = dir.join("set");
    write(set.join(RUNS).join("data/var/run/launchd_bootstrap.plist"), "");
    let set = Some(set.display().to_string());
    let android = Android::new(emu_avd::Env { sdk_root: Some(dir.join("sdk")), avd_home: dir.join("avd") });

    let p = json!({"platform": "ios", "devices": [RUNS, OFF, PARKED, "refused", "ran already"]});
    let hook = Timed::new(&Quiet, &p, false, set.clone(), &android);
    for i in 0..4 {
        assert_eq!(hook.launching(i).is_ok(), i < 3);
    }
    hook.finished(0, &json!({"device": RUNS, "boot_s": 4.0}));
    hook.finished(1, &json!({"device": OFF, "boot_s": 20.0}));
    hook.finished(2, &json!({"device": PARKED, "error": "it didn't boot"}));
    hook.finished(4, &json!({"device": "ran already", "boot_s": 0.1}));
    let clone = Timed::new(&Quiet, &p, true, set.clone(), &android);
    clone.launching(1).expect("launched");
    clone.finished(1, &json!({"device": OFF, "boot_s": 3.0}));
    Boot::begin(Platform::Ios, RUNS, &Value::Null, set, &android).expect("on").done(&json!({"boot_s": 5.0}));
    unpark_done(&json!({"device": "phone", "parked": true, "ready_ms": 12}), Duration::from_millis(80));
    unpark_done(&json!({"device": "phone", "parked": false}), Duration::from_millis(80));
    unpark_done(&json!({"device": "phone", "parked": true, "ready_error": "no answer"}), Duration::from_secs(30));

    let text = crate::metrics::render();
    check(&text).expect("valid");
    for (platform, kind, count, sum) in
        [("ios", "warm", 2.0, 9.0), ("ios", "cold", 1.0, 20.0), ("ios", "clone", 1.0, 3.0), ("android", "unpark", 1.0, 0.08)]
    {
        let labels = format!("{{kind=\"{kind}\",platform=\"{platform}\"}}");
        assert_eq!(value(&text, &format!("simee_boot_seconds_count{labels}")), Some(count), "{text}");
        assert_eq!(value(&text, &format!("simee_boot_seconds_sum{labels}")), Some(sum), "{text}");
    }
}
