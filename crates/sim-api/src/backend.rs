//! Two backends per device capability (#2428): each method that has both a stock-tool path (adb,
//! `xcrun simctl`, `devicectl`) and simee's native path declares them here, per platform, and runs
//! through [`run`] with its two closures. The `backend` parameter (`auto|native|stock`) picks;
//! the result says which path ran (`backend_used`) and, after a fallback, why (`fallback_reason`).
//! `help` lists each declared method's paths per platform. The rules are `sim_core::backend`'s.

use serde_json::{Value, json};
use sim_core::backend::{Attempt, Declared, Requested, Support};
use sim_core::platform::Platform;

use crate::params::str_param;

/// (method, platform, its paths there). A method listed here takes `backend?(auto|native|stock)`
/// in [`METHODS`](crate::METHODS) (a test checks both ways). A path that doesn't exist yet is
/// [`Support::Missing`], which `help` shows, and has an issue for it.
pub const DECLARED: &[(&str, Platform, Declared)] = &[
    // Native: the emulator's console `screenshot` (its renderer's own PNG). Stock: `adb exec-out screencap -p`.
    ("screenshot", Platform::Android, Declared { native: Support::All, stock: Support::All, mutating: false }),
    // Native: CoreSimulator's framebuffer. Stock: `xcrun simctl io <udid> screenshot`.
    ("screenshot", Platform::Ios, Declared { native: Support::All, stock: Support::All, mutating: false }),
];

/// What `method` declares on `platform`, if it has two backends at all.
pub fn declared(method: &str, platform: Platform) -> Option<Declared> {
    DECLARED.iter().find(|(m, pl, _)| *m == method && *pl == platform).map(|(_, _, d)| *d)
}

/// Whether `method` takes `backend` on any platform.
pub fn is_declared(method: &str) -> bool {
    DECLARED.iter().any(|(m, _, _)| *m == method)
}

/// `help`'s `backends` for `method`: per platform, each path as `all`, `since <OS major>` or
/// `missing`. `None` for a method with one path.
pub fn help(method: &str) -> Option<Value> {
    let mut out = serde_json::Map::new();
    for (_, platform, d) in DECLARED.iter().filter(|(m, _, _)| *m == method) {
        let shown = |s: Support| match s {
            Support::Missing => "missing".to_owned(),
            Support::All => "all".to_owned(),
            Support::Since(v) => format!("since {v}"),
        };
        out.insert(platform.as_str().to_owned(), json!({"native": shown(d.native), "stock": shown(d.stock)}));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// The `backend` parameter, checked before anything runs: a value that isn't a backend, or a
/// backend given to a method with one path, is refused rather than ignored.
pub fn check_param(method: &str, p: &Value) -> Result<(), String> {
    let Some(v) = p.get("backend").filter(|v| !v.is_null()) else { return Ok(()) };
    let Some(text) = v.as_str() else { return Err(format!("backend must be a string ({})", Requested::CHOICES)) };
    Requested::parse(Some(text))?;
    if is_declared(method) { Ok(()) } else { Err(format!("`{method}` has one path (simee's own) and takes no `backend`")) }
}

/// Runs `method` on a `platform` device by the `backend` its parameters ask for: `native` and
/// `stock` are its two paths, each given `ctx`; `os` gives the device's OS major version, read
/// only when a declared path has a minimum. The result carries `backend_used` and, after a
/// fallback, `fallback_reason`. A method not declared on `platform` runs native only.
pub fn run<C>(
    method: &str,
    platform: Platform,
    p: &Value,
    ctx: &mut C,
    os: impl FnOnce(&mut C) -> Option<u32>,
    native: impl FnOnce(&mut C) -> Result<Value, Attempt>,
    stock: impl FnOnce(&mut C) -> Result<Value, Attempt>,
) -> Result<Value, String> {
    let requested = Requested::parse(str_param(p, "backend"))?;
    let declared = declared(method, platform).unwrap_or(Declared { native: Support::All, stock: Support::Missing, mutating: true });
    let needs_os = matches!(declared.native, Support::Since(_)) || matches!(declared.stock, Support::Since(_));
    let version = if needs_os { os(ctx) } else { None };
    let plan = sim_core::backend::plan(requested, &declared, version).map_err(|e| format!("{method} on {}: {e}", platform.as_str()))?;
    let (value, report) = sim_core::backend::run(&plan, declared.mutating, ctx, native, stock)?;
    Ok(report.stamp(value))
}

/// The fields of `method`'s result that legitimately differ between its two paths, which the
/// parity harness leaves out of its comparison (`sim_core::backend::parity_diff`): the image
/// bytes of a screenshot (compared by pixels instead), and where they went.
pub fn parity_ignored(method: &str) -> &'static [&'static str] {
    match method {
        "screenshot" => &["png", "jpeg", "raw", "path"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The method table's parameters of `method`.
    fn params_of(method: &str) -> &'static str {
        crate::METHODS.iter().find(|(m, _, _)| *m == method).map(|(_, p, _)| *p).unwrap_or_else(|| panic!("{method} isn't in METHODS"))
    }

    #[test]
    fn every_declared_method_takes_backend_and_every_method_that_takes_it_is_declared() {
        let param = format!("backend?({})", Requested::CHOICES);
        for (m, platform, d) in DECLARED {
            assert!(params_of(m).contains(&param), "{m} declares two backends: its METHODS parameters need `{param}`");
            assert!(d.native.exists() || d.stock.exists(), "{m} on {} declares neither path", platform.as_str());
            assert!(crate::methods::platforms(m).contains(platform), "{m} declares {} but doesn't run there", platform.as_str());
        }
        for (m, params, _) in crate::METHODS {
            if params.contains("backend?") {
                assert!(is_declared(m), "{m} takes `backend` but declares no paths in backend::DECLARED");
            }
        }
    }

    #[test]
    fn help_lists_each_path_per_platform() {
        assert_eq!(
            help("screenshot"),
            Some(json!({"android": {"native": "all", "stock": "all"}, "ios": {"native": "all", "stock": "all"}}))
        );
        assert_eq!(help("tap"), None, "one path: no backends");
    }

    #[test]
    fn the_parameter_is_checked_before_the_call() {
        assert_eq!(check_param("screenshot", &json!({"backend": "stock"})), Ok(()));
        assert_eq!(check_param("tap", &json!({})), Ok(()));
        assert!(check_param("screenshot", &json!({"backend": "adb"})).expect_err("bad").contains("auto|native|stock"));
        assert!(check_param("screenshot", &json!({"backend": 1})).is_err());
        let e = check_param("tap", &json!({"backend": "native"})).expect_err("one path");
        assert!(e.contains("`tap` has one path"), "{e}");
    }

    #[test]
    fn run_stamps_the_path_and_the_fallback() {
        let both = |p: &Value| {
            run(
                "screenshot",
                Platform::Android,
                p,
                &mut (),
                |_| None,
                |_| Err(Attempt::NotRun("no console".into())),
                |_| Ok(json!({"width": 1})),
            )
        };
        assert_eq!(both(&json!({})), Ok(json!({"width": 1, "backend_used": "stock", "fallback_reason": "native failed: no console"})));
        assert_eq!(both(&json!({"backend": "native"})), Err("no console".into()));
        assert_eq!(both(&json!({"backend": "stock"})), Ok(json!({"width": 1, "backend_used": "stock"})));
        let undeclared =
            run("tap", Platform::Android, &json!({"backend": "stock"}), &mut (), |_| None, |_| Ok(Value::Null), |_| Ok(Value::Null));
        assert!(undeclared.expect_err("no stock").contains("no stock path"));
    }
}
