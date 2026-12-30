//! The framework a test sees (#4486): a system image's boot jars, copied out of the
//! image, their `@CriticalNative` natives repointed for layoutlib's library, and layoutlib's
//! native runtime, as a [`sim_core::host_art::Framework`] the launcher puts on the boot
//! classpath. `scripts/host-art/extract-framework.sh` and `uncritical.py` did this by hand; this is
//! the same work in one pass, kept per image build so the next run is a directory lookup.
//!
//! The image is read in process (`emu-ext4`: ext4 and EROFS, a GPT disk with `super` or the
//! filesystem itself): `/system/framework`, `/system/build.prop`, `/system/etc/classpaths` and, of
//! each APEX (`.apex`, or a compressed `.capex` holding one), its `javalib` and `etc/classpaths`.
//! The image's boot classpath is read from the `bootclasspath.pb` files, ART's APEX first, as a
//! device does; the runtime keeps its own libcore, ICU and Conscrypt.

use std::fs::File;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sim_core::dex_critical;
use sim_core::host_art::{self, ApiProfile, Framework};

use crate::{Error, Result, lock, mapped};

/// The file that marks an extraction as finished, holding what it was made for.
const DONE: &str = ".complete";

/// A filesystem of an image: an ext4 or EROFS partition, read only.
enum Fs<'a> {
    Ext4(emu_ext4::read::Reader<'a>),
    Erofs(emu_ext4::erofs::Editor<'a>),
}

impl Fs<'_> {
    fn list(&self, path: &str) -> std::io::Result<Vec<String>> {
        match self {
            Fs::Ext4(r) => r.list(path),
            Fs::Erofs(r) => r.list(path),
        }
    }

    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        match self {
            Fs::Ext4(r) => r.read(path),
            Fs::Erofs(r) => r.read(path),
        }
    }

    /// Copies the files of directory `path` whose names end in `suffix` to `out`. A directory the
    /// image lacks has none; an entry that isn't a readable file (a link, a directory) is left out,
    /// and a name that isn't one plain name is refused: `out` is on this host.
    fn copy_files(&self, path: &str, suffix: &str, out: &Path) -> Result<()> {
        let Ok(names) = self.list(path) else { return Ok(()) };
        std::fs::create_dir_all(out).map_err(Error::io(out))?;
        for name in names.iter().filter(|n| n.ends_with(suffix)) {
            if !host_art::is_file_name(name) {
                return Err(Error::Setup(format!("the image's {path} holds a file called {name:?}: not a name this can copy")));
            }
            if let Ok(data) = self.read(&format!("{path}/{name}")) {
                let file = out.join(name);
                std::fs::write(&file, data).map_err(Error::io(&file))?;
            }
        }
        Ok(())
    }
}

/// The most bytes read out of one entry of an APEX or a jar: the largest on an API 36 image is about 150 MB.
const MAX_ENTRY: u64 = 1 << 30;

/// Entry `name` of a zip whole, its size not trusted.
fn read_entry(zip: &mut zip::ZipArchive<Cursor<&[u8]>>, name: &str) -> std::result::Result<Vec<u8>, String> {
    let entry = zip.by_name(name).map_err(|e| format!("{name}: {e}"))?;
    read_bounded(entry, name)
}

fn read_bounded(from: impl Read, name: &str) -> std::result::Result<Vec<u8>, String> {
    let mut data = Vec::new();
    from.take(MAX_ENTRY + 1).read_to_end(&mut data).map_err(|e| format!("{name}: {e}"))?;
    if data.len() as u64 > MAX_ENTRY { Err(format!("{name}: more than {MAX_ENTRY} bytes")) } else { Ok(data) }
}

/// Opens the filesystem at `file`'s system partition (or the whole file, for an APEX payload) and
/// hands it to `f`.
fn with_fs<T>(file: &File, name: &str, f: impl FnOnce(&Fs<'_>) -> Result<T>) -> Result<T> {
    let (off, len) = emu_avd::debug_boot::system_partition(file).map_err(|e| Error::Setup(format!("{name}: {e}")))?;
    let io = |e: std::io::Error| Error::Setup(format!("{name}: {e}"));
    if emu_ext4::erofs::is_erofs(file, off).map_err(io)? {
        // Read only: an empty free range, so nothing could be allocated.
        f(&Fs::Erofs(emu_ext4::erofs::Editor::open(file, off, len, 0..0).map_err(io)?))
    } else {
        f(&Fs::Ext4(emu_ext4::read::Reader::open(file, off, len).map_err(io)?))
    }
}

/// `key=value` of a `build.prop`.
fn prop(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(|v| v.trim().to_owned())
}

/// What the image is called: `<api>-<ro.build.id>-<ro.build.version.incremental>`, one directory
/// per build.
fn image_id(build_prop: &str, api: u32) -> String {
    let clean = |s: String| s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect::<String>();
    format!(
        "{api}-{}-{}",
        clean(prop(build_prop, "ro.build.id").unwrap_or_else(|| "unknown".into())),
        clean(prop(build_prop, "ro.build.version.incremental").unwrap_or_else(|| "0".into()))
    )
}

/// What an extraction was made for: the profile it patched for, the layoutlib it matches, and that ART can map its dex:
/// one made before that (#5610) is made again.
fn stamp(profile: &ApiProfile) -> String {
    let real: Vec<String> = profile.real_critical.iter().map(|(c, m)| format!("{c}.{m}")).collect();
    format!(
        "api={} layoutlib={} dex=mapped critical={} real={}\n",
        profile.api,
        profile.layoutlib,
        rewritten(profile).join(","),
        real.join(",")
    )
}

/// The classes [`patch_jars`] rewrites.
fn rewritten(profile: &ApiProfile) -> Vec<&'static str> {
    [profile.graphics_native_classes, profile.plain_jni_classes, profile.own_native_classes].concat()
}

/// The directory a framework of `image` is kept in under `cache`.
pub fn cache_dir(cache: &Path, image: &Path, api: u32) -> Result<PathBuf> {
    let file = File::open(image).map_err(Error::io(image))?;
    let id = with_fs(&file, &image.display().to_string(), |fs| {
        let text = fs.read("/system/build.prop").map_err(|e| Error::Setup(format!("{}: no /system/build.prop: {e}", image.display())))?;
        Ok(image_id(&String::from_utf8_lossy(&text), api))
    })?;
    Ok(cache.join(id))
}

/// Everything a framework profile needs, ready: the image's boot jars (patched), layoutlib's
/// library, ICU data, keyboard layout and fonts. The extraction is kept under `cache` and reused
/// while it is complete for this profile; one call makes it and the others wait, or stop when
/// `canceled` says so.
pub fn prepare(image: &Path, layoutlib: &Path, cache: &Path, profile: &ApiProfile, canceled: &dyn Fn() -> bool) -> Result<Framework> {
    let dir = cache_dir(cache, image, profile.api)?;
    kept(&dir, profile, canceled, |tmp| extract(image, tmp).and_then(|()| patch_jars(tmp, profile)))?;
    assemble(&dir, layoutlib, profile)
}

/// What [`resources`] takes from the image, by directory and name.
const RESOURCES: [(&str, &str); 5] = [
    ("/system/framework", "framework-res.apk"),
    ("/system/etc/permissions", "platform.xml"),
    ("/system/etc/compatconfig", "framework-platform-compat-config.xml"),
    ("/system/etc/compatconfig", "framework-location-compat-config.xml"),
    ("/system/etc/compatconfig", "icu4j-platform-compat-config.xml"),
];

/// The files beside `framework-res.apk` that a run reads: [`resources`] put them there.
pub fn beside(resources: &Path) -> impl Iterator<Item = PathBuf> {
    RESOURCES[1..].iter().map(|(_, name)| resources.with_file_name(name))
}

/// The image's `framework-res.apk`, the system's own resources, beside the boot jars [`prepare`] keeps: a run of an
/// app needs it, a test doesn't. `platform.xml` is put next to it, which permissions bring others with them, and the changes in
/// behavior each version of Android brought, by the version an app is built for.
pub fn resources(image: &Path, cache: &Path, profile: &ApiProfile, canceled: &dyn Fn() -> bool) -> Result<PathBuf> {
    let dir = cache_dir(cache, image, profile.api)?.join("system/framework");
    let apk = dir.join(RESOURCES[0].1);
    let missing = || RESOURCES.iter().any(|(_, name)| !dir.join(name).is_file());
    if !missing() {
        return Ok(apk);
    }
    let _lock = lock::take(&dir.join(".resources.lock"), EXTRACT_WAIT, &|| {}, canceled)?;
    if !missing() {
        return Ok(apk);
    }
    let tmp = dir.join(".resources");
    let file = File::open(image).map_err(Error::io(image))?;
    let name = image.display().to_string();
    with_fs(&file, &name, |fs| RESOURCES.iter().try_for_each(|(from, file)| fs.copy_files(from, file, &tmp)))?;
    for (from, file) in RESOURCES {
        std::fs::rename(tmp.join(file), dir.join(file)).map_err(|e| Error::Setup(format!("{name}: no {from}/{file}: {e}")))?;
    }
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(apk)
}

/// Whose certificates a phone trusts: a folder in the APEX that has its TLS.
const CERTIFICATES: &str = "com.android.conscrypt";

/// The folder of the certificates the image trusts, beside the boot jars [`prepare`] keeps: only an app with a network needs them.
pub fn certificates(image: &Path, cache: &Path, profile: &ApiProfile, canceled: &dyn Fn() -> bool) -> Result<PathBuf> {
    let apexes = cache_dir(cache, image, profile.api)?.join("apex");
    let dir = apexes.join(CERTIFICATES).join("cacerts");
    if dir.is_dir() {
        return Ok(dir);
    }
    let _lock = lock::take(&apexes.join(".certificates.lock"), EXTRACT_WAIT, &|| {}, canceled)?;
    if dir.is_dir() {
        return Ok(dir);
    }
    // What a killed call left goes: a folder in place is a whole one.
    let tmp = apexes.join(".certificates");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(Error::io(&tmp))?;
    let file = File::open(image).map_err(Error::io(image))?;
    let name = image.display().to_string();
    let made = with_fs(&file, &name, |fs| copy_certificates(fs, &name, &tmp))
        .and_then(|()| std::fs::rename(tmp.join("cacerts"), &dir).map_err(Error::io(&dir)));
    let _ = std::fs::remove_dir_all(&tmp);
    made.map(|()| dir)
}

fn copy_certificates(fs: &Fs<'_>, name: &str, tmp: &Path) -> Result<()> {
    let to = tmp.join("cacerts");
    let apexes = fs.list("/system/apex").map_err(|e| Error::Setup(format!("{name}: no /system/apex: {e}")))?;
    // A vendor's APEX has another file name than the package it is.
    for entry in apexes.iter().filter(|e| e.contains("conscrypt")) {
        let path = format!("/system/apex/{entry}");
        if entry.ends_with(".apex") || entry.ends_with(".capex") {
            let bytes = fs.read(&path).map_err(|e| Error::Setup(format!("{name}: {path}: {e}")))?;
            with_payload(&bytes, tmp, entry, |fs, _| fs.copy_files("/cacerts", ".0", &to))?;
        } else {
            fs.copy_files(&format!("{path}/cacerts"), ".0", &to)?;
        }
    }
    match std::fs::read_dir(&to).map(Iterator::count) {
        Ok(1..) => Ok(()),
        _ => Err(Error::Setup(format!("{name}: no certificates in {CERTIFICATES}"))),
    }
}

/// How long a call waits for another to finish an extraction, which takes seconds.
const EXTRACT_WAIT: Duration = Duration::from_secs(600);

/// Whether `dir` holds a whole extraction for `profile`. Only the cache's own files count: something
/// missing from layoutlib is no reason to remove what another call's process has open.
fn complete(dir: &Path, profile: &ApiProfile) -> bool {
    std::fs::read_to_string(dir.join(DONE)).is_ok_and(|s| s == stamp(profile))
        && dir.join("system/build.prop").is_file()
        && image_jars(dir).is_ok_and(|j| !j.is_empty())
}

/// Leaves a complete extraction at `dir`, made by `make` in a directory beside it unless it is there.
fn kept(dir: &Path, profile: &ApiProfile, canceled: &dyn Fn() -> bool, make: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    if complete(dir, profile) {
        return Ok(());
    }
    let beside = |what: &str| dir.with_file_name(format!(".{what}-{}", dir.file_name().unwrap_or_default().to_string_lossy()));
    let _lock = lock::take(&beside("lock"), EXTRACT_WAIT, &|| {}, canceled)?;
    // The call that had the lock may have made it.
    if complete(dir, profile) {
        return Ok(());
    }
    // One name, since the lock makes one user: what a killed call left goes here too.
    let tmp = beside("extract");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(Error::io(&tmp))?;
    let made = make(&tmp).and_then(|()| {
        std::fs::write(tmp.join(DONE), stamp(profile)).map_err(Error::io(&tmp))?;
        let _ = std::fs::remove_dir_all(dir);
        std::fs::rename(&tmp, dir).map_err(Error::io(dir))
    });
    let _ = std::fs::remove_dir_all(&tmp);
    made
}

/// Copies the image's boot classpath out of it into `out`: `system/framework`, `system/build.prop`,
/// `system/etc/classpaths` and each APEX's `javalib` and `etc/classpaths` under `apex/<name>/`,
/// then writes `bootclasspath.txt`.
fn extract(image: &Path, out: &Path) -> Result<()> {
    let file = File::open(image).map_err(Error::io(image))?;
    let name = image.display().to_string();
    with_fs(&file, &name, |fs| {
        fs.copy_files("/system/framework", ".jar", &out.join("system/framework"))?;
        fs.copy_files("/system/etc/classpaths", ".pb", &out.join("system/etc/classpaths"))?;
        fs.copy_files("/system", "build.prop", &out.join("system"))?;
        let apexes = fs.list("/system/apex").map_err(|e| Error::Setup(format!("{name}: no /system/apex: {e}")))?;
        for entry in apexes {
            let path = format!("/system/apex/{entry}");
            if entry.ends_with(".apex") || entry.ends_with(".capex") {
                let bytes = fs.read(&path).map_err(|e| Error::Setup(format!("{name}: {path}: {e}")))?;
                copy_apex(&bytes, &out.join("apex"), &entry)?;
            } else if let Ok(manifest) = fs.read(&format!("{path}/apex_manifest.pb")) {
                // A flattened APEX: its directory is the payload.
                copy_payload(fs, &path, &manifest, &out.join("apex"), &entry)?;
            }
        }
        Ok(())
    })?;
    let read = |p: PathBuf| std::fs::read(p).ok();
    let art = read(out.join("apex/com.android.art/etc/classpaths/bootclasspath.pb"));
    let system = read(out.join("system/etc/classpaths/bootclasspath.pb"));
    let mut others = Vec::new();
    if let Ok(dirs) = std::fs::read_dir(out.join("apex")) {
        let mut names: Vec<_> = dirs.flatten().map(|d| d.file_name()).collect();
        names.sort();
        for n in names.into_iter().filter(|n| n != "com.android.art") {
            if let Some(b) = read(out.join("apex").join(n).join("etc/classpaths/bootclasspath.pb")) {
                others.push(b);
            }
        }
    }
    let others: Vec<&[u8]> = others.iter().map(Vec::as_slice).collect();
    let jars = host_art::image_boot_jars(art.as_deref(), system.as_deref(), &others);
    if jars.is_empty() {
        return Err(Error::Setup(format!("{name}: no bootclasspath.pb names a boot jar: not an Android system image this can read")));
    }
    std::fs::write(out.join("bootclasspath.txt"), jars.join("\n") + "\n").map_err(Error::io(out))
}

/// Copies `javalib` and `etc/classpaths` of an APEX's payload at `root` of `fs` into
/// `apexes/<name>`, the name its manifest gives it.
fn copy_payload(fs: &Fs<'_>, root: &str, manifest: &[u8], apexes: &Path, file: &str) -> Result<()> {
    let name = host_art::apex_name(manifest).ok_or_else(|| Error::Setup(format!("{file}: its apex_manifest.pb names no package")))?;
    let dest = apexes.join(name);
    fs.copy_files(&format!("{root}/javalib"), ".jar", &dest.join("javalib"))?;
    // Some APEXes (the Wi-Fi one on a user build) have no classpaths: that is fine.
    fs.copy_files(&format!("{root}/etc/classpaths"), ".pb", &dest.join("etc/classpaths"))
}

/// Copies an APEX's `javalib` and `etc/classpaths` under `apexes`.
fn copy_apex(bytes: &[u8], apexes: &Path, file: &str) -> Result<()> {
    with_payload(bytes, apexes, file, |fs, manifest| copy_payload(fs, "", manifest, apexes, file))
}

/// Gives `f` an APEX's payload and its manifest; the payload is a file in `scratch` meanwhile. An APEX is a zip with its payload
/// filesystem as `apex_payload.img` and its manifest beside it; a compressed one holds the APEX as
/// `original_apex`.
fn with_payload(bytes: &[u8], scratch: &Path, file: &str, f: impl FnOnce(&Fs<'_>, &[u8]) -> Result<()>) -> Result<()> {
    let setup = |e: String| Error::Setup(format!("{file}: {e}"));
    let open = |b| zip::ZipArchive::new(Cursor::new(b)).map_err(|e| setup(format!("not a zip: {e}")));
    let original: Vec<u8>;
    let mut zip = open(bytes)?;
    if zip.index_for_name("original_apex").is_some() {
        original = read_entry(&mut zip, "original_apex").map_err(setup)?;
        zip = open(&original)?;
    }
    let manifest = read_entry(&mut zip, "apex_manifest.pb").map_err(setup)?;
    let payload = read_entry(&mut zip, "apex_payload.img").map_err(setup)?;
    // The payload is a filesystem image: write it where the partition reader can map it.
    std::fs::create_dir_all(scratch).map_err(Error::io(scratch))?;
    let img = scratch.join(".payload.img");
    std::fs::write(&img, &payload).map_err(Error::io(&img))?;
    drop(payload);
    let done = File::open(&img).map_err(Error::io(&img)).and_then(|image| with_fs(&image, file, |fs| f(fs, &manifest)));
    let _ = std::fs::remove_file(&img);
    done
}

/// The jars of `bootclasspath.txt` the runtime doesn't bring, as (device path, file). One the
/// extraction lacks is an error: a framework with a jar missing fails later and says less.
fn image_jars(dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    let list = dir.join("bootclasspath.txt");
    let text = std::fs::read_to_string(&list).map_err(Error::io(&list))?;
    let jars: Vec<(String, PathBuf)> = text
        .lines()
        .filter(|l| !l.is_empty() && !host_art::runtime_has(l))
        .map(|l| (l.to_owned(), host_art::extracted_path(dir, l)))
        .collect();
    let gone: Vec<&str> = jars.iter().filter(|(_, f)| !f.is_file()).map(|(d, _)| d.as_str()).collect();
    if gone.is_empty() {
        Ok(jars)
    } else {
        Err(Error::Setup(format!("the image names boot jars this didn't find in it: {}", gone.join(", "))))
    }
}

/// Rewrites each boot jar so ART can map its dex, and so the classes layoutlib registers with plain JNI are called that way
/// ([`sim_core::dex_critical`]).
fn patch_jars(dir: &Path, profile: &ApiProfile) -> Result<()> {
    let prefixes = rewritten(profile);
    for (_, jar) in image_jars(dir)? {
        let bytes = std::fs::read(&jar).map_err(Error::io(&jar))?;
        let mut zin = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| Error::Setup(format!("{}: {e}", jar.display())))?;
        // Stored and aligned, so ART maps the dex from the file: an image's own are stored on any address.
        let mut changed = !mapped::mappable(&mut zin);
        let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for i in 0..zin.len() {
            let entry = zin.by_index(i).map_err(|e| Error::Setup(format!("{}: {e}", jar.display())))?;
            if entry.is_dir() {
                continue;
            }
            let name = entry.name().map_err(|e| Error::Setup(format!("{}: {e}", jar.display())))?.into_owned();
            let mut data = read_bounded(entry, &name).map_err(|e| Error::Setup(format!("{}: {e}", jar.display())))?;
            if name.ends_with(".dex") {
                let patched = dex_critical::patch(&data, &prefixes, profile.real_critical)
                    .map_err(|e| Error::Setup(format!("{}: {name}: {e}", jar.display())))?;
                if let Some(new) = patched.dex {
                    data = new;
                    changed = true;
                }
            }
            out.start_file(name, mapped::stored()).map_err(|e| Error::Setup(format!("{}: {e}", jar.display())))?;
            out.write_all(&data).map_err(Error::io(&jar))?;
        }
        if changed {
            let done = out.finish().map_err(|e| Error::Setup(format!("{}: {e}", jar.display())))?.into_inner();
            std::fs::write(&jar, done).map_err(Error::io(&jar))?;
        }
    }
    Ok(())
}

/// The finished framework from an extraction `dir` and layoutlib's directory.
fn assemble(dir: &Path, layoutlib: &Path, profile: &ApiProfile) -> Result<Framework> {
    let boot_jars = image_jars(dir)?;
    if boot_jars.is_empty() {
        return Err(Error::Setup(format!("{}: no boot jars", dir.display())));
    }
    let native_lib = layoutlib.join(profile.native_lib);
    let icu_dir = layoutlib.join("data/icu");
    let icu_data = std::fs::read_dir(&icu_dir)
        .map_err(Error::io(&icu_dir))?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "dat"))
        .ok_or_else(|| Error::Setup(format!("{}: no ICU data", icu_dir.display())))?;
    let keyboard = layoutlib.join("data/keyboards/Generic.kcm");
    let fonts = layoutlib.join("data/fonts");
    for p in [&native_lib, &keyboard, &fonts.join("font_fallback.xml"), &dir.join("system/build.prop")] {
        if !p.is_file() {
            return Err(Error::Setup(format!("{} is missing", p.display())));
        }
    }
    Ok(Framework { boot_jars, native_lib, icu_data, keyboard, build_prop: dir.join("system/build.prop"), fonts, profile: *profile })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_is_named_for_its_api_and_build() {
        let p = "ro.build.id=BE2A.250530.026.D1\nro.build.version.incremental=13717527\nro.x=1\n";
        assert_eq!(image_id(p, 36), "36-BE2A.250530.026.D1-13717527");
        assert_eq!(image_id("", 36), "36-unknown-0");
        assert_eq!(image_id("ro.build.id=../../x y\n", 36), "36-.._.._x_y-0", "never a path");
        assert_eq!(prop("a=1\nab=2\n", "a").as_deref(), Some("1"));
    }

    #[test]
    fn two_calls_make_one_extraction_and_neither_removes_the_others() {
        let cache = sim_core::scratch::Scratch::new("emu-hostart-kept");
        let (dir, profile) = (cache.join("36-X-1"), host_art::LINUX_X86_64.api_profile(36).expect("36"));
        let made = std::sync::atomic::AtomicU32::new(0);
        let make = |tmp: &Path| {
            made.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(300));
            std::fs::create_dir_all(tmp.join("system/framework")).expect("dir");
            for (f, text) in [
                ("system/framework/framework.jar", "x"),
                ("system/build.prop", "a=1"),
                ("bootclasspath.txt", "/system/framework/framework.jar\n"),
            ] {
                std::fs::write(tmp.join(f), text).expect("file");
            }
            Ok(())
        };
        std::thread::scope(|s| {
            for _ in 0..3 {
                s.spawn(|| {
                    kept(&dir, profile, &|| false, make).expect("kept");
                    assert!(complete(&dir, profile));
                });
            }
        });
        assert_eq!(made.load(std::sync::atomic::Ordering::SeqCst), 1);
        // One that lost a jar is made again.
        std::fs::remove_file(dir.join("system/framework/framework.jar")).expect("remove");
        kept(&dir, profile, &|| false, make).expect("kept");
        assert!(complete(&dir, profile) && made.load(std::sync::atomic::Ordering::SeqCst) == 2);
    }

    #[test]
    fn the_stamp_names_what_the_extraction_was_patched_for() {
        let a = stamp(host_art::LINUX_X86_64.api_profile(36).expect("36"));
        assert!(a.starts_with("api=36 layoutlib=16.0.1 dex=mapped critical=android.graphics.Bitmap"), "{a}");
        assert!(a.contains(",android.view.MotionEvent,") && a.ends_with(",android.os.Trace real=\n"), "{a}");
    }

    #[test]
    fn an_assembled_framework_needs_layoutlibs_files_and_says_which_is_missing() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-fw");
        let fw = dir.join("fw");
        std::fs::create_dir_all(fw.join("system/framework")).expect("dirs");
        std::fs::write(fw.join("system/framework/framework.jar"), "j").expect("jar");
        std::fs::write(fw.join("system/build.prop"), "ro.build.id=X\n").expect("prop");
        std::fs::write(fw.join("bootclasspath.txt"), "/apex/com.android.art/javalib/core-oj.jar\n/system/framework/framework.jar\n")
            .expect("list");
        let ll = dir.join("ll");
        let profile = host_art::LINUX_X86_64.api_profile(36).expect("36");
        let e = assemble(&fw, &ll, profile).expect_err("no layoutlib").to_string();
        assert!(e.contains("data/icu") || e.contains("ICU"), "{e}");
        for (p, text) in [
            ("data/linux/lib64/libandroid_runtime.so", "so"),
            ("data/icu/icudt75l.dat", "icu"),
            ("data/keyboards/Generic.kcm", "k"),
            ("data/fonts/font_fallback.xml", "x"),
        ] {
            std::fs::create_dir_all(ll.join(p).parent().expect("parent")).expect("dirs");
            std::fs::write(ll.join(p), text).expect("file");
        }
        let f = assemble(&fw, &ll, profile).expect("whole");
        let names: Vec<&str> = f.boot_jars.iter().map(|(d, _)| d.as_str()).collect();
        assert_eq!(names, ["/system/framework/framework.jar"], "the runtime's own libcore is left out");
        assert_eq!(f.icu_data, ll.join("data/icu/icudt75l.dat"));
        std::fs::write(fw.join("bootclasspath.txt"), "/system/framework/framework.jar\n/system/framework/gone.jar\n").expect("list");
        assert!(assemble(&fw, &ll, profile).expect_err("a jar short").to_string().contains("/system/framework/gone.jar"));
        std::fs::write(fw.join("bootclasspath.txt"), "/system/framework/framework.jar\n").expect("list");
        std::fs::remove_file(ll.join("data/keyboards/Generic.kcm")).expect("remove");
        assert!(assemble(&fw, &ll, profile).expect_err("no keyboard").to_string().contains("Generic.kcm"));
    }

    #[test]
    fn a_file_that_is_not_an_image_is_refused_with_its_name() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-fw-bad");
        let img = dir.join("system.img");
        std::fs::write(&img, vec![0u8; 4096]).expect("img");
        let e = cache_dir(&dir, &img, 36).expect_err("not an image").to_string();
        assert!(e.contains("system.img"), "{e}");
    }

    #[test]
    fn a_zip_entry_is_read_no_further_than_its_bound() {
        assert!(read_bounded(std::io::repeat(0).take(10), "small").is_ok_and(|d| d.len() == 10));
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("x", zip::write::SimpleFileOptions::default()).expect("start");
        let bytes = zip.finish().expect("zip").into_inner();
        let dir = sim_core::scratch::Scratch::new("emu-hostart-apex");
        let e = copy_apex(&bytes, &dir, "bad.apex").expect_err("no payload").to_string();
        assert!(e.contains("bad.apex") && e.contains("apex_manifest.pb"), "{e}");
        assert!(copy_apex(b"nope", &dir, "bad.apex").is_err());
    }

    /// Against a real API 36 `system.img` (any CPU: only its jars are read):
    /// `SIMEE_HOSTART_IMAGE=<system.img> cargo nextest run -p simee-emu-hostart --run-ignored all real_image`.
    #[test]
    #[ignore = "needs SIMEE_HOSTART_IMAGE, an API 36 system.img"]
    fn a_real_image_gives_its_whole_boot_classpath() {
        let Ok(image) = std::env::var("SIMEE_HOSTART_IMAGE") else { return eprintln!("skipped: set SIMEE_HOSTART_IMAGE") };
        let dir = sim_core::scratch::Scratch::new("emu-hostart-image");
        extract(Path::new(&image), &dir).expect("extracts");
        patch_jars(&dir, host_art::LINUX_X86_64.api_profile(36).expect("36")).expect("patches");
        let jars = image_jars(&dir).expect("every jar is there");
        for (_, jar) in &jars {
            let mut zip = zip::ZipArchive::new(File::open(jar).expect("jar")).expect("zip");
            assert!(mapped::mappable(&mut zip), "{}", jar.display());
        }
        assert!(jars.len() > 30 && jars.iter().any(|(d, _)| d == "/system/framework/framework.jar"), "{jars:#?}");
    }
}
