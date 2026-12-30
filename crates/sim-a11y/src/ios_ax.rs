//! iOS observation (#2118): the in-device accessibility helper's answer as per-window trees.
//!
//! The helper is `crates/sim-coresim/native/axserver.m`; `sim_coresim::axserver` runs it and is the
//! client. It reads one tree per process the way XCTest does (`userTestingSnapshotForElement:`):
//! SpringBoard, then each app on screen, with a web view's or remote view's content (another
//! process) hung under the `AXRemoteElement` that hosts it. This module is the pure half: the
//! transport's frames, the request, and [`parse`], which turns the answer into [`Observation`]:
//! one [`Window`] per window of each process, each a tree of [`A11yNode`], plus the raw ingredients
//! of the shared observation envelope (pid, bundle id, window kind, bounds in pixels, focus).
//! Mapping those into the envelope is a separate step.
//!
//! Frames, both ways: a 4-byte big-endian length, then that many bytes of UTF-8 JSON (as the
//! Android server's). The helper's node fields are XCTest's snapshot attributes:
//! `class`/`base` (the element's class and its UIKit base class), `type` (the automation type,
//! `XCUIElementType` numbering, except 1 for the application and 2 for a window), `traits`
//! (`UIAccessibilityTraits`, public and private bits), `frame` (points, `[x, y, w, h]`), and `ax`
//! (the element's AX identity, `{pid=..} {uid=[ID:n hash:0x..]}`).
//!
//! Nodes carry a structural `native.key` (the path of role and index, or identifier, from the
//! window down): AX identities aren't stable (a rebuilt SwiftUI row gets a new one, and one element
//! can be reachable from two parents), so the identity is only `native.ax_id`, a matching hint
//! within one session.
//!
//! A remote view's content (a share sheet's items, drawn by a view service) comes in that process's
//! own space, from its own origin, though the view shows elsewhere in the window (#2838). The
//! helper sends the remote element's own frame there (`remote_frame`), and [`parse`] moves the
//! subtree by the host's frame minus it (`place_remote`), so every box is in the window's space.
//! Web content gives its page's elements in its host process's window space already, so it moves
//! only as its host does (#3049). The nodes drawn by another process carry `native.remote_view`, the
//! host `native.remote_offset`, the move in pixels, and `native.remote_app`, the drawing process's
//! bundle id when that process is read in the same answer.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unicode_segmentation::UnicodeSegmentation;

use super::{A11yNode, Bounds, Role, finish, ios_dupes, ios_windows, mark_clipped};

/// The largest frame either side accepts, 64 MiB (a long web page's tree is a few megabytes).
pub const MAX_FRAME: usize = 64 << 20;

/// How long, by default, the helper keeps retrying a process whose accessibility server is still
/// loading (a fresh device or an app launched before ApplicationAccessibility went on).
pub const DEFAULT_WAIT_MS: u64 = 8000;

/// `body` as one frame. Bodies past [`MAX_FRAME`] are refused: no reader would accept them.
pub fn encode_frame(body: &[u8]) -> Result<Vec<u8>, String> {
    if body.len() > MAX_FRAME {
        return Err(format!("a frame of {} bytes; the largest is {MAX_FRAME}", body.len()));
    }
    let len = u32::try_from(body.len()).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(body);
    Ok(out)
}

/// The body length a frame's 4-byte header announces; past [`MAX_FRAME`] the peer isn't speaking
/// this protocol.
pub fn frame_len(header: [u8; 4]) -> Result<usize, String> {
    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_FRAME {
        return Err(format!("the helper announced a frame of {len} bytes; the largest is {MAX_FRAME}"));
    }
    Ok(len)
}

/// The `observe` request: the shell's pid and bundle id (SpringBoard, or another platform's
/// [`SHELLS`]; the host knows the device's process tree, the helper reads the apps on screen itself)
/// and how long to retry a process still loading its server.
pub fn observe_request(shell: Option<(i32, &str)>, wait_ms: u64) -> Vec<u8> {
    let mut req = json!({"op": "observe", "wait_ms": wait_ms});
    if let Some((pid, bundle)) = shell {
        req["springboard"] = json!(pid);
        req["springboard_bundle"] = json!(bundle);
    }
    req.to_string().into_bytes()
}

/// The `ping` request.
pub fn ping_request() -> Vec<u8> {
    br#"{"op":"ping"}"#.to_vec()
}

/// The `screen` request (#6017): the main display as it is now, for the pointer.
pub fn screen_request() -> Vec<u8> {
    br#"{"op":"screen"}"#.to_vec()
}

/// The answer to [`screen_request`]; `None` where the device doesn't say.
pub fn parse_screen(body: &[u8]) -> Result<Option<LiveScreen>, String> {
    #[derive(Deserialize)]
    struct ScreenAnswer {
        t: String,
        #[serde(default)]
        screen: Option<LiveScreen>,
    }
    let a: ScreenAnswer = serde_json::from_slice(body).map_err(|e| format!("the helper's answer isn't its JSON: {e}"))?;
    if a.t == "screen" { Ok(a.screen) } else { Err(format!("the helper answered `{}` to screen", a.t)) }
}

/// The `defaults` request (#2744): what the device's `defaults` would do with `args` (its arguments,
/// `read <domain> <key>` and the like), answered by the helper through CFPreferences.
pub fn defaults_request(args: &[String]) -> Vec<u8> {
    json!({"op": "defaults", "argv": args}).to_string().into_bytes()
}

/// What the device's `defaults` printed, as the helper answers it for a `defaults` request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Defaults {
    /// Its stdout and stderr.
    Printed { out: String, err: String },
    /// A form the helper leaves to the device's own `defaults` (it says why): run that instead.
    Stock(String),
}

/// Parses the helper's answer to a `defaults` request. An `error` answer (a helper that doesn't
/// know the request) is an error.
pub fn parse_defaults(body: &[u8]) -> Result<Defaults, String> {
    #[derive(Deserialize)]
    struct DefaultsAnswer {
        t: String,
        #[serde(default)]
        stock: bool,
        why: Option<String>,
        out: Option<String>,
        err: Option<String>,
        code: Option<String>,
        message: Option<String>,
    }
    let a: DefaultsAnswer = serde_json::from_slice(body).map_err(|e| format!("the helper's answer isn't its JSON: {e}"))?;
    match a.t.as_str() {
        "defaults" if a.stock => Ok(Defaults::Stock(a.why.unwrap_or_default())),
        "defaults" => Ok(Defaults::Printed { out: a.out.unwrap_or_default(), err: a.err.unwrap_or_default() }),
        "error" => Err(format!(
            "the helper refused the request ({}): {}",
            a.code.as_deref().unwrap_or("error"),
            a.message.as_deref().unwrap_or("no message")
        )),
        other => Err(format!("the helper answered `{other}` to defaults")),
    }
}

/// Why `args` go to the device's own `defaults` without asking the helper (#2744), or `None` for a
/// form the helper answers as stock `defaults` would: `read <domain> [<key>]`, `delete <domain>
/// <key>` and `write <domain> <key> -string|-int|-integer|-float|-bool|-boolean|-array <value...>`,
/// the domain a name or `-g`/`-globalDomain`/`NSGlobalDomain`. A boolean is one stock takes (yes,
/// no, true or false in any case; it refuses 1 and 0 with its usage text), and an `-array` element
/// one stock keeps as a string ([`plain_array_element`]). The helper checks again (a number that
/// doesn't parse whole, an element whose plist parse isn't itself), so this only spares a round
/// trip and keeps the rules testable.
pub fn defaults_left_to_stock(args: &[String]) -> Option<&'static str> {
    let (Some(verb), Some(domain)) = (args.first(), args.get(1)) else { return Some("not a form the helper answers") };
    let global = matches!(domain.as_str(), "-g" | "-globalDomain" | "NSGlobalDomain");
    if !global && (domain.is_empty() || domain.starts_with(['-', '/', '~'])) {
        return Some("a domain the helper doesn't name");
    }
    match (verb.as_str(), args.len()) {
        ("read", 2 | 3) | ("delete", 3) => None,
        ("write", 5..) => {
            let values = &args[4..];
            match args[3].as_str() {
                "-array" if values.iter().all(|e| plain_array_element(e)) => None,
                "-array" => Some("an -array element stock defaults reads as a plist value"),
                _ if values.len() != 1 => Some("not a form the helper answers"),
                "-string" | "-int" | "-integer" | "-float" => None,
                "-bool" | "-boolean" if ["yes", "no", "true", "false"].iter().any(|b| values[0].eq_ignore_ascii_case(b)) => None,
                "-bool" | "-boolean" => Some("a boolean stock defaults refuses"),
                _ => Some("a type the helper leaves to defaults"),
            }
        }
        _ => Some("not a form the helper answers"),
    }
}

/// Whether stock `defaults write ... -array` keeps `e` as the string it is: it parses each element
/// as a plist value first, so one that opens like a plist (`(`, `{`, `<`, `"`, after any leading
/// whitespace) can become an array, a dictionary, a number, data or an unquoted string. One that
/// starts with `-` reads as a flag.
pub fn plain_array_element(e: &str) -> bool {
    !e.starts_with(|c: char| c.is_whitespace() || matches!(c, '(' | '{' | '<' | '"' | '-'))
}

/// What a `defaults` the helper got no answer to goes on to (#2744).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fallback {
    /// The device's own `defaults`.
    Stock,
    /// An error: the request went out, and a write the helper may still finish could land after
    /// the stock tool's and undo it.
    Fail,
}

/// [`Fallback`] for `args` the helper was sent and didn't answer: a read goes on to stock
/// `defaults`; a write or delete fails.
pub fn after_unanswered(args: &[String]) -> Fallback {
    if args.first().is_some_and(|v| v == "read") { Fallback::Stock } else { Fallback::Fail }
}

// ---- The helper's answer ---------------------------------------------------------------------

/// Any answer: `observe`, `pong` or `error`.
#[derive(Debug, Deserialize)]
struct Answer {
    t: String,
    #[serde(default)]
    v: Option<u32>,
    #[serde(default)]
    ms: f64,
    #[serde(default)]
    enabled_app_accessibility: bool,
    #[serde(default)]
    automation: Option<bool>,
    #[serde(default)]
    voiceover: Option<bool>,
    #[serde(default)]
    screen: Option<LiveScreen>,
    #[serde(default)]
    processes: Vec<RawProcess>,
    #[serde(default)]
    card_hits: Vec<CardHit>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// One process's read.
#[derive(Debug, Deserialize)]
struct RawProcess {
    pid: i32,
    #[serde(default)]
    bundle: Option<String>,
    #[serde(default)]
    role: String,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    tree: Option<RawNode>,
    /// The caps the read hit (#4449): `max_depth`, `max_nodes`, `max_remote_reads`, sorted.
    #[serde(default)]
    truncated: Vec<String>,
}

/// One element as the helper wrote it (field names in the module doc).
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawNode {
    ax: Option<String>,
    pid: Option<i32>,
    class: Option<String>,
    base: Option<String>,
    label: Option<String>,
    value: Option<String>,
    identifier: Option<String>,
    placeholder: Option<String>,
    traits: Option<u64>,
    frame: Option<[f64; 4]>,
    #[serde(rename = "type")]
    kind: Option<i64>,
    /// Booleans, as `NSJSONSerialization` writes a BOOL `NSNumber` (a 0 or 1 is read the same).
    native_focus: Option<Value>,
    interactive: Option<Value>,
    window_context: Option<u64>,
    window_display: Option<i64>,
    vc: Option<String>,
    vc_title: Option<String>,
    url: Option<String>,
    remote: bool,
    /// A read remote element's own frame, in its own process's space (points).
    remote_frame: Option<[f64; 4]>,
    remote_error: Option<String>,
    children: Vec<RawNode>,
    /// What [`place_remote`] moved this remote element's subtree by, in points.
    #[serde(skip)]
    remote_offset: Option<[f64; 2]>,
}

/// `UIAccessibilityTraits` bits the conversion reads. The private ones were seen on iOS 26.5 and
/// 27.2: `IS_EDITING` is set on the text field being edited (the one with the keyboard's focus).
pub mod trait_bit {
    pub const BUTTON: u64 = 1;
    pub const LINK: u64 = 1 << 1;
    pub const IMAGE: u64 = 1 << 2;
    pub const SELECTED: u64 = 1 << 3;
    pub const KEYBOARD_KEY: u64 = 1 << 5;
    pub const STATIC_TEXT: u64 = 1 << 6;
    pub const NOT_ENABLED: u64 = 1 << 8;
    pub const SEARCH_FIELD: u64 = 1 << 10;
    pub const ADJUSTABLE: u64 = 1 << 12;
    pub const TAB_BAR: u64 = 1 << 15;
    pub const HEADER: u64 = 1 << 16;
    pub const TEXT_ENTRY: u64 = 1 << 18;
    pub const IS_EDITING: u64 = 1 << 21;
}

/// The automation types (`XCUIElementType` numbering) the conversion names.
mod kind {
    pub const APPLICATION: i64 = 1;
    pub const WINDOW: i64 = 2;
    pub const SHEET: i64 = 5;
    pub const ALERT: i64 = 7;
    pub const BUTTON: i64 = 9;
    pub const RADIO: i64 = 10;
    pub const CHECKBOX: i64 = 12;
    pub const POPUP_BUTTON: i64 = 14;
    pub const MENU_BUTTON: i64 = 16;
    pub const TOOLBAR_BUTTON: i64 = 17;
    pub const KEYBOARD: i64 = 19;
    pub const KEY: i64 = 20;
    pub const TABLE: i64 = 26;
    pub const TABLE_ROW: i64 = 27;
    pub const OUTLINE: i64 = 29;
    pub const OUTLINE_ROW: i64 = 30;
    pub const COLLECTION: i64 = 32;
    pub const SLIDER: i64 = 33;
    pub const PICKER_WHEEL: i64 = 39;
    pub const SWITCH: i64 = 40;
    pub const TOGGLE: i64 = 41;
    pub const LINK: i64 = 42;
    pub const IMAGE: i64 = 43;
    pub const ICON: i64 = 44;
    pub const SEARCH_FIELD: i64 = 45;
    pub const SCROLL_VIEW: i64 = 46;
    pub const STATIC_TEXT: i64 = 48;
    pub const TEXT_FIELD: i64 = 49;
    pub const SECURE_TEXT_FIELD: i64 = 50;
    pub const TEXT_VIEW: i64 = 52;
    pub const WEB_VIEW: i64 = 58;
    pub const INCREMENT_ARROW: i64 = 59;
    pub const DECREMENT_ARROW: i64 = 60;
    pub const CELL: i64 = 75;
    pub const STEPPER: i64 = 79;
    pub const TAB: i64 = 80;
}

// ---- The observation -------------------------------------------------------------------------

/// The screen an observation is converted for: pixels per point and the screen's size in pixels
/// (either orientation). A window whose frame is the whole screen in pixels (SpringBoard's root
/// scene windows report theirs that way) is already in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screen {
    pub scale: f64,
    pub width_px: u32,
    pub height_px: u32,
}

/// The main display as the helper found it at a read: its size in pixels and in points, and the
/// scale it is drawn at. Under Display Zoom that isn't the device type's: a zoomed iPhone 17 draws
/// 320x693 points at 3x and stretches them over 1206x2622 pixels (iOS 27.2).
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
pub struct LiveScreen {
    px: [f64; 2],
    pt: [f64; 2],
    scale: f64,
}

impl LiveScreen {
    /// The pixels per point across and down the main screen shown `width` by `height` pixels, either
    /// way up. `None` where this isn't that screen.
    pub fn pixels_per_point(self, width: u32, height: u32) -> Option<(f64, f64)> {
        let s = self.on(Screen { scale: self.scale, width_px: width, height_px: height })?;
        Some(if width > height { (s.along, s.across) } else { (s.across, s.along) })
    }

    /// How the points of `screen` become its pixels. `None` for another screen (an iPhone Duo's
    /// inner one, which its panel converts) and for numbers no screen has.
    fn on(self, screen: Screen) -> Option<Stretch> {
        let sorted = |[a, b]: [f64; 2]| if a <= b { (a, b) } else { (b, a) };
        let ((pw, ph), (w, h)) = (sorted(self.px), sorted([screen.width_px.into(), screen.height_px.into()]));
        let points = sorted(self.pt);
        let stretch = Stretch { across: pw / points.0, along: ph / points.1, points, canvas_scale: self.scale };
        let sane = |v: f64| (0.5..=8.0).contains(&v);
        ((pw - w).abs() < 1.0 && (ph - h).abs() < 1.0 && [stretch.across, stretch.along, self.scale].into_iter().all(sane))
            .then_some(stretch)
    }
}

/// How a screen's points become its pixels: the pixels per point across its short side (what
/// `UIScreen.nativeScale` says) and along its long one. Display Zoom makes them differ a little: a
/// zoomed iPhone 17's are 1206/320 = 3.769 and 2622/693 = 3.784, and iOS draws each axis by its own.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Stretch {
    across: f64,
    along: f64,
    /// The screen in points, its short side first.
    points: (f64, f64),
    /// The scale iOS draws at before it stretches the picture over the screen.
    canvas_scale: f64,
}

/// What a window is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    /// An app's own window.
    Application,
    /// SpringBoard's (home screen, status bar, switcher, overlays).
    System,
    /// A window showing an alert (SpringBoard's permission prompts, an app's `UIAlertController`).
    Alert,
    /// The software keyboard (`UIRemoteKeyboardWindow`, in the app that has the keyboard's focus).
    Keyboard,
}

impl WindowKind {
    pub fn as_str(self) -> &'static str {
        match self {
            WindowKind::Application => "application",
            WindowKind::System => "system",
            WindowKind::Alert => "alert",
            WindowKind::Keyboard => "keyboard",
        }
    }
}

/// One window and its tree.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Window {
    /// The process that owns the window (content hung under a remote element may belong to
    /// another; its nodes say so in `native.pid`).
    pub pid: i32,
    pub bundle_id: Option<String>,
    pub kind: WindowKind,
    /// The window's class (`UIWindow`, `SBAlertItemWindow`, `UIRemoteKeyboardWindow`...).
    pub class: Option<String>,
    /// The window's box in screen pixels; `None` when the helper gave it no frame.
    pub bounds: Option<Bounds>,
    /// Whether this window holds the focus ([`Observation::focus`]).
    pub focused: bool,
    /// The window's tree, numbered from `0` ([`finish`]), rows scrolled out of a list marked
    /// `visible: false` ([`mark_clipped`]); every node has `native.key`.
    pub root: A11yNode,
}

/// A process the helper couldn't read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProcessError {
    pub pid: i32,
    pub bundle_id: Option<String>,
    pub error: String,
}

/// Where the focus is: the window (an index into [`Observation::windows`]) and, when an element has
/// input focus (a text field being edited), that element's `native.key`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Focus {
    pub window: usize,
    pub key: Option<String>,
}

/// Everything on screen, per window: SpringBoard's windows first, then each app's, each in the
/// order its process listed them.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Observation {
    pub windows: Vec<Window>,
    pub focus: Option<Focus>,
    /// Processes whose read failed (the others are still in `windows`).
    pub errors: Vec<ProcessError>,
    /// Whether this read turned ApplicationAccessibility on (the device's first).
    pub enabled_app_accessibility: bool,
    /// Whether the device's automation mode was on at the read (`ios_automation`); `None` from a
    /// helper that doesn't say.
    pub automation: Option<bool>,
    /// Whether VoiceOver was switched on at the read; `None` from a helper that can't say.
    #[serde(skip)]
    pub voiceover: Option<bool>,
    /// How long the helper took, in milliseconds.
    pub helper_ms: f64,
    /// The interface's turn over the read, from who made it (`turn_over_read`); `None` when it
    /// wasn't asked for or couldn't be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<Turn>,
    /// What shows at points of the cards of an app with several windows on an iPad (`ios_windows`).
    #[serde(skip)]
    pub card_hits: Vec<CardHit>,
    /// The main screen's pixels per point at the read, which the boxes were converted by (Display
    /// Zoom changes it); `None` from a helper that doesn't say: the device type's was used.
    #[serde(skip)]
    pub scale: Option<f64>,
}

/// The window context drawn at one point of the screen, and the cards of SpringBoard's switcher
/// (by identifier) the point is in.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CardHit {
    pub cards: Vec<String>,
    pub context: u64,
}

/// The interface's clockwise quarter turns from portrait while the windows were read (#4455).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Turn {
    /// The same before and after: the boxes are in that interface's space.
    Steady(u8),
    /// It turned meanwhile, to this: the boxes may be in either's.
    Turning(u8),
}

impl Turn {
    /// The turn after the read.
    pub fn now(self) -> u8 {
        match self {
            Turn::Steady(turn) | Turn::Turning(turn) => turn,
        }
    }
}

/// The turn of a read made between two looks at the interface's (`None`: that look failed, and so
/// nothing is known of the read's).
pub fn turn_over_read(before: Option<u8>, after: Option<u8>) -> Option<Turn> {
    let (before, after) = (before?, after?);
    Some(if before == after { Turn::Steady(after) } else { Turn::Turning(after) })
}

impl Observation {
    /// The pids of the processes whose read failed.
    pub fn failed_pids(&self) -> Vec<i32> {
        self.errors.iter().map(|e| e.pid).collect()
    }
}

/// What the helper answered to `ping`, or an `observe`'s result.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Pong,
    Observation(Observation),
}

/// Parses one answer from the helper for `screen`. An `error` answer, or JSON that isn't the
/// helper's, is an error.
pub fn parse(body: &[u8], screen: Screen) -> Result<Reply, String> {
    let answer: Answer = serde_json::from_slice(body).map_err(|e| format!("the helper's answer isn't its JSON: {e}"))?;
    match answer.t.as_str() {
        "pong" => Ok(Reply::Pong),
        "observe" => {
            if let Some(v) = answer.v.filter(|&v| v != 1) {
                return Err(format!("the helper speaks version {v}; this simee reads version 1"));
            }
            Ok(Reply::Observation(observation(answer, screen)))
        }
        "error" => Err(format!(
            "the helper refused the request ({}): {}",
            answer.code.as_deref().unwrap_or("error"),
            answer.message.as_deref().unwrap_or("no message")
        )),
        other => Err(format!("the helper answered `{other}`, which this simee doesn't know")),
    }
}

fn observation(answer: Answer, screen: Screen) -> Observation {
    let live = answer.screen.and_then(|s| s.on(screen));
    let mut windows = Vec::new();
    let mut errors = Vec::new();
    let apps: HashMap<i32, String> = answer.processes.iter().filter_map(|p| Some((p.pid, p.bundle.as_deref().and_then(clean)?))).collect();
    for mut p in answer.processes {
        if let Some(tree) = p.tree.as_mut() {
            place_remote(tree, [0.0, 0.0]);
        }
        let bundle_id = p.bundle.as_deref().and_then(clean);
        let Some(tree) = p.tree else {
            errors.push(ProcessError { pid: p.pid, bundle_id, error: p.error.unwrap_or_else(|| "no tree".into()) });
            continue;
        };
        let springboard = p.role == "springboard" || bundle_id.as_deref().is_some_and(springboard_hosted);
        let prefix = bundle_id.clone().unwrap_or_else(|| format!("pid{}", p.pid));
        let cut = truncation(&p.truncated);
        let mut per_class: HashMap<String, usize> = HashMap::new();
        for w in tree.children {
            let class = w.class.as_deref().and_then(clean);
            let n = per_class.entry(class.clone().unwrap_or_default()).or_insert(0);
            let key = format!("{}/{}[{n}]", escape(&prefix), escape(class.as_deref().unwrap_or("window")));
            *n += 1;
            let mut win = window(w, p.pid, bundle_id.clone(), springboard, key, (screen, live));
            if !cut.is_empty() {
                win.root.native.insert("truncation".into(), json!(cut));
            }
            windows.push(win);
        }
    }
    let focus_engine = windows.iter().any(|w| w.bundle_id.as_deref() == Some(PINEBOARD));
    for w in &mut windows {
        name_remote_apps(w, &apps);
        if focus_engine {
            engine_focus(w);
        }
    }
    let focus = focus(&mut windows);
    Observation {
        windows,
        focus,
        errors,
        enabled_app_accessibility: answer.enabled_app_accessibility,
        automation: answer.automation,
        voiceover: answer.voiceover,
        helper_ms: answer.ms,
        turn: None,
        card_hits: answer.card_hits,
        scale: live.map(|s| s.across),
    }
}

/// The reasons a process's read stopped short (#4449), each once and sorted, as AutoMobile sends
/// its set of reasons: its windows' roots carry them as `native.truncation`, as Android's reader's
/// frames do.
fn truncation(reasons: &[String]) -> Vec<String> {
    let mut out: Vec<String> = reasons.iter().filter_map(|r| clean(r)).collect();
    out.sort();
    out.dedup();
    out
}

/// The class of a web view's page in WebContent, the root of its accessibility tree.
const WEB_PAGE_CLASS: &str = "WKAccessibilityWebPageObject";

/// Moves `raw`'s frame by `offset` (points), then each read remote element's subtree from its
/// process's space into the host's (#2838): by where the element is here (its frame, already
/// moved) less where its own process puts it (`remote_frame`). A remote view in a remote view
/// moves by both. One the helper gave no frame for, here or there, stays where it is.
///
/// Web content is the exception (#3049): WebContent gives its own root from (0, 0) but its page's
/// elements already in the host process's window space, so it moves only as its host does. In
/// Safari the web view is at the window's origin and the two agree; in a sheet that shows lower
/// (ASWebAuthenticationSession's, 62 points down) moving by the host would put every element that
/// much too low.
fn place_remote(raw: &mut RawNode, offset: [f64; 2]) {
    if let Some(f) = raw.frame.as_mut() {
        f[0] += offset[0];
        f[1] += offset[1];
    }
    let web = raw.children.iter().any(|c| c.class.as_deref() == Some(WEB_PAGE_CLASS));
    let inner = match (raw.frame, raw.remote_frame) {
        (Some(_), Some(_)) if web => {
            raw.remote_offset = Some(offset);
            offset
        }
        (Some(host), Some(own)) if own.iter().all(|v| v.is_finite()) => {
            let o = [host[0] - own[0], host[1] - own[1]];
            raw.remote_offset = Some(o);
            o
        }
        _ => offset,
    };
    // The page's own root is in WebContent's (0, 0) space like any remote root, so it alone moves
    // by host less own; its elements, already in window space, keep `inner`.
    let page_root = match (raw.frame, raw.remote_frame) {
        (Some(host), Some(own)) if web && own.iter().all(|v| v.is_finite()) => {
            Some([host[0] - own[0] - inner[0], host[1] - own[1] - inner[1]])
        }
        _ => None,
    };
    for c in &mut raw.children {
        place_remote(c, inner);
        let is_page = c.class.as_deref() == Some(WEB_PAGE_CLASS);
        if let (true, Some(d), Some(f)) = (is_page, page_root, c.frame.as_mut()) {
            f[0] += d[0];
            f[1] += d[1];
        }
    }
}

/// A screen whose framebuffer is stored a quarter turn from upright (an iPhone Duo's inner screen,
/// #2998): its pixels as stored, its pixels per point, and the clockwise quarter turns that show it
/// upright (the turn its screenshot takes).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Panel {
    pub raw: (u32, u32),
    pub scale: f64,
    pub turn: u8,
}

impl Panel {
    /// The screen an observation of it is given for: the panel as stored, which an observe frame
    /// turns by `turn` (`ios_wire::display_size`).
    pub fn screen(self) -> Screen {
        Screen { scale: self.scale, width_px: self.raw.0, height_px: self.raw.1 }
    }
}

/// Puts the windows of `o` read on `panel` into its upright screen's pixels (#2998). On an unfolded
/// iPhone Duo an app's windows are laid out upright (951 x 669 points on the inner screen), but
/// SpringBoard's inner-screen windows keep the stored panel's space (669 x 951 points), and those
/// that give their frame in pixels give the panel's (2007 x 2853), which [`parse`], told the device
/// type's main screen (the outer one), scaled again. So a window that is the panel times its scale
/// is taken back to pixels, then a window that is the panel as stored, while the panel shows a
/// quarter turn from that, is turned upright with everything in it. Every other window (upright
/// ones, the outer screen's) stays as read.
pub fn upright_on(o: &mut Observation, panel: Panel) {
    let (w, h) = (i64::from(panel.raw.0), i64::from(panel.raw.1));
    let size = |b: Option<Bounds>| b.map(|b| (i64::from(b.width), i64::from(b.height)));
    let near = |(a, b): (i64, i64), (c, d): (i64, i64)| (a - c).abs() <= 1 && (b - d).abs() <= 1;
    let scaled = |v: i64| (v as f64 * panel.scale).round() as i64;
    for win in &mut o.windows {
        if panel.scale > 1.0 && size(win.bounds).is_some_and(|s| near(s, (scaled(w), scaled(h))) || near(s, (scaled(h), scaled(w)))) {
            let unscale = |b: Bounds| {
                let px = |v: i32| (f64::from(v) / panel.scale).round() as i32;
                Bounds::from_corners(px(b.x), px(b.y), px(b.x + b.width), px(b.y + b.height))
            };
            win.bounds = win.bounds.map(unscale);
            each_node(&mut win.root, &mut |n| n.bounds = n.bounds.map(unscale));
        }
        if panel.turn % 2 == 1 && w != h && size(win.bounds).is_some_and(|s| near(s, (w, h))) {
            let turn = |b: Bounds| turn_bounds(b, (panel.raw.0, panel.raw.1), panel.turn);
            win.bounds = win.bounds.map(turn);
            each_node(&mut win.root, &mut |n| n.bounds = n.bounds.map(turn));
        }
    }
}

/// Takes a Notification Center or Control Center open on the screen not in use out of `o`: an
/// unfolded iPhone Duo keeps the one left open on its outer screen, which would cover the app on the
/// inner one and have the focus (iOS 27.2, #3055). SpringBoard keeps a window of most classes on each
/// screen: the twins of those that fill the screen in use, `shown`, say how large the dark one is.
fn drop_dark_covers(o: &mut Observation, shown: (i32, i32)) {
    // The size of SpringBoard's windows that start at the screen's corner.
    let size = |w: &Window| {
        let b = w.bounds.filter(|b| w.kind == WindowKind::System && (b.x, b.y) == (0, 0))?;
        Some((b.width, b.height))
    };
    let lit: Vec<Option<String>> = o.windows.iter().filter(|w| size(w) == Some(shown)).map(|w| w.class.clone()).collect();
    let twins = o.windows.iter().filter(|w| w.class.is_some() && lit.contains(&w.class));
    let dark: Vec<(i32, i32)> = twins.filter_map(size).filter(|&s| s != shown).collect();
    let read = o.windows.len();
    o.windows.retain(|w| !(covers_apps(w) && size(w).is_some_and(|s| dark.contains(&s))));
    if o.windows.len() != read {
        for w in &mut o.windows {
            w.focused = false;
        }
        o.focus = focus(&mut o.windows);
    }
}

/// `b`, on a `w` x `h` panel, where it shows once the panel turns `turn` quarter turns clockwise.
pub(crate) fn turn_bounds(b: Bounds, (w, h): (u32, u32), turn: u8) -> Bounds {
    let (w, h) = (i32::try_from(w).unwrap_or(i32::MAX), i32::try_from(h).unwrap_or(i32::MAX));
    let (x0, y0, x1, y1) = (b.x, b.y, b.x + b.width, b.y + b.height);
    match turn % 4 {
        1 => Bounds::from_corners(h - y1, x0, h - y0, x1),
        2 => Bounds::from_corners(w - x1, h - y1, w - x0, h - y0),
        3 => Bounds::from_corners(y0, w - x1, y1, w - x0),
        _ => b,
    }
}

/// Names the process that draws each remote element's subtree in `w` (#3049): a host
/// (`native.remote_offset`) whose `native.pid` is another app read in the same answer gets that
/// app's bundle id as `native.remote_app` (SafariViewService under an app's
/// SFSafariViewController). A process with no window of its own there, such as WebContent, keeps
/// only its pid.
fn name_remote_apps(w: &mut Window, apps: &HashMap<i32, String>) {
    let own = w.pid;
    each_node(&mut w.root, &mut |n| {
        if !n.native.contains_key("remote_offset") {
            return;
        }
        let pid = n.native.get("pid").and_then(Value::as_i64).and_then(|p| i32::try_from(p).ok()).filter(|&p| p != own);
        if let Some(bundle) = pid.and_then(|p| apps.get(&p)) {
            n.native.insert("remote_app".into(), json!(bundle));
        }
    });
}

pub(crate) fn each_node(n: &mut A11yNode, f: &mut dyn FnMut(&mut A11yNode)) {
    f(n);
    for c in &mut n.children {
        each_node(c, f);
    }
}

/// Whether a process the helper (or `launchctl list`) lists as an app is SpringBoard's own UI,
/// which RunningBoard reports as a visible app and makes focal on the home screen:
/// - the home screen's widget renderer (`com.apple.chrono.WidgetRenderer-Default`, iOS 26.5 and
///   27.2, #2218), which draws the widgets SpringBoard hosts;
/// - the iPad Dock's folder service (`com.apple.DocumentManager.DockFolderViewService`, iOS 27.2,
///   #3993), whose window covers the screen on the Home Screen and stays listed beside the apps.
///
/// Its windows are SpringBoard's ([`WindowKind::System`]), so it is never the front app nor takes
/// the focus. The one rule for `observe`, `foreground` and `a11y_tree` (`sim-core` re-exports it).
pub fn springboard_hosted(bundle_id: &str) -> bool {
    bundle_id.starts_with("com.apple.chrono.WidgetRenderer") || bundle_id == "com.apple.DocumentManager.DockFolderViewService"
}

fn window(raw: RawNode, pid: i32, bundle_id: Option<String>, springboard: bool, key: String, on: (Screen, Option<Stretch>)) -> Window {
    let kind = if is_alert(&raw) {
        WindowKind::Alert
    } else if is_keyboard(&raw) {
        WindowKind::Keyboard
    } else if springboard {
        WindowKind::System
    } else {
        WindowKind::Application
    };
    let scale = window_scale(&raw, on);
    let class = raw.class.as_deref().and_then(clean);
    let mut root = node(&raw, pid, scale, key, false);
    ios_dupes::apply(&mut root);
    finish(&mut root, false);
    mark_clipped(&mut root);
    Window { pid, bundle_id, kind, class, bounds: root.bounds, focused: false, root }
}

/// Pixels per point in a window, across and down: 1 when its frame is the whole screen in pixels.
/// A window as large as the screen, either way up, is stretched as the screen is; one drawn in
/// pixels under Display Zoom (the picture iOS stretches over the screen) by what is left to stretch.
fn window_scale(raw: &RawNode, (screen, live): (Screen, Option<Stretch>)) -> (f64, f64) {
    let plain = live.map_or(screen.scale, |s| s.across);
    let Some([_, _, w, h]) = raw.frame else { return (plain, plain) };
    let (sw, sh) = (f64::from(screen.width_px), f64::from(screen.height_px));
    let is = |a: f64, b: f64| ((w - a).abs() < 1.0 && (h - b).abs() < 1.0) || ((w - b).abs() < 1.0 && (h - a).abs() < 1.0);
    if plain > 1.0 && is(sw, sh) {
        return (1.0, 1.0);
    }
    let Some(s) = live else { return (plain, plain) };
    let axes = |by: f64| if w > h { (s.along / by, s.across / by) } else { (s.across / by, s.along / by) };
    let (pw, ph) = s.points;
    if is(pw, ph) {
        axes(1.0)
    } else if s.canvas_scale > 1.0 && is(pw * s.canvas_scale, ph * s.canvas_scale) {
        axes(s.canvas_scale)
    } else {
        (plain, plain)
    }
}

fn any(n: &RawNode, pred: &dyn Fn(&RawNode) -> bool) -> bool {
    pred(n) || n.children.iter().any(|c| any(c, pred))
}

/// The views of an alert controller: a node of one of these classes is an alert whatever its
/// element type says (the recorded location prompt's view is a plain group, type 3).
const ALERT_VIEW_CLASSES: [&str; 2] = ["_UIAlertControllerView", "_UIAlertControllerPhoneTVMacView"];

/// Whether a node is an alert: an alert element (type 7) or an alert controller's view. The one rule
/// for "this is an alert", for the window kind ([`WindowKind::Alert`]) and the frame's `screen_identity`
/// (`ios_identity`, which names it from the node's `native.automation_type` and `native.class`).
pub(crate) fn is_alert_view(automation_type: Option<i64>, class: Option<&str>) -> bool {
    automation_type == Some(kind::ALERT) || class.is_some_and(|c| ALERT_VIEW_CLASSES.contains(&c))
}

/// `is_alert_view`, or an action sheet, for an observed node by its `native` fields.
pub fn is_alert_node(native: &BTreeMap<String, Value>) -> bool {
    let kind = native.get("automation_type").and_then(Value::as_i64);
    is_sheet_type(kind) || is_alert_view(kind, native.get("class").and_then(Value::as_str))
}

/// Whether a node is an action sheet element (type 5).
pub(crate) fn is_sheet_type(automation_type: Option<i64>) -> bool {
    automation_type == Some(kind::SHEET)
}

/// A window showing an alert: SpringBoard's alert window, or an alert controller's view or a sheet element anywhere in it.
fn is_alert(w: &RawNode) -> bool {
    w.class.as_deref() == Some("SBAlertItemWindow") || any(w, &|n| is_alert_view(n.kind, n.class.as_deref()) || is_sheet_type(n.kind))
}

fn is_keyboard(w: &RawNode) -> bool {
    w.class.as_deref() == Some("UIRemoteKeyboardWindow") || any(w, &|n| n.kind == Some(kind::KEYBOARD))
}

/// SpringBoard's bundle id: the foreground app when no app is in front (`sim-core`'s `foreground` re-exports it).
pub const SPRINGBOARD: &str = "com.apple.springboard";

/// Marks the element tvOS's focus engine has focused (#2522): there, native focus is input focus (the
/// one element the remote's Select presses), unlike iOS, whose web content gives it to anything
/// ([`node`]). PineBoard's own view of an app's scene has it too while the app does; that is the
/// app's element's, so a scene view isn't marked.
fn engine_focus(w: &mut Window) {
    each_node(&mut w.root, &mut |n| {
        let has = |name: &str| n.native.get(name).and_then(Value::as_bool) == Some(true);
        let scene = n.native.get("class").and_then(Value::as_str) == Some("PBApplicationSceneView");
        if has("native_focus") && !scene {
            n.focused = Some(true);
            n.focusable = Some(true);
        }
    });
}

/// tvOS's shell, whose presence in an answer says the device has a focus engine (#2522).
const PINEBOARD: &str = "com.apple.PineBoard";

/// Each Apple platform's shell, the process that owns the screen around the apps: its process name
/// and its bundle id. SpringBoard on iOS and iPadOS, PineBoard on tvOS, Carousel on watchOS and
/// SurfBoard on visionOS (#2522).
pub const SHELLS: [(&str, &str); 4] =
    [("SpringBoard", SPRINGBOARD), ("PineBoard", PINEBOARD), ("Carousel", "com.apple.Carousel"), ("SurfBoard", "com.apple.SurfBoard")];

/// The bundle id of the shell whose process is named `process`.
pub fn shell_of_process(process: &str) -> Option<&'static str> {
    SHELLS.iter().find(|(name, _)| *name == process).map(|&(_, bundle)| bundle)
}

/// Whether `bundle_id` is a platform's shell ([`SHELLS`]).
pub fn is_shell(bundle_id: &str) -> bool {
    SHELLS.iter().any(|&(_, bundle)| bundle == bundle_id)
}

/// How far back an app on screen is by what it is: 0 any other app, 1 one that shows the home screen
/// (tvOS's grid of apps, the watch face, visionOS's Home View), 2 visionOS's controls around the
/// apps (its Control Center and the bars under windows). A home app stays on screen under an app in
/// front of it (watchOS and visionOS 27.2), and the controls always are, so each is in front only
/// when nothing before it is on screen.
pub fn app_depth(bundle_id: &str) -> u8 {
    match bundle_id {
        "com.apple.HeadBoard" | "com.apple.clockface" | "com.apple.RealityLauncher" => 1,
        "com.apple.RealityHUD" | "com.apple.RealityChrome" | "com.apple.RealityKeyboard" | "com.apple.RealityNotifications" => 2,
        _ => 0,
    }
}

/// Whether SpringBoard shows `w` over the apps, taking every touch: Control Center, whose window is
/// there only while it is open (iOS 27.2, #4856), or the cover sheet (`cover_sheet`).
pub fn covers_apps(w: &Window) -> bool {
    control_center(w) || cover_sheet(w)
}

/// Whether Control Center is open.
pub fn control_center_open(o: &Observation) -> bool {
    o.windows.iter().any(control_center)
}

/// Whether Notification Center is open: a cover sheet that isn't the lock screen, which has the lock.
pub fn notification_center_open(o: &Observation) -> bool {
    fn lock(n: &A11yNode) -> bool {
        n.identifier.as_deref() == Some(LOCK_INDICATOR) || n.children.iter().any(lock)
    }
    o.windows.iter().any(cover_sheet) && !o.windows.iter().any(|w| lock(&w.root))
}

/// The lock screen's lock, which may sit in a window beside the cover sheet's.
pub const LOCK_INDICATOR: &str = "proud-lock";

/// Control Center, which is over the keyboard too.
pub(crate) fn control_center(w: &Window) -> bool {
    w.kind == WindowKind::System && w.class.as_deref() == Some("SBControlCenterWindow")
}

/// The window of notification banners, while it shows one. It is there without one too, and draws nothing then.
pub(crate) fn banner(w: &Window) -> bool {
    fn labeled(n: &A11yNode) -> bool {
        n.label.as_deref().is_some_and(|l| !l.trim().is_empty()) || n.children.iter().any(labeled)
    }
    w.kind == WindowKind::System && w.class.as_deref() == Some("SBBannerWindow") && labeled(&w.root)
}

/// SpringBoard's window for Notification Center and the lock screen.
pub const COVER_SHEET_WINDOW: &str = "SBCoverSheetWindow";
/// What an open cover sheet holds: the tray's clock (what an empty tray shows), its list, or one of
/// the list's cells (iOS 26.5 gives the list no name, and drops the clock once it is scrolled).
pub const COVER_SHEET_MARKERS: [&str; 3] = ["combined-list-view", "lockscreen-date-view", "ListCell"];

/// The open cover sheet: Notification Center or the lock screen. iOS 27.2 takes the app under it off
/// the screen; iOS 26.5 still lists that app (#5850). The keyboard is above it: a notification is
/// replied to there.
pub(crate) fn cover_sheet(w: &Window) -> bool {
    fn marked(n: &A11yNode) -> bool {
        n.identifier.as_deref().is_some_and(|i| COVER_SHEET_MARKERS.contains(&i)) || n.children.iter().any(marked)
    }
    w.kind == WindowKind::System && w.class.as_deref() == Some(COVER_SHEET_WINDOW) && marked(&w.root)
}

/// The focus: Control Center or the cover sheet over the apps, with no alert up and nothing edited in
/// it; an element being edited (and its window); else an alert window (it takes the touches); else the first window of the first app on screen; else SpringBoard's first window
/// (the home screen or the lock screen, SpringBoard in front); else none.
pub(crate) fn focus(windows: &mut [Window]) -> Option<Focus> {
    let edited = windows.iter().enumerate().find_map(|(i, w)| focused_key(&w.root).map(|k| (i, Some(k))));
    let springboard = |w: &Window| w.kind == WindowKind::System && w.bundle_id.as_deref().is_some_and(is_shell);
    let app = |depth: u8| {
        windows
            .iter()
            .position(|w| w.kind == WindowKind::Application && w.bundle_id.as_deref().map_or(0, app_depth) == depth)
            .map(|i| (i, None))
    };
    let covering = if windows.iter().any(|w| w.kind == WindowKind::Alert) {
        None
    } else {
        windows.iter().position(control_center).or_else(|| windows.iter().position(cover_sheet))
    };
    let found = covering
        // A reply to a notification is edited in the cover sheet itself.
        .filter(|i| edited.as_ref().is_none_or(|(e, _)| e != i))
        .map(|i| (i, None))
        .or(edited)
        .or_else(|| windows.iter().position(|w| w.kind == WindowKind::Alert).map(|i| (i, None)))
        .or_else(|| (0..=2).find_map(app))
        .or_else(|| windows.iter().position(springboard).map(|i| (i, None)));
    let (window, key) = found?;
    windows[window].focused = true;
    Some(Focus { window, key })
}

/// The apps on screen front to back, remembered across reads of one device (#2118). The helper
/// lists the apps on screen in RunningBoard's order, which says nothing about which is in front;
/// while two are on screen (an app switch under way, or two apps side by side), the one that came
/// on screen last is taken to be in front. An app that leaves the screen is forgotten, so it is the
/// newest again when it comes back. An app whose read failed (in [`Observation::errors`]) hasn't
/// left: it keeps its rank, so it isn't the newest at its next good read. A one-shot read has no
/// history: the helper's order stands. On an iPad SpringBoard names the focused app (`ios_windows`):
/// that one is in front whatever came last, and is remembered so, and an app live beside it (Split
/// View) comes before those behind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppOrder {
    /// The pids of the apps on screen at the last read, frontmost first.
    front: Vec<i32>,
    /// The app a caller has just launched ([`AppOrder::launched`]), until a read shows it.
    launched: Option<i32>,
}

impl AppOrder {
    /// `pid` was just launched, so it is the one in front of the next read that shows it, whatever
    /// the reads before saw (#4849): the app it replaces stays on screen for about a second, and
    /// when no read came since that one was opened, both are new here.
    pub fn launched(&mut self, pid: i32) {
        self.launched = Some(pid);
    }

    /// [`AppOrder::apply`] for a read whose interface is turned `rotation`, or, on an iPhone Duo's
    /// inner screen, shown on `panel`. The panel's windows are turned upright first
    /// ([`upright_on`]): SpringBoard gives the app's card in the panel's stored space, which no
    /// window of the app, laid out upright, fits (#5917).
    pub fn apply_on(&mut self, o: &mut Observation, rotation: u8, panel: Option<Panel>) {
        match panel {
            Some(panel) => {
                upright_on(o, panel);
                let (w, h) = if panel.turn % 2 == 1 { (panel.raw.1, panel.raw.0) } else { panel.raw };
                let shown = i32::try_from(w).ok().zip(i32::try_from(h).ok());
                if let Some(shown) = shown {
                    drop_dark_covers(o, shown);
                }
                self.apply_in(o, 0, shown);
            }
            None => self.apply(o, rotation),
        }
    }

    /// Puts `o`'s apps front to back: each app process's windows (its keyboard and alerts too) move
    /// as one, in the slots app windows held, the apps new on screen first (in the helper's order),
    /// then the others as they were. SpringBoard's windows keep their places. The focus is found
    /// again when the order moved, so "the first app's window" is the frontmost app's. An iPad's app
    /// windows are first put where they are on screen (`ios_windows::arrange`, for an interface turned
    /// `rotation` clockwise quarter turns from portrait), so `o` is as the helper gave it.
    pub fn apply(&mut self, o: &mut Observation, rotation: u8) {
        self.apply_in(o, rotation, None);
    }

    /// [`AppOrder::apply`] with the size of the screen in use, where the device has two.
    fn apply_in(&mut self, o: &mut Observation, rotation: u8, screen: Option<(i32, i32)>) {
        let read = o.windows.len();
        let ranks = ios_windows::arrange(o, rotation, screen);
        let mut apps: Vec<i32> = Vec::new();
        for w in &o.windows {
            if w.kind == WindowKind::Application && !apps.contains(&w.pid) {
                apps.push(w.pid);
            }
        }
        let failed = |pid: &i32| o.errors.iter().any(|e| e.pid == *pid);
        let mut front: Vec<i32> = apps.iter().copied().filter(|p| !self.front.contains(p)).collect();
        front.extend(self.front.iter().copied().filter(|p| apps.contains(p) || failed(p)));
        if let Some(i) = self.launched.and_then(|pid| front.iter().position(|&p| p == pid)) {
            front[..=i].rotate_right(1);
            self.launched = None;
        }
        if let Some(i) = ranks.focused().and_then(|pid| front.iter().position(|&p| p == pid)) {
            front[..=i].rotate_right(1);
        }
        self.front = front;
        let mut shown = self.front.clone();
        let depths: BTreeMap<i32, u8> = o.windows.iter().map(|w| (w.pid, w.bundle_id.as_deref().map_or(0, app_depth))).collect();
        shown.sort_by_key(|&pid| (ranks.of(pid), depths.get(&pid).copied()));
        let rank = |pid: i32| shown.iter().position(|&p| p == pid);
        let slots: Vec<usize> = (0..o.windows.len()).filter(|&i| rank(o.windows[i].pid).is_some()).collect();
        let mut moved: Vec<(usize, usize)> = slots.iter().map(|&i| (rank(o.windows[i].pid).unwrap_or(usize::MAX), i)).collect();
        // Stable: a process's own windows keep their order.
        moved.sort_by_key(|&(r, _)| r);
        if moved.iter().map(|&(_, i)| i).eq(slots.iter().copied()) && ranks.focused().is_none() && o.windows.len() == read {
            return;
        }
        let mut old: Vec<Option<Window>> = std::mem::take(&mut o.windows).into_iter().map(Some).collect();
        let mut taken: Vec<Window> = moved.iter().filter_map(|&(_, i)| old[i].take()).collect();
        taken.reverse();
        for &slot in &slots {
            old[slot] = taken.pop();
        }
        o.windows = old.into_iter().flatten().collect();
        for w in &mut o.windows {
            w.focused = false;
        }
        o.focus = focus(&mut o.windows);
    }
}

fn focused_key(n: &A11yNode) -> Option<String> {
    if n.focused == Some(true) {
        return n.native.get("key").and_then(Value::as_str).map(str::to_string);
    }
    n.children.iter().find_map(focused_key)
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        _ => false,
    }
}

fn clean(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_string())
}

/// A key segment's text with the separators escaped: `/`, `[`, `#` and `%`.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '%' => out.push_str("%25"),
            '/' => out.push_str("%2F"),
            '[' => out.push_str("%5B"),
            '#' => out.push_str("%23"),
            c => out.push(c),
        }
    }
    out
}

/// The role an element's automation type stands for; its traits when the type is a plain view.
pub fn role_for(kind: Option<i64>, traits: u64) -> Role {
    use trait_bit as t;
    let by_kind = match kind.unwrap_or(0) {
        kind::APPLICATION => Some(Role::Application),
        kind::WINDOW => Some(Role::Group),
        kind::BUTTON | kind::POPUP_BUTTON | kind::MENU_BUTTON | kind::TOOLBAR_BUTTON | kind::KEY | kind::ICON => Some(Role::Button),
        kind::INCREMENT_ARROW | kind::DECREMENT_ARROW => Some(Role::Button),
        kind::RADIO => Some(Role::Radio),
        kind::CHECKBOX => Some(Role::Checkbox),
        kind::SWITCH | kind::TOGGLE => Some(Role::Switch),
        kind::LINK => Some(Role::Link),
        kind::IMAGE => Some(Role::Image),
        kind::SEARCH_FIELD | kind::TEXT_FIELD | kind::SECURE_TEXT_FIELD | kind::TEXT_VIEW => Some(Role::TextField),
        kind::SCROLL_VIEW => Some(Role::ScrollView),
        kind::STATIC_TEXT => Some(Role::Text),
        kind::TABLE | kind::OUTLINE | kind::COLLECTION => Some(Role::List),
        kind::TABLE_ROW | kind::OUTLINE_ROW | kind::CELL => Some(Role::ListItem),
        kind::SLIDER | kind::PICKER_WHEEL | kind::STEPPER => Some(Role::Slider),
        kind::WEB_VIEW => Some(Role::Web),
        kind::TAB => Some(Role::Tab),
        _ => None,
    };
    let role = by_kind.unwrap_or(if traits & (t::SEARCH_FIELD | t::TEXT_ENTRY) != 0 {
        Role::TextField
    } else if traits & t::ADJUSTABLE != 0 {
        Role::Slider
    } else if traits & t::LINK != 0 {
        Role::Link
    } else if traits & (t::BUTTON | t::KEYBOARD_KEY) != 0 {
        Role::Button
    } else if traits & t::IMAGE != 0 {
        Role::Image
    } else if traits & t::STATIC_TEXT != 0 {
        Role::Text
    } else {
        Role::Group
    });
    if traits & t::HEADER != 0 && matches!(role, Role::Text | Role::Group) { Role::Heading } else { role }
}

/// The private `UIAccessibilityTraits` bit a secure field carries: seen on iOS 27.2 on a web page's
/// `<input type=password>`, whose automation type is 0 (a text input beside it lacks the bit).
pub const SECURE_TRAIT: u64 = 1 << 24;

/// Whether a node is a secure (password) field: automation type 50 (`secureTextField`), the secure
/// trait a web password input carries, or a class named `SecureTextField` (#4503). The one
/// definition: the observe read and `set_text`'s field check ask it alike.
pub fn is_secure(automation_type: Option<i64>, traits: u64, class: Option<&str>) -> bool {
    automation_type == Some(kind::SECURE_TEXT_FIELD) || traits & SECURE_TRAIT != 0 || class.is_some_and(|c| c.contains("SecureTextField"))
}

/// A node's value. A text input the helper read as empty carries `""` (an unreadable one stays
/// null), and so does one whose value is its placeholder: iOS 27.2 reads an empty field's
/// placeholder out as its value. Text is kept as read, whitespace included. A secure field's value
/// is one `•` per grapheme and null when empty; empty is decided before masking, so a secure
/// field showing its placeholder is empty too.
///
/// Typed text that equals the placeholder reads empty as well: the helper's `value`, `placeholder` and
/// `traits` are the same for it as for an empty field, so nothing tells them apart (no capture has a field
/// typed with its own placeholder; a simulator may show a signal). A limit of the data, documented in
/// docs/automobile-observe.md.
fn field_value(raw: &RawNode, role: Role, secure: bool) -> Option<String> {
    let text = raw.value.as_deref();
    let input = secure || role == Role::TextField || matches!(raw.kind, Some(kind::TEXT_FIELD | kind::SEARCH_FIELD | kind::TEXT_VIEW));
    if !input {
        return text.and_then(clean);
    }
    if secure {
        return mask_secure(text, raw.placeholder.as_deref());
    }
    text.map(|v| if raw.placeholder.as_deref() == Some(v) { "" } else { v }).map(str::to_owned)
}

/// The marker a secure field carries in `native.flags`, the same Android's readers use: what a
/// selector, `set_text`'s field check and the duplicate rule ask for.
pub fn password_flags() -> Value {
    json!(["password"])
}

/// `native.automation_type` of a secure field (`secureTextField`), for a reader that has no traits
/// or class for [`is_secure`] to ask.
pub const SECURE_AUTOMATION_TYPE: i64 = kind::SECURE_TEXT_FIELD;

/// A secure field's value as every iOS reader says it: one `•` per grapheme, null when the field is
/// empty. Empty is decided before masking: a value equal to the placeholder is the placeholder
/// showing, so that field is empty too.
pub fn mask_secure(value: Option<&str>, placeholder: Option<&str>) -> Option<String> {
    value.filter(|v| !v.is_empty() && placeholder != Some(*v)).map(|v| "\u{2022}".repeat(v.graphemes(true).count()))
}

fn bounds(f: [f64; 4], (across, down): (f64, f64)) -> Option<Bounds> {
    if !f.iter().all(|v| v.is_finite()) {
        return None;
    }
    // `round` is half away from zero, on each edge.
    let px = |v: f64, scale: f64| (v * scale).round() as i32;
    let [x, y, w, h] = f;
    Some(Bounds::from_corners(px(x, across), px(y, down), px(x + w, across), px(y + h, down)))
}

fn checked(role: Role, value: Option<&str>) -> Option<bool> {
    if !matches!(role, Role::Switch | Role::Checkbox | Role::Radio) {
        return None;
    }
    match value? {
        "1" | "true" | "on" => Some(true),
        "0" | "false" | "off" => Some(false),
        _ => None,
    }
}

fn actions(role: Role, traits: u64) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if role.is_control() || matches!(role, Role::ListItem) {
        out.push("click".into());
    }
    if role == Role::Slider || traits & trait_bit::ADJUSTABLE != 0 {
        out.extend(["increment".into(), "decrement".into()]);
    }
    if role == Role::ScrollView {
        out.push("scroll".into());
    }
    out
}

fn node(raw: &RawNode, window_pid: i32, scale: (f64, f64), key: String, in_remote: bool) -> A11yNode {
    let traits = raw.traits.unwrap_or(0);
    let role = role_for(raw.kind, traits);
    let mut n = A11yNode::new(role);
    n.label = raw.label.as_deref().and_then(clean);
    let secure = is_secure(raw.kind, traits, raw.class.as_deref());
    n.value = field_value(raw, role, secure);
    n.hint = raw.placeholder.as_deref().and_then(clean);
    n.identifier = raw.identifier.as_deref().and_then(clean);
    n.bounds = raw.frame.and_then(|f| bounds(f, scale));
    // Input focus is the element being edited (the editing trait), nothing else. Native focus isn't
    // input focus: a web page marks its heading, paragraphs, links and text fields with it whether or
    // not anything is being edited, and the field being edited can have it false. It stays a native
    // field.
    let editing = traits & trait_bit::IS_EDITING != 0;
    if raw.traits.is_some() {
        n.enabled = Some(traits & trait_bit::NOT_ENABLED == 0);
        n.selected = Some(traits & trait_bit::SELECTED != 0);
        n.heading = Some(traits & trait_bit::HEADER != 0);
    }
    if raw.traits.is_some() || editing {
        n.focused = Some(editing);
    }
    if role == Role::TextField {
        n.focusable = Some(true);
    }
    n.checked = checked(role, n.value.as_deref());
    n.actions = actions(role, traits);
    let mut native: BTreeMap<String, Value> = BTreeMap::new();
    native.insert("key".into(), json!(key));
    let text = |s: &Option<String>| s.as_deref().and_then(clean).map(Value::String);
    for (name, v) in [
        ("class", text(&raw.class)),
        ("base_class", text(&raw.base)),
        ("ax_id", text(&raw.ax)),
        ("placeholder", text(&raw.placeholder)),
        ("view_controller", text(&raw.vc)),
        ("view_controller_title", text(&raw.vc_title)),
        ("url", text(&raw.url)),
        ("remote_error", text(&raw.remote_error)),
    ] {
        if let Some(v) = v {
            native.insert(name.into(), v);
        }
    }
    if let Some(t) = raw.traits {
        native.insert("traits".into(), json!(t));
    }
    if let Some(k) = raw.kind {
        native.insert("automation_type".into(), json!(k));
    }
    if secure {
        native.insert("flags".into(), password_flags());
    }
    if let Some(c) = raw.window_context.filter(|&c| c != 0) {
        native.insert("window_context".into(), json!(c));
    }
    if raw.native_focus.is_some() {
        native.insert("native_focus".into(), json!(truthy(raw.native_focus.as_ref())));
    }
    if let Some(v) = raw.interactive.as_ref() {
        native.insert("user_interaction_enabled".into(), json!(truthy(Some(v))));
    }
    if let Some(d) = raw.window_display {
        native.insert("window_display".into(), json!(d));
    }
    if let Some(pid) = raw.pid.filter(|&p| p != window_pid) {
        native.insert("pid".into(), json!(pid));
    }
    if raw.remote {
        // A remote element the helper didn't read (seen before, or the read failed).
        native.insert("remote".into(), json!(true));
    }
    if in_remote {
        // Drawn by another process, placed in the window's space (#2838).
        native.insert("remote_view".into(), json!(true));
    }
    if let Some([dx, dy]) = raw.remote_offset {
        native.insert("remote_offset".into(), json!([(dx * scale.0).round() as i64, (dy * scale.1).round() as i64]));
    }
    let below = in_remote || raw.remote_frame.is_some();
    n.children =
        child_keys(&raw.children, &key).into_iter().zip(&raw.children).map(|(k, c)| node(c, window_pid, scale, k, below)).collect();
    // A link's own text isn't searched: web content gives a link a link-role child with its label.
    // A UIKit text view's paragraph element holds its text in its value, with no label.
    let shown = match role {
        Role::Link => None,
        Role::TextField => n.value.as_deref(),
        _ => n.label.as_deref().or(n.value.as_deref()),
    };
    let found = shown.map(|s| links(s, &n.children)).unwrap_or_default();
    if !found.is_empty() {
        native.insert("links".into(), Value::Array(found));
    }
    n.native = native;
    n
}

/// The links in a node's text (#2431), Android's `native.links` shape: one `{start, end, text,
/// url}` per child with the link role whose label is in `text` (the node's label, or its value when
/// it is a text field or has no label), `start` and `end` in UTF-16 units.
/// iOS gives a text's inline links as child elements (SwiftUI's `LinkElement`; UIKit's link
/// subelements of a text view), not as ranges, so each is found in the text in order, the next
/// one searched after the last, and a link whose label isn't there is left out. `url` is the
/// link's own, when the helper read one.
fn links(text: &str, children: &[A11yNode]) -> Vec<Value> {
    let mut out = Vec::new();
    let mut from = 0;
    for c in children.iter().filter(|c| c.role == Role::Link) {
        let Some(label) = c.label.as_deref() else { continue };
        let Some(at) = text[from..].find(label).map(|i| from + i) else { continue };
        let start = text[..at].encode_utf16().count();
        let end = start + label.encode_utf16().count();
        let mut link = serde_json::Map::new();
        link.insert("start".into(), json!(start));
        link.insert("end".into(), json!(end));
        link.insert("text".into(), json!(label));
        if let Some(url) = c.native.get("url").filter(|u| u.is_string()) {
            link.insert("url".into(), url.clone());
        }
        out.push(Value::Object(link));
        from = at + label.len();
    }
    out
}

/// Each child's key under `parent`: `role#identifier` when the identifier is unique among its
/// siblings of that role, else `role[n]`, the n-th sibling of that role.
fn child_keys(children: &[RawNode], parent: &str) -> Vec<String> {
    let roles: Vec<(Role, Option<String>)> =
        children.iter().map(|c| (role_for(c.kind, c.traits.unwrap_or(0)), c.identifier.as_deref().and_then(clean))).collect();
    let mut ids: HashMap<(&str, &str), usize> = HashMap::new();
    for (role, id) in &roles {
        if let Some(id) = id {
            *ids.entry((role.as_str(), id.as_str())).or_insert(0) += 1;
        }
    }
    let mut index: HashMap<&str, usize> = HashMap::new();
    roles
        .iter()
        .map(|(role, id)| {
            let n = index.entry(role.as_str()).or_insert(0);
            let seg = match id {
                Some(id) if ids.get(&(role.as_str(), id.as_str())) == Some(&1) => format!("{}#{}", role.as_str(), escape(id)),
                _ => format!("{}[{n}]", role.as_str()),
            };
            *n += 1;
            format!("{parent}/{seg}")
        })
        .collect()
}

#[cfg(test)]
#[path = "ios_ax_tests.rs"]
mod tests;
