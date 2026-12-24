//! `screenshot_compare` and `screen_compare` (#3044): two screenshots, or two observed screens,
//! compared on the host with `sim_core::diff`'s engines. Neither changes a device; a source of
//! `device` is one fresh `screenshot` or `observe`.
//!
//! The engines are `sim_core::diff::pixels` (YIQ or CIEDE2000 per pixel, regions told apart as noise
//! or content by SSIM) and `sim_core::diff::screen` (a hierarchy score over `diff::tree`'s match).
//! This is the method around them: it reads the sources, checks the parameters before any capture,
//! and shapes the answer. A [`Capture`] gives a device's screen, so a test drives both methods with
//! a fake one.

use base64::Engine as _;
use serde_json::{Value, json};
use sim_a11y::Bounds;
use sim_a11y::wire::{ObserveFrame, Window};
use sim_core::diff::pixels::{self, Class, DEFAULT_DELTA_E, DEFAULT_GAP, DEFAULT_THRESHOLD, MAX_GAP, Metric};
use sim_core::diff::screen;
use sim_core::frame::{Frame, decode_png, png_size};

use crate::methods::Session;
use crate::params::{need_str, opt_bool, str_param, strings};

pub const METHODS: &[&str] = &["screenshot_compare", "screen_compare"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// The largest file read as a source: a PNG or a saved observe frame.
const MAX_SOURCE_BYTES: u64 = 64 << 20;
/// The most pixels an image may have (8K is 33 million): the diff keeps several buffers per pixel.
const MAX_PIXELS: u64 = 40_000_000;
/// The most mask rectangles taken.
const MAX_MASKS: usize = 256;

/// What a device gives the comparison.
pub(crate) trait Capture {
    /// The screen now: `device` is a device query, or `None` for the call's own `device` (else the
    /// booted one).
    fn shot(&mut self, device: Option<&str>) -> Result<Frame, String>;
    /// The screen's observe frame now.
    fn observe(&mut self, device: Option<&str>) -> Result<ObserveFrame, String>;
    /// The text size and the theme in force, each `None` where the device doesn't say (#4772).
    fn look(&mut self, device: Option<&str>) -> (Option<f64>, Option<String>);
}

struct Live<'s> {
    session: &'s mut Session,
    device: Option<String>,
    /// iOS: the device set the capture's devices are in.
    set: Option<String>,
}

impl Live<'_> {
    fn params(&self, device: Option<&str>) -> Value {
        capture_params(device.or(self.device.as_deref()), self.set.as_deref())
    }
}

/// The parameters of a capture of `device` (the booted one when none) in the iOS device set `set`.
fn capture_params(device: Option<&str>, set: Option<&str>) -> Value {
    let mut p = json!({});
    if let Some(d) = device {
        p["device"] = d.into();
    }
    if let Some(set) = set {
        p["set"] = set.into();
    }
    p
}

impl Capture for Live<'_> {
    fn shot(&mut self, device: Option<&str>) -> Result<Frame, String> {
        let p = self.params(device);
        let out = crate::params::inline_bytes(|| crate::methods::call(self.session, "screenshot", &p))?;
        let png = out["png"].as_str().ok_or("the screenshot has no PNG")?;
        let png = base64::engine::general_purpose::STANDARD.decode(png).map_err(|e| format!("the screenshot's PNG: {e}"))?;
        decode_capped(&png)
    }

    fn observe(&mut self, device: Option<&str>) -> Result<ObserveFrame, String> {
        let p = self.params(device);
        ObserveFrame::from_value(&crate::methods::call(self.session, "observe", &p)?)
    }

    fn look(&mut self, device: Option<&str>) -> (Option<f64>, Option<String>) {
        let p = self.params(device);
        let theme = crate::methods::call(self.session, "appearance", &p).ok().and_then(|v| Some(v["mode"].as_str()?.to_owned()));
        let font = match crate::methods::resolve(self.session, &p) {
            Ok((sim_core::platform::Platform::Android, _)) => {
                let mut p = p;
                for (k, v) in [("action", "get"), ("namespace", "system"), ("key", "font_scale")] {
                    p[k] = v.into();
                }
                // No row is the default size.
                crate::methods::call(self.session, "settings", &p).ok().and_then(|v| match &v["value"] {
                    Value::Null => Some(1.0),
                    Value::String(s) => s.trim().parse().ok(),
                    other => other.as_f64(),
                })
            }
            Ok(_) => crate::ios::text_size(&mut self.session.ios, &p).map(|size| size as f64),
            Err(_) => None,
        };
        (font, theme)
    }
}

pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let device = str_param(p, "device").map(str::to_owned);
    let set = str_param(p, "set").map(str::to_owned);
    run(&mut Live { session: s, device, set }, method, p)
}

fn run(capture: &mut dyn Capture, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "screenshot_compare" => screenshot_compare(capture, p),
        "screen_compare" => screen_compare(capture, p),
        other => Err(format!("`{other}` is not a comparison")),
    }
}

/// Where one side of a comparison comes from.
#[derive(Debug, PartialEq, Eq)]
enum Source<'a> {
    /// A fresh capture; the device query, else the call's own.
    Device(Option<&'a str>),
    /// Base64 in the parameter: `data:image/png;base64,...` or `base64:...`.
    Inline(&'a str),
    Path(&'a str),
}

impl<'a> Source<'a> {
    fn parse(value: &'a str) -> Self {
        if value == "device" {
            Source::Device(None)
        } else if let Some(query) = value.strip_prefix("device:") {
            Source::Device(Some(query))
        } else if let Some((_, data)) = value.split_once(',').filter(|(head, _)| head.starts_with("data:") && head.ends_with(";base64")) {
            Source::Inline(data)
        } else if let Some(data) = value.strip_prefix("base64:") {
            Source::Inline(data)
        } else {
            Source::Path(value)
        }
    }

    /// What the answer says about this side: never the data itself.
    fn label(&self) -> String {
        match self {
            Source::Device(None) => "device".to_owned(),
            Source::Device(Some(q)) => format!("device:{q}"),
            Source::Inline(_) => "inline".to_owned(),
            Source::Path(p) => (*p).to_owned(),
        }
    }
}

/// The bytes of a file source: the regular file at an absolute path, at most [`MAX_SOURCE_BYTES`].
fn read_file(path: &str) -> Result<Vec<u8>, String> {
    crate::params::read_capped(path, MAX_SOURCE_BYTES, "screenshot_compare and screen_compare")
}

/// Decodes a PNG once its header says it has at most [`MAX_PIXELS`] pixels: the decoder allocates
/// the whole image, and a few bytes of header can claim gigabytes.
fn decode_capped(png: &[u8]) -> Result<Frame, String> {
    let (width, height) = png_size(png).ok_or("not a PNG")?;
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(format!("the PNG is {width}x{height}: at most {MAX_PIXELS} pixels are compared"));
    }
    decode_png(png)
}

fn image(name: &str, source: &Source, capture: &mut dyn Capture) -> Result<Frame, String> {
    match source {
        Source::Device(q) => capture.shot(*q),
        Source::Inline(data) => {
            let clean: String = data.chars().filter(|c| !c.is_whitespace()).collect();
            let bytes = base64::engine::general_purpose::STANDARD.decode(clean).map_err(|e| format!("not base64: {e}"))?;
            decode_capped(&bytes)
        }
        Source::Path(path) => decode_capped(&read_file(path)?),
    }
    .map_err(|e| format!("`{name}`: {e}"))
}

fn observed(name: &str, source: &Source, capture: &mut dyn Capture) -> Result<ObserveFrame, String> {
    match source {
        Source::Device(q) => capture.observe(*q),
        Source::Inline(_) => Err("an observe frame is a path or `device`, not inline data".to_owned()),
        Source::Path(path) => {
            let bytes = read_file(path)?;
            // A frame saved from `observe` can be 100 levels deep: past serde_json's own nesting limit.
            let value: Value = sim_a11y::wire::parse_json(&bytes).map_err(|e| {
                if bytes.starts_with(b"\x89PNG") {
                    format!("`{name}`: {path} is an image: screen_compare reads observe frames (a JSON file from `observe`) or `device`; use screenshot_compare for images")
                } else {
                    format!("`{name}`: {path}: {e}; screen_compare reads observe frames (a JSON file from `observe`) or `device`")
                }
            })?;
            ObserveFrame::from_value(&value)
        }
    }
    .map_err(|e| format!("`{name}`: {e}"))
}

/// A number parameter within `[lo, hi]`; `default` when left out or null.
fn number(p: &Value, key: &str, default: f64, lo: f64, hi: f64) -> Result<f64, String> {
    let Some(v) = p.get(key).filter(|v| !v.is_null()) else { return Ok(default) };
    let n = v.as_f64().ok_or_else(|| format!("`{key}` must be a number, not {v}"))?;
    if !(lo..=hi).contains(&n) {
        return Err(format!("`{key}` is {n}: use {lo} to {hi}"));
    }
    Ok(n)
}

fn metric(p: &Value) -> Result<Metric, String> {
    match str_param(p, "metric") {
        None | Some("pixel") => Ok(Metric::Pixel),
        Some("ssim") => Ok(Metric::Ssim),
        Some("delta_e") => Ok(Metric::DeltaE),
        Some(other) => Err(format!("unknown metric `{other}` (pixel, ssim or delta_e)")),
    }
}

fn metric_name(m: Metric) -> &'static str {
    match m {
        Metric::Pixel => "pixel",
        Metric::Ssim => "ssim",
        Metric::DeltaE => "delta_e",
    }
}

/// `screenshot_compare`'s parameters, apart from the two sources.
#[derive(Debug, PartialEq)]
pub(crate) struct ShotOptions {
    metric: Metric,
    threshold: f64,
    delta_e: f64,
    gap: u32,
    masks: Vec<Bounds>,
    mask_nodes: Vec<String>,
    system_masks: bool,
    /// The most of the compared pixels that may differ, in place of the regions' verdict (#4772).
    pixel_ratio: Option<f64>,
}

impl ShotOptions {
    fn pixels(&self, masks: Vec<Bounds>) -> pixels::Options {
        pixels::Options {
            metric: self.metric,
            delta_e: self.delta_e,
            threshold: self.threshold,
            gap: self.gap,
            masks,
            ..pixels::Options::default()
        }
    }
}

pub(crate) fn shot_options(p: &Value) -> Result<ShotOptions, String> {
    let masks: Vec<Bounds> = match p.get("mask").filter(|v| !v.is_null()) {
        None => Vec::new(),
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| format!("`mask` is a list of {{x, y, width, height}} in pixels: {e}"))?,
    };
    if masks.len() > MAX_MASKS {
        return Err(format!("`mask` has {} rectangles: at most {MAX_MASKS}", masks.len()));
    }
    let gap = number(p, "gap", f64::from(DEFAULT_GAP), 0.0, f64::from(MAX_GAP))?;
    if gap.fract() != 0.0 {
        return Err(format!("`gap` is {gap}: use a whole number of pixels"));
    }
    Ok(ShotOptions {
        metric: metric(p)?,
        threshold: number(p, "threshold", DEFAULT_THRESHOLD, 0.0, 1.0)?,
        delta_e: number(p, "delta_e", DEFAULT_DELTA_E, 0.0, 100.0)?,
        gap: gap as u32,
        masks,
        mask_nodes: strings(p, "mask_nodes"),
        system_masks: opt_bool(p, "system_masks")?.unwrap_or(true),
        pixel_ratio: p.get("pixel_ratio").filter(|v| !v.is_null()).map(|_| number(p, "pixel_ratio", 0.0, 0.0, 1.0)).transpose()?,
    })
}

/// `screen_compare`'s parameters, apart from the two sources.
pub(crate) fn screen_options(p: &Value) -> Result<screen::Options, String> {
    Ok(screen::Options {
        keep_text: opt_bool(p, "keep_text")?.unwrap_or(false),
        threshold: number(p, "threshold", screen::DEFAULT_THRESHOLD, 0.0, 1.0)?,
    })
}

fn sources<'a>(p: &'a Value) -> Result<(Source<'a>, Source<'a>), String> {
    Ok((Source::parse(need_str(p, "a")?), Source::parse(need_str(p, "b")?)))
}

/// The pixels that never say anything about the app: the status bar, system windows and the
/// keyboard, as `diff::screen` also sets them aside.
///
/// iOS's windows of that kind are each the size of the whole screen, whatever they draw: there it is
/// the band the status bar and the Dynamic Island are in (the safe area's top), and the keyboard's keys.
fn system_masks(frame: &ObserveFrame) -> Vec<Bounds> {
    let system = |w: &&Window| matches!(w.kind.as_str(), "system" | "status_bar" | "keyboard");
    let screen =
        |w: &&Window| frame.displays.iter().find(|d| d.id == w.display).map(|d| Bounds { x: 0, y: 0, width: d.width, height: d.height });
    let mut masks: Vec<Bounds> =
        frame.windows.iter().filter(system).filter(|w| frame.platform != "ios" || Some(w.bounds) != screen(w)).map(|w| w.bounds).collect();
    if frame.platform == "ios"
        && let Some(d) = frame.displays.first()
    {
        // A device type whose safe area isn't measured: its status bar is within a tenth of the screen.
        let top = d.safe_area.as_ref().map_or(d.height / 10, |a| a.insets.top);
        let keys = serde_json::to_value(frame).ok().and_then(|f| sim_a11y::keyboard::top(&f)).and_then(|y| i32::try_from(y).ok());
        masks.extend((top > 0).then_some(Bounds { x: 0, y: 0, width: d.width, height: top }));
        masks.extend(keys.filter(|y| *y < d.height).map(|y| Bounds { x: 0, y, width: d.width, height: d.height - y }));
    }
    masks
}

fn rect(b: &Bounds) -> Value {
    json!({"x": b.x, "y": b.y, "width": b.width, "height": b.height})
}

fn screenshot_compare(capture: &mut dyn Capture, p: &Value) -> Result<Value, String> {
    let o = shot_options(p)?;
    if p.get("baseline").is_some_and(|v| !v.is_null()) {
        return baseline::compare(capture, p, &o);
    }
    if str_param(p, "a").is_some() && str_param(p, "b").is_none() {
        return Err("give `b`, the image to compare `a` with, or `baseline` in place of both".into());
    }
    if let Some(key) = ["mode", "target"].into_iter().find(|k| p.get(k).is_some_and(|v| !v.is_null())) {
        return Err(format!("`{key}` goes with `baseline`, a named screenshot"));
    }
    let (a, b) = sources(p)?;
    let frame_source = str_param(p, "frame").map(Source::parse);
    if frame_source.is_none() && !o.mask_nodes.is_empty() {
        return Err(
            "`mask_nodes` names nodes of an observe frame: give that frame as `frame` (a saved observe frame's path, or `device`)".into()
        );
    }
    let (fa, fb) = (image("a", &a, capture)?, image("b", &b, capture)?);
    let frame = frame_source.map(|s| observed("frame", &s, capture)).transpose()?;

    let mut masks = o.masks.clone();
    if let Some(frame) = &frame {
        if o.system_masks {
            masks.extend(system_masks(frame));
        }
        // The nodes' boxes only: the system windows are in by default and are not looked up twice.
        let mut nodes_only = frame.clone();
        nodes_only.windows.retain(|w| !matches!(w.kind.as_str(), "system" | "status_bar"));
        masks.extend(pixels::masks_from_frame(&nodes_only, &o.mask_nodes));
    }
    let mut diff = pixels::diff(&fa, &fb, &o.pixels(masks.clone()))
        .map_err(|e| format!("{e}: scale one to the other first (`screenshot` takes `scale` and `max_size`)"))?;
    if let Some(frame) = &frame {
        pixels::name_regions(&mut diff, frame);
    }
    let mut out = answer(&diff, &o, &masks);
    out["a"] = a.label().into();
    out["b"] = b.label().into();
    Ok(out)
}

/// What a comparison answers, whatever its sources.
fn answer(diff: &pixels::PixelDiff, o: &ShotOptions, masks: &[Bounds]) -> Value {
    let regions: Vec<Value> = diff
        .regions
        .iter()
        .map(|r| {
            let mut v = json!({
                "rect": {"x": r.x, "y": r.y, "width": r.width, "height": r.height},
                "kind": if r.class == Class::Content { "content" } else { "noise" },
                "ssim": r.ssim,
                "shift": r.shift,
                "pixels": r.pixels,
            });
            if let Some(node) = &r.node {
                v["node"] = json!(node);
            }
            v
        })
        .collect();
    let same = match o.pixel_ratio {
        Some(most) => diff.mismatch() <= most,
        None => diff.content().next().is_none(),
    };
    json!({
        "same": same,
        "score": diff.score(),
        "changed_pct": (diff.mismatch() * 100.0 * 1e4).round() / 1e4,
        "regions": regions,
        "metric": metric_name(o.metric),
        "width": diff.width,
        "height": diff.height,
        "compared": diff.compared,
        "differing": diff.differing,
        "antialiased": diff.antialiased,
        "masks": masks.iter().map(rect).collect::<Vec<_>>(),
    })
}

fn screen_compare(capture: &mut dyn Capture, p: &Value) -> Result<Value, String> {
    let o = screen_options(p)?;
    let (a, b) = sources(p)?;
    let (fa, fb) = (observed("a", &a, capture)?, observed("b", &b, capture)?);
    let d = screen::screen(&fa, &fb, &o);
    Ok(json!({
        "same": d.same,
        "score": d.score,
        "reasons": d.reasons,
        "threshold": o.threshold,
        "keep_text": o.keep_text,
        "a": a.label(),
        "b": b.label(),
    }))
}

#[path = "compare_baseline.rs"]
pub(crate) mod baseline;

#[cfg(test)]
#[path = "compare_tests.rs"]
mod tests;
