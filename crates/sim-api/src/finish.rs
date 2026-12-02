//! `device_finish` (#1471): the case color the desktop's 3D view draws a device in, chosen from
//! the finishes its body is sold in or any `#rrggbb`, saved per device under
//! `<state dir>/finish/<device>.json` (private files), which the desktop reads. It changes how the
//! device is drawn, never the device or the frames `screenshot`, a stream or a recording return.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use sim_core::body::{self, Body};
use sim_core::device::DeviceInfo;
use sim_core::finish::{Choice, swatches};
use sim_core::hostfs::OpenOptionsExt as _;
use sim_core::platform::Platform;

use crate::methods::Session;
use crate::params::str_param;

pub const METHODS: &[&str] = &["device_finish"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// Where a device's choice is kept: `<dir>/<device>.json`, one private file each, read by the
/// desktop and written by the API. Here and not in `sim-core`: that crate does no file I/O.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn at(dir: impl Into<PathBuf>) -> Store {
        Store { dir: dir.into() }
    }

    fn file(&self, device: &str) -> Result<PathBuf, String> {
        let ok = !device.is_empty()
            && device.len() <= 128
            && !device.starts_with('.')
            && device.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        if !ok {
            return Err(format!("`{device}` is not a device id"));
        }
        Ok(self.dir.join(format!("{device}.json")))
    }

    pub fn read(&self, device: &str) -> Result<Choice, String> {
        let path = self.file(device)?;
        match std::fs::read(&path) {
            Ok(bytes) => {
                let v: Value = serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
                Choice::parse(v["finish"].as_str().unwrap_or_default())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Choice::Default),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Writes a private file by renaming a temporary one over it. Setting the default removes it.
    pub fn write(&self, device: &str, choice: &Choice) -> Result<(), String> {
        let path = self.file(device)?;
        if *choice == Choice::Default {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
                _ => Ok(()),
            };
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let tmp = self.dir.join(format!(".{device}.{}.tmp", std::process::id()));
        let json = serde_json::to_vec_pretty(&json!({"finish": choice.text()})).map_err(|e| e.to_string())?;
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
        f.write_all(&json).map_err(|e| format!("{}: {e}", tmp.display()))?;
        drop(f);
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// When the device's file last changed, for a cheap poll.
    pub fn modified(&self, device: &str) -> Option<std::time::SystemTime> {
        std::fs::metadata(self.file(device).ok()?).and_then(|m| m.modified()).ok()
    }
}

/// Drops a deleted device's saved 3D look: its finish and its environment.
pub(crate) fn forget(device: &str) {
    if let Some(dir) = crate::state_dir() {
        forget_in(&dir, device);
    }
}

fn forget_in(state: &std::path::Path, device: &str) {
    let _ = Store::at(state.join("finish")).write(device, &Choice::Default);
    let _ = crate::EnvironmentStore::at(state.join("environment")).remove(device);
}

pub(crate) fn store() -> Result<Store, String> {
    crate::state_dir().map(|d| Store::at(d.join("finish"))).ok_or_else(|| "no state directory: set HOME or SIMEE_STATE_DIR".to_owned())
}

pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "device_finish" => {
            let (platform, device) = crate::methods::resolve(s, p)?;
            let named = match str_param(p, "body") {
                Some(id) => Some(body::get(id).ok_or_else(|| format!("no 3D body for device type `{id}`"))?),
                None => None,
            };
            let store = store()?;
            run(&store, &device, named, || device_body(s, platform, &device, p), p)
        }
        other => Err(format!("unknown finish method `{other}`")),
    }
}

/// The 3D body the desktop draws for the device (`sim_core::body::for_listed`, the one rule both
/// use, #1515): an Android device that runs tells its own screen and hinge. Ok(None) for a device
/// with no body; an error when the device can't be read, so its colors can't be checked.
pub(crate) fn device_body(s: &mut Session, platform: Platform, device: &str, p: &Value) -> Result<Option<Arc<Body>>, String> {
    if platform == Platform::Android {
        let d = s.android.backend().device(device)?;
        return body::for_listed(&d.info, || d.body_live());
    }
    let ask = json!({"device": device, "platform": platform, "set": p.get("set")});
    let info = crate::methods::dispatch(s, "info", &ask)?;
    let d: DeviceInfo = serde_json::from_value(info["device"].clone()).map_err(|e| format!("{device}: {e}"))?;
    body::for_listed(&d, || Err(format!("{device}: an iOS device has no AVD")))
}

/// One call against a store; the dispatcher's body, apart from resolving the device. `named` is
/// the `body` parameter's: it lists that body's swatches, but a finish is always checked against
/// the device's own body (`own`, read only when needed), the one it is drawn on. A finish that
/// can't be checked (the device can't be read, or has no 3D body) isn't saved; `default` always is.
pub(crate) fn run(
    store: &Store,
    device: &str,
    named: Option<Arc<Body>>,
    own: impl FnOnce() -> Result<Option<Arc<Body>>, String>,
    p: &Value,
) -> Result<Value, String> {
    let mut own = Some(own);
    let mut checked = None;
    let choice = match str_param(p, "finish") {
        Some(text) => {
            let c = Choice::parse(text)?;
            c.check()?;
            if c != Choice::Default {
                let read = own.take().map_or_else(|| Ok(None), |f| f());
                let b = read
                    .map_err(|e| format!("`{}` isn't saved: {device}'s 3D body can't be checked ({e})", c.text()))?
                    .ok_or_else(|| format!("`{}` isn't saved: {device} has no 3D body to draw a case color on", c.text()))?;
                if let Some(n) = named.as_ref().filter(|n| n.id != b.id) {
                    return Err(format!(
                        "`body` {} isn't {device}'s own 3D body ({}): a finish is checked against the body it is drawn on, so set it without `body`",
                        n.id, b.id
                    ));
                }
                sim_core::finish::resolve(&b, &c)?;
                checked = Some(b);
            }
            store.write(device, &c)?;
            c
        }
        None => store.read(device)?,
    };
    let mut out = json!({"device": device, "finish": choice.text(), "custom": matches!(choice, Choice::Custom(_))});
    // Listing needs no check: a device that can't be read lists nothing.
    let listed = named.or(checked).or_else(|| own.take().and_then(|f| f().ok().flatten()));
    if let Some(b) = listed {
        out["swatches"] = swatches(&b)
            .iter()
            .map(|s| json!({"id": s.id, "label": s.label, "frame": hex(s.frame), "back": hex(s.back)}))
            .collect::<Vec<_>>()
            .into();
    }
    Ok(out)
}

fn hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use sim_core::hostfs::PermissionsExt as _;

    /// A device whose own body is `b`.
    fn of(b: Option<Arc<Body>>) -> impl FnOnce() -> Result<Option<Arc<Body>>, String> {
        move || Ok(b)
    }

    /// An iPhone 17 Pro, sold in cosmic orange.
    fn pro() -> impl FnOnce() -> Result<Option<Arc<Body>>, String> {
        of(body::get("iPhone-17-Pro"))
    }

    fn unread() -> Result<Option<Arc<Body>>, String> {
        Err("its config or system image can't be read".into())
    }

    fn temp(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("simee-finish-api-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Store::at(dir)
    }

    #[test]
    fn reads_default_sets_a_swatch_and_a_custom_color_and_clears() {
        let st = temp("set");
        assert_eq!(run(&st, "A1", None, pro(), &json!({})).expect("read")["finish"], "default");
        let r = run(&st, "A1", None, pro(), &json!({"finish": "Cosmic-Orange"})).expect("set");
        assert_eq!((r["finish"].as_str(), r["custom"].as_bool()), (Some("cosmic-orange"), Some(false)));
        assert_eq!(run(&st, "A1", None, pro(), &json!({})).expect("read")["finish"], "cosmic-orange", "kept");
        let r = run(&st, "A1", None, pro(), &json!({"finish": "#1A2B3C"})).expect("custom");
        assert_eq!((r["finish"].as_str(), r["custom"].as_bool()), (Some("#1a2b3c"), Some(true)));
        assert_eq!(run(&st, "A1", None, pro(), &json!({"finish": "default"})).expect("clear")["finish"], "default");
        assert_eq!(run(&st, "A1", None, pro(), &json!({})).expect("read")["finish"], "default");
    }

    #[test]
    fn bad_finishes_are_refused_and_change_nothing() {
        let st = temp("bad");
        run(&st, "A1", None, pro(), &json!({"finish": "#000000"})).expect("set");
        for bad in ["#12", "mauve-ish"] {
            run(&st, "A1", None, pro(), &json!({"finish": bad})).expect_err(bad);
        }
        let e = run(&st, "A1", None, of(body::get("iPhone-17")), &json!({"finish": "peony"})).expect_err("not offered");
        assert!(e.contains("lavender"), "{e}");
        assert_eq!(run(&st, "A1", None, pro(), &json!({})).expect("read")["finish"], "#000000");
        run(&st, "../x", None, pro(), &json!({})).expect_err("device id");
    }

    #[test]
    fn the_store_keeps_a_choice_privately_and_default_clears_it() {
        let dir = std::env::temp_dir().join(format!("simee-finish-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let st = Store::at(&dir);
        assert_eq!(st.read("A1").expect("none"), Choice::Default);
        st.write("A1", &Choice::Custom([1, 2, 3])).expect("write");
        assert_eq!(st.read("A1").expect("read"), Choice::Custom([1, 2, 3]));
        #[cfg(unix)]
        assert_eq!(std::fs::metadata(dir.join("A1.json")).expect("meta").permissions().mode() & 0o777, 0o600);
        st.write("A1", &Choice::Default).expect("clear");
        assert_eq!(st.read("A1").expect("cleared"), Choice::Default);
        assert!(st.read("../x").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_body_lists_its_swatches() {
        let r = run(&temp("list"), "A1", body::get("pixel_9"), unread, &json!({})).expect("list");
        let ids: Vec<_> = r["swatches"].as_array().expect("swatches").iter().map(|s| s["id"].as_str().expect("id")).collect();
        assert_eq!(ids, ["obsidian", "porcelain", "wintergreen", "peony"]);
        assert_eq!(r["swatches"][0]["frame"], "#2f3033");
    }

    fn listed(platform: &str, ty: &str, image: &str) -> DeviceInfo {
        let sub = if platform == "ios" { "ios" } else { "android" };
        serde_json::from_value(json!({"udid": "U", "name": "n", "state": "Shutdown", "runtime_id": image, "device_type_id": ty,
            "available": true, "platform": platform, "form_factor": "phone", "sub_platform": sub}))
        .expect("device")
    }

    /// A device's own body decides what it may be set to: an iPhone 17 isn't sold in peony.
    #[test]
    fn a_devices_own_body_decides_its_colors() {
        let iphone = body::for_device(&listed("ios", "com.apple.CoreSimulator.SimDeviceType.iPhone-17", "r"), None).expect("a body");
        assert_eq!(iphone.id, "iPhone-17");
        let pixel =
            body::for_device(&listed("android", "pixel_9", "system-images;android-36;google_apis;arm64-v8a"), None).expect("a body");
        assert_eq!(pixel.id, "pixel_9");
        let st = temp("own");
        let e = run(&st, "U", None, of(Some(iphone)), &json!({"finish": "peony"})).expect_err("an iPhone 17 isn't sold in peony");
        assert!(e.contains("lavender"), "{e}");
        assert_eq!(run(&st, "U", None, of(Some(pixel)), &json!({"finish": "peony"})).expect("a Pixel 9 is")["finish"], "peony");
    }

    /// #1500: the body is the one the desktop draws. An AVD with no table row is drawn as a generic
    /// body, which offers the generic colors and not a Pixel's; so does a `pixel_9` AVD running a
    /// custom resolution (the row is its exact screen).
    #[test]
    fn the_body_is_the_one_the_desktop_draws() {
        let image = "system-images;android-36;google_apis;arm64-v8a";
        let st = temp("generic");
        let unlisted = body::for_device(&listed("android", "Medium_Phone_API_36", image), None).expect("a generic body");
        assert!(!unlisted.id.starts_with("pixel_"), "{}", unlisted.id);
        let e = run(&st, "U", None, of(Some(unlisted.clone())), &json!({"finish": "peony"})).expect_err("peony is a Pixel 9's");
        assert!(e.contains("graphite") && e.contains("#rrggbb"), "{e}");
        run(&st, "U", None, of(Some(unlisted)), &json!({"finish": "graphite"})).expect("a generic color");

        let d = listed("android", "pixel_9", image);
        let mut profile = d.kind().expect("kind").image_profile("google_apis");
        profile.width = 777;
        profile.height = 1500;
        let live = body::Live { profile, hinge: None };
        let custom = body::for_device(&d, Some(&live)).expect("a body");
        assert_ne!(custom.id, "pixel_9", "a custom resolution isn't the Pixel 9's screen");
        run(&st, "U", None, of(Some(custom)), &json!({"finish": "peony"})).expect_err("the generic body has no peony");
        // The same AVD not running is its hardware row.
        let row = body::for_device(&d, None).expect("a body");
        assert_eq!(run(&st, "U", None, of(Some(row)), &json!({"finish": "peony"})).expect("the row's color")["finish"], "peony");
    }

    /// #1515: a color that can't be checked against the device's body isn't saved: the device
    /// can't be read, or has no 3D body. Clearing needs no check, and a read lists nothing.
    #[test]
    fn a_finish_that_cannot_be_checked_is_refused() {
        let st = temp("unchecked");
        run(&st, "A1", None, pro(), &json!({"finish": "#000000"})).expect("set");
        for finish in ["peony", "#123456"] {
            let e = run(&st, "A1", None, unread, &json!({"finish": finish})).expect_err("unreadable");
            assert!(e.contains("isn't saved") && e.contains("can't be read"), "{e}");
            let e = run(&st, "A1", None, of(None), &json!({"finish": finish})).expect_err("no body");
            assert!(e.contains("no 3D body"), "{e}");
        }
        let r = run(&st, "A1", None, unread, &json!({})).expect("a read needs no check");
        assert_eq!((r["finish"].as_str(), r.get("swatches")), (Some("#000000"), None), "unchanged, nothing listed");
        run(&st, "A1", None, unread, &json!({"finish": "default"})).expect("clearing needs no check");
        assert_eq!(run(&st, "A1", None, unread, &json!({})).expect("read")["finish"], "default");
    }

    /// #1515: `body` lists another type's colors, but a finish is checked against the device's own
    /// body, the one it is drawn on: naming another body to set one is refused.
    #[test]
    fn body_lists_another_type_but_never_widens_what_a_device_may_be_set_to() {
        let st = temp("named");
        let r = run(&st, "A1", body::get("pixel_9"), pro(), &json!({})).expect("list");
        assert_eq!(r["swatches"][3]["id"], "peony", "the named body's colors");
        let e = run(&st, "A1", body::get("pixel_9"), pro(), &json!({"finish": "peony"})).expect_err("drawn as an iPhone 17 Pro");
        assert!(e.contains("pixel_9") && e.contains("iPhone-17-Pro") && e.contains("without `body`"), "{e}");
        let r = run(&st, "A1", body::get("iPhone-17-Pro"), pro(), &json!({"finish": "cosmic-orange"})).expect("its own body");
        assert_eq!(r["finish"], "cosmic-orange");
        assert_eq!(store_finish(&st, "A1"), "cosmic-orange");
    }

    fn store_finish(st: &Store, device: &str) -> String {
        st.read(device).expect("read").text()
    }

    /// #1515: the session decides the device's body by the listed device alone (running or not),
    /// as the desktop does: a shut-down `pixel_9` AVD at a custom resolution is its row (peony),
    /// the same AVD running is the generic body its screen makes (no peony), and a running AVD
    /// whose config can't be read refuses.
    #[cfg(unix)]
    #[test]
    fn the_session_picks_the_body_by_whether_the_device_runs() {
        let root = std::path::PathBuf::from("/tmp").join(format!("sa-finish-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        android.running_dir = Some(root.join("running"));
        android.create("phone", "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        let config = root.join("avd/phone.avd/config.ini");
        let text = std::fs::read_to_string(&config).expect("config");
        let custom: String = text
            .lines()
            .filter(|l| !["hw.device.name", "hw.lcd.width", "hw.lcd.height"].iter().any(|k| l.starts_with(&format!("{k}="))))
            .map(|l| format!("{l}\n"))
            .chain(["hw.device.name=pixel_9\n".into(), "hw.lcd.width=777\n".into(), "hw.lcd.height=1500\n".into()])
            .collect();
        std::fs::write(&config, custom).expect("custom resolution");
        let mut s = Session::with_android(android.clone());
        let p = json!({"device": "phone", "platform": "android"});
        let off = device_body(&mut s, Platform::Android, "phone", &p).expect("readable").expect("a body");
        assert_eq!(off.id, "pixel_9", "not running: the hardware row");

        let _adb = sim_android::testing::fake_adb(&android);
        let _emulator = sim_android::testing::fake_emulator(&android, "phone");
        let on = device_body(&mut s, Platform::Android, "phone", &p).expect("readable").expect("a body");
        assert_ne!(on.id, "pixel_9", "running: its own 777x1500 screen, not the row");

        std::fs::write(&config, "not = an [avd").expect("garble");
        std::fs::remove_file(root.join("sdk/system-images/android-36/google_apis/arm64-v8a/system.img")).expect("no image");
        let e = device_body(&mut s, Platform::Android, "phone", &p).expect_err("unreadable");
        assert!(e.contains("can't be read"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A deleted device keeps no saved look, and another device's stays.
    #[test]
    fn deleting_a_device_drops_its_finish_and_environment() {
        let dir = std::env::temp_dir().join(format!("simee-finish-forget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (fs, es) = (Store::at(dir.join("finish")), crate::EnvironmentStore::at(dir.join("environment")));
        let env = sim_core::environment::Settings { name: "daylight".into(), ..Default::default() };
        for d in ["A1", "B2"] {
            fs.write(d, &Choice::Custom([1, 2, 3])).expect("finish");
            es.write(d, &env).expect("environment");
        }
        forget_in(&dir, "A1");
        assert_eq!(fs.read("A1").expect("read"), Choice::Default);
        assert!(es.read("A1").expect("read").is_none());
        assert_eq!(fs.read("B2").expect("read"), Choice::Custom([1, 2, 3]));
        assert!(es.read("B2").expect("read").is_some());
        forget_in(&dir, "A1");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
