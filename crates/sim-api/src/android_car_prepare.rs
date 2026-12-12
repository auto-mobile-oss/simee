//! `car_prepare {device, dir, abi?, locales?, density?}` (#3354): the host half of getting Android
//! Auto onto a phone. The user supplies a directory of the app's APK splits (nothing is
//! downloaded); the plan picks the ones this phone needs (`sim_core::apk_splits::select`), checks
//! their signer against the copy installed (a stub's key must sign the update, or Android refuses
//! it) and installs them together. Each step is idempotent and answers `applied` or `already-done`,
//! so a second run changes nothing. The steps that need the phone's screen (developer mode, the
//! head unit server) stay with `car_start`'s own checks.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_android::dhu::ANDROID_AUTO;
use sim_android::{Android, Device};
use sim_core::apk_sign::{self, Signing};
use sim_core::apk_splits;

use crate::params::{need_str, str_param, strings};

/// What the plan asks of the phone.
pub(crate) trait Phone {
    /// The ABI the phone runs (`arm64-v8a`).
    fn abi(&self) -> Result<String, String>;
    /// Its density in dpi, as text (`440`).
    fn density(&self) -> Result<String, String>;
    /// Android Auto's `versionName` on the phone, `None` when it isn't installed.
    fn installed_version(&self) -> Result<Option<String>, String>;
    /// The signers of the installed Android Auto.
    fn installed_signing(&self) -> Result<Signing, String>;
    /// Installs `files` as one app; the answer carries the backend that ran.
    fn install(&self, files: &[PathBuf]) -> Result<Value, String>;
}

/// What `car_prepare` was asked, read before any device is touched.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Request {
    pub dir: PathBuf,
    pub abi: Option<String>,
    pub locales: Vec<String>,
    pub density: Option<String>,
}

pub(crate) fn request(p: &Value) -> Result<Request, String> {
    let dir = need_str(p, "dir")?;
    let locales = match p.get("locales") {
        None | Some(Value::Null) => vec!["en-US".to_owned()],
        Some(Value::String(one)) => vec![one.clone()],
        Some(Value::Array(_)) => strings(p, "locales"),
        Some(other) => return Err(format!("`locales` must be a list of language tags, not {other}")),
    };
    let own = |key| str_param(p, key).map(str::to_owned);
    Ok(Request { dir: PathBuf::from(dir), abi: own("abi"), locales, density: own("density") })
}

/// The `.apk` file names in `dir`, sorted.
fn listing(dir: &Path) -> Result<Vec<String>, String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.to_ascii_lowercase().ends_with(".apk"))
        .collect();
    names.sort();
    Ok(names)
}

fn step(name: &str, status: &str, detail: String) -> Value {
    json!({"step": name, "status": status, "detail": detail})
}

/// Runs the plan against `phone`: select, check the signer, install. Fails before any change when
/// a part the phone can't run without is missing or a signer differs.
pub(crate) fn plan(phone: &impl Phone, req: &Request) -> Result<Value, String> {
    let names = listing(&req.dir)?;
    if names.is_empty() {
        return Err(format!(
            "{} holds no .apk files: give `dir` the directory of Android Auto's base APK and its splits",
            req.dir.display()
        ));
    }
    let abi = match &req.abi {
        Some(abi) => abi.clone(),
        None => phone.abi()?,
    };
    let density = match &req.density {
        Some(density) => density.clone(),
        None => phone.density()?,
    };
    let selection = apk_splits::select(&names, &abi, &req.locales, &density);
    if let Some(why) = selection.fatal() {
        return Err(format!("{why} in {} (listed: {})", req.dir.display(), names.join(", ")));
    }
    let files: Vec<PathBuf> = selection.files.iter().map(|f| req.dir.join(f)).collect();
    let base = &files[0];
    let bytes = std::fs::read(base).map_err(|e| format!("{}: {e}", base.display()))?;
    let version = sim_core::install_identity::apk_version_name(&bytes)
        .ok_or_else(|| format!("{} has no readable versionName: is it Android Auto's base APK?", base.display()))?;
    drop(bytes);
    if apk_splits::is_stub(&version) {
        return Err(format!("{} is itself a stub (versionName {version}): give `dir` the full app's APKs", base.display()));
    }
    let installed = phone.installed_version()?;
    let current = installed.as_deref() == Some(version.as_str());
    let mut steps = Vec::new();

    steps.push(match (&installed, current) {
        (_, true) => step("signer", "already-done", format!("version {version} is installed: nothing to compare")),
        (None, _) => step("signer", "already-done", "nothing installed to compare with".to_owned()),
        (Some(was), _) => {
            let stub = apk_splits::is_stub(was);
            let installed_signing = phone.installed_signing()?;
            let candidates = files
                .iter()
                .zip(&selection.files)
                .map(|(path, name)| apk_splits::signing_of_file(path).map(|s| (name.clone(), s)))
                .collect::<Result<Vec<_>, _>>()?;
            apk_splits::same_signer(&installed_signing, &candidates)?;
            let scheme = installed_signing.scheme.unwrap_or("unknown");
            step(
                "signer",
                "applied",
                format!(
                    "{} files signed by the key of the installed {} {was} ({scheme})",
                    candidates.len(),
                    if stub { "stub" } else { "app" }
                ),
            )
        }
    });

    let mut out = json!({"package": ANDROID_AUTO, "version": version, "files": selection.files});
    if current {
        steps.push(step("install-splits", "already-done", format!("{version} is installed")));
    } else {
        let stamp = phone.install(&files)?;
        for key in ["backend_used", "fallback_reason"] {
            if let Some(v) = stamp.get(key) {
                out[key] = v.clone();
            }
        }
        steps.push(step("install-splits", "applied", format!("installed {} files as {version}", files.len())));
    }
    out["missing"] = json!(selection.missing.iter().map(|m| json!({"kind": m.kind.as_str(), "wanted": m.wanted})).collect::<Vec<_>>());
    out["steps"] = json!(steps);
    Ok(out)
}

struct OnDevice<'a> {
    adb: sim_android::apps::Adb,
    android: &'a Android,
    d: &'a Device,
    p: &'a Value,
}

impl OnDevice<'_> {
    fn prop(&self, name: &str) -> Result<String, String> {
        let (ok, text) = self.adb.shell_output(&format!("getprop {name}"), std::time::Duration::from_secs(10))?;
        let text = text.trim();
        if ok && !text.is_empty() { Ok(text.to_owned()) } else { Err(format!("the phone has no {name}: pass `abi` and `density`")) }
    }
}

impl Phone for OnDevice<'_> {
    fn abi(&self) -> Result<String, String> {
        self.prop("ro.product.cpu.abi")
    }

    fn density(&self) -> Result<String, String> {
        self.prop("ro.sf.lcd_density")
    }

    fn installed_version(&self) -> Result<Option<String>, String> {
        self.adb.android_auto_version()
    }

    fn installed_signing(&self) -> Result<Signing, String> {
        let sources = self.adb.app_sources(ANDROID_AUTO)?;
        if let Some(why) = sources.signing_error {
            return Err(format!("couldn't read the installed Android Auto's signing: {why}"));
        }
        let mut signing = sources.signing_block.as_deref().map(apk_sign::signers).unwrap_or_default();
        if signing.certificates.is_empty() {
            signing = apk_sign::v1_signers(&sources.v1_signatures);
        }
        Ok(signing)
    }

    fn install(&self, files: &[PathBuf]) -> Result<Value, String> {
        let options = sim_core::android_install::Options::default();
        let (android, d) = (self.android, self.d);
        crate::backend::run(
            "car_prepare",
            sim_core::platform::Platform::Android,
            self.p,
            &mut (),
            |_| None,
            (
                |_: &mut ()| {
                    let adb = d.adb(android)?;
                    adb.native_client()?;
                    Ok(adb)
                },
                |_: &mut (), adb: sim_android::apps::Adb| adb.install_native(files, &options).map(|()| json!({})),
            ),
            (
                |_: &mut ()| {
                    let adb = d.adb(android)?;
                    adb.binary()?;
                    Ok(adb)
                },
                |_: &mut (), adb: sim_android::apps::Adb| adb.install_stock(files, &options).map(|()| json!({})),
            ),
        )
    }
}

/// Answers `car_prepare` for the running device `d`.
pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let req = request(p)?;
    let phone = OnDevice { adb: d.adb(android)?, android, d, p };
    plan(&phone, &req)
}

#[cfg(test)]
mod car_prepare {
    use std::cell::{Cell, RefCell};

    use sim_core::apk_sign::testing::signed_apk;

    use super::*;

    /// A phone that remembers what was installed.
    struct Fake {
        installed: RefCell<Option<String>>,
        signing: Signing,
        installs: Cell<usize>,
        next_version: String,
    }

    /// The signing block of a v2/v3 APK signed by `key`.
    fn block_of(key: &[u8]) -> Vec<u8> {
        let apk = signed_apk(key);
        let at = apk.len() - 22;
        let cd = u32::from_le_bytes(apk[at + 16..at + 20].try_into().expect("offset")) as usize;
        let len = apk_sign::block_len(&apk[cd - 24..cd]).expect("block") as usize;
        apk[cd - len..cd].to_vec()
    }

    /// An APK whose manifest says `version`, signed by `key`: the block goes before the directory.
    fn signed_with_version(version: &str, key: &[u8]) -> Vec<u8> {
        let mut apk = sim_core::install_identity::testing::apk(ANDROID_AUTO, version);
        let at = apk.len() - 22;
        let cd = u32::from_le_bytes(apk[at + 16..at + 20].try_into().expect("offset")) as usize;
        let block = block_of(key);
        apk.splice(cd..cd, block.iter().copied());
        let at = apk.len() - 22 + 16;
        apk[at..at + 4].copy_from_slice(&((cd + block.len()) as u32).to_le_bytes());
        apk
    }

    impl Fake {
        fn new(installed: Option<&str>, key: &[u8]) -> Fake {
            Fake {
                installed: RefCell::new(installed.map(str::to_owned)),
                signing: apk_sign::signers(&block_of(key)),
                installs: Cell::new(0),
                next_version: String::new(),
            }
        }
    }

    impl Phone for Fake {
        fn abi(&self) -> Result<String, String> {
            Ok("arm64-v8a".into())
        }

        fn density(&self) -> Result<String, String> {
            Ok("440".into())
        }

        fn installed_version(&self) -> Result<Option<String>, String> {
            Ok(self.installed.borrow().clone())
        }

        fn installed_signing(&self) -> Result<Signing, String> {
            Ok(self.signing.clone())
        }

        fn install(&self, files: &[PathBuf]) -> Result<Value, String> {
            assert!(files[0].ends_with("base.apk"));
            self.installs.set(self.installs.get() + 1);
            *self.installed.borrow_mut() = Some(self.next_version.clone());
            Ok(json!({"backend_used": "fake"}))
        }
    }

    /// A bundle directory: a base APK whose manifest says `version`, and the splits, signed with `key`.
    fn bundle(tag: &str, key: &[u8], version: &str) -> (sim_core::scratch::Scratch, Request) {
        let dir = sim_core::scratch::Scratch::short(tag);
        std::fs::write(dir.join("base.apk"), signed_with_version(version, key)).expect("base");
        for name in ["split_config.arm64_v8a.apk", "split_config.en.apk", "split_config.hdpi.apk", "split_config.xhdpi.apk"] {
            std::fs::write(dir.join(name), signed_apk(key)).expect(name);
        }
        let req = Request { dir: dir.to_path_buf(), abi: None, locales: vec!["en-US".into()], density: None };
        (dir, req)
    }

    fn statuses(out: &Value) -> Vec<(String, String)> {
        out["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .map(|s| (s["step"].as_str().expect("step").into(), s["status"].as_str().expect("status").into()))
            .collect()
    }

    #[test]
    fn the_plan_runs_twice_and_the_second_run_is_all_already_done() {
        let (dir, req) = bundle("cp-twice", b"key", "14.3.0");
        let mut phone = Fake::new(Some("14.2.640004-stub"), b"key");
        phone.next_version = "14.3.0".into();
        let first = plan(&phone, &req).expect("first");
        assert_eq!(statuses(&first), [("signer".into(), "applied".into()), ("install-splits".into(), "applied".into())]);
        assert_eq!(first["files"], json!(["base.apk", "split_config.arm64_v8a.apk", "split_config.en.apk", "split_config.xhdpi.apk"]));
        assert_eq!(first["backend_used"], "fake");
        let second = plan(&phone, &req).expect("second");
        assert_eq!(statuses(&second), [("signer".into(), "already-done".into()), ("install-splits".into(), "already-done".into())]);
        assert_eq!(phone.installs.get(), 1, "the second run installs nothing");
        drop(dir);
    }

    #[test]
    fn a_fresh_phone_has_nothing_to_compare_and_installs() {
        let (_dir, req) = bundle("cp-fresh", b"key", "14.3.0");
        let mut phone = Fake::new(None, b"key");
        phone.next_version = "14.3.0".into();
        let out = plan(&phone, &req).expect("fresh");
        assert_eq!(statuses(&out), [("signer".into(), "already-done".into()), ("install-splits".into(), "applied".into())]);
    }

    #[test]
    fn another_key_is_refused_before_anything_installs() {
        let (_dir, req) = bundle("cp-key", b"key-two", "14.3.0");
        let phone = Fake::new(Some("14.2.640004-stub"), b"key-one");
        let err = plan(&phone, &req).expect_err("other key");
        assert!(err.contains("isn't signed by the installed stub's key") && err.contains("base.apk"), "{err}");
        assert_eq!(phone.installs.get(), 0);
    }

    #[test]
    fn a_missing_abi_split_or_a_stub_base_or_no_files_is_refused() {
        let (dir, req) = bundle("cp-abi", b"key", "14.3.0");
        std::fs::remove_file(dir.join("split_config.arm64_v8a.apk")).expect("remove");
        let phone = Fake::new(None, b"key");
        let err = plan(&phone, &req).expect_err("no abi");
        assert!(err.contains("no abi `arm64-v8a`") && err.contains("base.apk"), "{err}");

        let (_stub, req) = bundle("cp-stubbase", b"key", "14.3.0-stub");
        assert!(plan(&phone, &req).expect_err("stub").contains("itself a stub"));

        let empty = sim_core::scratch::Scratch::short("cp-empty");
        let req = Request { dir: empty.to_path_buf(), abi: None, locales: vec![], density: None };
        assert!(plan(&phone, &req).expect_err("empty").contains("holds no .apk files"));
        assert!(plan(&phone, &Request { dir: empty.join("nope"), ..req }).is_err());
    }

    #[test]
    fn the_request_reads_dir_and_locales() {
        assert_eq!(
            request(&json!({"dir": "/x", "locales": ["de", "en-GB"], "abi": "x86_64"})),
            Ok(Request { dir: "/x".into(), abi: Some("x86_64".into()), locales: vec!["de".into(), "en-GB".into()], density: None })
        );
        assert_eq!(request(&json!({"dir": "/x", "locales": "fr"})).expect("one").locales, ["fr"]);
        assert_eq!(request(&json!({"dir": "/x"})).expect("default").locales, ["en-US"]);
        assert!(request(&json!({})).is_err());
        assert!(request(&json!({"dir": "/x", "locales": 3})).expect_err("number").contains("list of language tags"));
    }

    /// The install goes through `backend::run` and the fake adb: stock ran `install-multiple` with
    /// the picked files, and the answer says so.
    #[cfg(unix)]
    #[test]
    fn the_install_runs_through_the_backend_seam() {
        use sim_android::testing::{fake_adb, fake_emulator};

        use crate::methods::{Session, call};

        let root = sim_core::scratch::Scratch::short("cp-seam");
        let image = root.join("sdk/system-images/android-36/google_apis/x86_64");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create("phone", "system-images;android-36;google_apis;x86_64", None).expect("create");
        let adb = fake_adb(&android);
        let _emulator = fake_emulator(&android, "phone");
        adb.android_auto(None);
        let mut s = Session::with_android(android);
        let (bundle, _) = bundle("cp-seam-apks", b"key", "14.3.0");
        let p = json!({"device": "phone", "platform": "android", "dir": bundle.to_string_lossy(), "abi": "arm64-v8a", "density": "xhdpi", "backend": "stock"});
        let out = call(&mut s, "car_prepare", &p).expect("prepare");
        assert_eq!(out["backend_used"], "stock", "{out}");
        assert_eq!(statuses(&out), [("signer".into(), "already-done".into()), ("install-splits".into(), "applied".into())]);
        let calls = adb.calls();
        assert!(
            calls.iter().any(|c| c.starts_with("install-multiple") && c.contains("base.apk") && c.contains("split_config.arm64_v8a.apk")),
            "{calls:?}"
        );
        let err = call(&mut s, "car_prepare", &json!({"device": "phone", "platform": "android"})).expect_err("no dir");
        assert!(err.contains("dir"), "{err}");
    }
}
