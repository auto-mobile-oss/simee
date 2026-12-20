//! The framework a test sees (#4486): an API 35 system image's boot jars, copied out of the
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

use sim_core::dex_critical;
use sim_core::host_art::{self, ApiProfile, Framework};

use crate::{Error, Result};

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

    /// Copies `path` (a file, or a directory with everything in it) to `out`; files that can't be
    /// read (links, special files) are skipped.
    fn copy(&self, path: &str, out: &Path) -> Result<()> {
        if let Ok(names) = self.list(path) {
            std::fs::create_dir_all(out).map_err(Error::io(out))?;
            for name in names {
                self.copy(&format!("{}/{name}", path.trim_end_matches('/')), &out.join(&name))?;
            }
            return Ok(());
        }
        if let Ok(data) = self.read(path) {
            if let Some(dir) = out.parent() {
                std::fs::create_dir_all(dir).map_err(Error::io(dir))?;
            }
            std::fs::write(out, data).map_err(Error::io(out))?;
        }
        Ok(())
    }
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

/// What an extraction was made for: the profile it patched for and the layoutlib it matches.
fn stamp(profile: &ApiProfile) -> String {
    format!("api={} layoutlib={} critical={}\n", profile.api, profile.layoutlib, profile.graphics_native_classes.join(","))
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
/// while it is complete for this profile.
pub fn prepare(image: &Path, layoutlib: &Path, cache: &Path, profile: &ApiProfile) -> Result<Framework> {
    let dir = cache_dir(cache, image, profile.api)?;
    if std::fs::read_to_string(dir.join(DONE)).is_ok_and(|s| s == stamp(profile))
        && let Ok(f) = assemble(&dir, layoutlib, profile)
    {
        return Ok(f);
    }
    let _ = std::fs::remove_dir_all(&dir);
    let tmp = cache.join(format!(".extract-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(Error::io(&tmp))?;
    let made = extract(image, &tmp).and_then(|()| patch_jars(&tmp, profile)).and_then(|()| {
        std::fs::write(tmp.join(DONE), stamp(profile)).map_err(Error::io(&tmp))?;
        std::fs::rename(&tmp, &dir).map_err(Error::io(&dir))
    });
    if made.is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    made?;
    assemble(&dir, layoutlib, profile)
}

/// Copies the image's boot classpath out of it into `out`: `system/framework`, `system/build.prop`,
/// `system/etc/classpaths` and each APEX's `javalib` and `etc/classpaths` under `apex/<name>/`,
/// then writes `bootclasspath.txt`.
fn extract(image: &Path, out: &Path) -> Result<()> {
    let file = File::open(image).map_err(Error::io(image))?;
    let name = image.display().to_string();
    with_fs(&file, &name, |fs| {
        for p in ["/system/framework", "/system/etc/classpaths", "/system/build.prop"] {
            fs.copy(p, &out.join(p.trim_start_matches('/')))?;
        }
        let apexes = fs.list("/system/apex").map_err(|e| Error::Setup(format!("{name}: no /system/apex: {e}")))?;
        for entry in apexes {
            let path = format!("/system/apex/{entry}");
            let base = entry.rsplit_once('.').map_or(entry.as_str(), |(b, _)| b);
            let dest = out.join("apex").join(base);
            if entry.ends_with(".apex") || entry.ends_with(".capex") {
                let bytes = fs.read(&path).map_err(|e| Error::Setup(format!("{name}: {path}: {e}")))?;
                copy_apex(&bytes, &dest, &entry)?;
            } else if fs.list(&path).is_ok() {
                // A flattened APEX: its directory is the payload.
                fs.copy(&format!("{path}/javalib"), &dest.join("javalib"))?;
                fs.copy(&format!("{path}/etc/classpaths"), &dest.join("etc/classpaths"))?;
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

/// Copies an APEX's `javalib` and `etc/classpaths` into `dest`. An APEX is a zip with its payload
/// filesystem as `apex_payload.img`; a compressed one holds the APEX as `original_apex`.
fn copy_apex(bytes: &[u8], dest: &Path, name: &str) -> Result<()> {
    let setup = |what: &str, e: &dyn std::fmt::Display| Error::Setup(format!("{name}: {what}: {e}"));
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| setup("not a zip", &e))?;
    let inner: Vec<u8>;
    let mut payload: Vec<u8> = Vec::new();
    if zip.by_name("apex_payload.img").is_ok() {
        zip.by_name("apex_payload.img").map_err(|e| setup("payload", &e))?.read_to_end(&mut payload).map_err(|e| setup("payload", &e))?;
    } else {
        let mut original = Vec::new();
        zip.by_name("original_apex")
            .map_err(|e| setup("neither apex_payload.img nor original_apex", &e))?
            .read_to_end(&mut original)
            .map_err(|e| setup("original_apex", &e))?;
        inner = original;
        let mut inner_zip = zip::ZipArchive::new(Cursor::new(&inner[..])).map_err(|e| setup("original_apex isn't a zip", &e))?;
        inner_zip
            .by_name("apex_payload.img")
            .map_err(|e| setup("no payload in original_apex", &e))?
            .read_to_end(&mut payload)
            .map_err(|e| setup("payload", &e))?;
    }
    // The payload is a filesystem image: write it where the partition reader can map it.
    std::fs::create_dir_all(dest).map_err(Error::io(dest))?;
    let img = dest.join(".payload.img");
    std::fs::write(&img, &payload).map_err(Error::io(&img))?;
    drop(payload);
    let file = File::open(&img).map_err(Error::io(&img))?;
    let copied = with_fs(&file, name, |fs| {
        fs.copy("/javalib", &dest.join("javalib"))?;
        // Some APEXes (the Wi-Fi one on a user build) have no classpaths: that is fine.
        fs.copy("/etc/classpaths", &dest.join("etc/classpaths"))
    });
    let _ = std::fs::remove_file(&img);
    copied
}

/// The jars of `bootclasspath.txt` the runtime doesn't bring, as (device path, file).
fn image_jars(dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    let list = dir.join("bootclasspath.txt");
    let text = std::fs::read_to_string(&list).map_err(Error::io(&list))?;
    Ok(text
        .lines()
        .filter(|l| !l.is_empty() && !host_art::runtime_has(l))
        .map(|l| (l.to_owned(), host_art::extracted_path(dir, l)))
        .filter(|(_, f)| f.is_file())
        .collect())
}

/// Rewrites each boot jar's dex so the classes layoutlib registers with plain JNI are called that way
/// ([`sim_core::dex_critical`]).
fn patch_jars(dir: &Path, profile: &ApiProfile) -> Result<()> {
    let prefixes = profile.graphics_native_classes;
    for (_, jar) in image_jars(dir)? {
        let bytes = std::fs::read(&jar).map_err(Error::io(&jar))?;
        let mut zin = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| Error::Setup(format!("{}: {e}", jar.display())))?;
        let mut changed = false;
        let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for i in 0..zin.len() {
            let mut entry = zin.by_index(i).map_err(|e| Error::Setup(format!("{}: {e}", jar.display())))?;
            if entry.is_dir() {
                continue;
            }
            let name = entry.name().map_err(|e| Error::Setup(format!("{}: {e}", jar.display())))?.into_owned();
            let mut data = Vec::with_capacity(usize::try_from(entry.size()).unwrap_or(0));
            entry.read_to_end(&mut data).map_err(Error::io(&jar))?;
            if name.ends_with(".dex") {
                let patched = dex_critical::patch(&data, prefixes).map_err(|e| Error::Setup(format!("{}: {name}: {e}", jar.display())))?;
                if let Some(new) = patched.dex {
                    data = new;
                    changed = true;
                }
            }
            // Stored, so ART maps the dex from the file.
            out.start_file(name, zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored))
                .map_err(|e| Error::Setup(format!("{}: {e}", jar.display())))?;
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
    let native_lib = layoutlib.join("data/linux/lib64/libandroid_runtime.so");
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
        assert_eq!(image_id(p, 35), "35-BE2A.250530.026.D1-13717527");
        assert_eq!(image_id("", 35), "35-unknown-0");
        assert_eq!(image_id("ro.build.id=../../x y\n", 35), "35-.._.._x_y-0", "never a path");
        assert_eq!(prop("a=1\nab=2\n", "a").as_deref(), Some("1"));
    }

    #[test]
    fn the_stamp_names_what_the_extraction_was_patched_for() {
        let a = stamp(host_art::api_profile(35).expect("35"));
        assert!(a.starts_with("api=35 layoutlib=15.0.1 critical=android.graphics.Bitmap"), "{a}");
    }

    #[test]
    fn an_assembled_framework_needs_layoutlibs_files_and_says_which_is_missing() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-fw");
        let fw = dir.join("fw");
        std::fs::create_dir_all(fw.join("system/framework")).expect("dirs");
        std::fs::write(fw.join("system/framework/framework.jar"), "j").expect("jar");
        std::fs::write(fw.join("system/build.prop"), "ro.build.id=X\n").expect("prop");
        std::fs::write(
            fw.join("bootclasspath.txt"),
            "/apex/com.android.art/javalib/core-oj.jar\n/system/framework/framework.jar\n/system/framework/gone.jar\n",
        )
        .expect("list");
        let ll = dir.join("ll");
        let profile = host_art::api_profile(35).expect("35");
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
        assert_eq!(names, ["/system/framework/framework.jar"], "the runtime's own libcore and a jar the image lacks are left out");
        assert_eq!(f.icu_data, ll.join("data/icu/icudt75l.dat"));
        std::fs::remove_file(ll.join("data/keyboards/Generic.kcm")).expect("remove");
        assert!(assemble(&fw, &ll, profile).expect_err("no keyboard").to_string().contains("Generic.kcm"));
    }

    #[test]
    fn a_file_that_is_not_an_image_is_refused_with_its_name() {
        let dir = sim_core::scratch::Scratch::new("emu-hostart-fw-bad");
        let img = dir.join("system.img");
        std::fs::write(&img, vec![0u8; 4096]).expect("img");
        let e = cache_dir(&dir, &img, 35).expect_err("not an image").to_string();
        assert!(e.contains("system.img"), "{e}");
    }
}
