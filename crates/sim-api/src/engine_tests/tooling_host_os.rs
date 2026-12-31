//! `simee-api-engine`'s `tooling_host::os_tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::tooling_host::*;
    pub(super) use std::path::PathBuf;
    pub(super) use sim_api_tooling::Ctx;
    pub(super) use sim_recording::recording::RecordingStore;
    pub(super) use crate::methods::Session;
}
use of_source::*;

use serde_json::{Value, json};


/// #6185: each method reads `os`, and refuses before it reads the host.
#[test]
fn the_tooling_methods_refuse_an_os_that_doesnt_fit_the_call() {
    let refused = |method: &str, p: Value| {
        crate::schema::check_params(method, &p).expect("a parameter the method takes");
        sim_api_tooling::tooling::call(&mut Session::default(), method, &p).expect_err(method)
    };
    for method in ["tooling_stage", "tooling_inventory", "tooling_check", "tooling_setup_plan", "tooling_setup"] {
        let e = refused(method, json!({"platform": "android", "os": ["ios"]}));
        assert!(e.contains("platform: android"), "{method}: {e}");
        let e = refused(method, json!({"platform": "ios", "os": ["ipados"]}));
        assert!(e.contains("ipados"), "{method}: {e}");
    }
    let e = refused("tooling_stage", json!({"platform": "ios", "os": ["ios"], "items": ["tvos:24K122"]}));
    assert!(e.contains("tvos:24K122") && e.contains("(ios)"), "{e}");
    let e = refused("tooling_setup_plan", json!({"os": ["ios"], "runtimes": ["tvOS"]}));
    assert!(e.contains("tvOS") && e.contains("(ios)"), "{e}");
}

const CHILD: &str = "SIMEE_TEST_APPLE_OSES_CHILD";

/// The host's setting is the whole process's environment, so a child of this test has it.
#[test]
fn a_call_reads_the_hosts_setting_and_its_own_os_wins() {
    if std::env::var_os(CHILD).is_none() {
        let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "engine_tests::tooling_host_os::a_call_reads_the_hosts_setting_and_its_own_os_wins", "--nocapture"])
            .env(CHILD, "1")
            .env("SIMEE_APPLE_OSES", "ios")
            .output()
            .expect("run the child");
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}{}", String::from_utf8_lossy(&out.stderr));
        return;
    }
    let refused = |method: &str, p: Value| sim_api_tooling::tooling::call(&mut Session::default(), method, &p).expect_err(method);
    let e = refused("tooling_stage", json!({"platform": "ios", "items": ["tvos:24K122"]}));
    assert!(e.contains("tvos:24K122") && e.contains("`SIMEE_APPLE_OSES` (ios)"), "{e}");
    for method in ["tooling_setup_plan", "tooling_setup"] {
        let e = refused(method, json!({"runtimes": ["tvOS"]}));
        assert!(e.contains("`SIMEE_APPLE_OSES` (ios)") && e.contains("--os tvos"), "{method}: {e}");
    }
    let e = refused("tooling_stage", json!({"platform": "ios", "os": ["tvos"], "items": ["ios:24B8118"]}));
    assert!(e.contains("`os` (tvos)") && !e.contains("SIMEE_APPLE_OSES"), "{e}");
    // An inventory of the host's ffmpeg alone answers everywhere.
    let ffmpeg = |p: Value| sim_api_tooling::tooling::call(&mut Session::default(), "tooling_inventory", &p).expect("inventory");
    let host = ffmpeg(json!({"platform": "ios", "kind": "ffmpeg", "sizes": false}));
    assert_eq!((&host["scoped_to"], &host["scoped_by"]), (&json!(["ios"]), &json!("SIMEE_APPLE_OSES")));
    assert!(host.get("mismatches").is_none(), "{host}");
    let own = ffmpeg(json!({"platform": "ios", "kind": "ffmpeg", "sizes": false, "os": ["tvos"]}));
    assert_eq!((&own["scoped_to"], &own["scoped_by"]), (&json!(["tvos"]), &json!("os")));
}
