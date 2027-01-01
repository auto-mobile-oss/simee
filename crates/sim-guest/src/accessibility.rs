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
//! it is for, #4753, and `AutomationTrueTouch`, #673) are verified to take effect there (docs/api.md "Accessibility"),
//! so the other iOS fields answer unavailable with a reason.

use serde::{Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::ctrlproxy::android::{SERVICES_KEY, join_services, parse_services};
use sim_core::android_settings::{self as android, Argv, FontSize};
use sim_core::platform::Platform;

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
/// The preference that has VoiceOver take a touch screen's touches (HID page 13, usage 4), which a
/// simulator's are. VoiceOver reads it as it starts: without it, iOS 26.5's leaves every touch to the
/// app, and its gestures do nothing (#673). iOS 27.2's takes them either way.
const IOS_READER_TOUCHES: &str = "AutomationTrueTouch";
/// How often, and how many times, VoiceOver is asked after a change whether it has started or
/// ended: AutoMobile's 10 s.
const VOICEOVER_POLL: std::time::Duration = std::time::Duration::from_millis(250);
const VOICEOVER_POLLS: u32 = 40;

/// Android's screen reader (#673): Google's package, and how its service's class ends in every build
/// of it, a vendor's included.
const TALKBACK: &str = "com.google.android.marvin.talkback";
const TALKBACK_CLASS: &str = ".TalkBackService";
/// The permission TalkBack asks for the first time it starts (API 33+).
const TALKBACK_ASKS: &str = "android.permission.POST_NOTIFICATIONS";
/// How many [`VOICEOVER_POLL`]s its prompt is waited for: AutoMobile's 4 s.
const PROMPT_POLLS: u32 = 16;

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
    TalkBack,
}

/// Every field, in the order an answer lists them.
pub const FIELDS: [Field; 11] = [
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
    Field::TalkBack,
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
            Field::TalkBack => "talkback",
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
        Field::VoiceOver => Support::no("VoiceOver is iOS's screen reader; Android's is `talkback`"),
        Field::TalkBack => Support::yes(
            Some(true),
            "TalkBack's service in enabled_accessibility_services; on while the system has bound it and explores by touch. The first \
             time it asks to send notifications over the app, which `blocking_prompt` names",
        ),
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
        Field::TalkBack => Support::no("TalkBack is Android's screen reader; iOS's is `voiceover`"),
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
        Field::TalkBack => {
            let on = talkback_services(sh)?.iter().any(|s| s.ends_with(TALKBACK_CLASS));
            json!(on && talkback_runs(&sh.read(&words(&["dumpsys", "accessibility"]))?))
        }
        Field::ReduceTransparency | Field::VoiceOver => Value::Null,
    })
}

fn talkback_services(sh: &mut impl Exec) -> Result<Vec<String>, String> {
    Ok(parse_services(&sh.read(&get("secure", SERVICES_KEY))?))
}

/// Whether `dumpsys accessibility` says touches explore the screen for a service it has bound: a
/// setting alone is not TalkBack on (a service that crashes at its start leaves the setting).
fn talkback_runs(dump: &str) -> bool {
    dump.contains("touchExplorationEnabled=true")
        && dump.lines().filter_map(|l| l.split_once("Bound services:")).any(|(_, bound)| bound.contains("Service["))
}

/// The commands that turn TalkBack on or off, every other accessibility service left as it is.
fn talkback_set(sh: &mut impl Exec, on: bool) -> Result<Vec<Argv>, String> {
    let mut services = talkback_services(sh)?;
    let mut cmds = Vec::new();
    if on {
        let listed = |out: String| out.lines().any(|l| l.trim() == format!("package:{TALKBACK}"));
        if !listed(sh.read(&words(&["pm", "list", "packages", "-e", TALKBACK]))?) {
            if !listed(sh.read(&words(&["pm", "list", "packages", "-d", TALKBACK]))?) {
                return Err(format!("TalkBack isn't installed: this system image has no {TALKBACK} (a Google APIs or Play image does)"));
            }
            // A slim profile turns the package off.
            cmds.push(words(&["pm", "enable", "--user", "current", TALKBACK]));
        }
        if !services.iter().any(|s| s.ends_with(TALKBACK_CLASS)) {
            services.push(format!("{TALKBACK}/{TALKBACK}{TALKBACK_CLASS}"));
        }
        cmds.push(put("secure", SERVICES_KEY, &join_services(&services)));
        cmds.push(put("secure", "accessibility_enabled", "1"));
        return Ok(cmds);
    }
    services.retain(|s| !s.ends_with(TALKBACK_CLASS));
    if services.is_empty() {
        cmds.push(delete("secure", SERVICES_KEY));
        cmds.push(put("secure", "accessibility_enabled", "0"));
    } else {
        cmds.push(put("secure", SERVICES_KEY, &join_services(&services)));
    }
    Ok(cmds)
}

/// The permission prompt over the app once TalkBack is on, waited for only while TalkBack still has
/// its permission to ask for. Nothing is tapped: which answer is right is the caller's.
fn talkback_prompt(sh: &mut impl Exec, api: u32) -> Result<Option<Value>, String> {
    if api < 33 {
        return Ok(None);
    }
    let package = sh.read(&words(&["dumpsys", "package", TALKBACK]))?;
    let settled = |l: &str| l.contains("granted=true") || l.contains("USER_FIXED") || l.contains("POLICY_FIXED");
    if package.lines().any(|l| l.contains(TALKBACK_ASKS) && settled(l)) {
        return Ok(None);
    }
    for poll in 0..PROMPT_POLLS {
        if poll > 0 {
            sh.wait(VOICEOVER_POLL);
        }
        let top = sim_core::foreground::resumed(&sh.read(&words(&["dumpsys", "activity", "activities"]))?, 0);
        if let Some(top) = top.filter(|t| t.activity.ends_with("GrantPermissionsActivity")) {
            return Ok(Some(json!({"package": top.package, "activity": top.activity})));
        }
    }
    Ok(None)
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
/// signal is for one that doesn't, and does nothing when there is none), but doesn't start on its own,
/// and [`IOS_READER_TOUCHES`] is written before it starts.
fn ios_set(field: Field, on: bool) -> Vec<Argv> {
    let Some(key) = ios_key(field) else { return Vec::new() };
    let write = |key| ios_defaults("write", key, Some(if on { "true" } else { "false" }));
    let mut cmds = vec![write(key)];
    if field == Field::VoiceOver {
        cmds.insert(0, write(IOS_READER_TOUCHES));
    }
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

/// What a command of iOS's comes to when the host can do it without starting a program in the device
/// (about 0.15 s each).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostSide<'a> {
    /// `notifyutil -p`: post this Darwin notification.
    Post(&'a str),
    /// `launchctl list`: whether this service's process runs ([`service_line`] is the answer).
    Runs(&'a str),
    /// `launchctl kill`: nothing to do while this service has no process.
    Stop(&'a str),
}

/// [`HostSide`] of `argv`, if it is one.
pub fn host_side(argv: &Argv) -> Option<HostSide<'_>> {
    let words: Vec<&str> = argv.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["notifyutil", "-p", name] => Some(HostSide::Post(name)),
        ["launchctl", "list", label] => Some(HostSide::Runs(label)),
        ["launchctl", "kill", _, service] => service.strip_prefix("system/").map(HostSide::Stop),
        _ => None,
    }
}

/// `launchctl list`'s line for a service whose process is `pid`; empty when it has none.
pub fn service_line(pid: Option<i32>) -> String {
    pid.map_or_else(String::new, |pid| format!("\t\"PID\" = {pid};\n"))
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

/// Whether VoiceOver takes a simulator's touches on `runtime_id` however it was started: seen on iOS
/// 27.2, and not on 26.5; what lies between wasn't tried.
pub fn voiceover_always_takes_touches(runtime_id: &str) -> bool {
    let version = runtime_id.rsplit_once("iOS-").map_or("", |(_, v)| v);
    let mut parts = version.split('-').map(|n| n.parse::<u32>().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0)) >= (27, 2)
}

/// Whether a VoiceOver that runs was started to take touches (`IOS_READER_TOUCHES`).
pub fn voiceover_takes_touches(sh: &mut impl Exec) -> Result<bool, String> {
    Ok(sh.read(&ios_defaults("read", IOS_READER_TOUCHES, None))?.trim() == "1")
}

/// Whether the platform's screen reader (TalkBack, VoiceOver) runs now (#673): the process, not a
/// setting it may not have acted on.
pub fn reader_runs(sh: &mut impl Exec, platform: Platform) -> Result<bool, String> {
    let field = match platform {
        Platform::Android => Field::TalkBack,
        Platform::Ios => Field::VoiceOver,
    };
    Ok(read_field(sh, platform, field)? == json!(true))
}

/// `field` as it reads once it is `wanted`, or as it still reads when it doesn't get there: only a
/// screen reader, a process that starts and ends, takes time.
fn settled(sh: &mut impl Exec, platform: Platform, field: Field, wanted: &Value) -> Result<Value, String> {
    let mut now = read_field(sh, platform, field)?;
    for _ in 0..VOICEOVER_POLLS {
        if !matches!(field, Field::VoiceOver | Field::TalkBack) || now == *wanted {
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
    let mut prompt = None;
    for (field, want) in &req.changes {
        // One started some other way may leave touches to the app, and only a new one reads the
        // preference: it ends first.
        if (platform, *field, *want) == (Platform::Ios, Field::VoiceOver, Want::Flag(true))
            && read_field(sh, platform, *field)? == json!(true)
            && !voiceover_takes_touches(sh)?
        {
            for cmd in ios_set(*field, false) {
                sh.run(&cmd)?;
                ran.push(cmd.join(" "));
            }
            if settled(sh, platform, *field, &json!(false))? != json!(false) {
                return Err("voiceover runs without taking touches, and didn't end to be started again".into());
            }
        }
        let cmds = match (field, want) {
            // Already as asked: nothing is written, as in AutoMobile.
            (Field::TalkBack, Want::Flag(true)) if read_field(sh, platform, *field)? == json!(true) => Vec::new(),
            // One still starting reads false too, so the setting says whether it is off.
            (Field::TalkBack, Want::Flag(false)) if !talkback_services(sh)?.iter().any(|s| s.ends_with(TALKBACK_CLASS)) => Vec::new(),
            (Field::TalkBack, Want::Flag(on)) => talkback_set(sh, *on)?,
            _ => set_commands(platform, *field, *want, api),
        };
        let changed = !cmds.is_empty();
        for cmd in cmds {
            sh.run(&cmd)?;
            ran.push(cmd.join(" "));
        }
        let wanted = expected(*want);
        let now = settled(sh, platform, *field, &wanted)?;
        if now != wanted {
            return Err(format!("{} reads {now} after setting {wanted}", field.name()));
        }
        if changed && (*field, *want) == (Field::TalkBack, Want::Flag(true)) {
            prompt = talkback_prompt(sh, api)?;
        }
    }
    let mut out = answer(sh, platform, api, ran)?;
    if let Some(prompt) = prompt {
        out["blocking_prompt"] = prompt;
    }
    Ok(out)
}

/// Puts every field back to its default and checks each reads as one.
pub fn reset(sh: &mut impl Exec, platform: Platform, api: u32) -> Result<Value, String> {
    let mut ran = Vec::new();
    let cmds = match platform {
        Platform::Android => {
            let mut cmds = android_reset(api);
            if talkback_services(sh)?.iter().any(|s| s.ends_with(TALKBACK_CLASS)) {
                cmds.extend(talkback_set(sh, false)?);
            }
            cmds
        }
        Platform::Ios => [Field::VoiceOver, Field::Invert, Field::ReduceMotion].into_iter().flat_map(|f| ios_set(f, false)).collect(),
    };
    for cmd in cmds {
        sh.run(&cmd)?;
        ran.push(cmd.join(" "));
    }
    let reader = if platform == Platform::Ios { Field::VoiceOver } else { Field::TalkBack };
    settled(sh, platform, reader, &json!(false))?;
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
                ["pm", "list", "packages", which, TALKBACK] => {
                    let disabled = self.store.contains_key("disabled");
                    let there = !self.store.contains_key("absent") && disabled == (*which == "-d");
                    // A name that only starts like it is another package.
                    format!("package:{TALKBACK}overlay\n{}", if there { format!("package:{TALKBACK}\n") } else { String::new() })
                }
                ["pm", "enable", ..] => {
                    self.store.remove("disabled");
                    "Package new state: enabled\n".into()
                }
                ["dumpsys", "accessibility"] => {
                    let on = self.store.get(&format!("secure/{SERVICES_KEY}")).is_some_and(|s| s.contains(TALKBACK_CLASS));
                    let on = if self.lag > 0 { !on } else { on };
                    self.lag = self.lag.saturating_sub(1);
                    let on = on && !self.store.contains_key("crashes");
                    format!(
                        "  attributes:{{id=0, touchExplorationEnabled={on}}}\n  Bound services:{{{}}}\n",
                        if on { "Service[label=TalkBack]" } else { "" }
                    )
                }
                ["dumpsys", "package", TALKBACK] => {
                    format!("  {TALKBACK_ASKS}: granted={}, flags=[ ]\n", self.store.contains_key("may_notify"))
                }
                ["dumpsys", "activity", "activities"] => {
                    let top = self.store.get("top").map_or("dev.app/.Main", String::as_str);
                    format!("Display #0 (activities from top to bottom):\n    topResumedActivity=ActivityRecord{{1 u0 {top} t8}}\n")
                }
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
                "defaults write com.apple.Accessibility AutomationTrueTouch -bool true",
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
        assert!(e.contains("`talkback`"), "{e}");
    }

    #[test]
    fn a_voiceover_that_leaves_touches_to_the_app_is_restarted_to_take_them() {
        let mut g = Fake::default();
        g.store.insert("vot".into(), "true".into());
        assert_eq!(voiceover_takes_touches(&mut g), Ok(false));
        g.lag = 2;
        let on = apply(&mut g, Platform::Ios, 0, &req(json!({"voiceover": true}))).expect("on");
        assert_eq!(value(&on, "voiceover"), true);
        assert_eq!(voiceover_takes_touches(&mut g), Ok(true));
        let service = |l: &&String| l.starts_with("launchctl");
        let ran: Vec<&String> = g.log.iter().filter(service).collect();
        assert_eq!(ran, ["launchctl kill SIGTERM system/com.apple.VoiceOverTouch", "launchctl kickstart system/com.apple.VoiceOverTouch"]);
        let mut stuck = Fake { inert: true, ..Fake::default() };
        stuck.store.insert("vot".into(), "true".into());
        let e = apply(&mut stuck, Platform::Ios, 0, &req(json!({"voiceover": true}))).expect_err("still the old one");
        assert!(e.contains("didn't end"), "{e}");
        // One that takes them already isn't stopped.
        g.log.clear();
        apply(&mut g, Platform::Ios, 0, &req(json!({"voiceover": true}))).expect("still on");
        assert!(!g.log.iter().any(|l| l.contains("SIGTERM")), "{:?}", g.log);
        // Off, the preference goes with it.
        apply(&mut g, Platform::Ios, 0, &req(json!({"voiceover": false}))).expect("off");
        assert_eq!(voiceover_takes_touches(&mut g), Ok(false));
        let runtime = |v: &str| voiceover_always_takes_touches(&format!("com.apple.CoreSimulator.SimRuntime.iOS-{v}"));
        assert_eq!(["26-5", "27-0", "27-2", "28-0"].map(runtime), [false, false, true, true]);
        assert!(!voiceover_always_takes_touches("com.apple.CoreSimulator.SimRuntime.tvOS-27-2"));
    }

    #[test]
    fn a_reader_runs_when_its_service_does_not_when_its_setting_says_so() {
        let mut g = Fake::default();
        assert_eq!(reader_runs(&mut g, Platform::Android), Ok(false));
        g.store.insert(format!("secure/{SERVICES_KEY}"), format!("{TALKBACK}/{TALKBACK}{TALKBACK_CLASS}"));
        assert_eq!(reader_runs(&mut g, Platform::Android), Ok(true));
        g.store.insert("crashes".into(), String::new());
        assert_eq!(reader_runs(&mut g, Platform::Android), Ok(false), "the setting is there, the service isn't");
        // The preference alone isn't VoiceOver on either.
        g.store.insert("VoiceOverTouchEnabled".into(), "1".into());
        assert_eq!(reader_runs(&mut g, Platform::Ios), Ok(false));
        g.store.insert("vot".into(), "true".into());
        assert_eq!(reader_runs(&mut g, Platform::Ios), Ok(true));
        assert!(g.log.is_empty(), "nothing is changed: {:?}", g.log);
    }

    #[test]
    fn talkback_goes_on_beside_other_services_names_its_prompt_and_comes_off() {
        const OTHER: &str = "dev.other/dev.other.Reader";
        const OURS: &str = "com.google.android.marvin.talkback/com.google.android.marvin.talkback.TalkBackService";
        let key = format!("secure/{SERVICES_KEY}");
        let mut g = Fake { lag: 3, ..Fake::default() };
        g.store.insert(key.clone(), OTHER.into());
        g.store.insert("disabled".into(), String::new());
        g.store.insert(
            "top".into(),
            "com.google.android.permissioncontroller/com.android.permissioncontroller.permission.ui.GrantPermissionsActivity".into(),
        );
        let on = apply(&mut g, Platform::Android, 36, &req(json!({"talkback": true}))).expect("on");
        assert_eq!(value(&on, "talkback"), true);
        assert_eq!(on["blocking_prompt"]["package"], "com.google.android.permissioncontroller");
        assert_eq!(
            g.log,
            [
                format!("pm enable --user current {TALKBACK}"),
                format!("settings put secure {SERVICES_KEY} {OTHER}:{OURS}"),
                "settings put secure accessibility_enabled 1".into(),
            ]
        );
        // Again: nothing to write, and no prompt to wait for.
        g.log.clear();
        let again = apply(&mut g, Platform::Android, 36, &req(json!({"talkback": true}))).expect("again");
        assert!(g.log.is_empty() && again.get("blocking_prompt").is_none(), "{:?} {again}", g.log);
        g.lag = 2;
        assert_eq!(value(&apply(&mut g, Platform::Android, 36, &req(json!({"talkback": false}))).expect("off"), "talkback"), false);
        assert_eq!(g.store.get(&key).map(String::as_str), Some(OTHER));

        // Alone, off is as the device came; a reset turns it off too; its permission given, nothing is waited for.
        let mut g = Fake::default();
        g.store.insert("may_notify".into(), String::new());
        let on = apply(&mut g, Platform::Android, 36, &req(json!({"talkback": true}))).expect("on");
        assert!(on.get("blocking_prompt").is_none(), "{on}");
        assert_eq!(value(&reset(&mut g, Platform::Android, 36).expect("reset"), "talkback"), false);
        assert_eq!((g.store.get(&key), g.store.get("secure/accessibility_enabled").map(String::as_str)), (None, Some("0")));

        // A service that dies at its start is not on, and an image without it says so.
        let mut g = Fake::default();
        g.store.insert("crashes".into(), String::new());
        let e = apply(&mut g, Platform::Android, 36, &req(json!({"talkback": true}))).expect_err("crashes");
        assert_eq!(e, "talkback reads false after setting true");
        let mut g = Fake::default();
        g.store.insert("absent".into(), String::new());
        let e = apply(&mut g, Platform::Android, 36, &req(json!({"talkback": true}))).expect_err("absent");
        assert!(e.contains("isn't installed") && g.log.is_empty(), "{e}");
        assert!(apply(&mut g, Platform::Ios, 0, &req(json!({"talkback": true}))).expect_err("ios").contains("voiceover"));
    }

    #[test]
    fn the_host_can_do_every_ios_command_but_defaults_and_kickstart() {
        for (field, on) in [(Field::ReduceMotion, true), (Field::VoiceOver, false), (Field::VoiceOver, true), (Field::Invert, true)] {
            for cmd in ios_set(field, on) {
                let guest = cmd[0] == "defaults" || cmd[1] == "kickstart";
                assert_eq!(host_side(&cmd).is_none(), guest, "{cmd:?}");
            }
        }
        assert_eq!(host_side(&words(&["launchctl", "list", IOS_VOICEOVER])), Some(HostSide::Runs(IOS_VOICEOVER)));
        assert_eq!(host_side(&ios_set(Field::VoiceOver, false)[3]), Some(HostSide::Stop(IOS_VOICEOVER)));
        /// Answers every read with one text.
        struct Says(String);
        impl Exec for Says {
            fn run(&mut self, _: &Argv) -> Result<String, String> {
                Ok(self.0.clone())
            }
            fn read(&mut self, _: &Argv) -> Result<String, String> {
                Ok(self.0.clone())
            }
        }
        assert_eq!(ios_read(&mut Says(service_line(Some(41))), Field::VoiceOver), Ok(json!(true)));
        assert_eq!(ios_read(&mut Says(service_line(None)), Field::VoiceOver), Ok(json!(false)));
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
