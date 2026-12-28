//! `screenshot_compare {baseline}` (#4772): the live screen, or one element of it, against a named
//! screenshot recorded earlier on the same kind of screen ([`sim_core::visual_baseline`]). `mode`
//! says whether to compare, record, or record only what is missing, as AutoMobile's
//! `compareScreenshot` does.

use serde_json::{Value, json};
use sim_a11y::Bounds;
use sim_a11y::wire::ObserveFrame;
use sim_core::diff::pixels;
use sim_core::frame::{Frame, encode_png};
use sim_core::visual_baseline::{self as visual, MAX_TEXT_CHANGES, Meta, Profile, Store};

use super::{Capture, ShotOptions, Source, answer, decode_capped, rect, system_masks};
use crate::params::{need_str, str_param};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Compare,
    Record,
    RecordIfMissing,
}

impl Mode {
    fn of(p: &Value) -> Result<Mode, String> {
        match str_param(p, "mode") {
            None | Some("compare") => Ok(Mode::Compare),
            Some("record") => Ok(Mode::Record),
            Some("record_if_missing") => Ok(Mode::RecordIfMissing),
            Some(other) => Err(format!("unknown mode `{other}` (compare, record or record_if_missing)")),
        }
    }
}

/// Whether the call may keep a new baseline: more than a read (`catalog::call_effect`).
pub(crate) fn records(p: &Value) -> bool {
    p.get("mode").is_some_and(|m| !m.is_null() && m != "compare")
}

/// The part of the screen compared.
#[derive(Debug, PartialEq)]
enum Target<'a> {
    Screen,
    /// A node of the frame by its id or identifier.
    Node(&'a str),
    Rect(Bounds),
}

impl<'a> Target<'a> {
    fn of(p: &'a Value) -> Result<Target<'a>, String> {
        match p.get("target") {
            None | Some(Value::Null) => Ok(Target::Screen),
            Some(Value::String(id)) if !id.is_empty() => Ok(Target::Node(id)),
            Some(v @ Value::Object(_)) => serde_json::from_value(v.clone())
                .map(Target::Rect)
                .map_err(|e| format!("`target` is an element's identifier or {{x, y, width, height}} in pixels: {e}")),
            Some(other) => Err(format!("`target` is an element's identifier or {{x, y, width, height}} in pixels, not {other}")),
        }
    }

    /// The target's box on `screen`, cut to it.
    fn bounds(&self, frame: &ObserveFrame, screen: Bounds) -> Result<Bounds, String> {
        let (wanted, what) = match self {
            Target::Screen => return Ok(screen),
            Target::Rect(b) => (*b, "`target`".to_owned()),
            Target::Node(id) => {
                let mut found: Vec<Bounds> = nodes_named(frame, id);
                found.dedup();
                match found.as_slice() {
                    [one] => (*one, format!("`{id}`")),
                    [] => return Err(format!("no element `{id}` on the screen: `observe` lists the identifiers in it")),
                    many => return Err(format!("{} elements are `{id}`: name one, or give `target` as a rectangle", many.len())),
                }
            }
        };
        visual::overlap(wanted, screen).ok_or_else(|| format!("{what} is off the screen ({}x{})", screen.width, screen.height))
    }
}

fn nodes_named(frame: &ObserveFrame, id: &str) -> Vec<Bounds> {
    let named = |n: &&sim_a11y::wire::Node| {
        n.id == id || n.identifier.as_deref() == Some(id) || n.native.get("resource-id").and_then(Value::as_str) == Some(id)
    };
    let roots = frame.windows.iter().filter_map(|w| w.root.as_ref());
    roots.flat_map(|r| r.walk()).filter(named).filter_map(|n| n.bounds).collect()
}

pub(super) fn compare(capture: &mut dyn Capture, p: &Value, o: &ShotOptions) -> Result<Value, String> {
    let store = Store::in_state_dir().ok_or("no state directory to keep baselines in: set SIMEE_STATE_DIR")?;
    compare_in(&store, capture, p, o)
}

pub(super) fn compare_in(store: &Store, capture: &mut dyn Capture, p: &Value, o: &ShotOptions) -> Result<Value, String> {
    let (name, mode, target) = (need_str(p, "baseline")?, Mode::of(p)?, Target::of(p)?);
    if let Some(key) = ["a", "frame"].into_iter().find(|k| p.get(k).is_some_and(|v| !v.is_null())) {
        return Err(format!("`{key}` doesn't go with `baseline`, which is compared with a fresh screenshot of the device"));
    }
    let query = match str_param(p, "b").map(Source::parse) {
        None => None,
        Some(Source::Device(q)) => q,
        Some(_) => return Err("with `baseline`, `b` is `device` or `device:<query>`: the live screen".into()),
    };
    // Checked before the device is asked for anything.
    store.others(name, &no_profile())?;

    let frame = capture.observe(query)?;
    let shot = capture.shot(query)?;
    let screen = Bounds { x: 0, y: 0, width: shot.width as i32, height: shot.height as i32 };
    let display = frame.displays.first().ok_or("the screen's size couldn't be read")?;
    if (display.width, display.height) != (screen.width, screen.height) {
        return Err(format!(
            "the screen turned or changed size while it was read ({}x{}, then {}x{}): try again",
            display.width, display.height, screen.width, screen.height
        ));
    }
    let (text_size, theme) = capture.look(query);
    let profile =
        Profile { platform: frame.platform.clone(), width: shot.width, height: shot.height, density: display.scale, text_size, theme };
    let region = target.bounds(&frame, screen)?;
    let now = visual::crop(&shot, region)?;
    let texts = visual::texts(&frame, region);

    let kept = if mode == Mode::Record { None } else { store.read(name, &profile)? };
    let Some((png, meta)) = kept else {
        if mode == Mode::Compare {
            return Err(missing(store, name, &profile)?);
        }
        let recorded_unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let paths = store.write(name, &encode_png(&now)?, &Meta { profile: profile.clone(), recorded_unix, texts })?;
        return Ok(json!({
            "same": true,
            "recorded": true,
            "baseline": name,
            "baseline_path": paths.png,
            "profile": profile,
            "target": rect(&region),
        }));
    };
    let paths = store.paths(name, &profile)?;
    let before = decode_capped(&png).map_err(|e| format!("{}: {e}", paths.png.display()))?;
    let masks = masks(&frame, o, region);
    let mut diff = pixels::diff(&before, &now, &o.pixels(masks.clone()))
        .map_err(|e| format!("{e}: the element changed size since baseline `{name}` was recorded; record it again with `mode: record`"))?;
    if diff.compared == 0 {
        return Err("the masks cover all of it, so nothing was compared: give fewer, or `system_masks: false`".into());
    }
    name_in(&mut diff, &frame, region);
    let mut out = answer(&diff, o, &masks);
    let picture = changed_picture(&paths.diff, &before, &now, &diff, out["same"] == false)?;
    let changes = visual::text_changes(&meta.texts, &texts);
    let more = json!({
        "recorded": false,
        "baseline": name,
        "baseline_path": paths.png,
        "baseline_recorded_unix": meta.recorded_unix,
        "profile": profile,
        "target": rect(&region),
        "diff_path": picture,
        "text_changes": changes.iter().take(MAX_TEXT_CHANGES).collect::<Vec<_>>(),
        "text_changes_total": changes.len(),
    });
    if let (Some(out), Some(more)) = (out.as_object_mut(), more.as_object()) {
        out.extend(more.clone());
    }
    Ok(out)
}

/// A profile no device has, for reading the store before there is one.
fn no_profile() -> Profile {
    Profile { platform: String::new(), width: 0, height: 0, density: 0.0, text_size: None, theme: None }
}

/// Why there is nothing to compare with.
fn missing(store: &Store, name: &str, profile: &Profile) -> Result<String, String> {
    let others = store.others(name, profile)?;
    if others.is_empty() {
        return Ok(format!("no baseline `{name}`: record it with `mode: record` or `record_if_missing`"));
    }
    let differ: Vec<String> = others.iter().map(|o| o.differences(profile).join(", ")).collect();
    Ok(format!(
        "baseline `{name}` was recorded on another kind of screen, so it isn't compared ({}): record it on this one with `mode: record_if_missing`",
        differ.join("; ")
    ))
}

/// The masks in the compared region's own pixels.
fn masks(frame: &ObserveFrame, o: &ShotOptions, region: Bounds) -> Vec<Bounds> {
    let mut masks = o.masks.clone();
    if o.system_masks {
        masks.extend(system_masks(frame));
    }
    masks.extend(o.mask_nodes.iter().flat_map(|id| nodes_named(frame, id)));
    let shift = |b: Bounds| Bounds { x: b.x - region.x, y: b.y - region.y, ..b };
    masks.into_iter().filter_map(|m| visual::overlap(m, region)).map(shift).collect()
}

/// Names the changed regions by the screen's nodes: they are in the target's own pixels.
fn name_in(diff: &mut pixels::PixelDiff, frame: &ObserveFrame, region: Bounds) {
    let (dx, dy) = (region.x as u32, region.y as u32);
    for r in &mut diff.regions {
        (r.x, r.y) = (r.x + dx, r.y + dy);
    }
    pixels::name_regions(diff, frame);
    for r in &mut diff.regions {
        (r.x, r.y) = (r.x - dx, r.y - dy);
    }
}

/// Draws what changed when the screens differ; the last one goes when they don't, so the file
/// always is about the latest comparison.
fn changed_picture(
    path: &std::path::Path,
    before: &Frame,
    now: &Frame,
    diff: &pixels::PixelDiff,
    differs: bool,
) -> Result<Option<std::path::PathBuf>, String> {
    if !differs {
        let _ = std::fs::remove_file(path);
        return Ok(None);
    }
    sim_core::private_file::write(path, &encode_png(&visual::picture(before, now, &diff.regions))?)?;
    Ok(Some(path.to_owned()))
}

#[cfg(test)]
#[path = "compare_baseline_tests.rs"]
mod tests;
