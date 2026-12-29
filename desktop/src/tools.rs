//! The device's tools (#562, #279): what simee can do for the device on the stage, as data the
//! Tools pane lists in sections, the command palette searches ([`crate::palette`]) and a pin
//! brings to the top. iOS and Android have the same pane: the same sections you can collapse,
//! reorder, hide and pin from ([`crate::registry`]); only the tools differ.
//!
//! Tools come from two providers ([`crate::registry::PROVIDERS`]):
//!
//! - [`curated`]: iOS's hand-built controls (overlays, accessibility, hardware, audio,
//!   biometrics, the status bar, location) and the network shaping presets of the Network pane.
//! - [`from_methods`]: the API's method table ([`sim_api::METHODS`]) as it stands: every method
//!   that works on the device's platform, less the window's own (listing, creating, booting, the
//!   host), so a new method shows up on its own. Each is put in a group by its name
//!   ([`group_of`]); one that no group names goes under More, never nowhere. Both platforms' Tools
//!   panes list them as chips in the same sections; iOS's controls come first, and a method one of
//!   them already is isn't listed again.
//!
//! A tool does one of three things when pressed ([`Does`]): it selects the sidebar's pane that
//! shows it ([`crate::sidebar`]: `processes` Processes, `connections` and the shaping methods
//! Network, `containers` Storage, `console` Logs, the prefs methods Preferences); it runs at
//! once where that takes no parameters worth choosing (`screenshot`, `rotate`, `memory_warning`,
//! `shake`, the demo `status_bar`, the contrast, keyboard and mute switches); or it only says what
//! it is and how to reach it (`simee <method>`), for methods that need a target. A tool this
//! device can't use (an API level gate, an image without root, a form factor it isn't) is dimmed
//! with the reason ([`why_not`]). One that runs and destroys something or reboots the device asks
//! first ([`Tool::asks_first`], [`invoke`]); one that only selects a pane has nothing to confirm.

use rune::tok::{Theme, radius, type_};
use rune::{Align, Color, El, Icon, Key, KeyEvent, Side, Tx, col, icon, row, text};
use serde_json::json;
use sim_core::debug::{CA_OPTIONS, CONTENT_SIZES};
use sim_core::device::DeviceInfo;
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;

use crate::debug::{Debug as Data, DebugAction, Tag, api, icon_button};
use crate::registry::{self, Context, Registry, SectionId, Slot};
use crate::sidebar::PaneId;
use crate::{Action, State, icons};

/// A group of Android tools, in the panel's order.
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
    /// The section the group is: [`crate::registry::SECTIONS`] has one with this id.
    pub fn id(self) -> SectionId {
        match self {
            Group::State => "state",
            Group::Network => "network",
            Group::Files => "files",
            Group::Apps => "apps",
            Group::Audio => "audio",
            Group::Notifications => "notifications",
            Group::Camera => "camera",
            Group::Pairing => "pairing",
            Group::Car => "car",
            Group::Capture => "capture",
            Group::Input => "input",
            Group::More => "more",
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
    "devices_partial",
    "runtimes",
    "runtimes_partial",
    "device_types",
    "create",
    "delete",
    "boot",
    "boot_many",
    "admission_check",
    "farm_status",
    "ready",
    "farm_ceiling",
    "clone",
    "export",
    "import",
    "shutdown",
];

/// The Restart with simee button's tool (the empty state of a device the stock emulator runs): it
/// stops that emulator and boots the device with simee, so it asks first.
pub fn restart_with_simee(udid: &str, name: &str) -> Tool {
    let mut t = Tool::new("restart_with_simee", "restart-with-simee", "Restart with simee")
        .about(format!("Stop {name} in the stock emulator and boot it with simee"));
    t.does = Does::Act(Action::RestartWithSimee(udid.to_owned()));
    (t.destructive, t.consequence) = (
        true,
        "Its apps quit and unsaved state in the guest is lost, and whatever started the stock emulator (an AutoMobile daemon, a test run) loses its device.",
    );
    t
}

/// A resource-mode row's Shut down: it asks first, so a click that lands on a row that moved
/// doesn't stop the wrong device.
pub fn shut_down_row(udid: &str, platform: &str, name: &str) -> Tool {
    let mut t = Tool::new("shutdown_row", "shutdown-row", "Shut down").about(format!("Shut down {name}"));
    t.does = Does::Act(Action::ShutdownRow(udid.to_owned(), platform.to_owned(), name.to_owned()));
    (t.destructive, t.consequence) = (true, "Its apps quit and unsaved state in the guest is lost.");
    t
}

/// What the question says of a tool that destroys something.
pub const UNDONE: &str = "This can't be undone.";
/// What the question says before Run sends a request that isn't safe to repeat again (#648).
pub const RESENDS: &str =
    "The server may act on it a second time (an order placed or a message sent again), with the device's cookies and tokens.";
/// What the question says of a tool that reboots the device.
pub const REBOOTS: &str = "It reboots: its apps quit and it is unusable until it is back.";
/// What the rebooting network shape's confirmation says, in the palette, its pane button, its pin
/// and a pop-out alike (#811: once, not twice).
#[cfg(test)]
pub const REBOOTED_SHAPE_QUESTION: &str =
    "Shape every process of the device. It reboots: its apps quit and it is unusable until it is back.";

/// The methods that destroy something on the device: the ones a press runs ask first, from the
/// pane, the palette or a pin; the rest select a pane or say how to reach them, and don't ask.
const DESTRUCTIVE: &[&str] = &["erase", "uninstall", "rm", "clear_container", "kill", "terminate", "reset_keychain"];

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
    /// Selects the sidebar's pane.
    Pane(PaneId),
    /// Runs at once.
    Act(Action),
    /// Only says what it is: it needs a target or values (`simee <method> …`).
    Nothing,
}

/// What `method` does from the panel.
pub fn does(method: &str) -> Does {
    let debug = |a: DebugAction| Does::Act(Action::Debug(a));
    match method {
        "processes" | "kill" => Does::Pane(PaneId::Processes),
        "connections" | "traffic" | "network_state" | "network_shape" => Does::Pane(PaneId::Network),
        "containers" | "ls" | "read" | "du" | "rm" | "write" | "clear_container" => Does::Pane(PaneId::Storage),
        "console" => Does::Pane(PaneId::Logs),
        "tooling_inventory" | "tooling_check" | "tooling_stage" | "tooling_apply" | "tooling_cleanup" => Does::Pane(PaneId::Tooling),
        "camera_sources" | "camera_link" | "camera_unlink" | "camera_links" => Does::Pane(PaneId::Camera),
        "prefs_stores" | "prefs_read" | "prefs_write" | "prefs_delete" | "prefs_batch" | "prefs_watch" => Does::Pane(PaneId::Preferences),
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

/// Why this device can't use `method` now, or `None` when it can (or when the panel can't tell):
/// what its image lacks. What its kind can never use isn't offered at all
/// ([`sim_core::inspector`], applied by [`crate::registry::Registry::tools`]).
pub fn why_not(method: &str, f: &Facts) -> Option<String> {
    match method {
        "audio_mute" => {
            f.api.filter(|&api| api < 35).map(|api| format!("Needs API 35 or later (`cmd audio adj-mute`); this image is API {api}"))
        }
        "push" if f.tag.as_deref().is_some_and(|t| t.contains("playstore")) => {
            Some("Needs root (`su 0`) to deliver as Play services does: google_apis images have it, Play Store images don't".into())
        }
        _ => None,
    }
}

/// A method's first clause, for its tooltip: "Override status bar".
pub fn about(description: &str) -> String {
    let cut = [". ", ": ", "; ", " ("].iter().filter_map(|sep| description.find(sep)).min().unwrap_or(description.len());
    description[..cut].trim_end_matches('.').to_owned()
}

// ----- the tool ---------------------------------------------------------------------------------

/// A switch's state, read from what the panel last set or read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    Overlay(u32),
    Contrast,
    Keyboard,
    Island,
    Mute,
    Recording,
    /// The screen recording of the selected device (#2026: the Record tool says it's on).
    ScreenRecord,
    /// The selected device's screen is shared (#2026: the Share tool says it's on).
    ScreenShare,
    /// A dev overlay tool ([`crate::overlays`]): on while it is drawn or taking the pointer.
    Dev(crate::overlays::Command),
}

impl Switch {
    /// Whether what the tool turned on is drawn here: a dev overlay isn't while the device is
    /// popped out or no screen shows. Everything else is always where it is.
    pub fn shown(self, s: &State) -> bool {
        !matches!(self, Switch::Dev(_)) || crate::overlays::shown(s)
    }

    /// Whether the tool is running on the selected device: the one answer the Tools pane's
    /// buttons, the stage's label and the renderers read.
    pub fn on(self, s: &State) -> bool {
        let d = &s.debug;
        match self {
            Switch::Dev(c) => s.overlays.on(c),
            Switch::Overlay(id) => d.overlays.iter().any(|&(i, on)| i == id && on),
            Switch::Contrast => d.contrast,
            Switch::Keyboard => d.hardware_keyboard,
            Switch::Island => d.island_hidden,
            Switch::Mute => d.muted,
            Switch::Recording => d.recording.is_some(),
            Switch::ScreenRecord => s.record.rec.recording(),
            Switch::ScreenShare => s.selected.as_deref().is_some_and(|u| matches!(s.share.phase(u), crate::share::Phase::Live { .. })),
        }
    }
}

/// How a tool is drawn where its section lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// A chip with the method's name (Android's list).
    Chip,
    /// An icon and a label, in rows of three.
    Button,
    /// An icon and a label on a line of its own.
    Wide,
    /// A row with a switch.
    Toggle(Switch),
    /// An icon and a label that read pressed (accent fill) while the tool runs; a second press
    /// turns it off.
    Pressed(Switch),
    /// One of a pair that is a "Text size" row: smaller, then larger.
    Stepper,
}

/// One tool: what it is, where it is listed and what it does.
#[derive(Clone, Debug)]
pub struct Tool {
    /// What pins and the palette name it by: the API method (`screenshot`), or the method and what
    /// picks the variant (`location:tokyo`). The same on iOS and Android where it's the same tool.
    pub id: String,
    /// The element's key.
    pub key: String,
    /// What it is called: its name in the palette, its text in the pane.
    pub label: String,
    pub about: String,
    pub pane: PaneId,
    pub section: SectionId,
    pub icon: &'static Icon,
    pub look: Look,
    pub does: Does,
    pub why_not: Option<String>,
    /// Asks before it runs ([`invoke`]): it destroys something or reboots the device. Only a tool
    /// that acts asks; one that selects a pane or only says how to reach it has nothing to confirm.
    pub destructive: bool,
    /// What the question says the tool does past its description ([`Tool::destructive`],
    /// [`Tool::reboots`]).
    pub consequence: &'static str,
    /// Its section lists it; otherwise only the palette has it.
    pub listed: bool,
}

impl PartialEq for Tool {
    fn eq(&self, o: &Tool) -> bool {
        (&self.id, &self.key, &self.label, &self.about, self.pane, self.section, self.icon.name, self.look, &self.does, &self.why_not)
            == (&o.id, &o.key, &o.label, &o.about, o.pane, o.section, o.icon.name, o.look, &o.does, &o.why_not)
            && (self.destructive, self.consequence, self.listed) == (o.destructive, o.consequence, o.listed)
    }
}

impl Tool {
    /// A tool in the Tools pane's More section, doing nothing yet: chain [`Tool::section`],
    /// [`Tool::look`], [`Tool::acts`] and the rest for what it is.
    pub fn new(id: impl Into<String>, key: impl Into<String>, label: impl Into<String>) -> Tool {
        Tool {
            id: id.into(),
            key: key.into(),
            label: label.into(),
            about: String::new(),
            pane: PaneId::Tools,
            section: "more",
            icon: &icons::CHEVRON_RIGHT,
            look: Look::Button,
            does: Does::Nothing,
            why_not: None,
            destructive: false,
            consequence: "",
            listed: true,
        }
    }

    pub fn about(mut self, about: impl Into<String>) -> Tool {
        self.about = about.into();
        self
    }

    pub fn section(mut self, section: SectionId, icon: &'static Icon) -> Tool {
        (self.section, self.icon) = (section, icon);
        self
    }

    pub fn look(mut self, look: Look) -> Tool {
        self.look = look;
        self
    }

    pub fn acts(mut self, a: DebugAction) -> Tool {
        self.does = Does::Act(Action::Debug(a));
        self
    }

    /// It destroys something: it asks first, saying it can't be undone.
    pub fn destructive(mut self) -> Tool {
        (self.destructive, self.consequence) = (true, UNDONE);
        self
    }

    /// It reboots the device: it asks first, saying so.
    pub fn reboots(mut self) -> Tool {
        (self.destructive, self.consequence) = (true, REBOOTS);
        self
    }

    /// What its confirmation says: its description, then what it does past that ([`REBOOTS`],
    /// [`UNDONE`]), each said once (#811).
    pub fn question(&self) -> String {
        format!("{}. {}", self.about, self.consequence)
    }

    /// It asks before it runs: it is destructive and a press runs it (a pane's tool only shows
    /// the pane, which destroys nothing).
    pub fn asks_first(&self) -> bool {
        self.destructive && matches!(self.does, Does::Act(_))
    }

    /// A press does something (the rest only say how to reach them).
    pub fn runnable(&self) -> bool {
        self.does != Does::Nothing
    }

    /// Its tooltip: why it can't be used, else what it is and what a press does.
    pub fn help(&self) -> String {
        let (about, can) = (&self.about, self.why_not.is_none());
        match (&self.why_not, &self.does) {
            (Some(why), _) => why.clone(),
            (None, Does::Pane(p)) => format!("{about}: shows the {} pane ({})", p.name(), p.shortcuts()),
            (None, Does::Act(Action::Debug(DebugAction::ToggleContrast | DebugAction::ToggleHardwareKeyboard))) if can => {
                format!("{about}: press to flip it (the device's state isn't read: it flips what was last set from here)")
            }
            (None, Does::Act(_)) if self.asks_first() => format!("{about}: asks first. Right-click to pin it"),
            (None, Does::Act(_)) if matches!(self.look, Look::Chip) => format!("{about}: press to run it"),
            (None, Does::Act(_)) => format!("{about}. Right-click to pin it"),
            (None, Does::Nothing) => format!("{about} (simee {} …)", self.id.split(':').next().unwrap_or(&self.id).replace('_', "-")),
        }
    }
}

// ----- providers --------------------------------------------------------------------------------

/// The network shaping presets (the Network pane's buttons) for a device: Android shapes through
/// the emulator's console, which has no proxy to choose; iOS's pass whether the proxy is in play.
pub fn shaping(platform: Option<Platform>, boot_injected: bool) -> Vec<Tool> {
    let android = platform == Some(Platform::Android);
    let mut out = Vec::new();
    for (preset, label, glyph) in [
        ("none", "None", &icons::GLOBE),
        ("offline", "Offline", &icons::WIFI_OFF),
        ("lossy", "Lossy", &icons::ALERT),
        ("3g", "3G", &icons::SIGNAL),
        ("edge", "Edge", &icons::GAUGE),
        ("lte", "LTE", &icons::SIGNAL),
    ] {
        let params = if android { json!({"preset": preset}) } else { json!({"preset": preset, "proxy": !boot_injected}) };
        let mut t = Tool::new(format!("network_shape:{preset}"), format!("net-{preset}"), label)
            .about(format!("Shape the network: {label}"))
            .section("shaping", glyph)
            .acts(DebugAction::Api { label: "network", method: "network_shape", params, then: Some(Tag::NetState) });
        t.pane = PaneId::Network;
        out.push(t);
    }
    // Only where a restart is what changes it: iOS, with nothing injected at boot yet.
    if !android && !boot_injected {
        let mut t = Tool::new("network_shape:boot", "net-boot", "Shape every process (reboots)")
            .about("Shape every process of the device")
            .section("shaping", &icons::POWER)
            .look(Look::Wide)
            .acts(DebugAction::Api {
                label: "reboot shaped",
                method: "network_shape",
                params: json!({"inject": "boot", "proxy": false}),
                then: Some(Tag::NetState),
            })
            .reboots();
        t.pane = PaneId::Network;
        out.push(t);
    }
    out
}

/// iOS's hand-built controls, in the order the pane lists them, and the shaping presets.
pub fn curated(ctx: &Context) -> Vec<Tool> {
    let mut out = shaping(ctx.platform, ctx.boot_injected);
    if !ctx.is(Platform::Ios) {
        return out;
    }
    let mut ios = Vec::new();
    for (id, key, label) in CA_OPTIONS {
        ios.push(
            Tool::new(format!("ca_debug:{key}"), format!("overlay-{key}"), *label)
                .about(format!("Toggle the Core Animation overlay: {label}"))
                .section("overlays", &icons::LAYERS)
                .look(Look::Toggle(Switch::Overlay(*id)))
                .acts(DebugAction::ToggleOverlay(*id)),
        );
    }
    let size = |id: &str, key: &str, label: &str, delta: i32, glyph: &'static Icon| {
        Tool::new(id, key, label)
            .about("Step the device's Dynamic Type size")
            .section("accessibility", glyph)
            .look(Look::Stepper)
            .acts(DebugAction::TextSize(delta))
    };
    let status = |id: &str, key: &str, label: &str, about: &str, glyph: &'static Icon, a: DebugAction| {
        Tool::new(id, key, label).about(about).section("status-bar", glyph).acts(a)
    };
    ios.extend([
        Tool::new("increase_contrast", "toggle-contrast", "Increase contrast")
            .about("Increase contrast")
            .section("accessibility", &icons::CONTRAST)
            .look(Look::Toggle(Switch::Contrast))
            .acts(DebugAction::ToggleContrast),
        size("content_size:smaller", "text-smaller", "Smaller text", -1, &icons::MINUS),
        size("content_size:larger", "text-larger", "Larger text", 1, &icons::PLUS),
        Tool::new("hardware_keyboard", "toggle-keyboard", "Hardware keyboard")
            .about("Connect or disconnect the hardware keyboard")
            .section("hardware", &icons::KEYBOARD)
            .look(Look::Toggle(Switch::Keyboard))
            .acts(DebugAction::ToggleHardwareKeyboard),
        Tool::new("dynamic_island", "toggle-island", "Hide Dynamic Island")
            .about("Hide the Dynamic Island")
            .section("hardware", &icons::ISLAND)
            .look(Look::Toggle(Switch::Island))
            .acts(DebugAction::ToggleIsland),
        Tool::new("memory_warning", "memory-warning", "Memory warning")
            .about("Send the device's apps a memory warning")
            .section("hardware", &icons::ALERT)
            .acts(api("memory warning", "memory_warning", json!({}))),
        Tool::new("reset_keychain", "reset-keychain", "Reset keychain")
            .about("Erase the device's keychain")
            .section("hardware", &icons::KEY)
            .acts(api("reset keychain", "reset_keychain", json!({})))
            .destructive(),
        Tool::new("audio_mute", "toggle-mute", "Mute this device on the host")
            .about("Mute this device's audio on the host")
            .section("audio", &icons::SPEAKER_OFF)
            .look(Look::Toggle(Switch::Mute))
            .acts(DebugAction::ToggleMute),
        Tool::new("audio_capture", "toggle-record", "Record device audio (WAV on Desktop)")
            .about("Record the device's audio to a WAV file on the Desktop")
            .section("audio", &icons::RECORD)
            .look(Look::Toggle(Switch::Recording))
            .acts(DebugAction::ToggleRecording),
    ]);
    for (id, key, label, about, glyph, params) in [
        ("enroll", "bio-enroll", "Enroll", "Enroll Face ID or Touch ID", &icons::FACE, json!({"action": "enroll"})),
        ("unenroll", "bio-unenroll", "Unenroll", "Unenroll Face ID or Touch ID", &icons::CLOSE, json!({"action": "unenroll"})),
        ("face-match", "bio-face-match", "Face match", "A Face ID that matches", &icons::FACE, json!({"action": "match", "face": true})),
        (
            "face-nomatch",
            "bio-face-nomatch",
            "Face no match",
            "A Face ID that doesn't match",
            &icons::FACE,
            json!({"action": "nomatch", "face": true}),
        ),
        (
            "touch-match",
            "bio-touch-match",
            "Touch match",
            "A Touch ID that matches",
            &icons::FINGERPRINT,
            json!({"action": "match", "face": false}),
        ),
    ] {
        let label_for_status = match id {
            "enroll" => "enroll",
            "unenroll" => "unenroll",
            "face-match" => "face match",
            "face-nomatch" => "face no match",
            _ => "touch match",
        };
        ios.push(Tool::new(format!("biometric:{id}"), key, label).about(about).section("biometrics", glyph).acts(DebugAction::Api {
            label: label_for_status,
            method: "biometric",
            params,
            then: None,
        }));
    }
    ios.push(status(
        "status_bar",
        "status-demo",
        "Demo (9:41)",
        "Set the demo status bar: 9:41, full bars, charged",
        &icons::SIGNAL,
        crate::debug::demo_status_bar(),
    ));
    ios.push(status(
        "clear_status_bar",
        "status-clear",
        "Clear",
        "Clear the status bar override",
        &icons::CLOSE,
        api("clear status bar", "clear_status_bar", json!({})),
    ));
    for (name, lat, lon) in [("Cupertino", 37.3349, -122.009), ("London", 51.5074, -0.1278), ("Tokyo", 35.6762, 139.6503)] {
        ios.push(
            Tool::new(format!("location:{}", name.to_lowercase()), format!("location-{}", name.to_lowercase()), name)
                .about(format!("Set the device's location to {name}"))
                .section("location", &icons::PIN)
                .acts(api("location", "location", json!({"latitude": lat, "longitude": lon}))),
        );
    }
    // The pane lists sections in the order of the registry, each tool in the order given.
    out.extend(ios);
    out
}

/// The API's methods for the device's platform, as chips in their groups' sections: the same on
/// iOS and Android. A method a Tools pane control already is (iOS's `memory_warning`, or
/// `biometric` whose variants are the Biometrics buttons) is left out, so it is listed once.
pub fn from_methods(ctx: &Context) -> Vec<Tool> {
    let Some(platform) = ctx.platform else { return Vec::new() };
    let controls: Vec<Tool> = curated(ctx).into_iter().filter(|c| c.pane == PaneId::Tools).collect();
    let mut out: Vec<(Group, Tool)> = Vec::new();
    for &(method, _, description) in sim_api::METHODS {
        if WINDOW_METHODS.contains(&method)
            || !sim_api::platforms(method).contains(&platform)
            || controls.iter().any(|c| c.id.split(':').next() == Some(method))
        {
            continue;
        }
        let group = group_of(method);
        let glyph = registry::SECTIONS.iter().find(|s| s.id == group.id()).map_or(&icons::CHEVRON_RIGHT, |s| s.icon);
        let mut tool =
            Tool::new(method, crate::tools::key(method), method).about(about(description)).look(Look::Chip).section(group.id(), glyph);
        tool.does = does(method);
        tool.why_not = why_not(method, &ctx.facts);
        if DESTRUCTIVE.contains(&method) && matches!(tool.does, Does::Act(_)) {
            tool = tool.destructive();
        }
        out.push((group, tool));
    }
    out.sort_by_key(|(g, _)| *g);
    out.into_iter().map(|(_, t)| t).collect()
}

/// The key of `method`'s chip.
pub fn key(method: &str) -> String {
    format!("tool-{method}")
}

// ----- running a tool ---------------------------------------------------------------------------

/// Runs a tool, asking first when it destroys something. A tool the device can't use says why.
pub fn invoke(s: &mut State, tool: &Tool) {
    if let Some(why) = &tool.why_not {
        s.status = Some(why.clone());
        // What the selected device can't do goes with it (#1504).
        s.status_device = s.selected.clone().map(|u| (u, why.clone()));
        return;
    }
    if tool.asks_first() {
        crate::palette::confirm(s, tool);
        return;
    }
    perform(s, tool);
}

/// What a tool does, with no question asked.
pub fn perform(s: &mut State, tool: &Tool) {
    match &tool.does {
        Does::Pane(pane) => s.actions.push(Action::Pane(*pane)),
        Does::Act(action) => s.actions.push(action.clone()),
        Does::Nothing => s.status = Some(tool.help()),
    }
}

// ----- the Tools pane ---------------------------------------------------------------------------

/// A tool's chip: its method name, its description and what a press does in the tooltip; dimmed
/// with the reason when the device can't use it. A right-click pins it.
fn chip(tool: &Tool, on: bool, shown: bool, t: Theme) -> El {
    let can = tool.why_not.is_none();
    let active = can && tool.runnable();
    let c = row()
        .key(tool.key.clone())
        .role(if active { "button" } else { "text" })
        .label(tool.label.clone())
        .help(tool.help())
        .h(22.0)
        .px(6.0)
        .center_y()
        .radius(radius::SM)
        .checked(on)
        .fill(match (on, shown) {
            (true, true) => rune::tok::accent(0, true),
            (true, false) => rune::tok::accent(0, true).alpha(0.35),
            _ => t.control_off,
        })
        .child(text(tool.label.clone()).font(type_::MONO_CAPTION).color(if can { t.text } else { t.text_secondary.alpha(0.5) }));
    if !can {
        return c.disabled(true);
    }
    pinnable(c.hover(t.hover), tool, active)
}

/// Makes `e` run `tool` on a press (when `press`) and pin it on a right-click.
fn pinnable(e: El, tool: &Tool, press: bool) -> El {
    let secondary = tool.clone();
    let e = e.on_secondary_press(move |s: &mut State, _, tx: &mut Tx| {
        registry::toggle_favorite(s, &secondary);
        tx.request_poll();
    });
    if !press {
        return e;
    }
    let primary = tool.clone();
    e.on_press(move |s: &mut State| invoke(s, &primary))
}

/// A tool's button (icon and label), as the Network pane's presets and the Tools pane's buttons.
pub(crate) fn button(tool: &Tool, t: Theme) -> El {
    let b = icon_button(tool.key.clone(), tool.icon, &tool.label, true, t, |_: &mut State| {});
    match &tool.why_not {
        Some(_) => b.disabled(true),
        None => pinnable(b, tool, true),
    }
}

/// Whether what `tool` turned on is drawn in this window.
fn shown(s: &State, tool: &Tool) -> bool {
    match tool.look {
        Look::Toggle(sw) | Look::Pressed(sw) => sw.shown(s),
        _ => true,
    }
}

/// Whether `tool` is running: what its pressed look and its pinned chip show.
fn running(s: &State, tool: &Tool) -> bool {
    match tool.look {
        Look::Toggle(sw) | Look::Pressed(sw) => sw.on(s),
        _ => false,
    }
}

/// A tool's button that reads pressed while it runs: accent fill, `checked`, and a tooltip that
/// says a second press turns it off.
fn pressed(tool: &Tool, on: bool, shown: bool, t: Theme) -> El {
    let b = button(tool, t).checked(on);
    match (on, shown, &tool.why_not) {
        (true, true, None) => b.fill(rune::tok::accent(0, true)).help(format!("{}: on, press to turn it off", tool.label)),
        (true, false, None) => b
            .fill(rune::tok::accent(0, true).alpha(0.35))
            .help(format!("{}: on, but not shown here (no screen in this window); press to turn it off", tool.label)),
        _ => b,
    }
}

fn toggle(tool: &Tool, on: bool, t: Theme) -> El {
    let r = row()
        .key(tool.key.clone())
        .role("switch")
        .label(tool.label.clone())
        .checked(on)
        .w_full()
        .h(30.0)
        .gap(8.0)
        .center_y()
        .child(icon(tool.icon, 15.0).color(t.text_secondary))
        .child(text(tool.label.clone()).font(type_::BODY).color(t.text).grow(1.0).truncate())
        .child(crate::debug::switch(on, t));
    match &tool.why_not {
        Some(_) => r.disabled(true),
        None => pinnable(r, tool, true),
    }
}

/// "Text size: large" with its two steps.
fn stepper(d: &Data, steps: &[&Tool], t: Theme) -> El {
    let size = CONTENT_SIZES.get(d.text_size as usize).copied().unwrap_or("large").replace('-', " ");
    let mut r = row()
        .w_full()
        .h(30.0)
        .gap(8.0)
        .center_y()
        .child(icon(&icons::TEXT_SIZE, 15.0).color(t.text_secondary))
        .child(text(format!("Text size: {size}")).key("text-size-label").font(type_::BODY).color(t.text).grow(1.0).truncate());
    for tool in steps {
        r = r.child(pinnable(icon_button(tool.key.clone(), tool.icon, &tool.label, false, t, |_: &mut State| {}), tool, true));
    }
    r
}

/// Tools that share a row family lay out together: a pressed tool is a button that reads pressed,
/// so it sits in the buttons' rows, not on a line of its own.
fn row_family(look: &Look) -> u8 {
    match look {
        Look::Chip => 0,
        Look::Button | Look::Pressed(_) => 1,
        Look::Wide => 2,
        Look::Toggle(_) => 3,
        Look::Stepper => 4,
    }
}

/// How many tools from the start of `tools` share the first one's row family.
fn run_len(tools: &[Tool]) -> usize {
    let family = tools.first().map_or(0, |t| row_family(&t.look));
    tools.iter().take_while(|t| row_family(&t.look) == family).count()
}

/// The Tools pane's tools in a section's body: switches as rows, buttons three to a row, the text
/// size steps as one row, chips wrapped.
pub(crate) fn body(tools: &[Tool], s: &State, t: Theme) -> El {
    let d = &s.debug;
    let mut c = col().w_full().gap(6.0);
    let mut i = 0;
    while i < tools.len() {
        let tool = &tools[i];
        let run = run_len(&tools[i..]);
        let run = &tools[i..i + run];
        c = c.child(match tool.look {
            Look::Chip => {
                let mut chips = row().w_full().gap(4.0).flex_wrap();
                for tool in run {
                    chips = chips.child(chip(tool, false, true, t));
                }
                chips
            }
            Look::Button | Look::Pressed(_) => crate::debug::wrap_row(
                run.iter()
                    .map(|tool| match tool.look {
                        Look::Pressed(_) => pressed(tool, running(s, tool), shown(s, tool), t),
                        _ => button(tool, t),
                    })
                    .collect(),
            ),
            Look::Wide => col().w_full().gap(6.0).children(run.iter().map(|tool| button(tool, t).self_start())),
            Look::Toggle(_) => col().w_full().gap(6.0).children(run.iter().map(|tool| match tool.look {
                Look::Toggle(sw) => toggle(tool, sw.on(s), t),
                _ => button(tool, t),
            })),
            Look::Stepper => stepper(d, &run.iter().collect::<Vec<_>>(), t),
        });
        i += run.len();
    }
    c
}

/// A section's header: its chevron, name and count. A press collapses or expands it, a drag
/// moves it, ⌥↑ and ⌥↓ move it from the keyboard.
fn header(slot: &Slot, dragged: bool, t: Theme) -> El {
    let id = slot.spec.id;
    let chevron = if slot.collapsed { &icons::CHEVRON_RIGHT } else { &icons::CHEVRON_DOWN };
    let head = row()
        .key(format!("tools-header-{id}"))
        .role("button")
        .label(slot.spec.label)
        .help(format!(
            "{}: press to {}, drag or {} {} to move",
            slot.spec.label,
            if slot.collapsed { "expand" } else { "collapse" },
            crate::shortcut_label::label("alt+up"),
            crate::shortcut_label::label("alt+down")
        ))
        .expanded(!slot.collapsed)
        .focusable(true)
        .w_full()
        .h(registry::HEADER_H)
        .px(4.0)
        .gap(6.0)
        .center_y()
        .radius(radius::SM)
        .hover(t.hover)
        .child(icon(chevron, 12.0).color(t.text_secondary))
        .child(text(slot.spec.label).key(format!("tools-{id}")).font(type_::LABEL).color(t.text_secondary).grow(1.0).truncate())
        .child(text(slot.tools.len().to_string()).font(type_::MONO_CAPTION).color(t.text_secondary.alpha(0.7)))
        .on_press(move |s: &mut State| registry::toggle_collapsed(s, id))
        .on_drag(move |s: &mut State, d: &mut rune::Drag, tx: &mut Tx| {
            registry::drag(s, id, d);
            tx.request_poll();
        })
        .on_key(move |s: &mut State, k: &KeyEvent, tx: &mut Tx| {
            let by = match k.key {
                Key::Up if k.mods.alt => -1,
                Key::Down if k.mods.alt => 1,
                _ => return false,
            };
            registry::move_section(s, id, by, true);
            tx.request_poll();
            true
        });
    if dragged { head.fill(t.hover) } else { head }
}

/// The row at the top of the pane: the palette's button and Customize.
fn toolbar(s: &State, t: Theme) -> El {
    let open = row()
        .key("palette-open")
        .role("button")
        .label("Run a tool")
        .help(format!("Run a tool, open a pane or pick a device by name ({})", crate::palette::SHORTCUT.label()))
        .grow(1.0)
        .min_w(0.0)
        .h(28.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .hover(t.hover)
        .on_press(crate::palette::open)
        .child(icon(&icons::SEARCH, 15.0).color(t.text_secondary))
        .child(text("Run a tool…").font(type_::LABEL).color(t.text_secondary).grow(1.0).truncate())
        .child(text(crate::palette::SHORTCUT.label()).font(type_::MONO_CAPTION).color(t.text_secondary.alpha(0.8)));
    let custom = crate::view::toggle_button(
        CUSTOMIZE_KEY,
        &icons::SLIDERS,
        "Customize the tools: sections and pins",
        s.tool_ui.customizing,
        None,
        t,
    )
    .on_press(|s: &mut State| s.tool_ui.customizing = !s.tool_ui.customizing);
    row().key("tools-bar").w_full().gap(6.0).center_y().child(open).child(custom)
}

/// The Customize button's key: the popover opens under it.
pub const CUSTOMIZE_KEY: &str = "tools-customize";

/// The Tools pane (#279), the same on iOS and Android: the palette's button and Customize, the
/// pinned tools, then the sections in the user's order, each collapsible, draggable and hideable.
pub fn pane(s: &State, t: Theme) -> El {
    let mut c = col().key("tools-pane").w_full().gap(8.0).child(toolbar(s, t));
    let Some(ctx) = Context::of_state(s) else { return c };
    let reg = Registry::standard();
    let prefs = &s.prefs.current.tool_layout;
    let favorites = reg.favorites(&ctx, prefs);
    if !favorites.is_empty() {
        let mut chips = row().key("tools-favorites").w_full().gap(4.0).flex_wrap();
        for tool in &favorites {
            // A chip, whatever the tool looks like in its section: a pin is a short way in.
            chips = chips.child(chip(
                &Tool { look: Look::Chip, key: format!("pin-{}", tool.key), ..tool.clone() },
                running(s, tool),
                shown(s, tool),
                t,
            ));
        }
        c = c.child(text("Pinned").key("tools-pinned").font(type_::LABEL).color(t.text_secondary).pt(2.0)).child(chips);
    }
    let all = reg.layout(&ctx, prefs, PaneId::Tools);
    let slots = registry::arrange(all, s.tool_ui.drag);
    if slots.is_empty() {
        let note = "Every section is hidden: Customize (the sliders above) shows them again";
        return c.child(text(note).key("tools-all-hidden").font(type_::BODY).color(t.text_secondary).wrap());
    }
    let dragging = s.tool_ui.drag;
    for slot in &slots {
        let dragged = dragging.is_some_and(|d| d.id == slot.spec.id);
        let mut section = col().key(format!("tools-section-{}", slot.spec.id)).w_full().gap(4.0).child(header(slot, dragged, t));
        // While a header moves the sections are their headers alone, each the same height.
        if !slot.collapsed && dragging.is_none() {
            section = section.child(body(&slot.tools, s, t));
        }
        c = c.child(section);
    }
    c
}

/// The Customize popover under its button: every section of this device with a switch to show or
/// hide it and buttons to move it, the pinned tools with a button to unpin each, and a reset.
pub fn customize(s: &State, t: Theme) -> Option<El> {
    if !s.tool_ui.customizing {
        return None;
    }
    let ctx = Context::of_state(s)?;
    let reg = Registry::standard();
    let prefs = &s.prefs.current.tool_layout;
    let small = |key: String, glyph: &'static Icon, label: String, on: Box<dyn Fn(&mut State)>| {
        icon_button(key, glyph, &label, false, t, move |s: &mut State| on(s)).help(label)
    };
    let mut card = col()
        .key("tools-customize-menu")
        .role("dialog")
        .label("Customize the tools")
        .w(300.0)
        .padding(10.0)
        .gap(6.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(6.0, 18.0, Color::BLACK.alpha(0.45))
        .anchored_fit(CUSTOMIZE_KEY, Side::Bottom, Align::End, 4.0)
        .modal(true, |s: &mut State| s.tool_ui.customizing = false)
        .child(text("Sections").font(type_::SECTION).color(t.text_secondary));
    // The sections scroll, so the pins and the reset button stay in the window however many there are.
    let mut sections = col().w_full().gap(6.0);
    for slot in reg.layout(&ctx, prefs, PaneId::Tools) {
        let id = slot.spec.id;
        let color = if slot.hidden { t.text_secondary.alpha(0.6) } else { t.text };
        let eye = if slot.hidden { &icons::EYE_OFF } else { &icons::EYE };
        sections = sections.child(
            row()
                .key(format!("customize-row-{id}"))
                .w_full()
                .gap(4.0)
                .center_y()
                .child(
                    small(
                        format!("customize-eye-{id}"),
                        eye,
                        format!("{} {}", if slot.hidden { "Show" } else { "Hide" }, slot.spec.label),
                        Box::new(move |s| registry::toggle_hidden(s, id)),
                    )
                    .checked(!slot.hidden),
                )
                .child(text(slot.spec.label).font(type_::BODY).color(color).grow(1.0).min_w(0.0).truncate())
                .child(small(
                    format!("customize-up-{id}"),
                    &icons::CHEVRON_UP,
                    format!("Move {} up", slot.spec.label),
                    Box::new(move |s| registry::move_section(s, id, -1, false)),
                ))
                .child(small(
                    format!("customize-down-{id}"),
                    &icons::CHEVRON_DOWN,
                    format!("Move {} down", slot.spec.label),
                    Box::new(move |s| registry::move_section(s, id, 1, false)),
                )),
        );
    }
    card = card.child(sections.scroll(rune::ScrollSpec { stick_bottom: false }).shrink().min_h(0.0));
    card = card.child(text("Pinned tools").font(type_::SECTION).color(t.text_secondary).pt(4.0));
    let pinned = reg.favorites(&ctx, prefs);
    if pinned.is_empty() {
        card = card.child(text("Right-click a tool to pin it").key("customize-no-pins").font(type_::BODY).color(t.text_secondary).wrap());
    }
    for tool in pinned {
        let id = tool.id.clone();
        card = card.child(
            row()
                .w_full()
                .gap(4.0)
                .center_y()
                .child(text(tool.label.clone()).font(type_::BODY).color(t.text).grow(1.0).min_w(0.0).truncate())
                .child(small(
                    format!("customize-unpin-{}", tool.id),
                    &icons::CLOSE,
                    format!("Unpin {}", tool.label),
                    Box::new(move |s| {
                        s.prefs.current.tool_layout.toggle_favorite(&id);
                    }),
                )),
        );
    }
    Some(
        card.child(
            row()
                .key("customize-reset")
                .role("button")
                .label("Reset layout")
                .help("Put the sections back in their order, expanded and shown; the pins stay")
                .h(28.0)
                .px(10.0)
                .center_y()
                .radius(radius::SM)
                .fill(t.control_off)
                .hover(t.hover)
                .on_press(registry::reset)
                .child(text("Reset layout").font(type_::LABEL).color(t.text)),
        ),
    )
}

// ----- scenes -----------------------------------------------------------------------------------

/// `tools-customize`: the iOS device's Tools pane, one section collapsed, one hidden, one tool
/// pinned, and the Customize popover open.
pub fn customize_scene(s: &mut State) {
    crate::demo(s);
    let p = &mut s.prefs.current.tool_layout;
    p.set_collapsed("audio", true);
    p.set_hidden("location", true);
    p.toggle_favorite("memory_warning");
    s.tool_ui.customizing = true;
}

/// `tools-pinned`: the Android phone's Tools pane with three tools pinned, two sections collapsed
/// and Audio moved up.
pub fn pinned_scene(s: &mut State) {
    crate::bodies::android_scene(s);
    let p = &mut s.prefs.current.tool_layout;
    for id in ["screenshot", "rotate", "audio_mute"] {
        p.toggle_favorite(id);
    }
    p.set_collapsed("network", true);
    p.set_collapsed("files", true);
    p.set_order(&["audio", "state"]);
}

/// The Tools pane customized and pinned.
pub static SCENES: &[crate::Scene] = &[("tools-customize", customize_scene), ("tools-pinned", pinned_scene)];

#[cfg(test)]
mod tests {
    use rune::Key;

    use super::*;
    use crate::registry::testing::{chord, info, press, right_click, settle, top, window};
    use crate::registry::{Prefs, SECTIONS};

    fn ctx(platform: Platform) -> Context {
        Context { platform: Some(platform), ..Context::default() }
    }

    /// Record and Share read pressed but sit among the buttons: the capture section is one run
    /// (one wrapped row of chips), not a line per pressed tool.
    #[test]
    fn pressed_tools_share_the_buttons_row() {
        let with = |look| {
            let mut t = Tool::new("x", "k", "X");
            t.look = look;
            t
        };
        let capture = [
            with(Look::Button),
            with(Look::Pressed(Switch::ScreenRecord)),
            with(Look::Button),
            with(Look::Button),
            with(Look::Pressed(Switch::ScreenShare)),
            with(Look::Button),
        ];
        assert_eq!(run_len(&capture), 6, "one row family, so one wrapped row");
        let mixed = [with(Look::Button), with(Look::Wide), with(Look::Pressed(Switch::ScreenShare))];
        assert_eq!(run_len(&mixed), 1);
        assert_eq!(run_len(&mixed[1..]), 1);
    }

    fn ids(platform: Platform) -> Vec<&'static str> {
        Registry::standard().layout(&ctx(platform), &Prefs::default(), PaneId::Tools).iter().map(|s| s.spec.id).collect()
    }

    /// #562: Android's tools are the method table's Android methods, less the window's own, every
    /// one in a group; nothing from iOS alone. Still true as registry data.
    #[test]
    fn android_lists_the_method_tables_android_methods() {
        let c = Context { facts: Facts { api: Some(36), ..Facts::default() }, ..ctx(Platform::Android) };
        let tools = from_methods(&c);
        let mut listed: Vec<&str> = tools.iter().filter(|t| t.listed).map(|t| t.id.as_str()).collect();
        let mut want: Vec<&str> = sim_api::METHODS
            .iter()
            .map(|m| m.0)
            .filter(|m| sim_api::platforms(m).contains(&Platform::Android) && !WINDOW_METHODS.contains(m))
            .collect();
        listed.sort_unstable();
        want.sort_unstable();
        assert_eq!(listed, want, "every Android method, once");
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
        for m in ["dynamic_island", "keyboard_language", "boot", "devices", "host"] {
            assert!(!listed.contains(&m), "{m} isn't an Android device tool");
        }
        // Groups in order, each tool where #562 puts it.
        let groups: Vec<Group> = tools.iter().map(|t| group_of(&t.id)).collect();
        assert!(groups.windows(2).all(|w| w[0] <= w[1]), "{groups:?}");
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
        // Each group is a registered section for Android, named as the panel always has.
        for (g, label) in [
            (Group::State, "State"),
            (Group::Network, "Network"),
            (Group::Files, "Files"),
            (Group::Apps, "Apps and processes"),
            (Group::Audio, "Audio"),
            (Group::Notifications, "Notifications"),
            (Group::Camera, "Camera"),
            (Group::Pairing, "Pairing"),
            (Group::Car, "Car"),
            (Group::Capture, "Screen, streaming and logs"),
            (Group::Input, "Input"),
            (Group::More, "More"),
        ] {
            let spec = SECTIONS.iter().find(|s| s.id == g.id() && s.platforms.contains(&Platform::Android));
            assert_eq!(spec.map(|s| s.label), Some(label), "{g:?}");
        }
    }

    /// iOS keeps every control it had, under the keys it had; its other methods are chips in the
    /// same sections as Android's (#720).
    #[test]
    fn ios_keeps_its_controls_and_lists_its_methods_as_android_does() {
        let c = ctx(Platform::Ios);
        let curated: Vec<Tool> = curated(&c).into_iter().filter(|t| t.pane == PaneId::Tools).collect();
        let keys: Vec<&str> = curated.iter().map(|t| t.key.as_str()).collect();
        for k in [
            "overlay-flash-updates",
            "overlay-copied-images",
            "overlay-blended-layers",
            "overlay-offscreen",
            "overlay-cache-hits",
            "overlay-misaligned",
            "toggle-contrast",
            "text-smaller",
            "text-larger",
            "toggle-keyboard",
            "toggle-island",
            "memory-warning",
            "reset-keychain",
            "toggle-mute",
            "toggle-record",
            "bio-enroll",
            "bio-unenroll",
            "bio-face-match",
            "bio-face-nomatch",
            "bio-touch-match",
            "status-demo",
            "status-clear",
            "location-cupertino",
            "location-london",
            "location-tokyo",
        ] {
            assert!(keys.contains(&k), "{k}");
        }
        let ios = ids(Platform::Ios);
        assert_eq!(ios[..8], ["overlays", "accessibility", "hardware", "audio", "biometrics", "status-bar", "location", "dev-overlays"]);
        assert!(ios.contains(&"state") && ios.contains(&"files") && ios.contains(&"notifications"), "{ios:?}");
        let all = Registry::standard().tools(&c);
        let push = all.iter().find(|t| t.id == "push").expect("push");
        assert!(push.listed && push.section == "notifications" && push.look == Look::Chip && push.key == "tool-push", "{push:?}");
        assert_eq!(all.iter().filter(|t| t.id == "memory_warning").count(), 1, "a control isn't also a chip");
        // A method whose variants are controls (the Biometrics buttons, the Location presets, the
        // overlays, the text size steps) isn't listed again as a bare chip.
        for m in ["biometric", "location", "ca_debug", "content_size", "status_bar", "audio_mute"] {
            assert!(!all.iter().any(|t| t.id == m && t.look == Look::Chip), "{m}");
        }
        // Android has the groups its methods fall in, the same pane.
        let android = ids(Platform::Android);
        assert!(
            android.starts_with(&["state", "network", "files"]) && android.contains(&"audio") && android.contains(&"more"),
            "{android:?}"
        );
    }

    /// #720: both platforms' Tools panes are built from the method table the same way: every
    /// method of the platform (less the window's own and those a control already is) is a chip in
    /// its group's section, with the same key, look and press on each.
    #[test]
    fn both_platforms_list_the_method_table_the_same_way() {
        for platform in [Platform::Ios, Platform::Android] {
            let c = ctx(platform);
            let controls: Vec<Tool> = curated(&c).into_iter().filter(|t| t.pane == PaneId::Tools).collect();
            let slots = Registry::standard().layout(&c, &Prefs::default(), PaneId::Tools);
            let listed: Vec<&Tool> = slots.iter().flat_map(|s| &s.tools).filter(|t| t.look == Look::Chip).collect();
            let mut got: Vec<&str> = listed.iter().map(|t| t.id.as_str()).collect();
            let mut want: Vec<&str> = sim_api::METHODS
                .iter()
                .map(|m| m.0)
                .filter(|m| {
                    sim_api::platforms(m).contains(&platform)
                        && !WINDOW_METHODS.contains(m)
                        && !controls.iter().any(|t| t.id.split(':').next() == Some(*m))
                })
                .collect();
            got.sort_unstable();
            want.sort_unstable();
            assert_eq!(got, want, "{platform:?}: every method, once, in the pane");
            for t in listed {
                assert_eq!(t.section, group_of(&t.id).id(), "{platform:?} {}", t.id);
                assert_eq!((t.key.clone(), &t.does), (key(&t.id), &does(&t.id)), "{platform:?} {}", t.id);
            }
        }
        // A method on both platforms is the same chip on each.
        let on = |p| from_methods(&ctx(p)).into_iter().find(|t| t.id == "screenshot").expect("screenshot");
        assert_eq!(on(Platform::Ios), on(Platform::Android));
    }

    #[test]
    fn destructive_tools_are_flagged_and_gated_tools_say_why() {
        let c = ctx(Platform::Ios);
        let reg = Registry::standard();
        let tool = |c: &Context, id: &str| reg.tools(c).into_iter().find(|t| t.id == id).unwrap_or_else(|| panic!("{id}"));
        assert!(tool(&c, "reset_keychain").asks_first() && tool(&c, "reset_keychain").consequence == UNDONE);
        assert!(!tool(&c, "memory_warning").asks_first());
        // #720: the iOS action that reboots the device asks first, and says it reboots.
        let boot = tool(&c, "network_shape:boot");
        assert!(boot.asks_first() && boot.consequence == REBOOTS, "{boot:?}");
        // #811: its question says it reboots once.
        assert_eq!(boot.question(), REBOOTED_SHAPE_QUESTION);
        assert_eq!(boot.question().matches("reboot").count(), 1, "{}", boot.question());
        assert!(boot.help().contains("asks first"));
        assert!(!tool(&c, "network_shape:lte").asks_first());
        // #720: a destructive method that only selects a pane or says how to reach it doesn't ask:
        // there is nothing to confirm.
        // Android has all five; iOS has those its method table lists.
        for p in [Platform::Ios, Platform::Android] {
            for m in ["erase", "uninstall", "rm", "clear_container", "kill"] {
                let found = reg.tools(&ctx(p)).into_iter().find(|t| t.id == m);
                let Some(t) = (if p == Platform::Android { Some(found.unwrap_or_else(|| panic!("Android {m}"))) } else { found }) else {
                    continue;
                };
                assert!(!t.asks_first() && !t.destructive, "{p:?} {m}");
            }
        }
        assert!(!tool(&ctx(Platform::Android), "screenshot").destructive);
        let android = ctx(Platform::Android);
        // #562: tools the device can't use are dimmed with the reason.
        let old =
            Context { facts: Facts { api: Some(34), tag: Some("google_apis".into()), form_factor: Some(FormFactor::Phone) }, ..android };
        assert!(tool(&old, "audio_mute").why_not.is_some_and(|w| w.contains("API 35") && w.contains("API 34")));
        assert_eq!(tool(&old, "push").why_not, None);
        // #1350: what the phone can never use isn't offered at all.
        for m in ["fold", "rotary", "xr", "vehicle"] {
            assert!(!reg.tools(&old).iter().any(|t| t.id == m), "{m} on a phone");
        }
    }

    #[test]
    fn tools_open_their_view_or_act() {
        // #662: the data's chips, the log's included, select the sidebar's panes; none opens in the canvas.
        assert_eq!(does("processes"), Does::Pane(PaneId::Processes));
        assert_eq!(does("connections"), Does::Pane(PaneId::Network));
        assert_eq!(does("network_shape"), Does::Pane(PaneId::Network));
        assert_eq!(does("containers"), Does::Pane(PaneId::Storage));
        assert_eq!(does("console"), Does::Pane(PaneId::Logs));
        assert_eq!(does("camera_link"), Does::Pane(PaneId::Camera), "the camera tool is the sidebar's Camera pane");
        assert_eq!(does("camera_links"), Does::Pane(PaneId::Camera));
        assert_eq!(does("screenshot"), Does::Act(Action::Screenshot));
        assert_eq!(does("audio_mute"), Does::Act(Action::Debug(DebugAction::ToggleMute)));
        assert_eq!(does("tap"), Does::Nothing, "needs a point");
        assert_eq!(about("Override status bar. Android: SystemUI's demo mode"), "Override status bar");
        assert_eq!(about("Increase Contrast (Android: high-contrast text)"), "Increase Contrast");
    }

    /// #562: tools the device can't use are dimmed with the reason.
    #[test]
    fn gated_tools_say_why() {
        let pixel =
            |image: &str, form_factor| Facts::of(&crate::android_info("p", form_factor, image, sim_core::device::DeviceState::Booted));
        let old = pixel("android-34;google_apis", FormFactor::Phone);
        assert_eq!(old.api, Some(34));
        assert!(why_not("audio_mute", &old).is_some_and(|w| w.contains("API 35") && w.contains("API 34")));
        assert_eq!(why_not("audio_mute", &pixel("android-36;google_apis", FormFactor::Phone)), None);
        assert!(why_not("push", &pixel("android-36;google_apis_playstore", FormFactor::Phone)).is_some());
        assert_eq!(why_not("push", &old), None);
        assert_eq!(why_not("fold", &old), None, "a form factor's tools are hidden, not dimmed (#1350)");
    }

    /// iOS and Android get the same Tools pane: the palette's button, Customize, a header per
    /// section that both have. A press on a header collapses its section and keeps it that way in the
    /// settings, on each.
    #[test]
    fn both_platforms_have_the_same_pane_and_a_header_collapses_its_section() {
        for (scene, tool_in_audio) in [(crate::demo as fn(&mut State), "toggle-mute"), (crate::bodies::android_scene, "tool-audio_mute")] {
            let mut rt = window(scene);
            for key in ["tools-pane", "tools-bar", "palette-open", "tools-customize", "tools-header-audio", "tools-audio"] {
                assert!(info(&rt, key).is_some(), "{key}");
            }
            assert!(info(&rt, tool_in_audio).is_some(), "{tool_in_audio}: the Audio section lists it");
            press(&mut rt, "tools-header-audio");
            assert!(info(&rt, tool_in_audio).is_none(), "collapsed: its tools are gone");
            assert!(info(&rt, "tools-header-audio").is_some(), "and its header stays");
            assert_eq!(rt.state.prefs.current.tool_layout.collapsed, ["audio"]);
            press(&mut rt, "tools-header-audio");
            assert!(info(&rt, tool_in_audio).is_some(), "expanded again");
            assert!(rt.state.prefs.current.tool_layout.collapsed.is_empty());
        }
    }

    /// In a window too short for the whole list, Customize stays inside the window and its
    /// sections scroll (`anchored_fit`), instead of running off the bottom.
    #[test]
    fn customize_fits_a_short_window() {
        let mut s = crate::init();
        crate::demo(&mut s);
        let mut rt = rune::Runtime::new(s, crate::view::view, (1240.0, 400.0), rune::Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        settle(&mut rt);
        press(&mut rt, CUSTOMIZE_KEY);
        settle(&mut rt);
        let [_, y, _, h] = info(&rt, "tools-customize-menu").expect("the menu is open").rect;
        assert!(y >= 0.0 && y + h <= 400.0 + 0.5, "inside the window: y {y}, h {h}");
    }

    /// Customize hides and shows a section and moves it up and down; the pane follows.
    #[test]
    fn customize_hides_and_moves_sections() {
        let mut rt = window(crate::demo);
        press(&mut rt, CUSTOMIZE_KEY);
        assert!(info(&rt, "tools-customize-menu").is_some());
        press(&mut rt, "customize-eye-hardware");
        assert!(info(&rt, "tools-header-hardware").is_none(), "hidden: gone from the pane");
        assert!(info(&rt, "customize-row-hardware").is_some(), "but still in Customize, to show again");
        assert_eq!(rt.state.prefs.current.tool_layout.hidden, ["hardware"]);
        press(&mut rt, "customize-eye-hardware");
        assert!(info(&rt, "tools-header-hardware").is_some());
        assert!(top(&rt, "tools-header-accessibility") < top(&rt, "tools-header-hardware"));
        press(&mut rt, "customize-up-hardware");
        assert!(top(&rt, "tools-header-hardware") < top(&rt, "tools-header-accessibility"), "moved above");
        assert_eq!(rt.state.prefs.current.tool_layout.order[..3], ["overlays", "hardware", "accessibility"]);
        press(&mut rt, "customize-down-hardware");
        press(&mut rt, "customize-down-hardware");
        assert!(top(&rt, "tools-header-audio") < top(&rt, "tools-header-hardware"), "moved below");
        press(&mut rt, "customize-reset");
        assert_eq!(rt.state.prefs.current.tool_layout, Prefs::default());
        assert!(top(&rt, "tools-header-accessibility") < top(&rt, "tools-header-hardware"));
    }

    /// Dragging a header moves its section, a short press still collapses it, and a keyboard moves
    /// it too (⌥↓, ⌥↑).
    #[test]
    fn a_header_drags_and_moves_from_the_keyboard() {
        let mut rt = window(crate::demo);
        let before = ids(Platform::Ios);
        assert_eq!(before[0], "overlays");
        let (x, y) = rt.find("tools-header-overlays").expect("header");
        rt.pointer_down(x, y);
        // Down two headers' pitch: overlays lands third.
        rt.pointer_move(x, y + registry::PITCH * 2.0 + 3.0);
        settle(&mut rt);
        assert!(rt.state.tool_ui.drag.is_some(), "a drag is in progress");
        assert!(info(&rt, "toggle-contrast").is_none(), "the sections fold to their headers while one moves");
        rt.pointer_up(x, y + registry::PITCH * 2.0 + 3.0);
        settle(&mut rt);
        assert!(rt.state.tool_ui.drag.is_none());
        assert_eq!(rt.state.prefs.current.tool_layout.order[..3], ["accessibility", "hardware", "overlays"]);
        assert!(rt.state.prefs.current.tool_layout.collapsed.is_empty(), "a drag isn't a press");
        assert!(info(&rt, "toggle-contrast").is_some(), "the bodies are back");
        // A press that moves a hair is a click.
        let (x, y) = rt.find("tools-header-overlays").expect("header");
        rt.pointer_down(x, y);
        rt.pointer_move(x, y + 1.0);
        rt.pointer_up(x, y + 1.0);
        settle(&mut rt);
        assert_eq!(rt.state.prefs.current.tool_layout.collapsed, ["overlays"]);
        press(&mut rt, "tools-header-overlays");
        // ⌥↑ on the focused header.
        rt.update(|_, tx| tx.focus("tools-header-overlays", true));
        settle(&mut rt);
        chord(&mut rt, Key::Up, false, true);
        assert_eq!(rt.state.prefs.current.tool_layout.order[..3], ["accessibility", "overlays", "hardware"]);
        chord(&mut rt, Key::Down, false, true);
        assert_eq!(rt.state.prefs.current.tool_layout.order[..3], ["accessibility", "hardware", "overlays"]);
        chord(&mut rt, Key::Down, false, true);
        assert_eq!(rt.state.prefs.current.tool_layout.order[..4], ["accessibility", "hardware", "audio", "overlays"]);
    }

    /// A right-click pins a tool to the strip at the top; the strip's chip runs it; Customize
    /// unpins; and the pins are in the settings.
    #[test]
    fn a_right_click_pins_a_tool_and_the_pin_runs_it() {
        let mut rt = window(crate::bodies::android_scene);
        assert!(info(&rt, "tools-favorites").is_none(), "nothing pinned: no strip");
        right_click(&mut rt, "tool-rotate");
        assert_eq!(rt.state.prefs.current.tool_layout.favorites, ["rotate"]);
        assert_eq!(rt.state.status.as_deref(), Some("Pinned rotate"));
        assert!(info(&rt, "tools-favorites").is_some() && info(&rt, "pin-tool-rotate").is_some());
        assert!(top(&rt, "pin-tool-rotate") < top(&rt, "tools-header-state"), "above the sections");
        right_click(&mut rt, "tool-shake");
        assert_eq!(rt.state.prefs.current.tool_layout.favorites, ["rotate", "shake"]);
        assert!(
            info(&rt, "pin-tool-shake").is_some_and(|r| r.rect[0] > info(&rt, "pin-tool-rotate").map_or(f32::MAX, |s| s.rect[0])),
            "in the order pinned"
        );
        rt.poll = None;
        press(&mut rt, "pin-tool-rotate");
        assert_eq!(rt.state.actions, [Action::Rotate], "the pin runs it");
        rt.state.actions.clear();
        // A tool that only says how to reach it can't be pinned.
        right_click(&mut rt, "tool-settle");
        assert_eq!(rt.state.prefs.current.tool_layout.favorites, ["rotate", "shake"]);
        assert!(rt.state.status.as_deref().is_some_and(|s| s.contains("nothing to pin")));
        // Unpin from the strip's own right-click, and from Customize.
        right_click(&mut rt, "pin-tool-shake");
        assert_eq!(rt.state.prefs.current.tool_layout.favorites, ["rotate"]);
        press(&mut rt, CUSTOMIZE_KEY);
        press(&mut rt, "customize-unpin-rotate");
        assert!(rt.state.prefs.current.tool_layout.favorites.is_empty());
        assert!(info(&rt, "tools-favorites").is_none());
    }

    /// A pin on iOS is the same tool on Android where there is one: ids are the API's method names.
    #[test]
    fn a_pin_names_the_tool_not_the_platform() {
        let mut rt = window(crate::demo);
        right_click(&mut rt, "toggle-contrast");
        assert_eq!(rt.state.prefs.current.tool_layout.favorites, ["increase_contrast"]);
        assert!(info(&rt, "pin-toggle-contrast").is_some(), "iOS: its control, pinned as a chip");
        let favorites = rt.state.prefs.current.tool_layout.clone();
        let mut rt = window(crate::bodies::android_scene);
        rt.update(move |s, _| s.prefs.current.tool_layout = favorites.clone());
        settle(&mut rt);
        assert!(info(&rt, "pin-tool-increase_contrast").is_some(), "Android: its tool of that name");
    }

    /// The layout survives a restart: written to the settings file, read back, and the next window
    /// draws it.
    #[test]
    fn the_layout_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("simee-tools-{}-{:?}", std::process::id(), std::thread::current().id()));
        let path = dir.join("desktop.json");
        let mut s = crate::init();
        crate::demo(&mut s);
        s.prefs = crate::settings::Store::open(path.clone());
        registry::toggle_collapsed(&mut s, "audio");
        registry::toggle_hidden(&mut s, "location");
        registry::move_section(&mut s, "biometrics", -2, false);
        let tool = Registry::standard().tools(&ctx(Platform::Ios)).into_iter().find(|t| t.id == "memory_warning").expect("tool");
        registry::toggle_favorite(&mut s, &tool);
        s.prefs.flush();
        let again = crate::settings::Store::open(path);
        let mut next = crate::init_with(again, None);
        crate::demo(&mut next);
        let _ = std::fs::remove_dir_all(&dir);
        let slots = registry::layout(&next);
        let order: Vec<(&str, bool, bool)> = slots.iter().map(|s| (s.spec.id, s.collapsed, s.hidden)).collect();
        assert_eq!(
            order[..8],
            [
                ("overlays", false, false),
                ("accessibility", false, false),
                ("biometrics", false, false),
                ("hardware", false, false),
                ("audio", true, false),
                ("status-bar", false, false),
                ("location", false, true),
                ("dev-overlays", false, false),
            ]
        );
        assert_eq!(next.prefs.current.tool_layout.favorites, ["memory_warning"]);
        let mut rt = rune::Runtime::new(next, crate::view::view, (1240.0, 870.0), rune::Env::new(true, 2.0));
        settle(&mut rt);
        assert!(
            info(&rt, "tools-header-location").is_none() && info(&rt, "toggle-mute").is_none() && info(&rt, "pin-memory-warning").is_some()
        );
    }

    /// Hiding every section says so and how to get them back.
    #[test]
    fn with_every_section_hidden_the_pane_says_so() {
        let mut rt = window(crate::demo);
        rt.update(|s, _| ids(Platform::Ios).into_iter().for_each(|id| registry::toggle_hidden(s, id)));
        settle(&mut rt);
        assert!(info(&rt, "tools-all-hidden").is_some());
        assert!(info(&rt, "palette-open").is_some() && info(&rt, "tools-customize").is_some(), "the way back stays");
    }
}
