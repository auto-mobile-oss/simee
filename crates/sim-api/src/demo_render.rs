//! `demo_render` (#3605): a demo clip rendered to an MP4. A clip that needs no device draws its
//! scene steps on the software scene renderer (`scene_record`'s) from the default scene, with no
//! window, GPU or device: the file is a function of the clip and the quality. A clip that needs a
//! device or macOS is refused, naming what it needs: live takes and replay are not built yet.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value, json};
use sim_body::scene::timeline;
use sim_core::demo::{self, Clip, Need, Target};
use sim_core::platform::Platform;

use crate::params::{opt_bool, read_capped, str_param};
use crate::scene_record::Stand;

pub(crate) const METHODS: &[&str] = &["demo_render"];

pub(crate) fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The body a synthetic clip draws, and the name its steps give it.
const BODY: &str = "iPhone-17-Pro";
const DEVICE: &str = "demo";

/// A clip file or the benchmarks file may be at most this large.
const MAX_FILE_BYTES: u64 = 4 << 20;

/// What a quality draws: size, frames a second and samples a pixel along each axis.
#[derive(Debug)]
struct Quality {
    name: &'static str,
    size: (u32, u32),
    fps: u32,
    supersample: u32,
}

const DRAFT: Quality = Quality { name: "draft", size: (320, 180), fps: 15, supersample: 1 };
const FINAL: Quality = Quality { name: "final", size: (1280, 720), fps: 30, supersample: 2 };

fn quality_of(p: &Value) -> Result<Quality, String> {
    match str_param(p, "quality") {
        None | Some("final") => Ok(FINAL),
        Some("draft") => Ok(DRAFT),
        Some(other) => Err(format!("unknown `quality` \"{other}\"; it is \"draft\" or \"final\"")),
    }
}

/// What a clip needs that this renderer doesn't have: every need but `synthetic`.
fn missing(clip: &Clip) -> Vec<&'static str> {
    clip.needs.iter().filter(|n| **n != Need::Synthetic).map(|n| n.as_str()).collect()
}

/// A scene step's value for its action: `with.value`, or the action's own name for it (`degrees`
/// for a `yaw` or a `spin`, `target` for a focus), or what the action means with none. A clip's
/// `spin` is in degrees but `scene_play`'s counts whole quarter turns, so it is converted here and
/// a value that isn't a multiple of 90 is refused (a `yaw` takes any degrees).
fn scene_value(action: &str, with: &mut Map<String, Value>) -> Result<Value, String> {
    let own = match action {
        "spin" | "yaw" => Some("degrees"),
        "focus" => Some("target"),
        _ => None,
    };
    let given = with.remove("value").or_else(|| own.and_then(|k| with.remove(k)));
    match (given, action) {
        (Some(v), "spin") => spin_quarters(&v),
        (Some(v), _) => Ok(v),
        (None, "focus") => Ok(json!("screen")),
        (None, "reset" | "flip") => Ok(json!(true)),
        (None, _) => Err(format!("`{action}` needs a `value`{}", own.map_or(String::new(), |k| format!(" (or `{k}`)")))),
    }
}

/// A clip's `spin` degrees as the quarter turns `scene_play` counts.
fn spin_quarters(degrees: &Value) -> Result<Value, String> {
    let d = degrees.as_f64().filter(|d| d.is_finite() && d.fract() == 0.0 && d.abs() <= 1e9);
    match d {
        Some(d) if d % 90.0 == 0.0 => Ok(json!((d / 90.0) as i64)),
        _ => Err(format!("`spin` turns in quarters: give degrees that are a multiple of 90, not {degrees} (use `yaw` for any angle)")),
    }
}

/// The clip's scene steps as a `scene_play` script that runs exactly `duration_s`, the last frame
/// at its end. Window and device steps aren't drawn by this renderer.
fn script_of(clip: &Clip) -> Result<Value, String> {
    let ms = |s: f64| (s * 1000.0).round() as u64;
    let mut steps = Vec::new();
    for (i, st) in clip.steps.iter().enumerate() {
        match st.target {
            Target::Scene => {}
            Target::Window => continue,
            Target::Device => return Err(format!("step {} drives a device: a clip with a device step needs one", i + 1)),
        }
        let mut with = match &st.with {
            Value::Object(m) => m.clone(),
            Value::Null => Map::new(),
            other => return Err(format!("step {}: `with` is an object, not {other}", i + 1)),
        };
        let value = scene_value(&st.action, &mut with).map_err(|e| format!("step {}: {e}", i + 1))?;
        with.insert("at_ms".into(), json!(ms(st.at_s)));
        with.insert(st.action.clone(), value);
        steps.push(Value::Object(with));
    }
    // A pause at the end holds the picture to the clip's duration.
    steps.push(json!({"at_ms": ms(clip.duration_s), "wait_ms": 0}));
    Ok(json!({"name": clip.feature, "device": DEVICE, "steps": steps}))
}

fn read_text(path: &Path) -> Result<String, String> {
    let bytes = read_capped(&path.to_string_lossy(), MAX_FILE_BYTES, "demo_render")?;
    String::from_utf8(bytes).map_err(|_| format!("{}: not UTF-8", path.display()))
}

/// The clip at `path`, parsed and checked against `benchmarks` and the method table.
fn load(path: &Path, benchmarks: &Path) -> Result<Clip, String> {
    let text = read_text(path)?;
    let md = read_text(benchmarks)?;
    let shown = path.to_string_lossy().into_owned();
    let clip = demo::catalog(&[(shown, text)], &md).remove(0).clip.map_err(|e| format!("{}: {e}", path.display()))?;
    crate::demo_list::check_actions(&clip).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(clip)
}

fn absolute(p: &str) -> Result<PathBuf, String> {
    std::path::absolute(p).map_err(|e| format!("{p}: {e}"))
}

pub(crate) fn call(s: &mut crate::methods::Session, method: &str, p: &Value) -> Result<Value, String> {
    if method != "demo_render" {
        return Err(format!("`{method}` is not a demo method"));
    }
    let clip_path = str_param(p, "clip").ok_or("give `clip`: a demos/<area>/<feature>.yaml file")?;
    let out = str_param(p, "out").ok_or("give `out`: the video file to write (.mp4)")?;
    let quality = quality_of(p)?;
    if !out.to_ascii_lowercase().ends_with(".mp4") {
        return Err(format!("`out` is an .mp4 file, not {out}"));
    }
    let out_path = absolute(out)?;
    if out_path.exists() && !opt_bool(p, "overwrite")?.unwrap_or(false) {
        return Err(format!("`out` {} exists: give `overwrite: true` to replace it", out_path.display()));
    }
    let clip_path = std::fs::canonicalize(absolute(clip_path)?).map_err(|e| format!("{clip_path}: {e}"))?;
    let benchmarks = match str_param(p, "benchmarks") {
        Some(b) => absolute(b)?,
        // `<root>/demos/<area>/<feature>.yaml`: the benchmarks are `<root>/docs/benchmarks.md`.
        None => clip_path
            .ancestors()
            .nth(3)
            .ok_or_else(|| format!("{}: not under demos/<area>/", clip_path.display()))?
            .join("docs")
            .join("benchmarks.md"),
    };
    let clip = load(&clip_path, &benchmarks)?;
    let missing = missing(&clip);
    if !missing.is_empty() {
        return Err(format!(
            "clip {} needs {}: `demo_render` renders only a clip that needs no device and not macOS (a live take or a replay is not built yet)",
            clip.feature,
            missing.join(", ")
        ));
    }
    let script = script_of(&clip)?;
    let plan = timeline::plan(&timeline::parse(&script)?, Some(DEVICE))?;
    let duration_ms = (clip.duration_s * 1000.0).round() as u64;
    if plan.total_ms > duration_ms {
        return Err(format!("the clip's steps run to {} s, past its duration_s {}", plan.total_ms as f64 / 1000.0, clip.duration_s));
    }
    let body = sim_body::body::get(BODY).ok_or_else(|| format!("no 3D body `{BODY}`"))?;
    let take = json!({
        "output": {
            "path": out_path, "fps": quality.fps, "width": quality.size.0, "height": quality.size.1,
            "supersample": quality.supersample, "renderer": "software", "codec": "h264",
        },
        "dry_run": opt_bool(p, "dry_run")?.unwrap_or(false),
    });
    let mut answer = crate::scene_record::record(s, &take, Platform::Ios, DEVICE, &plan, Some(&Stand { body: Arc::clone(&body) }))?;
    answer["clip"] = json!(clip.feature);
    answer["quality"] = json!(quality.name);
    answer["duration_s"] = json!(clip.duration_s);
    Ok(answer)
}

#[cfg(test)]
#[path = "demo_render_tests.rs"]
mod tests;
