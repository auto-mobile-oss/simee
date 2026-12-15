//! A recording's input events as an AutoMobile test plan (#1070, design: docs/design/record-playback.md,
//! section 9): the pure half of `recording_export {format: "automobile_plan"}`.
//!
//! The plan is YAML in the shape of AutoMobile's `schemas/test-plan.schema.json` (checked against
//! auto-mobile 0.0.96): `name`, `description`, `platform` and `steps`, each step a `tool` with its
//! parameters beside it and a `label`. Nothing here drives a device.
//!
//! | Event | Step |
//! | --- | --- |
//! | `tap` | `tapAt {x, y}`; held 500 ms or more, `action: longPress` with `durationMs` |
//! | `swipe` | `swipeAt {from, to, durationMs}`, the duration from `duration_ms`, else the event's span, 1 to 3000 |
//! | `type` | `sendKeys` with one `type` command |
//! | `key` | `sendKeys` with one `key` command, for the keys it names (letters, Enter, Tab, Escape, Backspace, Delete, arrows) |
//! | `button` | `pressButton` |
//! | `launch` (app track) | `launchApp {appId}`; `coldBoot: true` unless the call had `restart: false` (`launch` restarts by default) |
//! | `terminate` (app track) | `terminateApp {appId}` |
//!
//! - **Coordinates.** AutoMobile's `tapAt` takes native units: Android pixels as recorded, iOS
//!   points, so an iOS recording's pixels are divided by the screen's scale.
//! - **Timing.** AutoMobile has no sleep tool, so a gap of [`GAP_MS`] or more between one step's end
//!   and the next one's start is a `# wait N ms` comment before the step: the demo's pace, kept for
//!   whoever edits the plan, not a delay the plan makes.
//! - **Platform.** `platform` is `android`, `ios`, or for an Apple TV, Watch or Vision Pro `tvos`, `watchos` or `visionos`.
//! - **Redaction.** The caller redacts the event rows first ([`sim_core::redact::redact_event_row`]);
//!   with [`Options::redacted`] a `type` or `key` step carries a `${...}` placeholder instead of
//!   the content, and a comment says so. A plan with a placeholder doesn't run as is: its
//!   parameter is unset.
//! - **Order.** Steps keep the events' order: sorted by start, ties as recorded.
//! - **Left out.** Events that failed (`ok: false`), on another display, on another track than
//!   `input` (or `app`'s launches and terminations), or of a kind without a step (raw `touch`
//!   samples, edge swipes, scrolls and pinches, which AutoMobile's tools take by element, not by
//!   point) are counted in [`Plan::skipped`], not written.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde_json::Value;

use super::events::Event;

/// A gap this long (milliseconds) between steps is written as a `# wait` comment.
pub const GAP_MS: i64 = 500;

/// A press this long (milliseconds) is a long press, as in AutoMobile's `tapAt`.
const LONG_PRESS_MS: i64 = 500;

/// What to say about the recording.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The plan's `name`: the recording's id.
    pub name: String,
    /// `android` or `ios`, the plan's `platform`, when the recording knows it.
    pub platform: Option<sim_core::platform::Platform>,
    /// Names `tvos`, `watchos` or `visionos` for an Apple device of that form factor.
    pub form_factor: Option<sim_core::form_factor::FormFactor>,
    /// Pixels per point of an iOS device's screen; coordinates are divided by it on iOS.
    pub scale: f64,
    /// The rows went through the redaction rules: content steps get placeholders.
    pub redacted: bool,
}

/// The plan and what it left out.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub yaml: String,
    pub steps: usize,
    /// Steps whose content was withheld (placeholders).
    pub withheld: usize,
    /// Events not written, by `<type>` (or `<type>:<why>`) and count.
    pub skipped: BTreeMap<String, usize>,
}

/// One step before it is written.
struct Step {
    start: i64,
    end: i64,
    tool: &'static str,
    /// `key: value` lines, YAML flow values.
    fields: Vec<(&'static str, String)>,
    label: String,
    note: Option<String>,
    /// The parameter a withheld step reads its content from.
    placeholder: Option<String>,
}

/// `events` as a plan, or why there is none: no step to write.
pub fn build(events: &[Event], opts: &Options) -> Result<Plan, String> {
    let mut skipped: BTreeMap<String, usize> = BTreeMap::new();
    let mut steps = Vec::new();
    let mut withheld = 0;
    let mut placeholders = Vec::new();
    let mut ordered: Vec<&Event> = events.iter().filter(|e| e.track == "input" || is_app_step(e)).collect();
    ordered.sort_by_key(|e| e.t);
    for e in ordered {
        match step(e, opts, withheld + 1) {
            Ok(s) => {
                if let Some(name) = &s.placeholder {
                    withheld += 1;
                    placeholders.push(name.clone());
                }
                steps.push(s);
            }
            Err(why) => *skipped.entry(why).or_default() += 1,
        }
    }
    if steps.is_empty() {
        let mut msg = String::from(
            "the recording has no taps, swipes, typed text, keys, buttons or app launches on its input and app tracks to make a plan of",
        );
        if !skipped.is_empty() {
            let left: Vec<String> = skipped.iter().map(|(k, n)| format!("{k} x{n}")).collect();
            let _ = write!(msg, " (left out: {})", left.join(", "));
        }
        return Err(msg);
    }
    let mut yaml = String::new();
    let _ = writeln!(yaml, "# An AutoMobile test plan from a simee recording (auto-mobile 0.0.96 plan schema).");
    let _ = writeln!(yaml, "name: {}", quote(&opts.name));
    let _ = writeln!(yaml, "description: {}", quote(&format!("{} input steps of recording {}", steps.len(), opts.name)));
    if let Some(platform) = plan_platform(opts) {
        let _ = writeln!(yaml, "platform: {platform}");
    }
    if withheld > 0 {
        // The placeholders are parameters the person fills in: mark them sensitive.
        yaml.push_str("secretParameters:\n");
        for name in &placeholders {
            let _ = writeln!(yaml, "  - {name}");
        }
    }
    yaml.push_str("steps:\n");
    let mut prev_end: Option<i64> = None;
    for s in &steps {
        if let Some(end) = prev_end {
            let gap = (s.start - end) / 1_000_000;
            if gap >= GAP_MS {
                let _ = writeln!(yaml, "  # wait {gap} ms");
            }
        }
        prev_end = Some(prev_end.map_or(s.end, |p| p.max(s.end)));
        if let Some(note) = &s.note {
            let _ = writeln!(yaml, "  # {note}");
        }
        let _ = writeln!(yaml, "  - tool: {}", s.tool);
        for (k, v) in &s.fields {
            let _ = writeln!(yaml, "    {k}: {v}");
        }
        let _ = writeln!(yaml, "    label: {}", quote(&s.label));
    }
    Ok(Plan { steps: steps.len(), yaml, withheld, skipped })
}

/// The plan's `platform`: the schema's `tvos`, `watchos` and `visionos` for those Apple form factors.
fn plan_platform(opts: &Options) -> Option<&'static str> {
    use sim_core::form_factor::FormFactor;
    use sim_core::platform::Platform;
    Some(match (opts.platform?, opts.form_factor) {
        (Platform::Android, _) => "android",
        (Platform::Ios, Some(FormFactor::Tv)) => "tvos",
        (Platform::Ios, Some(FormFactor::Watch)) => "watchos",
        (Platform::Ios, Some(FormFactor::Vision)) => "visionos",
        (Platform::Ios, _) => "ios",
    })
}

fn step(e: &Event, opts: &Options, n: usize) -> Result<Step, String> {
    if e.ok == Some(false) {
        return Err(format!("{}:failed", e.kind));
    }
    let a = &e.args;
    if let Some(d) = a.get("display").and_then(Value::as_str)
        && d != "main"
    {
        return Err(format!("{}:display {d}", e.kind));
    }
    let end = e.t.saturating_add(e.d_ns.unwrap_or(0).max(0));
    let (start, num) = (e.t, |k: &str| a.get(k).and_then(Value::as_f64));
    let scale = if opts.platform == Some(sim_core::platform::Platform::Ios) && opts.scale > 0.0 { opts.scale } else { 1.0 };
    let unit = |v: f64| fmt_num(v / scale);
    let step = |tool, fields: Vec<(&'static str, String)>, label: String, note: Option<String>| Step {
        start,
        end,
        tool,
        fields,
        label,
        note,
        placeholder: None,
    };
    match e.kind.as_str() {
        "tap" => {
            let (Some(x), Some(y)) = (num("x"), num("y")) else { return Err("tap:no coordinates".into()) };
            let hold = num("hold_ms").map_or(0, |h| h as i64);
            let mut fields = vec![("x", unit(x)), ("y", unit(y))];
            let label = if hold >= LONG_PRESS_MS {
                fields.push(("action", "longPress".into()));
                fields.push(("durationMs", hold.min(10_000).to_string()));
                format!("Long press at {}, {}", unit(x), unit(y))
            } else {
                format!("Tap at {}, {}", unit(x), unit(y))
            };
            Ok(step("tapAt", fields, label, None))
        }
        "swipe" => {
            if a.get("edge").is_some_and(|v| !v.is_null()) {
                return Err("swipe:edge".into());
            }
            let (Some(x1), Some(y1), Some(x2), Some(y2)) = (num("x1"), num("y1"), num("x2"), num("y2")) else {
                return Err("swipe:no coordinates".into());
            };
            let ms = num("duration_ms").map_or_else(|| e.d_ns.unwrap_or(0) / 1_000_000, |d| d as i64).clamp(1, 3000);
            let fields = vec![
                ("from", format!("{{x: {}, y: {}}}", unit(x1), unit(y1))),
                ("to", format!("{{x: {}, y: {}}}", unit(x2), unit(y2))),
                ("durationMs", ms.to_string()),
            ];
            Ok(step("swipeAt", fields, format!("Swipe from {}, {} to {}, {}", unit(x1), unit(y1), unit(x2), unit(y2)), None))
        }
        "type" => {
            let command = if opts.redacted {
                format!("{{action: type, text: {}}}", quote(&format!("${{TYPED_TEXT_{n}}}")))
            } else {
                let Some(text) = a.get("text").and_then(Value::as_str) else { return Err("type:no text".into()) };
                format!("{{action: type, text: {}, operation: insert}}", quote(text))
            };
            let note = opts.redacted.then(|| format!("text withheld: set TYPED_TEXT_{n} to what was typed before running"));
            let mut s = step("sendKeys", vec![("commands", format!("[{command}]"))], "Type text".into(), note);
            s.placeholder = opts.redacted.then(|| format!("TYPED_TEXT_{n}"));
            Ok(s)
        }
        "key" => {
            let (key, note) = if opts.redacted {
                (format!("${{KEY_{n}}}"), Some(format!("key withheld: set KEY_{n} to the key pressed before running")))
            } else {
                let Some(usage) = a.get("usage").and_then(Value::as_u64) else { return Err("key:no usage".into()) };
                let Some(name) = key_name(usage) else { return Err("key:no sendKeys name".into()) };
                (name, None)
            };
            let command = format!("{{action: key, key: {}}}", quote(&key));
            let mut s = step("sendKeys", vec![("commands", format!("[{command}]"))], format!("Press key {key}"), note);
            s.placeholder = opts.redacted.then(|| format!("KEY_{n}"));
            Ok(s)
        }
        "button" => {
            let Some(name) = a.get("button").and_then(Value::as_str) else { return Err("button:no name".into()) };
            let Some(button) = button_name(name) else { return Err("button:no pressButton name".into()) };
            let mut fields = vec![("button", button.to_owned())];
            if let Some(h) = num("hold_ms").filter(|h| *h >= 100.0) {
                fields.push(("durationMs", (h as i64).min(10_000).to_string()));
            }
            Ok(step("pressButton", fields, format!("Press {name}"), None))
        }
        "launch" | "terminate" => {
            // The bundle id is the app, not content: a plan without it launches nothing.
            let Some(app) = a.get("bundle_id").and_then(Value::as_str).filter(|b| !b.is_empty()) else {
                return Err(format!("{}:no bundle_id", e.kind));
            };
            if e.kind == "terminate" {
                return Ok(step("terminateApp", vec![("appId", quote(app))], format!("Terminate {app}"), None));
            }
            let mut fields = vec![("appId", quote(app))];
            if a.get("restart").and_then(Value::as_bool) != Some(false) {
                fields.push(("coldBoot", "true".into()));
            }
            Ok(step("launchApp", fields, format!("Launch {app}"), None))
        }
        other => Err(other.to_owned()),
    }
}

/// An app-track event the plan has a step for.
fn is_app_step(e: &Event) -> bool {
    e.track == "app" && matches!(e.kind.as_str(), "launch" | "terminate")
}

/// `sendKeys`' name for a HID keyboard usage (page 0x07), for the keys it takes.
fn key_name(usage: u64) -> Option<String> {
    Some(
        match usage {
            0x04..=0x1d => return char::from_u32(u32::try_from(usage).ok()? - 0x04 + u32::from(b'a')).map(String::from),
            0x28 => "enter",
            0x29 => "escape",
            0x2a => "backspace",
            0x2b => "tab",
            0x4c => "delete",
            0x4f => "arrow_right",
            0x50 => "arrow_left",
            0x51 => "arrow_down",
            0x52 => "arrow_up",
            _ => return None,
        }
        .to_owned(),
    )
}

/// `pressButton`'s name for one of simee's buttons.
fn button_name(button: &str) -> Option<&'static str> {
    Some(match button {
        "home" => "home",
        "lock" => "lock",
        "siri" => "siri",
        "action" => "action",
        "back" => "back",
        "volume-up" => "volume_up",
        "volume-down" => "volume_down",
        "recents" => "recent",
        "menu" => "menu",
        "up" => "up",
        "down" => "down",
        "left" => "left",
        "right" => "right",
        "select" => "select",
        "play-pause" => "playPause",
        _ => return None,
    })
}

/// A coordinate with at most two decimals and no trailing zeros.
fn fmt_num(v: f64) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// A YAML double-quoted string (JSON's escapes are YAML's).
fn quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

#[cfg(test)]
mod tests;
