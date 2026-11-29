//! Android's tools (#562): what simee can do for the device on the stage, listed in its panel.
//!
//! The list is the API's method table ([`sim_api::METHODS`]) as it stands: every method that
//! works on Android devices ([`sim_api::platforms`]), less the window's own (listing, creating,
//! booting, the host), so a new method shows up here on its own. Each is put in a group by its
//! name ([`group_of`]); one that no group names goes under More, never nowhere.
//!
//! A tool does one of four things when pressed ([`Does`]): it opens the panel's section that shows
//! it (`processes` opens Processes, `connections` and the shaping methods Network, `containers`
//! Storage); it opens the Logs stream beside the device (`console`, [`crate::split`]); it runs at once where that takes no parameters worth
//! choosing (`screenshot`, `rotate`, `memory_warning`, `shake`, the demo `status_bar`, the
//! contrast, keyboard and mute switches); or it only says what it is and how to reach it
//! (`simee <method>`), for methods that need a target. A tool this device can't use (an API level
//! gate, an image without root, a form factor it isn't) is dimmed with the reason ([`why_not`]).

use rune::tok::{Theme, radius, type_};
use rune::{El, col, row, text};
use serde_json::json;
use sim_core::device::DeviceInfo;
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;

use crate::debug::{DebugAction, Tab, Tag, api};
use crate::split::View;
use crate::{Action, State};

/// A group of tools, in the panel's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    State,
    Network,
    Files,
    Apps,
    Audio,
    Notifications,
    Camera,
    Pairing,
    Car,
    Capture,
    Input,
    More,
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Group::State => "State",
            Group::Network => "Network",
            Group::Files => "Files",
            Group::Apps => "Apps and processes",
            Group::Audio => "Audio",
            Group::Notifications => "Notifications",
            Group::Camera => "Camera",
            Group::Pairing => "Pairing",
            Group::Car => "Car",
            Group::Capture => "Screen, streaming and logs",
            Group::Input => "Input",
            Group::More => "More",
        }
    }
}

/// The table's methods that are the window's own rather than this device's: the list, New device,
/// Boot and the resource view already do them.
const WINDOW_METHODS: &[&str] = &[
    "help",
    "identity",
    "host",
    "devices_usage",
    "form_factors",
    "devices",
    "runtimes",
    "device_types",
    "create",
    "delete",
    "boot",
    "boot_many",
    "admission_check",
    "clone",
    "export",
    "import",
    "shutdown",
];

/// The group `method` goes in, by its name.
pub fn group_of(method: &str) -> Group {
    let m = method;
    if m.starts_with("network_") || matches!(m, "connections" | "traffic" | "cellular") {
        Group::Network
    } else if m.starts_with("prefs_") || matches!(m, "containers" | "ls" | "read" | "write" | "rm" | "du" | "clear_container") {
        Group::Files
    } else if matches!(m, "install" | "uninstall" | "launch" | "terminate" | "apps" | "open_url" | "processes" | "kill" | "exec") {
        Group::Apps
    } else if m.starts_with("audio_") {
        Group::Audio
    } else if matches!(m, "push" | "notify" | "biometric" | "sms" | "phone_call") {
        Group::Notifications
    } else if m.starts_with("camera_") {
        Group::Camera
    } else if m.starts_with("link") || m == "unlink" {
        Group::Pairing
    } else if m.starts_with("car_") || m == "vehicle" {
        Group::Car
    } else if m.starts_with("stream") || matches!(m, "screen" | "screenshot" | "console") {
        Group::Capture
    } else if matches!(m, "tap" | "swipe" | "touch" | "button" | "type" | "key" | "fold" | "rotary" | "stylus" | "xr" | "touchpad") {
        Group::Input
    } else if m.ends_with("status_bar")
        || matches!(
            m,
            "increase_contrast"
                | "hardware_keyboard"
                | "memory_warning"
                | "erase"
                | "contrast_check"
                | "settle"
                | "profile"
                | "location"
                | "rotate"
                | "info"
                | "battery"
                | "sensor"
                | "shake"
        )
    {
        Group::State
    } else {
        Group::More
    }
}

/// What a press on a tool does.
#[derive(Clone, Debug, PartialEq)]
pub enum Does {
    /// Shows the panel's section.
    Section(Tab),
    /// Opens (or brings forward) a stream in the stage split.
    Open(View),
    /// Runs at once.
    Act(Action),
    /// Only says what it is: it needs a target or values (`simee <method> …`).
    Nothing,
}

/// What `method` does from the panel.
pub fn does(method: &str) -> Does {
    let debug = |a: DebugAction| Does::Act(Action::Debug(a));
    match method {
        "processes" | "kill" => Does::Section(Tab::Processes),
        "connections" | "traffic" | "network_state" | "network_shape" => Does::Section(Tab::Network),
        "containers" | "ls" | "read" | "du" | "rm" | "write" | "clear_container" => Does::Section(Tab::Storage),
        "console" => Does::Open(View::Logs),
        "screenshot" => Does::Act(Action::Screenshot),
        "rotate" => Does::Act(Action::Rotate),
        "memory_warning" => debug(api("memory warning", "memory_warning", json!({}))),
        "shake" => debug(api("shake", "shake", json!({}))),
        "status_bar" => debug(crate::debug::demo_status_bar()),
        "clear_status_bar" => debug(api("clear status bar", "clear_status_bar", json!({}))),
        "network_clear" => {
            debug(DebugAction::Api { label: "network cleared", method: "network_clear", params: json!({}), then: Some(Tag::NetState) })
        }
        "increase_contrast" => debug(DebugAction::ToggleContrast),
        "hardware_keyboard" => debug(DebugAction::ToggleHardwareKeyboard),
        "audio_mute" => debug(DebugAction::ToggleMute),
        _ => Does::Nothing,
    }
}

/// What the panel knows of the device: its system image's API level and tag, its form factor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub api: Option<u32>,
    pub tag: Option<String>,
    pub form_factor: Option<FormFactor>,
}

impl Facts {
    /// From an Android device's runtime (`system-images;android-36;google_apis;arm64-v8a`).
    pub fn of(d: &DeviceInfo) -> Facts {
        let parts: Vec<&str> = d.runtime_id.split(';').collect();
        let api = parts.get(1).and_then(|p| {
            let digits: String = p.trim_start_matches("android-").chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        });
        Facts { api, tag: parts.get(2).map(|t| (*t).to_owned()), form_factor: d.form_factor }
    }
}

/// Why this device can't use `method`, or `None` when it can (or when the panel can't tell).
pub fn why_not(method: &str, f: &Facts) -> Option<String> {
    let ff = f.form_factor;
    let not = |want: &[FormFactor]| ff.is_some_and(|ff| !want.contains(&ff));
    match method {
        "audio_mute" => {
            f.api.filter(|&api| api < 35).map(|api| format!("Needs API 35 or later (`cmd audio adj-mute`); this image is API {api}"))
        }
        "push" if f.tag.as_deref().is_some_and(|t| t.contains("playstore")) => {
            Some("Needs root (`su 0`) to deliver as Play services does: google_apis images have it, Play Store images don't".into())
        }
        "fold" if not(&[FormFactor::Foldable]) => Some("For foldables: this device has no hinge".into()),
        "rotary" if not(&[FormFactor::Watch]) => Some("For Wear OS watches: this device has no rotary input".into()),
        "xr" if not(&[FormFactor::Vision]) => Some("For Android XR devices".into()),
        "touchpad" if not(&[FormFactor::Vision]) => Some("For Android XR display glasses (`hw.touchpad0`)".into()),
        "vehicle" if not(&[FormFactor::Auto]) => Some("For Android Automotive devices (the vehicle HAL)".into()),
        "car_start" | "car_stop" if not(&[FormFactor::Phone, FormFactor::Foldable]) => Some("Projects Android Auto from a phone".into()),
        _ => None,
    }
}

/// A method's first clause, for its tooltip: "Override status bar".
pub fn about(description: &str) -> String {
    let cut = [". ", ": ", "; ", " ("].iter().filter_map(|sep| description.find(sep)).min().unwrap_or(description.len());
    description[..cut].trim_end_matches('.').to_owned()
}

/// One tool in the list.
#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub method: &'static str,
    pub about: String,
    pub does: Does,
    pub why_not: Option<String>,
}

/// The tools for an Android device, grouped, in the panel's order: from the method table.
pub fn sections(f: &Facts) -> Vec<(Group, Vec<Tool>)> {
    let mut out: Vec<(Group, Vec<Tool>)> = Vec::new();
    for &(method, _, description) in sim_api::METHODS {
        if WINDOW_METHODS.contains(&method) || !sim_api::platforms(method).contains(&Platform::Android) {
            continue;
        }
        let tool = Tool { method, about: about(description), does: does(method), why_not: why_not(method, f) };
        let group = group_of(method);
        match out.iter_mut().find(|(g, _)| *g == group) {
            Some((_, tools)) => tools.push(tool),
            None => out.push((group, vec![tool])),
        }
    }
    out.sort_by_key(|(g, _)| *g);
    out
}

/// The key of `method`'s chip.
pub fn key(method: &str) -> String {
    format!("tool-{method}")
}

/// A tool's chip: its method name, its description and what a press does in the tooltip; dimmed
/// with the reason when the device can't use it.
fn chip(tool: &Tool, t: Theme) -> El {
    let (hint, can) = match (&tool.why_not, &tool.does) {
        (Some(why), _) => (why.clone(), false),
        (None, Does::Open(v)) => (format!("{}: opens {}", tool.about, v.help()), true),
        (None, Does::Section(tab)) => (format!("{}: shows the panel's {} section", tool.about, tab.label()), true),
        (None, Does::Act(Action::Debug(DebugAction::ToggleContrast | DebugAction::ToggleHardwareKeyboard))) => {
            (format!("{}: press to flip it (the device's state isn't read: it flips what was last set from here)", tool.about), true)
        }
        (None, Does::Act(_)) => (format!("{}: press to run it", tool.about), true),
        (None, Does::Nothing) => (format!("{} (simee {} …)", tool.about, tool.method.replace('_', "-")), true),
    };
    let active = can && tool.does != Does::Nothing;
    let mut c = row()
        .key(key(tool.method))
        .role(if active { "button" } else { "text" })
        .label(tool.method.to_owned())
        .help(hint)
        .h(22.0)
        .px(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .child(text(tool.method.to_owned()).font(type_::MONO_CAPTION).color(if can { t.text } else { t.text_secondary.alpha(0.5) }));
    if !can {
        return c.disabled(true);
    }
    match tool.does.clone() {
        Does::Open(view) => c = c.hover(t.hover).on_press(move |s: &mut State| crate::split::open(s, view)),
        Does::Section(tab) => c = c.hover(t.hover).on_press(move |s: &mut State| s.actions.push(Action::Debug(DebugAction::Tab(tab)))),
        Does::Act(action) => c = c.hover(t.hover).on_press(move |s: &mut State| s.actions.push(action.clone())),
        Does::Nothing => {}
    }
    c
}

/// The panel's TOOLS: each group's name, then its tools' chips, wrapped.
pub fn list(d: &DeviceInfo, t: Theme) -> El {
    let mut c = col().key("android-tools").w_full().gap(6.0);
    for (group, tools) in sections(&Facts::of(d)) {
        let mut chips = row().w_full().gap(4.0).flex_wrap();
        for tool in &tools {
            chips = chips.child(chip(tool, t));
        }
        c = c
            .child(text(group.label()).key(format!("tools-{group:?}").to_lowercase()).font(type_::LABEL).color(t.text_secondary).pt(2.0))
            .child(chips);
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(image: &str, form_factor: FormFactor) -> Facts {
        Facts::of(&crate::android_info("p", form_factor, image, sim_core::device::DeviceState::Booted))
    }

    /// #562: the list is the method table's Android methods, less the window's own, every one in
    /// a group; nothing from iOS alone.
    #[test]
    fn the_tools_come_from_the_method_table() {
        let f = pixel("android-36;google_apis", FormFactor::Phone);
        let listed: Vec<&str> = sections(&f).iter().flat_map(|(_, tools)| tools.iter().map(|t| t.method)).collect();
        let want: Vec<&str> = sim_api::METHODS
            .iter()
            .map(|m| m.0)
            .filter(|m| sim_api::platforms(m).contains(&Platform::Android) && !WINDOW_METHODS.contains(m))
            .collect();
        let mut sorted_listed = listed.clone();
        let mut sorted_want = want.clone();
        sorted_listed.sort_unstable();
        sorted_want.sort_unstable();
        assert_eq!(sorted_listed, sorted_want, "every Android method, once");
        for m in [
            "status_bar",
            "network_shape",
            "containers",
            "audio_volume",
            "push",
            "camera_link",
            "link",
            "car_start",
            "screenshot",
            "console",
        ] {
            assert!(listed.contains(&m), "{m}");
        }
        for m in ["dynamic_island", "content_size", "boot", "devices", "host"] {
            assert!(!listed.contains(&m), "{m} isn't an Android device tool");
        }
        // Groups in order, each tool where #562 puts it.
        let groups: Vec<Group> = sections(&f).iter().map(|(g, _)| *g).collect();
        assert!(groups.windows(2).all(|w| w[0] < w[1]), "{groups:?}");
        for (m, g) in [
            ("erase", Group::State),
            ("memory_warning", Group::State),
            ("traffic", Group::Network),
            ("ls", Group::Files),
            ("audio_mute", Group::Audio),
            ("biometric", Group::Notifications),
            ("camera_link", Group::Camera),
            ("unlink", Group::Pairing),
            ("vehicle", Group::Car),
            ("stream_start", Group::Capture),
            ("some_new_method", Group::More),
        ] {
            assert_eq!(group_of(m), g, "{m}");
        }
    }

    #[test]
    fn tools_open_their_view_or_act() {
        // #641: the data's chips show the panel's sections; only the log opens in the canvas.
        assert_eq!(does("processes"), Does::Section(Tab::Processes));
        assert_eq!(does("connections"), Does::Section(Tab::Network));
        assert_eq!(does("network_shape"), Does::Section(Tab::Network));
        assert_eq!(does("containers"), Does::Section(Tab::Storage));
        assert_eq!(does("console"), Does::Open(View::Logs));
        assert_eq!(does("screenshot"), Does::Act(Action::Screenshot));
        assert_eq!(does("audio_mute"), Does::Act(Action::Debug(DebugAction::ToggleMute)));
        assert_eq!(does("tap"), Does::Nothing, "needs a point");
        assert_eq!(about("Override status bar. Android: SystemUI's demo mode"), "Override status bar");
        assert_eq!(about("Increase Contrast (Android: high-contrast text)"), "Increase Contrast");
    }

    /// #562: tools the device can't use are dimmed with the reason.
    #[test]
    fn gated_tools_say_why() {
        let old = pixel("android-34;google_apis", FormFactor::Phone);
        assert_eq!(old.api, Some(34));
        assert!(why_not("audio_mute", &old).is_some_and(|w| w.contains("API 35") && w.contains("API 34")));
        assert_eq!(why_not("audio_mute", &pixel("android-36;google_apis", FormFactor::Phone)), None);
        assert!(why_not("push", &pixel("android-36;google_apis_playstore", FormFactor::Phone)).is_some());
        assert_eq!(why_not("push", &old), None);
        assert!(why_not("fold", &old).is_some() && why_not("fold", &pixel("android-36;google_apis", FormFactor::Foldable)).is_none());
        assert!(why_not("rotary", &old).is_some() && why_not("rotary", &pixel("android-34;android-wear", FormFactor::Watch)).is_none());
        assert!(why_not("vehicle", &old).is_some() && why_not("car_start", &old).is_none());
        let unknown = Facts::default();
        assert_eq!(why_not("fold", &unknown), None, "no form factor known: not gated");
    }
}
