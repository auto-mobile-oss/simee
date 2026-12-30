//! `tooling_stage` and `tooling_apply` with `platform: ios` (#867): simulator runtimes, in the
//! same steps and through the same checks as the Android packages (`change.rs`).
//!
//! - **Stage** downloads a runtime build's disk image into `<state dir>/apple-staged/<os>-<build>/`
//!   with `xcodebuild -downloadPlatform <OS> -buildVersion <build> -exportPath <dir>` (retried once
//!   with `-architectureVariant arm64` on Apple silicon), after the policy's `download` class says
//!   yes and the volume has room for the image. simee installs nothing, but some Xcodes'
//!   `-downloadPlatform` does, and may then fail (#6021): after a failure, or a download that left no
//!   image, the installed runtimes are read again, and a build that is there now is `installed`,
//!   recorded in `<state dir>/tooling/history.jsonl`, with xcodebuild's error as `warning`. `items` names builds
//!   (`tvos:24K122`); by default every SDK pairing the inventory calls `missing` whose fix is a
//!   download is staged.
//! - **Apply** adds a stage with `simctl runtime add <dmg> --move`, after the `apply` class says
//!   yes and no booted device uses a runtime the add could replace (same OS and version; with the
//!   version unknown, any of that OS). `when: "idle"` waits for them as Android's apply does.
//!   Then it builds the new runtime's dyld shared cache
//!   (`simctl runtime dyld_shared_cache update <runtime id>`), so its first boot doesn't; `prewarm:
//!   false` skips that. An SDK made with the new build that an earlier `match set` still pairs with
//!   another runtime is reported with the `simctl runtime match set` that fixes it, not run: the
//!   pairing is CoreSimulator's setting for every tool (Xcode included), not simee's to change.
//!
//! - **Sources** (#3663): `source` (`auto`, `catalog`, `cache`, `xcodebuild`) says where a stage's
//!   image comes from. `auto` reads the shared cache (`cache`, or `SIMEE_RUNTIME_CACHE`: a directory,
//!   a read-only https mirror or a bucket, `s3://bucket/prefix`) first, then Apple's public catalog (once the Xcode license is
//!   accepted on the host), then `xcodebuild`; the others use that one only. Every image is checked
//!   for its size and SHA-256 before it is staged, a download stops at its stated size, and what a stage
//!   fetched is stored in a cache directory, and in a bucket with `cache_write: true` (`apple_native.rs`, #6104). `items` also takes a
//!   release (`ios:18.6`), which the catalog resolves to a build. `installed` stages nothing: it stores the image of a
//!   runtime this Mac has in the cache, as a stage does whose `xcodebuild` installed the runtime itself (`apple_installed.rs`, #6183).
//!
//! Each build has a lock, `<state dir>/apple-staged/.locks/<os>-<build>.lock`, held while it is
//! staged or applied (as `emu-sdk`'s `stage.rs` holds a package's): a second call for the same
//! build waits for the first (and can be canceled while it waits), then finds its stage, so it
//! never removes a download in progress.
//!
//! There is no rollback copy: an add never removes the runtimes already installed, and a runtime
//! that is no longer wanted goes through `tooling_cleanup {platform: ios}`. Xcode isn't staged or
//! applied here: its download needs an Apple Account, which simee never handles (`tooling_setup_plan`
//! gets one through the user's browser). The commands run behind [`AppleChangeView::run`],
//! so tests give a fake.

use std::path::{Path, PathBuf};
use std::time::Duration;

use emu_sdk::stage::{Action as HistoryAction, HistoryEntry, append_history, unix_secs};
use serde_json::{Value, json};
use sim_apple_tooling::apple_tooling::stage::{self as rt, Item, Wanted};
use sim_apple_tooling::runtime_catalog as rc;
use sim_apple_tooling::runtime_fetch::{self as rf, Cache, Source};
use sim_apple_tooling::tooling_apply::{self, Gate};
use sim_core::platform::AppleOs;
use sim_core::support::Version;
use sim_core::tooling_policy::{Action, Class, Mode};

use super::apple_installed as from_installed;
use super::apple_native::{self as native, Catalogs, Miss, Native, Staged};
use super::change::{Rules, Switch, Timing, ask_fields, clear_with, items_param, result, timing};
use super::setup::Exec;
use crate::params::{opt_bool, str_param};
use crate::progress::{call_canceled, call_progress, call_step};

/// What a runtime's dyld shared cache takes once built (measured at about 3 GB).
const DYLD_CACHE_BYTES: u64 = 3_000_000_000;

/// Where `simctl runtime add` puts runtimes: the volume whose free space an apply checks.
pub const RUNTIME_STORE: &str = "/Library/Developer/CoreSimulator";

/// Whether a `tooling_stage` or `tooling_apply` call is for Apple's runtimes.
pub fn is_ios(p: &Value) -> bool {
    str_param(p, "platform") == Some("ios")
}

/// What an Apple stage or apply reads and runs on this host.
pub struct AppleChangeView<'a> {
    pub state: &'a Path,
    /// `tooling_inventory {platform: ios, kind: sim_runtime}`; `true`: with the runtimes' sizes.
    /// Asked again right before each add.
    pub inventory: Box<dyn Fn(bool) -> Result<Value, String> + 'a>,
    /// Runs one `xcodebuild` or `simctl` command line (through `xcrun`, with simee's Xcode) until
    /// it ends or the call is canceled. The first argument names the step for progress.
    pub run: &'a dyn Fn(&str, &[String]) -> Exec,
    pub free: &'a dyn Fn(&Path) -> Option<u64>,
    /// Where runtimes are added ([`RUNTIME_STORE`]).
    pub store: &'a Path,
    pub minute: Option<u32>,
    pub poll: Duration,
    /// Apple silicon: a failed download is retried with `-architectureVariant arm64`.
    pub arm64: bool,
    /// What the catalog and cache sources read (#3663).
    pub native: Native<'a>,
}

fn items(p: &Value) -> Result<Option<Vec<Item>>, String> {
    items_param(p)?.map(|list| list.iter().map(|i| rt::parse_item(i)).collect()).transpose()
}

/// `ios:18.6`: an OS and a release the catalog resolves to a build.
fn release_of(text: &str) -> Option<(AppleOs, Version)> {
    let (os, release) = text.trim().split_once(':')?;
    let version = Version::parse(release)?;
    let item = rt::parse_item(&format!("{os}:24A1")).ok()?;
    Some((item.os, version))
}

/// `tooling_stage {platform: ios}`'s parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageOptions {
    /// The runtime builds to stage; `None`: every missing pairing the inventory can download.
    pub items: Option<Vec<Item>>,
    /// Releases named in `items` (`ios:18.6`), resolved to builds through the catalog.
    pub releases: Vec<(AppleOs, Version)>,
    pub confirm: bool,
    pub source: Source,
    /// `cache`: a directory, an https mirror or `s3://bucket/prefix`; `None`: `SIMEE_RUNTIME_CACHE`, else none.
    pub cache: Option<String>,
    /// `cache_write`: whether what this call fetched is stored in the cache. `None`: in a directory, not in a bucket.
    pub cache_write: Option<bool>,
}

pub fn stage_options(p: &Value) -> Result<StageOptions, String> {
    if str_param(p, "channel").is_some() {
        return Err("`channel` is the Android SDK's; an iOS runtime is named by its build in `items` (`tvos:24K122`)".into());
    }
    if let Some(k) = p.as_object().and_then(|o| o.keys().find(|k| k.contains("endpoint"))) {
        return Err(format!("unknown parameter `{k}`: a compatible store's endpoint is this host's setting, {}", rf::s3::ENDPOINT_ENV));
    }
    if let Some(k) = p.as_object().and_then(|o| o.keys().find(|k| k.contains("credentials"))) {
        let setting = rf::aws_credentials::CREDENTIALS_ENV;
        return Err(format!("unknown parameter `{k}`: where a bucket's credentials come from is this host's setting, {setting}"));
    }
    let source = str_param(p, "source").map(Source::parse).transpose()?.unwrap_or(Source::Auto);
    let cache = str_param(p, "cache").map(str::to_owned);
    if let Some(c) = &cache {
        Cache::parse(c)?;
    }
    let mut releases = Vec::new();
    let mut builds = Vec::new();
    for text in items_param(p)?.into_iter().flatten() {
        match release_of(&text) {
            Some(r) => releases.push(r),
            None => builds.push(rt::parse_item(&text)?),
        }
    }
    if !releases.is_empty() && !source.uses_catalog() {
        return Err(
            "a release such as `ios:18.6` is resolved through Apple's catalog: name a build, or use `source: auto` or `catalog`".into()
        );
    }
    let named = items_param(p)?.is_some();
    let cache_write = opt_bool(p, "cache_write")?;
    if source == Source::Installed && builds.is_empty() {
        return Err("`source: installed` stores the runtimes named in `items` (`ios:23E244`) in the cache: name one".into());
    }
    if source == Source::Installed && cache_write == Some(false) {
        return Err("`source: installed` only stores in the cache, which `cache_write: false` forbids".into());
    }
    Ok(StageOptions {
        items: named.then_some(builds),
        releases,
        confirm: opt_bool(p, "confirm")?.unwrap_or(false),
        source,
        cache,
        cache_write,
    })
}

/// Whether the `tooling_stage` call `p` may store a runtime in a cache, a copy or an upload of several GB that a cancel
/// must end and undo (#6104, #6183). `default`: the cache of a call that names none.
pub fn may_store(p: &Value, default: Option<&str>) -> bool {
    match (p["cache_write"].as_bool(), str_param(p, "source")) {
        (Some(true), _) | (_, Some("installed")) => true,
        (Some(false), _) | (_, Some("cache")) => false,
        // A directory is filled without being asked to, a bucket or a mirror isn't.
        _ => is_ios(p) && str_param(p, "cache").or(default).is_some_and(|c| !c.trim().is_empty() && !c.contains("://")),
    }
}

/// `tooling_apply {platform: ios}`'s parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyOptions {
    /// The stages to add; `None`: every one.
    pub items: Option<Vec<Item>>,
    pub timing: Timing,
    pub confirm: bool,
    /// Build the new runtime's dyld shared cache after the add (default yes).
    pub prewarm: bool,
}

pub fn apply_options(p: &Value) -> Result<ApplyOptions, String> {
    Ok(ApplyOptions {
        items: items(p)?,
        timing: timing(p)?,
        confirm: opt_bool(p, "confirm")?.unwrap_or(false),
        prewarm: opt_bool(p, "prewarm")?.unwrap_or(true),
    })
}

/// A stage on disk: its directory and manifest.
#[derive(Clone, Debug)]
struct Stage {
    dir: PathBuf,
    item: Item,
    version: Option<String>,
    dmg: PathBuf,
    bytes: u64,
    /// The image's SHA-256, when the stage's manifest has it.
    sha256: Option<String>,
    /// The cache whose own image for this build failed its check when this one was staged.
    cache_refused: Option<String>,
}

fn stages_dir(state: &Path) -> PathBuf {
    state.join(rt::DIR)
}

/// The directory of the builds' lock files, inside [`stages_dir`]; its name has no `-`, so it is
/// never read as a stage.
const LOCKS: &str = ".locks";

/// The lock file of `item`.
fn lock_path(state: &Path, item: &Item) -> PathBuf {
    stages_dir(state).join(LOCKS).join(format!("{}.lock", item.dir_name()))
}

/// Held while one build is staged or applied; released on drop.
struct ItemLock {
    file: std::fs::File,
}

impl Drop for ItemLock {
    /// Unlocks before the file closes: a child forked meanwhile (xcodebuild, simctl) shares the
    /// open file until it execs, and closing alone would leave the lock held by it.
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Takes `item`'s lock, waiting while another stage or apply of it (in this process or another)
/// holds it. The result to report instead when the call is canceled while it waits, or the lock
/// file can't be opened.
fn lock_item(v: &AppleChangeView, item: &Item) -> Result<ItemLock, Value> {
    let id = item.id();
    let path = lock_path(v.state, item);
    let fail = |e: std::io::Error| result(&id, "failed", json!({"reason": format!("{}: {e}", path.display()), "revision": item.build}));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(fail)?;
    let mut told = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(ItemLock { file }),
            Err(std::fs::TryLockError::Error(e)) => return Err(fail(e)),
            Err(std::fs::TryLockError::WouldBlock) => {}
        }
        if call_canceled() {
            return Err(result(
                &id,
                "canceled",
                json!({"reason": "canceled while waiting for another stage or apply of this build; its work was left alone", "revision": item.build}),
            ));
        }
        if !told {
            call_progress(&format!("{id}: waiting for another stage or apply of this build to finish"));
            told = true;
        }
        std::thread::sleep(v.poll.min(Duration::from_millis(250)));
    }
}

/// A stage that is already there, as `stage` reports it.
fn reused(s: &Stage) -> Value {
    let id = s.item.id();
    result(
        &id,
        "staged",
        json!({"revision": s.item.build, "dir": s.dir, "dmg": s.dmg, "bytes": s.bytes, "reused": true,
               "next": format!("`tooling_apply` with platform ios and items [\"{id}\"] adds it")}),
    )
}

/// [`reused`], with its image stored in the cache when the call asks for that: a store that failed is tried again so.
fn reused_and_stored(v: &AppleChangeView, s: &Stage, ctx: &StageCtx) -> Value {
    let mut out = reused(s);
    if let Some(cache) = ctx.asked_to_fill() {
        call_step("storing", 0, s.bytes, format!("{}: checking the staged image", s.item.id()));
        let name = s.dmg.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let refused = s.cache_refused.as_ref().is_some_and(|at| *at == cache.describe());
        out["cache_fill"] = match rf::verify(&s.dmg, s.bytes, s.sha256.as_deref(), &call_canceled) {
            Ok(sha256) => native::fill_cache(v, cache, &s.item, &s.dmg, &rf::Entry { name, bytes: s.bytes, sha256 }, refused),
            Err(e) => json!({"stored": false, "reason": e}),
        };
        if refused && now_stored(&out["cache_fill"]) {
            forget_refusal(&s.dir);
        }
    }
    out
}

/// Whether this call wrote the cache's entry, so it is no longer the one that was refused.
fn now_stored(fill: &Value) -> bool {
    fill["stored"] == true && fill["was_there"] == false
}

/// Takes the refused entry out of the manifest of the stage in `dir`. When that fails, a later call says once more to look at the entry.
fn forget_refusal(dir: &Path) {
    let at = dir.join(rt::MANIFEST);
    let read = std::fs::read_to_string(&at).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
    if let Some(mut m) = read {
        m["cache_refused"] = Value::Null;
        let _ = sim_core::perf::replace_file(&at, m.to_string().as_bytes());
    }
}

/// The stage of `item`, when its download finished and its image is still there.
fn read_stage(state: &Path, item: &Item) -> Option<Stage> {
    let dir = stages_dir(state).join(item.dir_name());
    let m: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(rt::MANIFEST)).ok()?).ok()?;
    let name = m["dmg"].as_str().filter(|n| !n.contains('/') && !n.starts_with('.'))?;
    let dmg = dir.join(name);
    let bytes = std::fs::metadata(&dmg).ok().filter(std::fs::Metadata::is_file)?.len();
    let text = |key: &str| m[key].as_str().map(str::to_owned);
    Some(Stage {
        dir,
        item: item.clone(),
        version: text("version"),
        dmg,
        bytes,
        sha256: text("sha256"),
        cache_refused: text("cache_refused"),
    })
}

/// Every stage directory's item, by name.
fn staged_items(state: &Path) -> Vec<Item> {
    let mut out: Vec<Item> = std::fs::read_dir(stages_dir(state))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let (os, build) = name.split_once('-')?;
            rt::parse_item(&format!("{os}:{build}")).ok()
        })
        .collect();
    out.sort_by_key(Item::id);
    out
}

/// The call's result: the per-item results and what they add up to.
fn report(method: &str, results: Vec<Value>, rules: &Rules, extra: Value) -> Value {
    let count = |s: &str| results.iter().filter(|r| r["status"] == s).count();
    let mut out = json!({
        "platform": "ios",
        "method": method,
        "done": count("staged") + count("applied") + count("installed") + count("stored"),
        "needs_confirmation": count("needs_confirmation") > 0,
        "results": results,
        "note_xcode": "Xcode itself isn't staged or applied here: it needs an Apple ID, which simee never handles (`tooling_setup_plan` with `xcode` gets one through your browser)",
    });
    if count("needs_confirmation") > 0 {
        out["note"] =
            json!("nothing was changed for the items that need confirmation: ask a person, then repeat the call with `confirm: true`");
    }
    if let Some(p) = &rules.problem {
        out["policy_note"] = json!(p);
    }
    if let (Some(o), Some(e)) = (out.as_object_mut(), extra.as_object()) {
        o.extend(e.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    out
}

fn failed(e: &Exec) -> String {
    match e {
        Exec::Failed { status, tail } => {
            let tail = tail.trim();
            if tail.is_empty() { status.clone() } else { format!("{status}: {tail}") }
        }
        Exec::Cancelled => "canceled".into(),
        Exec::Done => String::new(),
    }
}

/// What one `tooling_stage` call shares across its items.
struct StageCtx {
    source: Source,
    cache: Option<Cache>,
    /// [`StageOptions::cache_write`].
    cache_write: Option<bool>,
    catalogs: Catalogs,
    /// No `items` were named: xcodebuild is asked only for builds Apple's catalog lists (#6022).
    listed_only: bool,
}

impl StageCtx {
    /// The cache that what this call fetches is stored in.
    fn fills(&self) -> Option<&Cache> {
        let writes = match self.cache.as_ref()? {
            Cache::Dir(_) => self.cache_write != Some(false),
            Cache::S3 { .. } => self.cache_write == Some(true),
            Cache::Url { .. } => false,
        };
        self.cache.as_ref().filter(|_| writes)
    }

    /// The same, when the call asked for it in so many words.
    fn asked_to_fill(&self) -> Option<&Cache> {
        self.fills().filter(|_| self.cache_write == Some(true))
    }
}

/// `tooling_stage {platform: ios}`: gets each runtime build's disk image from the cache, Apple's
/// catalog or `xcodebuild` (`source`).
pub fn stage(v: &AppleChangeView, o: &StageOptions) -> Result<Value, String> {
    let rules = Rules::read(v.state);
    let inv = (v.inventory)(true)?;
    let cache = o.cache.clone().or_else(|| v.native.cache_default.clone()).filter(|c| !c.trim().is_empty());
    let ctx = StageCtx {
        source: o.source,
        cache: cache.as_deref().map(|c| Cache::parse_with(c, v.native.var)).transpose()?,
        cache_write: o.cache_write,
        catalogs: Catalogs::default(),
        listed_only: o.items.is_none(),
    };
    // Said before anything is downloaded.
    if o.cache_write == Some(true) && ctx.fills().is_none() {
        return Err(match &ctx.cache {
            Some(c) => format!("`cache_write` needs a cache simee can write to: {} is a read-only mirror", c.describe()),
            None => "`cache_write` needs a cache: pass `cache` (a directory or s3://bucket/prefix) or set SIMEE_RUNTIME_CACHE".into(),
        });
    }
    if o.source == Source::Installed && ctx.fills().is_none() {
        return Err(from_installed::needs_cache(ctx.cache.as_ref()));
    }
    let mut todo: Vec<Wanted> = match &o.items {
        Some(items) => items.iter().map(|item| Wanted { item: item.clone(), version: None, reason: None }).collect(),
        None => rt::wanted(&inv),
    };
    let mut results = Vec::new();
    for (os, version) in &o.releases {
        // `never` and `ask` answer before the catalog is asked about a release. `auto` can't: its
        // lock check needs the build, so `stage_one` decides once the catalog names it.
        let rel_id = format!("{}:{version}", os.as_str());
        let action = Action { class: Class::Download, id: &rel_id, revision: None, in_use: None, unreferenced: false };
        let before_catalog = match tooling_apply::gate(rules.decide(v.minute, &action), o.confirm) {
            Gate::NeedsPerson(_) if rules.policy.mode(Class::Download) == Mode::Auto => Gate::Go { by_policy: true },
            gate => gate,
        };
        match before_catalog {
            Gate::Refused(why) => {
                results.push(result(&rel_id, "refused", json!({"reason": why})));
                continue;
            }
            Gate::NeedsPerson(why) => {
                let mut fields = ask_fields(why, json!({}));
                fields["would"] = json!(format!("look up {rel_id} in Apple's runtime catalog and download its runtime (several GB)"));
                results.push(result(&rel_id, "needs_confirmation", fields));
                continue;
            }
            Gate::Go { .. } => {}
        }
        match native::resolve_release(v, &ctx.catalogs, *os, *version) {
            Ok(item) if !todo.iter().any(|w| w.item == item) => {
                todo.push(Wanted { item, version: Some(version.to_string()), reason: Some(format!("named as {}:{version}", os.as_str())) });
            }
            Ok(_) => {}
            Err(miss) => results.push(result(
                &format!("{}:{version}", os.as_str()),
                if miss == Miss::Canceled { "canceled" } else { "failed" },
                json!({"reason": miss.reason(), "hint": "name the runtime's build (`ios:22G86`) to use another source"}),
            )),
        }
    }
    let total = todo.len() as u64;
    for (n, w) in todo.iter().enumerate() {
        if call_canceled() {
            results.push(result(&w.item.id(), "canceled", json!({"reason": "the call was canceled before it started this runtime"})));
            continue;
        }
        call_step("staging", n as u64, total, format!("{}: checking", w.item.id()));
        results.push(stage_one(v, o.confirm, &rules, &inv, w, &ctx));
    }
    let extra = if o.items.is_none() && todo.is_empty() {
        json!({"note_nothing": "no SDK pairing is missing a runtime that has to be downloaded (`tooling_check {platform: ios}`); name builds in `items` to stage others"})
    } else {
        json!({})
    };
    let mut out = report("tooling_stage", results, &rules, extra);
    out["source"] = json!(o.source.as_str());
    if let Some(c) = &ctx.cache {
        out["cache"] = json!(c.describe());
    }
    Ok(out)
}

fn stage_one(v: &AppleChangeView, confirm: bool, rules: &Rules, inv: &Value, w: &Wanted, ctx: &StageCtx) -> Value {
    let item = &w.item;
    let id = item.id();
    if let Some(cache) = ctx.fills().filter(|_| ctx.source == Source::Installed) {
        return lock_item(v, item).map_or_else(|r| r, |_lock| from_installed::stage(v, item, cache));
    }
    if let Some(r) = rt::installed(inv, item) {
        return already_installed(item, r, ctx);
    }
    if let Some(s) = read_stage(v.state, item) {
        if ctx.asked_to_fill().is_none() {
            return reused(&s);
        }
        let _lock = match lock_item(v, item) {
            Ok(l) => l,
            Err(r) => return r,
        };
        // An apply that held the lock may have taken it.
        if let Some(s) = read_stage(v.state, item) {
            return reused_and_stored(v, &s, ctx);
        }
    }
    let dir = stages_dir(v.state).join(item.dir_name());
    let argv = rt::download_argv(item, &dir.display().to_string(), false);
    let mut info = json!({"revision": item.build, "command": rt::command(&argv)});
    if let Some(why) = &w.reason {
        info["wanted_because"] = json!(why);
    }
    let and_store = ctx.asked_to_fill().map(|c| format!(", and store it in {}", c.describe())).unwrap_or_default();
    let action = Action { class: Class::Download, id: &id, revision: Some(&item.build), in_use: None, unreferenced: false };
    let by_policy = match tooling_apply::gate(rules.decide(v.minute, &action), confirm) {
        Gate::Refused(why) => return result(&id, "refused", json!({"reason": why, "revision": item.build})),
        Gate::NeedsPerson(why) => {
            let mut fields = ask_fields(why, info);
            fields["would"] = json!(format!(
                "download the {} {} simulator runtime (several GB) into {}{and_store}",
                item.download_name(),
                item.build,
                dir.display()
            ));
            return result(&id, "needs_confirmation", fields);
        }
        Gate::Go { by_policy } => by_policy,
    };
    // The largest installed runtime of the same OS is the estimate.
    let estimate = inv["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["kind"] == "sim_runtime" && i["platform"] == item.os.as_str())
        .filter_map(|i| i["bytes"].as_u64())
        .max();
    let need = tooling_apply::runtime_space_needed(estimate);
    if let Err(why) = tooling_apply::check_runtime_space((v.free)(v.state), need, "stage", &id) {
        return result(&id, "refused", json!({"reason": why, "revision": item.build, "space_needed": need}));
    }
    // Held until the stage is written or removed: another stage of this build waits here, then
    // finds this one's stage instead of removing its download.
    let _lock = match lock_item(v, item) {
        Ok(l) => l,
        Err(r) => return r,
    };
    if let Some(s) = read_stage(v.state, item) {
        return reused_and_stored(v, &s, ctx);
    }
    // An apply that held the lock meanwhile may have added this build and removed its stage.
    if let Some(r) = (v.inventory)(false).ok().as_ref().and_then(|now| rt::installed(now, item)) {
        return already_installed(item, r, ctx);
    }
    // With the lock held, a directory with no manifest is an earlier run's leftover: xcodebuild
    // can't resume it.
    let _ = std::fs::remove_dir_all(&dir);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return result(&id, "failed", json!({"reason": format!("{}: {e}", dir.display()), "revision": item.build}));
    }
    // The cache, then the catalog: each leaves a verified image or says why not.
    let mut skipped: Vec<String> = Vec::new();
    let mut native_staged: Option<Staged> = None;
    let mut bad_entry = false;
    let mut sources: Vec<(&str, Result<Staged, Miss>)> = Vec::new();
    if ctx.source.uses_cache() {
        match &ctx.cache {
            Some(cache) => sources.push(("cache", native::from_cache(v, cache, item, &dir))),
            None if ctx.source == Source::Cache => {
                sources.push(("cache", Err(Miss::Absent("no cache is named: pass `cache` or set SIMEE_RUNTIME_CACHE".into()))));
            }
            None => {}
        }
    }
    for (label, got) in sources {
        match got {
            Ok(s) => {
                native_staged = Some(s);
                break;
            }
            Err(Miss::Canceled) => return canceled_stage(&dir, item),
            Err(miss) => {
                bad_entry = matches!(miss, Miss::Damaged(_));
                skipped.push(format!("{label}: {}", miss.reason()));
                clear_dir(&dir);
            }
        }
    }
    if native_staged.is_none() && ctx.source.uses_catalog() {
        match native::from_catalog(v, &ctx.catalogs, item, &dir) {
            Ok(s) => native_staged = Some(s),
            Err(Miss::Canceled) => return canceled_stage(&dir, item),
            Err(miss) => {
                skipped.push(format!("catalog: {}", miss.reason()));
                clear_dir(&dir);
            }
        }
    }
    if native_staged.is_none() && !ctx.source.uses_xcodebuild() {
        let _ = std::fs::remove_dir_all(&dir);
        return result(
            &id,
            "failed",
            json!({"reason": skipped.join("; "), "revision": item.build, "source": ctx.source.as_str(),
                   "hint": "`source: auto` falls back to xcodebuild when the cache and the catalog can't serve a runtime"}),
        );
    }
    if native_staged.is_none() && ctx.listed_only {
        match ctx.catalogs.get(v, &id) {
            Ok(c) if !c.lists(item.os, &item.build) => {
                let _ = std::fs::remove_dir_all(&dir);
                let mut fields = not_published(c, w, v.native.arch);
                if !skipped.is_empty() {
                    fields["native_skipped"] = json!(skipped);
                }
                return result(&id, "skipped", fields);
            }
            Err(Miss::Canceled) => return canceled_stage(&dir, item),
            // Not known: xcodebuild answers.
            Ok(_) | Err(_) => {}
        }
    }
    let mut ran = Vec::new();
    let (name, bytes, source, sha256, url, version_hint) = match native_staged {
        Some(s) => (s.name, s.bytes, s.source, Some(s.sha256), s.url, s.version),
        None => {
            ran.push(rt::command(&argv));
            let mut exec = (v.run)(&id, &argv);
            let mut errors = Vec::new();
            let by_itself = |errors: &[String], ran: &[String]| {
                let done = SelfInstalled { errors, ran, skipped: &skipped, by: if by_policy { "policy" } else { "api" } };
                self_installed(v, item, &dir, ctx.fills().map(|c| (c, bad_entry)), &done)
            };
            if matches!(exec, Exec::Failed { .. }) && v.arm64 && !call_canceled() {
                errors.push(failed(&exec));
                // Asked before the retry: it would download the same runtime again.
                if let Ok(Some(r)) = by_itself(&errors, &ran) {
                    return r;
                }
                let retry = rt::download_argv(item, &dir.display().to_string(), true);
                ran.push(rt::command(&retry));
                exec = (v.run)(&id, &retry);
            }
            match exec {
                Exec::Done => {}
                Exec::Cancelled => return canceled_stage(&dir, item),
                e @ Exec::Failed { .. } => {
                    errors.push(failed(&e));
                    let now = by_itself(&errors, &ran);
                    if let Ok(Some(r)) = now {
                        return r;
                    }
                    let _ = std::fs::remove_dir_all(&dir);
                    let mut fields = json!({"reason": errors.join("; then: "), "commands": ran, "revision": item.build, "native_skipped": skipped,
                               "hint": "xcodebuild's own error is above; `xcodes runtimes install` in your terminal is the other way to get a runtime"});
                    if let Err(e) = now {
                        fields["installed_unknown"] = json!(e);
                    }
                    return result(&id, "failed", fields);
                }
            }
            let entries: Vec<(String, u64)> = std::fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .map(|e| (e.file_name().to_string_lossy().into_owned(), e.metadata().map_or(0, |m| m.len())))
                .collect();
            match rt::pick_dmg(&entries) {
                Ok((name, bytes)) => (name, bytes, "xcodebuild", None, None, None),
                Err(why) => {
                    errors.push(why.clone());
                    let now = by_itself(&errors, &ran);
                    if let Ok(Some(r)) = now {
                        return r;
                    }
                    let mut fields = json!({"reason": why, "dir": dir, "commands": ran, "revision": item.build, "native_skipped": skipped});
                    if let Err(e) = now {
                        fields["installed_unknown"] = json!(e);
                    }
                    return result(&id, "failed", fields);
                }
            }
        }
    };
    let version = w.version.clone().or(version_hint).or_else(|| rt::version_in_name(&name));
    // What `xcodebuild` left hasn't been hashed yet, which only a cache that is filled needs.
    let image = dir.join(&name);
    let fills = ctx.fills().filter(|_| source != "cache");
    let sha256 = match (sha256, fills) {
        (Some(d), _) => Ok(Some(d)),
        (None, Some(_)) => rf::hash_file(&image, &call_canceled).map(|(_, d)| Some(d)),
        (None, None) => Ok(None),
    };
    // `version` is the runtime's (`27.2`), when known.
    let manifest = json!({
        "manifest_version": 1,
        "item": id,
        "platform": item.os.as_str(),
        "build": item.build,
        "version": version,
        "dmg": name,
        "bytes": bytes,
        "source": source,
        "sha256": sha256.as_ref().ok().and_then(Option::as_ref),
        "url": url,
        "staged_at": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()),
        "commands": ran,
        // A later call that stores this image then knows it too.
        "cache_refused": ctx.cache.as_ref().filter(|_| bad_entry).map(Cache::describe),
    });
    if let Err(e) = std::fs::write(dir.join(rt::MANIFEST), manifest.to_string()) {
        return result(&id, "failed", json!({"reason": format!("writing the stage's manifest: {e}"), "revision": item.build}));
    }
    // After the manifest: the stage stays whatever becomes of an upload that can take an hour.
    let filled = fills.map(|cache| match sha256 {
        Ok(Some(sha256)) => native::fill_cache(v, cache, item, &image, &rf::Entry { name: name.clone(), bytes, sha256 }, bad_entry),
        Ok(None) => json!({"stored": false, "reason": "the image has no SHA-256"}),
        Err(e) => json!({"stored": false, "reason": e}),
    });
    if bad_entry && filled.as_ref().is_some_and(now_stored) {
        forget_refusal(&dir);
    }
    let mut out = json!({"revision": item.build, "runtime_version": version, "dir": dir, "dmg": dir.join(&name), "bytes": bytes,
                         "commands": ran, "source": source, "sha256": manifest["sha256"],
                         "next": format!("`tooling_apply` with platform ios and items [\"{id}\"] adds it")});
    if !skipped.is_empty() {
        out["native_skipped"] = json!(skipped);
    }
    if let Some(object) = url.filter(|u| u.starts_with("s3://")) {
        out["object"] = json!(object);
    }
    if let Some(f) = filled {
        out["cache_fill"] = f;
    }
    result(&id, "staged", out)
}

/// The answer for a build the host has: `skipped`, with what to do when simctl can't use it.
fn already_installed(item: &Item, r: &Value, ctx: &StageCtx) -> Value {
    let mut fields = json!({"reason": "that build is already installed", "runtime": r["id"], "revision": item.build});
    if let Some(state) = r["state"].as_str().filter(|s| *s != "Ready") {
        fields["reason"] = json!(format!("that build is already installed, but simctl says it is {state}"));
        fields["state"] = json!(state);
        fields["hint"] = json!(sim_core::runtime_why::image_fix(item.os.label()));
    }
    if ctx.asked_to_fill().is_some() {
        fields["cache_fill"] =
            json!({"stored": false, "reason": "nothing was fetched; `source: installed` stores the installed runtime's own image"});
    }
    result(&item.id(), "skipped", fields)
}

/// Why a pairing's build isn't downloaded: Apple's catalog doesn't list it, so xcodebuild can't
/// either, now or on the next call.
fn not_published(catalog: &rc::Catalog, w: &Wanted, arch: rc::Arch) -> Value {
    let item = &w.item;
    let mut out = json!({
        "reason": format!("Apple's runtime catalog lists no {} build {}, so there is nothing to download", item.os.label(), item.build),
        "revision": item.build,
        "published": false,
        "hint": "name the build in `items` to ask xcodebuild anyway",
    });
    let release = w.version.as_deref().and_then(sim_core::apple_runtime::version_of).and_then(|v| catalog.release_build(item.os, v, arch));
    if let Some((build, stability)) = release {
        let what = stability.note();
        out["hint"] =
            json!(format!("the catalog's build for that release is {build}{what}: `items` [\"{}:{build}\"] stages it", item.os.as_str()));
    }
    out
}

/// A download that failed, or left no image, as [`self_installed`] reports it.
struct SelfInstalled<'a> {
    /// What xcodebuild said, each run's.
    errors: &'a [String],
    ran: &'a [String],
    skipped: &'a [String],
    /// Who let the download run: `policy` or `api`.
    by: &'static str,
}

/// The result when `xcodebuild -downloadPlatform` installed the runtime itself although it was told
/// to export it (#6021: Xcode 26.6 does, and can then fail with "CoreSimulator did not return
/// status for the downloaded disk image"): `installed` when it is `Ready`, else `failed` with its
/// state. `None`: the build isn't installed; `Err`: the
/// inventory couldn't be read again, so that isn't known. `fills`: the cache that then gets the installed runtime's
/// image, and whether the cache's own failed its check.
fn self_installed(
    v: &AppleChangeView,
    item: &Item,
    dir: &Path,
    fills: Option<(&Cache, bool)>,
    d: &SelfInstalled,
) -> Result<Option<Value>, String> {
    let unknown =
        |why: &str| format!("the installed runtimes couldn't be read again ({why}), so whether xcodebuild installed it isn't known");
    let now = (v.inventory)(false).map_err(|e| unknown(&e))?;
    let Some(r) = rt::installed(&now, item) else {
        return match now["errors"].as_array() {
            Some(e) if !e.is_empty() => Err(unknown(&e.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; "))),
            _ => Ok(None),
        };
    };
    let _ = std::fs::remove_dir_all(dir);
    if r["state"] != "Ready" {
        // There, but nothing runs on it: not installed, and another download of the same image isn't the fix.
        let state = r["state"].as_str().unwrap_or("in no state simctl names");
        let mut fields = json!({
            "reason": format!("xcodebuild added the runtime itself, but simctl says it is {state}; xcodebuild: {}", d.errors.join("; then: ")),
            "revision": item.build,
            "runtime": r["id"],
            "state": r["state"],
            "commands": d.ran,
            "hint": sim_core::runtime_why::image_fix(item.os.label()),
        });
        if !d.skipped.is_empty() {
            fields["native_skipped"] = json!(d.skipped);
        }
        return Ok(Some(result(&item.id(), "failed", fields)));
    }
    let entry = HistoryEntry {
        action: HistoryAction::Apply,
        package: item.id(),
        from: None,
        to: Some(item.build.clone()),
        at: unix_secs(std::time::SystemTime::now()),
        who: d.by.to_owned(),
    };
    let history = v.state.join(super::registry::DIR).join("history.jsonl");
    let mut fields = json!({
        "reason": "xcodebuild installed the runtime itself instead of exporting its image, so nothing is staged and `tooling_apply` isn't needed for it",
        "warning": d.errors.join("; then: "),
        "revision": item.build,
        "runtime": r["id"],
        "runtime_version": r["version"],
        "state": r["state"],
        "staged": false,
        "installed_by": "xcodebuild",
        "source": "xcodebuild",
        "by": d.by,
        "commands": d.ran,
        "history": match append_history(&history, &entry) {
            Ok(()) => json!({"recorded": true, "file": history}),
            Err(e) => json!({"recorded": false, "reason": format!("{}: {e}", history.display())}),
        },
    });
    if !d.skipped.is_empty() {
        fields["native_skipped"] = json!(d.skipped);
    }
    if let Some((cache, refused)) = fills {
        fields["cache_fill"] = from_installed::fill(v, cache, item, r, refused);
    }
    Ok(Some(result(&item.id(), "installed", fields)))
}

fn clear_dir(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::create_dir_all(dir);
}

fn canceled_stage(dir: &Path, item: &Item) -> Value {
    let _ = std::fs::remove_dir_all(dir);
    result(
        &item.id(),
        "canceled",
        json!({"reason": "canceled while downloading; the partial download was removed", "revision": item.build}),
    )
}

/// `tooling_apply {platform: ios}`: adds staged runtimes.
pub fn apply(v: &AppleChangeView, o: &ApplyOptions) -> Result<Value, String> {
    let rules = Rules::read(v.state);
    let items = match &o.items {
        Some(items) => items.clone(),
        None => staged_items(v.state),
    };
    if items.is_empty() {
        // Nothing staged here is no answer off macOS: the inventory says Apple's tools need it.
        (v.inventory)(false)?;
    }
    let total = items.len() as u64;
    let mut results = Vec::new();
    for (n, item) in items.iter().enumerate() {
        let id = item.id();
        if call_canceled() {
            results.push(result(&id, "canceled", json!({"reason": "the call was canceled before it started this runtime"})));
            continue;
        }
        call_step("applying", n as u64, total, format!("{id}: checking"));
        // Held across the add: a stage of this build still downloading is waited for.
        let _lock = match lock_item(v, item) {
            Ok(l) => l,
            Err(r) => {
                results.push(r);
                continue;
            }
        };
        let Some(stage) = read_stage(v.state, item) else {
            results.push(result(&id, "not_staged", json!({"reason": "nothing is staged for it: `tooling_stage` with platform ios first"})));
            continue;
        };
        results.push(apply_one(v, &rules, o, &stage, (n as u64, total)));
    }
    Ok(report("tooling_apply", results, &rules, json!({})))
}

fn apply_one(v: &AppleChangeView, rules: &Rules, o: &ApplyOptions, s: &Stage, (n, total): (u64, u64)) -> Value {
    let item = &s.item;
    let id = item.id();
    let inv = match (v.inventory)(false) {
        Ok(i) => i,
        Err(e) => return result(&id, "failed", json!({"reason": format!("the inventory can't be read: {e}")})),
    };
    if let Some(r) = rt::installed(&inv, item) {
        return result(
            &id,
            "skipped",
            json!({"reason": format!("that build is already installed; the stage in {} is left for you to remove", s.dir.display()),
                   "runtime": r["id"], "revision": item.build}),
        );
    }
    let what = format!(
        "add the {} {} simulator runtime with `simctl runtime add --move` (the runtimes installed stay){}",
        item.download_name(),
        item.build,
        if o.prewarm { ", then build its dyld shared cache (about 3 GB more)" } else { "" }
    );
    let sw = Switch { id: &id, to: &item.build, timing: o.timing, confirm: o.confirm, what: &what };
    let version = s.version.as_deref();
    let use_now = || match (v.inventory)(false) {
        Ok(inv) => rt::replaced_use(&inv, item, version),
        Err(_) => tooling_apply::Use::Unknown,
    };
    let who = match clear_with(rules, v.minute, v.poll, &use_now, &sw) {
        Ok(w) => w,
        Err(r) => return r,
    };
    // `--move` on the same volume takes nothing; elsewhere the image is copied.
    let cache = if o.prewarm { DYLD_CACHE_BYTES } else { 0 };
    let need = s.bytes.saturating_add(tooling_apply::MARGIN).saturating_add(cache);
    if let Err(why) = tooling_apply::check_runtime_space((v.free)(v.store), need, "add", &id) {
        return result(&id, "refused", json!({"reason": why, "revision": item.build, "space_needed": need}));
    }
    if call_canceled() {
        return result(&id, "canceled", json!({"reason": "canceled before the add"}));
    }
    let argv = rt::add_argv(&s.dmg.display().to_string());
    match (v.run)(&id, &argv) {
        Exec::Done => {}
        Exec::Cancelled => {
            return result(
                &id,
                "canceled",
                json!({"reason": "canceled during `simctl runtime add`: it may have finished, `tooling_inventory {platform: ios}` says", "command": rt::command(&argv)}),
            );
        }
        e @ Exec::Failed { .. } => {
            return result(&id, "failed", json!({"reason": failed(&e), "command": rt::command(&argv), "revision": item.build}));
        }
    }
    // The image moved; the stage's directory has only its manifest left.
    let _ = std::fs::remove_dir_all(&s.dir);
    let after = (v.inventory)(false).ok();
    let runtime_id = after.as_ref().and_then(|i| rt::installed(i, item)).and_then(|r| r["id"].as_str()).map(str::to_owned);
    let mut out = result(
        &id,
        "applied",
        json!({"to": item.build, "runtime": runtime_id, "by": who, "command": rt::command(&argv),
               "notes": ["the runtimes installed before stay: `tooling_cleanup {platform: ios}` offers one no device or SDK uses",
                         "`xcrun simctl runtime match list` shows which runtime each SDK pairs with; `match set` changes it"],
               "undo": "`tooling_cleanup {platform: ios}` deletes the new runtime once no device uses it"}),
    );
    let pairings = after.as_ref().map(|i| rt::match_after_add(i, item)).unwrap_or_default();
    if !pairings.is_empty() {
        out["match"] = json!({"status": "not_run", "pairings": pairings,
            "reason": "these SDKs are still paired with another runtime by an earlier `match set`; simee leaves the pairing to you (it applies to Xcode and every tool)"});
    }
    out["prewarm"] = if !o.prewarm {
        json!({"status": "skipped", "reason": "`prewarm: false`: the runtime's first boot builds its dyld shared cache"})
    } else {
        match &runtime_id {
            None => json!({"status": "skipped", "reason": "simctl doesn't list the new runtime yet, so its identifier isn't known"}),
            Some(rid) => {
                let argv = rt::prewarm_argv(rid);
                call_step("applying", n, total, format!("{id}: building the dyld shared cache"));
                match (v.run)(&id, &argv) {
                    Exec::Done => json!({"status": "done", "command": rt::command(&argv)}),
                    e => json!({"status": if matches!(e, Exec::Cancelled) { "canceled" } else { "failed" }, "reason": failed(&e),
                                "command": rt::command(&argv), "note": "the runtime is added; its first boot builds the cache instead"}),
                }
            }
        }
    };
    out
}

#[cfg(test)]
#[path = "apple_change_tests.rs"]
mod tests;
