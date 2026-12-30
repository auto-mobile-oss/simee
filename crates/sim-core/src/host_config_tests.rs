#![allow(clippy::unwrap_used)]

use super::*;

const FULL: &str = r#"
namespace = "fleet"
state_dir = "/var/lib/simee"
socket = "/run/simee/api.sock"
goldens = ["ios-18", "android-36"]

[ports]
emu = "6000-6511"

[ceilings]
total = 8
android = 4
ios = 4

[mcp]
toolsets = ["devices", "apps"]
read_only = true
http = "127.0.0.1:8931"

[logging]
level = "debug"
file = "/var/log/simee.log"

[[pools]]
name = "ios-warm"
platform = "ios"
candidates = ["A", "B"]
warm_min = 2
max = 4
idle_ttl_s = 600
park = false

[[pools]]
name = "droid"
platform = "android"
max = 2
"#;

#[test]
fn parses_every_table() {
    let c = parse(FULL).unwrap();
    assert_eq!(c.namespace.as_deref(), Some("fleet"));
    assert_eq!(c.emu_ports, Some(6000..=6511));
    assert_eq!(c.ceilings, Ceilings { total: Some(8), android: Some(4), ios: Some(4), ..Ceilings::default() });
    assert_eq!(c.goldens, ["ios-18", "android-36"]);
    assert!(c.mcp.read_only && c.mcp.toolsets.as_deref() == Some(&["devices".to_owned(), "apps".to_owned()][..]));
    assert_eq!(c.log_level.as_deref(), Some("debug"));
    assert_eq!(c.pools.len(), 2);
    assert_eq!(c.pools[1].warm_min, 0);
}

#[test]
fn empty_file_asks_for_nothing() {
    assert_eq!(parse("").unwrap(), HostConfig::default());
}

#[test]
fn errors_name_the_key() {
    let bad = |t: &str| parse(t).unwrap_err();
    assert!(bad("socket_x = \"x\"").contains("unknown key `socket_x`"));
    assert!(bad("[ceilings]\ntotalx = 1").contains("`ceilings.totalx`"));
    assert!(bad("[ceilings]\ntotal = -1").contains("`ceilings.total`"));
    assert!(bad("namespace = \"a/b\"").contains("a/b"));
    assert!(bad("[ports]\nemu = \"7000-6000\"").contains("ports.emu"));
    assert!(bad("[logging]\nlevel = \"loud\"").contains("logging.level"));
    assert!(bad("[[pools]]\nname = \"P\"\nplatform = \"ios\"\nmax = 1").contains("pools[0].name"));
    assert!(bad("[[pools]]\nname = \"p\"\nplatform = \"tv\"\nmax = 1").contains("android or ios"));
    assert!(bad("[[pools]]\nname = \"p\"\nplatform = \"ios\"").contains("`pools[0].max` is required"));
    assert!(bad("[[pools]]\nname = \"p\"\nplatform = \"ios\"\nwarm_min = 3\nmax = 2").contains("below"));
    assert!(bad("[[pools]]\nname = \"p\"\nplatform = \"ios\"\nmax = 1\nidle_ttl_s = 0").contains("above 0"));
    assert!(bad("[[pools]]\nname = \"p\"\nplatform = \"ios\"\nmax = 1\ncandidates = [\"a\", \"a\"]").contains("twice"));
    let two = "[[pools]]\nname = \"p\"\nplatform = \"ios\"\nmax = 1\n[[pools]]\nname = \"p\"\nplatform = \"ios\"\nmax = 1";
    assert!(bad(two).contains("declared twice"));
    assert!(bad("goldens = [1]").contains("goldens"));
    assert!(bad("= nope").contains("valid TOML"));
}

#[test]
fn lower_memory_is_one_of_three_words_and_its_variable_wins() {
    let c = parse("lower_memory = \"yes\"").unwrap();
    assert_eq!(c.env(|_| false), [("SIMEE_LOWER_MEMORY", "yes".into())]);
    assert!(c.env(|k| k == "SIMEE_LOWER_MEMORY").is_empty());
    assert!(parse("lower_memory = \"some\"").unwrap_err().contains("`lower_memory` is \"some\"; use yes, no or ask"));
    assert!(parse("lower_memory = true").unwrap_err().contains("lower_memory"));
}

#[test]
fn flags_and_environment_win_over_the_file() {
    let c = parse(FULL).unwrap();
    let all: Vec<_> = c.env(|_| false).into_iter().map(|(k, _)| k).collect();
    assert_eq!(all, ["SIMEE_NAMESPACE", "SIMEE_SOCKET", "SIMEE_STATE_DIR", "SIMEE_EMU_PORTS", "SIMEE_MCP_TOOLSETS", "SIMEE_LOG_LEVEL"]);
    let set = ["SIMEE_SOCKET", "SIMEE_EMU_PORTS", "SIMEE_MCP_TOOLSETS", "SIMEE_LOG_LEVEL"];
    let left: Vec<_> = c.env(|k| set.contains(&k)).into_iter().map(|(k, _)| k).collect();
    assert_eq!(left, ["SIMEE_NAMESPACE", "SIMEE_STATE_DIR"]);
}

#[test]
fn ceiling_and_pool_arguments() {
    let c = parse(FULL).unwrap();
    assert_eq!(c.farm_ceiling_args(), Some(json!({"ceiling": 8, "android": 4, "ios": 4})));
    assert_eq!(parse("").unwrap().farm_ceiling_args(), None);
    let calls = c.pool_set_calls();
    assert_eq!(calls[0]["park"], json!(false));
    assert_eq!(calls[0]["idle_ttl_s"], json!(600));
    assert!(calls[1].get("park").is_none() && calls[1].get("idle_ttl_s").is_none());
}

#[test]
fn pool_changes_diff_declared_against_present() {
    let c = parse(FULL).unwrap();
    let stored = |p: &Pool| {
        let mut v = pool_args(p);
        v["idle_ttl_s"] = json!(v.get("idle_ttl_s").cloned().unwrap_or(json!(1800)));
        v["park"] = json!(v.get("park").cloned().unwrap_or(json!(true)));
        (p.name.clone(), v)
    };
    // Nothing present: both are new.
    assert_eq!(pool_changes(&c.pools, &[]).set.len(), 2);
    // Both present with defaults filled in: no change, an extra pool is deleted.
    let mut present: Vec<_> = c.pools.iter().map(stored).collect();
    present.push(("old".into(), json!({})));
    let ch = pool_changes(&c.pools, &present);
    assert!(ch.set.is_empty());
    assert_eq!(ch.delete, ["old"]);
    // A changed option sets just that pool.
    present[0].1["max"] = json!(9);
    let ch = pool_changes(&c.pools, &present);
    assert_eq!(ch.set.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["ios-warm"]);
}

#[test]
fn ports_accept_one_port_and_reject_junk() {
    assert_eq!(parse_ports("5554").unwrap(), 5554..=5554);
    assert!(parse_ports("a-b").is_err() && parse_ports("0-5").is_err());
}

#[test]
fn a_cap_the_file_stopped_naming_is_cleared_and_a_hand_made_one_is_not() {
    let was = Applied { ceilings: vec!["ceiling".into(), "ios".into()], ..Applied::default() };
    let c = parse("[ceilings]\ntotal = 3").unwrap();
    assert_eq!(c.ceiling_changes(&was), Some(json!({"ceiling": 3, "ios": 0})));
    assert_eq!(c.ceiling_changes(&Applied::default()), Some(json!({"ceiling": 3})));
    assert_eq!(parse("").unwrap().ceiling_changes(&Applied::default()), None);
}

#[test]
fn settings_a_running_server_cannot_take_are_named() {
    let c = parse(FULL).unwrap();
    assert!(c.restart_changes(&c).is_empty());
    // Pools, ceilings and goldens apply live: none of them is named.
    assert_eq!(
        c.restart_changes(&HostConfig::default()),
        ["namespace", "state_dir", "socket", "ports.emu", "mcp.toolsets", "mcp.read_only", "mcp.http", "logging.level", "logging.file"]
    );
}

#[test]
fn a_pool_as_its_file_stores_it_is_unchanged() {
    let c = parse(FULL).unwrap();
    let stored = |p: &Pool| {
        let (config, _) = crate::broker::pool_state::PoolConfig::render(&p.name, &pool_settings(p)).unwrap();
        (p.name.clone(), config.to_json())
    };
    let present: Vec<_> = c.pools.iter().map(stored).collect();
    assert_eq!(pool_changes(&c.pools, &present), PoolChanges::default());
}

#[test]
fn a_pool_with_requirements_and_the_vcpu_and_boot_caps_reach_the_calls() {
    let text = r#"
[ceilings]
android_vcpus = 16
android_boots = 2
ios_boots = 1

[[pools]]
name = "made"
max = 2
reset = "baseline"
[pools.requirements]
platform = "android"
form_factor = "phone"
"#;
    let c = parse(text).unwrap();
    assert_eq!(c.farm_ceiling_args(), Some(json!({"android_vcpus": 16, "android_boots": 2, "ios_boots": 1})));
    let set = &c.pool_set_calls()[0];
    assert_eq!((&set["platform"], &set["reset"]), (&json!("android"), &json!("baseline")));
    assert_eq!(set["requirements"], json!({"platform": "android", "form_factor": "phone"}));
    // As stored, it is the same pool; one whose requirements the file dropped is set again.
    let (stored, _) = crate::broker::pool_state::PoolConfig::render("made", &pool_settings(&c.pools[0])).unwrap();
    let present = [("made".to_owned(), stored.to_json())];
    assert_eq!(pool_changes(&c.pools, &present), PoolChanges::default());
    let plain = parse("[[pools]]\nname = \"made\"\nplatform = \"android\"\nmax = 2").unwrap();
    assert_eq!(pool_changes(&plain.pools, &present).set.len(), 1);
    let bad = parse(&text.replace("\"phone\"", "\"toaster\"")).unwrap_err();
    assert!(bad.contains("pools[0]"), "{bad}");
}

/// #5462: the sessions' windows are one variable, which a flag or the environment replaces.
#[test]
fn the_sessions_windows_are_checked_and_set() {
    let c = parse("[sessions]\nidle_s = 60\nowner_gone_s = 20").expect("reads");
    let want = (crate::broker::liveness::WINDOWS_ENV, OsString::from("idle_s=60,owner_gone_s=20"));
    assert!(c.env(|_| false).contains(&want));
    assert!(!c.env(|k| k == want.0).contains(&want));
    assert_eq!(c.restart_changes(&HostConfig::default()), ["sessions"]);
    for (bad, says) in [("idle_s = 1", "idle_s must be 5-3600"), ("nap_s = 60", "sessions.nap_s"), ("idle_s = \"60\"", "whole number")] {
        let e = parse(&format!("[sessions]\n{bad}")).expect_err(bad);
        assert!(e.contains(says), "{bad}: {e}");
    }
}

/// #5612: a variable of the platform's wins over the file, and the file sets those variables.
#[test]
fn device_directories_go_under_the_platforms_variables() {
    let c = parse("avd_dir = \"/a\"\nandroid_sdk_dir = \"/s\"\nios_device_set = \"/i\"\nxcode_dir = \"/x\"").unwrap();
    let with = |set: &[&str]| -> Vec<&'static str> { c.env(|k| set.contains(&k)).into_iter().map(|(k, _)| k).collect() };
    assert_eq!(with(&[]), ["SIMEE_IOS_DEVICE_SET", "SIMEE_XCODE_DIR", "ANDROID_AVD_HOME", "ANDROID_HOME", "ANDROID_SDK_ROOT"]);
    assert_eq!(with(&["ANDROID_USER_HOME", "ANDROID_SDK_ROOT"]), ["SIMEE_IOS_DEVICE_SET", "SIMEE_XCODE_DIR"]);
}
