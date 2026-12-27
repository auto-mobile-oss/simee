//! `simee host-app` end to end (#4487): simee's own Playground app started on host ART, 18 steps through its screens.
//! Skipped unless `SIMEE_E2E_HOST_APP` names its APK (`ondevice/android`'s playground, debug build). Needs what
//! `host_app` needs (docs/host-app.md): the runtime and layoutlib installed, a system image, a C compiler.
//!
//! ```text
//! SIMEE_E2E_HOST_APP=/path/to/playground-app-debug.apk cargo nextest run -p simee --test e2e_host_app --run-ignored all
//! ```

use std::process::Command;

use serde_json::Value;

/// Each step and a text its screen has to show.
const STEPS: [(&str, &str); 18] = [
    ("tap Skip", "Continue as Guest"),
    ("tap Continue as Guest", "Settings"),
    ("tap Settings", "you@somewhere.net"),
    ("tap you@somewhere.net", ""),
    ("back", ""),
    ("tap Demos", "Open UX Flow"),
    ("tap Open UX Flow", ""),
    ("back", ""),
    ("back", ""),
    ("tap Discover", "TAP SCREEN"),
    ("swipe 540,1900,540,500,1500", ""),
    ("swipe 540,1900,540,600,1500", ""),
    ("swipe 540,1900,540,1250,1500", "Long press for options"),
    ("hold Long press for options", "Share"),
    ("tap Share", ""),
    ("tap Text", "Basic Text Field"),
    ("tap Basic Text Field", ""),
    ("text hello", "hello"),
];

#[test]
#[ignore = "needs host ART, a system image and the Playground's APK in SIMEE_E2E_HOST_APP"]
fn the_playgrounds_screens_are_walked() {
    let Ok(apk) = std::env::var("SIMEE_E2E_HOST_APP") else { return eprintln!("skipped: SIMEE_E2E_HOST_APP isn't set") };
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app");
    let png = dir.join("last.png");
    let mut command = Command::new(env!("CARGO_BIN_EXE_simee"));
    command.args(["host-app", &apk, "--json"]);
    for (step, _) in STEPS {
        command.args(["--step", step]);
    }
    command.arg("--step").arg(format!("screenshot {}", png.display())).args(["--step", "observe"]);
    let out = command.output().expect("simee runs");
    let text = String::from_utf8_lossy(&out.stdout);
    let v: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}\n{}", String::from_utf8_lossy(&out.stderr)));
    assert!(out.status.success(), "{v:#}");
    assert_eq!((v["status"].as_str(), v["package"].as_str()), (Some("done"), Some("dev.jasonpearson.automobile.playground")));
    for (i, (step, want)) in STEPS.iter().enumerate() {
        let texts = v["steps"][i]["texts"].as_array().expect("texts");
        assert!(want.is_empty() || texts.iter().any(|t| t.as_str() == Some(want)), "after `{step}`, {want:?} isn't in {texts:?}");
    }
    let picture = std::fs::read(&png).expect("the picture");
    assert!(picture.starts_with(b"\x89PNG") && picture.len() > 20_000, "a drawn screen: {} bytes", picture.len());
    assert!(!v["steps"][19]["elements"].as_array().expect("elements").is_empty());
}
