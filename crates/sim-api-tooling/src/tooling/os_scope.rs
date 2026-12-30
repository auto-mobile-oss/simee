//! The simulator OSes an Apple tooling call is about (#6185): `os` on `tooling_stage`,
//! `tooling_inventory`, `tooling_check`, `tooling_setup_plan` and `tooling_setup`, or the host's own
//! [`ENV`], which a call's `os` replaces. Every Xcode pairs an SDK for each of the four OSes, so a
//! host that serves only iPhones is otherwise told (and by a default stage, sent to download) every
//! tvOS, watchOS and visionOS runtime too.
//!
//! The setting is an environment variable, not a `.simee/tooling.toml` key: that file is a project's
//! pins, found from the working directory, and `tooling_stage` and `tooling_inventory` never read it
//! (they may run in a server started elsewhere). `tooling_stage`'s other host setting is
//! `SIMEE_RUNTIME_CACHE`, and a client uses only a server with the same `SIMEE_*` variables.
//!
//! A scope takes pairings out of an answer and refuses a name outside it; it never adds a runtime
//! to stage or set up. What is installed stays listed. With no scope nothing here changes an answer.

use serde_json::{Value, json};
use sim_apple_tooling::apple_setup::runtime_name;
use sim_apple_tooling::apple_tooling::stage::{OSES, parse_os};
use sim_apple_tooling::apple_tooling::{self as at, Available, Known, Xcode};
use sim_apple_tooling::runtime_catalog::{Arch, Catalog};
use sim_core::apple_runtime::{Runtime, os_of_platform};
use sim_core::platform::AppleOs;

use super::apple_change::{self, AppleChangeView, StageOptions};
use crate::params::str_param;

/// The host's setting: a comma-separated list (`ios` or `ios,tvos`). Empty is unset.
pub const ENV: &str = "SIMEE_APPLE_OSES";

/// The OSes a call is limited to, and what limited it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    /// In the order `ios`, `tvos`, `watchos`, `visionos`, each once; never empty.
    oses: Vec<AppleOs>,
    /// `os` or [`ENV`].
    by: &'static str,
}

/// This host's [`ENV`], when it is set.
pub fn host() -> Option<String> {
    std::env::var_os(ENV).map(|v| v.to_string_lossy().into_owned())
}

/// The call's own `os`.
fn asked(p: &Value) -> Result<Option<Scope>, String> {
    let list = match p.get("os") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(a)) => a,
        Some(_) => return Err(format!("`os` is a list of {}", names(OSES))),
    };
    let words =
        list.iter().map(|v| v.as_str().ok_or_else(|| format!("`os` is a list of {}", names(OSES)))).collect::<Result<Vec<_>, _>>()?;
    if words.is_empty() {
        return Err(format!("`os` names no OS: give one or more of {}, or leave it out", names(OSES)));
    }
    Scope::of(&words, "os").map(Some)
}

/// The scope of a call that is only Apple's: its `os`, else the host's setting `env`.
pub fn scope(p: &Value, env: Option<&str>) -> Result<Option<Scope>, String> {
    if let Some(s) = asked(p)? {
        return Ok(Some(s));
    }
    let words: Vec<&str> = env.unwrap_or_default().split(',').map(str::trim).filter(|w| !w.is_empty()).collect();
    if words.is_empty() { Ok(None) } else { Scope::of(&words, ENV).map(Some) }
}

/// The scope of a call that may have an Apple half beside Android's (`apple`: whether it has one).
/// The outer `Err` refuses the call. The inner one is a host setting that can't be read, which
/// spoils Apple's half only.
pub fn half(p: &Value, platform: Option<&str>, apple: bool, env: Option<&str>) -> Result<Result<Option<Scope>, String>, String> {
    if !apple {
        return match asked(p)? {
            Some(_) => {
                Err("`os` is about Apple's pairings, and this call reads none: give `platform: ios` (on macOS), without an Android `kind`"
                    .into())
            }
            None => Ok(Ok(None)),
        };
    }
    let found = scope(p, env);
    if platform == Some("ios") || p.get("os").is_some_and(|v| !v.is_null()) { found.map(Ok) } else { Ok(found) }
}

/// Refuses `os` on a call that changes or reads Android's tools. `tooling_stage` is Android's
/// without a `platform`.
pub fn refuse_on_android(method: &str, p: &Value) -> Result<(), String> {
    if p.get("os").is_none_or(Value::is_null) {
        return Ok(());
    }
    match str_param(p, "platform") {
        Some("android") => Err("`os` names Apple's simulator OSes: it doesn't go with `platform: android`".into()),
        None if method == "tooling_stage" => Err(
            "`os` names Apple's simulator OSes, and `tooling_stage` stages Android's packages without a `platform`: add `platform: ios`"
                .into(),
        ),
        _ => Ok(()),
    }
}

/// Whether a `tooling_stage` of `os` on this host has to name it in `os`, because the host's setting
/// `env` would refuse it (or can't be read, which refuses every call without one).
pub fn has_to_be_named(os: AppleOs, env: Option<&str>) -> bool {
    match scope(&Value::Null, env) {
        Ok(s) => s.is_some_and(|s| !s.has(os)),
        Err(_) => true,
    }
}

/// The list `v` has at `key`; one it lacks isn't added.
fn list<'a>(v: &'a mut Value, key: &str) -> Option<&'a mut Vec<Value>> {
    v.get_mut(key).and_then(Value::as_array_mut)
}

/// `ios, tvos`.
fn names(oses: &[AppleOs]) -> String {
    oses.iter().map(|o| o.as_str()).collect::<Vec<_>>().join(", ")
}

impl Scope {
    fn of(words: &[&str], by: &'static str) -> Result<Scope, String> {
        let mut named = Vec::new();
        for w in words {
            named.push(parse_os(w).ok_or_else(|| format!("`{by}` takes {}, not '{w}'", names(OSES)))?);
        }
        Ok(Scope { oses: OSES.iter().copied().filter(|o| named.contains(o)).collect(), by })
    }

    fn has(&self, os: AppleOs) -> bool {
        self.oses.contains(&os)
    }

    /// Whether the row `platform` (`ios`, or null when it isn't known) stays: one whose OS isn't
    /// known can't be called another OS's.
    fn keeps(&self, platform: &Value) -> bool {
        platform.as_str().and_then(parse_os).is_none_or(|os| self.has(os))
    }

    /// Why `what` (`` `items` names tvos:24K122 ``) is refused, naming both sides.
    fn outside(&self, what: &str) -> String {
        let (by, oses) = (self.by, names(&self.oses));
        let how = if by == ENV { "this host's setting: a call's `os` wins over it" } else { "add the OS to `os`, or leave it out" };
        format!("{what}, outside `{by}` ({oses}). Nothing was done; {how}")
    }

    /// Says in `out` what it was scoped to and by what.
    fn mark(&self, out: &mut Value) {
        out["scoped_to"] = json!(self.oses.iter().map(|o| o.as_str()).collect::<Vec<_>>());
        out["scoped_by"] = json!(self.by);
    }

    /// An Apple inventory without the other OSes' pairings: `mismatches`, and each Xcode's `sdks`.
    /// The runtimes and devices on disk stay, whatever their OS.
    pub fn inventory(&self, out: &mut Value) {
        if let Some(rows) = list(out, "mismatches") {
            rows.retain(|m| self.keeps(&m["platform"]));
        }
        for item in list(out, "items").into_iter().flatten().filter(|i| i["kind"] == "xcode") {
            if let Some(sdks) = list(item, "sdks") {
                sdks.retain(|s| sdk_os(s["sdk"].as_str().unwrap_or_default()).is_none_or(|os| self.has(os)));
            }
        }
        self.mark(out);
    }

    /// An Apple check without the other OSes' pairings and runtimes, counted again.
    pub fn check(&self, out: &mut Value) {
        if let Some(rows) = list(out, "matches") {
            rows.retain(|m| self.keeps(&m["platform"]));
            out["mismatches"] = json!(rows.iter().filter(|m| m["status"] == "missing").count());
        }
        if let Some(items) = list(out, "items") {
            items.retain(|i| i["kind"] != "sim_runtime" || self.keeps(&i["platform"]));
            out["updates"] = json!(items.iter().filter(|i| i["status"] == "update").count());
        }
        self.mark(out);
    }

    /// Refuses a setup whose `runtimes` (iOS when the call named none) are outside the scope.
    pub fn allows_runtimes(&self, runtimes: &[AppleOs], named: bool) -> Result<(), String> {
        let out: Vec<AppleOs> = runtimes.iter().copied().filter(|os| !self.has(*os)).collect();
        if out.is_empty() {
            return Ok(());
        }
        let labels = out.iter().map(|o| o.label()).collect::<Vec<_>>().join(", ");
        let what = if named { format!("`runtimes` names {labels}") } else { format!("`runtimes` is {labels} when it isn't given") };
        let mut why = self.outside(&what);
        if self.by == ENV {
            // `simee create --install` gets here too, and takes no `os` of its own.
            let flags: String = runtimes.iter().map(|os| format!(" --runtime {}", runtime_name(*os))).collect();
            let oses: Vec<&str> = runtimes.iter().map(|os| os.as_str()).collect();
            why.push_str(&format!(" (`simee tooling setup{flags} --os {}`)", oses.join(",")));
        }
        Err(why)
    }

    /// A setup answer whose `detected` Xcodes list only the scope's runtimes as ready.
    pub fn setup(&self, out: &mut Value) {
        let xcodes = out.get_mut("detected").and_then(|d| list(d, "xcodes"));
        for x in xcodes.into_iter().flatten() {
            if let Some(ready) = list(x, "runtimes_ready") {
                ready.retain(|r| self.keeps(r));
            }
        }
        self.mark(out);
    }
}

/// The OS of an SDK by its canonical name (`iphoneos27.2`).
fn sdk_os(sdk: &str) -> Option<AppleOs> {
    let name = sdk.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    os_of_platform(&format!("com.apple.platform.{name}"))
}

/// Applies `scope` to the Apple half of `out`, an inventory or a check for both platforms or for iOS.
pub fn narrow(out: &mut Value, scope: Result<Option<Scope>, String>, how: fn(&Scope, &mut Value)) {
    let half = if out["platform"] == "ios" { Some(out) } else { out.get_mut("apple") };
    let Some(half) = half.filter(|h| h.is_object() && h.get("error").is_none()) else { return };
    match scope {
        Ok(None) => {}
        Ok(Some(s)) => how(&s, half),
        Err(e) => *half = json!({"error": e}),
    }
}

/// `apple_tooling::check` within `scope`. `catalog` (Apple's, from the network) is read only when a pairing the
/// scope keeps has a download as its fix: whether that build exists there.
pub fn check(
    (xcodes, runtimes): (&[Xcode], &[Runtime]),
    available: &Available,
    known: &Known,
    scope: Option<&Scope>,
    catalog: &dyn Fn() -> Result<Catalog, String>,
) -> Value {
    let judge = |known: &Known| {
        let mut out = at::check(xcodes, runtimes, available, known);
        if let Some(s) = scope {
            s.check(&mut out);
        }
        out
    };
    let mut out = judge(known);
    if at::wants_download(&out) {
        match catalog() {
            Ok(c) => out = judge(&Known { catalog: Some((&c, Arch::host())), ..*known }),
            Err(e) => out["published_unknown"] = json!(format!("whether Apple publishes the builds to download isn't known: {e}")),
        }
    }
    out
}

/// `apple_change::stage` within `scope`: an `items` entry outside it is refused before anything is
/// read, and with no `items` only its pairings are staged.
pub fn stage(v: AppleChangeView, o: &StageOptions, scope: Option<&Scope>) -> Result<Value, String> {
    let Some(s) = scope else { return apple_change::stage(&v, o) };
    let builds = o.items.iter().flatten().map(|i| (i.os, i.id()));
    let releases = o.releases.iter().map(|(os, version)| (*os, format!("{}:{version}", os.as_str())));
    let outside: Vec<String> = builds.chain(releases).filter(|(os, _)| !s.has(*os)).map(|(_, id)| id).collect();
    if !outside.is_empty() {
        return Err(s.outside(&format!("`items` names {}", outside.join(", "))));
    }
    let whole = v.inventory;
    let inventory = Box::new(move |sized| {
        whole(sized).map(|mut inv| {
            s.inventory(&mut inv);
            inv
        })
    });
    let mut out = apple_change::stage(&AppleChangeView { inventory, ..v }, o)?;
    if out.get("note_nothing").is_some() {
        out["note_nothing"] = json!(format!(
            "no {} SDK pairing is missing a runtime that has to be downloaded, and `{}` left the other OSes out; name builds in `items` to stage others",
            s.oses.iter().map(|o| o.label()).collect::<Vec<_>>().join(", "),
            s.by
        ));
    }
    s.mark(&mut out);
    Ok(out)
}

#[cfg(test)]
#[path = "os_scope_tests.rs"]
mod tests;
