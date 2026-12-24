//! `accessibility` and `accessibility_reset` (#674): the display and text accommodations a user
//! turns on, by one set of field names on both platforms. Which setting each field is on a
//! platform, whether it is supported at an API level, whether an app must relaunch to show it,
//! whether it shows in a captured frame, the commands that set and read it, and the check that a
//! reading is what was set. No I/O: a caller supplies [`Exec`], which runs one command and says
//! what it printed.
//!
//! Android's commands are `settings put|get|delete`; iOS's is `defaults` in the device's
//! `com.apple.Accessibility` domain, and only `InvertColorsEnabled`, `ReduceMotionEnabled` (with
//! its change notification, #473) and `VoiceOverTouchEnabled` (with its own, and the launchd service
//! it is for, #4753) are verified to take effect there (docs/api.md "Accessibility"),
//! so the other iOS fields answer unavailable with a reason.

use serde::{Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::android_settings::{self as android, Argv, FontSize};
use crate::platform::Platform;

/// `settings put secure font_weight_adjustment`: API 31 added bold text.
pub const BOLD_TEXT_API: u32 = 31;
/// `reduce_bright_colors_activated`: API 31 added extra dim.
pub const EXTRA_DIM_API: u32 = 31;
/// `contrast_level`: API 34 added the system color contrast.
pub const CONTRAST_LEVEL_API: u32 = 34;
/// The `font_weight_adjustment` Android's Bold text switch writes.
const BOLD_ADJUSTMENT: u32 = 300;
/// iOS's accessibility preference domain.
const IOS_DOMAIN: &str = "com.apple.Accessibility";
/// The Darwin notification iOS's accessibility settings post after `ReduceMotionEnabled` changes;
/// running apps and SpringBoard reread the preference on it.
pub const IOS_REDUCE_MOTION_CHANGED: &str = "com.apple.accessibility.reduce.motion.status.changed";

/// The Darwin notification that `VoiceOverTouchEnabled` changed.
pub const IOS_VOICEOVER_CHANGED: &str = "com.apple.accessibility.VoiceOverStatusDidChange";
/// VoiceOver itself: the device's launchd service. It is on while this runs.
const IOS_VOICEOVER: &str = "com.apple.VoiceOverTouch";
/// How often, and how many times, VoiceOver is asked after a change whether it has started or
/// ended: AutoMobile's 10 s.
const VOICEOVER_POLL: std::time::Duration = std::time::Duration::from_millis(250);
const VOICEOVER_POLLS: u32 = 40;

/// One accommodation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    TextSize,
    BoldText,
    IncreaseContrast,
    ReduceMotion,
    ReduceTransparency,
    ColorFilter,
    Invert,
    Magnification,
    ExtraDim,
    VoiceOver,
}

/// Every field, in the order an answer lists them.
pub const FIELDS: [Field; 10] = [
    Field::TextSize,
    Field::BoldText,
    Field::IncreaseContrast,
    Field::ReduceMotion,
    Field::ReduceTransparency,
    Field::ColorFilter,
    Field::Invert,
    Field::Magnification,
    Field::ExtraDim,
    Field::VoiceOver,
];

/// The color filters Android's daltonizer has: `accessibility_display_daltonizer`'s values.
pub const FILTERS: [(&str, u32); 4] = [("protanomaly", 11), ("deuteranomaly", 12), ("tritanomaly", 13), ("grayscale", 0)];

impl Field {
    /// The parameter and answer key.
    pub fn name(self) -> &'static str {
        match self {
            Field::TextSize => "text_size",
            Field::BoldText => "bold_text",
            Field::IncreaseContrast => "increase_contrast",
            Field::ReduceMotion => "reduce_motion",
            Field::ReduceTransparency => "reduce_transparency",
            Field::ColorFilter => "color_filter",
            Field::Invert => "invert",
            Field::Magnification => "magnification",
            Field::ExtraDim => "extra_dim",
            Field::VoiceOver => "voiceover",
        }
    }
}

/// A field's `supported`: yes, only after an app relaunches, or no.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Supported {
    Yes,
    Partial,
    No,
}

impl Serialize for Supported {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Supported::Yes => s.serialize_bool(true),
            Supported::Partial => s.serialize_str("partial"),
            Supported::No => s.serialize_bool(false),
        }
    }
}

/// What a platform does with a field at an API level.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Support {
    pub supported: Supported,
    /// A running app keeps its old look until it relaunches.
    pub needs_relaunch: bool,
    /// Whether the change shows in a captured frame: `false` where the system applies it but the
    /// emulator's capture doesn't include it, `null` where it hasn't been checked.
    pub rendered_in_captures: Option<bool>,
    pub note: Option<String>,
}

impl Support {
    fn yes(rendered: Option<bool>, note: &str) -> Support {
        Support { supported: Supported::Yes, needs_relaunch: false, rendered_in_captures: rendered, note: some(note) }
    }

    fn no(note: &str) -> Support {
        Support { supported: Supported::No, needs_relaunch: false, rendered_in_captures: None, note: some(note) }
    }

    /// Whether the field can be set.
    pub fn available(&self) -> bool {
        self.supported != Supported::No
    }
}

fn some(note: &str) -> Option<String> {
    (!note.is_empty()).then(|| note.to_owned())
}

const NOT_IN_CAPTURES: &str =
    "applied by the system, but the emulator's captured frames and the display don't include it (the settings read back)";

/// What `platform` does with `field` on a guest of API level `api` (Android; ignored on iOS).
pub fn support(platform: Platform, field: Field, api: u32) -> Support {
    match platform {
        Platform::Android => android_support(field, api),
        Platform::Ios => ios_support(field),
    }
}

fn android_support(field: Field, api: u32) -> Support {
    match field {
        Field::TextSize => Support::yes(Some(true), "system font_scale; open apps re-lay out"),
        Field::BoldText if api < BOLD_TEXT_API => Support::no("bold text (font_weight_adjustment) needs API 31"),
        Field::BoldText => Support::yes(Some(true), "secure font_weight_adjustment 300; open activities re-render"),
        Field::IncreaseContrast if api >= CONTRAST_LEVEL_API => {
            Support::yes(Some(true), "high-contrast text and the system contrast level (API 34+)")
        }
        Field::IncreaseContrast => Support::yes(Some(true), "high-contrast text"),
        Field::ReduceMotion => Support {
            supported: Supported::Partial,
            needs_relaunch: true,
            rendered_in_captures: None,
            note: some("animation scales to 0; an app reads them when it starts"),
        },
        Field::ReduceTransparency => Support::no("Android has no reduce transparency setting"),
        Field::ColorFilter => Support::yes(Some(false), NOT_IN_CAPTURES),
        Field::Invert => Support::yes(Some(false), NOT_IN_CAPTURES),
        Field::Magnification => Support::yes(None, "the on/off setting; its rendering is not checked"),
        Field::ExtraDim if api < EXTRA_DIM_API => Support::no("extra dim (reduce_bright_colors_activated) needs API 31"),
        Field::ExtraDim => Support::yes(Some(false), NOT_IN_CAPTURES),
        Field::VoiceOver => Support::no("VoiceOver is iOS's screen reader; Android's is TalkBack, an app `settings` turns on"),
    }
}

fn ios_support(field: Field) -> Support {
    match field {
        Field::Invert => Support::yes(Some(true), "InvertColorsEnabled in com.apple.Accessibility; the framebuffer inverts at once"),
        Field::TextSize => Support::no("not through accessibility on iOS: use content_size"),
        Field::IncreaseContrast => Support::no("not through accessibility on iOS: use increase_contrast"),
        Field::BoldText => Support::no("unavailable: EnhancedTextLegibilityEnabled writes but no effect was verified on a simulator"),
        Field::ReduceMotion => Support::yes(
            None,
            "ReduceMotionEnabled in com.apple.Accessibility and its change notification; running apps follow at once (transitions cross-fade)",
        ),
        Field::ReduceTransparency => Support::no("unavailable: no simulator setting was verified to have an effect (#677)"),
        Field::ColorFilter => Support::no("unavailable: the simulator's color filter keys are not known yet (#677)"),
        Field::Magnification => Support::no("unavailable: iOS Zoom is not researched yet (#677)"),
        Field::ExtraDim => Support::no("iOS has no extra dim setting"),
        Field::VoiceOver => Support::yes(
            Some(true),
            "VoiceOverTouchEnabled in com.apple.Accessibility and the VoiceOver service, which must run (or have ended) for it to \
             read so; the first time, iOS shows a \"VoiceOver Gestures\" sheet that stays until OK is pressed",
        ),
    }
}

/// What one field is asked to become.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Want {
    Size(FontSize),
    Flag(bool),
    /// `None` is off.
    Filter(Option<u32>),
}

/// An `accessibility` call's changes, its parameters checked.
#[derive(Debug, PartialEq)]
pub struct Request {
    pub changes: Vec<(Field, Want)>,
}

impl Request {
    /// The fields `p` names; no field at all reads every one.
    pub fn parse(p: &Value) -> Result<Request, String> {
        let mut changes = Vec::new();
        for field in FIELDS {
            let Some(v) = p.get(field.name()).filter(|v| !v.is_null()) else { continue };
            let want = match field {
                Field::TextSize => Want::Size(FontSize::parse(&v.as_str().map_or_else(|| v.to_string(), str::to_owned))?),
                Field::ColorFilter => {
                    let name = v.as_str().ok_or("`color_filter` must be a string")?;
                    match name {
                        "off" => Want::Filter(None),
                        _ => Want::Filter(Some(FILTERS.iter().find(|(n, _)| *n == name).map(|(_, code)| *code).ok_or_else(|| {
                            let names: Vec<_> = FILTERS.iter().map(|(n, _)| *n).collect();
                            format!("unknown color filter `{name}` (off, {})", names.join(", "))
                        })?)),
                    }
                }
                _ => Want::Flag(v.as_bool().ok_or_else(|| format!("`{}` must be true or false", field.name()))?),
            };
            changes.push((field, want));
        }
        Ok(Request { changes })
    }
}

/// How a caller runs one command on the device.
pub trait Exec {
    /// A command that changes something: an error when it failed.
    fn run(&mut self, argv: &Argv) -> Result<String, String>;
    /// A command that reads: its output whatever it exited with.
    fn read(&mut self, argv: &Argv) -> Result<String, String>;
    /// Waits before asking again.
    fn wait(&mut self, time: std::time::Duration) {
        std::thread::sleep(time);
    }
}

fn words(w: &[&str]) -> Argv {
    w.iter().map(|s| (*s).to_owned()).collect()
}

fn put(ns: &str, key: &str, value: &str) -> Argv {
    words(&["settings", "put", ns, key, value])
}

fn get(ns: &str, key: &str) -> Argv {
    words(&["settings", "get", ns, key])
}

fn delete(ns: &str, key: &str) -> Argv {
    words(&["settings", "delete", ns, key])
}

fn flag(on: bool) -> &'static str {
    if on { "1" } else { "0" }
}

/// The commands that put `field` at `want` on Android.
fn android_set(field: Field, want: Want, api: u32) -> Vec<Argv> {
    match (field, want) {
        (Field::TextSize, Want::Size(size)) => vec![size.set()],
        (Field::BoldText, Want::Flag(on)) => {
            vec![put("secure", "font_weight_adjustment", &if on { BOLD_ADJUSTMENT } else { 0 }.to_string())]
        }
        (Field::IncreaseContrast, Want::Flag(on)) => {
            let mut cmds = vec![put("secure", "high_text_contrast_enabled", flag(on))];
            if api >= CONTRAST_LEVEL_API {
                cmds.push(put("secure", "contrast_level", if on { "1.0" } else { "0.0" }));
            }
            cmds
        }
        (Field::ReduceMotion, Want::Flag(on)) => {
            let scale = if on { "0" } else { "1.0" };
            vec![put("global", "transition_animation_scale", scale), put("global", "animator_duration_scale", scale)]
        }
        (Field::ColorFilter, Want::Filter(None)) => vec![put("secure", "accessibility_display_daltonizer_enabled", "0")],
        (Field::ColorFilter, Want::Filter(Some(code))) => vec![
            put("secure", "accessibility_display_daltonizer", &code.to_string()),
            put("secure", "accessibility_display_daltonizer_enabled", "1"),
        ],
        (Field::Invert, Want::Flag(on)) => vec![put("secure", "accessibility_display_inversion_enabled", flag(on))],
        (Field::Magnification, Want::Flag(on)) => vec![put("secure", "accessibility_display_magnification_enabled", flag(on))],
        (Field::ExtraDim, Want::Flag(on)) => vec![put("secure", "reduce_bright_colors_activated", flag(on))],
        _ => Vec::new(),
    }
}

/// The settings `accessibility_reset` deletes on Android.
fn android_reset(api: u32) -> Vec<Argv> {
    let mut cmds = vec![delete("system", "font_scale")];
    if api >= BOLD_TEXT_API {
        cmds.push(delete("secure", "font_weight_adjustment"));
    }
    cmds.push(delete("secure", "high_text_contrast_enabled"));
    if api >= CONTRAST_LEVEL_API {
        cmds.push(delete("secure", "contrast_level"));
    }
    for key in ["transition_animation_scale", "animator_duration_scale"] {
        cmds.push(delete("global", key));
    }
    for key in [
        "accessibility_display_daltonizer_enabled",
        "accessibility_display_daltonizer",
        "accessibility_display_inversion_enabled",
        "accessibility_display_magnification_enabled",
    ] {
        cmds.push(delete("secure", key));
    }
    if api >= EXTRA_DIM_API {
        cmds.push(delete("secure", "reduce_bright_colors_activated"));
    }
    cmds
}

/// A `settings get` answer: `None` for a setting nobody set (`null`).
fn setting(out: &str) -> Option<&str> {
    match out.trim() {
        "" | "null" => None,
        word => Some(word),
    }
}

fn number(out: &str) -> Option<f64> {
    setting(out).and_then(|w| w.parse().ok())
}

/// `field`'s value on Android as the guest holds it.
fn android_read(sh: &mut impl Exec, field: Field) -> Result<Value, String> {
    Ok(match field {
        Field::TextSize => {
            let scale = android::parse_font_scale(&sh.read(&android::font_scale_get())?)?.unwrap_or(android::DEFAULT_FONT_SCALE);
            android::size_of_scale(scale).map_or_else(|| json!(scale), |name| json!(name))
        }
        Field::BoldText => json!(number(&sh.read(&get("secure", "font_weight_adjustment"))?).is_some_and(|n| n > 0.0)),
        Field::IncreaseContrast => json!(setting(&sh.read(&get("secure", "high_text_contrast_enabled"))?) == Some("1")),
        Field::ReduceMotion => {
            let off = |out: String| number(&out).is_some_and(|n| n == 0.0);
            let transition = off(sh.read(&get("global", "transition_animation_scale"))?);
            let animator = off(sh.read(&get("global", "animator_duration_scale"))?);
            json!(transition && animator)
        }
        Field::ColorFilter => {
            if setting(&sh.read(&get("secure", "accessibility_display_daltonizer_enabled"))?) != Some("1") {
                json!("off")
            } else {
                let code = number(&sh.read(&get("secure", "accessibility_display_daltonizer"))?);
                let name = FILTERS.iter().find(|(_, c)| Some(f64::from(*c)) == code).map(|(n, _)| *n);
                json!(name.unwrap_or("other"))
            }
        }
        Field::Invert => json!(setting(&sh.read(&get("secure", "accessibility_display_inversion_enabled"))?) == Some("1")),
        Field::Magnification => json!(setting(&sh.read(&get("secure", "accessibility_display_magnification_enabled"))?) == Some("1")),
        Field::ExtraDim => json!(setting(&sh.read(&get("secure", "reduce_bright_colors_activated"))?) == Some("1")),
        Field::ReduceTransparency | Field::VoiceOver => Value::Null,
    })
}

fn ios_defaults(verb: &str, key: &str, value: Option<&str>) -> Argv {
    let mut cmd = words(&["defaults", verb, IOS_DOMAIN, key]);
    if let Some(v) = value {
        cmd.extend(["-bool".to_owned(), v.to_owned()]);
    }
    cmd
}

/// The `com.apple.Accessibility` key behind an iOS field that has one.
fn ios_key(field: Field) -> Option<&'static str> {
    match field {
        Field::Invert => Some("InvertColorsEnabled"),
        Field::ReduceMotion => Some("ReduceMotionEnabled"),
        Field::VoiceOver => Some("VoiceOverTouchEnabled"),
        _ => None,
    }
}

/// The commands that put an iOS boolean field at `on`: the preference, then the notification
/// that makes running processes reread it, when the field has one. VoiceOver ends on its own (the
/// signal is for one that doesn't, and does nothing when there is none), but doesn't start on its own.
fn ios_set(field: Field, on: bool) -> Vec<Argv> {
    let Some(key) = ios_key(field) else { return Vec::new() };
    let mut cmds = vec![ios_defaults("write", key, Some(if on { "true" } else { "false" }))];
    if field == Field::ReduceMotion {
        cmds.push(words(&["notifyutil", "-p", IOS_REDUCE_MOTION_CHANGED]));
    }
    if field == Field::VoiceOver {
        cmds.push(words(&["notifyutil", "-p", IOS_VOICEOVER_CHANGED]));
        let service = format!("system/{IOS_VOICEOVER}");
        cmds.push(match on {
            true => words(&["launchctl", "kickstart", &service]),
            false => words(&["launchctl", "kill", "SIGTERM", &service]),
        });
    }
    cmds
}

fn ios_read(sh: &mut impl Exec, field: Field) -> Result<Value, String> {
    if field == Field::VoiceOver {
        // The service, not the preference: a preference nothing acted on is not VoiceOver on.
        let out = sh.read(&words(&["launchctl", "list", IOS_VOICEOVER]))?;
        return Ok(json!(out.lines().any(|l| l.trim_start().starts_with("\"PID\" ="))));
    }
    match ios_key(field) {
        Some(key) => {
            let out = sh.read(&ios_defaults("read", key, None))?;
            // A key never written reads as an error naming it; it is off.
            Ok(json!(out.trim() == "1"))
        }
        None => Ok(Value::Null),
    }
}

fn read_field(sh: &mut impl Exec, platform: Platform, field: Field) -> Result<Value, String> {
    match platform {
        Platform::Android => android_read(sh, field),
        Platform::Ios => ios_read(sh, field),
    }
}

/// `field` as it reads once it is `wanted`, or as it still reads when it doesn't get there: only
/// VoiceOver, a process that starts and ends, takes time.
fn settled(sh: &mut impl Exec, platform: Platform, field: Field, wanted: &Value) -> Result<Value, String> {
    let mut now = read_field(sh, platform, field)?;
    for _ in 0..VOICEOVER_POLLS {
        if field != Field::VoiceOver || now == *wanted {
            break;
        }
        sh.wait(VOICEOVER_POLL);
        now = read_field(sh, platform, field)?;
    }
    Ok(now)
}

/// The value a reading must have after `want`.
fn expected(want: Want) -> Value {
    match want {
        Want::Size(size) => {
            let scale = size.scale();
            android::size_of_scale(scale).map_or_else(|| json!(scale), |name| json!(name))
        }
        Want::Flag(on) => json!(on),
        Want::Filter(None) => json!("off"),
        Want::Filter(Some(code)) => json!(FILTERS.iter().find(|(_, c)| *c == code).map_or("other", |(n, _)| n)),
    }
}

/// The platform's `defaults` default for each field, which a reset leaves every field at.
fn default_value(field: Field) -> Value {
    match field {
        Field::TextSize => json!("large"),
        Field::ColorFilter => json!("off"),
        Field::ReduceTransparency => Value::Null,
        _ => json!(false),
    }
}

/// The answer: every field's support at this API level and, where supported, its value as read
/// from the device, plus the commands that changed something.
fn answer(sh: &mut impl Exec, platform: Platform, api: u32, ran: Vec<String>) -> Result<Value, String> {
    let mut fields = Map::new();
    for field in FIELDS {
        let sup = support(platform, field, api);
        let mut entry = serde_json::to_value(&sup).map_err(|e| e.to_string())?;
        if sup.available() {
            entry["value"] = read_field(sh, platform, field)?;
        }
        fields.insert(field.name().to_owned(), entry);
    }
    Ok(json!({"fields": fields, "commands": ran}))
}

/// Refuses a request that names a field the platform can't change, before anything runs.
pub fn check(platform: Platform, api: u32, req: &Request) -> Result<(), String> {
    for (field, _) in &req.changes {
        let sup = support(platform, *field, api);
        if !sup.available() {
            return Err(format!("`{}` is unavailable on {}: {}", field.name(), platform.as_str(), sup.note.unwrap_or_default()));
        }
    }
    Ok(())
}

/// Sets the fields `req` names, reads every field back, and fails when a changed field doesn't
/// read as set. A field the platform can't change is refused before anything runs.
pub fn apply(sh: &mut impl Exec, platform: Platform, api: u32, req: &Request) -> Result<Value, String> {
    check(platform, api, req)?;
    let mut ran = Vec::new();
    for (field, want) in &req.changes {
        for cmd in set_commands(platform, *field, *want, api) {
            sh.run(&cmd)?;
            ran.push(cmd.join(" "));
        }
        let wanted = expected(*want);
        let now = settled(sh, platform, *field, &wanted)?;
        if now != wanted {
            return Err(format!("{} reads {now} after setting {wanted}", field.name()));
        }
    }
    answer(sh, platform, api, ran)
}

/// Puts every field back to its default and checks each reads as one.
pub fn reset(sh: &mut impl Exec, platform: Platform, api: u32) -> Result<Value, String> {
    let mut ran = Vec::new();
    let cmds = match platform {
        Platform::Android => android_reset(api),
        Platform::Ios => [Field::VoiceOver, Field::Invert, Field::ReduceMotion].into_iter().flat_map(|f| ios_set(f, false)).collect(),
    };
    for cmd in cmds {
        sh.run(&cmd)?;
        ran.push(cmd.join(" "));
    }
    if platform == Platform::Ios {
        settled(sh, platform, Field::VoiceOver, &json!(false))?;
    }
    let out = answer(sh, platform, api, ran)?;
    for field in FIELDS {
        if let Some(now) = out["fields"][field.name()].get("value")
            && *now != default_value(field)
        {
            return Err(format!("{} reads {now} after the reset", field.name()));
        }
    }
    Ok(out)
}

fn set_commands(platform: Platform, field: Field, want: Want, api: u32) -> Vec<Argv> {
    match (platform, field, want) {
        (Platform::Android, ..) => android_set(field, want, api),
        (Platform::Ios, Field::Invert | Field::ReduceMotion | Field::VoiceOver, Want::Flag(on)) => ios_set(field, on),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// A guest or device whose settings are a map; the commands it answers are the ones above.
    #[derive(Default)]
    struct Fake {
        store: BTreeMap<String, String>,
        log: Vec<String>,
        /// Settings that ignore a put.
        inert: bool,
        /// How many reads VoiceOver's service takes to start or end.
        lag: u32,
    }

    impl Fake {
        fn answer(&mut self, argv: &Argv, mutate: bool) -> String {
            let w: Vec<&str> = argv.iter().map(String::as_str).collect();
            match w.as_slice() {
                ["settings", "put", ns, key, v] => {
                    if mutate && !self.inert {
                        self.store.insert(format!("{ns}/{key}"), (*v).to_owned());
                    }
                    String::new()
                }
                ["settings", "delete", ns, key] => {
                    self.store.remove(&format!("{ns}/{key}"));
                    "Deleted 1 rows\n".into()
                }
                ["settings", "get", ns, key] => self.store.get(&format!("{ns}/{key}")).cloned().unwrap_or_else(|| "null".into()),
                ["defaults", "write", _, key, "-bool", v] => {
                    if !self.inert {
                        self.store.insert((*key).to_owned(), if *v == "true" { "1" } else { "0" }.into());
                    }
                    String::new()
                }
                ["notifyutil", "-p", name] => {
                    assert!([IOS_REDUCE_MOTION_CHANGED, IOS_VOICEOVER_CHANGED].contains(name), "{name}");
                    String::new()
                }
                ["launchctl", verb, .., "system/com.apple.VoiceOverTouch"] => {
                    if !self.inert {
                        self.store.insert("starting".into(), (*verb == "kickstart").to_string());
                    }
                    String::new()
                }
                ["launchctl", "list", "com.apple.VoiceOverTouch"] => {
                    if self.lag > 0 {
                        self.lag -= 1;
                    } else if let Some(on) = self.store.remove("starting") {
                        self.store.insert("vot".into(), on);
                    }
                    let pid = if self.store.get("vot").is_some_and(|on| on == "true") { "\t\"PID\" = 5923;\n" } else { "" };
                    format!("{{\n\t\"Label\" = \"com.apple.VoiceOverTouch\";\n{pid}}};\n")
                }
                ["defaults", "read", _, key] => self
                    .store
                    .get(*key)
                    .cloned()
                    .unwrap_or_else(|| format!("The domain/default pair of ({IOS_DOMAIN}, {key}) does not exist\n")),
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    impl Exec for Fake {
        fn run(&mut self, argv: &Argv) -> Result<String, String> {
            self.log.push(argv.join(" "));
            Ok(self.answer(argv, true))
        }

        fn read(&mut self, argv: &Argv) -> Result<String, String> {
            Ok(self.answer(argv, false))
        }

        fn wait(&mut self, _: std::time::Duration) {}
    }

    fn req(p: Value) -> Request {
        Request::parse(&p).expect("request")
    }

    fn value(out: &Value, field: &str) -> Value {
        out["fields"][field]["value"].clone()
    }

    #[test]
    fn a_request_names_fields_and_checks_their_values() {
        assert_eq!(req(json!({})).changes, []);
        let r = req(json!({"bold_text": true, "color_filter": "grayscale", "text_size": "extra-large", "invert": null}));
        assert_eq!(r.changes.iter().map(|(f, _)| f.name()).collect::<Vec<_>>(), ["text_size", "bold_text", "color_filter"]);
        assert_eq!(r.changes[2].1, Want::Filter(Some(0)));
        assert_eq!(req(json!({"color_filter": "off"})).changes[0].1, Want::Filter(None));
        assert!(
            Request::parse(&json!({"color_filter": "sepia"}))
                .expect_err("filter")
                .starts_with("unknown color filter `sepia` (off, protanomaly")
        );
        assert_eq!(Request::parse(&json!({"invert": "yes"})), Err("`invert` must be true or false".into()));
        assert!(Request::parse(&json!({"text_size": "huge"})).expect_err("size").starts_with("unknown size `huge`"));
    }

    #[test]
    fn android_sets_every_field_and_reads_each_back() {
        let mut g = Fake::default();
        let r = req(json!({
            "text_size": "extra-large", "bold_text": true, "increase_contrast": true, "reduce_motion": true,
            "color_filter": "deuteranomaly", "invert": true, "magnification": true, "extra_dim": true
        }));
        let out = apply(&mut g, Platform::Android, 36, &r).expect("apply");
        assert_eq!(value(&out, "text_size"), "extra-large");
        assert_eq!(value(&out, "bold_text"), true);
        assert_eq!(value(&out, "increase_contrast"), true);
        assert_eq!(value(&out, "reduce_motion"), true);
        assert_eq!(value(&out, "color_filter"), "deuteranomaly");
        assert_eq!(value(&out, "invert"), true);
        assert_eq!(value(&out, "magnification"), true);
        assert_eq!(value(&out, "extra_dim"), true);
        assert_eq!(g.store["secure/font_weight_adjustment"], "300");
        assert_eq!(g.store["secure/contrast_level"], "1.0");
        assert_eq!(g.store["secure/accessibility_display_daltonizer"], "12");
        assert_eq!(g.store["global/animator_duration_scale"], "0");
        assert_eq!(out["commands"].as_array().expect("commands").len(), 11);
        // No reduce transparency on Android, said in the answer.
        assert_eq!(out["fields"]["reduce_transparency"]["supported"], false);
        assert!(out["fields"]["reduce_transparency"].get("value").is_none());
    }

    #[test]
    fn android_fields_turn_off_and_grayscale_is_the_zero_daltonizer() {
        let mut g = Fake::default();
        apply(&mut g, Platform::Android, 34, &req(json!({"color_filter": "grayscale", "bold_text": true}))).expect("on");
        assert_eq!(g.store["secure/accessibility_display_daltonizer"], "0");
        let out = apply(&mut g, Platform::Android, 34, &req(json!({"color_filter": "off", "bold_text": false, "reduce_motion": false})))
            .expect("off");
        assert_eq!(
            (value(&out, "color_filter"), value(&out, "bold_text"), value(&out, "reduce_motion")),
            (json!("off"), json!(false), json!(false))
        );
        assert_eq!(g.store["global/transition_animation_scale"], "1.0");
    }

    #[test]
    fn support_follows_the_api_level_and_says_what_a_capture_shows() {
        let old = support(Platform::Android, Field::BoldText, 30);
        assert_eq!(old.supported, Supported::No);
        assert!(!support(Platform::Android, Field::ExtraDim, 30).available());
        assert!(support(Platform::Android, Field::BoldText, 31).available());
        assert!(support(Platform::Android, Field::IncreaseContrast, 34).note.expect("note").contains("API 34"));
        let motion = support(Platform::Android, Field::ReduceMotion, 36);
        assert_eq!((motion.supported, motion.needs_relaunch), (Supported::Partial, true));
        for f in [Field::Invert, Field::ColorFilter, Field::ExtraDim] {
            let s = support(Platform::Android, f, 36);
            assert_eq!((s.supported, s.rendered_in_captures), (Supported::Yes, Some(false)), "{f:?}");
        }
        for f in [Field::BoldText, Field::IncreaseContrast, Field::TextSize] {
            assert_eq!(support(Platform::Android, f, 36).rendered_in_captures, Some(true), "{f:?}");
        }
        let json = serde_json::to_value(support(Platform::Android, Field::ReduceMotion, 36)).expect("json");
        assert_eq!(json["supported"], "partial");
        // Below API 31 the answer lists bold text as unsupported with no value.
        let mut g = Fake::default();
        let out = apply(&mut g, Platform::Android, 30, &req(json!({}))).expect("read");
        assert_eq!(out["fields"]["bold_text"]["supported"], false);
        assert!(out["fields"]["bold_text"].get("value").is_none());
        let err = apply(&mut g, Platform::Android, 30, &req(json!({"bold_text": true}))).expect_err("refused");
        assert!(err.starts_with("`bold_text` is unavailable on android: bold text"), "{err}");
        assert!(g.log.is_empty(), "nothing ran before the refusal");
    }

    #[test]
    fn a_setting_that_does_not_stick_is_an_error() {
        let mut g = Fake { inert: true, ..Fake::default() };
        let err = apply(&mut g, Platform::Android, 36, &req(json!({"invert": true}))).expect_err("inert");
        assert_eq!(err, "invert reads false after setting true");
    }

    #[test]
    fn reset_deletes_what_was_set_and_checks_the_defaults() {
        let mut g = Fake::default();
        apply(&mut g, Platform::Android, 34, &req(json!({"text_size": 8, "bold_text": true, "invert": true, "extra_dim": true})))
            .expect("set");
        let out = reset(&mut g, Platform::Android, 34).expect("reset");
        assert!(g.store.is_empty(), "{:?}", g.store);
        assert_eq!(value(&out, "text_size"), "large");
        assert_eq!(value(&out, "invert"), false);
        assert!(out["commands"].as_array().expect("commands").iter().all(|c| c.as_str().is_some_and(|c| c.starts_with("settings delete"))));
        // API 30 has no bold text or extra dim to delete.
        assert!(!android_reset(30).iter().any(|c| c[3] == "font_weight_adjustment" || c[3] == "reduce_bright_colors_activated"));
    }

    #[test]
    fn ios_has_invert_and_reduce_motion_and_answers_unavailable_for_the_rest() {
        let mut g = Fake::default();
        let out = apply(&mut g, Platform::Ios, 0, &req(json!({"invert": true}))).expect("invert");
        assert_eq!(g.log, ["defaults write com.apple.Accessibility InvertColorsEnabled -bool true"]);
        assert_eq!(value(&out, "invert"), true);
        assert_eq!(out["fields"]["invert"]["rendered_in_captures"], true);
        assert_eq!(value(&out, "reduce_motion"), false);
        for f in FIELDS.iter().filter(|f| !matches!(f, Field::Invert | Field::ReduceMotion | Field::VoiceOver)) {
            assert_eq!(out["fields"][f.name()]["supported"], false, "{f:?}");
            assert!(out["fields"][f.name()]["note"].is_string(), "{f:?}");
        }
        let err = apply(&mut g, Platform::Ios, 0, &req(json!({"bold_text": true}))).expect_err("unavailable");
        assert!(err.starts_with("`bold_text` is unavailable on ios: unavailable:"), "{err}");
        let out = reset(&mut g, Platform::Ios, 0).expect("reset");
        assert_eq!(value(&out, "invert"), false);
        assert_eq!(value(&out, "reduce_motion"), false);
        // A key never written reads as off.
        assert_eq!(value(&apply(&mut Fake::default(), Platform::Ios, 0, &req(json!({}))).expect("read"), "invert"), false);
    }

    #[test]
    fn ios_voiceover_is_on_once_its_service_runs_and_off_once_it_ends() {
        let mut g = Fake { lag: 3, ..Fake::default() };
        assert_eq!(value(&apply(&mut g, Platform::Ios, 0, &req(json!({}))).expect("read"), "voiceover"), false);
        g.lag = 3;
        let on = apply(&mut g, Platform::Ios, 0, &req(json!({"voiceover": true}))).expect("on");
        assert_eq!(value(&on, "voiceover"), true);
        assert_eq!(
            g.log,
            [
                "defaults write com.apple.Accessibility VoiceOverTouchEnabled -bool true",
                "notifyutil -p com.apple.accessibility.VoiceOverStatusDidChange",
                "launchctl kickstart system/com.apple.VoiceOverTouch",
            ]
        );
        g.lag = 3;
        assert_eq!(value(&apply(&mut g, Platform::Ios, 0, &req(json!({"voiceover": false}))).expect("off"), "voiceover"), false);
        assert_eq!(g.log.last().map(String::as_str), Some("launchctl kill SIGTERM system/com.apple.VoiceOverTouch"));
        apply(&mut g, Platform::Ios, 0, &req(json!({"voiceover": true}))).expect("on again");
        g.lag = 3;
        assert_eq!(value(&reset(&mut g, Platform::Ios, 0).expect("reset"), "voiceover"), false);
        // The preference written and no service is not VoiceOver on.
        let mut inert = Fake { inert: true, ..Fake::default() };
        let e = apply(&mut inert, Platform::Ios, 0, &req(json!({"voiceover": true}))).expect_err("inert");
        assert_eq!(e, "voiceover reads false after setting true");
        let e = apply(&mut g, Platform::Android, 36, &req(json!({"voiceover": true}))).expect_err("android");
        assert!(e.contains("TalkBack"), "{e}");
    }

    #[test]
    fn ios_reduce_motion_writes_the_preference_then_posts_its_notification() {
        let mut g = Fake::default();
        let out = apply(&mut g, Platform::Ios, 0, &req(json!({"reduce_motion": true}))).expect("reduce motion");
        assert_eq!(
            g.log,
            [
                "defaults write com.apple.Accessibility ReduceMotionEnabled -bool true",
                "notifyutil -p com.apple.accessibility.reduce.motion.status.changed",
            ]
        );
        assert_eq!(value(&out, "reduce_motion"), true);
        assert_eq!(out["fields"]["reduce_motion"]["supported"], true);
        assert_eq!(out["fields"]["reduce_motion"]["needs_relaunch"], false);
        g.log.clear();
        let out = reset(&mut g, Platform::Ios, 0).expect("reset");
        assert_eq!(value(&out, "reduce_motion"), false);
        // The reset turns each field off and posts the change, so running apps follow.
        assert!(g.log.iter().any(|c| c == "defaults write com.apple.Accessibility ReduceMotionEnabled -bool false"), "{:?}", g.log);
        assert_eq!(g.log.last().map(String::as_str), Some("notifyutil -p com.apple.accessibility.reduce.motion.status.changed"));
        // A setting that doesn't take is an error, not a quiet success.
        let mut inert = Fake { inert: true, ..Fake::default() };
        let err = apply(&mut inert, Platform::Ios, 0, &req(json!({"reduce_motion": true}))).expect_err("inert");
        assert_eq!(err, "reduce_motion reads false after setting true");
    }
}
