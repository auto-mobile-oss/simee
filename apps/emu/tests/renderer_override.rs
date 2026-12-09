//! A bad `SIMEE_RENDERER` stops a boot (#2373) and nothing else: modes that never load the
//! renderer keep working, so the stale variable can be found and the renderer fixed.

use std::process::{Command, Output};

fn emu(args: &[&str]) -> Output {
    let home = std::env::temp_dir().join(format!("emu-renderer-override-{}", std::process::id()));
    std::fs::create_dir_all(&home).expect("home");
    Command::new(env!("CARGO_BIN_EXE_emu"))
        .args(args)
        .env("SIMEE_RENDERER", home.join("nowhere"))
        .env("ANDROID_HOME", home.join("sdk"))
        .env("ANDROID_AVD_HOME", home.join("avd"))
        .env("HOME", &home)
        .env_remove("ANDROID_SDK_ROOT")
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
    // `-provision-renderer` may fail for its own reasons (no network here), never for the override.
    let out = emu(&["-provision-renderer", "-dry-run"]);
    assert!(!text(&out).contains("renderer override"), "{}", text(&out));
}

#[test]
fn a_bad_override_stops_a_boot_and_names_where_it_came_from() {
    let out = emu(&["-avd", "none", "-dry-run"]);
    assert!(!out.status.success());
    let err = text(&out);
    assert!(err.contains("the renderer override") && err.contains("named by SIMEE_RENDERER"), "{err}");
}
