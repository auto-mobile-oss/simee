//! Which path runs a device capability (#2428): the stock tool (adb, `simctl`, `devicectl`) or
//! simee's own route (emu's console and guest channels, CoreSimulator, HID and the framebuffer).
//!
//! A method with both paths takes `backend: auto|native|stock`. `auto` prefers native and falls
//! back to stock where native isn't declared for the platform, isn't supported on the device's OS
//! version, or didn't work, and never after a mutating call may have run. The result says which
//! path ran (`backend_used`) and, after a fallback, why (`fallback_reason`). This module is the
//! pure part: the request, each method's declaration, the plan, the run and its report, and the
//! parity comparison the two-path tests use. `sim-api`'s `backend.rs` holds the declarations.

use serde_json::Value;

/// The `backend` parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Requested {
    /// Native first, stock where native can't run.
    #[default]
    Auto,
    /// Native only: an error says why it couldn't run.
    Native,
    /// The stock tool only.
    Stock,
}

impl Requested {
    /// The parameter's choices, as the method table and its schema write them.
    pub const CHOICES: &'static str = "auto|native|stock";
    /// The parameter's description in every schema that has it.
    pub const NOTE: &'static str = "auto prefers native";

    /// `backend`'s value; absent is [`Requested::Auto`].
    pub fn parse(value: Option<&str>) -> Result<Requested, String> {
        match value {
            None | Some("auto") => Ok(Requested::Auto),
            Some("native") => Ok(Requested::Native),
            Some("stock") => Ok(Requested::Stock),
            Some(other) => Err(format!("backend must be one of {}, not `{other}`", Self::CHOICES)),
        }
    }
}

/// One of the two paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Path {
    Native,
    Stock,
}

impl Path {
    pub fn as_str(self) -> &'static str {
        match self {
            Path::Native => "native",
            Path::Stock => "stock",
        }
    }
}

/// Whether a path exists for a method on one platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    /// Not implemented: `help` says so, and the method has an issue for it.
    Missing,
    /// On every OS version the platform's devices run.
    All,
    /// From this OS major version on (Android's API level, iOS's major version).
    Since(u32),
}

impl Support {
    pub fn exists(self) -> bool {
        self != Support::Missing
    }

    /// Why this path can't run on a device of OS major version `os`, if it can't. An unknown
    /// version is tried: the path's own error says more than a guess would.
    fn refusal(self, path: Path, os: Option<u32>) -> Option<String> {
        match (self, os) {
            (Support::Missing, _) => Some(format!("no {} path is implemented for this platform", path.as_str())),
            (Support::Since(need), Some(have)) if have < need => {
                Some(format!("the {} path needs OS version {need} or later; the device runs {have}", path.as_str()))
            }
            _ => None,
        }
    }
}

/// A method's two paths on one platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Declared {
    pub native: Support,
    pub stock: Support,
    /// Whether the method changes the device: a mutating call that failed after it may have run
    /// never falls back, so it can't run twice.
    pub mutating: bool,
}

impl Declared {
    /// The paths that exist, native first.
    pub fn paths(&self) -> Vec<Path> {
        [(Path::Native, self.native), (Path::Stock, self.stock)].into_iter().filter(|(_, s)| s.exists()).map(|(p, _)| p).collect()
    }

    fn support(&self, path: Path) -> Support {
        match path {
            Path::Native => self.native,
            Path::Stock => self.stock,
        }
    }
}

/// What to run: `first`, then `then` when `first` didn't work and may be retried. `skipped` is
/// why native was passed over before anything ran (an `auto` call that starts on stock).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub first: Path,
    pub then: Option<Path>,
    pub skipped: Option<String>,
}

/// The plan for `requested` on a method declared `declared`, on a device of OS major version `os`
/// (`None`: unknown). An explicit path that can't run is an error saying why; so is `auto` when
/// neither can.
pub fn plan(requested: Requested, declared: &Declared, os: Option<u32>) -> Result<Plan, String> {
    let refusal = |path: Path| declared.support(path).refusal(path, os);
    match requested {
        Requested::Native | Requested::Stock => {
            let path = if requested == Requested::Native { Path::Native } else { Path::Stock };
            match refusal(path) {
                Some(why) => Err(format!("backend {}: {why}", path.as_str())),
                None => Ok(Plan { first: path, then: None, skipped: None }),
            }
        }
        Requested::Auto => match (refusal(Path::Native), refusal(Path::Stock)) {
            (None, stock) => Ok(Plan { first: Path::Native, then: stock.is_none().then_some(Path::Stock), skipped: None }),
            (Some(why), None) => Ok(Plan { first: Path::Stock, then: None, skipped: Some(why) }),
            (Some(native), Some(stock)) => Err(format!("neither path can run: {native}; {stock}")),
        },
    }
}

/// Marks an `act`'s error as a refusal the device gave before it changed anything (a provider's
/// permission check throwing SecurityException): [`run`] then treats it as a check that failed,
/// so `auto` may try the other path even for a mutating method. The marker never reaches the
/// caller's message.
const REFUSED: &str = "\u{0}refused\u{0}";

/// `why` as an `act` error meaning the device refused the call before acting on it (#2775): only
/// for a refusal the device itself says happened before any change, never a timeout or a lost
/// connection, which may have run.
pub fn refused(why: impl Into<String>) -> String {
    format!("{REFUSED}{}", why.into())
}

/// How a path that didn't produce a result ended. Only [`run`] makes one: a path's `check`
/// failing is [`Attempt::NotRun`], its `act` failing is [`Attempt::Failed`] (unless the act says
/// the device [`refused`] it before acting), so a path can't claim that nothing ran after it
/// touched the device.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Attempt {
    /// The check refused before anything reached the device: the other path may run.
    NotRun(String),
    /// The work started and failed: a mutating method doesn't fall back, as it may have run.
    Failed(String),
}

impl Attempt {
    fn message(&self) -> &str {
        match self {
            Attempt::NotRun(m) | Attempt::Failed(m) => m,
        }
    }

    /// Whether the other path may run after this.
    fn may_fall_back(&self, mutating: bool) -> bool {
        matches!(self, Attempt::NotRun(_)) || !mutating
    }
}

/// Which path ran and why it wasn't the first choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub used: Path,
    pub fallback_reason: Option<String>,
}

impl Report {
    /// Puts `backend_used` (and `fallback_reason` after a fallback) on an object result. Any other
    /// result is returned as it is: the report never changes a result's shape, so a method with
    /// two backends answers an object (`sim-api`'s dispatch test checks each declared one does).
    pub fn stamp(&self, result: Value) -> Value {
        let Value::Object(mut fields) = result else { return result };
        fields.insert("backend_used".into(), Value::from(self.used.as_str()));
        if let Some(why) = &self.fallback_reason {
            fields.insert("fallback_reason".into(), Value::from(why.as_str()));
        }
        Value::Object(fields)
    }
}

/// Runs `plan` with `ctx`. Each path is a pair: `check`, which looks before anything reaches the
/// device (the tool is there, the device and options suit this path) and hands what it found to
/// `act`, which does the work. A check's error means nothing ran, so the plan's other path may
/// run; an act's error may have run, so a `mutating` method stops there. The first path's result
/// wins; after a fallback the report says why. An error carries both paths' messages, or the one
/// message both gave (a request both paths refuse, such as one missing a parameter).
#[allow(clippy::type_complexity)]
pub fn run<C, T, N, S>(
    plan: &Plan,
    mutating: bool,
    ctx: &mut C,
    native: (impl FnOnce(&mut C) -> Result<N, String>, impl FnOnce(&mut C, N) -> Result<T, String>),
    stock: (impl FnOnce(&mut C) -> Result<S, String>, impl FnOnce(&mut C, S) -> Result<T, String>),
) -> Result<(T, Report), String> {
    fn step<C, T, P>(
        ctx: &mut C,
        way: Option<(impl FnOnce(&mut C) -> Result<P, String>, impl FnOnce(&mut C, P) -> Result<T, String>)>,
    ) -> Result<T, Attempt> {
        let (check, act) = way.ok_or_else(|| Attempt::NotRun("this path ran already".into()))?;
        let found = check(ctx).map_err(Attempt::NotRun)?;
        act(ctx, found).map_err(|e| match e.strip_prefix(REFUSED) {
            Some(why) => Attempt::NotRun(why.to_owned()),
            None => Attempt::Failed(e),
        })
    }
    let (mut native, mut stock) = (Some(native), Some(stock));
    let mut go = |path: Path, ctx: &mut C| match path {
        Path::Native => step(ctx, native.take()),
        Path::Stock => step(ctx, stock.take()),
    };
    let first = match go(plan.first, ctx) {
        Ok(value) => return Ok((value, Report { used: plan.first, fallback_reason: plan.skipped.clone() })),
        Err(attempt) => attempt,
    };
    let Some(then) = plan.then.filter(|_| first.may_fall_back(mutating)) else {
        return Err(first.message().to_owned());
    };
    let why = format!("{} failed: {}", plan.first.as_str(), first.message());
    match go(then, ctx) {
        Ok(value) => Ok((value, Report { used: then, fallback_reason: Some(why) })),
        Err(second) if second.message() == first.message() => Err(second.message().to_owned()),
        Err(second) => Err(format!("{why}; then {} failed: {}", then.as_str(), second.message())),
    }
}

/// The parity harness's comparison: where `native` and `stock` results differ once the fields in
/// `ignore` (and the report's own fields) are left out, one line per difference, by JSON pointer.
/// Empty means they agree.
pub fn parity_diff(native: &Value, stock: &Value, ignore: &[&str]) -> Vec<String> {
    let mut diffs = Vec::new();
    walk("", native, stock, ignore, &mut diffs);
    diffs
}

fn walk(at: &str, a: &Value, b: &Value, ignore: &[&str], out: &mut Vec<String>) {
    let skip = |k: &str| ignore.contains(&k) || k == "backend_used" || k == "fallback_reason";
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            let mut keys: Vec<&String> = x.keys().chain(y.keys()).filter(|k| !skip(k)).collect();
            keys.sort();
            keys.dedup();
            for k in keys {
                let here = format!("{at}/{k}");
                match (x.get(k), y.get(k)) {
                    (Some(a), Some(b)) => walk(&here, a, b, ignore, out),
                    (Some(_), None) => out.push(format!("{here}: only native has it")),
                    (None, _) => out.push(format!("{here}: only stock has it")),
                }
            }
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            for (i, (a, b)) in x.iter().zip(y).enumerate() {
                walk(&format!("{at}/{i}"), a, b, ignore, out);
            }
        }
        _ if a == b => {}
        _ => out.push(format!("{}: native {a}, stock {b}", if at.is_empty() { "/" } else { at })),
    }
}

/// The mean absolute difference of two same-sized RGBA images per channel byte (0-255), for
/// comparing two paths' screenshots of one screen; `None` when their sizes differ.
pub fn mean_pixel_difference(a: &crate::frame::Frame, b: &crate::frame::Frame) -> Option<f64> {
    if (a.width, a.height) != (b.width, b.height) || a.rgba.len() != b.rgba.len() {
        return None;
    }
    if a.rgba.is_empty() {
        return Some(0.0);
    }
    let sum: u64 = a.rgba.iter().zip(&b.rgba).map(|(x, y)| u64::from(x.abs_diff(*y))).sum();
    Some(sum as f64 / a.rgba.len() as f64)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const BOTH: Declared = Declared { native: Support::All, stock: Support::All, mutating: false };

    /// Runs `plan` with paths that end as given: `Attempt::NotRun` fails the path's check,
    /// `Attempt::Failed` its act. `ran` lists the paths whose check was reached.
    fn run_with(
        plan: &Plan,
        mutating: bool,
        native: Result<&str, Attempt>,
        stock: Result<&str, Attempt>,
    ) -> (Vec<Path>, Result<(String, Report), String>) {
        #[allow(clippy::type_complexity)]
        fn way(
            path: Path,
            outcome: Result<&str, Attempt>,
        ) -> (
            impl FnOnce(&mut Vec<Path>) -> Result<Result<String, String>, String>,
            impl FnOnce(&mut Vec<Path>, Result<String, String>) -> Result<String, String>,
        ) {
            let check = move |ran: &mut Vec<Path>| {
                ran.push(path);
                match outcome {
                    Err(Attempt::NotRun(why)) => Err(why),
                    Err(Attempt::Failed(why)) => Ok(Err(why)),
                    Ok(v) => Ok(Ok(v.to_owned())),
                }
            };
            (check, |_: &mut Vec<Path>, found: Result<String, String>| found)
        }
        let mut ran = Vec::new();
        let out = run(plan, mutating, &mut ran, way(Path::Native, native), way(Path::Stock, stock));
        (ran, out)
    }

    #[test]
    fn the_parameter_defaults_to_auto_and_refuses_anything_else() {
        assert_eq!(Requested::parse(None), Ok(Requested::Auto));
        assert_eq!(Requested::parse(Some("auto")), Ok(Requested::Auto));
        assert_eq!(Requested::parse(Some("native")), Ok(Requested::Native));
        assert_eq!(Requested::parse(Some("stock")), Ok(Requested::Stock));
        let e = Requested::parse(Some("adb")).expect_err("not a backend");
        assert!(e.contains("auto|native|stock") && e.contains("`adb`"), "{e}");
    }

    #[test]
    fn auto_prefers_native_and_keeps_stock_as_the_fallback() {
        let p = plan(Requested::Auto, &BOTH, Some(36)).expect("plan");
        assert_eq!(p, Plan { first: Path::Native, then: Some(Path::Stock), skipped: None });
        let (ran, out) = run_with(&p, false, Ok("n"), Ok("s"));
        assert_eq!(ran, [Path::Native], "stock never runs when native works");
        assert_eq!(out.expect("ran").1, Report { used: Path::Native, fallback_reason: None });
    }

    #[test]
    fn native_and_stock_run_only_their_own_path() {
        let n = plan(Requested::Native, &BOTH, None).expect("native");
        assert_eq!(n, Plan { first: Path::Native, then: None, skipped: None });
        let (ran, out) = run_with(&n, false, Err(Attempt::NotRun("no console".into())), Ok("s"));
        assert_eq!(ran, [Path::Native], "an explicit native never falls back");
        assert_eq!(out.expect_err("failed"), "no console");

        let s = plan(Requested::Stock, &BOTH, None).expect("stock");
        let (ran, out) = run_with(&s, false, Ok("n"), Ok("s"));
        assert_eq!(ran, [Path::Stock]);
        assert_eq!(out.expect("ran"), ("s".into(), Report { used: Path::Stock, fallback_reason: None }));
    }

    #[test]
    fn a_missing_path_is_refused_when_asked_for_and_skipped_by_auto() {
        let stock_only = Declared { native: Support::Missing, ..BOTH };
        let e = plan(Requested::Native, &stock_only, None).expect_err("unavailable");
        assert!(e.starts_with("backend native: no native path"), "{e}");
        let p = plan(Requested::Auto, &stock_only, None).expect("auto");
        assert_eq!((p.first, p.then), (Path::Stock, None));
        let (_, out) = run_with(&p, false, Ok("n"), Ok("s"));
        let report = out.expect("ran").1;
        assert_eq!(report.used, Path::Stock);
        assert!(report.fallback_reason.as_deref().is_some_and(|r| r.contains("no native path")), "{report:?}");

        let native_only = Declared { stock: Support::Missing, ..BOTH };
        assert!(plan(Requested::Stock, &native_only, None).expect_err("no stock").contains("no stock path"));
        assert_eq!(plan(Requested::Auto, &native_only, None).expect("auto").then, None, "nothing to fall back to");
        let neither = Declared { native: Support::Missing, stock: Support::Missing, mutating: false };
        assert!(plan(Requested::Auto, &neither, None).expect_err("none").starts_with("neither path can run"));
    }

    #[test]
    fn an_os_version_below_a_paths_minimum_is_unsupported() {
        let newer = Declared { native: Support::Since(17), ..BOTH };
        let p = plan(Requested::Auto, &newer, Some(16)).expect("auto");
        assert_eq!(p.first, Path::Stock);
        assert_eq!(p.skipped.as_deref(), Some("the native path needs OS version 17 or later; the device runs 16"));
        let e = plan(Requested::Native, &newer, Some(16)).expect_err("too old");
        assert!(e.contains("needs OS version 17"), "{e}");
        assert_eq!(plan(Requested::Auto, &newer, Some(17)).expect("new enough").first, Path::Native);
        assert_eq!(plan(Requested::Auto, &newer, None).expect("unknown is tried").first, Path::Native);
        let stock_newer = Declared { stock: Support::Since(30), ..BOTH };
        assert_eq!(plan(Requested::Auto, &stock_newer, Some(29)).expect("auto").then, None, "no fallback to a stock that can't run");
    }

    #[test]
    fn a_fallback_says_why_and_a_double_failure_names_both() {
        let p = plan(Requested::Auto, &BOTH, None).expect("plan");
        let (ran, out) = run_with(&p, false, Err(Attempt::Failed("framebuffer gone".into())), Ok("s"));
        assert_eq!(ran, [Path::Native, Path::Stock]);
        let (value, report) = out.expect("stock ran");
        assert_eq!(value, "s");
        assert_eq!(report, Report { used: Path::Stock, fallback_reason: Some("native failed: framebuffer gone".into()) });

        let (_, out) = run_with(&p, false, Err(Attempt::NotRun("a".into())), Err(Attempt::Failed("b".into())));
        assert_eq!(out.expect_err("both"), "native failed: a; then stock failed: b");
        let (_, out) = run_with(&p, false, Err(Attempt::NotRun("missing `x`".into())), Err(Attempt::NotRun("missing `x`".into())));
        assert_eq!(out.expect_err("both"), "missing `x`", "one request both paths refuse says so once");
    }

    #[test]
    fn a_mutating_call_that_may_have_run_never_falls_back() {
        let p = plan(Requested::Auto, &Declared { mutating: true, ..BOTH }, None).expect("plan");
        let (ran, out) = run_with(&p, true, Err(Attempt::Failed("timed out mid-install".into())), Ok("s"));
        assert_eq!(ran, [Path::Native], "it might have installed: never twice");
        assert_eq!(out.expect_err("failed"), "timed out mid-install");
        let (ran, out) = run_with(&p, true, Err(Attempt::NotRun("adbd unreachable".into())), Ok("s"));
        assert_eq!(ran, [Path::Native, Path::Stock], "nothing ran: safe to try stock");
        assert_eq!(out.expect("ran").1.fallback_reason.as_deref(), Some("native failed: adbd unreachable"));
    }

    #[test]
    fn a_mutating_act_the_device_refused_before_acting_falls_back() {
        let p = plan(Requested::Auto, &Declared { mutating: true, ..BOTH }, None).expect("plan");
        let native = (|_: &mut Vec<Path>| Ok(()), |_: &mut Vec<Path>, ()| -> Result<String, String> { Err(refused("SecurityException")) });
        let stock = (|_: &mut Vec<Path>| Ok(()), |_: &mut Vec<Path>, ()| Ok("s".to_owned()));
        let (value, report) = run(&p, true, &mut Vec::new(), native, stock).expect("stock ran");
        assert_eq!(value, "s");
        assert_eq!(report, Report { used: Path::Stock, fallback_reason: Some("native failed: SecurityException".into()) });

        let only = plan(Requested::Native, &BOTH, None).expect("native");
        let native = (|_: &mut Vec<Path>| Ok(()), |_: &mut Vec<Path>, ()| -> Result<String, String> { Err(refused("denied")) });
        let stock = (|_: &mut Vec<Path>| Ok(()), |_: &mut Vec<Path>, ()| Ok("s".to_owned()));
        assert_eq!(run(&only, true, &mut Vec::new(), native, stock).expect_err("no fallback"), "denied", "the marker never shows");
    }

    #[test]
    fn the_report_stamps_objects_and_leaves_every_other_shape_alone() {
        let r = Report { used: Path::Native, fallback_reason: None };
        assert_eq!(r.stamp(json!({"width": 1})), json!({"width": 1, "backend_used": "native"}));
        assert_eq!(r.stamp(Value::Null), Value::Null, "a result's shape never changes");
        let fell = Report { used: Path::Stock, fallback_reason: Some("native failed: x".into()) };
        assert_eq!(fell.stamp(json!({})), json!({"backend_used": "stock", "fallback_reason": "native failed: x"}));
        assert_eq!(fell.stamp(json!([3])), json!([3]));
    }

    #[test]
    fn declared_paths_list_native_first() {
        assert_eq!(BOTH.paths(), [Path::Native, Path::Stock]);
        assert_eq!(Declared { native: Support::Missing, ..BOTH }.paths(), [Path::Stock]);
        assert_eq!(Declared { stock: Support::Since(30), ..BOTH }.paths(), [Path::Native, Path::Stock]);
    }

    #[test]
    fn parity_ignores_the_report_and_named_fields_and_names_each_difference() {
        let native = json!({"width": 10, "height": 20, "png": "aaa", "backend_used": "native", "list": [1, 2]});
        let stock = json!({"width": 10, "height": 20, "png": "bbb", "backend_used": "stock", "fallback_reason": "x", "list": [1, 2]});
        assert!(parity_diff(&native, &stock, &["png"]).is_empty());
        let stock = json!({"width": 11, "height": 20, "list": [1, 3], "extra": true});
        assert_eq!(
            parity_diff(&native, &stock, &["png"]),
            ["/extra: only stock has it", "/list/1: native 2, stock 3", "/width: native 10, stock 11"]
        );
        assert_eq!(parity_diff(&json!(1), &json!(2), &[]), ["/: native 1, stock 2"]);
    }

    #[test]
    fn pixel_difference_needs_one_size() {
        use crate::frame::Frame;
        let a = Frame { width: 1, height: 1, rgba: vec![0, 0, 0, 255] };
        let b = Frame { width: 1, height: 1, rgba: vec![4, 4, 4, 255] };
        assert_eq!(mean_pixel_difference(&a, &b), Some(3.0));
        assert_eq!(mean_pixel_difference(&a, &a), Some(0.0));
        assert_eq!(mean_pixel_difference(&a, &Frame { width: 2, height: 1, rgba: vec![0; 8] }), None);
    }
}
