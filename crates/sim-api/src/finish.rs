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

fn store() -> Result<Store, String> {
    crate::state_dir().map(|d| Store::at(d.join("finish"))).ok_or_else(|| "no state directory: set HOME or SIMEE_STATE_DIR".to_owned())
}

pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "device_finish" => {
            let (platform, device) = crate::methods::resolve(s, p)?;
            // The device's own body decides which colors it is sold in; `body` names another.
            let body = match str_param(p, "body") {
                Some(id) => Some(body::get(id).ok_or_else(|| format!("no 3D body for device type `{id}`"))?),
                None => {
                    // A device that can't be read has no body to check against.
                    let ask = json!({"device": device, "platform": platform, "set": p.get("set")});
                    let info = crate::methods::dispatch(s, "info", &ask).ok();
                    info.and_then(|i| serde_json::from_value::<DeviceInfo>(i["device"].clone()).ok()).and_then(|d| body_of(&d))
                }
            };
            run(&store()?, &device, body, p)
        }
        other => Err(format!("unknown finish method `{other}`")),
    }
}

/// The 3D body of a device: its type's row (an iOS device type, an AVD's hardware profile), else
/// the generic one for its screen. None when it has no body (the colors are then not checked
/// against one).
fn body_of(d: &DeviceInfo) -> Option<Arc<Body>> {
    body::get(&d.device_type_id).filter(|b| b.platform == d.platform).or_else(|| match d.platform {
        Platform::Ios => body::for_profile(&d.kind()?.profile()),
        Platform::Android => None,
    })
}

/// One call against a store; the dispatcher's body, apart from resolving the device and its body.
pub(crate) fn run(store: &Store, device: &str, body: Option<Arc<Body>>, p: &Value) -> Result<Value, String> {
    let choice = match str_param(p, "finish") {
        Some(text) => {
            let c = Choice::parse(text)?;
            c.check()?;
            // The device's body is the one the choice must be offered in.
            if let Some(b) = &body {
                sim_core::finish::resolve(b, &c)?;
            }
            store.write(device, &c)?;
            c
        }
        None => store.read(device)?,
    };
    let mut out = json!({"device": device, "finish": choice.text(), "custom": matches!(choice, Choice::Custom(_))});
    if let Some(b) = body {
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

    fn temp(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("simee-finish-api-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Store::at(dir)
    }

    #[test]
    fn reads_default_sets_a_swatch_and_a_custom_color_and_clears() {
        let st = temp("set");
        assert_eq!(run(&st, "A1", None, &json!({})).expect("read")["finish"], "default");
        let r = run(&st, "A1", None, &json!({"finish": "Cosmic-Orange"})).expect("set");
        assert_eq!((r["finish"].as_str(), r["custom"].as_bool()), (Some("cosmic-orange"), Some(false)));
        assert_eq!(run(&st, "A1", None, &json!({})).expect("read")["finish"], "cosmic-orange", "kept");
        let r = run(&st, "A1", None, &json!({"finish": "#1A2B3C"})).expect("custom");
        assert_eq!((r["finish"].as_str(), r["custom"].as_bool()), (Some("#1a2b3c"), Some(true)));
        assert_eq!(run(&st, "A1", None, &json!({"finish": "default"})).expect("clear")["finish"], "default");
        assert_eq!(run(&st, "A1", None, &json!({})).expect("read")["finish"], "default");
    }

    #[test]
    fn bad_finishes_are_refused_and_change_nothing() {
        let st = temp("bad");
        run(&st, "A1", None, &json!({"finish": "#000000"})).expect("set");
        for bad in ["#12", "mauve-ish"] {
            run(&st, "A1", None, &json!({"finish": bad})).expect_err(bad);
        }
        let e = run(&st, "A1", body::get("iPhone-17"), &json!({"finish": "peony"})).expect_err("not offered");
        assert!(e.contains("lavender"), "{e}");
        assert_eq!(run(&st, "A1", None, &json!({})).expect("read")["finish"], "#000000");
        run(&st, "../x", None, &json!({})).expect_err("device id");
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
        let r = run(&temp("list"), "A1", body::get("pixel_9"), &json!({})).expect("list");
        let ids: Vec<_> = r["swatches"].as_array().expect("swatches").iter().map(|s| s["id"].as_str().expect("id")).collect();
        assert_eq!(ids, ["obsidian", "porcelain", "wintergreen", "peony"]);
        assert_eq!(r["swatches"][0]["frame"], "#2f3033");
    }

    /// A device's own body decides what it may be set to: an iPhone 17 isn't sold in peony.
    #[test]
    fn a_devices_own_body_decides_its_colors() {
        let device = |platform: &str, ty: &str| -> DeviceInfo {
            serde_json::from_value(json!({"udid": "U", "name": "n", "state": "Shutdown", "runtime_id": "r", "device_type_id": ty,
                "available": true, "platform": platform, "form_factor": null, "sub_platform": null}))
            .expect("device")
        };
        let iphone = body_of(&device("ios", "com.apple.CoreSimulator.SimDeviceType.iPhone-17")).expect("a body");
        assert_eq!(iphone.id, "iPhone-17");
        let pixel = body_of(&device("android", "pixel_9")).expect("a body");
        assert_eq!(pixel.id, "pixel_9");
        assert!(body_of(&device("android", "iPhone-17")).is_none(), "another platform's row isn't its body");
        let st = temp("own");
        let e = run(&st, "U", Some(iphone), &json!({"finish": "peony"})).expect_err("an iPhone 17 isn't sold in peony");
        assert!(e.contains("lavender"), "{e}");
        assert_eq!(run(&st, "U", Some(pixel), &json!({"finish": "peony"})).expect("a Pixel 9 is")["finish"], "peony");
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
