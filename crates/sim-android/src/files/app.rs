//! One app out of a device and into another (#174): `app_export` and `app_import` over adb.
//!
//! Reaching the files is [`Adb::access`]'s ladder (`run-as` for a debuggable app, then root:
//! adbd's, `su 0`, `adb root` only when the caller allows it); a release app on an image with no
//! root is refused with the reason, since `userdata` is encrypted on the host and nothing else
//! can read it. The app's files cross adb as `tar` (the guest's toybox): out through
//! `exec-out`, in as a temp file the checked [`Adb::write_file`] uploads into the app's own
//! container (so an upload is verified and can't be redirected), unpacked from there. The files the
//! app has are removed after that upload, never before.
//!
//! What goes in a bundle passes [`sim_bundle::app::filter`]: no path or link that leaves the
//! app's files, no caches. An import filters again (the bundle is untrusted), empties the data
//! directory but for the system's `lib`, unpacks as the access it has, and then:
//!
//! - as root, gives every file the destination's own owner (`stat` of the data dir: the uid
//!   differs per device, so the export's is never reused) and relabels the tree with `restorecon`,
//!   so the SELinux context is the policy's for the path, as on the device it came from;
//! - through `run-as`, the files are the app's own as they are made, in the labeled directory.
//!
//! The APKs go in with `adb install-multiple -r`, so Android's own signature check stands.

use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use sim_bundle::app::{self, ANDROID_SKIP, AppInfo, Include, Layout, MAX_PART_BYTES, Part, PartKind, Policy};
use sim_bundle::{AndroidImage, Contents, Device, Identity, Manifest, Options, Reader, Summary};

use super::{Access, Allow, ERR_CAP, Kind, Location, enter, guard, last_line, locate, random_hex};
use crate::apps::{Adb, package_name, shell_quote};

/// Where each part is in the bundle.
const DATA_TAR: &str = "parts/data.tar";
const PREFS_TAR: &str = "parts/prefs.tar";
const EXTERNAL_TAR: &str = "parts/external.tar";
const APK_DIR: &str = "parts/apk";
/// The file an import unpacks from, in the app's own data directory.
const UPLOAD: &str = ".simee-import.tar";

/// A scratch directory on the host, removed when dropped.
struct Stage(PathBuf);

impl Stage {
    fn new(what: &str) -> Result<Stage, String> {
        let dir = std::env::temp_dir().join(format!("simee-app-{what}-{}", random_hex()));
        fs::create_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use sim_core::hostfs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        Ok(Stage(dir))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What an export wrote.
#[derive(Clone, Debug)]
pub struct Exported {
    pub manifest: Manifest,
    pub summary: Summary,
}

/// What an import did.
#[derive(Clone, Debug)]
pub struct Imported {
    pub package: String,
    /// The parts put in (`binary`, `data`, `prefs`, `external`).
    pub applied: Vec<String>,
    /// What wasn't, with why.
    pub skipped: Vec<String>,
    pub installed: bool,
    /// The destination's uid for the app, which every file was given.
    pub uid: Option<u32>,
    pub manifest: Manifest,
}

/// `versionCode` and `versionName` from `dumpsys package`'s text: the first of each.
pub fn parse_version(dump: &str) -> (Option<String>, Option<String>) {
    let field = |key: &str| {
        dump.lines().find_map(|l| {
            let rest = l.trim().strip_prefix(key)?;
            let value = rest.split_whitespace().next()?;
            Some(value.to_owned())
        })
    };
    (field("versionName="), field("versionCode="))
}

/// The APK paths `pm path` lists.
pub fn parse_apk_paths(out: &str) -> Vec<String> {
    out.lines().filter_map(|l| l.trim().strip_prefix("package:")).map(str::to_owned).collect()
}

/// An APK's file name in the bundle: letters, digits and `._-` only, ending in `.apk`.
fn apk_name(path: &str) -> Result<&str, String> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ok = name.ends_with(".apk") && !name.starts_with('.') && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    if ok { Ok(name) } else { Err(format!("an APK named `{name}`, which a bundle can't hold")) }
}

impl Adb {
    /// What [`sim_core::host_app_from::android_command`] asks of `package`, for `host_app {from_device}`.
    pub fn app_look(&self, package: &str) -> Result<sim_core::host_app_from::AndroidApp, String> {
        let package = package_name(package)?;
        let out = self.shell_output(&sim_core::host_app_from::android_command(package), self.deadlines.query)?.1;
        if !sim_core::host_app_from::android_answered(&out) {
            return Err(format!("reading {package} on {}: {}", self.serial, out.trim()));
        }
        Ok(sim_core::host_app_from::android_app(&out, package))
    }

    /// `unzip -l` of the libraries in `apks`, which reads their directories only.
    pub fn apk_libraries(&self, apks: &[String]) -> Result<String, String> {
        let each: Vec<String> = apks.iter().map(|a| format!("unzip -l {} 'lib/*'", shell_quote(a))).collect();
        Ok(self.shell_output(&each.join("; "), self.deadlines.query)?.1)
    }

    /// The size and SHA-256 of each of `apks`, read on the device.
    pub fn apk_hashes(&self, apks: &[String]) -> Result<Vec<sim_core::host_app_from::File>, String> {
        let all = apks.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ");
        let out = self.shell(&format!("stat -c %s {all} && sha256sum {all}"), self.deadlines.install)?;
        sim_core::host_app_from::files(&out, apks)
    }

    /// Writes the `bytes` of the APK at `path` to `to`, a piece at a time: `took` is told each piece's length, and its error
    /// ends the copy.
    pub fn read_apk(
        &self,
        path: &str,
        bytes: u64,
        to: &mut dyn Write,
        took: &mut dyn FnMut(u64) -> Result<(), String>,
    ) -> Result<(), String> {
        const PIECE: u64 = 4 << 20;
        for n in 0..bytes.div_ceil(PIECE) {
            let script = format!("dd if={} bs={PIECE} skip={n} count=1 2>/dev/null", shell_quote(path));
            let piece = self.exec_out(&script, PIECE as usize + ERR_CAP)?;
            let want = PIECE.min(bytes - n * PIECE);
            if piece.len() as u64 != want {
                return Err(format!("{path}: read {} bytes of a piece of {want}: did the app change? Try again", piece.len()));
            }
            to.write_all(&piece).map_err(|e| e.to_string())?;
            took(want)?;
        }
        Ok(())
    }

    fn prop(&self, name: &str) -> String {
        self.shell(&format!("getprop {name}"), self.deadlines.query).map(|t| t.trim().to_owned()).unwrap_or_default()
    }

    /// The app's APKs on the device: `pm path`'s, base first. None when it isn't installed.
    pub(crate) fn apk_paths(&self, package: &str) -> Result<Vec<String>, String> {
        let (ok, text) = self.run(&["shell", &format!("pm path {package}")], self.deadlines.query)?;
        let mut paths = if ok { parse_apk_paths(&text) } else { Vec::new() };
        paths.sort_by_key(|p| (!p.ends_with("/base.apk"), p.clone()));
        Ok(paths)
    }

    /// `loc`'s owner (`uid:gid`), read as `access` does.
    fn owner(&self, access: &Access, loc: &Location) -> Result<(u32, String), String> {
        let out = self.script(access, loc, &format!("{}; stat -c '%u:%g' {}", guard(loc, &loc.path), shell_quote(&loc.root)))?;
        let ids = last_line(&out).to_owned();
        let uid = ids.split(':').next().and_then(|u| u.parse().ok()).ok_or_else(|| format!("{}: unexpected owner `{ids}`", loc.given))?;
        Ok((uid, ids))
    }

    /// `tar` of `loc`'s root (`.`, or `only` under it) as `access` reads it.
    fn tar_out(&self, access: &Access, loc: &Location, only: Option<&str>) -> Result<Vec<u8>, String> {
        let tar = match only {
            None => "tar -cf - .".to_owned(),
            Some(dir) => format!("if [ -d {d} ]; then tar -cf - {d}; fi", d = shell_quote(&format!("./{dir}"))),
        };
        let script = format!("{}; {}; {tar}", guard(loc, &loc.path), enter(&shell_quote(&loc.root)));
        let raw = self.exec_out(&access.wrap(&script), MAX_PART_BYTES as usize + ERR_CAP)?;
        // `only` names a directory the app may not have: the script then prints nothing, which is an
        // empty part, not a failed `tar`.
        if only.is_some() && raw.is_empty() {
            return Ok(raw);
        }
        tar_shaped(raw)
    }

    /// Exports `package` to `to` (a `.tar` file, else a new directory): the parts `include` names
    /// the app has, `device` as the bundle names its source.
    pub fn app_export(
        &self,
        device: Device,
        package: &str,
        include: Include,
        allow: Allow,
        to: &Path,
        opts: &Options,
    ) -> Result<Exported, String> {
        let package = package_name(package)?;
        let apks = self.apk_paths(package)?;
        if apks.is_empty() {
            return Err(format!("{package} isn't installed (`apps` lists what is)"));
        }
        let stage = Stage::new("export")?;
        let mut parts: Vec<Part> = Vec::new();
        let mut disks: Vec<(String, PathBuf)> = Vec::new();
        let mut dropped: Vec<String> = Vec::new();
        let mut access_used = "adb shell".to_owned();
        let mut uid = None;

        // Reach the files first: a refusal there is the answer, before the APKs are copied.
        let data_loc = locate(&format!("data/data/{package}"))?;
        let wants_files = include.data || include.prefs;
        let data_access = if wants_files || include.external { Some(self.access(&data_loc, allow)?) } else { None };
        if let Some(a) = &data_access {
            access_used = match a {
                Access::RunAs(_) => "run-as",
                Access::Root => "root",
                Access::Su => "su",
                Access::Shell => "shell",
            }
            .into();
        }
        if include.binary {
            fs::create_dir(stage.0.join("apk")).map_err(|e| e.to_string())?;
            let (mut bytes, mut names) = (0u64, std::collections::BTreeSet::new());
            for path in &apks {
                let name = apk_name(path)?;
                if !names.insert(name) {
                    return Err(format!("{package} has two APKs named {name}"));
                }
                let data = self.exec_out(&format!("cat {}", shell_quote(path)), MAX_PART_BYTES as usize + ERR_CAP)?;
                bytes += data.len() as u64;
                if bytes > MAX_PART_BYTES {
                    return Err(format!("{package}'s APKs are more than {} MiB, the most one bundle part holds", MAX_PART_BYTES >> 20));
                }
                let file = stage.0.join("apk").join(name);
                fs::write(&file, &data).map_err(|e| format!("{}: {e}", file.display()))?;
                disks.push((format!("{APK_DIR}/{name}"), file));
            }
            parts.push(Part {
                kind: PartKind::Binary,
                path: APK_DIR.into(),
                layout: Layout::Files,
                name: None,
                files: apks.len() as u64,
                bytes,
            });
        }
        let mut pack = |kind: PartKind,
                        name: &str,
                        file: &str,
                        loc: &Location,
                        access: &Access,
                        only: Option<&str>,
                        keep: Option<&[&str]>|
         -> Result<(), String> {
            // `adb exec-out` merges stderr into the stream: a command that failed before `tar` ran
            // answers its message where the archive should be. An app's external dir is also one
            // `run-as` can't always reach (its FUSE mount), which the shell can: ask that too.
            let tried = match self.tar_out(access, loc, only) {
                Err(_) if loc.kind == Kind::External && matches!(access, Access::RunAs(_)) => self.tar_out(&Access::Shell, loc, only),
                other => other,
            };
            let raw = match tried {
                Ok(raw) => raw,
                Err(e) if loc.kind == Kind::External && e.contains("no such container") => {
                    dropped.push(format!("{name}: the app has no external directory"));
                    return Ok(());
                }
                Err(e) => return Err(e),
            };
            let path = stage.0.join(format!("{name}.tar"));
            let out = fs::File::create(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let policy = Policy { keep, skip_top: if loc.kind == Kind::Data { ANDROID_SKIP } else { &[] }, max_bytes: MAX_PART_BYTES };
            let mut out = BufWriter::new(out);
            let done = app::filter(raw.as_slice(), &mut out, &policy).map_err(|e| format!("{name}: {e}"))?;
            out.flush().map_err(|e| format!("{}: {e}", path.display()))?;
            dropped.extend(done.dropped.iter().map(|d| format!("{name}: {d}")));
            parts.push(Part { kind, path: file.into(), layout: Layout::Tar, name: None, files: done.files, bytes: done.bytes });
            disks.push((file.to_owned(), path));
            Ok(())
        };
        if let Some(access) = &data_access {
            if wants_files {
                uid = Some(self.owner(access, &data_loc)?.0);
            }
            if include.data {
                pack(PartKind::Data, "data", DATA_TAR, &data_loc, access, None, None)?;
            } else if include.prefs {
                pack(PartKind::Prefs, "prefs", PREFS_TAR, &data_loc, access, Some("shared_prefs"), Some(&["shared_prefs"]))?;
            }
            if include.external {
                let ext = locate(&format!("sdcard/Android/data/{package}"))?;
                let ext_access = self.access(&ext, allow)?;
                pack(PartKind::External, "external", EXTERNAL_TAR, &ext, &ext_access, None, None)?;
            }
        }
        if parts.is_empty() {
            return Err(format!("nothing to export of {package}: {}", dropped.join("; ")));
        }
        let (version, build) = parse_version(&self.shell(&format!("dumpsys package {package}"), self.deadlines.query).unwrap_or_default());
        let image = AndroidImage {
            api: self.prop("ro.build.version.sdk"),
            tag: String::new(),
            abi: self.prop("ro.product.cpu.abi"),
            revision: String::new(),
            package: String::new(),
            files: Default::default(),
            fingerprint: self.prop("ro.build.fingerprint"),
        };
        let info = AppInfo { id: package.to_owned(), version, build, parts, access: access_used, uid };
        let header = app::manifest(sim_core::platform::Platform::Android, device, Identity::Android(image), info, dropped, Vec::new());
        let contents = Contents { disks, files: Vec::new() };
        let (manifest, summary) = app::export(header, &contents, to, opts).map_err(|e| e.to_string())?;
        Ok(Exported { manifest, summary })
    }

    /// Puts the app bundle `reader` holds into this device: the APKs installed (when the bundle
    /// has them), then each file part unpacked into the app's data (or external) directory,
    /// owned by the destination's uid and relabeled. The app is stopped first.
    pub fn app_import(&self, reader: Reader, allow: Allow) -> Result<Imported, String> {
        let m = reader.manifest().clone();
        let info = app::app_of(&m, sim_core::platform::Platform::Android).map_err(|e| e.to_string())?.clone();
        let package = package_name(&info.id)?.to_owned();
        if let Ok(api) = self.api_level() {
            app::check_api(&m.identity, api).map_err(|e| e.to_string())?;
        }
        // The parts are named by their kind, at the paths this writes: never a path the bundle chooses.
        for part in &info.parts {
            let want = match part.kind {
                PartKind::Binary => (APK_DIR, Layout::Files),
                PartKind::Data => (DATA_TAR, Layout::Tar),
                PartKind::Prefs => (PREFS_TAR, Layout::Tar),
                PartKind::External => (EXTERNAL_TAR, Layout::Tar),
                PartKind::Group => return Err("the bundle has an iOS app group, which an Android device has no place for".into()),
            };
            if (part.path.as_str(), part.layout) != want {
                return Err(format!(
                    "the bundle's {:?} part is at `{}` ({:?}), not where an Android app's is",
                    part.kind, part.path, part.layout
                ));
            }
        }
        let stage = Stage::new("import")?;
        reader.extract(&stage.0).map_err(|e| e.to_string())?;
        let mut applied = Vec::new();
        let mut skipped = Vec::new();
        let mut installed = false;
        if info.part(PartKind::Binary).is_some() {
            let dir = stage.0.join(APK_DIR);
            let mut files: Vec<PathBuf> =
                fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?.flatten().map(|e| e.path()).collect();
            files.sort_by_key(|p| (p.file_name().is_none_or(|n| n != "base.apk"), p.clone()));
            if files.is_empty() {
                return Err("the bundle's binary part holds no APK".into());
            }
            let install = |test_only: bool| -> Result<String, String> {
                let mut args: Vec<String> = vec!["install-multiple".into(), "-r".into()];
                if test_only {
                    args.push("-t".into());
                }
                args.extend(files.iter().map(|f| f.to_string_lossy().into_owned()));
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                Ok(self.run(&refs, self.deadlines.install)?.1)
            };
            let ok = |text: &str| text.lines().any(|l| l.trim() == "Success") && !text.contains("Failure");
            let mut text = install(false)?;
            // A bundle of a debug build holds a `testOnly` APK, which only `-t` installs (older
            // bundles don't say so, hence the retry on exactly that error).
            if text.contains("INSTALL_FAILED_TEST_ONLY") {
                text = install(true)?;
            }
            if !ok(&text) {
                return Err(format!("installing {package}: {}", last_line(&text)));
            }
            installed = true;
            applied.push("binary".to_owned());
        } else if self.apk_paths(&package)?.is_empty() {
            return Err(format!(
                "{package} isn't installed on this device and the bundle has no APK: install it, or export with `include: [\"binary\", ...]`"
            ));
        }
        let wants_files = info.parts.iter().any(|p| p.kind != PartKind::Binary);
        let mut uid = None;
        if wants_files {
            self.terminate(&package)?;
            let data_loc = locate(&format!("data/data/{package}"))?;
            let access = self.access(&data_loc, allow)?;
            let (dest_uid, ids) = self.owner(&access, &data_loc)?;
            uid = Some(dest_uid);
            for part in info.parts.iter().filter(|p| p.kind != PartKind::Binary) {
                let (loc, replace) = match part.kind {
                    PartKind::External => (locate(&format!("sdcard/Android/data/{package}"))?, true),
                    PartKind::Prefs => (data_loc.clone(), false),
                    _ => (data_loc.clone(), true),
                };
                let part_access = if loc.kind == Kind::External { self.access(&loc, allow)? } else { access.clone() };
                let keep: Option<&[&str]> = if part.kind == PartKind::Prefs { Some(&["shared_prefs"]) } else { None };
                let policy = Policy { keep, skip_top: if loc.kind == Kind::Data { ANDROID_SKIP } else { &[] }, max_bytes: MAX_PART_BYTES };
                let source = stage.0.join(&part.path);
                let mut clean = Vec::new();
                let input = fs::File::open(&source).map_err(|e| format!("{}: {e}", source.display()))?;
                let done = app::filter(input, &mut clean, &policy).map_err(|e| e.to_string())?;
                // An archive with no entry is only end blocks, which the guest's toybox `tar` calls
                // "Not tar" (#4523): there is nothing to unpack, so the part is only cleared.
                let empty = done.files + done.dirs + done.symlinks == 0;
                skipped.extend(done.dropped.iter().map(|d| format!("{:?}: {d}", part.kind)));
                let name = format!("{:?}", part.kind).to_lowercase();
                if loc.kind == Kind::External && self.shell(&format!("[ -d {} ]", shell_quote(&loc.root)), self.deadlines.query).is_err() {
                    skipped.push(format!(
                        "{name}: this device has no external directory for the app yet (launch it once), so its files weren't put in"
                    ));
                    continue;
                }
                if empty {
                    if replace {
                        self.clear_container(&loc.root, allow)?;
                    }
                    applied.push(name);
                    continue;
                }
                // Uploaded beside what the app has, which goes only once the device holds the whole
                // archive and can read it (#4963): until then a full disk or a lost adb costs nothing.
                let upload = format!("{}/{UPLOAD}", loc.root.trim_start_matches('/'));
                self.write_file(&upload, &clean, allow)?;
                let restore = part_access.is_root() && loc.kind == Kind::Data;
                let system = if loc.kind == Kind::Data { "! -name lib " } else { "" };
                let clear = if replace {
                    format!("find . -mindepth 1 -maxdepth 1 {system}! -name {UPLOAD} -exec rm -rf {{}} + || exit 1; ")
                } else {
                    String::new()
                };
                let mut script = format!(
                    "{}; {}; o=$(stat -c '%u:%g' .) || exit 1; tar -tf ./{UPLOAD} >/dev/null || {{ rm -f ./{UPLOAD}; exit 1; }}; {clear}tar -xpf ./{UPLOAD}; s=$?; rm -f ./{UPLOAD}; [ $s -eq 0 ] || exit $s",
                    guard(&loc, &loc.root),
                    enter(&shell_quote(&loc.root))
                );
                if restore {
                    // Every file the destination's own, whatever ids the export's headers held.
                    script.push_str(&format!("; chown -h -R {ids} . && restorecon -R ."));
                }
                self.script(&part_access, &loc, &script)?;
                applied.push(name);
            }
        }
        Ok(Imported { package, applied, skipped, installed, uid, manifest: m })
    }
}

/// `raw` when it is a tar stream (whole 512-byte blocks, at least a header and the end blocks),
/// else the error it says: `adb exec-out` has no exit status and merges stderr into the stream, so
/// a failure shows as a short text where the archive should be (#4202).
fn tar_shaped(raw: Vec<u8>) -> Result<Vec<u8>, String> {
    if raw.len() >= 1024 && raw.len().is_multiple_of(512) {
        return Ok(raw);
    }
    let text = String::from_utf8_lossy(&raw);
    let text = text.trim();
    Err(if text.is_empty() { "tar printed nothing".to_owned() } else { last_line(text).to_owned() })
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::fake::{FakeFiles, Root, fake_files_adb};
    use super::*;
    use crate::Android;
    use crate::testing::{FakeEmulator, fake_emulator};

    struct Fixture {
        root: PathBuf,
        adb: Adb,
        fake: FakeFiles,
        _emulator: FakeEmulator,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn fixture(tag: &str, root: Root) -> Fixture {
        let dir = PathBuf::from("/tmp").join(format!("sa-app-{tag}-{}", std::process::id()));
        let image = dir.join("sdk/system-images/android-34/google_apis/arm64-v8a");
        fs::create_dir_all(&image).expect("image dir");
        fs::write(image.join("system.img"), b"s").expect("system.img");
        fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=34\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = Android::new(emu_avd::Env { sdk_root: Some(dir.join("sdk")), avd_home: dir.join("avd") });
        android.running_dir = Some(dir.join("running"));
        android.create("phone", "system-images;android-34;google_apis;arm64-v8a", None).expect("create");
        let fake = fake_files_adb(&android, root);
        let _emulator = fake_emulator(&android, "phone");
        let adb = android.device("phone").expect("device").adb(&android).expect("adb");
        Fixture { root: dir, adb, fake, _emulator }
    }

    const NONE: Allow = Allow { adb_root: false, pm_clear: false, offer_adb_root: true };
    const RELEASE: &str = "com.example.release";

    fn source() -> Device {
        Device { name: "pixel".into(), form_factor: Some("phone".into()) }
    }

    fn incl(items: &[&str]) -> Include {
        let items: Vec<String> = items.iter().map(|s| (*s).to_owned()).collect();
        Include::parse(Some(&items), sim_core::platform::Platform::Android).expect("include")
    }

    fn seed(f: &Fixture) {
        let data = f.fake.on_device("data/user/0/com.example.release");
        fs::create_dir_all(data.join("databases")).expect("dirs");
        fs::write(data.join("databases/app.db"), b"SQLite format 3\0rows").expect("db");
        fs::create_dir_all(data.join("shared_prefs")).expect("prefs");
        fs::write(data.join("shared_prefs/session.xml"), b"<map><string name=\"token\">abc</string></map>").expect("prefs");
        fs::create_dir_all(data.join("cache")).expect("cache");
        fs::write(data.join("cache/big.bin"), [1u8; 64]).expect("cache");
        fs::create_dir_all(data.join("lib")).expect("lib");
        std::os::unix::fs::symlink("/data/app/x/lib/arm64", data.join("files/lib-link")).expect("abs link");
        std::os::unix::fs::symlink("r.txt", data.join("files/alias")).expect("inside link");
        let mode = |p: &str, m: u32| {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(data.join(p), fs::Permissions::from_mode(m)).expect("chmod");
        };
        mode("databases/app.db", 0o640);
        mode("shared_prefs/session.xml", 0o600);
        fs::create_dir_all(f.fake.on_device("sdcard/Android/data/com.example.release/files")).expect("ext");
        fs::write(f.fake.on_device("sdcard/Android/data/com.example.release/files/ext.txt"), b"external").expect("ext");
    }

    /// A tar with a path out of the app, a link out of it and one good file, written by hand so it
    /// needs no particular host `tar`.
    fn forged_tar(_dir: &Path) -> Vec<u8> {
        fn entry(out: &mut Vec<u8>, name: &str, flag: u8, data: &[u8], target: &str) {
            let mut h = [0u8; 512];
            h[..name.len()].copy_from_slice(name.as_bytes());
            h[100..108].copy_from_slice(b"0000644\0");
            h[124..136].copy_from_slice(format!("{:011o}\0", if flag == b'0' { data.len() } else { 0 }).as_bytes());
            h[136..148].copy_from_slice(b"00000000000\0");
            h[156] = flag;
            h[157..157 + target.len()].copy_from_slice(target.as_bytes());
            h[257..265].copy_from_slice(b"ustar\x0000");
            h[148..156].fill(b' ');
            let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
            h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
            out.extend_from_slice(&h);
            if flag == b'0' {
                out.extend_from_slice(data);
                out.extend(std::iter::repeat_n(0u8, (512 - data.len() % 512) % 512));
            }
        }
        let mut out = Vec::new();
        entry(&mut out, "../../com.example.app/files/notes.txt", b'0', b"overwritten", "");
        entry(&mut out, "evil", b'2', b"", "/data/data/com.example.app");
        entry(&mut out, "files/ok.txt", b'0', b"fine", "");
        out.extend_from_slice(&[0u8; 1024]);
        out
    }

    #[test]
    fn a_failure_in_the_tar_stream_is_the_error_not_a_bad_archive() {
        // What `adb exec-out` answers when the command failed before `tar` ran (#4202): its
        // message, which the archive reader called "the archive ends inside a header".
        let msg = b"sh: realpath: /sdcard/Android/data/com.example.app: Permission denied\n".to_vec();
        assert_eq!(tar_shaped(msg), Err("sh: realpath: /sdcard/Android/data/com.example.app: Permission denied".into()));
        assert_eq!(tar_shaped(Vec::new()), Err("tar printed nothing".into()));
        assert!(tar_shaped(vec![0; 1000]).is_err(), "not whole blocks");
        assert_eq!(tar_shaped(vec![0; 10240]).map(|v| v.len()), Ok(10240));
    }

    fn files_of(bundle: &Path) -> Reader {
        Reader::open(bundle).expect("open")
    }

    #[test]
    fn an_apps_binary_data_and_prefs_leave_a_device_with_their_owner_and_mode() {
        let f = fixture("export", Root::Su);
        seed(&f);
        let to = f.root.join("release.tar");
        let ex =
            f.adb.app_export(source(), RELEASE, incl(&["binary", "data", "external"]), NONE, &to, &Options::default()).expect("export");
        let info = ex.manifest.app.expect("app");
        assert_eq!((info.id.as_str(), info.access.as_str(), info.uid), (RELEASE, "su", Some(10123)));
        assert_eq!((info.version.as_deref(), info.build.as_deref()), (Some("1.2.3"), Some("7")));
        let kinds: Vec<PartKind> = info.parts.iter().map(|p| p.kind).collect();
        assert_eq!(kinds, vec![PartKind::Binary, PartKind::Data, PartKind::External]);
        let dropped = ex.manifest.dropped.join("\n");
        assert!(dropped.contains("lib-link") && dropped.contains("isn't inside"), "{dropped}");
        assert!(!dropped.contains("alias"), "a link that stays inside is kept: {dropped}");
        assert!(ex.manifest.secrets.iter().any(|s| s.item == DATA_TAR));

        let stage = Stage::new("test").expect("stage");
        files_of(&to).extract(&stage.0).expect("extract");
        assert_eq!(fs::read(stage.0.join("parts/apk/base.apk")).expect("apk"), b"PK\x03\x04release");
        let tar = fs::read(stage.0.join(DATA_TAR)).expect("data tar");
        let listing = String::from_utf8_lossy(&tar);
        for kept in ["databases/app.db", "shared_prefs/session.xml", "files/r.txt", "files/alias"] {
            assert!(listing.contains(kept), "{kept} in the data tar");
        }
        for left in ["cache/big.bin", "lib-link"] {
            assert!(!listing.contains(left), "{left} stays out");
        }
        // Owner and mode are in the headers: the file's own mode and owner.
        let entries = app::list(tar.as_slice()).expect("list");
        let db = entries.iter().find(|h| h.path == "databases/app.db").expect("db header");
        // (The fake's files belong to the host user, which is what its `tar` writes.)
        let host = std::os::unix::fs::MetadataExt::uid(
            &fs::metadata(f.fake.on_device("data/user/0/com.example.release/databases/app.db")).expect("meta"),
        );
        assert_eq!((db.mode, db.uid), (0o640, u64::from(host)));
        assert!(stage.0.join("parts/external.tar").exists());
    }

    #[test]
    fn a_release_app_on_a_production_image_is_refused_with_the_reason() {
        let f = fixture("refuse", Root::None);
        let to = f.root.join("release.tar");
        let err = f.adb.app_export(source(), RELEASE, incl(&["data"]), NONE, &to, &Options::default()).expect_err("no access");
        assert!(err.contains("isn't debuggable") && err.contains("google_apis"), "{err}");
        assert!(!to.exists(), "nothing written");
        // The binary needs no access to the files.
        f.adb.app_export(source(), RELEASE, incl(&["binary"]), NONE, &to, &Options::default()).expect("binary alone");
        // Prefs of a debuggable app go through run-as.
        let to2 = f.root.join("debuggable.tar");
        f.fake.install_as("com.example.app");
        let ex = f.adb.app_export(source(), "com.example.app", incl(&["prefs"]), NONE, &to2, &Options::default()).expect("run-as");
        assert_eq!(ex.manifest.app.expect("app").access, "run-as");
        let missing = f.adb.app_export(source(), "com.example.nope", incl(&["data"]), NONE, &f.root.join("x.tar"), &Options::default());
        assert!(missing.expect_err("missing").contains("isn't installed"));
    }

    #[test]
    fn prefs_of_an_app_without_shared_prefs_export_as_an_empty_part() {
        let f = fixture("noprefs", Root::Su);
        seed(&f);
        fs::remove_dir_all(f.fake.on_device("data/user/0/com.example.release/shared_prefs")).expect("wipe");
        let to = f.root.join("noprefs.tar");
        f.adb.app_export(source(), RELEASE, incl(&["prefs"]), NONE, &to, &Options::default()).expect("no shared_prefs is an empty part");
    }

    #[test]
    fn an_app_whose_data_is_only_empty_dirs_exports_and_imports() {
        // A never-launched app: its data dir holds `cache` and `code_cache`, both left out (#4523).
        let f = fixture("emptydata", Root::Su);
        let data = f.fake.on_device("data/user/0/com.example.release");
        fs::remove_dir_all(&data).expect("wipe");
        fs::create_dir_all(data.join("cache")).expect("cache");
        fs::create_dir_all(data.join("code_cache")).expect("code_cache");
        let to = f.root.join("empty.tar");
        f.adb.app_export(source(), RELEASE, incl(&["binary", "data"]), NONE, &to, &Options::default()).expect("export");
        let stage = Stage::new("empty-check").expect("stage");
        files_of(&to).extract(&stage.0).expect("extract");
        assert_eq!(fs::read(stage.0.join(DATA_TAR)).expect("data tar").len(), 1024, "a valid archive of nothing");

        fs::remove_dir_all(f.fake.on_device("data/app/~~Ef==")).expect("uninstall");
        f.fake.install_as(RELEASE);
        let done = f.adb.app_import(files_of(&to), NONE).expect("import of an empty data part");
        assert_eq!(done.applied, vec!["binary", "data"]);
    }

    /// #4963: the app's data used to be cleared before the archive was on the device.
    #[test]
    fn a_failed_upload_leaves_the_apps_data_as_it_was() {
        for (tag, root) in [("upfailsu", Root::Su), ("upfailadbd", Root::Adbd)] {
            let f = fixture(tag, root);
            seed(&f);
            let to = f.root.join("release.tar");
            f.adb.app_export(source(), RELEASE, incl(&["data", "external"]), NONE, &to, &Options::default()).expect("export");
            let data = f.fake.on_device("data/user/0/com.example.release");
            let external = f.fake.on_device("sdcard/Android/data/com.example.release/files/ext.txt");
            fs::write(data.join("newer.txt"), b"since the export").expect("newer");
            f.fake.fail_upload();
            f.adb.app_import(files_of(&to), NONE).expect_err("the upload fails");
            assert_eq!(fs::read(data.join("newer.txt")).expect("still there"), b"since the export", "{tag}");
            assert_eq!(fs::read(data.join("databases/app.db")).expect("still there"), b"SQLite format 3\0rows", "{tag}");
            assert_eq!(fs::read(&external).expect("still there"), b"external", "{tag}");
            assert!(!data.join(UPLOAD).exists(), "{tag}: nothing is left of the upload");
        }
    }

    #[test]
    fn an_import_installs_unpacks_and_gives_the_files_the_destinations_owner() {
        let f = fixture("import", Root::Su);
        seed(&f);
        let to = f.root.join("release.tar");
        f.adb.app_export(source(), RELEASE, incl(&["binary", "data"]), NONE, &to, &Options::default()).expect("export");

        // A different device: the app is gone, its uid will be another one's, and stale files are in the way.
        fs::remove_dir_all(f.fake.on_device("data/app/~~Ef==")).expect("uninstall");
        let data = f.fake.on_device("data/user/0/com.example.release");
        fs::remove_dir_all(data.join("databases")).expect("wipe");
        fs::remove_dir_all(data.join("shared_prefs")).expect("wipe");
        fs::write(data.join("stale.txt"), b"old state").expect("stale");
        f.fake.install_as(RELEASE);
        f.fake.set_owner("10200:10200:660");

        let done = f.adb.app_import(files_of(&to), NONE).expect("import");
        assert!(done.installed);
        assert_eq!(done.applied, vec!["binary", "data"]);
        assert_eq!(done.uid, Some(10200));
        assert!(f.fake.calls().iter().any(|c| c.starts_with("install-multiple -r ") && c.ends_with("base.apk")), "{:?}", f.fake.calls());
        assert_eq!(fs::read(data.join("databases/app.db")).expect("db"), b"SQLite format 3\0rows");
        assert_eq!(fs::read(data.join("files/r.txt")).expect("r"), b"release");
        assert!(fs::read_to_string(data.join("shared_prefs/session.xml")).expect("prefs").contains("abc"));
        assert!(!data.join("stale.txt").exists(), "the data directory was emptied first");
        assert!(!data.join(UPLOAD).exists(), "the upload is removed");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(data.join("databases/app.db")).expect("meta").permissions().mode() & 0o777, 0o640);
        // The destination's owner, from its own data directory, over every file; then the policy's labels.
        let chowns = f.fake.chowns();
        assert!(chowns.contains(&"10200:10200 data/user/0/com.example.release/databases/app.db".to_owned()), "{chowns:?}");
        assert!(!chowns.iter().any(|c| c.starts_with("10123")), "the export's uid is never reused: {chowns:?}");
        let labels = f.fake.restorecons();
        assert!(labels.contains(&"data/user/0/com.example.release/databases/app.db".to_owned()), "{labels:?}");
    }

    #[test]
    fn an_import_of_a_test_only_apk_retries_with_t() {
        let f = fixture("testonly", Root::Su);
        seed(&f);
        let to = f.root.join("t.tar");
        f.adb.app_export(source(), RELEASE, incl(&["binary"]), NONE, &to, &Options::default()).expect("export");
        f.fake.install_as(RELEASE);
        f.fake.test_only();
        let done = f.adb.app_import(files_of(&to), NONE).expect("import");
        assert!(done.installed);
        let calls = f.fake.calls();
        let installs: Vec<_> = calls.iter().filter(|c| c.starts_with("install-multiple")).collect();
        assert_eq!(installs.len(), 2, "{calls:?}");
        assert!(installs[0].starts_with("install-multiple -r ") && installs[1].starts_with("install-multiple -r -t "), "{installs:?}");
    }

    #[test]
    fn an_import_of_a_normal_apk_installs_once_without_t() {
        let f = fixture("notestonly", Root::Su);
        seed(&f);
        let to = f.root.join("n.tar");
        f.adb.app_export(source(), RELEASE, incl(&["binary"]), NONE, &to, &Options::default()).expect("export");
        f.fake.install_as(RELEASE);
        f.adb.app_import(files_of(&to), NONE).expect("import");
        let calls = f.fake.calls();
        let installs: Vec<_> = calls.iter().filter(|c| c.starts_with("install-multiple")).collect();
        assert_eq!(installs.len(), 1, "{calls:?}");
        assert!(!installs[0].contains(" -t "), "{installs:?}");
    }

    #[test]
    fn an_import_never_trusts_the_bundles_paths_or_links() {
        let f = fixture("hostile", Root::Su);
        seed(&f);
        // A hand-made bundle: a tar part with a path out of the app, a link out of it and one file.
        let stage = Stage::new("forge").expect("stage");
        let tar = forged_tar(&stage.0);
        let part = stage.0.join("data.tar");
        fs::write(&part, tar).expect("tar");
        let info = AppInfo {
            id: RELEASE.into(),
            version: None,
            build: None,
            parts: vec![Part { kind: PartKind::Data, path: DATA_TAR.into(), layout: Layout::Tar, name: None, files: 1, bytes: 4 }],
            access: "root".into(),
            uid: None,
        };
        let id = Identity::Android(AndroidImage {
            api: "34".into(),
            tag: String::new(),
            abi: "arm64-v8a".into(),
            revision: String::new(),
            package: String::new(),
            files: Default::default(),
            fingerprint: String::new(),
        });
        let header = app::manifest(sim_core::platform::Platform::Android, source(), id, info, Vec::new(), Vec::new());
        let to = f.root.join("forged.tar");
        app::export(header, &Contents { disks: vec![(DATA_TAR.into(), part)], files: Vec::new() }, &to, &Options::default()).expect("pack");
        let done = f.adb.app_import(files_of(&to), NONE).expect("import");
        assert_eq!(done.applied, vec!["data"]);
        let said = done.skipped.join("\n");
        assert!(said.contains("../../com.example.app") && said.contains("evil"), "{said}");
        assert_eq!(
            fs::read(f.fake.on_device("data/user/0/com.example.app/files/notes.txt")).expect("other app"),
            b"hello",
            "another app's file is untouched"
        );
        let data = f.fake.on_device("data/user/0/com.example.release");
        assert_eq!(fs::read(data.join("files/ok.txt")).expect("ok"), b"fine");
        assert!(fs::symlink_metadata(data.join("evil")).is_err(), "no link made");
    }

    #[test]
    fn what_an_import_cant_do_is_refused_before_it_writes() {
        let f = fixture("limits", Root::Su);
        seed(&f);
        let to = f.root.join("data-only.tar");
        f.adb.app_export(source(), RELEASE, incl(&["data"]), NONE, &to, &Options::default()).expect("export");
        // Not installed and no APK in the bundle.
        fs::remove_dir_all(f.fake.on_device("data/app/~~Ef==")).expect("uninstall");
        let err = f.adb.app_import(files_of(&to), NONE).expect_err("not installed");
        assert!(err.contains("isn't installed") && err.contains("binary"), "{err}");
        // A whole-device bundle is not an app.
        assert!(parse_version("nothing").0.is_none());
        assert_eq!(parse_version("  versionCode=5 minSdk=1\n  versionName=2.0-beta\n"), (Some("2.0-beta".into()), Some("5".into())));
        assert_eq!(parse_apk_paths("package:/data/app/a/base.apk\npackage:/data/app/a/split_x.apk\n").len(), 2);
        assert!(apk_name("/data/app/a/base.apk").is_ok());
        assert!(apk_name("/data/app/a/b'c.apk").is_err());
    }
}
