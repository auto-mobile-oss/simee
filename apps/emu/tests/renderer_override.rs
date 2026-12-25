//! A bad `SIMEE_RENDERER` stops a boot (#2373) and nothing else: modes that never load the
//! renderer keep working, so the stale variable can be found and the renderer fixed.

use std::process::{Command, Output};

/// A download server that answers at once, offline too: nothing listens on the discard port.
const NO_SERVER: &str = "http://127.0.0.1:9/";

fn emu(args: &[&str]) -> Output {
    let home = sim_core::scratch::Scratch::new("emu-renderer-override");
    Command::new(env!("CARGO_BIN_EXE_emu"))
        .args(args)
        .env("SIMEE_RENDERER", home.join("nowhere"))
        .env("ANDROID_HOME", home.join("sdk"))
        .env("ANDROID_AVD_HOME", home.join("avd"))
        .env("HOME", home.path())
        .env_remove("ANDROID_SDK_ROOT")
        .env("SDK_TEST_BASE_URL", NO_SERVER)
        .env("SIMEE_GFXSTREAM_BASE_URL", NO_SERVER)
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .output()
        .expect("emu runs")
}

fn text(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

#[test]
fn a_bad_override_doesnt_break_modes_that_never_load_the_renderer() {
    for args in [&["-help"][..], &["-version"], &["-list-avds"]] {
        let out = emu(args);
        assert!(out.status.success(), "emu {args:?}:\n{}", text(&out));
    }
    // `-provision-renderer` gets past the override to the manifest, which nothing serves here (#4891).
    let out = text(&emu(&["-provision-renderer", "-dry-run"]));
    assert!(!out.contains("renderer override"), "{out}");
    assert!(out.contains(&format!("{NO_SERVER}repository2-3.xml")), "{out}");
}

#[test]
fn a_bad_override_stops_a_boot_and_names_where_it_came_from() {
    let out = emu(&["-avd", "none", "-dry-run"]);
    assert!(!out.status.success());
    let err = text(&out);
    assert!(err.contains("the renderer override") && err.contains("named by SIMEE_RENDERER"), "{err}");
}
