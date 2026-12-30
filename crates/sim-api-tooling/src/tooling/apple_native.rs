//! Where `tooling_stage {platform: ios}` gets a runtime without `xcodebuild` (#3663): a shared
//! cache and Apple's public catalog. Each source either leaves a verified disk image in the
//! stage directory or says why it didn't ([`Miss`]); `apple_change.rs` then tries the next one.
//!
//! - **Verified before staged**: the image is written as `<name>.part`, checked for its size
//!   (the catalog's, or the cache manifest's) and its SHA-256 (the cache manifest's; the catalog
//!   states none, so the digest it gets is recorded for the cache and the stage manifest), and only
//!   then renamed. The stage's manifest, which makes it a stage, is written by the caller after.
//! - **The license comes first**: the catalog is read only when `xcodebuild -license check` passes
//!   on this host. A cache needs no license check here: it holds what another host fetched.
//! - **MobileAsset runtimes** (iOS 18 and later, `cryptexDiskImage`) have no link in the catalog;
//!   that is a [`Miss::Absent`] for the catalog source, and `auto` falls back to `xcodebuild`.
//! - **Bounds**: a download stops at the catalog's stated size, which must be at most
//!   [`MAX_IMAGE_BYTES`](sim_apple_tooling::runtime_fetch::MAX_IMAGE_BYTES).

use std::cell::OnceCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_apple_tooling::apple_tooling::stage::{self as rt, Item};
use sim_apple_tooling::runtime_catalog::{self as rc, Arch, Catalog, ContentType, Delivery, Selector};
use sim_apple_tooling::runtime_fetch::{self as rf, Cache, Entry, Fetch};
use sim_apple_tooling::tooling_apply;
use sim_core::support::Version;

use super::apple_change::AppleChangeView;
use super::setup::Exec;
use crate::progress::{call_canceled, call_step};

/// What the native sources read from the host.
pub struct Native<'a> {
    pub fetch: &'a dyn Fetch,
    /// The catalog's URL ([`rf::CATALOG_URL`]; a mirror or a test server's).
    pub catalog_url: String,
    /// `SIMEE_RUNTIME_CACHE`, used when a call names no cache.
    pub cache_default: Option<String>,
    /// The environment, for a bucket's endpoint and region.
    pub var: rf::aws_credentials::Var<'a>,
    /// The architecture to fetch for (arm64 on Apple silicon).
    pub arch: Arch,
}

/// A verified image left in the stage directory.
#[derive(Clone, Debug)]
pub struct Staged {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
    pub source: &'static str,
    /// The runtime's OS release, when the source said.
    pub version: Option<String>,
    /// The catalog's link, or `s3://bucket/key`.
    pub url: Option<String>,
}

/// Why a source left nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Miss {
    /// It doesn't have this runtime (or may not be asked): another source may.
    Absent(String),
    /// It tried and broke (bad digest, short download, network): nothing was kept.
    Failed(String),
    /// Its image isn't the one its manifest names: another size or SHA-256.
    Damaged(String),
    Canceled,
}

impl Miss {
    pub fn reason(&self) -> String {
        match self {
            Miss::Absent(r) | Miss::Failed(r) | Miss::Damaged(r) => r.clone(),
            Miss::Canceled => "canceled".into(),
        }
    }
}

/// The catalog, fetched at most once per call.
#[derive(Default)]
pub struct Catalogs {
    cell: OnceCell<Result<Catalog, Miss>>,
}

impl Catalogs {
    /// The catalog, after the license check; the same answer for every item of one call.
    pub fn get(&self, v: &AppleChangeView, id: &str) -> Result<&Catalog, Miss> {
        self.cell.get_or_init(|| load(v, id)).as_ref().map_err(Clone::clone)
    }
}

fn load(v: &AppleChangeView, id: &str) -> Result<Catalog, Miss> {
    match (v.run)(id, &["xcodebuild".to_owned(), "-license".to_owned(), "check".to_owned()]) {
        Exec::Done => {}
        Exec::Cancelled => return Err(Miss::Canceled),
        Exec::Failed { .. } => {
            return Err(Miss::Absent(
                "the Xcode license isn't accepted on this host, and the catalog is only read after it is (`sudo xcodebuild -license accept`; \
                 without sudo, `simee tooling xcode prepare --print` prints the script an administrator runs)"
                    .into(),
            ));
        }
    }
    call_step("catalog", 0, 1, "reading Apple's runtime catalog");
    read_catalog(v.native.fetch, &v.native.catalog_url, v.state)
}

/// The catalog's URL: `SIMEE_RUNTIME_CATALOG_URL` (a mirror, for a farm that reaches Apple's through
/// one), else Apple's.
pub fn catalog_url() -> String {
    std::env::var("SIMEE_RUNTIME_CATALOG_URL").ok().filter(|u| !u.trim().is_empty()).unwrap_or_else(|| rf::CATALOG_URL.to_owned())
}

/// The longest the catalog may take, retries included: it is a small file.
const CATALOG_LIMIT: Duration = Duration::from_secs(60);

/// Where a fetched catalog is kept: one file, whose first line is the URL it came from.
fn saved_path(state: &Path) -> PathBuf {
    state.join(super::registry::DIR).join("runtime-catalog")
}

/// The catalog of `url` fetched not longer than `age` ago, by any call.
pub fn saved_catalog(url: &str, state: &Path, age: Duration) -> Option<Catalog> {
    let path = saved_path(state);
    let fresh = std::fs::metadata(&path).ok()?.modified().ok()?.elapsed().is_ok_and(|a| a <= age);
    let text = fresh.then(|| std::fs::read_to_string(&path).ok()).flatten()?;
    let (from, catalog) = text.split_once('\n')?;
    if from != url {
        return None;
    }
    rc::parse(catalog).ok()
}

/// Fetches and parses the catalog at `url`, and keeps a copy. The caller has checked the Xcode license.
pub fn read_catalog(fetch: &dyn Fetch, url: &str, state: &Path) -> Result<Catalog, Miss> {
    read_catalog_within(fetch, url, state, CATALOG_LIMIT)
}

pub(super) fn read_catalog_within(fetch: &dyn Fetch, url: &str, state: &Path, limit: Duration) -> Result<Catalog, Miss> {
    let scratch = rf::unique_sibling(&state.join(rt::DIR).join(".catalog"), "part");
    if let Some(dir) = scratch.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let began = Instant::now();
    let late = || began.elapsed() >= limit;
    let text = rf::fetch_text(fetch, url, &scratch, rf::MAX_CATALOG_BYTES, &|| call_canceled() || late()).map_err(|e| {
        if call_canceled() {
            Miss::Canceled
        } else if late() {
            Miss::Failed(format!("Apple's runtime catalog: it didn't arrive within {} s", limit.as_secs()))
        } else {
            Miss::Failed(format!("Apple's runtime catalog: {e}"))
        }
    })?;
    let catalog = rc::parse(&text).map_err(|e| Miss::Failed(format!("Apple's runtime catalog: {}", e.0)))?;
    // Only a copy: without it the next call fetches again.
    let saved = saved_path(state);
    let _ = saved
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| sim_core::perf::replace_file(&saved, format!("{url}\n{text}").as_bytes()));
    Ok(catalog)
}

/// The build a release resolves to: `ios:18.6` becomes `ios:22G86`.
pub fn resolve_release(v: &AppleChangeView, cats: &Catalogs, os: sim_core::platform::AppleOs, version: Version) -> Result<Item, Miss> {
    let id = format!("{}:{version}", os.as_str());
    let catalog = cats.get(v, &id)?;
    let mut req = rc::Request::new(os, Selector::Version(version));
    req.arch = v.native.arch;
    let asset = catalog.resolve(&req).map_err(|e| Miss::Absent(format!("{id}: {e}")))?;
    // The build becomes a directory and lock name: only what `parse_item` accepts goes on.
    rt::parse_item(&format!("{}:{}", os.as_str(), asset.build))
        .map_err(|e| Miss::Failed(format!("the catalog's build for {id} is unusable: {e}")))
}

/// `item` from the cache `cache`, into `dir`.
pub fn from_cache(v: &AppleChangeView, cache: &Cache, item: &Item, dir: &Path) -> Result<Staged, Miss> {
    let (os, build) = (item.os.as_str(), item.build.as_str());
    let key = rf::entry_dir(os, build);
    let canceled = &call_canceled;
    let bucket = matches!(cache, Cache::S3 { .. });
    let manifest = match cache {
        Cache::Dir(base) => rf::read_bounded(&base.join(&key).join(rf::ENTRY_MANIFEST), rf::MAX_MANIFEST_BYTES)
            .map_err(|_| Miss::Absent(format!("{key} isn't in the cache {}", cache.describe())))?,
        Cache::Url { .. } | Cache::S3 { .. } => {
            let scratch = dir.join("manifest.part");
            let rel = format!("{key}/{}", rf::ENTRY_MANIFEST);
            rf::fetch_text_from(v.native.fetch, cache, &rel, &scratch, rf::MAX_MANIFEST_BYTES, canceled).map_err(|e| {
                if call_canceled() {
                    Miss::Canceled
                } else if bucket {
                    // Not only absent: the credentials may be missing or refused, and `e` says which.
                    Miss::Absent(format!("{key} wasn't read from {}: {e}", cache.describe()))
                } else {
                    Miss::Absent(format!("{key} isn't on the mirror {}: {e}", cache.describe()))
                }
            })?
        }
    };
    let entry = rf::parse_entry(&manifest, os, build).map_err(|e| Miss::Failed(format!("the cache entry {key}: {e}")))?;
    tooling_apply::check_runtime_space((v.free)(dir), tooling_apply::runtime_space_needed(Some(entry.bytes)), "stage", &item.id())
        .map_err(Miss::Failed)?;
    let part = dir.join(format!("{}.part", entry.name));
    let got = match cache {
        Cache::Dir(base) => {
            let src = base.join(&key).join(&entry.name);
            // The copy is bounded by the manifest before it starts.
            match std::fs::metadata(&src) {
                Ok(m) if m.is_file() && m.len() == entry.bytes => {}
                Ok(_) => return Err(Miss::Failed(format!("the cache entry {key}: the image isn't {} bytes", entry.bytes))),
                Err(e) => return Err(Miss::Failed(format!("the cache entry {key}: {}: {e}", src.display()))),
            }
            call_step("copying", 0, entry.bytes, format!("{}: copying from the cache", item.id()));
            std::fs::copy(&src, &part).map(|_| ()).map_err(|e| format!("{}: {e}", src.display()))
        }
        Cache::Url { .. } | Cache::S3 { .. } => {
            let (id, from) = (item.id(), if bucket { "bucket" } else { "mirror" });
            let step = |n| call_step("downloading", n, entry.bytes, format!("{id}: from the {from}"));
            v.native.fetch.get_from(cache, &format!("{key}/{}", entry.name), &part, entry.bytes, canceled, &step)
        }
    };
    if let Err(e) = got {
        let _ = std::fs::remove_file(&part);
        return Err(if call_canceled() { Miss::Canceled } else { Miss::Failed(format!("the cache entry {key}: {e}")) });
    }
    // The copy is checked, not the cache's file: what is staged is what was verified.
    if let Err(unverified) = rf::check(&part, entry.bytes, Some(&entry.sha256), canceled) {
        let _ = std::fs::remove_file(&part);
        let miss = if matches!(unverified, rf::Unverified::Differs(_)) { Miss::Damaged } else { Miss::Failed };
        let e = unverified.reason();
        // A directory's entry is filled again by this stage; a bucket's stays as it is.
        let next = if bucket { "; it isn't used, and stays in the bucket until someone replaces it there" } else { "" };
        return Err(if call_canceled() { Miss::Canceled } else { miss(format!("the cache entry {key} failed verification: {e}{next}")) });
    }
    finish(&part, dir, &entry.name).map_err(Miss::Failed)?;
    let url = bucket.then(|| format!("{}/{key}/{}", cache.describe(), entry.name));
    Ok(Staged { name: entry.name, bytes: entry.bytes, sha256: entry.sha256, source: "cache", version: None, url })
}

/// `item` from Apple's catalog, into `dir`.
pub fn from_catalog(v: &AppleChangeView, cats: &Catalogs, item: &Item, dir: &Path) -> Result<Staged, Miss> {
    let id = item.id();
    let catalog = cats.get(v, &id)?;
    let mut req = rc::Request::new(item.os, Selector::Build(item.build.clone()));
    req.arch = v.native.arch;
    let asset = catalog.resolve(&req).map_err(|e| Miss::Absent(format!("the catalog has no {id}: {e}")))?;
    let Delivery::Url(url) = &asset.delivery else {
        return Err(Miss::Absent(format!(
            "{id} ({}) is delivered through Apple's MobileAsset service, which the catalog gives no link for",
            asset.name
        )));
    };
    if asset.content != ContentType::DiskImage {
        return Err(Miss::Absent(format!("{id} is a {:?} package, not a disk image `simctl runtime add` takes", asset.content)));
    }
    if asset.size == 0 || asset.size > rf::MAX_IMAGE_BYTES {
        return Err(Miss::Failed(format!("the catalog gives {id} a size of {} bytes, outside what simee downloads", asset.size)));
    }
    let name = rf::image_name(url).map_err(Miss::Failed)?;
    tooling_apply::check_runtime_space((v.free)(dir), tooling_apply::runtime_space_needed(Some(asset.size)), "stage", &id)
        .map_err(Miss::Failed)?;
    let part = dir.join(format!("{name}.part"));
    let total = asset.size;
    let got = v
        .native
        .fetch
        .get(url, &part, total, &call_canceled, &|n| call_step("downloading", n, total, format!("{id}: from Apple's catalog")));
    if let Err(e) = got {
        // A partial download stays beside the error: the stage's directory is removed by the caller.
        return Err(if call_canceled() { Miss::Canceled } else { Miss::Failed(format!("downloading {id}: {e}")) });
    }
    let sha256 = match rf::verify(&part, asset.size, asset.sha256.as_deref(), &call_canceled) {
        Ok(d) => d,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(if call_canceled() { Miss::Canceled } else { Miss::Failed(format!("{id} failed verification: {e}")) });
        }
    };
    finish(&part, dir, &name).map_err(Miss::Failed)?;
    Ok(Staged { name, bytes: asset.size, sha256, source: "catalog", version: Some(asset.os_version.to_string()), url: Some(url.clone()) })
}

/// Renames the verified `part` to `name` in `dir`; the name was checked, and the join is checked
/// again so nothing can land outside `dir`.
fn finish(part: &Path, dir: &Path, name: &str) -> Result<(), String> {
    let dest = dir.join(rf::safe_name(name)?);
    if dest.parent() != Some(dir) {
        return Err(format!("{name} would be written outside {}", dir.display()));
    }
    std::fs::rename(part, &dest).map_err(|e| format!("{}: {e}", dest.display()))
}

/// Stores the staged `image` in `cache`, a directory or a bucket, and says what happened. The stage is good either
/// way. `refused`: when this runtime was staged, the cache's own image for it failed its check.
pub fn fill_cache(v: &AppleChangeView, cache: &Cache, item: &Item, image: &Path, entry: &Entry, refused: bool) -> Value {
    let (os, build, id) = (item.os.as_str(), item.build.as_str(), item.id());
    let not_stored = |why: String| json!({"stored": false, "reason": why});
    match cache {
        Cache::Dir(base) => {
            let need = tooling_apply::runtime_space_needed(Some(entry.bytes));
            if let Err(why) = tooling_apply::check_runtime_space((v.free)(base), need, "copy into the cache", &id) {
                return not_stored(why);
            }
            match rf::store(base, os, build, image, entry) {
                Ok(()) => json!({"stored": true, "dir": base.join(rf::entry_dir(os, build))}),
                Err(e) => not_stored(e),
            }
        }
        Cache::S3 { .. } => {
            let Some(scratch) = image.parent() else { return not_stored(format!("{} has no folder", image.display())) };
            fill_bucket(v, cache, item, image, entry, scratch, refused)
        }
        Cache::Url { .. } => not_stored("an https mirror is read only".into()),
    }
}

/// [`fill_cache`] for a bucket. The upload's parts go through the folder `scratch`; `image` is only read.
pub(super) fn fill_bucket(
    v: &AppleChangeView,
    cache: &Cache,
    item: &Item,
    image: &Path,
    entry: &Entry,
    scratch: &Path,
    refused: bool,
) -> Value {
    let (os, build, id) = (item.os.as_str(), item.build.as_str(), item.id());
    let not_stored = |why: String| json!({"stored": false, "reason": why});
    let step = |n| call_step("storing", n, entry.bytes, format!("{id}: into the bucket"));
    step(0);
    let fill = rf::Fill { os, build, image, entry, scratch };
    match v.native.fetch.store(cache, &fill, &call_canceled, &step) {
        // The same manifest, and an image of the right size, which is all `store` looks at.
        Ok(s) if s.was_there && refused => not_stored(format!(
            "the bucket's image for this build failed its check when this runtime was staged, and simee doesn't replace an entry: \
             unless someone has replaced it since, remove {}/{}/ there to have this one stored",
            cache.describe(),
            rf::entry_dir(os, build)
        )),
        Ok(s) => json!({"stored": true, "object": s.object, "was_there": s.was_there}),
        Err(e) => not_stored(e),
    }
}
