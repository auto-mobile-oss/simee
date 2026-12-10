//! `thumbnail` (#1351): a device's last frame at low resolution, kept on disk so a device that is
//! shut down still shows what it last looked like (the desktop's grid; any client). The policy,
//! the downscale and the paths are `sim_core::thumbnail`'s; this module reads and writes the files
//! and captures the screen.
//!
//! Where it is kept: an Android device's in simee's own directory beside its AVD
//! (`<avd>/simee/thumbnail.png`), an iOS device's in simee's state directory
//! (`thumbnails/<UDID>.png`). A PNG at most `max_size` (240) pixels on its long side; the file's
//! modification time is when it was captured. Written to a temporary file and renamed over the
//! old one, so a reader never sees half a file.
//!
//! A refresh captures only a device that is running: it never boots one, and on a parked
//! simulator it reads the display's surface as `screenshot` does, leaving it parked (the method is
//! among `sim_core::park`'s host-answered reads). `shutdown` keeps the last frame first
//! ([`keep_last`]); `erase` and `delete` remove the file ([`forget`]): it showed what they wipe.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sim_core::device::{DeviceState, Selection, select};
use sim_core::frame::Frame;
use sim_core::platform::Platform;
use sim_core::thumbnail as thumb;

use crate::Session;
use crate::params::{opt_bool, png_result};

pub(crate) fn is_method(method: &str) -> bool {
    method == "thumbnail"
}

/// The device a call names: its platform and id, where its thumbnail lives, and whether it runs.
struct Target {
    platform: Platform,
    udid: String,
    path: Option<PathBuf>,
    live: bool,
}

fn target(s: &mut Session, p: &Value) -> Result<Target, String> {
    let (platform, udid) = crate::methods::resolve(s, p)?;
    match platform {
        Platform::Android => {
            let d = s.android.backend().device(&udid)?;
            Ok(Target { platform, path: d.state_dir().map(|dir| thumb::android_path(&dir)), live: d.running.is_some(), udid: d.info.udid })
        }
        Platform::Ios => {
            // `resolve` hands an iOS query back as written (`booted`, a name): select it here.
            let infos = crate::ios::selection_infos(&mut s.ios)?;
            let d = match select(&infos, &udid) {
                Selection::One(i) => &infos[i],
                Selection::None => return Err(format!("no device matches `{udid}`")),
                Selection::Ambiguous => return Err(format!("`{udid}` matches several devices; use a UDID or `platform`")),
            };
            let path = crate::state_dir().and_then(|dir| thumb::ios_path(&dir, &d.udid));
            Ok(Target { platform, path, live: d.state == DeviceState::Booted, udid: d.udid.clone() })
        }
    }
}

/// The long side asked for: `max_size`, 240 by default, 16 to 1024.
fn long_edge(p: &Value) -> Result<u32, String> {
    match p.get("max_size") {
        None | Some(Value::Null) => Ok(thumb::LONG_EDGE),
        Some(v) => match v.as_u64() {
            Some(n @ 16..=1024) => Ok(n as u32),
            _ => Err(format!("`max_size` must be a whole number from 16 to 1024, not {v}")),
        },
    }
}

/// The running device's screen as a thumbnail.
fn capture(s: &mut Session, t: &Target, long: u32) -> Result<Frame, String> {
    match t.platform {
        Platform::Android => s.android.backend().device(&t.udid)?.thumbnail(long),
        Platform::Ios => {
            let shot = crate::ios::call(&mut s.ios, "screenshot", &json!({"device": t.udid, "max_size": long}))?;
            let png = shot["png"].as_str().ok_or("the screenshot had no PNG")?;
            let png = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, png).map_err(|e| e.to_string())?;
            Ok(thumb::shrink(&sim_core::frame::decode_png(&png)?, long))
        }
    }
}

/// Writes `frame` to `path` as a PNG: a temporary file beside it, renamed over the old one. A
/// device's screen can hold anything (a password, a one-time code, a chat), so the file is the
/// user's alone (0600), and so is its directory (0700, a wider one of the user's own tightened):
/// the modes `emu_avd::private` gives everything in `<avd>/simee/`, emu's logs and frame rings.
pub(crate) fn save(path: &Path, frame: &Frame) -> Result<(), String> {
    use sim_core::hostfs::OpenOptionsExt as _;
    use std::io::Write as _;
    let png = sim_core::frame::encode_png(frame)?;
    let dir = path.parent().ok_or_else(|| format!("{}: no directory", path.display()))?;
    emu_avd::private::private_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".{}.{}.tmp", path.file_name().and_then(|n| n.to_str()).unwrap_or("thumbnail"), std::process::id()));
    // A leftover from a run that died keeps its mode: made afresh, so 0600 applies.
    let _ = std::fs::remove_file(&tmp);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(emu_avd::private::FILE_MODE)
        .open(&tmp)
        .and_then(|mut f| f.write_all(&png))
        .and_then(|()| std::fs::rename(&tmp, path));
    written.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// The thumbnail kept at `path` and when it was captured (unix ms); `None` when there is none.
pub(crate) fn load(path: &Path) -> Result<Option<(Vec<u8>, u64)>, String> {
    let png = match std::fs::read(path) {
        Ok(png) => png,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let at = std::fs::metadata(path).and_then(|m| m.modified()).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Some((png, unix_ms(at))))
}

fn unix_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// `thumbnail`'s options: `refresh` (false) and the long side ([`long_edge`]).
pub(crate) fn options(p: &Value) -> Result<(bool, u32), String> {
    Ok((opt_bool(p, "refresh")?.unwrap_or(false), long_edge(p)?))
}

/// `thumbnail`: the kept frame, captured first when the device runs and `refresh` asks for a new
/// one or none was kept yet ([`thumb::captures`]).
pub(crate) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let (refresh, long) = options(p)?;
    let t = target(s, p)?;
    let path = t.path.clone().ok_or_else(|| format!("{}: nowhere to keep its thumbnail (no state directory)", t.udid))?;
    let mut refreshed = false;
    let mut refresh_error = None;
    if refresh && !t.live {
        refresh_error = Some(format!("{} isn't running: the kept frame, never a boot", t.udid));
    } else if thumb::captures(refresh, t.live, path.is_file()) {
        match capture(s, &t, long).and_then(|f| save(&path, &f)) {
            Ok(()) => refreshed = true,
            Err(e) => refresh_error = Some(e),
        }
    }
    let now = unix_ms(SystemTime::now());
    let mut r = match load(&path)? {
        Some((png, at)) => {
            let (w, h) = sim_core::frame::png_size(&png).ok_or_else(|| format!("{} isn't a PNG", path.display()))?;
            let mut r = png_result(w, h, png, p)?;
            r["captured_ms"] = json!(at);
            r["age_ms"] = json!(now.saturating_sub(at));
            r["label"] = json!(thumb::age_label(Some(at), now));
            r
        }
        None => json!({"captured_ms": null, "label": thumb::age_label(None, now)}),
    };
    r["device"] = json!(t.udid);
    r["platform"] = json!(t.platform);
    r["refreshed"] = json!(refreshed);
    r["running"] = json!(t.live);
    if let Some(e) = refresh_error {
        r["refresh_error"] = json!(e);
    }
    Ok(r)
}

/// Before a `shutdown`: the running device's last frame kept, so it still shows once it's off.
/// Best effort: a capture that fails keeps the thumbnail there was, and never stops the shutdown.
pub(crate) fn keep_last(s: &mut Session, p: &Value) {
    let Ok(t) = target(s, p) else { return };
    let Some(path) = t.path.clone().filter(|_| t.live) else { return };
    if let Ok(frame) = capture(s, &t, thumb::LONG_EDGE) {
        let _ = save(&path, &frame);
    }
}

/// A device's thumbnail file, to remove once it's erased or deleted.
pub(crate) fn file_of(s: &mut Session, p: &Value) -> Option<PathBuf> {
    target(s, p).ok().and_then(|t| t.path)
}

/// Removes an erased or deleted device's thumbnail, if it had one.
pub(crate) fn forget(path: Option<PathBuf>) {
    if let Some(path) = path {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> sim_core::scratch::Scratch {
        sim_core::scratch::Scratch::new(&format!("simee-thumb-{tag}"))
    }

    #[test]
    fn a_saved_thumbnail_loads_back_with_its_time() {
        let dir = tmp("save");
        let path = dir.join("simee").join(thumb::FILE);
        assert_eq!(load(&path), Ok(None), "none yet");
        let frame = Frame { width: 2, height: 1, rgba: vec![1, 2, 3, 255, 4, 5, 6, 255] };
        let before = unix_ms(SystemTime::now()).saturating_sub(2_000);
        save(&path, &frame).expect("save");
        let (png, at) = load(&path).expect("read").expect("kept");
        assert_eq!(sim_core::frame::decode_png(&png), Ok(frame));
        assert!(at >= before, "captured now: {at} vs {before}");
        // Replaced in place, and no temporary file left beside it.
        save(&path, &Frame { width: 1, height: 1, rgba: vec![0, 0, 0, 255] }).expect("again");
        let names: Vec<_> = std::fs::read_dir(path.parent().expect("dir")).expect("list").flatten().map(|e| e.file_name()).collect();
        assert_eq!(names, [std::ffi::OsString::from(thumb::FILE)]);
        // A screen can hold a password: the user's alone, and the directory made for it too.
        use sim_core::hostfs::PermissionsExt as _;
        let mode = |p: &Path| std::fs::metadata(p).expect("stat").permissions().mode() & 0o777;
        assert_eq!((mode(&path), mode(path.parent().expect("dir"))), (0o600, 0o700));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An Android session over a fake SDK under `/tmp` (the fake display socket's path must fit a
    /// unix socket address), with one AVD, `name`.
    fn android(tag: &str, name: &str) -> (Session, sim_core::scratch::Scratch, sim_android::Android) {
        // `erase` and `delete` forget the device's saved state: this process's, never the user's (#3107).
        crate::isolate_for_tests();
        let root = sim_core::scratch::Scratch::short(&format!("sa-thumb-{tag}"));
        let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n").expect("props");
        let env = emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") };
        let mut android = sim_android::Android::new(env);
        android.running_dir = Some(root.join("running"));
        android.create(name, "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        (Session::with_android(android.clone()), root, android)
    }

    /// #1351: off, a device has no thumbnail and a refresh boots nothing; running, a refresh keeps
    /// one in `<avd>/simee/`, and once it's off again that frame is still what it answers.
    #[test]
    fn a_refresh_keeps_the_frame_and_an_off_device_answers_with_it() {
        use sim_android::testing::fake_emulator;
        let (mut s, root, android) = android("keep", "keep");
        let off = crate::methods::call(&mut s, "thumbnail", &json!({"device": "keep", "refresh": true})).expect("off");
        assert_eq!(off["label"], "no frame yet");
        assert_eq!((&off["refreshed"], off.get("png")), (&json!(false), None));
        assert!(off["refresh_error"].as_str().is_some_and(|e| e.contains("isn't running")), "{off}");
        assert_eq!(off["platform"], "android");

        let off = crate::methods::call(&mut s, "thumbnail", &json!({"device": "keep"})).expect("off, no refresh");
        assert_eq!((&off["label"], &off["running"], &off["refreshed"]), (&json!("no frame yet"), &json!(false), &json!(false)));

        let fake = fake_emulator(&android, "keep");
        // Running with nothing kept: taken now, without asking for a refresh, never "no frame yet".
        let first = crate::methods::call(&mut s, "thumbnail", &json!({"device": "keep", "max_size": 16})).expect("first");
        assert_eq!((&first["refreshed"], &first["running"], &first["label"]), (&json!(true), &json!(true), &json!("just now")), "{first}");
        let file = root.join("avd/keep.avd/simee").join(thumb::FILE);
        std::fs::remove_file(&file).expect("remove");
        let kept = crate::methods::call(&mut s, "thumbnail", &json!({"device": "keep", "refresh": true, "max_size": 16})).expect("on");
        assert_eq!(
            (&kept["refreshed"], &kept["width"], &kept["height"], &kept["label"]),
            (&json!(true), &json!(4), &json!(2), &json!("just now"))
        );
        assert!(kept["png"].as_str().is_some_and(|b| !b.is_empty()) && kept["captured_ms"].as_u64().is_some());
        assert!(file.is_file(), "kept beside the AVD");
        assert!(!fake.console.lock().expect("console").iter().any(|l| l.starts_with("screenshot")), "no full-size screenshot");

        // Without refresh: the kept file, nothing captured.
        let lines = fake.display.lock().expect("display").len();
        let read = crate::methods::call(&mut s, "thumbnail", &json!({"device": "keep"})).expect("read");
        assert_eq!((&read["refreshed"], &read["captured_ms"]), (&json!(false), &kept["captured_ms"]));
        assert_eq!(fake.display.lock().expect("display").len(), lines, "no capture without refresh");

        // `shutdown`'s hook keeps the last frame (a fresh one over the old file).
        std::fs::remove_file(&file).expect("remove");
        keep_last(&mut s, &json!({"device": "keep"}));
        assert!(file.is_file(), "kept before the shutdown");
        assert_eq!(file_of(&mut s, &json!({"device": "keep"})), Some(file.clone()), "erase and delete remove it");
        let _ = std::fs::remove_dir_all(root);
    }

    /// #1351 review: an erased device's kept frame showed what the erase wiped, so it goes too.
    #[test]
    fn erase_removes_the_kept_frame() {
        let (mut s, root, _android) = android("erase", "wiped");
        let file = root.join("avd/wiped.avd/simee").join(thumb::FILE);
        save(&file, &Frame { width: 1, height: 1, rgba: vec![9, 9, 9, 255] }).expect("save");
        let kept = crate::methods::call(&mut s, "thumbnail", &json!({"device": "wiped"})).expect("kept");
        assert!(kept["captured_ms"].is_u64(), "{kept}");
        crate::methods::call(&mut s, "erase", &json!({"device": "wiped"})).expect("erase");
        assert!(!file.exists(), "removed with the content it showed");
        let after = crate::methods::call(&mut s, "thumbnail", &json!({"device": "wiped"})).expect("read");
        assert_eq!(after["label"], "no frame yet");
        let _ = std::fs::remove_dir_all(root);
    }

    /// #1553: `shutdown` keeps the last frame (captured as the device goes, and still there once it
    /// is off); only `erase` and `delete` remove it.
    #[test]
    fn shutdown_keeps_the_frame_and_only_erase_or_delete_remove_it() {
        use sim_android::testing::fake_exiting_emulator;
        let (mut s, root, android) = android("order", "order");
        let file = root.join("avd/order.avd/simee").join(thumb::FILE);
        let fake = fake_exiting_emulator(&android, "order");
        crate::methods::call(&mut s, "shutdown", &json!({"device": "order"})).expect("shutdown");
        assert!(fake.console.lock().expect("console").iter().any(|l| l == "kill"), "it was stopped");
        assert!(file.is_file(), "kept by the shutdown");
        let off = crate::methods::call(&mut s, "thumbnail", &json!({"device": "order"})).expect("off");
        assert_eq!((&off["refreshed"], &off["width"]), (&json!(false), &json!(4)), "the off device answers with it: {off}");
        // Reads and a second shutdown leave it.
        let _ = crate::methods::call(&mut s, "shutdown", &json!({"device": "order"}));
        assert!(file.is_file(), "still there");

        crate::methods::call(&mut s, "erase", &json!({"device": "order"})).expect("erase");
        assert!(!file.exists(), "erase removes it");

        save(&file, &Frame { width: 1, height: 1, rgba: vec![9, 9, 9, 255] }).expect("save");
        crate::methods::call(&mut s, "delete", &json!({"device": "order"})).expect("delete");
        assert!(!file.exists(), "delete removes it");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn max_size_is_bounded() {
        assert_eq!(long_edge(&json!({})), Ok(240));
        assert_eq!(long_edge(&json!({"max_size": 64})), Ok(64));
        for bad in [json!(8), json!(4096), json!("big"), json!(-1)] {
            assert!(long_edge(&json!({"max_size": bad})).is_err(), "{bad}");
        }
    }
}
