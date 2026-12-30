//! A shared cache's entry from the image of a runtime this Mac has installed (#6183): what
//! `tooling_stage {platform: ios}` stores when `xcodebuild` installed the runtime instead of exporting it, and
//! what `source: installed` makes with no download.
//!
//! - **The image** is what `simctl runtime list -j` names in `path`: a `.dmg` under
//!   `/Library/Developer/CoreSimulator/Images` (`Disk Image`), or, for a runtime from Apple's MobileAsset service
//!   (`Patchable Cryptex Disk Image`), the asset's `AssetData` folder, whose `Restore/` holds one `.dmg`, or that
//!   `.dmg` itself. `simctl runtime add` takes a copy of either (docs/ios-versions.md "Move an installed runtime").
//! - **Checked first**: the runtime is `Ready`, it is of one of those two kinds, there is one image, and
//!   the asset's own `Restore.plist`, where there is one, names the same build. Anything else stores nothing.
//! - **The installed image is only read**: it is cloned (APFS) or copied block by block into the cache, under a
//!   `.part` name until it is whole and hashed; the manifest comes last. A bucket's upload reads it in place.
//! - **An entry that is there stays**, when its image is the one its manifest names.

use std::fs::{self, File};
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_apple_tooling::apple_tooling::stage::{self as rt, Item};
use sim_apple_tooling::runtime_fetch::{self as rf, Cache, Entry};
use sim_apple_tooling::tooling_apply;

use super::apple_change::AppleChangeView;
use super::apple_native as native;
use super::change::result;
use crate::progress::{call_canceled, call_step};
use crate::storage_dedupe::{CloneFn, clone_file};

/// The kinds of installed runtime whose image `simctl runtime add` was seen to take.
const KINDS: [&str; 2] = ["Disk Image", "Patchable Cryptex Disk Image"];

/// `cache_fill.from` of an entry made here.
const FROM: &str = "installed image";

/// The runtime's image on this Mac.
#[derive(Debug)]
struct Image {
    path: PathBuf,
    bytes: u64,
    /// What named its build.
    checked: Vec<&'static str>,
}

/// Why `source: installed` can't store in `cache`, which this call may not write to; `None`: there is none.
pub(super) fn needs_cache(cache: Option<&Cache>) -> String {
    match cache {
        None => "`source: installed` makes an entry in a cache: pass `cache` (a directory or s3://bucket/prefix) or set \
                 SIMEE_RUNTIME_CACHE"
            .into(),
        Some(c @ Cache::S3 { .. }) => {
            format!(
                "`source: installed` makes an entry in the cache, and a bucket is written only with `cache_write: true`: {}",
                c.describe()
            )
        }
        Some(c) => format!("`source: installed` needs a cache simee can write to: {} is a read-only mirror", c.describe()),
    }
}

/// `source: installed` for one item: `stored`, or `failed` with the reason. The caller holds the item's lock.
pub(super) fn stage(v: &AppleChangeView, item: &Item, cache: &Cache) -> Value {
    let id = item.id();
    let failed = |reason: String| result(&id, "failed", json!({"reason": reason, "revision": item.build, "source": "installed"}));
    // Read again for each item: the one before may have taken minutes.
    let inv = match (v.inventory)(false) {
        Ok(i) => i,
        Err(e) => return failed(format!("the installed runtimes can't be read: {e}")),
    };
    let Some(r) = rt::installed(&inv, item) else {
        let errors: Vec<&str> = inv["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        return failed(if errors.is_empty() {
            "that build isn't installed on this Mac, and `source: installed` downloads nothing".into()
        } else {
            format!("the installed runtimes couldn't be read, so whether this build is one isn't known: {}", errors.join("; "))
        });
    };
    let fill = fill(v, cache, item, r, false);
    let status = match (&fill["stored"], call_canceled()) {
        (Value::Bool(true), _) => "stored",
        (_, true) => "canceled",
        _ => "failed",
    };
    let mut fields = json!({"revision": item.build, "runtime": r["id"], "runtime_version": r["version"], "source": "installed"});
    if status != "stored" {
        fields["reason"] = fill["reason"].clone();
    }
    fields["cache_fill"] = fill;
    result(&id, status, fields)
}

/// Stores the image of the installed runtime `r` (an inventory item) in `cache`, and says what happened, as
/// `cache_fill`. `refused`: this call found the cache's own image for the build damaged.
pub(super) fn fill(v: &AppleChangeView, cache: &Cache, item: &Item, r: &Value, refused: bool) -> Value {
    fill_with(v, cache, item, r, refused, clone_file)
}

/// [`fill`] with the clone passed in (`apple_installed_tests.rs`).
pub(super) fn fill_with(v: &AppleChangeView, cache: &Cache, item: &Item, r: &Value, refused: bool, clone: CloneFn) -> Value {
    let stored = locate(r, &item.build).and_then(|image| {
        let mut out = match cache {
            Cache::Dir(base) => to_dir(v, base, item, r, &image, clone)?,
            Cache::S3 { .. } => to_bucket(v, cache, item, r, &image, refused)?,
            Cache::Url { .. } => return Err("an https mirror is read only".into()),
        };
        // An entry that was there came from wherever its writer had it.
        if out["stored"] == true && out["was_there"] == false {
            out["from"] = json!(FROM);
            out["build_checked"] = json!(image.checked);
        }
        Ok(out)
    });
    stored.unwrap_or_else(|why| json!({"stored": false, "reason": if call_canceled() { "canceled".into() } else { why }}))
}

/// The one image of the installed runtime `r`, once everything that names a build names `build`.
fn locate(r: &Value, build: &str) -> Result<Image, String> {
    let state = r["state"].as_str().unwrap_or("in no state simctl names");
    if state != "Ready" {
        return Err(format!("simctl says the installed runtime is {state}: only a Ready one's image is stored"));
    }
    if r["revision"].as_str() != Some(build) {
        return Err(format!("simctl says the installed runtime is build {}, not {build}", r["revision"]));
    }
    let kind = r["image_kind"].as_str().unwrap_or("of no kind simctl names");
    if !KINDS.contains(&kind) {
        return Err(format!("the installed runtime is {kind:?}, and simee stores the image of a {:?} or a {:?} only", KINDS[0], KINDS[1]));
    }
    let named =
        r["image_path"].as_str().map(Path::new).filter(|p| p.is_absolute()).ok_or("simctl doesn't say where the runtime's image is")?;
    let unread = |p: &Path, e: std::io::Error| format!("the installed runtime's image can't be read: {}: {e}", p.display());
    let path =
        if fs::metadata(named).map_err(|e| unread(named, e))?.is_dir() { only_image(&named.join("Restore"))? } else { named.to_owned() };
    if !is_dmg(&path) {
        return Err(format!("simctl names {} as the runtime's image, which isn't a .dmg", path.display()));
    }
    let meta = fs::symlink_metadata(&path).map_err(|e| unread(&path, e))?;
    if !meta.is_file() || !(1..=rf::MAX_IMAGE_BYTES).contains(&meta.len()) {
        return Err(format!("{} isn't a disk image simee stores: no file, empty or too large", path.display()));
    }
    File::open(&path).map_err(|e| unread(&path, e))?;
    let mut checked = vec!["simctl runtime list"];
    if let Some(own) = restore_build(&path.with_file_name("Restore.plist"))? {
        if own != build {
            return Err(format!("the image beside {} is of build {own}, not {build}", path.with_file_name("Restore.plist").display()));
        }
        checked.push("Restore.plist");
    }
    Ok(Image { path, bytes: meta.len(), checked })
}

fn is_dmg(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dmg"))
}

/// The one `.dmg` in `dir`.
fn only_image(dir: &Path) -> Result<PathBuf, String> {
    let unread = |e: std::io::Error| format!("the installed runtime's image can't be read: {}: {e}", dir.display());
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).map_err(unread)? {
        let path = entry.map_err(unread)?.path();
        let hidden = path.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'));
        if is_dmg(&path) && !hidden {
            found.push(path);
        }
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(format!("{} has no .dmg to store", dir.display())),
        n => Err(format!("{} has {n} .dmg files, so which one is the runtime's can't be told", dir.display())),
    }
}

/// `ProductBuildVersion` in the `Restore.plist` at `path`; `None` when there is no such file. One that can't be
/// read is an error: the build isn't checked then.
fn restore_build(path: &Path) -> Result<Option<String>, String> {
    let mut data = Vec::new();
    match File::open(path).and_then(|f| f.take(rf::MAX_MANIFEST_BYTES).read_to_end(&mut data)) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("the image's build can't be checked: {}: {e}", path.display())),
    }
    let build = if data.starts_with(b"bplist") {
        sim_core::plist::binary::read(&data).ok().and_then(|p| p.get("ProductBuildVersion")?.as_str().map(str::to_owned))
    } else {
        std::str::from_utf8(&data)
            .ok()
            .and_then(sim_core::plist::xml_to_json)
            .and_then(|p| p["ProductBuildVersion"].as_str().map(str::to_owned))
    };
    build.map(Some).ok_or_else(|| format!("the image's build can't be checked: {} names none", path.display()))
}

/// The image's name in the cache, `ios_26.4_23E244-0123456789abcdef.dmg`. The version is what the host that takes it from
/// there reads in it (`rt::version_in_name`), and with the start of the digest two hosts that store at once never
/// write different bytes to one name.
fn entry_name(item: &Item, r: &Value, sha256: &str) -> Result<String, String> {
    let digest = sha256.get(..16).ok_or("the image has no SHA-256")?;
    let version =
        r["version"].as_str().filter(|v| sim_core::support::Version::parse(v).is_some()).map(|v| format!("_{v}")).unwrap_or_default();
    let name = format!("{}{version}_{}-{digest}.dmg", item.os.as_str(), item.build);
    rf::safe_name(&name)?;
    Ok(name)
}

/// What a cache directory has for a build.
enum There {
    /// A manifest whose image has its size and SHA-256.
    Good,
    /// No manifest, or one that is no entry for this build.
    Nothing,
    /// A manifest whose image is gone or another one: its path.
    Damaged(PathBuf),
}

/// Looks at the entry in `dir`; `Err` when it couldn't be read, and then it isn't replaced either.
fn there(dir: &Path, item: &Item) -> Result<There, String> {
    let manifest = dir.join(rf::ENTRY_MANIFEST);
    match fs::metadata(&manifest) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(There::Nothing),
        Err(e) => return Err(format!("the cache's entry can't be read: {}: {e}", manifest.display())),
        Ok(_) => {}
    }
    let text = rf::read_bounded(&manifest, rf::MAX_MANIFEST_BYTES).map_err(|e| format!("the cache's entry can't be read: {e}"))?;
    let Ok(entry) = rf::parse_entry(&text, item.os.as_str(), &item.build) else { return Ok(There::Nothing) };
    let image = dir.join(&entry.name);
    if fs::metadata(&image).is_err_and(|e| e.kind() == ErrorKind::NotFound) {
        return Ok(There::Damaged(image));
    }
    match rf::check(&image, entry.bytes, Some(&entry.sha256), &call_canceled) {
        Ok(_) => Ok(There::Good),
        Err(rf::Unverified::Differs(_)) => Ok(There::Damaged(image)),
        Err(rf::Unverified::Unread(e)) => Err(format!("the cache's entry can't be read: {e}")),
    }
}

/// Removes what a store that didn't finish left: its files, and the entry's folder when this call made it.
struct Undo {
    files: Vec<PathBuf>,
    dir: Option<PathBuf>,
}

impl Drop for Undo {
    fn drop(&mut self) {
        for f in &self.files {
            let _ = fs::remove_file(f);
        }
        if let Some(d) = &self.dir {
            // Only an empty one goes: another host may be storing the same build.
            let _ = fs::remove_dir(d);
        }
    }
}

fn to_dir(v: &AppleChangeView, base: &Path, item: &Item, r: &Value, image: &Image, clone: CloneFn) -> Result<Value, String> {
    let id = item.id();
    let dir = base.join(rf::entry_dir(item.os.as_str(), &item.build));
    let failed = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    call_step("storing", 0, image.bytes, format!("{id}: looking in the cache"));
    let damaged = match there(&dir, item)? {
        There::Good => return Ok(json!({"stored": true, "dir": dir, "was_there": true})),
        There::Nothing => None,
        There::Damaged(old) => Some(old),
    };
    let new = !dir.exists();
    fs::create_dir_all(&dir).map_err(|e| failed(&dir, e))?;
    let (part, tmp) = (rf::unique_sibling(&dir.join("image"), "part"), rf::unique_sibling(&dir.join(rf::ENTRY_MANIFEST), "tmp"));
    let mut undo = Undo { files: vec![part.clone(), tmp.clone()], dir: new.then(|| dir.clone()) };
    let sha256 = copy(v, &id, image, &part, clone)?;
    let entry = Entry { name: entry_name(item, r, &sha256)?, bytes: image.bytes, sha256 };
    let mut manifest = File::create_new(&tmp).map_err(|e| failed(&tmp, e))?;
    manifest
        .write_all(rf::entry_manifest(item.os.as_str(), &item.build, &entry).as_bytes())
        .and_then(|()| manifest.sync_all())
        .map_err(|e| failed(&tmp, e))?;
    // A clone has the installed image's mode: the copy gets the one a new file has here, for the other hosts.
    let mode = manifest.metadata().map_err(|e| failed(&tmp, e))?.permissions();
    if fs::metadata(&part).map_err(|e| failed(&part, e))?.permissions() != mode {
        fs::set_permissions(&part, mode).map_err(|e| failed(&part, e))?;
    }
    if call_canceled() {
        return Err("canceled".into());
    }
    let (at, named) = (dir.join(&entry.name), dir.join(rf::ENTRY_MANIFEST));
    fs::rename(&part, &at).map_err(|e| failed(&at, e))?;
    if let Err(e) = fs::rename(&tmp, &named) {
        // No manifest names it. (With a name of its own digest, nobody else's differs.)
        undo.files.push(at);
        return Err(failed(&named, e));
    }
    let mut out = json!({"stored": true, "dir": dir, "was_there": false, "bytes": entry.bytes, "sha256": entry.sha256});
    if let Some(old) = damaged.filter(|old| *old != at && old.exists()) {
        out["note"] =
            json!(format!("the entry that was there had a damaged image, which nothing names now: {} can be removed", old.display()));
    }
    Ok(out)
}

/// Clones or copies the installed image to the new file `part`; the SHA-256 of what is there now.
fn copy(v: &AppleChangeView, id: &str, image: &Image, part: &Path, clone: CloneFn) -> Result<String, String> {
    let step = |n: u64| call_step("storing", n, image.bytes, format!("{id}: the installed image into the cache"));
    let read = |e: std::io::Error| format!("{}: {e}", image.path.display());
    let written = |e: std::io::Error| format!("{}: {e}", part.display());
    let changed = || format!("{} changed while it was copied", image.path.display());
    let mut from = File::open(&image.path).map_err(read)?;
    if clone(&from, part).is_ok() {
        let (bytes, sha256) = rf::hash_file_watched(part, &call_canceled, &step)?;
        return if bytes == image.bytes { Ok(sha256) } else { Err(changed()) };
    }
    let need = tooling_apply::runtime_space_needed(Some(image.bytes));
    tooling_apply::check_runtime_space((v.free)(part.parent().unwrap_or(part)), need, "copy into the cache", id)?;
    let mut to = File::create_new(part).map_err(written)?;
    let (mut buf, mut done, mut sums) = (vec![0u8; 4 << 20], 0u64, rf::Hash::default());
    loop {
        if call_canceled() {
            return Err("canceled".into());
        }
        let n = from.read(&mut buf).map_err(read)?;
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > image.bytes {
            return Err(changed());
        }
        to.write_all(&buf[..n]).map_err(written)?;
        sums.add(&buf[..n]);
        step(done);
    }
    if done != image.bytes {
        return Err(changed());
    }
    to.sync_all().map_err(written)?;
    Ok(sums.hex())
}

fn to_bucket(v: &AppleChangeView, cache: &Cache, item: &Item, r: &Value, image: &Image, refused: bool) -> Result<Value, String> {
    let id = item.id();
    let hashed = |n| call_step("storing", n, image.bytes, format!("{id}: hashing the installed image"));
    let (bytes, sha256) = rf::hash_file_watched(&image.path, &call_canceled, &hashed)?;
    if bytes != image.bytes {
        return Err(format!("{} changed while it was read", image.path.display()));
    }
    let entry = Entry { name: entry_name(item, r, &sha256)?, bytes, sha256 };
    // The upload's parts go through a folder of simee's own: the image's isn't written to.
    let scratch = rf::unique_sibling(&v.state.join(rt::DIR).join(".upload"), "tmp");
    fs::create_dir_all(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
    let out = native::fill_bucket(v, cache, item, &image.path, &entry, &scratch, refused);
    let _ = fs::remove_dir_all(&scratch);
    Ok(out)
}
