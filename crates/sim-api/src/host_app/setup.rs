//! `host_app_setup` (#6466): can this computer run an app in `host_app`, what is missing, and, asked to, getting it.
//!
//! Nothing here downloads on its own. A system image and the renderer go through `tooling_install`, an iOS runtime through
//! `tooling_stage` and `tooling_apply`, and the pinned runtime and layoutlib through the same policy and space check
//! (`tooling::install_pinned`) to the installer `host_app {install: true}` uses. A license is only ever passed on, and a
//! compiler or an Xcode is named with how to get it: those are the person's to install.

use serde_json::{Value, json};
use sim_core::apple_runtime::Runtime as AppleRuntime;
use sim_core::host_app_ios as ios;
use sim_hostapp::native::Toolchain;

use super::{Build, Compiler, FindSandbox, Found, Host, PathBuf, Sandbox, app, opengl, ready};
use crate::params::{opt_bool, str_param};
use crate::tooling::install::Pinned;

pub(crate) const METHODS: &[&str] = &["host_app_setup"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The statuses after which an item is no longer missing.
const THERE: [&str; 3] = ["have", "installed", "made"];

/// What the call asked for, checked.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Request {
    ios: bool,
    /// iOS: a version or build of `host_app`'s list.
    runtime: Option<String>,
    /// Android: get the renderer too.
    renderer: bool,
    dry_run: bool,
    confirm: bool,
    license: bool,
}

impl Request {
    pub(crate) fn parse(p: &Value) -> Result<Request, String> {
        let ios = match str_param(p, "platform") {
            Some("ios") => true,
            Some("android") => false,
            Some(other) => return Err(format!("`platform` is android or ios, not {other}")),
            None => return Err("`host_app_setup` needs `platform`: android or ios, the kind of app to run".into()),
        };
        let runtime = str_param(p, "runtime").map(str::to_owned);
        if runtime.is_some() && !ios {
            return Err("`runtime` is for `platform: ios`: Android's is the one this simee is pinned to".into());
        }
        if ios && !p["renderer"].is_null() {
            return Err("`renderer` is for `platform: android`".into());
        }
        Ok(Request {
            ios,
            runtime,
            renderer: opt_bool(p, "renderer")?.unwrap_or(true),
            dry_run: opt_bool(p, "dry_run")?.unwrap_or(false),
            confirm: opt_bool(p, "confirm")?.unwrap_or(false),
            license: opt_bool(p, "accept_android_sdk_license")?.unwrap_or(false),
        })
    }
}

/// What a call's defaults decide: `schema.rs` checks the advertised ones against it.
#[cfg(test)]
pub(crate) fn options(p: &Value) -> Result<Request, String> {
    Request::parse(p)
}

/// A call through the method table.
type Call<'a> = &'a mut dyn FnMut(&str, &Value) -> Result<Value, String>;

/// Gets one pinned download: the item, whether this only asks, whether a person said yes, and the installer.
type GetPinned<'a> = &'a dyn Fn(&Pinned<'_>, bool, bool, &dyn Fn() -> Result<PathBuf, String>) -> Result<Value, String>;

/// Builds what is made on this host, once everything else is there. The answer is why there is no boot image.
type Make<'a> = &'a dyn Fn(&Host, &'static Build, PathBuf, Sandbox) -> Result<Option<String>, String>;

/// What an Android setup asks of this host, so tests give it fakes.
struct Android<'a> {
    host: &'a Host,
    compiler: Compiler<'a>,
    sandbox: FindSandbox<'a>,
    pinned: GetPinned<'a>,
    make: Make<'a>,
}

/// What an iOS setup asks of this host.
struct Ios<'a> {
    support: &'a dyn Fn() -> sim_hostapp::Result<()>,
    xcode: &'a dyn Fn() -> sim_hostapp::Result<Toolchain<'static>>,
    runtimes: &'a dyn Fn() -> sim_hostapp::Result<Vec<AppleRuntime>>,
    make: &'a dyn Fn(&Toolchain<'_>, &str) -> Result<(), String>,
}

pub(crate) fn call(s: &mut crate::methods::Session, p: &Value) -> Result<Value, String> {
    let req = Request::parse(p)?;
    let call: Call<'_> = &mut |method, params| crate::methods::dispatch(s, method, params);
    if req.ios {
        return ios_setup(
            &Ios {
                support: &sim_hostapp::support,
                xcode: &sim_hostapp::native::xcode,
                runtimes: &sim_hostapp::runtime::installed,
                make: &make_ios,
            },
            &req,
            call,
        );
    }
    let host = Host::real();
    let pinned: GetPinned<'_> = &|item, dry, confirm, install| crate::tooling::install_pinned(&host.sdk_root, item, dry, confirm, install);
    android_setup(&Android { host: &host, compiler: &compiler, sandbox: &Sandbox::of_host, pinned, make: &make }, &req, call)
}

/// The C compiler that will really run: macOS has a `/usr/bin/cc` before there are any tools behind it, and starting that one
/// opens a window asking to install them.
fn compiler() -> emu_hostart::Result<PathBuf> {
    let found = app::find_compiler()?;
    let shim = cfg!(target_os = "macos") && found.starts_with("/usr/bin");
    let tools = || std::process::Command::new("/usr/bin/xcode-select").arg("-p").output().is_ok_and(|o| o.status.success());
    if shim && !tools() {
        return Err(emu_hostart::Error::Setup("no developer tools are installed: xcode-select --install".into()));
    }
    Ok(found)
}

/// Everything a run builds before it has an app, and the boot image.
fn make(host: &Host, build: &'static Build, image: PathBuf, sandbox: Sandbox) -> Result<Option<String>, String> {
    let runtime = host.installed_runtime(build, false)?;
    let found = Found { build, runtime, image, apk: PathBuf::new(), libraries: Vec::new(), sandbox: Some(sandbox), network: false };
    #[cfg_attr(not(unix), allow(unused_mut, unused_variables))]
    let mut ready = ready(host, &compiler, found)?;
    #[cfg(unix)]
    return Ok(super::boot_image::now(&mut ready, host));
    #[cfg(not(unix))]
    Ok(None)
}

fn make_ios(xcode: &Toolchain<'_>, build: &str) -> Result<(), String> {
    let cache = sim_core::dirs::cache_subdir("host-app-ios");
    sim_hostapp::native::build(&cache, xcode, build, &crate::progress::call_canceled).map(drop).map_err(|e| e.to_string())
}

/// The SDK to install `id` into, whose progress begins with that id, as `tooling_install`'s does.
fn installer(host: &Host, id: &'static str) -> Result<emu_sdk::Sdk, String> {
    let mut sdk = host.install_into()?;
    sdk.hooks.progress = Some(std::sync::Arc::new(move |m: &str| crate::progress::call_progress(&format!("{id}: {m}"))));
    Ok(sdk)
}

fn item(id: &str, status: &str, fields: Value) -> Value {
    let mut v = json!({"id": id, "status": status});
    if let (Some(out), Some(extra)) = (v.as_object_mut(), fields.as_object()) {
        out.extend(extra.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    v
}

fn there(item: &Value) -> bool {
    item["status"].as_str().is_some_and(|s| THERE.contains(&s))
}

/// The one result of a `tooling_*` call about one item, under this method's name for it.
fn of_tooling(id: &str, r: Result<Value, String>) -> Value {
    match r {
        Ok(mut v) if v["results"][0].is_object() => {
            let mut one = v["results"][0].take();
            one["id"] = json!(id);
            // A dry run has the terms beside its line of text, a real one as `license`.
            let terms = Some(one["license_terms"].take()).filter(Value::is_object).unwrap_or_else(|| one["license"].take());
            if let Some(o) = one.as_object_mut() {
                o.remove("license_terms");
                o.remove("license");
            }
            if terms.is_object() {
                one["license"] = json!({"title": terms["name"], "url": terms["url"]});
            }
            one
        }
        Ok(_) => item(id, "failed", json!({"reason": "the tooling call had no result for it"})),
        Err(e) => item(id, "failed", json!({"reason": e})),
    }
}

fn unsupported(platform: &str, req: &Request, reason: &str) -> Value {
    json!({"platform": platform, "supported": false, "ready": false, "dry_run": req.dry_run, "reason": reason, "items": []})
}

/// What a person calls an item.
fn name(id: &str) -> &'static str {
    match id {
        "c-compiler" => "C compiler",
        "host-art" => "Android runtime for this computer",
        "layoutlib" => "Android's native libraries for this computer",
        "system-image" => "Android 36 system image",
        "simee-renderer" => "OpenGL renderer",
        "boot-image" => "Boot image",
        "native-library" => "simee's own library",
        "xcode" => "Xcode",
        _ => "iOS runtime",
    }
}

/// The host a download comes from.
fn source(item: &Value) -> Option<String> {
    let host = item["url"].as_str().and_then(|u| u.split_once("://")).and_then(|(_, rest)| rest.split('/').next());
    let known = match item["id"].as_str()? {
        "system-image" => Some("dl.google.com"),
        "ios-runtime" => Some("Apple"),
        _ => None,
    };
    host.filter(|h| !h.is_empty()).or(known).map(str::to_owned)
}

/// The answer: `ready` is that nothing required is missing.
fn answer(platform: &str, req: &Request, mut items: Vec<Value>) -> Value {
    for i in &mut items {
        i["name"] = json!(name(i["id"].as_str().unwrap_or_default()));
        if let Some(from) = source(i).filter(|_| !there(i)) {
            i["source"] = json!(from);
        }
    }
    let ready = items.iter().all(|i| there(i) || i["optional"] == true);
    let any = |status: &str, flag: &str| items.iter().any(|i| i["status"] == status || i[flag] == true);
    let (confirm, license) = (any("needs_confirmation", "needs_confirmation"), any("needs_license", "needs_license"));
    let mut v = json!({
        "platform": platform, "supported": true, "ready": ready, "dry_run": req.dry_run,
        "needs_confirmation": confirm, "needs_license": license, "items": items,
    });
    let next = match (ready, confirm, license) {
        (true, false, false) => return v,
        (_, _, true) => {
            "read the license at the URL its item names, then repeat the call with `accept_android_sdk_license: true` (and `confirm: true` where an item asks for it)"
        }
        (_, true, _) => "ask a person, then repeat the call with `confirm: true`",
        _ if req.dry_run => "repeat the call without `dry_run` to get what is missing; an item with an `action` is yours to do first",
        _ => "each item that isn't there says why, and with an `action` what to do; then repeat the call",
    };
    v["next"] = json!(next);
    v
}

fn android_setup(on: &Android<'_>, req: &Request, call: Call<'_>) -> Result<Value, String> {
    let host = on.host;
    let build = match host.support() {
        Ok(b) => b,
        Err(why) => return Ok(unsupported("android", req, why.trim_start_matches("unsupported: "))),
    };
    let sandbox = match (on.sandbox)() {
        Ok(s) => s,
        Err(e) => return Ok(unsupported("android", req, &e.to_string())),
    };
    let profile = build.profile;
    let compiler = match (on.compiler)() {
        Ok(path) => item("c-compiler", "have", json!({"path": path})),
        Err(e) => {
            let get = if cfg!(target_os = "macos") {
                "xcode-select --install"
            } else {
                "install gcc or clang, and the C library's headers, with your system's package manager"
            };
            item("c-compiler", "needs_action", json!({"reason": e.to_string(), "action": get}))
        }
    };
    let runtime = match host.installed_runtime(build, true)? {
        Some(dir) => item("host-art", "have", json!({"dir": dir, "revision": build.release})),
        None => {
            let pin = Pinned { id: "host-art", revision: build.release, bytes: host.runtime.size, url: host.runtime.url };
            (on.pinned)(&pin, req.dry_run, req.confirm, &|| {
                installer(host, "host-art")?.install_host_art(&host.runtime, build).map_err(|e| e.to_string())
            })?
        }
    };
    let layoutlib = match host.installed_layoutlib(profile) {
        Some(dir) => item("layoutlib", "have", json!({"dir": dir, "revision": profile.layoutlib})),
        None => {
            let pin = Pinned { id: "layoutlib", revision: profile.layoutlib, bytes: host.layoutlib.size, url: host.layoutlib.url };
            (on.pinned)(&pin, req.dry_run, req.confirm, &|| {
                installer(host, "layoutlib")?.install_layoutlib(&host.layoutlib, profile).map_err(|e| e.to_string())
            })?
        }
    };
    let mut tooling = |id: &str, mut params: Value| {
        params["platform"] = json!("android");
        params["dry_run"] = json!(req.dry_run);
        params["confirm"] = json!(req.confirm);
        params["accept_android_sdk_license"] = json!(req.license);
        of_tooling(id, call("tooling_install", &params))
    };
    let image = match host.image(profile, None, true) {
        Ok(path) => item("system-image", "have", json!({"path": path})),
        Err(_) => {
            tooling("system-image", json!({"items": ["system-image"], "api": profile.api, "tag": "default", "abi": profile.image_abi}))
        }
    };
    let mut items = vec![compiler, runtime, layoutlib, image];
    if req.renderer {
        let mut renderer = match opengl(&host.sdk_root) {
            Some(path) => item("simee-renderer", "have", json!({"path": path})),
            None => tooling("simee-renderer", json!({"items": ["simee-renderer"]})),
        };
        renderer["optional"] = json!(true);
        renderer["without"] = json!("an app that draws with OpenGL ES, and a player that shows video through it, shows nothing there");
        items.push(renderer);
    }
    let all = items.iter().all(|i| there(i) || i["optional"] == true);
    let about = json!({"optional": true, "without": "a start takes about twice as long"});
    let mut made = match (all, req.dry_run) {
        (_, true) => {
            item("boot-image", "would_make", json!({"reason": "made here unless one fits, in about 8 s, and again after a restart"}))
        }
        (false, _) => item("boot-image", "waits", json!({"reason": "it is made once the rest is there"})),
        (true, false) => match (on.make)(host, build, host.image(profile, None, false)?, sandbox) {
            Ok(None) => item("boot-image", "made", json!({})),
            Ok(Some(why)) => item("boot-image", "skipped", json!({"reason": why})),
            // What every run builds first failed: no app would start.
            Err(e) => {
                items.push(item("native-library", "failed", json!({"reason": e})));
                item("boot-image", "waits", json!({"reason": "it is made once the rest is there"}))
            }
        },
    };
    for (k, v) in about.as_object().into_iter().flatten() {
        made[k] = v.clone();
    }
    items.push(made);
    Ok(answer("android", req, items))
}

fn ios_setup(on: &Ios<'_>, req: &Request, call: Call<'_>) -> Result<Value, String> {
    if let Err(e) = (on.support)() {
        return Ok(unsupported("ios", req, e.to_string().trim_start_matches("not available: ")));
    }
    let wanted = req.runtime.as_deref().map(|w| w.trim().trim_start_matches("iOS").trim());
    let Some((version, build)) = ios::WALKED.iter().find(|(v, b)| wanted.is_none_or(|w| w == *v || w == *b)) else {
        return Err(format!("host_app was walked on iOS {} only: `runtime` is one of those", ios::walked()));
    };
    let xcode = match (on.xcode)() {
        Ok(x) => x,
        Err(e) => {
            let items = vec![
                item("xcode", "needs_action", json!({"reason": e.to_string(), "action": "simee tooling xcode install"})),
                item(
                    "ios-runtime",
                    "waits",
                    json!({"reason": "it is looked for and installed with Xcode", "version": version, "revision": build}),
                ),
            ];
            return Ok(answer("ios", req, items));
        }
    };
    let mut items = vec![item("xcode", "have", json!({"path": xcode.developer_dir}))];
    let installed = (on.runtimes)().map_err(|e| e.to_string())?;
    let mut found = ios::choose(&installed, wanted, false).ok().map(|r| (r.version.clone(), r.build.clone()));
    items.push(match &found {
        Some((v, b)) => item("ios-runtime", "have", json!({"version": v, "revision": b})),
        None => {
            let (id, size) = (format!("ios:{build}"), sim_apple_tooling::tooling_apply::RUNTIME_ESTIMATE);
            let mut got = if req.dry_run {
                item("ios-runtime", "would_install", json!({"archive_bytes_at_most": size}))
            } else {
                get_runtime(&id, req.confirm, call)
            };
            got["version"] = json!(version);
            got["revision"] = json!(build);
            if there(&got) {
                found = Some(((*version).into(), (*build).into()));
            }
            got
        }
    });
    items.push(match (&found, req.dry_run) {
        (_, true) => item(
            "native-library",
            "would_make",
            json!({"optional": true, "reason": "built here with Xcode unless it is there; the first run builds it too"}),
        ),
        (None, _) => item("native-library", "waits", json!({"reason": "it is built for the iOS runtime"})),
        (Some((_, build)), _) => match (on.make)(&xcode, build) {
            Ok(()) => item("native-library", "made", json!({})),
            Err(e) => item("native-library", "failed", json!({"reason": e})),
        },
    });
    Ok(answer("ios", req, items))
}

/// Stages and adds the iOS runtime `id`.
fn get_runtime(id: &str, confirm: bool, call: Call<'_>) -> Value {
    let params = json!({"platform": "ios", "items": [id], "confirm": confirm});
    let staged = of_tooling("ios-runtime", call("tooling_stage", &params));
    if staged["status"] != "staged" {
        return staged;
    }
    let mut added = of_tooling("ios-runtime", call("tooling_apply", &params));
    if added["status"] == "applied" {
        added["status"] = json!("installed");
    }
    added
}

#[cfg(all(test, unix))]
#[path = "setup_tests.rs"]
mod tests;
