//! `simee host-app` end to end (#4487): simee's own Playground app started on host ART, 18 steps through its screens.
//! Skipped unless `SIMEE_E2E_HOST_APP` names its APK (`ondevice/android`'s playground, debug build). Needs what
//! `host_app` needs (docs/host-app.md): the runtime and layoutlib installed, a system image, a C compiler.
//!
//! ```text
//! SIMEE_E2E_HOST_APP=/path/to/playground-app-debug.apk cargo nextest run -p simee --test e2e_host_app --run-ignored all
//! ```

use std::path::Path;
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

/// The answer of `simee host-app`, with whether it exited 0.
fn host_app(args: &[&str]) -> (bool, Value) {
    let out = Command::new(env!("CARGO_BIN_EXE_simee")).arg("host-app").args(args).arg("--json").output().expect("simee runs");
    let text = String::from_utf8_lossy(&out.stdout);
    let v = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{e}: {text}\n{}", String::from_utf8_lossy(&out.stderr)));
    (out.status.success(), v)
}

/// `apk` without its native libraries, which `--strict` refuses an APK for.
fn without_libraries(apk: &str, to: &Path) {
    let mut from = zip::ZipArchive::new(std::fs::File::open(apk).expect("the APK")).expect("a zip");
    let mut out = zip::ZipWriter::new(std::fs::File::create(to).expect("a copy"));
    for i in 0..from.len() {
        let entry = from.by_index_raw(i).expect("an entry");
        if !entry.name().expect("a name").starts_with("lib/") {
            out.raw_copy_file(entry).expect("copied");
        }
    }
    out.finish().expect("written");
}

#[test]
#[ignore = "needs host ART, a system image and the Playground's APK in SIMEE_E2E_HOST_APP"]
fn the_playgrounds_screens_are_walked() {
    let Ok(apk) = std::env::var("SIMEE_E2E_HOST_APP") else { return eprintln!("skipped: SIMEE_E2E_HOST_APP isn't set") };
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app");
    let png = dir.join("last.png");
    let shot = format!("screenshot {}", png.display());
    let mut args = vec![apk.as_str()];
    for (step, _) in STEPS {
        args.extend(["--step", step]);
    }
    args.extend(["--step", &shot, "--step", "observe"]);
    let (passed, v) = host_app(&args);
    assert!(passed, "{v:#}");
    assert_eq!((v["status"].as_str(), v["package"].as_str()), (Some("done"), Some("dev.jasonpearson.automobile.playground")));
    for (i, (step, want)) in STEPS.iter().enumerate() {
        let texts = v["steps"][i]["texts"].as_array().expect("texts");
        assert!(want.is_empty() || texts.iter().any(|t| t.as_str() == Some(want)), "after `{step}`, {want:?} isn't in {texts:?}");
    }
    let picture = std::fs::read(&png).expect("the picture");
    assert!(picture.starts_with(b"\x89PNG") && picture.len() > 20_000, "a drawn screen: {} bytes", picture.len());
    assert!(!v["steps"][19]["elements"].as_array().expect("elements").is_empty());
}

/// Nothing a start needs is left to a stand-in nobody has read: strict lets it through.
#[test]
#[ignore = "needs host ART, a system image and the Playground's APK in SIMEE_E2E_HOST_APP"]
fn a_start_is_exact() {
    let Ok(apk) = std::env::var("SIMEE_E2E_HOST_APP") else { return eprintln!("skipped: SIMEE_E2E_HOST_APP isn't set") };
    let dir = sim_core::scratch::Scratch::new("simee-e2e-host-app-strict");
    let plain = dir.join("plain.apk");
    without_libraries(&apk, &plain);
    let (passed, v) = host_app(&[plain.to_str().expect("a path"), "--strict"]);
    assert!(passed, "{v:#}");
    assert_eq!((v["status"].as_str(), v["exact"].as_bool()), (Some("done"), Some(true)));
}
