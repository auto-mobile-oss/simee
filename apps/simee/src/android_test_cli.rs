//! `simee android-test` (#5475): the `android_test` method (docs/android-test.md). The report is
//! `host-test`'s, with a line per device; the command exits non-zero unless every test ran and passed.

use std::io::Write;

use anyhow::Result;
use serde_json::{Value, json};

/// `simee android-test`'s arguments.
#[derive(clap::Args)]
pub struct AndroidTestArgs {
    /// The running devices to use.
    #[arg(required = true)]
    pub devices: Vec<String>,
    /// The app's APK.
    #[arg(long)]
    pub app: String,
    /// The test APK, whose manifest names the runner.
    #[arg(long)]
    pub test: String,
    /// `Class`, `Class#method` or `pkg.*`; `*` is any run of characters.
    #[arg(long)]
    pub filter: Option<String>,
    /// How long a test may say nothing before its app is stopped (default 300).
    #[arg(long)]
    pub test_timeout_s: Option<u64>,
    /// auto, native (simee's own adb client) or stock (the adb binary).
    #[arg(long)]
    pub backend: Option<String>,
    /// Print the method's JSON answer.
    #[arg(long)]
    pub json: bool,
}

/// The method's parameters from the flags, paths from this shell's directory.
fn params(a: &AndroidTestArgs) -> Result<Value> {
    let cwd = std::env::current_dir()?;
    let mut p = json!({"devices": a.devices, "app_apk": cwd.join(&a.app), "test_apk": cwd.join(&a.test)});
    for (k, v) in [("filter", &a.filter), ("backend", &a.backend)] {
        if let Some(v) = v {
            p[k] = json!(v);
        }
    }
    if let Some(n) = a.test_timeout_s {
        p["test_timeout_s"] = json!(n);
    }
    Ok(p)
}

pub fn run(a: AndroidTestArgs, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write) -> Result<()> {
    let r = call("android_test", params(&a)?)?;
    if a.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
    } else {
        crate::host_test_cli::write_report(&r, out)?;
        for d in r["devices"].as_array().into_iter().flatten() {
            writeln!(out, "{}: {} test(s) in {} run(s)", d["device"].as_str().unwrap_or("?"), d["tests"], d["runs"])?;
        }
    }
    if r["passed"] == json!(true) { Ok(()) } else { anyhow::bail!("{}", r["failure"].as_str().unwrap_or("the tests did not pass")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flags_reach_the_method_and_a_failed_run_is_an_error() {
        let args = |json| AndroidTestArgs {
            devices: vec!["a".into(), "b".into()],
            app: "app.apk".into(),
            test: "t.apk".into(),
            filter: Some("x.*".into()),
            test_timeout_s: Some(9),
            backend: None,
            json,
        };
        let cwd = std::env::current_dir().expect("cwd");
        let mut out = Vec::new();
        let answer = |passed: bool| {
            json!({"passed": passed, "failure": "1 test(s) failed", "summary": "OK (1 test)", "ending": {"kind": "completed"}, "backend_used": "stock",
                "devices": [{"device": "a", "tests": 1, "runs": 1}], "results": []})
        };
        let mut sent = Value::Null;
        run(
            args(false),
            &mut |m, p| {
                assert_eq!(m, "android_test");
                sent = p;
                Ok(answer(true))
            },
            &mut out,
        )
        .expect("passed");
        assert_eq!(
            sent,
            json!({"devices": ["a", "b"], "app_apk": cwd.join("app.apk"), "test_apk": cwd.join("t.apk"), "filter": "x.*", "test_timeout_s": 9})
        );
        let text = String::from_utf8(out).expect("text");
        assert!(text.contains("OK (1 test)") && text.contains("a: 1 test(s) in 1 run(s)"), "{text}");
        let e = run(args(true), &mut |_, _| Ok(answer(false)), &mut Vec::new()).expect_err("failed");
        assert!(e.to_string().contains("1 test(s) failed"), "{e}");
    }
}
