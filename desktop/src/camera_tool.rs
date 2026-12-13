//! The camera tool (#324): the sidebar's Camera pane (#662), the same on iOS and Android, where
//! each device's back and front cameras are linked to a source with a live look at what they get;
//! and the Camera sources page (#1372), the host's side: its camera permission, every source
//! with a live thumbnail, and which devices' cameras use each.
//!
//! - **The pane:** one row in [`crate::sidebar::PANES`] and a [`crate::sidebar::PaneId`], with
//!   [`popout_body`] for a pop-out's own sidebar. [`view`] is its body: the [`Model`] (on the
//!   window's [`crate::debug::Debug`]), the device and the theme in, an element out. Its presses
//!   queue [`DebugAction::Camera`] for the window's API worker, which names the device on every
//!   call ([`crate::debug::Debug::camera_do`]). It lists the sources by name to link from; a
//!   blocking permission is one line there that opens the page (a pop-out, with no page, keeps
//!   the banner).
//! - **The page:** [`sources_page`], `PaneId::CameraSources`, a host page of the left pane's
//!   bottom group ([`crate::placement`]). It needs no device: its calls name none
//!   ([`crate::debug::Debug::camera_host`]), and `camera_links` with no device lists every
//!   device's links ([`Model::used_across`]).
//! - **Capture runs only while something shows it:** [`Model::show`] is the one thing that starts
//!   and stops the previews' captures, and [`crate::debug::Debug::camera_tick`] calls it on every
//!   poll: the pane, while it is the one on screen in a visible window with a device running,
//!   captures the device's linked sources; the page, while it is open in a visible window,
//!   captures the catalog's thumbnails. Neither releases every camera.
//! - The catalog is `camera_sources` (the host's cameras, virtual ones badged, and the synthetic
//!   kinds that need no argument). The links are `camera_links` for the device on the stage.
//!   Linking and unlinking are `camera_link` and `camera_unlink`, each naming the device; the
//!   answer carries the device's links, which replace what the pane shows.
//! - A source is linked by pressing its name in the pane (to the camera the "Link to" switch
//!   names), by dragging its handle onto the device (the selected target; the main window only),
//!   or, for a file, by dropping an image or a movie on the device. Rune's drag-and-drop carries
//!   files between apps and has no in-window payload, so the handle's drag is a pointer drag whose
//!   release is tested against the device's rect ([`dropped_on`]), as the bezel's edge drag is.
//! - The previews are the hub's own captures ([`sim_camera::Hub`]), in this process: one capture
//!   per source, shared by its thumbnail and its link row. A thumbnail asks for [`IDLE_FPS`] frame
//!   a second at [`SIZE`]; the source a camera is linked to asks for [`LINKED_FPS`]. A webcam is
//!   captured only when the host camera permission allows it ([`Model::wants`]). Opening a
//!   camera can take a second, so the captures run on a thread of their own ([`Previews`]).
//!
//! The permission is this process's: the desktop is the app that started the in-process API, so
//! the status `camera_sources` reports is the one the previews need. macOS holds it for the
//! desktop's *responsible app* (simee.app when opened as an app, or when the bundled binary
//! relaunched itself disclaimed at startup; the terminal, IDE or agent that ran it otherwise,
//! e.g. `cargo run` or `SIMEE_NO_DISCLAIM=1`), which the banner names (#1346). Its one button is what `camera_sources`'
//! `action` says can help ([`Permission::button`]): ask (the one explicit prompt), open System
//! Settings, or reset a rebuilt simee.app's stale grant and ask again. A hardened app without the
//! camera entitlement (an agent's shell) is never asked by macOS, so it gets no button, only
//! where to start simee instead.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, Drag, El, Phase, Pixels, SurfaceFit, Tx, col, el, icon, row, text};
use serde_json::Value;
use sim_camera::{FrameSpec, HostOpener, Hub, SourceSpec};
use sim_core::device::DeviceInfo;
use sim_core::platform::Platform;

use crate::debug::{DebugAction, icon_button};
use crate::popout::Window;
use crate::sidebar::{PaneId, header, no_device};
use crate::{Action, State, icons};

/// The size every preview is captured at (4:3 would crop a 16:10 thumbnail; this is the box's
/// own shape).
pub const SIZE: (u32, u32) = (192, 120);

/// Frames a second for a source nothing is linked to: one small frame, cheap enough to leave on.
pub const IDLE_FPS: u32 = 1;

/// Frames a second for a source a camera of this device is linked to ("what the device receives").
pub const LINKED_FPS: u32 = 5;

/// Seconds between the section's own refreshes of the catalog and the links while it shows (a
/// camera plugged in, an emulator's state).
pub const REFRESH: f64 = 5.0;

/// How long a failed preview waits before it is opened again.
const RETRY: Duration = Duration::from_secs(5);

/// A drag shorter than this is a press, never a drop (points).
const DRAG_THRESHOLD: f32 = 6.0;

/// The width of a tile on the Camera sources page: four fit its 720 points, two the inspector's
/// 316 (the grid's card, which keeps it a tab).
const TILE_W: f32 = 155.0;

/// The height of a thumbnail: [`SIZE`]'s shape at [`TILE_W`].
const TILE_H: f32 = 96.0;

// ----- data -------------------------------------------------------------------------------------

/// Which camera of a device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Facing {
    #[default]
    Back,
    Front,
    Both,
}

impl Facing {
    pub const ALL: [Facing; 3] = [Facing::Back, Facing::Front, Facing::Both];

    /// The API's `facing`.
    pub fn id(self) -> &'static str {
        match self {
            Facing::Back => "back",
            Facing::Front => "front",
            Facing::Both => "both",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Facing::Back => "Back",
            Facing::Front => "Front",
            Facing::Both => "Both",
        }
    }
}

/// One entry of the catalog.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    /// The id `camera_link` takes (`webcam:<id>`, `pattern:testcard`, …).
    pub id: String,
    pub name: String,
    /// A virtual camera (OBS Virtual Camera, Camo, …).
    pub is_virtual: bool,
    /// What it is, for the tooltip.
    pub detail: String,
}

impl Source {
    /// Whether the host camera permission is what a capture of it needs.
    fn is_webcam(&self) -> bool {
        self.id.starts_with("webcam:")
    }
}

/// The host's camera permission, as `camera_sources` reports it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Permission {
    /// `authorized`, `denied`, `not-determined`, `restricted`, `not-required` or `unknown`; empty
    /// before the first answer.
    pub status: String,
    pub fix: Option<String>,
    /// `none`, `ask`, `open-settings` or `reset-and-ask`; empty from a server that doesn't say.
    pub action: String,
    /// The app macOS holds the grant for, as `Name (bundle id)`.
    pub app: Option<String>,
    /// Its bundle id: what a reset forgets.
    pub bundle_id: Option<String>,
}

/// The banner's one button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionButton {
    Ask,
    Settings,
    Reset,
}

impl Permission {
    /// Whether a webcam may be opened: only a status that says no blocks it (an unreadable one
    /// leaves it to the capture to fail with its own reason).
    pub fn allows(&self) -> bool {
        !matches!(self.status.as_str(), "denied" | "restricted" | "not-determined")
    }

    /// The button that can help, as the server's `action` says; a server that doesn't say gets
    /// the status's old one (ask when not asked yet, else System Settings).
    pub fn button(&self) -> Option<PermissionButton> {
        match self.action.as_str() {
            "ask" => Some(PermissionButton::Ask),
            "open-settings" => Some(PermissionButton::Settings),
            "reset-and-ask" if self.bundle_id.is_some() => Some(PermissionButton::Reset),
            "reset-and-ask" => Some(PermissionButton::Settings),
            "" if self.status == "not-determined" => Some(PermissionButton::Ask),
            "" => Some(PermissionButton::Settings),
            _ => None,
        }
    }

    /// The banner's title: the status and, when known, whose it is.
    pub fn title(&self) -> String {
        let status = self.status.replace('-', " ");
        match &self.app {
            Some(app) => format!("Camera access for {app}: {status}"),
            None => format!("Camera access: {status}"),
        }
    }
}

/// One linked camera of the device.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub facing: String,
    pub source: String,
    /// A host camera's name.
    pub name: Option<String>,
    /// What the running device shows, when it differs from what is saved.
    pub live: Option<String>,
    /// `linked`, `saved`, `relinked`, `unsaved`, `off`, `source missing`, `permission missing`, …
    pub state: String,
    pub fix: Option<String>,
}

impl Link {
    /// The source the device shows now.
    pub fn effective(&self) -> &str {
        self.live.as_deref().unwrap_or(&self.source)
    }

    /// A state that needs the user's attention.
    pub fn problem(&self) -> bool {
        !matches!(self.state.as_str(), "linked" | "saved" | "off" | "relinked" | "unsaved")
    }
}

/// The catalog from `camera_sources`: its entries, the permission and why the host's cameras
/// couldn't be listed. A source that needs an argument (a file's path) or this build can't serve
/// has no thumbnail to show, so it isn't listed: a file is linked by dropping it on the device.
pub fn parse_sources(v: &Value) -> (Vec<Source>, Permission, Option<String>) {
    let p = &v["permission"];
    let who = &p["responsible"];
    let bundle_id = who["bundle_id"].as_str().map(str::to_owned);
    let app = who["name"].as_str().map(|name| match &bundle_id {
        Some(id) if id != name => format!("{name} ({id})"),
        _ => name.to_owned(),
    });
    let permission = Permission {
        status: p["status"].as_str().unwrap_or_default().to_owned(),
        fix: p["fix"].as_str().map(str::to_owned),
        action: p["action"].as_str().unwrap_or_default().to_owned(),
        app,
        bundle_id,
    };
    let sources = v["sources"].as_array().map(|a| a.iter().filter_map(source_row).collect()).unwrap_or_default();
    (sources, permission, v["cameras_error"].as_str().map(str::to_owned))
}

fn source_row(r: &Value) -> Option<Source> {
    let id = r["source"].as_str()?.to_owned();
    if r["supported"] == false || id.contains('<') || id.contains("/path/") {
        return None;
    }
    let synthetic = r["kind"] == "synthetic";
    let name = r["name"].as_str().unwrap_or(&id);
    let name = if synthetic { friendly(name) } else { name.to_owned() };
    let detail = match (r["description"].as_str(), r["manufacturer"].as_str()) {
        (Some(d), _) => d.to_owned(),
        (None, Some(m)) => m.to_owned(),
        (None, None) => String::new(),
    };
    Some(Source { id, name, is_virtual: r["virtual"] == true, detail })
}

/// A synthetic kind's name for people.
fn friendly(prefix: &str) -> String {
    match prefix {
        "pattern" => "Test card".into(),
        "qr" => "QR code".into(),
        "text" => "Text".into(),
        "solid" => "Solid color".into(),
        other => other.to_owned(),
    }
}

/// The links of `device` from `camera_links` (or a link call's `links`).
pub fn parse_links(v: &Value, device: &str) -> Vec<Link> {
    let Some(rows) = v.as_array() else { return Vec::new() };
    rows.iter().filter(|r| r["device"].as_str().is_none_or(|d| d == device)).filter_map(link_row_of).collect()
}

/// Every device's links from `camera_links` with no device, each with its device's id; a row
/// that names no device is left out.
pub fn parse_all_links(v: &Value) -> Vec<(String, Link)> {
    let Some(rows) = v.as_array() else { return Vec::new() };
    rows.iter().filter_map(|r| Some((r["device"].as_str()?.to_owned(), link_row_of(r)?))).collect()
}

fn link_row_of(r: &Value) -> Option<Link> {
    let text = |k: &str| r[k].as_str().map(str::to_owned);
    Some(Link {
        facing: text("facing")?,
        source: text("source")?,
        name: text("name"),
        live: text("live"),
        state: text("state").unwrap_or_default(),
        fix: text("fix"),
    })
}

/// The id to preview for a link, or `None` when there is nothing to show: a camera that is off,
/// another device's screen (the server serves it; this process can't open it) and the AVD's own
/// camera, which emu draws as the test card.
pub fn preview_id(source: &str) -> Option<String> {
    match source {
        "none" | "" => None,
        "emulated" => Some("pattern:testcard".into()),
        s if s.starts_with("device:") => None,
        s => SourceSpec::parse(s).ok().map(|_| s.to_owned()),
    }
}

// ----- previews ---------------------------------------------------------------------------------

/// One source to capture for a preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Want {
    pub id: String,
    pub fps: u32,
}

enum Cmd {
    Set(Vec<(Want, Pixels)>),
}

/// The previews' captures, on a thread: `set` tells it which sources to capture and how fast, it
/// subscribes to the hub for each (outside the window's thread, since opening a camera waits for
/// the device), and each frame goes into its source's [`Pixels`], which wake the window by
/// themselves. A source that can't be opened is tried again every [`RETRY`]; its reason is in
/// [`Previews::failure`].
#[derive(Default)]
pub struct Previews {
    tx: Option<mpsc::Sender<Cmd>>,
    pixels: HashMap<String, Pixels>,
    sent: Vec<Want>,
    failures: Arc<Mutex<HashMap<String, String>>>,
}

impl Previews {
    /// Starts the capture thread over the host's cameras. `waker` wakes the window when a source
    /// fails.
    pub fn start(&mut self, waker: rune::Waker) {
        self.start_with(|| Hub::new(HostOpener::new()), waker);
    }

    /// Starts it over `hub`, made on the thread when the first source is wanted (fakes in tests;
    /// the host's hub is only made once something shows).
    pub fn start_with(&mut self, hub: impl FnOnce() -> Hub + Send + 'static, waker: rune::Waker) {
        let (tx, rx) = mpsc::channel();
        let failures = self.failures.clone();
        let spawned = std::thread::Builder::new().name("simee-camera-previews".into()).spawn(move || run(&rx, hub, &failures, &waker));
        if spawned.is_ok() {
            self.tx = Some(tx);
        }
    }

    /// Whether the thread runs (a headless scene has none).
    pub fn running(&self) -> bool {
        self.tx.is_some()
    }

    /// Captures exactly `wants`: the others stop (and a webcam is released). Sends nothing when
    /// the set is what the thread already has.
    pub fn set(&mut self, wants: &[Want]) {
        let Some(tx) = &self.tx else { return };
        if self.sent == wants {
            return;
        }
        let list = wants.iter().map(|w| (w.clone(), self.pixels.entry(w.id.clone()).or_default().clone())).collect();
        if tx.send(Cmd::Set(list)).is_ok() {
            self.sent = wants.to_vec();
        }
    }

    /// What the source's captures last drew (empty until its first frame).
    pub fn pixels(&self, id: &str) -> Option<&Pixels> {
        self.pixels.get(id)
    }

    /// A preview of `id` that has a frame to show.
    pub fn has_frame(&self, id: &str) -> bool {
        self.pixels.get(id).is_some_and(|p| p.size() != (0, 0))
    }

    /// Why `id` has no preview, when it failed.
    pub fn failure(&self, id: &str) -> Option<String> {
        self.failures.lock().ok()?.get(id).cloned()
    }

    /// Puts a still image in for `id` (headless scenes draw their previews so).
    pub fn paint(&mut self, id: &str, (w, h): (u32, u32), rgba: Vec<u8>) {
        self.pixels.entry(id.to_owned()).or_default().replace(w, h, rgba);
    }

    /// Records a failure (headless scenes).
    pub fn fail(&mut self, id: &str, why: &str) {
        if let Ok(mut f) = self.failures.lock() {
            f.insert(id.to_owned(), why.to_owned());
        }
    }
}

/// One source being captured.
struct Feed {
    fps: u32,
    pixels: Pixels,
    sub: Option<sim_camera::Subscription>,
    /// When a failed open is tried again.
    retry: Option<Instant>,
}

fn run(rx: &mpsc::Receiver<Cmd>, make: impl FnOnce() -> Hub, failures: &Mutex<HashMap<String, String>>, waker: &rune::Waker) {
    let mut make = Some(make);
    let mut hub: Option<Hub> = None;
    let mut feeds: HashMap<String, Feed> = HashMap::new();
    loop {
        // With nothing to capture the thread sleeps until it is told; otherwise it wakes about
        // twice per frame of the fastest preview, and never spins.
        let got = if feeds.is_empty() {
            rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        } else {
            let fastest = feeds.values().map(|f| f.fps).max().unwrap_or(IDLE_FPS);
            rx.recv_timeout(Duration::from_millis((500 / u64::from(fastest.max(1))).clamp(40, 250)))
        };
        match got {
            Ok(Cmd::Set(mut list)) => {
                // Only the newest set matters.
                while let Ok(Cmd::Set(newer)) = rx.try_recv() {
                    list = newer;
                }
                if hub.is_none()
                    && !list.is_empty()
                    && let Some(make) = make.take()
                {
                    hub = Some(make());
                }
                feeds.retain(|id, _| list.iter().any(|(w, _)| w.id == *id));
                for (want, pixels) in list {
                    match (feeds.get_mut(&want.id), &hub) {
                        (Some(f), _) if f.fps == want.fps => {}
                        // A new rate subscribes first and lets the old subscription go after,
                        // so the hub keeps the capture (and a webcam stays open) across it.
                        (Some(f), Some(hub)) => {
                            f.fps = want.fps;
                            match open(hub, &want.id, want.fps) {
                                Ok(sub) => f.sub = Some(sub),
                                Err(why) => {
                                    f.sub = None;
                                    f.retry = Some(Instant::now() + RETRY);
                                    report(failures, &want.id, Some(why), waker);
                                }
                            }
                        }
                        _ => {
                            feeds.insert(want.id, Feed { fps: want.fps, pixels, sub: None, retry: Some(Instant::now()) });
                        }
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        let Some(hub) = &hub else { continue };
        for (id, feed) in &mut feeds {
            if feed.sub.is_none() && feed.retry.is_some_and(|at| at <= Instant::now()) {
                feed.retry = None;
                match open(hub, id, feed.fps) {
                    Ok(sub) => feed.sub = Some(sub),
                    Err(why) => {
                        feed.retry = Some(Instant::now() + RETRY);
                        report(failures, id, Some(why), waker);
                    }
                }
            }
            let Some(sub) = &feed.sub else { continue };
            let mut newest = None;
            let outcome = loop {
                match sub.try_recv() {
                    Ok(Some(frame)) => newest = Some(frame),
                    Ok(None) => break Ok(()),
                    Err(e) => break Err(e.to_string()),
                }
            };
            if let Some(frame) = newest {
                let rgba = frame.to_rgba();
                feed.pixels.replace(rgba.width, rgba.height, rgba.rgba);
                report(failures, id, None, waker);
            }
            if let Err(why) = outcome {
                feed.sub = None;
                feed.retry = Some(Instant::now() + RETRY);
                report(failures, id, Some(why), waker);
            }
        }
    }
}

fn open(hub: &Hub, id: &str, fps: u32) -> Result<sim_camera::Subscription, String> {
    let source = SourceSpec::parse(id).map_err(|e| e.to_string())?;
    let spec = FrameSpec::new(SIZE.0, SIZE.1, fps).map_err(|e| e.to_string())?;
    hub.subscribe(&source, spec).map_err(|e| e.to_string())
}

/// Sets or clears `id`'s failure, waking the window when what it shows changes.
fn report(failures: &Mutex<HashMap<String, String>>, id: &str, why: Option<String>, waker: &rune::Waker) {
    let Ok(mut f) = failures.lock() else { return };
    let changed = match why {
        Some(why) => f.insert(id.to_owned(), why.clone()).as_deref() != Some(why.as_str()),
        None => f.remove(id).is_some(),
    };
    drop(f);
    if changed {
        waker();
    }
}

// ----- the section's state ----------------------------------------------------------------------

/// A thumbnail being dragged toward the device.
#[derive(Clone, Debug, PartialEq)]
pub struct Dragging {
    pub source: String,
    pub name: String,
    /// The pointer, in window points.
    pub at: (f32, f32),
}

/// What the section's controls do, queued as [`DebugAction::Camera`] and performed with the
/// selected device's id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// `camera_link` for the device.
    Link { facing: Facing, source: String },
    /// `camera_unlink` for the device.
    Unlink(Facing),
    /// Shows the host's camera prompt (a thread: it waits for the answer).
    Allow,
    /// Opens the host's camera privacy settings.
    OpenSettings,
    /// Forgets a rebuilt simee.app's stale camera grant (`tccutil reset Camera <bundle id>`), then
    /// shows the prompt.
    Reset(String),
    /// Lists the cameras and the device's links again (after an error).
    Retry,
    /// Lists the cameras and every device's links again: the Camera sources page's retry, which
    /// needs no device.
    Refresh,
}

impl Op {
    /// Whether it is the host's, not a device's: the permission and the catalog (the Camera
    /// sources page), done with or without a device on the stage.
    pub fn host(&self) -> bool {
        matches!(self, Op::Allow | Op::OpenSettings | Op::Reset(_) | Op::Refresh)
    }
}

#[derive(Default)]
pub struct Model {
    pub sources: Vec<Source>,
    pub permission: Permission,
    pub cameras_error: Option<String>,
    /// `camera_sources` has answered.
    pub loaded: bool,
    /// Why `camera_sources` last failed (cleared by an answer).
    pub sources_error: Option<String>,
    /// Why `camera_links` last failed (cleared by an answer).
    pub links_error: Option<String>,
    /// The host says the pane is on screen: [`Model::set_visible`].
    host_visible: bool,
    /// The host says the Camera sources page is on screen: [`Model::show`].
    page_visible: bool,
    /// The selected device's links.
    pub links: Vec<Link>,
    /// Every device's links, by device id (`camera_links` with no device): which devices use a
    /// source, on the Camera sources page.
    pub all_links: Vec<(String, Link)>,
    /// When the page next lists again, in the window's clock; none while it isn't showing.
    next_page_refresh: Option<f64>,
    /// The camera a pressed source links to.
    pub target: Facing,
    /// The last call's error, until the next call.
    pub error: Option<String>,
    /// What the last link call said (apps that need a relaunch, a boot that needs a server).
    pub note: Option<String>,
    pub dragging: Option<Dragging>,
    /// A drag or a file over the device: the device is drawn as the drop target.
    pub over_device: bool,
    /// Each thumbnail's rect in window points, as last laid out: a drag's origin.
    tiles: HashMap<String, [f32; 4]>,
    pub previews: Previews,
    /// When the pane next refreshes itself, in the window's clock; none while it isn't showing.
    next_refresh: Option<f64>,
    /// Set by the prompt's thread when the user has answered.
    answered: Arc<AtomicBool>,
    /// Why the prompt wasn't shown (a bundle without a usage description), set by that thread.
    refusal: Arc<std::sync::Mutex<Option<String>>>,
    waker: Option<rune::Waker>,
}

impl Model {
    pub fn start(&mut self, waker: rune::Waker) {
        self.previews.start(waker.clone());
        self.waker = Some(waker);
    }

    /// Shows the host's camera prompt, on a thread (it waits for the answer): the next
    /// [`crate::debug::Debug::camera_tick`] then lists the cameras and the permission again.
    pub fn request_access(&mut self) {
        self.ask(None);
    }

    /// Forgets `bundle_id`'s camera grant, then asks: a rebuilt, ad-hoc signed simee.app reads as
    /// denied while System Settings shows the grant of its earlier build turned on.
    pub fn reset_and_ask(&mut self, bundle_id: String) {
        self.ask(Some(bundle_id));
    }

    fn ask(&mut self, reset: Option<String>) {
        let (answered, waker, refusal) = (self.answered.clone(), self.waker.clone(), self.refusal.clone());
        let asked = std::thread::Builder::new().name("simee-camera-access".into()).spawn(move || {
            let was_reset = reset.is_some();
            let mut why = reset.and_then(|id| reset_grant(&id).err());
            if why.is_none() {
                why = match sim_camera::tcc::request_access() {
                    Err(e) => Some(e.to_string()),
                    // Still denied after a reset: this process read the old grant; a new one asks.
                    // A plain Allow the user answered Don't Allow to stays denied: the next tick
                    // shows the denied advice (System Settings) instead.
                    Ok(sim_camera::Authorization::Denied) if was_reset => {
                        Some("camera access is still denied: quit and reopen simee to be asked again".into())
                    }
                    Ok(_) => None,
                };
            }
            if let Some(why) = why {
                *refusal.lock().unwrap_or_else(|p| p.into_inner()) = Some(why);
            }
            answered.store(true, Ordering::SeqCst);
            if let Some(wake) = waker {
                wake();
            }
        });
        if asked.is_err() {
            self.error = Some("couldn't start the camera access request".into());
        }
    }

    /// Whether the prompt has been answered since the last call.
    pub fn answered(&mut self) -> bool {
        if let Some(why) = self.refusal.lock().unwrap_or_else(|p| p.into_inner()).take() {
            self.error = Some(why);
        }
        self.answered.swap(false, Ordering::SeqCst)
    }

    /// The window says whether the pane is on screen (the page stays as it was).
    pub fn set_visible(&mut self, visible: bool) {
        self.show(visible, self.page_visible);
    }

    /// The window says whether the device's pane and the Camera sources page are on screen. This
    /// alone starts and stops the previews: with neither, nothing is captured and every camera is
    /// released.
    pub fn show(&mut self, pane: bool, page: bool) {
        self.host_visible = pane;
        self.page_visible = page;
        if !pane {
            self.next_refresh = None;
        }
        if !page {
            self.next_page_refresh = None;
        }
        self.previews.set(&self.wants(pane, page));
    }

    /// Whether the pane is on screen.
    pub fn showing(&self) -> bool {
        self.host_visible
    }

    /// Whether the Camera sources page is on screen.
    pub fn page_showing(&self) -> bool {
        self.page_visible
    }

    /// Whether the page lists the catalog and every device's links again at `now`: on opening,
    /// then every [`REFRESH`].
    pub fn page_refresh_due(&mut self, now: f64) -> bool {
        match self.next_page_refresh {
            Some(at) if now < at => false,
            _ => {
                self.next_page_refresh = Some(now + REFRESH);
                true
            }
        }
    }

    /// Seconds until the page's next listing, for the window's wake.
    pub fn next_page_refresh_in(&self, now: f64) -> f64 {
        self.next_page_refresh.map_or(REFRESH, |at| (at - now).max(0.05))
    }

    /// Whether the pane lists again at `now` (and, if so, schedules the next). The first call
    /// after it started showing is due: it lists on opening.
    pub fn refresh_due(&mut self, now: f64) -> bool {
        match self.next_refresh {
            Some(at) if now < at => false,
            _ => {
                self.next_refresh = Some(now + REFRESH);
                true
            }
        }
    }

    /// Seconds until the next refresh, for the window's wake.
    pub fn next_refresh_in(&self, now: f64) -> f64 {
        self.next_refresh.map_or(REFRESH, |at| (at - now).max(0.05))
    }

    /// The device on the stage changed: its links are not the old device's.
    pub fn aim(&mut self) {
        self.links.clear();
        self.links_error = None;
        self.next_refresh = None;
        self.error = None;
        self.note = None;
        self.dragging = None;
        self.over_device = false;
    }

    pub fn set_sources(&mut self, v: &Value) {
        (self.sources, self.permission, self.cameras_error) = parse_sources(v);
        self.loaded = true;
        self.sources_error = None;
    }

    pub fn set_links(&mut self, v: &Value, device: &str) {
        self.links = parse_links(v, device);
        self.links_error = None;
    }

    /// Every device's links (`camera_links` with no device).
    pub fn set_all_links(&mut self, v: &Value) {
        self.all_links = parse_all_links(v);
        self.links_error = None;
    }

    /// The device cameras a source is linked to, across the host: `(device id, facing label)`.
    pub fn used_across(&self, id: &str) -> Vec<(&str, &'static str)> {
        self.all_links
            .iter()
            .filter(|(_, l)| l.state != "off" && (l.source == id || l.effective() == id))
            .map(|(d, l)| (d.as_str(), if l.facing == Facing::Front.id() { Facing::Front.label() } else { Facing::Back.label() }))
            .collect()
    }

    /// The link of `facing`, as the device has it.
    pub fn link(&self, facing: Facing) -> Option<&Link> {
        self.links.iter().find(|l| l.facing == facing.id())
    }

    /// The cameras of this device a source is linked to, for its tile's badge.
    pub fn used_by(&self, id: &str) -> Vec<&'static str> {
        [Facing::Back, Facing::Front]
            .into_iter()
            .filter(|f| self.link(*f).is_some_and(|l| l.source == id || l.effective() == id))
            .map(Facing::label)
            .collect()
    }

    /// What to capture: with the device's pane on screen (`pane`), the sources its cameras are
    /// linked to at [`LINKED_FPS`] (the catalog doesn't have to list them: a file, a QR code);
    /// with the Camera sources page (`page`), every source of the catalog a thumbnail is drawn
    /// for at [`IDLE_FPS`] (or faster when also linked). Webcams only when the permission allows
    /// them. Neither wants nothing: the cameras are released.
    pub fn wants(&self, pane: bool, page: bool) -> Vec<Want> {
        let mut out: Vec<Want> = Vec::new();
        let mut want = |id: String, fps: u32| match out.iter_mut().find(|w| w.id == id) {
            Some(w) => w.fps = w.fps.max(fps),
            None => out.push(Want { id, fps }),
        };
        for l in self.links.iter().filter(|_| pane) {
            if let Some(id) = preview_id(l.effective()) {
                if id.starts_with("webcam:") && !self.permission.allows() {
                    continue;
                }
                want(id, LINKED_FPS);
            }
        }
        for s in self.sources.iter().filter(|_| page) {
            if preview_id(&s.id).is_some() && (!s.is_webcam() || self.permission.allows()) {
                want(s.id.clone(), IDLE_FPS);
            }
        }
        out
    }

    /// The thumbnail of `id` was laid out at `rect`.
    pub fn laid_out(&mut self, id: &str, rect: [f32; 4]) {
        self.tiles.insert(id.to_owned(), rect);
    }

    /// The pointer of a drag from `id`'s thumbnail, in window points.
    fn pointer(&self, id: &str, d: &Drag) -> Option<(f32, f32)> {
        let [x, y, ..] = *self.tiles.get(id)?;
        Some((x + d.x, y + d.y))
    }
}

/// Whether a drag that ended at `at` links the device whose screen is `screen`: it traveled far
/// enough to be a drag, wasn't canceled and ended on the screen.
pub fn dropped_on(screen: [f32; 4], at: (f32, f32), travel: f32, canceled: bool) -> bool {
    let [x, y, w, h] = screen;
    !canceled && travel >= DRAG_THRESHOLD && w > 0.0 && h > 0.0 && at.0 >= x && at.0 < x + w && at.1 >= y && at.1 < y + h
}

/// A thumbnail's drag (`id`, shown as `name`): it follows the pointer, the device lights up when
/// the pointer is over it, and releasing there links the source to the selected target.
fn on_thumb_drag<S: Host>(s: &mut S, id: &str, name: &str, d: &Drag, tx: &mut Tx) {
    let screen = s.screen();
    let Some(at) = s.camera().pointer(id, d) else { return };
    let travel = d.dx.hypot(d.dy);
    let over = dropped_on(screen, at, travel, false);
    let camera = s.camera();
    match d.phase {
        Phase::Down => camera.dragging = None,
        Phase::Move => {
            if travel >= DRAG_THRESHOLD {
                camera.dragging = Some(Dragging { source: id.to_owned(), name: name.to_owned(), at });
            }
            camera.over_device = over;
        }
        Phase::Up => {
            camera.dragging = None;
            camera.over_device = false;
            let target = camera.target;
            if dropped_on(screen, at, travel, d.cancelled()) {
                s.queue(Action::Debug(DebugAction::Camera(Op::Link { facing: target, source: id.to_owned() })));
                tx.request_poll();
            }
        }
    }
}

/// Forgets the camera grant TCC holds for `bundle_id` (`tccutil reset Camera <id>`), so the next
/// request asks.
fn reset_grant(bundle_id: &str) -> Result<(), String> {
    let out = std::process::Command::new("/usr/bin/tccutil")
        .args(["reset", "Camera", bundle_id])
        .output()
        .map_err(|e| format!("couldn't run tccutil: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("tccutil reset Camera {bundle_id} failed: {}", String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Opens the host's camera privacy settings (System Settings on macOS, Settings on Windows);
/// returns the status line.
pub fn open_settings() -> String {
    let Some(uri) = crate::host_terms::HOST.camera_privacy_uri() else {
        return "this host has no camera privacy settings".into();
    };
    match std::process::Command::new(crate::host_terms::HOST.open_uri_program()).arg(uri).spawn() {
        Ok(mut child) => {
            // The opener can take a while to answer: don't wait for it (a thread reaps the child).
            std::thread::spawn(move || child.wait());
            "opening the camera privacy settings".into()
        }
        Err(e) => format!("couldn't open the camera privacy settings: {e}"),
    }
}

/// The source id a dropped file links: an image or a movie by its absolute path.
pub fn file_source(path: &std::path::Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let kind = match ext.as_str() {
        "png" | "jpg" | "jpeg" => "image",
        "mp4" | "mov" | "m4v" if cfg!(any(target_os = "macos", windows)) => "video",
        _ => return None,
    };
    Some(format!("{kind}:{}", path.to_str()?))
}

/// Makes the device's screen a drop target for an image or a movie file, linking it to the
/// selected target, and draws it outlined while a drag is over it. A thumbnail dragged over it lights it
/// the same way ([`Model::over_device`]).
pub fn on_device(device: El, m: &Model, dark: bool) -> El {
    let device = device
        .on_drop_files(|s: &mut State, files: &[std::path::PathBuf], tx: &mut Tx| {
            s.debug.camera.over_device = false;
            let facing = s.debug.camera.target;
            let Some(source) = files.iter().find_map(|f| file_source(f)) else { return };
            s.actions.push(Action::Debug(DebugAction::Camera(Op::Link { facing, source })));
            tx.request_poll();
        })
        .accepts_files(|p| file_source(p).is_some())
        .on_drop_hover(|s: &mut State, over: bool, _: &mut Tx| s.debug.camera.over_device = over);
    if m.over_device { device.border(3.0, tok::accent(0, dark)) } else { device }
}

/// A window that hosts the pane: the main window, and each pop-out for its own device. Its
/// state holds the pane's [`Model`] (on its [`crate::debug::Debug`]) and queues its actions for
/// that window's API worker.
pub trait Host: crate::debug::Queue {
    /// Whether the window can take a thumbnail dropped on its device: the main window can (it
    /// tracks the screen's rect); a pop-out doesn't yet.
    const DRAG: bool;

    /// Whether the window has the Camera sources page to send the catalog's questions to (the
    /// permission, every source's preview): the main window does; a pop-out doesn't.
    const PAGES: bool = false;

    fn camera(&mut self) -> &mut Model;

    /// The device screen's rect in window points (the thumbnail drag's target).
    fn screen(&self) -> [f32; 4];

    /// Opens the Camera sources page ([`PaneId::CameraSources`]).
    fn open_sources(&mut self) {}
}

impl Host for State {
    const DRAG: bool = true;
    const PAGES: bool = true;

    fn camera(&mut self) -> &mut Model {
        &mut self.debug.camera
    }

    fn screen(&self) -> [f32; 4] {
        self.bezel.screen
    }

    fn open_sources(&mut self) {
        crate::sidebar::select(self, PaneId::CameraSources, crate::panes::Cause::Button);
    }
}

impl Host for Window {
    const DRAG: bool = false;

    fn camera(&mut self) -> &mut Model {
        &mut self.debug.camera
    }

    fn screen(&self) -> [f32; 4] {
        [0.0; 4]
    }
}

// ----- view -------------------------------------------------------------------------------------

/// The element key of a source's tile.
pub fn tile_key(id: &str) -> String {
    format!("camera-source:{id}")
}

/// The element key of a source's thumbnail (the drag handle).
pub fn thumb_key(id: &str) -> String {
    format!("camera-thumb:{id}")
}

fn heading(title: &str, t: Theme) -> El {
    text(title.to_owned()).font(type_::SECTION).color(t.text_secondary).padding(2.0)
}

fn problem_color(dark: bool) -> Color {
    tok::accent(2, dark)
}

/// What the pane draws from: its model, the device's platform and the theme's polarity.
struct Env<'a> {
    m: &'a Model,
    android: bool,
    dark: bool,
}

fn queue<S: Host>(op: Op) -> impl Fn(&mut S) + 'static {
    move |s: &mut S| s.queue(Action::Debug(DebugAction::Camera(op.clone())))
}

/// Whether `id`'s last frame is drawn: a webcam's isn't once the permission is gone (the camera
/// isn't open any more).
fn shows_frame(m: &Model, id: &str) -> bool {
    m.previews.has_frame(id) && (!id.starts_with("webcam:") || m.permission.allows())
}

/// A preview box of `w`×`h`: the source's frames, or a camera glyph (and why, when it failed)
/// until there are some.
fn preview(s: &Env, id: Option<&str>, w: f32, h: f32, t: Theme) -> El {
    let p = &s.m.previews;
    let frame = id.filter(|id| shows_frame(s.m, id)).and_then(|id| p.pixels(id));
    let mut b = el().w(w).h(h).radius(radius::SM).fill(t.control_off);
    match frame {
        Some(px) => b = b.pixels_fit(px, SurfaceFit::Fill),
        None => {
            let why = id.and_then(|id| p.failure(id));
            b = b.center().child(icon(&icons::CAMERA, 18.0).color(t.text_secondary.alpha(if why.is_some() { 0.4 } else { 0.7 })));
            if let Some(why) = why {
                b = b.help(why);
            }
        }
    }
    b
}

/// What a drop links, for the selected target (`Both` links the two).
fn drop_target(target: Facing) -> &'static str {
    match target {
        Facing::Back => "its back camera",
        Facing::Front => "its front camera",
        Facing::Both => "both cameras",
    }
}

/// The drag hint: which camera a drop links.
fn drag_hint(target: Facing) -> &'static str {
    match target {
        Facing::Back => "Drag a source onto the device to link its back camera, or drop an image or a movie file there.",
        Facing::Front => "Drag a source onto the device to link its front camera, or drop an image or a movie file there.",
        Facing::Both => "Drag a source onto the device to link both cameras, or drop an image or a movie file there.",
    }
}

/// The permission banner: what blocks the previews and the button that fixes it.
fn permission_banner<S: Host>(s: &Env, t: Theme) -> Option<El> {
    let p = &s.m.permission;
    if p.allows() {
        return None;
    }
    let mut c = col().key("camera-permission").w_full().gap(6.0).padding(10.0).radius(radius::MD).fill(t.control_off);
    c = c.child(
        row()
            .gap(6.0)
            .center_y()
            .child(icon(&icons::ALERT, 15.0).color(problem_color(s.dark)))
            .child(text(p.title()).key("camera-permission-title").font(type_::LABEL).color(t.text).grow(1.0).min_w(0.0).wrap()),
    );
    if let Some(fix) = &p.fix {
        c = c.child(text(fix.clone()).key("camera-permission-fix").font(type_::LABEL).color(t.text_secondary).wrap());
    }
    let button = match p.button() {
        Some(PermissionButton::Ask) => icon_button("camera-allow", &icons::CAMERA, "Allow camera access", true, t, queue::<S>(Op::Allow)),
        Some(PermissionButton::Settings) => {
            icon_button("camera-open-settings", &icons::GLOBE, "Open Camera settings", true, t, queue::<S>(Op::OpenSettings))
        }
        Some(PermissionButton::Reset) => {
            let id = p.bundle_id.clone().unwrap_or_default();
            icon_button("camera-reset", &icons::CAMERA, "Reset and ask again", true, t, queue::<S>(Op::Reset(id)))
        }
        None => return Some(c),
    };
    Some(c.child(button.self_start()))
}

/// One camera of the device: its preview, the source it is linked to and its state.
fn link_row<S: Host>(s: &Env, facing: Facing, t: Theme) -> El {
    let m = s.m;
    let link = m.link(facing);
    let id = link.and_then(|l| preview_id(l.effective()));
    let name = match link {
        Some(l) if l.state == "off" || l.effective() == "none" => "Off".to_owned(),
        Some(l) => l.name.clone().unwrap_or_else(|| display(m, l.effective())),
        None => "Not linked".to_owned(),
    };
    let mut info =
        col().grow(1.0).min_w(0.0).gap(1.0).child(text(facing.label()).font(type_::LABEL).color(t.text)).child(
            text(name).key(format!("camera-link-name-{}", facing.id())).font(type_::MONO_CAPTION).color(t.text_secondary).truncate(),
        );
    if let Some(l) = link {
        let color = if l.problem() { problem_color(s.dark) } else { t.text_secondary };
        info =
            info.child(text(l.state.clone()).key(format!("camera-link-state-{}", facing.id())).font(type_::LABEL).color(color).truncate());
    }
    let mut r = row()
        .key(format!("camera-link-{}", facing.id()))
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            preview(s, id.as_deref(), 72.0, 45.0, t)
                .key(format!("camera-link-preview-{}", facing.id()))
                .label(format!("{} camera preview", facing.label())),
        )
        .child(info);
    if link.is_some_and(|l| l.state != "off") {
        r = r.child(icon_button(
            format!("camera-unlink-{}", facing.id()),
            &icons::CLOSE,
            &format!("Unlink {}", facing.label()),
            false,
            t,
            queue::<S>(Op::Unlink(facing)),
        ));
    }
    if let Some(fix) = link.and_then(|l| l.fix.as_ref()) {
        r = r.help(fix.clone());
    }
    r
}

/// A source's name for people: the catalog's, else the id.
fn display(m: &Model, id: &str) -> String {
    m.sources.iter().find(|s| s.id == id).map_or_else(|| id.to_owned(), |s| s.name.clone())
}

/// The switch that names which camera a pressed source links to.
fn target_switch<S: Host>(s: &Env, t: Theme) -> El {
    let mut r = row().key("camera-target").gap(4.0).center_y().child(text("Link to").font(type_::LABEL).color(t.text_secondary));
    for f in Facing::ALL {
        let on = s.m.target == f;
        r = r.child(
            row()
                .key(format!("camera-target-{}", f.id()))
                .role("button")
                .label(f.label())
                .checked(on)
                .h(24.0)
                .px(8.0)
                .center_y()
                .radius(radius::SM)
                .fill(if on { tok::accent(0, s.dark) } else { t.control_off })
                .on_press(move |s: &mut S| s.camera().target = f)
                .child(text(f.label()).font(type_::LABEL).color(t.text)),
        );
    }
    r
}

/// One source in the device's pane: a handle dragged onto the device and its name, which links
/// it. Its preview is on the Camera sources page, the host's catalog ([`sources_page`]).
fn pick_row<S: Host>(s: &Env, src: &Source, t: Theme) -> El {
    let m = s.m;
    let used = m.used_by(&src.id);
    let (id, name) = (src.id.clone(), src.name.clone());
    let (layout_id, drag_id, drag_name) = (id.clone(), id.clone(), name.clone());
    let handle = el()
        .key(thumb_key(&src.id))
        .w(24.0)
        .h(24.0)
        .center()
        .radius(radius::SM)
        .fill(t.control_off)
        .child(icon(&icons::CAMERA, 13.0).color(t.text_secondary))
        .help(if S::DRAG { format!("{name}: drag onto the device to link {}", drop_target(m.target)) } else { name.clone() })
        .on_layout(move |s: &mut S, r: [f32; 4]| s.camera().laid_out(&layout_id, r))
        .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| on_thumb_drag(s, &drag_id, &drag_name, d, tx));
    let mut caption = row()
        .key(format!("camera-link-source:{}", src.id))
        .role("button")
        .label(format!("Link {} to {}", src.name, m.target.label()))
        .help(if src.detail.is_empty() {
            format!("Link {} to the {} camera", src.name, m.target.label())
        } else {
            format!("{}: {}", src.name, src.detail)
        })
        .grow(1.0)
        .min_w(0.0)
        .h(24.0)
        .px(4.0)
        .gap(4.0)
        .center_y()
        .radius(radius::SM)
        .hover(t.hover)
        .on_press(queue::<S>(Op::Link { facing: m.target, source: id }))
        .child(text(name).font(type_::LABEL).color(t.text).grow(1.0).min_w(0.0).truncate());
    if src.is_virtual {
        caption = caption.child(text("virtual").key(format!("camera-virtual:{}", src.id)).font(type_::LABEL).color(t.text_secondary));
    }
    if !used.is_empty() {
        caption = caption.child(text(used.join(" + ")).font(type_::LABEL).color(tok::accent(0, s.dark)));
    }
    row().key(tile_key(&src.id)).w_full().gap(6.0).center_y().child(handle).child(caption)
}

/// What the page says uses a source: `iPhone 16 Pro (Back), Pixel 9 (Front)`, by the devices'
/// names (`name_of`), or that no device does.
pub fn used_line(m: &Model, id: &str, name_of: impl Fn(&str) -> String) -> String {
    let used = m.used_across(id);
    if used.is_empty() {
        return "No device uses it".to_owned();
    }
    used.iter().map(|(d, facing)| format!("{} ({facing})", name_of(d))).collect::<Vec<_>>().join(", ")
}

/// One source on the Camera sources page: its live thumbnail, its name, and which devices'
/// cameras use it.
fn page_tile(s: &Env, src: &Source, used: String, t: Theme) -> El {
    let thumb = preview(s, Some(&src.id), TILE_W, TILE_H, t)
        .key(thumb_key(&src.id))
        .label(format!("{} preview", src.name))
        .help(if src.detail.is_empty() { src.name.clone() } else { format!("{}: {}", src.name, src.detail) });
    let mut caption = row()
        .w_full()
        .h(20.0)
        .px(2.0)
        .gap(4.0)
        .center_y()
        .child(text(src.name.clone()).font(type_::LABEL).color(t.text).grow(1.0).min_w(0.0).truncate());
    if src.is_virtual {
        caption = caption.child(text("virtual").key(format!("camera-virtual:{}", src.id)).font(type_::LABEL).color(t.text_secondary));
    }
    let linked = used != "No device uses it";
    let used = text(used.clone())
        .key(format!("camera-used:{}", src.id))
        .font(type_::LABEL)
        .color(if linked { tok::accent(0, s.dark) } else { t.text_secondary })
        .help(used)
        .px(2.0)
        .truncate();
    col().key(tile_key(&src.id)).w(TILE_W).gap(2.0).child(thumb).child(caption).child(used)
}

/// The pane's body for `device`: the permission, its two cameras, and the catalog. Every press
/// queues a [`DebugAction::Camera`] the window performs for the device on the stage.
pub fn view<S: Host>(m: &Model, device: &DeviceInfo, dark: bool, t: Theme) -> El {
    body::<S>(&Env { m, android: device.platform == Platform::Android, dark }, t)
}

/// The main window's Camera pane: its header (with the busy mark and reload) over [`view`], or
/// what it needs when no device is running.
pub fn main_body(s: &State, why_empty: Option<String>, t: Theme) -> El {
    let (Some(d), None) = (s.selected_info(), why_empty.as_ref()) else {
        let why = why_empty.as_deref().unwrap_or("Select a running device to link its cameras here");
        return crate::sidebar::no_device_for(s, PaneId::Camera, why, t);
    };
    col()
        .key("camera-pane")
        .w_full()
        .gap(6.0)
        .child(header(PaneId::Camera, crate::debug::view_trailing::<State>(&s.debug, t), t))
        .child(view::<State>(&s.debug.camera, d, s.dark, t))
}

/// A pop-out's Camera pane, for its own device: the same view, on the window's own model. Its
/// device's screen isn't tracked in a pop-out, so a thumbnail can't be dragged onto it there:
/// pressing a caption links it, and a file dropped on the device still does.
pub fn popout_body(w: &Window, t: Theme) -> El {
    let Some(d) = w.device.as_ref().filter(|d| !d.stopped()) else {
        return no_device(PaneId::Camera, "Its device stopped: boot it to link its cameras", t);
    };
    col()
        .key("camera-pane")
        .w_full()
        .gap(6.0)
        .child(header(PaneId::Camera, crate::debug::view_trailing::<Window>(&w.debug, t), t))
        .child(view::<Window>(&w.debug.camera, &d.info, true, t))
}

fn body<S: Host>(s: &Env, t: Theme) -> El {
    let m = s.m;
    let mut c = col().key("panel-camera").w_full().gap(8.0);
    // The permission is the host's: the page says what blocks it and fixes it; here one line.
    if m.loaded && !m.permission.allows() {
        c = c.child(permission_line::<S>(s, t));
    }
    c = c.child(heading("THIS DEVICE", t));
    c = c.child(link_row::<S>(s, Facing::Back, t)).child(link_row::<S>(s, Facing::Front, t));
    // An iOS device's back and front cameras link independently, as an AVD's do (#691): only
    // what an unlinked camera is differs.
    if s.android {
        c = c.child(
            text("An unlinked camera is the AVD's own (config.ini hw.camera.*).")
                .key("camera-android-note")
                .font(type_::LABEL)
                .color(t.text_secondary)
                .wrap(),
        );
    }
    if let Some(note) = &m.note {
        c = c.child(text(note.clone()).key("camera-note").font(type_::LABEL).color(t.text_secondary).wrap());
    }
    if let Some(e) = &m.error {
        c = c.child(text(e.clone()).key("camera-error").font(type_::LABEL).color(problem_color(s.dark)).wrap());
    }
    // A listing that failed says so and can be asked again; a loaded catalog stays under it.
    for (key, what, why) in [
        ("camera-sources-failed", "The cameras couldn't be listed", &m.sources_error),
        ("camera-links-failed", "This device's links couldn't be read", &m.links_error),
    ] {
        if let Some(e) = why {
            c = c.child(text(format!("{what}: {e}")).key(key).font(type_::LABEL).color(problem_color(s.dark)).wrap());
        }
    }
    if m.sources_error.is_some() || m.links_error.is_some() {
        c = c.child(icon_button("camera-retry", &icons::REFRESH, "Retry", true, t, queue::<S>(Op::Retry)).self_start());
    }
    c = c.child(heading(&format!("LINK A SOURCE ({})", m.sources.len()), t)).child(target_switch::<S>(s, t));
    c = c.child(
        text(if S::DRAG {
            drag_hint(m.target).to_owned()
        } else {
            "Press a source's name to link it, or drop an image or a movie file on the device.".to_owned()
        })
        .key("camera-hint")
        .font(type_::LABEL)
        .color(t.text_secondary)
        .wrap(),
    );
    if !m.loaded && m.sources_error.is_some() {
        return c;
    }
    if !m.loaded {
        return c.child(text("Loading cameras…").key("camera-loading").font(type_::BODY).color(t.text_secondary));
    }
    let mut list = col().key("camera-sources").w_full().gap(2.0);
    for src in &m.sources {
        list = list.child(pick_row::<S>(s, src, t));
    }
    c = c.child(list);
    if S::PAGES {
        c = c.child(
            icon_button("camera-open-sources", &icons::LAYERS, "All sources, with previews", true, t, |s: &mut S| s.open_sources())
                .help("The Camera sources page: the host's cameras and patterns with live previews, the camera permission, and which devices use each")
                .self_start(),
        );
    }
    c
}

/// The device pane's one line about a permission that blocks webcams, with the way to the page
/// that fixes it (a pop-out, with no page, shows the page's banner itself).
fn permission_line<S: Host>(s: &Env, t: Theme) -> El {
    if !S::PAGES {
        return permission_banner::<S>(s, t).unwrap_or_else(el);
    }
    row()
        .key("camera-permission-note")
        .w_full()
        .gap(6.0)
        .center_y()
        .child(icon(&icons::ALERT, 14.0).color(problem_color(s.dark)))
        .child(
            text(format!("{}: webcams can't be linked or previewed", s.m.permission.title()))
                .font(type_::LABEL)
                .color(t.text_secondary)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
        .child(icon_button("camera-permission-fix-page", &icons::LAYERS, "Fix", true, t, |s: &mut S| s.open_sources()))
}

/// The Camera sources page (#1372): the host's side of the cameras, with no device needed. The
/// camera permission and its fix, then every source with a live thumbnail and the devices whose
/// cameras use it. Linking stays the device's: its Camera pane.
pub fn sources_page(s: &State, t: Theme) -> El {
    let m = &s.debug.camera;
    let env = Env { m, android: false, dark: s.dark };
    let mut c = col().key("panel-camera-sources").w_full().gap(8.0);
    c = c.children(permission_banner::<State>(&env, t));
    if let Some(e) = &m.error {
        c = c.child(text(e.clone()).key("camera-error").font(type_::LABEL).color(problem_color(s.dark)).wrap());
    }
    let failed = [
        ("camera-sources-failed", "The cameras couldn't be listed", &m.sources_error),
        ("camera-links-failed", "The devices' links couldn't be read", &m.links_error),
    ];
    for (key, what, why) in failed {
        if let Some(e) = why {
            c = c.child(text(format!("{what}: {e}")).key(key).font(type_::LABEL).color(problem_color(s.dark)).wrap());
        }
    }
    if m.sources_error.is_some() || m.links_error.is_some() {
        c = c.child(icon_button("camera-retry", &icons::REFRESH, "Retry", true, t, queue::<State>(Op::Refresh)).self_start());
    }
    if let Some(e) = &m.cameras_error {
        c = c.child(
            text(format!("The host's cameras couldn't be listed: {e}"))
                .key("camera-sources-error")
                .font(type_::LABEL)
                .color(problem_color(s.dark))
                .wrap(),
        );
    }
    c = c.child(heading(&format!("SOURCES ({})", m.sources.len()), t)).child(
        text("The host's cameras, virtual cameras and patterns any device can link. Link one from a device's Camera pane, or drop an image or a movie file on the device.")
            .key("camera-sources-hint")
            .font(type_::LABEL)
            .color(t.text_secondary)
            .wrap(),
    );
    if !m.loaded {
        if m.sources_error.is_none() {
            c = c.child(text("Loading cameras…").key("camera-loading").font(type_::BODY).color(t.text_secondary));
        }
        return c;
    }
    let name_of = |udid: &str| s.devices.iter().find(|d| d.udid == udid).map_or_else(|| udid.to_owned(), crate::list::display_name);
    let mut grid = row().key("camera-sources").w_full().gap(8.0).flex_wrap();
    for src in &m.sources {
        grid = grid.child(page_tile(&env, src, used_line(m, &src.id, name_of), t));
    }
    c.child(grid)
}

// ----- scenes -----------------------------------------------------------------------------------

/// A gradient frame for a headless scene's preview: each source its own hue.
pub fn demo_frame(seed: u32) -> Vec<u8> {
    let (w, h) = SIZE;
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 255 / w) + seed * 53) % 256;
            let g = ((y * 255 / h) + seed * 97) % 256;
            let b = (255 - (x + y) * 255 / (w + h) + seed * 29) % 256;
            px.extend([r as u8, g as u8, b as u8, 255]);
        }
    }
    px
}

/// Fills `m` as the scene shows it: the host's webcams, a virtual camera and the test card, with
/// the back camera linked to the virtual one and the front to the built-in webcam.
pub fn demo(m: &mut Model) {
    let host = |id: &str, name: &str, is_virtual: bool, detail: &str| Source {
        id: id.into(),
        name: name.into(),
        is_virtual,
        detail: detail.into(),
    };
    m.sources = vec![
        host("webcam:0x1424000005ac8600", "FaceTime HD Camera", false, "Apple Inc."),
        host("webcam:obs-virtual-camera", "OBS Virtual Camera", true, ""),
        host("webcam:0x8020000046d085c", "Logitech BRIO", false, "Logitech"),
        host("pattern:testcard", "Test card", false, "color bars, a moving marker, the frame number"),
        host("qr:hello", "QR code", false, "a QR code of the text"),
    ];
    m.permission = Permission { status: "authorized".into(), ..Permission::default() };
    m.loaded = true;
    let link = |facing: &str, source: &str, name: &str| Link {
        facing: facing.into(),
        source: source.into(),
        name: Some(name.into()),
        live: None,
        state: "linked".into(),
        fix: None,
    };
    m.links = vec![
        link("back", "webcam:obs-virtual-camera", "OBS Virtual Camera"),
        link("front", "webcam:0x1424000005ac8600", "FaceTime HD Camera"),
    ];
    // Across the host: the iPhone's two, and the Pixel's back camera on the test card.
    m.all_links = m.links.iter().map(|l| ("A1".to_owned(), l.clone())).collect();
    m.all_links.push(("pixel_9".into(), Link { name: None, ..link("back", "pattern:testcard", "") }));
    for (i, s) in m.sources.iter().enumerate() {
        m.previews.paint(&s.id, SIZE, demo_frame(i as u32 + 1));
    }
}

/// `camera-blocked`: the iPhone's Camera pane while the host camera permission is denied: one
/// line says so and opens the Camera sources page, which fixes it. (`pane-camera`, `-light`,
/// `-android` and `-android-light` are the sidebar's.)
pub fn blocked_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Camera, false, true);
    deny(&mut s.debug.camera);
}

/// `placed-camera-sources` (and `-light`): the Camera sources page in the stage's place beside
/// the iPhone's Camera pane: the host's catalog on the left of the inspector, the device's links
/// in it (#1372).
pub fn page_scene(s: &mut State) {
    page_scene_in(s, true);
}

pub fn page_light_scene(s: &mut State) {
    page_scene_in(s, false);
}

fn page_scene_in(s: &mut State, dark: bool) {
    crate::sidebar::scene(s, PaneId::Camera, false, dark);
    s.layout = crate::layouts::Layout::Placed;
    s.layouts.page = Some(PaneId::CameraSources);
    s.status = None;
}

/// `camera-sources-blocked`: the page while the host camera permission is denied: the banner
/// with its fix, and no webcam previewed.
pub fn page_blocked_scene(s: &mut State) {
    page_scene_in(s, true);
    deny(&mut s.debug.camera);
}

fn deny(m: &mut Model) {
    m.permission = Permission {
        status: "denied".into(),
        fix: sim_camera::Authorization::Denied.fix().map(str::to_owned),
        action: "open-settings".into(),
        app: Some("Terminal (com.apple.Terminal)".into()),
        bundle_id: Some("com.apple.Terminal".into()),
    };
    m.error = Some("camera_link: the host camera permission is denied".into());
}

/// The Camera pane blocked and the Camera sources page (#1372).
pub static SCENES: &[crate::Scene] = &[
    ("camera-blocked", blocked_scene),
    ("camera-sources-blocked", page_blocked_scene),
    ("placed-camera-sources", page_scene),
    ("placed-camera-sources-light", page_light_scene),
];

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;

    use rune::{Env, Runtime};
    use serde_json::json;
    use sim_camera::{CameraFrame, Opener, Source as FrameSource, Tick, synth};

    use super::*;

    /// What `camera_sources` answers on a Mac with a webcam, OBS and a denied permission or not.
    fn catalog(status: &str) -> Value {
        json!({
            "permission": {"status": status, "fix": if status == "authorized" { Value::Null } else { json!("allow it in System Settings") }},
            "sources": [
                {"source": "webcam:cam0", "name": "FaceTime HD Camera", "kind": "built-in", "virtual": false, "manufacturer": "Apple Inc."},
                {"source": "webcam:obs", "name": "OBS Virtual Camera", "kind": "virtual", "virtual": true, "manufacturer": null},
                {"source": "pattern:testcard", "name": "pattern", "kind": "synthetic", "virtual": false, "description": "color bars", "supported": true},
                {"source": "qr:hello", "name": "qr", "kind": "synthetic", "virtual": false, "description": "a QR code", "supported": true},
                {"source": "image:/path/to/photo.jpg", "name": "image", "kind": "synthetic", "virtual": false, "description": "a still", "supported": true},
                {"source": "video:/path/to/clip.mp4", "name": "video", "kind": "synthetic", "virtual": false, "description": "a movie", "supported": false}
            ]
        })
    }

    fn link_rows() -> Value {
        json!([
            {"device": "A1", "platform": "ios", "facing": "back", "source": "webcam:obs", "name": "OBS Virtual Camera", "state": "linked"},
            {"device": "A1", "platform": "ios", "facing": "front", "source": "webcam:cam0", "name": "FaceTime HD Camera", "state": "permission missing", "fix": "allow it"},
            {"device": "B2", "platform": "android", "facing": "back", "source": "pattern:testcard", "state": "saved"}
        ])
    }

    fn model(status: &str) -> Model {
        let mut m = Model::default();
        m.set_sources(&catalog(status));
        m.set_links(&link_rows(), "A1");
        m
    }

    #[test]
    fn the_catalog_lists_what_a_thumbnail_can_show() {
        let m = model("authorized");
        let ids: Vec<&str> = m.sources.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            ["webcam:cam0", "webcam:obs", "pattern:testcard", "qr:hello"],
            "no file kinds (they need a path), none this build can't serve"
        );
        assert_eq!(m.sources[2].name, "Test card");
        assert!(m.sources[1].is_virtual && !m.sources[0].is_virtual);
        assert_eq!(m.sources[0].detail, "Apple Inc.");
        assert!(m.loaded && m.permission.allows());
        let denied = model("denied");
        assert!(!denied.permission.allows() && denied.permission.fix.is_some());
        assert!(!model("not-determined").permission.allows());
        assert!(model("not-required").permission.allows() && model("unknown").permission.allows());
        let (none, permission, error) =
            parse_sources(&json!({"permission": {"status": "authorized"}, "sources": [], "cameras_error": "no AVFoundation"}));
        assert!(none.is_empty() && permission.allows());
        assert_eq!(error.as_deref(), Some("no AVFoundation"));
    }

    #[test]
    fn links_are_the_selected_devices() {
        let m = model("authorized");
        assert_eq!(m.links.len(), 2, "B2's link isn't A1's");
        let back = m.link(Facing::Back).expect("back");
        assert_eq!((back.source.as_str(), back.name.as_deref(), back.state.as_str()), ("webcam:obs", Some("OBS Virtual Camera"), "linked"));
        assert!(!back.problem());
        let front = m.link(Facing::Front).expect("front");
        assert!(front.problem() && front.fix.as_deref() == Some("allow it"), "permission missing is a problem with its fix");
        assert_eq!(parse_links(&link_rows(), "B2").len(), 1);
        // A link call's answer has the device's links and none for the other cameras.
        assert!(parse_links(&json!([]), "A1").is_empty() && parse_links(&Value::Null, "A1").is_empty());
        assert_eq!(m.used_by("webcam:obs"), ["Back"]);
        assert_eq!(m.used_by("webcam:cam0"), ["Front"]);
        assert!(m.used_by("pattern:testcard").is_empty());
    }

    #[test]
    fn a_link_previews_what_the_device_shows() {
        assert_eq!(preview_id("webcam:obs").as_deref(), Some("webcam:obs"));
        assert_eq!(preview_id("pattern:testcard").as_deref(), Some("pattern:testcard"));
        assert_eq!(preview_id("emulated").as_deref(), Some("pattern:testcard"), "the AVD's own camera is the test card");
        assert_eq!(preview_id("none"), None, "off");
        assert_eq!(preview_id("device:booted"), None, "another device's screen is served by the simee server");
        assert_eq!(preview_id("bogus:thing"), None);
        let mut link = model("authorized").links[0].clone();
        link.live = Some("pattern:testcard".into());
        assert_eq!(link.effective(), "pattern:testcard", "what the running device shows wins over what is saved");
    }

    fn want(id: &str, fps: u32) -> Want {
        Want { id: id.into(), fps }
    }

    /// The previews cost: nothing hidden, a frame a second for a thumbnail, the linked sources
    /// faster, no webcam without the permission. The device's pane previews only its links; the
    /// Camera sources page (#1372) the catalog.
    #[test]
    fn previews_capture_only_what_is_shown_and_allowed() {
        let m = model("authorized");
        assert!(m.wants(false, false).is_empty(), "hidden: every camera released");
        assert_eq!(m.wants(true, false), [want("webcam:obs", LINKED_FPS), want("webcam:cam0", LINKED_FPS)], "the pane: its links only");
        assert_eq!(
            m.wants(false, true),
            [want("webcam:cam0", IDLE_FPS), want("webcam:obs", IDLE_FPS), want("pattern:testcard", IDLE_FPS), want("qr:hello", IDLE_FPS)],
            "the page: every thumbnail, a frame a second"
        );
        let wants = m.wants(true, true);
        assert_eq!(
            wants,
            [
                want("webcam:obs", LINKED_FPS),
                want("webcam:cam0", LINKED_FPS),
                want("pattern:testcard", IDLE_FPS),
                want("qr:hello", IDLE_FPS)
            ]
        );
        assert_eq!(IDLE_FPS, 1, "one small frame per second per idle thumbnail (#324)");
        let denied = model("denied");
        assert_eq!(
            denied.wants(true, true),
            [want("pattern:testcard", IDLE_FPS), want("qr:hello", IDLE_FPS)],
            "synthetic previews need no permission; webcams do"
        );
        // A linked source the catalog doesn't list (a dropped file) previews too; one camera on
        // another device's screen doesn't.
        let mut m = model("authorized");
        m.set_links(
            &json!([
                {"device": "A1", "facing": "back", "source": "qr:Wi-Fi", "state": "linked"},
                {"device": "A1", "facing": "front", "source": "device:booted", "state": "linked"}
            ]),
            "A1",
        );
        assert_eq!(m.wants(true, true).first(), Some(&want("qr:Wi-Fi", LINKED_FPS)));
        assert!(m.wants(true, true).iter().all(|w| !w.id.starts_with("device:")));
        // The same source on both cameras and as a tile is one capture, at the fastest rate.
        let mut m = model("authorized");
        m.set_links(&json!([{"device": "A1", "facing": "back", "source": "qr:hello", "state": "linked"}]), "A1");
        assert_eq!(m.wants(true, true).iter().filter(|w| w.id == "qr:hello").collect::<Vec<_>>(), [&want("qr:hello", LINKED_FPS)]);
    }

    #[test]
    fn a_drop_needs_a_drag_that_ends_on_the_screen() {
        let screen = [100.0, 50.0, 200.0, 400.0];
        assert!(dropped_on(screen, (150.0, 100.0), 80.0, false));
        assert!(!dropped_on(screen, (150.0, 100.0), 2.0, false), "a press is not a drag");
        assert!(!dropped_on(screen, (150.0, 100.0), 80.0, true), "canceled");
        assert!(!dropped_on(screen, (50.0, 100.0), 80.0, false), "left of it");
        assert!(!dropped_on(screen, (150.0, 460.0), 80.0, false), "below it");
        assert!(!dropped_on([0.0; 4], (0.0, 0.0), 80.0, false), "no screen laid out yet");
    }

    #[test]
    fn a_dropped_file_links_by_its_kind() {
        let image = file_source(&PathBuf::from("/Users/x/Pictures/Photo One.JPG"));
        assert_eq!(image.as_deref(), Some("image:/Users/x/Pictures/Photo One.JPG"));
        assert_eq!(file_source(&PathBuf::from("/tmp/a.png")).as_deref(), Some("image:/tmp/a.png"));
        assert_eq!(file_source(&PathBuf::from("/tmp/notes.txt")), None);
        assert_eq!(file_source(&PathBuf::from("/tmp/noext")), None);
        let video = file_source(&PathBuf::from("/tmp/clip.mov"));
        assert_eq!(video.is_some(), cfg!(any(target_os = "macos", windows)), "movies decode with AVFoundation or Media Foundation");
    }

    /// The paths a drop brings on Windows: a drive and backslashes, kept as they are.
    #[cfg(windows)]
    #[test]
    fn a_dropped_windows_file_links_by_its_kind() {
        let image = file_source(&PathBuf::from(r"C:\Users\x\Pictures\Photo One.JPG"));
        assert_eq!(image.as_deref(), Some(r"image:C:\Users\x\Pictures\Photo One.JPG"));
        assert_eq!(file_source(&PathBuf::from(r"D:\notes.txt")), None);
        assert_eq!(
            file_source(&PathBuf::from(r"C:\clip.mp4")).as_deref(),
            Some(r"video:C:\clip.mp4"),
            "movies decode with Media Foundation"
        );
    }

    // ----- the capture thread, over a fake hub -------------------------------------------------

    #[derive(Default)]
    struct Counts {
        opened: AtomicUsize,
        dropped: AtomicUsize,
        /// Frames drawn for the webcam, and for every other source.
        cam_frames: AtomicUsize,
        other_frames: AtomicUsize,
    }

    struct Counting(Box<dyn FrameSource>, Arc<Counts>, bool);

    impl FrameSource for Counting {
        fn frame(&mut self, spec: FrameSpec, tick: Tick) -> sim_camera::Result<CameraFrame> {
            let frames = if self.2 { &self.1.cam_frames } else { &self.1.other_frames };
            frames.fetch_add(1, Ordering::SeqCst);
            self.0.frame(spec, tick)
        }

        fn synthetic(&self) -> bool {
            self.0.synthetic()
        }
    }

    impl Drop for Counting {
        fn drop(&mut self) {
            self.1.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct Fake(Arc<Counts>);

    impl Opener for Fake {
        fn open(&self, source: &SourceSpec, _: FrameSpec) -> sim_camera::Result<Box<dyn FrameSource>> {
            let inner = match source {
                SourceSpec::Webcam(id) if id == "unplugged" => return Err(sim_camera::Error::Missing("no such camera".into())),
                SourceSpec::Webcam(_) => synth::open(&SourceSpec::parse("pattern:testcard")?)?,
                other => synth::open(other)?,
            };
            self.0.opened.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(Counting(inner, self.0.clone(), matches!(source, SourceSpec::Webcam(_)))))
        }
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn started() -> (Previews, Arc<Counts>, Arc<AtomicUsize>) {
        let (counts, wakes) = (Arc::new(Counts::default()), Arc::new(AtomicUsize::new(0)));
        let (c, w) = (counts.clone(), wakes.clone());
        let mut p = Previews::default();
        p.start_with(
            move || Hub::new(Fake(c)),
            Arc::new(move || {
                w.fetch_add(1, Ordering::SeqCst);
            }),
        );
        (p, counts, wakes)
    }

    #[test]
    fn frames_reach_a_sources_pixels_and_stopping_releases_it() {
        let (mut p, counts, _) = started();
        assert!(p.running());
        p.set(&[want("webcam:cam0", 5), want("qr:hello", 1)]);
        wait_until("both previews' first frames", || p.has_frame("webcam:cam0") && p.has_frame("qr:hello"));
        assert_eq!(p.pixels("qr:hello").map(Pixels::size), Some(SIZE), "captured at the preview size");
        assert_eq!(counts.opened.load(Ordering::SeqCst), 2);
        // The same set again asks for nothing. A new rate subscribes before it lets the old
        // subscription go, so the hub keeps the capture: nothing is closed or reopened, and the
        // source speeds up from 1 to 5 frames a second.
        p.set(&[want("webcam:cam0", 5), want("qr:hello", 1)]);
        wait_until("a first qr frame", || counts.other_frames.load(Ordering::SeqCst) >= 1);
        let before = counts.other_frames.load(Ordering::SeqCst);
        p.set(&[want("webcam:cam0", 5), want("qr:hello", 5)]);
        let start = Instant::now();
        wait_until("four more qr frames", || counts.other_frames.load(Ordering::SeqCst) >= before + 4);
        assert!(start.elapsed() < Duration::from_millis(2500), "at 1 frame a second four frames would take 4 s: {:?}", start.elapsed());
        assert_eq!(
            (counts.opened.load(Ordering::SeqCst), counts.dropped.load(Ordering::SeqCst)),
            (2, 0),
            "no capture was closed and reopened"
        );
        assert!(p.has_frame("qr:hello") && p.has_frame("webcam:cam0"));
        // Showing nothing releases every camera.
        p.set(&[]);
        wait_until("every capture dropped", || {
            let opened = counts.opened.load(Ordering::SeqCst);
            opened >= 2 && counts.dropped.load(Ordering::SeqCst) == opened
        });
        assert!(p.failure("webcam:cam0").is_none());
    }

    #[test]
    fn a_source_that_cannot_open_says_why_and_wakes_the_window() {
        let (mut p, counts, wakes) = started();
        p.set(&[want("webcam:unplugged", 1), want("pattern:testcard", 1)]);
        wait_until("the failure", || p.failure("webcam:unplugged").is_some());
        assert!(p.failure("webcam:unplugged").is_some_and(|w| w.contains("no such camera")), "{:?}", p.failure("webcam:unplugged"));
        assert!(wakes.load(Ordering::SeqCst) >= 1, "the window redraws to show it");
        wait_until("the other preview still runs", || p.has_frame("pattern:testcard"));
        assert!(!p.has_frame("webcam:unplugged"));
        assert_eq!(counts.opened.load(Ordering::SeqCst), 1);
        // A source id the hub can't parse fails too, without a thread panic.
        p.set(&[want("nonsense:x", 1)]);
        wait_until("the parse failure", || p.failure("nonsense:x").is_some());
    }

    #[test]
    fn nothing_opens_until_something_is_wanted() {
        let (mut p, counts, _) = started();
        p.set(&[]);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(counts.opened.load(Ordering::SeqCst), 0);
        let mut headless = Previews::default();
        headless.set(&[want("qr:hello", 1)]);
        assert!(!headless.running() && !headless.has_frame("qr:hello"), "a headless scene captures nothing");
    }

    // ----- the section, in the window ----------------------------------------------------------

    /// The sidebar's `pane-camera` and `pane-camera-android` scenes, dark.
    fn scene(s: &mut State) {
        crate::sidebar::scene(s, PaneId::Camera, false, true);
    }

    fn android_scene(s: &mut State) {
        crate::sidebar::scene(s, PaneId::Camera, true, true);
    }

    fn runtime(scene: fn(&mut State)) -> Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::view::view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    }

    fn press(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }

    fn queued(rt: &mut Runtime<State>) -> Vec<Action> {
        std::mem::take(&mut rt.state.actions)
    }

    fn link(facing: Facing, source: &str) -> Action {
        Action::Debug(DebugAction::Camera(Op::Link { facing, source: source.into() }))
    }

    const OBS: &str = "webcam:obs-virtual-camera";

    /// The same keys on both platforms (the owner's rule): the cameras, each source's tile with
    /// its thumbnail and caption, the virtual badge; only the AVD's note under the cameras
    /// differs. An iOS device has no note: its cameras link independently (#691).
    #[test]
    fn the_section_is_the_same_on_ios_and_android() {
        let mut keys = Vec::new();
        for (scene, note) in [(scene as fn(&mut State), None), (android_scene, Some("camera-android-note"))] {
            let rt = runtime(scene);
            for key in [
                "panel-camera",
                "camera-link-back",
                "camera-link-front",
                "camera-link-name-back",
                "camera-link-state-front",
                "camera-unlink-back",
                "camera-unlink-front",
                "camera-target-back",
                "camera-target-front",
                "camera-target-both",
                "camera-hint",
                "camera-sources",
                "camera-virtual:webcam:obs-virtual-camera",
                "camera-pane",
                "sidebar-tab-camera",
            ] {
                assert!(rt.find(key).is_some(), "{key} rendered");
            }
            for src in ["webcam:0x1424000005ac8600", OBS, "webcam:0x8020000046d085c", "pattern:testcard", "qr:hello"] {
                for k in [tile_key(src), thumb_key(src), format!("camera-link-source:{src}")] {
                    assert!(rt.find(&k).is_some(), "{k} rendered");
                }
            }
            assert_eq!(rt.find("camera-android-note").is_some(), note.is_some(), "{note:?}");
            assert!(rt.find("camera-ios-note").is_none(), "no iOS note: its cameras link independently");
            assert!(rt.find("camera-permission").is_none() && rt.find("camera-error").is_none());
            keys.push(
                rt.elements()
                    .into_iter()
                    .filter_map(|e| e.key)
                    .filter(|k| k.starts_with("camera-") && !k.ends_with("-note"))
                    .collect::<Vec<_>>(),
            );
        }
        assert_eq!(keys[0], keys[1], "one section, both platforms");
    }

    /// The pane is one row in the sidebar's registry and a `PaneId`, with a pop-out body (#662): a
    /// tab like the others, its body in the right panel, the canvas the device's alone.
    #[test]
    fn camera_is_a_sidebar_pane_with_a_popout_body() {
        use crate::sidebar::{PANES, PaneId};
        assert_eq!(PaneId::named("camera"), Some(PaneId::Camera));
        let reg = PaneId::Camera.pane();
        assert!(
            (reg.id, reg.name, reg.pane) == ("camera", "Camera", PaneId::Camera) && reg.popout.is_some(),
            "one row, with its pop-out body"
        );
        assert!(std::ptr::eq(reg, &PANES[PaneId::Camera as usize]), "its row");
        assert_eq!(PaneId::Camera.digit(), None, "the tenth pane has no digit chord");
        let rt = runtime(scene);
        assert!(rt.find("sidebar-tab-camera").is_some(), "its tab is on the bar (selected, so it is named)");
        assert!(rt.find("panel-camera").is_some() && rt.find("camera-pane").is_some());
        let host = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("pane-host")).expect("the pane host").target;
        let inside = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("panel-camera")).expect("pane").target;
        assert!(inside[0] >= host[0] && inside[0] < host[0] + host[2], "in the right sidebar, not the canvas");
        assert!(rt.find("split").is_none() && rt.find("camera-pane-toggle").is_none(), "no collapsing block: the tab is the switch");
        // Another pane selected: no camera body.
        let rt = runtime(|s| {
            scene(s);
            s.prefs.current.pane = Some(PaneId::Tools);
        });
        assert!(rt.find("panel-camera").is_none());
        // No device on the stage: it says so.
        let rt = runtime(|s| {
            scene(s);
            s.selected = None;
        });
        assert!(rt.find("pane-no-device").is_some() && rt.find("panel-camera").is_none());
    }

    /// A pop-out's sidebar hosts it for its own device: the same view on the window's own model,
    /// and its data loads while the pane is selected, open and the window on screen.
    #[test]
    fn a_popout_hosts_the_pane_for_its_own_device() {
        use crate::sidebar::{PaneId, Popout};
        let mut w = Window::default();
        w.panel = Popout { open: true, pane: PaneId::Camera };
        assert_eq!(w.loading(), Some(PaneId::Camera), "the pane its sidebar shows loads");
        w.panel.open = false;
        assert_eq!(w.loading(), None, "a closed sidebar loads nothing");
        // With no device it says so, and builds.
        let _ = popout_body(&w, rune::tok::theme(true));
    }

    #[test]
    fn pressing_a_source_links_the_camera_the_switch_names() {
        let mut rt = runtime(scene);
        press(&mut rt, &format!("camera-link-source:{OBS}"));
        assert_eq!(queued(&mut rt), [link(Facing::Back, OBS)], "back is the default");
        press(&mut rt, "camera-target-front");
        assert_eq!(rt.state.debug.camera.target, Facing::Front, "the switch is the section's own state");
        press(&mut rt, "camera-link-source:webcam:0x8020000046d085c");
        press(&mut rt, "camera-target-both");
        press(&mut rt, "camera-link-source:pattern:testcard");
        assert_eq!(queued(&mut rt), [link(Facing::Front, "webcam:0x8020000046d085c"), link(Facing::Both, "pattern:testcard")]);
        press(&mut rt, "camera-unlink-front");
        press(&mut rt, "camera-unlink-back");
        assert_eq!(
            queued(&mut rt),
            [Action::Debug(DebugAction::Camera(Op::Unlink(Facing::Front))), Action::Debug(DebugAction::Camera(Op::Unlink(Facing::Back)))]
        );
    }

    #[test]
    fn a_camera_with_no_link_has_no_unlink_and_says_so() {
        let mut rt = runtime(|s| {
            scene(s);
            s.debug.camera.links.clear();
        });
        assert!(rt.find("camera-unlink-back").is_none() && rt.find("camera-unlink-front").is_none());
        assert!(rt.find("camera-link-name-back").is_some() && rt.find("camera-link-state-back").is_none());
        press(&mut rt, "camera-link-source:pattern:testcard");
        assert_eq!(queued(&mut rt), [link(Facing::Back, "pattern:testcard")]);
    }

    /// Dragging a webcam's thumbnail onto the device links its back camera (#324); a drag that
    /// ends elsewhere, a canceled one and a mere click link nothing.
    #[test]
    fn dragging_a_source_onto_the_device_links_its_back_camera() {
        for scene in [scene as fn(&mut State), android_scene] {
            let mut rt = runtime(scene);
            let thumb = thumb_key("webcam:0x8020000046d085c");
            let (tx, ty) = rt.find(&thumb).expect("thumbnail");
            let ([sx, sy, sw, sh], _) = rt.presented("device-screen").expect("device drawn");
            let (cx, cy) = (sx + sw / 2.0, sy + sh / 2.0);
            rt.pointer_down(tx, ty);
            rt.frame(1.0 / 60.0);
            // Its handle is in the inspector: a little way left, still off the device.
            rt.pointer_move(tx - 20.0, ty);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.debug.camera.dragging.is_some() && !rt.state.debug.camera.over_device, "on its way, not over the device yet");
            rt.pointer_move(cx, cy);
            rt.frame(1.0 / 60.0);
            let dragging = rt.state.debug.camera.dragging.clone().expect("dragging");
            assert_eq!(dragging.source, "webcam:0x8020000046d085c");
            assert!(
                (dragging.at.0 - cx).abs() < 2.0 && (dragging.at.1 - cy).abs() < 2.0,
                "the pointer in window points: {:?}",
                dragging.at
            );
            assert!(rt.state.debug.camera.over_device, "the device lights up under the pointer");
            rt.pointer_up(cx, cy);
            rt.frame(1.0 / 60.0);
            assert_eq!(queued(&mut rt), [link(Facing::Back, "webcam:0x8020000046d085c")]);
            assert!(rt.state.debug.camera.dragging.is_none() && !rt.state.debug.camera.over_device);

            // Released off the device, in the panel.
            rt.pointer_down(tx, ty);
            rt.pointer_move(tx + 30.0, ty + 30.0);
            rt.pointer_up(tx + 30.0, ty + 30.0);
            rt.frame(1.0 / 60.0);
            // A click on the thumbnail.
            rt.pointer_down(tx, ty);
            rt.pointer_up(tx, ty);
            rt.frame(1.0 / 60.0);
            assert_eq!(queued(&mut rt), [], "neither is a link");
        }
    }

    /// An image or a movie dropped on the device from another app links its back camera; any
    /// other file is refused, and the device is outlined while an acceptable file is over it.
    #[test]
    fn dropping_a_file_on_the_device_links_its_back_camera() {
        let mut rt = runtime(scene);
        let ([sx, sy, sw, sh], _) = rt.presented("device-screen").expect("device drawn");
        let at = (sx + sw / 2.0, sy + sh / 2.0);
        rt.drag_files(vec![PathBuf::from("/tmp/photo.png")], Some(at));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.debug.camera.over_device, "outlined while the file is over it");
        rt.drop_files(vec![PathBuf::from("/tmp/photo.png")], Some(at));
        rt.frame(1.0 / 60.0);
        assert_eq!(queued(&mut rt), [link(Facing::Back, "image:/tmp/photo.png")]);
        assert!(!rt.state.debug.camera.over_device);
        rt.drag_files(vec![PathBuf::from("/tmp/notes.txt")], Some(at));
        rt.frame(1.0 / 60.0);
        rt.drop_files(vec![PathBuf::from("/tmp/notes.txt")], Some(at));
        rt.frame(1.0 / 60.0);
        assert_eq!(queued(&mut rt), [], "a text file isn't a camera source");
    }

    /// The permission is the host's (#1372): the device's pane says it in one line whose button
    /// opens the Camera sources page; the page has the banner, its fix and its one button.
    #[test]
    fn a_blocked_permission_is_a_line_in_the_pane_and_a_banner_on_the_page() {
        let mut rt = runtime(blocked_scene);
        assert!(rt.find("camera-permission-note").is_some(), "one line in the pane");
        assert!(rt.find("camera-permission").is_none(), "the banner is the page's");
        assert!(rt.find("camera-error").is_some(), "the failed call's error is under the cameras");
        press(&mut rt, "camera-permission-fix-page");
        assert_eq!(rt.state.layouts.page, Some(PaneId::CameraSources), "the page opens");
        assert_eq!(rt.state.prefs.current.pane, Some(PaneId::Camera), "the inspector keeps the device's pane");

        let mut rt = runtime(page_blocked_scene);
        assert!(rt.find("camera-permission").is_some() && rt.find("camera-permission-fix").is_some());
        assert!(rt.find("camera-allow").is_none(), "denied can't be asked again from the app");
        let m = &rt.state.debug.camera;
        assert!(m.previews.has_frame(OBS), "the scene had drawn a frame");
        assert!(!shows_frame(m, OBS) && shows_frame(m, "pattern:testcard"), "no webcam frame while the permission blocks it");
        press(&mut rt, "camera-open-settings");
        assert_eq!(queued(&mut rt), [Action::Debug(DebugAction::Camera(Op::OpenSettings))]);
        assert!(rt.state.debug.camera.wants(true, true).iter().all(|w| !w.id.starts_with("webcam:")));
        // Not asked yet: the one explicit prompt.
        let mut rt = runtime(|s| {
            page_scene(s);
            s.debug.camera.permission = Permission { status: "not-determined".into(), fix: Some("ask".into()), ..Permission::default() };
        });
        assert!(rt.find("camera-open-settings").is_none());
        press(&mut rt, "camera-allow");
        assert_eq!(queued(&mut rt), [Action::Debug(DebugAction::Camera(Op::Allow))]);
        // A rebuilt simee.app: its stale grant is reset, then asked.
        let mut rt = runtime(|s| {
            page_scene(s);
            s.debug.camera.set_sources(&json!({"permission": {"status": "denied", "fix": "this build", "action": "reset-and-ask",
                "responsible": {"name": "simee", "bundle_id": "dev.simee.desktop", "path": "/x/simee.app", "is_self": true}}, "sources": []}));
        });
        let title = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("camera-permission-title")).and_then(|e| e.text);
        assert_eq!(title.as_deref(), Some("Camera access for simee (dev.simee.desktop): denied"));
        press(&mut rt, "camera-reset");
        assert_eq!(queued(&mut rt), [Action::Debug(DebugAction::Camera(Op::Reset("dev.simee.desktop".into())))]);
        // An agent's shell: macOS never asks it, so no button, only the fix.
        let rt = runtime(|s| {
            page_scene(s);
            s.debug.camera.set_sources(&json!({"permission": {"status": "not-determined", "fix": "start simee elsewhere", "action": "none",
                "responsible": {"name": "Claude Code", "bundle_id": "com.anthropic.claude-code", "path": "/x/claude.app", "is_self": false}},
                "sources": []}));
        });
        assert!(rt.find("camera-permission-fix").is_some());
        for button in ["camera-allow", "camera-open-settings", "camera-reset"] {
            assert!(rt.find(button).is_none(), "{button}");
        }
    }

    /// The banner's title wraps inside the banner, so its status word is never cut off (#1435):
    /// on the Camera sources page.
    #[test]
    fn the_banner_title_fits_inside_the_banner() {
        let rt = runtime(|s| {
            crate::sidebar::scene(s, PaneId::CameraSources, false, true);
            s.debug.camera.set_sources(&json!({"permission": {"status": "not-determined", "fix": "start simee elsewhere", "action": "none",
                "responsible": {"name": "Claude Code", "bundle_id": "com.anthropic.claude-code", "path": "/x/claude.app", "is_self": false}},
                "sources": []}));
        });
        let all = rt.elements();
        let get = |key: &str| all.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key} is on screen")).clone();
        let (banner, title) = (get("camera-permission"), get("camera-permission-title"));
        assert!(title.text.as_deref().is_some_and(|t| t.ends_with("not determined")));
        let (b, t) = (banner.rect, title.rect);
        assert!(t[0] + t[2] <= b[0] + b[2] + 0.5, "the title ends inside the banner: {t:?} in {b:?}");
    }

    /// The drag hint, the thumbnail's tooltip and a drop all name the selected target (#1435).
    #[test]
    fn the_drag_hint_follows_the_selected_facing() {
        for scene in [scene as fn(&mut State), android_scene] {
            for facing in Facing::ALL {
                let words = drop_target(facing);
                assert!(drag_hint(facing).contains(words), "{facing:?}");
                let mut rt = runtime(scene);
                press(&mut rt, &format!("camera-target-{}", facing.id()));
                let all = rt.elements();
                let text = |key: &str| all.iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.text.clone());
                let hint = text("camera-hint").expect("the hint is on screen");
                assert!(hint.contains(words), "{facing:?}: {hint}");
                let tile = all.iter().find(|e| e.key.as_deref().is_some_and(|k| k.starts_with("camera-thumb:"))).expect("a thumbnail");
                let tip = tile.help.clone().unwrap_or_default();
                assert!(tip.ends_with(&format!("link {words}")), "{facing:?}: {tip}");
            }
        }
    }

    /// The button follows the server's `action`; an older server's answer falls back by status.
    #[test]
    fn the_permission_button_follows_the_action() {
        let p = |status: &str, action: &str, id: Option<&str>| Permission {
            status: status.into(),
            action: action.into(),
            bundle_id: id.map(str::to_owned),
            ..Permission::default()
        };
        assert_eq!(p("not-determined", "ask", None).button(), Some(PermissionButton::Ask));
        assert_eq!(p("denied", "open-settings", None).button(), Some(PermissionButton::Settings));
        assert_eq!(p("denied", "reset-and-ask", Some("dev.simee.desktop")).button(), Some(PermissionButton::Reset));
        assert_eq!(p("denied", "reset-and-ask", None).button(), Some(PermissionButton::Settings), "nothing to reset");
        assert_eq!(p("not-determined", "none", None).button(), None);
        assert_eq!(p("restricted", "none", None).button(), None);
        assert_eq!(p("not-determined", "", None).button(), Some(PermissionButton::Ask), "an older server");
        assert_eq!(p("denied", "", None).button(), Some(PermissionButton::Settings));
        assert_eq!(p("denied", "", None).title(), "Camera access: denied");
    }

    #[test]
    fn before_the_first_answer_the_pane_says_it_is_loading() {
        let rt = runtime(|s| {
            scene(s);
            s.debug.camera = Model::default();
        });
        assert!(rt.find("camera-loading").is_some() && rt.find("camera-link-back").is_some());
        assert!(rt.find("camera-sources").is_none());
    }

    /// A listing that fails shows its error with Retry, never "Loading cameras…" for good; a
    /// failed links read says so too, and an answer clears each.
    #[test]
    fn a_failed_listing_says_so_and_can_be_retried() {
        let mut rt = runtime(|s| {
            scene(s);
            s.debug.camera = Model::default();
            s.debug.camera.sources_error = Some("AVFoundation isn't available".into());
        });
        assert!(rt.find("camera-loading").is_none(), "not loading any more");
        assert!(rt.find("camera-sources-failed").is_some(), "the error is shown");
        press(&mut rt, "camera-retry");
        assert_eq!(queued(&mut rt), [Action::Debug(DebugAction::Camera(Op::Retry))]);
        let mut m = model("authorized");
        m.links_error = Some("the emulator's console isn't answering".into());
        m.sources_error = Some("timed out".into());
        m.set_sources(&catalog("authorized"));
        assert!(m.sources_error.is_none() && m.links_error.is_some(), "a listing clears its own error");
        m.set_links(&link_rows(), "A1");
        assert!(m.links_error.is_none());
        // A loaded catalog stays under a later failure of the refresh.
        let rt = runtime(|s| {
            scene(s);
            s.debug.camera.links_error = Some("console down".into());
        });
        assert!(rt.find("camera-links-failed").is_some() && rt.find("camera-retry").is_some() && rt.find("camera-sources").is_some());
    }

    /// A refresh lists on opening, then every few seconds, and stops with the pane.
    #[test]
    fn the_refresh_lists_on_opening_then_every_few_seconds() {
        let mut m = Model::default();
        assert!(m.refresh_due(10.0), "opening lists");
        assert!(!m.refresh_due(10.0 + REFRESH - 0.1));
        assert!(m.refresh_due(10.0 + REFRESH));
        assert!((m.next_refresh_in(10.0 + REFRESH) - REFRESH).abs() < 1e-9);
        m.set_visible(false);
        assert!(m.refresh_due(100.0), "after being hidden it lists afresh");
    }

    // ----- the pane's visibility ----------------------------------------------------------------

    /// Capture runs only while the Camera pane is the one on screen in a visible window with a
    /// device: another pane, a closed sidebar (no pane), a hidden or minimized window and no
    /// device each release every camera, on every poll, with or without a device.
    #[test]
    fn captures_stop_whenever_the_pane_cannot_be_seen() {
        use crate::debug::{Debug, DebugAction};
        let (previews, counts, _) = started();
        let mut d = Debug::default();
        d.camera.previews = previews;
        d.camera.set_sources(&catalog("authorized"));
        d.camera.set_links(&link_rows(), "A1");
        let released = |counts: &Counts, want_opened: usize| {
            wait_until("every capture released", || {
                counts.opened.load(Ordering::SeqCst) >= want_opened
                    && counts.dropped.load(Ordering::SeqCst) == counts.opened.load(Ordering::SeqCst)
            });
        };
        // Back on screen: both linked sources open again.
        let reopen = |d: &mut Debug, counts: &Counts, opened: usize| {
            d.camera_tick(Some("A1"), true);
            wait_until("reopened", || counts.opened.load(Ordering::SeqCst) >= opened + 2);
            counts.opened.load(Ordering::SeqCst)
        };
        // Another pane on screen: nothing opens, whatever else is true.
        d.pane = Some(PaneId::Tools);
        d.camera_tick(Some("A1"), true);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(counts.opened.load(Ordering::SeqCst), 0, "another pane captures nothing");
        // The Camera pane on screen: the device's linked sources are captured.
        d.perform("A1", DebugAction::Showing(Some(PaneId::Camera)));
        d.camera_tick(Some("A1"), true);
        wait_until("the previews", || counts.opened.load(Ordering::SeqCst) >= 2 && d.camera.previews.has_frame("webcam:obs"));
        let opened = counts.opened.load(Ordering::SeqCst);
        // No device on the stage (it stopped, or the selection moved to one that isn't running).
        d.camera_tick(None, true);
        released(&counts, opened);
        let opened = reopen(&mut d, &counts, opened);
        // A hidden or minimized window.
        d.camera_tick(Some("A1"), false);
        released(&counts, opened);
        let opened = reopen(&mut d, &counts, opened);
        // Another pane chosen, or the sidebar closed: `Showing` says so before the next tick.
        d.perform("A1", DebugAction::Showing(Some(PaneId::Logs)));
        released(&counts, opened);
        d.camera_tick(Some("A1"), true);
        d.perform("A1", DebugAction::Showing(Some(PaneId::Camera)));
        let opened = reopen(&mut d, &counts, opened);
        d.perform("A1", DebugAction::Showing(None));
        released(&counts, opened);
        d.camera_tick(Some("A1"), true);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(counts.opened.load(Ordering::SeqCst), opened, "a closed sidebar captures nothing");
    }

    /// The Debug step (`camera_tick`) turns the pane's visibility on only for the Camera pane in
    /// a visible window with a device, and off in every other case.
    #[test]
    fn a_tick_shows_the_pane_only_when_it_could_be_seen() {
        let mut d = crate::debug::Debug::default();
        d.camera_tick(Some("A1"), true);
        assert!(!d.camera.showing(), "another pane is on screen");
        d.pane = Some(PaneId::Camera);
        d.camera_tick(Some("A1"), true);
        assert!(d.camera.showing());
        d.camera_tick(Some("A1"), false);
        assert!(!d.camera.showing(), "the window is hidden");
        d.camera_tick(Some("A1"), true);
        d.camera_tick(None, true);
        assert!(!d.camera.showing(), "no device");
        d.camera_tick(Some("A1"), true);
        d.set_pane(Some(PaneId::Logs));
        assert!(!d.camera.showing(), "another pane chosen");
        // The Camera sources page shows with or without a device, only in a visible window.
        d.page = Some(PaneId::CameraSources);
        d.camera_tick(None, true);
        assert!(d.camera.page_showing() && !d.camera.showing(), "the page needs no device");
        d.camera_tick(None, false);
        assert!(!d.camera.page_showing(), "the window is hidden");
        d.camera_tick(None, true);
        d.set_page(None);
        assert!(!d.camera.page_showing(), "the page closed");
        // Its tab, where a layout has no page.
        d.set_pane(Some(PaneId::CameraSources));
        d.camera_tick(None, true);
        assert!(d.camera.page_showing());
        d.set_pane(Some(PaneId::Tools));
        assert!(!d.camera.page_showing(), "another tab chosen");
    }

    /// `camera_links` with no device: every device's rows, each with its device; which cameras
    /// use a source, in the page's words, by the devices' names.
    #[test]
    fn the_page_says_which_devices_use_each_source() {
        let mut m = model("authorized");
        m.set_all_links(&link_rows());
        assert_eq!(m.all_links.len(), 3);
        assert_eq!(m.used_across("webcam:obs"), [("A1", "Back")]);
        assert_eq!(m.used_across("pattern:testcard"), [("B2", "Back")]);
        let name = |d: &str| if d == "A1" { "iPhone 17".to_owned() } else { d.to_owned() };
        assert_eq!(used_line(&m, "webcam:cam0", name), "iPhone 17 (Front)");
        assert_eq!(used_line(&m, "qr:hello", name), "No device uses it");
        // A camera that is off uses nothing; a row naming no device is left out.
        m.set_all_links(&json!([
            {"device": "A1", "facing": "back", "source": "qr:hello", "state": "off"},
            {"facing": "front", "source": "qr:hello", "state": "linked"}
        ]));
        assert_eq!(m.all_links.len(), 1);
        assert!(m.used_across("qr:hello").is_empty());
    }

    /// `placed-camera-sources`: the page in the stage's place holds the host's side (thumbnails,
    /// which devices use each source); the inspector's Camera pane beside it holds the device's
    /// (links and the list to link from, no thumbnails), on both platforms' devices.
    #[test]
    fn the_page_holds_the_catalog_and_the_pane_the_devices_links() {
        let mut rt = runtime(page_scene);
        // The five pages fold under a disclosure (Failures, #3495): unfold it to see the entry.
        rt.update(|s, _| s.layouts.pages_open = true);
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.find("fleet-page-title").is_some() && rt.find("panel-camera-sources").is_some(), "the page");
        assert!(rt.find("camera-sources-toggle").is_some(), "its entry in the left pane's bottom group");
        assert!(rt.find("sidebar-tab-camera-sources").is_none(), "not an inspector tab under `placed`");
        assert!(rt.find("panel-camera").is_some() && rt.find("camera-link-back").is_some(), "the device's pane beside it");
        let all = rt.elements();
        let text = |key: &str| all.iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.text.clone());
        let name = |udid: &str| rt.state.devices.iter().find(|d| d.udid == udid).map(crate::list::display_name).expect("a demo device");
        assert_eq!(text("camera-used:pattern:testcard"), Some(format!("{} (Back)", name("pixel_9"))), "another device's camera, by name");
        assert_eq!(text(&format!("camera-used:{OBS}")), Some(format!("{} (Back)", name("A1"))));
        assert_eq!(text("camera-used:qr:hello").as_deref(), Some("No device uses it"));
        let page = all.iter().find(|e| e.key.as_deref() == Some("panel-camera-sources")).expect("page").rect;
        let pane = all.iter().find(|e| e.key.as_deref() == Some("panel-camera")).expect("pane").rect;
        assert!(page[0] + page[2] <= pane[0] + 0.5, "the page is left of the inspector: {page:?} {pane:?}");
        // The page's thumbnails are 155 points wide; the pane's handles are small.
        let thumbs: Vec<_> = all.iter().filter(|e| e.key.as_deref() == Some(&thumb_key("pattern:testcard"))).map(|e| e.rect).collect();
        assert_eq!(thumbs.len(), 2, "one on the page, one handle in the pane");
        assert!(thumbs.iter().any(|r| r[2] > 100.0) && thumbs.iter().any(|r| r[2] < 30.0), "{thumbs:?}");
        // The page asks for every thumbnail; the pane only for its links.
        let m = &rt.state.debug.camera;
        assert_eq!(m.wants(false, true).len(), m.sources.len());
    }

    /// The pane's "All sources" button opens the page, in the default layout and under `placed`;
    /// the inspector keeps the device's Camera pane.
    #[test]
    fn the_pane_opens_the_page() {
        for layout in [crate::layouts::Layout::default(), crate::layouts::Layout::Placed] {
            let mut rt = runtime(scene);
            rt.update(|s, _| s.layout = layout);
            rt.frame(1.0 / 60.0);
            press(&mut rt, "camera-open-sources");
            assert_eq!(rt.state.layouts.page, Some(PaneId::CameraSources), "{layout:?}");
            assert_eq!(rt.state.prefs.current.pane, Some(PaneId::Camera), "{layout:?}");
            rt.frame(1.0 / 60.0);
            assert!(rt.find("panel-camera-sources").is_some() && rt.find("panel-camera").is_some(), "{layout:?}: both, side by side");
        }
    }

    #[test]
    fn the_demo_scenes_draw_their_previews() {
        let rt = runtime(scene);
        let m = &rt.state.debug.camera;
        assert!(m.sources.iter().all(|s| m.previews.has_frame(&s.id)), "every thumbnail has a frame");
    }
}
