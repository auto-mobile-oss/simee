//! `device_finish` (#1471): the case color the desktop's 3D view draws a device in, chosen from
//! the finishes its body is sold in or any `#rrggbb`, saved per device under
//! `<state dir>/finish/<device>.json` (private files), which the desktop reads. It changes how the
//! device is drawn, never the device or the frames `screenshot`, a stream or a recording return.

use serde_json::{Value, json};
use sim_core::body;
use sim_core::finish::{Choice, Store, swatches};

use crate::methods::Session;
use crate::params::str_param;

pub const METHODS: &[&str] = &["device_finish"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

fn store() -> Result<Store, String> {
    crate::state_dir().map(|d| Store::at(d.join("finish"))).ok_or_else(|| "no state directory: set HOME or SIMEE_STATE_DIR".to_owned())
}

pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "device_finish" => {
            let (_, device) = crate::methods::resolve(s, p)?;
            run(&store()?, &device, p)
        }
        other => Err(format!("unknown finish method `{other}`")),
    }
}

/// One call against a store; the dispatcher's body, apart from resolving the device.
pub(crate) fn run(store: &Store, device: &str, p: &Value) -> Result<Value, String> {
    let body = match str_param(p, "body") {
        Some(id) => Some(body::get(id).ok_or_else(|| format!("no 3D body for device type `{id}`"))?),
        None => None,
    };
    let choice = match str_param(p, "finish") {
        Some(text) => {
            let c = Choice::parse(text)?;
            c.check()?;
            // A body named in the call is the one the choice must be offered in.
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

    fn temp(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("simee-finish-api-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Store::at(dir)
    }

    #[test]
    fn reads_default_sets_a_swatch_and_a_custom_color_and_clears() {
        let st = temp("set");
        assert_eq!(run(&st, "A1", &json!({})).expect("read")["finish"], "default");
        let r = run(&st, "A1", &json!({"finish": "Cosmic-Orange"})).expect("set");
        assert_eq!((r["finish"].as_str(), r["custom"].as_bool()), (Some("cosmic-orange"), Some(false)));
        assert_eq!(run(&st, "A1", &json!({})).expect("read")["finish"], "cosmic-orange", "kept");
        let r = run(&st, "A1", &json!({"finish": "#1A2B3C"})).expect("custom");
        assert_eq!((r["finish"].as_str(), r["custom"].as_bool()), (Some("#1a2b3c"), Some(true)));
        assert_eq!(run(&st, "A1", &json!({"finish": "default"})).expect("clear")["finish"], "default");
        assert_eq!(run(&st, "A1", &json!({})).expect("read")["finish"], "default");
    }

    #[test]
    fn bad_finishes_are_refused_and_change_nothing() {
        let st = temp("bad");
        run(&st, "A1", &json!({"finish": "#000000"})).expect("set");
        for bad in ["#12", "mauve-ish"] {
            run(&st, "A1", &json!({"finish": bad})).expect_err(bad);
        }
        let e = run(&st, "A1", &json!({"finish": "peony", "body": "iPhone-17"})).expect_err("not offered");
        assert!(e.contains("lavender"), "{e}");
        assert_eq!(run(&st, "A1", &json!({})).expect("read")["finish"], "#000000");
        run(&st, "../x", &json!({})).expect_err("device id");
    }

    #[test]
    fn a_body_lists_its_swatches() {
        let r = run(&temp("list"), "A1", &json!({"body": "pixel_9"})).expect("list");
        let ids: Vec<_> = r["swatches"].as_array().expect("swatches").iter().map(|s| s["id"].as_str().expect("id")).collect();
        assert_eq!(ids, ["obsidian", "porcelain", "wintergreen", "peony"]);
        assert_eq!(r["swatches"][0]["frame"], "#2f3033");
    }
}
