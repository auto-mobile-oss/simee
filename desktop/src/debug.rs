//! The right panel and the canvas's streams (#641). The panel, on iOS and Android alike, has the
//! device's summary, the toggles for the two streams the canvas can show beside the device
//! ([`crate::split`]: Logs and Network requests), and its sections: Device (iOS's controls,
//! Android's tools), Network (shaping, traffic totals and sockets), Storage and Processes. The
//! streams' data loads here too: the log, and the sockets and proxied connections the Network
//! requests stream ([`crate::requests`]) is built from. Every operation goes through the same API
//! methods the unix socket serves, run on a worker thread so the UI never waits on the device or
//! host tools.

use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, El, Icon, ScrollSpec, col, el, icon, row, text};
use serde_json::{Value, json};
use sim_api::{Session, call_method};
use sim_core::debug::{CA_OPTIONS, CONTENT_SIZES};
use sim_debug::net::{Connection, Traffic};
use sim_debug::process::Process;
use sim_debug::storage::App;

use crate::icons;
use crate::split::View;
use crate::{Action, State};

/// The panel's sections.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Tab {
    /// iOS's controls; Android's tools and the log's last lines.
    #[default]
    Device,
    /// Shaping, traffic totals and the socket list.
    Network,
    /// App containers.
    Storage,
    Processes,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Device, Tab::Network, Tab::Storage, Tab::Processes];

    /// Its name in the settings (`last_tab`) and in element keys.
    pub fn id(self) -> &'static str {
        match self {
            Tab::Device => "device",
            Tab::Network => "network",
            Tab::Storage => "storage",
            Tab::Processes => "processes",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Tab::Device => "Device",
            Tab::Network => "Network",
            Tab::Storage => "Storage",
            Tab::Processes => "Processes",
        }
    }

    fn icon(self) -> &'static Icon {
        match self {
            Tab::Device => &icons::ISLAND,
            Tab::Network => &icons::GLOBE,
            Tab::Storage => &icons::FOLDER,
            Tab::Processes => &icons::CPU,
        }
    }
}

/// What a finished job updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    CaState,
    /// `audio_state`: Android's mute is read from the device.
    Audio,
    Processes,
    Connections,
    Traffic,
    Containers,
    Logs,
    NetState,
    Flows,
    /// One proxied request's bodies (`network_flows {seq}`), for the row selected.
    Bodies(u64),
    RecordStarted,
    /// A command; the label goes to the status line.
    Done(&'static str),
}

/// A panel interaction, queued by handlers and performed in `poll`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DebugAction {
    /// The panel's section.
    Tab(Tab),
    /// The stream in front of the canvas's split, or none: its listing loads.
    Stream(Option<View>),
    Reload,
    /// Calls an API method for the selected device, then reloads `then` if given.
    Api {
        label: &'static str,
        method: &'static str,
        params: Value,
        then: Option<Tag>,
    },
    ToggleOverlay(u32),
    ToggleContrast,
    ToggleHardwareKeyboard,
    ToggleIsland,
    ToggleMute,
    ToggleRecording,
    TextSize(i32),
    Logs(&'static str),
    Reveal(String),
}

/// Everything the panel shows.
#[derive(Default)]
pub struct Debug {
    /// The panel's section, whose listing loads with it.
    pub tab: Tab,
    /// The stream in front of the canvas's split, whose listing loads too.
    pub stream: Option<View>,
    /// The Network requests stream's rows ([`crate::requests`]).
    pub requests: crate::requests::Stream,
    /// When the Network requests stream next lists, in the window's clock.
    next_stream: f64,
    /// `connections` listings submitted and not yet back: the stream asks for no more meanwhile.
    sockets_pending: usize,
    /// The device the listings are for, and whether it's an Android device: Android has no
    /// overlays and no `logs` (its log is the guest's console and logcat), and its shaping and
    /// storage rows have no proxy, push or Finder.
    pub for_udid: Option<String>,
    pub android: bool,
    pub overlays: Vec<(u32, bool)>,
    pub contrast: bool,
    pub hardware_keyboard: bool,
    pub island_hidden: bool,
    pub muted: bool,
    /// The running recording's capture id and file.
    pub recording: Option<(String, String)>,
    pub text_size: i32,
    pub processes: Vec<Process>,
    pub connections: Vec<Connection>,
    pub traffic: Vec<Traffic>,
    pub containers: Vec<App>,
    pub logs: Vec<String>,
    /// `network_state`: profile, proxy port, injection.
    pub net_state: Value,
    pub flows: Vec<sim_netshape::proxy::Flow>,
    pub busy: usize,
    /// Each device's contrast, keyboard and mute switches as last set from here, for the devices
    /// the panel has moved away from (the window holds one device's at a time in the fields).
    toggles: Vec<(String, [bool; 3])>,
    pub data_path: Option<String>,
    worker: Option<Worker>,
    /// The number the next submitted job gets; results are applied in this order per tag.
    seq: u64,
    /// Per tag, the number of the newest result applied: an older one finishing later (a slow
    /// listing that started before a command's quick reload) is dropped, never shown.
    applied: Vec<(Tag, u64)>,
}

/// Finished jobs waiting for `poll`, with the number each was submitted under.
type Results = Arc<Mutex<Vec<(Tag, u64, String, Result<Value, String>)>>>;

type Jobs = mpsc::Sender<(Tag, u64, &'static str, Value)>;

/// Two lanes, each a thread with its own API session, so a slow listing (container sizes,
/// `nettop`, a log query) never holds up a toggle: commands and the reloads that must follow
/// them go on `quick`, the tabs' listings on `slow`. Each lane keeps its own order.
struct Worker {
    quick: Jobs,
    slow: Jobs,
    results: Results,
}

/// Which lane a job goes on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    Quick,
    Slow,
}

impl Tag {
    /// Commands (and the cheap overlay state) are quick; listings are slow.
    fn lane(self) -> Lane {
        match self {
            Tag::CaState | Tag::Audio | Tag::RecordStarted | Tag::Done(_) | Tag::Bodies(_) => Lane::Quick,
            Tag::Processes | Tag::Connections | Tag::Traffic | Tag::Containers | Tag::Logs | Tag::NetState | Tag::Flows => Lane::Slow,
        }
    }
}

type Call = fn(&mut Session, &str, &Value) -> Result<Value, String>;

fn spawn_lane(name: &str, call: Call, results: Results, waker: rune::Waker) -> Option<Jobs> {
    let (tx, rx) = mpsc::channel::<(Tag, u64, &'static str, Value)>();
    let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
        let mut session = Session::default();
        for (tag, seq, method, params) in rx {
            let device = params["device"].as_str().unwrap_or_default().to_owned();
            let result = call(&mut session, method, &params);
            if let Ok(mut r) = results.lock() {
                r.push((tag, seq, device, result));
            }
            waker();
        }
    });
    spawned.ok().map(|_| tx)
}

impl Debug {
    /// Starts the worker threads (not in headless scenes).
    pub fn start(&mut self, waker: rune::Waker) {
        self.start_with(waker, call_method);
    }

    fn start_with(&mut self, waker: rune::Waker, call: Call) {
        self.requests.connect_images(waker.clone());
        let results: Results = Arc::default();
        let quick = spawn_lane("simee-debug", call, results.clone(), waker.clone());
        let slow = spawn_lane("simee-debug-lists", call, results.clone(), waker);
        if let (Some(quick), Some(slow)) = (quick, slow) {
            self.worker = Some(Worker { quick, slow, results });
            self.text_size = 3;
            self.requests.utc_offset = crate::requests::host_utc_offset();
        }
    }

    fn submit(&mut self, udid: &str, tag: Tag, method: &'static str, params: Value) {
        self.submit_on(tag.lane(), udid, tag, method, params);
    }

    fn submit_on(&mut self, lane: Lane, udid: &str, tag: Tag, method: &'static str, mut params: Value) {
        let Some(w) = &self.worker else { return };
        params["device"] = json!(udid);
        let jobs = if lane == Lane::Quick { &w.quick } else { &w.slow };
        self.seq += 1;
        if jobs.send((tag, self.seq, method, params)).is_ok() {
            self.busy += 1;
            if tag == Tag::Connections {
                self.sockets_pending += 1;
            }
        }
    }

    /// Whether a result of `tag` submitted as `seq` is newer than the last one applied (and, if
    /// so, records it as applied). Commands' own results are always reported.
    fn newest(&mut self, tag: Tag, seq: u64) -> bool {
        if matches!(tag, Tag::Done(_)) {
            return true;
        }
        match self.applied.iter_mut().find(|(t, _)| *t == tag) {
            Some((_, last)) if *last > seq => false,
            Some((_, last)) => {
                *last = seq;
                true
            }
            None => {
                self.applied.push((tag, seq));
                true
            }
        }
    }

    /// Points the listings at `udid` (`android` or not): another device's are cleared, so the
    /// views never show one device's rows under another's name.
    pub fn aim(&mut self, udid: &str, android: bool) {
        if self.for_udid.as_deref() != Some(udid) {
            if let Some(old) = self.for_udid.replace(udid.to_owned()) {
                let now = [self.contrast, self.hardware_keyboard, self.muted];
                match self.toggles.iter_mut().find(|(u, _)| *u == old) {
                    Some((_, t)) => *t = now,
                    None => self.toggles.push((old, now)),
                }
            }
            let [contrast, keyboard, muted] = self.toggles.iter().find(|(u, _)| u == udid).map_or([false; 3], |(_, t)| *t);
            (self.contrast, self.hardware_keyboard, self.muted) = (contrast, keyboard, muted);
            self.processes.clear();
            self.connections.clear();
            self.traffic.clear();
            self.containers.clear();
            self.logs.clear();
            self.flows.clear();
            self.requests.clear();
            self.net_state = Value::Null;
        }
        self.android = android;
    }

    /// Loads what the panel and the canvas show: the panel's switches and section, and the
    /// stream in front.
    pub fn reload(&mut self, udid: &str) {
        let sockets = self.reload_panel(udid);
        self.reload_stream(udid, sockets);
    }

    /// The panel's switches (iOS's overlays, Android's mute) and its section's listing; returns
    /// whether that asked for the sockets.
    fn reload_panel(&mut self, udid: &str) -> bool {
        if !self.android {
            self.submit(udid, Tag::CaState, "ca_debug_state", json!({}));
        } else {
            self.submit(udid, Tag::Audio, "audio_state", json!({}));
        }
        match self.tab {
            Tab::Device => false,
            Tab::Network => {
                self.submit(udid, Tag::NetState, "network_state", json!({}));
                self.submit(udid, Tag::Connections, "connections", json!({}));
                self.submit(udid, Tag::Traffic, "traffic", json!({}));
                true
            }
            Tab::Storage => {
                self.submit(udid, Tag::Containers, "containers", json!({"sizes": true}));
                false
            }
            Tab::Processes => {
                self.submit(udid, Tag::Processes, "processes", json!({}));
                false
            }
        }
    }

    /// The stream in front's listing: iOS's log (Android's is the guest's console and logcat,
    /// which the scan reads), or the Network requests stream's sockets and, on iOS, the shaping
    /// proxy's log. `sockets`: already asked for.
    fn reload_stream(&mut self, udid: &str, sockets: bool) {
        match self.stream {
            None => {}
            Some(View::Logs) if self.android => {}
            Some(View::Logs) => self.submit(udid, Tag::Logs, "logs", json!({"last": "30s"})),
            Some(View::Network) => {
                // Both platforms: the device's proxy (iOS's shaping proxy; on Android the one
                // Inspect HTTPS starts). With none, the listing fails and lists nothing.
                // `reveal`: the person at the desktop sees their own app's headers as sent (an
                // MCP agent's listing has credentials redacted unless confirmed).
                self.submit(udid, Tag::Flows, "network_flows", json!({"reveal": true}));
                if !sockets {
                    self.submit(udid, Tag::Connections, "connections", json!({}));
                }
            }
        }
    }

    /// While the Network requests stream is in front: whether its next listing is due at `now`
    /// (and, if so, asks for it); returns the seconds until the next one, for the window's wake.
    /// A listing still running holds the next one back. `None`: nothing streams.
    pub fn stream_due(&mut self, udid: &str, now: f64) -> Option<f64> {
        if self.stream != Some(View::Network) || self.worker.is_none() {
            return None;
        }
        // A selected request's bodies, as soon as it is selected.
        if let Some(seq) = self.requests.take_body_request() {
            self.submit(udid, Tag::Bodies(seq), "network_flows", json!({"seq": seq, "reveal": true}));
        }
        if now >= self.next_stream {
            if self.sockets_pending == 0 {
                self.reload_stream(udid, false);
            }
            self.next_stream = now + crate::requests::INTERVAL;
        }
        Some((self.next_stream - now).max(0.0))
    }

    /// Performs one panel action; returns a status line for actions that finish immediately.
    pub fn perform(&mut self, udid: &str, action: DebugAction) -> Option<String> {
        match action {
            DebugAction::Tab(tab) => {
                self.tab = tab;
                self.reload_panel(udid);
            }
            DebugAction::Stream(view) => {
                self.stream = view;
                self.reload_stream(udid, false);
            }
            DebugAction::Reload => self.reload(udid),
            DebugAction::Api { label, method, params, then } => {
                self.submit(udid, Tag::Done(label), method, params);
                if let Some(tag) = then {
                    let (method, params) = match tag {
                        Tag::Containers => ("containers", json!({"sizes": true})),
                        Tag::Processes => ("processes", json!({})),
                        Tag::NetState => ("network_state", json!({})),
                        _ => ("ca_debug_state", json!({})),
                    };
                    // Behind the command it reloads after, on the same lane.
                    self.submit_on(Lane::Quick, udid, tag, method, params);
                }
            }
            DebugAction::ToggleOverlay(id) => {
                let on = !self.overlays.iter().any(|&(i, on)| i == id && on);
                self.submit(udid, Tag::Done("overlay"), "ca_debug", json!({"option": id.to_string(), "on": on}));
                self.submit(udid, Tag::CaState, "ca_debug_state", json!({}));
            }
            DebugAction::ToggleContrast => {
                self.contrast = !self.contrast;
                self.submit(udid, Tag::Done("contrast"), "increase_contrast", json!({"on": self.contrast}));
            }
            DebugAction::ToggleHardwareKeyboard => {
                self.hardware_keyboard = !self.hardware_keyboard;
                self.submit(udid, Tag::Done("hardware keyboard"), "hardware_keyboard", json!({"on": self.hardware_keyboard}));
            }
            DebugAction::ToggleIsland => {
                self.island_hidden = !self.island_hidden;
                self.submit(udid, Tag::Done("dynamic island"), "dynamic_island", json!({"suppressed": self.island_hidden}));
            }
            DebugAction::ToggleMute => {
                self.muted = !self.muted;
                self.submit(udid, Tag::Done("audio mute"), "audio_mute", json!({"on": self.muted}));
            }
            DebugAction::ToggleRecording => match self.recording.take() {
                Some((id, _)) => self.submit(udid, Tag::Done("recording saved"), "audio_capture_stop", json!({"capture_id": id})),
                None => {
                    let dir = std::env::var("HOME").map(|h| format!("{h}/Desktop")).unwrap_or_else(|_| "/tmp".into());
                    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                    let path = format!("{dir}/simee-audio-{secs}.wav");
                    self.recording = Some((String::new(), path.clone()));
                    self.submit(udid, Tag::RecordStarted, "audio_capture_start", json!({"path": path}));
                }
            },
            DebugAction::TextSize(delta) => {
                self.text_size = (self.text_size + delta).clamp(0, CONTENT_SIZES.len() as i32 - 1);
                self.submit(udid, Tag::Done("text size"), "content_size", json!({"size": self.text_size.to_string()}));
            }
            DebugAction::Logs(last) => self.submit(udid, Tag::Logs, "logs", json!({"last": last})),
            DebugAction::Reveal(rel) => {
                let Some(root) = &self.data_path else { return Some("device path unknown".into()) };
                let path = format!("{root}/{rel}");
                // Finder can take a while to answer: don't wait for it (a thread reaps the child).
                return Some(match std::process::Command::new("/usr/bin/open").arg("-R").arg(&path).spawn() {
                    Ok(mut child) => {
                        std::thread::spawn(move || child.wait());
                        format!("revealing {path}")
                    }
                    Err(_) => format!("could not reveal {path}"),
                });
            }
        }
        None
    }

    /// Applies finished jobs; returns a status line for the last command, if any.
    pub fn drain(&mut self) -> (bool, Option<String>) {
        let Some(w) = &self.worker else { return (false, None) };
        let mut done: Vec<_> = w.results.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default();
        // Two lanes finish out of order: apply in submission order, and skip what a newer result
        // of the same tag has already replaced.
        done.sort_by_key(|&(_, seq, _, _)| seq);
        let mut status = None;
        let changed = !done.is_empty();
        for (tag, seq, device, result) in done {
            self.busy = self.busy.saturating_sub(1);
            if tag == Tag::Connections {
                self.sockets_pending = self.sockets_pending.saturating_sub(1);
            }
            // A listing asked for another device (the selection moved while it ran) would show
            // its rows, and put their pids and paths behind this device's buttons.
            if !matches!(tag, Tag::Done(_)) && self.for_udid.as_deref().is_some_and(|u| u != device) {
                continue;
            }
            if !self.newest(tag, seq) {
                continue;
            }
            let value = match result {
                Ok(v) => v,
                // No proxy running just means no flows to show.
                Err(_) if tag == Tag::Flows => {
                    self.flows.clear();
                    continue;
                }
                Err(e) if matches!(tag, Tag::Bodies(_)) => {
                    if let Tag::Bodies(seq) = tag {
                        self.requests.attach_bodies(seq, Err(e));
                    }
                    continue;
                }
                // The Network requests stream says so itself, with Retry.
                Err(e) if tag == Tag::Connections && self.stream == Some(View::Network) => {
                    self.requests.error = Some(e);
                    continue;
                }
                Err(e) => {
                    status = Some(format!("{tag:?}: {e}"));
                    continue;
                }
            };
            match tag {
                Tag::CaState => {
                    self.overlays = value
                        .as_array()
                        .map(|a| a.iter().filter_map(|o| Some((o["id"].as_u64()? as u32, o["on"].as_bool()?))).collect())
                        .unwrap_or_default();
                }
                Tag::Audio => {
                    if let Some(m) = value["muted"].as_bool() {
                        self.muted = m;
                    }
                }
                Tag::Processes => self.processes = parse(value),
                Tag::Connections => {
                    self.connections = crate::requests::lenient_rows(value);
                    self.requests.error = None;
                    self.requests.merge_sockets(&self.connections, crate::requests::now_ms());
                }
                Tag::Traffic => self.traffic = crate::requests::lenient_rows(value),
                Tag::Containers => self.containers = parse(value),
                Tag::Logs => {
                    let lines: Vec<String> = parse(value);
                    self.logs = lines.into_iter().rev().take(300).collect::<Vec<_>>().into_iter().rev().collect();
                }
                Tag::NetState => self.net_state = value,
                Tag::RecordStarted => {
                    if let (Some((id, path)), Some(cid)) = (self.recording.as_mut(), value["capture_id"].as_str()) {
                        *id = cid.to_owned();
                        status = Some(format!("recording to {path}"));
                    }
                }
                Tag::Flows => {
                    self.flows = parse(value);
                    self.requests.merge_flows(&self.flows);
                }
                Tag::Bodies(seq) => {
                    let flows: Vec<sim_netshape::proxy::Flow> = parse(value);
                    self.requests.attach_bodies(seq, Ok(flows.first()));
                }
                Tag::Done(label) => status = Some(format!("{label}: done")),
            }
        }
        (changed, status)
    }
}

fn parse<T: serde::de::DeserializeOwned + Default>(v: Value) -> T {
    serde_json::from_value(v).unwrap_or_default()
}

// ----- view -------------------------------------------------------------------------------------

/// A window whose presses queue [`Action`]s for its poll: the main window and each pop-out.
pub trait Queue: 'static {
    fn queue(&mut self, a: Action);
}

/// A press that queues `a` for `poll`, which Rune runs again after the press's handlers.
pub fn act<S: Queue>(a: DebugAction) -> impl Fn(&mut S) + 'static {
    move |s: &mut S| s.queue(Action::Debug(a.clone()))
}

pub fn api(label: &'static str, method: &'static str, params: Value) -> DebugAction {
    DebugAction::Api { label, method, params, then: None }
}

/// The status bar `status_bar` sets from the panel: 9:41, full bars, charged.
pub fn demo_status_bar() -> DebugAction {
    api(
        "status bar",
        "status_bar",
        json!({"time": "9:41", "data_network": "5g", "cellular_mode": "active", "cellular_bars": 4, "wifi_mode": "active", "wifi_bars": 3, "battery_state": "charged", "battery_level": 100}),
    )
}

/// A button with an icon and an optional label. `key` makes it findable in tests.
pub fn icon_button<S: 'static>(
    key: impl Into<String>,
    glyph: &'static Icon,
    label: &str,
    show_label: bool,
    t: Theme,
    on: impl Fn(&mut S) + 'static,
) -> El {
    let mut b = row()
        .key(key.into())
        .role("button")
        .label(label.to_string())
        .h(28.0)
        .px(if show_label { 10.0 } else { 7.0 })
        .gap(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .on_press(on)
        .child(icon(glyph, 15.0).color(t.text));
    if show_label {
        b = b.child(text(label.to_string()).font(type_::LABEL).color(t.text));
    }
    b
}

fn switch(on: bool, t: Theme) -> El {
    let knob = el().size(14.0, 14.0).radius(7.0).fill(Color::WHITE);
    let mut track = row().w(30.0).h(18.0).padding(2.0).radius(9.0).fill(if on { tok::accent(0, true) } else { t.control_off });
    if on {
        track = track.child(el().grow(1.0));
    }
    track.child(knob)
}

fn toggle_row(key: impl Into<String>, glyph: &'static Icon, label: &str, on: bool, t: Theme, a: DebugAction) -> El {
    row()
        .key(key.into())
        .role("switch")
        .label(label.to_string())
        .w_full()
        .h(30.0)
        .gap(8.0)
        .center_y()
        .on_press(act::<State>(a))
        .child(icon(glyph, 15.0).color(t.text_secondary))
        .child(text(label.to_string()).font(type_::BODY).color(t.text).grow(1.0).truncate())
        .child(switch(on, t))
}

fn section(title: &str, t: Theme) -> El {
    text(title.to_string()).font(type_::SECTION).color(t.text_secondary).padding(2.0)
}

/// Buttons in rows of three, so a group never overflows the panel.
fn wrap_row(children: Vec<El>) -> El {
    let mut rows = col().w_full().gap(6.0);
    let mut it = children.into_iter().peekable();
    while it.peek().is_some() {
        let mut r = row().gap(6.0);
        for c in it.by_ref().take(3) {
            r = r.child(c);
        }
        rows = rows.child(r);
    }
    rows
}

/// The iOS panel's controls: overlays, accessibility, hardware, audio, biometrics, the status bar
/// and location.
fn device_tab(s: &State, t: Theme) -> El {
    let d = &s.debug;
    let mut c = col().w_full().gap(6.0).child(section("RENDER OVERLAYS", t));
    for (id, key, label) in CA_OPTIONS {
        let on = d.overlays.iter().any(|&(i, on)| i == *id && on);
        c = c.child(toggle_row(format!("overlay-{key}"), &icons::LAYERS, label, on, t, DebugAction::ToggleOverlay(*id)));
    }
    let size_label = CONTENT_SIZES.get(d.text_size as usize).copied().unwrap_or("large").replace('-', " ");
    c = c
        .child(section("ACCESSIBILITY", t))
        .child(toggle_row("toggle-contrast", &icons::CONTRAST, "Increase contrast", d.contrast, t, DebugAction::ToggleContrast))
        .child(
            row()
                .w_full()
                .h(30.0)
                .gap(8.0)
                .center_y()
                .child(icon(&icons::TEXT_SIZE, 15.0).color(t.text_secondary))
                .child(text(format!("Text size: {size_label}")).key("text-size-label").font(type_::BODY).color(t.text).grow(1.0).truncate())
                .child(icon_button("text-smaller", &icons::MINUS, "Smaller text", false, t, act::<State>(DebugAction::TextSize(-1))))
                .child(icon_button("text-larger", &icons::PLUS, "Larger text", false, t, act::<State>(DebugAction::TextSize(1)))),
        )
        .child(section("HARDWARE", t))
        .child(toggle_row(
            "toggle-keyboard",
            &icons::KEYBOARD,
            "Hardware keyboard",
            d.hardware_keyboard,
            t,
            DebugAction::ToggleHardwareKeyboard,
        ))
        .child(toggle_row("toggle-island", &icons::ISLAND, "Hide Dynamic Island", d.island_hidden, t, DebugAction::ToggleIsland))
        .child(wrap_row(vec![
            icon_button(
                "memory-warning",
                &icons::ALERT,
                "Memory warning",
                true,
                t,
                act::<State>(api("memory warning", "memory_warning", json!({}))),
            ),
            icon_button(
                "reset-keychain",
                &icons::KEY,
                "Reset keychain",
                true,
                t,
                act::<State>(api("reset keychain", "reset_keychain", json!({}))),
            ),
        ]))
        .child(section("AUDIO", t))
        .child(toggle_row("toggle-mute", &icons::SPEAKER_OFF, "Mute this device on the host", d.muted, t, DebugAction::ToggleMute))
        .child(toggle_row(
            "toggle-record",
            &icons::RECORD,
            "Record device audio (WAV on Desktop)",
            d.recording.is_some(),
            t,
            DebugAction::ToggleRecording,
        ))
        .child(section("BIOMETRICS", t))
        .child(wrap_row(vec![
            icon_button(
                "bio-enroll",
                &icons::FACE,
                "Enroll",
                true,
                t,
                act::<State>(api("enroll", "biometric", json!({"action": "enroll"}))),
            ),
            icon_button(
                "bio-unenroll",
                &icons::CLOSE,
                "Unenroll",
                true,
                t,
                act::<State>(api("unenroll", "biometric", json!({"action": "unenroll"}))),
            ),
            icon_button(
                "bio-face-match",
                &icons::FACE,
                "Face match",
                true,
                t,
                act::<State>(api("face match", "biometric", json!({"action": "match", "face": true}))),
            ),
            icon_button(
                "bio-face-nomatch",
                &icons::FACE,
                "Face no match",
                true,
                t,
                act::<State>(api("face no match", "biometric", json!({"action": "nomatch", "face": true}))),
            ),
            icon_button(
                "bio-touch-match",
                &icons::FINGERPRINT,
                "Touch match",
                true,
                t,
                act::<State>(api("touch match", "biometric", json!({"action": "match", "face": false}))),
            ),
        ]))
        .child(section("STATUS BAR", t))
        .child(wrap_row(vec![
            icon_button("status-demo", &icons::SIGNAL, "Demo (9:41)", true, t, act::<State>(demo_status_bar())),
            icon_button(
                "status-clear",
                &icons::CLOSE,
                "Clear",
                true,
                t,
                act::<State>(api("clear status bar", "clear_status_bar", json!({}))),
            ),
        ]))
        .child(section("LOCATION", t))
        .child(wrap_row(
            [("Cupertino", 37.3349, -122.009), ("London", 51.5074, -0.1278), ("Tokyo", 35.6762, 139.6503)]
                .into_iter()
                .map(|(name, lat, lon)| {
                    icon_button(
                        format!("location-{}", name.to_lowercase()),
                        &icons::PIN,
                        name,
                        true,
                        t,
                        act::<State>(api("location", "location", json!({"latitude": lat, "longitude": lon}))),
                    )
                })
                .collect(),
        ));
    c
}

fn mono_row(key: String, cells: Vec<(String, f32)>, t: Theme, trailing: Option<El>) -> El {
    let mut r = row().key(key).w_full().h(24.0).gap(6.0).center_y();
    for (i, (value, w)) in cells.into_iter().enumerate() {
        let cell = text(value).font(type_::MONO_CAPTION).color(if i == 0 { t.text } else { t.text_secondary }).truncate();
        r = r.child(if w == 0.0 { cell.grow(1.0).min_w(0.0) } else { cell.w(w) });
    }
    if let Some(tr) = trailing {
        r = r.child(tr);
    }
    r
}

pub fn bytes(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GB", n as f64 / f64::from(1u32 << 30)),
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / f64::from(1u32 << 20)),
        n if n >= 1 << 10 => format!("{:.0} KB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

/// One-line summary of `network_state`.
fn net_summary(v: &Value) -> String {
    let p = &v["profile"];
    if p.is_null() {
        return "not shaped".into();
    }
    let mut parts = Vec::new();
    if p["offline"] == true {
        parts.push("offline".to_owned());
    }
    for (key, unit) in [("latency_ms", "ms"), ("down_kbps", "kbps down"), ("up_kbps", "kbps up"), ("loss_pct", "% loss")] {
        if let Some(n) = p[key].as_u64().filter(|&n| n > 0) {
            parts.push(format!("{n} {unit}"));
        }
    }
    let rules = p["rules"].as_array().map_or(0, Vec::len);
    if rules > 0 {
        parts.push(format!("{rules} host rules"));
    }
    let profile = if parts.is_empty() { "unshaped".to_owned() } else { parts.join(", ") };
    let mut how = Vec::new();
    if v["boot_injected"] == true {
        how.push("all processes".to_owned());
    }
    if let Some(port) = v["proxy_port"].as_u64() {
        how.push(format!("proxy :{port}"));
    }
    if v["injected"] == true {
        how.push("new processes".to_owned());
    }
    if how.is_empty() { profile } else { format!("{profile} · {}", how.join(" + ")) }
}

/// One line for HTTPS inspection's state in `network_state`.
pub fn inspect_summary(v: &Value) -> String {
    if let Some(stale) = v.get("stale").filter(|s| s.is_object()) {
        let what = match (stale["trusted"] == true, stale["guest_proxy"].is_string() || stale["proxy_port"].is_number()) {
            (true, true) => "still trusts its simee CA and points at its proxy",
            (true, false) => "still trusts its simee CA",
            (false, _) => "may still trust its simee CA or point at its proxy",
        };
        return format!("left on by a simee that exited: the device {what}. Clean up removes them");
    }
    if let Some(pid) = v["inspected_by"].as_u64() {
        return format!("on in another simee process (pid {pid}): stop it there, or here");
    }
    if v["inspecting"] != true {
        return "off: requests' HTTPS isn't decrypted, and the device trusts no simee CA".into();
    }
    match v["pinned"].as_array().map_or(0, Vec::len) {
        0 => "on: decrypting the device's HTTPS with this host's simee CA".into(),
        1 => "on: decrypting · 1 pinned host tunnelled".into(),
        n => format!("on: decrypting · {n} pinned hosts tunnelled"),
    }
}

/// The panel's Network section: shaping presets and state, traffic totals and sockets. Each
/// request is in the canvas's Network requests stream.
fn network_view<S: Queue>(d: &Debug, t: Theme) -> El {
    let boot = d.net_state["boot_injected"] == true;
    let android = d.android;
    let shape = |preset: &'static str| {
        // Android shapes through the emulator's console: no proxy to choose.
        let params = if android { json!({"preset": preset}) } else { json!({"preset": preset, "proxy": !boot}) };
        act::<S>(DebugAction::Api { label: "network", method: "network_shape", params, then: Some(Tag::NetState) })
    };
    let mut c = col()
        .key("panel-network")
        .w_full()
        .gap(2.0)
        .child(section("SHAPING", t))
        .child(text(net_summary(&d.net_state)).key("net-summary").font(type_::MONO_CAPTION).color(t.text).truncate())
        .child(wrap_row(vec![
            icon_button("net-none", &icons::GLOBE, "None", true, t, shape("none")),
            icon_button("net-offline", &icons::WIFI_OFF, "Offline", true, t, shape("offline")),
            icon_button("net-lossy", &icons::ALERT, "Lossy", true, t, shape("lossy")),
            icon_button("net-3g", &icons::SIGNAL, "3G", true, t, shape("3g")),
            icon_button("net-edge", &icons::GAUGE, "Edge", true, t, shape("edge")),
            icon_button("net-lte", &icons::SIGNAL, "LTE", true, t, shape("lte")),
        ]));
    if !boot && !android {
        c = c.child(
            icon_button(
                "net-boot",
                &icons::POWER,
                "Shape every process (reboots)",
                true,
                t,
                act::<S>(DebugAction::Api {
                    label: "reboot shaped",
                    method: "network_shape",
                    params: json!({"inject": "boot", "proxy": false}),
                    then: Some(Tag::NetState),
                }),
            )
            .self_start(),
        );
    }
    // HTTPS inspection (#182): the same toggle on both platforms; the device trusts the host's
    // simee CA only while it is on. What a simee that exited left on (its CA still trusted, the
    // device pointed at its dead proxy) is offered for cleanup rather than shown as off.
    let inspecting = d.net_state["inspecting"] == true;
    let stale = d.net_state.get("stale").is_some_and(Value::is_object);
    let (label, on) = match (stale, inspecting) {
        (true, _) => ("Clean up HTTPS inspection", false),
        (false, true) => ("Stop inspecting HTTPS", false),
        (false, false) => ("Inspect HTTPS", true),
    };
    c = c
        .child(section("HTTPS INSPECTION", t))
        .child(text(inspect_summary(&d.net_state)).key("net-inspect-summary").font(type_::MONO_CAPTION).color(t.text).truncate())
        .child(
            icon_button(
                "net-inspect",
                &icons::LOCK,
                label,
                true,
                t,
                act::<S>(DebugAction::Api {
                    label: "HTTPS inspection",
                    method: "network_inspect",
                    params: json!({"on": on}),
                    then: Some(Tag::NetState),
                }),
            )
            .self_start(),
        );
    c = c.child(section(&format!("TRAFFIC ({})", d.traffic.len()), t));
    for (i, tr) in d.traffic.iter().take(60).enumerate() {
        c = c.child(mono_row(
            format!("traffic-{i}"),
            vec![(tr.process.clone(), 0.0), (format!("↓{}", bytes(tr.bytes_in)), 70.0), (format!("↑{}", bytes(tr.bytes_out)), 70.0)],
            t,
            None,
        ));
    }
    c = c.child(section(&format!("SOCKETS ({})", d.connections.len()), t));
    for (i, cn) in d.connections.iter().take(200).enumerate() {
        let peer = if cn.remote.is_empty() { cn.local.clone() } else { cn.remote.clone() };
        c = c.child(mono_row(
            format!("socket-{i}"),
            vec![(cn.process.clone(), 100.0), (format!("{} {peer}", cn.protocol), 0.0), (cn.state.clone(), 84.0)],
            t,
            None,
        ));
    }
    c
}

/// The Storage view: app containers, largest first, with a test push and Finder (iOS) and
/// clearing an app's data.
fn storage_view<S: Queue>(d: &Debug, t: Theme) -> El {
    let mut apps: Vec<&App> = d.containers.iter().filter(|a| a.data.is_some()).collect();
    apps.sort_by_key(|a| std::cmp::Reverse(a.data_bytes + a.bundle_bytes));
    let mut c = col().key("panel-storage").w_full().gap(2.0).child(section(&format!("APP CONTAINERS ({})", apps.len()), t));
    for (i, a) in apps.into_iter().take(200).enumerate() {
        let data = a.data.clone().unwrap_or_default();
        let name = a.bundle_id.strip_prefix("com.apple.").map_or_else(|| a.bundle_id.clone(), |n| format!("·{n}"));
        let mut buttons = row().gap(4.0);
        if !d.android {
            // An APNs payload, and the data container in Finder: iOS's.
            buttons = buttons
                .child(icon_button(format!("push-{i}"), &icons::BELL, "Send test push", false, t, {
                    let id = a.bundle_id.clone();
                    act::<S>(api("push", "push", json!({"bundle_id": id, "payload": {"aps": {"alert": {"title": "simee", "body": "Test notification"}, "sound": "default"}}})))
                }))
                .child(icon_button(format!("reveal-{i}"), &icons::REVEAL, "Reveal in Finder", false, t, act::<S>(DebugAction::Reveal(data.clone()))));
        }
        buttons = buttons.child(icon_button(
            format!("clear-{i}"),
            &icons::TRASH,
            "Clear app data",
            false,
            t,
            act::<S>(DebugAction::Api {
                label: "clear data",
                method: "clear_container",
                params: json!({"path": data}),
                then: Some(Tag::Containers),
            }),
        ));
        c = c.child(
            mono_row(format!("container-{i}"), vec![(name, 0.0), (bytes(a.data_bytes + a.bundle_bytes), 64.0)], t, Some(buttons)).h(30.0),
        );
    }
    c
}

/// The Processes view: each with its pid, CPU and memory, and a terminate button.
fn processes_view<S: Queue>(d: &Debug, t: Theme) -> El {
    let mut c = col().key("panel-processes").w_full().gap(2.0).child(section(&format!("PROCESSES ({})", d.processes.len()), t));
    for (i, p) in d.processes.iter().take(200).enumerate() {
        let kill = icon_button(
            format!("kill-{i}"),
            &icons::CLOSE,
            "Terminate process",
            false,
            t,
            act::<S>(DebugAction::Api { label: "kill", method: "kill", params: json!({"pid": p.pid}), then: Some(Tag::Processes) }),
        );
        c = c.child(
            mono_row(
                format!("process-{i}"),
                vec![(p.name.clone(), 0.0), (p.pid.to_string(), 48.0), (format!("{:.1}%", p.cpu), 44.0), (bytes(p.rss_kb * 1024), 60.0)],
                t,
                Some(kill),
            )
            .h(30.0),
        );
    }
    c
}

/// The Logs stream on iOS: the unified log's last 30 seconds or 2 minutes.
fn logs_view<S: Queue>(d: &Debug, t: Theme) -> El {
    let mut c = col().w_full().gap(2.0).child(
        row()
            .gap(6.0)
            .child(icon_button("logs-30s", &icons::TERMINAL, "Last 30s", true, t, act::<S>(DebugAction::Logs("30s"))))
            .child(icon_button("logs-2m", &icons::TERMINAL, "Last 2m", true, t, act::<S>(DebugAction::Logs("2m")))),
    );
    for (i, line) in d.logs.iter().enumerate() {
        c = c.child(text(line.clone()).key(format!("log-{i}")).font(type_::MONO_CAPTION).color(t.text_secondary).truncate());
    }
    c
}

/// A stream's body in the canvas's split, for the device the window shows: iOS's log, or the
/// Network requests stream. Android's log is the caller's (the guest's console and logcat).
pub fn stream_body<S: crate::requests::Streams>(d: &Debug, view: View, t: Theme) -> El {
    match view {
        View::Logs => logs_view::<S>(d, t),
        View::Network => crate::requests::view::<S>(&d.requests, d.android, t),
    }
}

/// The split pane's reload button and busy mark for a stream.
pub fn view_trailing<S: Queue>(d: &Debug, t: Theme) -> Vec<El> {
    let mut out = Vec::new();
    if d.busy > 0 {
        out.push(text("…").key("split-busy").font(type_::BODY).color(t.text_secondary));
    }
    out.push(icon_button("split-reload", &icons::REFRESH, "Reload", false, t, act::<S>(DebugAction::Reload)));
    out
}

/// The panel's toggles for the canvas's two streams (#641): each pressed while it is in front of
/// the split, with its shortcut in the tooltip.
fn stream_toggles(s: &State, t: Theme) -> El {
    let shown = s.prefs.current.split.shown();
    let mut r = row().key("stream-toggles").w_full().gap(6.0).center_y();
    for view in View::ALL {
        let on = shown == Some(view);
        r = r.child(
            row()
                .key(format!("stream-{}", view.id()))
                .role("button")
                .label(view.label())
                .help(view.help())
                .checked(on)
                .h(28.0)
                .px(10.0)
                .gap(6.0)
                .center_y()
                .radius(radius::SM)
                .fill(if on { tok::accent(0, true) } else { t.control_off })
                .on_press(move |s: &mut State| crate::split::toggle(s, view))
                .child(icon(view.icon(), 15.0).color(t.text))
                .child(text(view.label()).font(type_::LABEL).color(t.text)),
        );
    }
    r
}

/// The panel's section tabs, then its busy mark and reload.
fn section_tabs(s: &State, t: Theme) -> El {
    let mut r = row().key("debug-tabs").w_full().gap(4.0).center_y();
    for tab in Tab::ALL {
        let on = s.debug.tab == tab;
        let mut b = row()
            .key(format!("section-{}", tab.id()))
            .role("tab")
            .label(tab.label())
            .help(tab.label())
            .checked(on)
            .h(28.0)
            .px(7.0)
            .gap(5.0)
            .center_y()
            .radius(radius::SM)
            .fill(if on { tok::accent(0, true) } else { t.control_off })
            .on_press(act::<State>(DebugAction::Tab(tab)))
            .child(icon(tab.icon(), 15.0).color(t.text));
        // The section shown says its name; the others are their icons.
        if on {
            b = b.child(text(tab.label()).font(type_::LABEL).color(t.text));
        }
        r = r.child(b);
    }
    r = r.child(el().grow(1.0));
    if s.debug.busy > 0 {
        r = r.child(text("…").font(type_::BODY).color(t.text_secondary));
    }
    r.child(icon_button("debug-reload", &icons::REFRESH, "Reload", false, t, act::<State>(DebugAction::Reload)))
}

/// The right panel, the same on iOS and Android (#641): `key`, the device summary (`facts`), the
/// toggles for the canvas's streams, the section tabs, and the section: `device` (iOS's controls,
/// Android's tools) for Device, else Network (shaping, traffic, sockets), Storage or Processes;
/// then `footer` (Android's log tail) under every section.
pub fn panel_with(s: &State, t: Theme, key: &str, facts: El, device: El, footer: Option<El>) -> El {
    let body = match s.debug.tab {
        Tab::Device => device,
        Tab::Network => network_view::<State>(&s.debug, t),
        Tab::Storage => storage_view::<State>(&s.debug, t),
        Tab::Processes => processes_view::<State>(&s.debug, t),
    };
    col()
        .key(key.to_owned())
        .w(340.0)
        .min_w(340.0)
        .h_full()
        .padding(12.0)
        .gap(10.0)
        .fill(crate::panes::pane_fill(t))
        .child(text("DEVICE").font(type_::SECTION).color(t.text_secondary))
        .child(facts)
        .child(stream_toggles(s, t))
        .child(section_tabs(s, t))
        .child(col().key("panel-section").w_full().child(body).scroll(ScrollSpec { stick_bottom: false }).shrink().grow(1.0).min_h(0.0))
        .children(footer)
}

/// The iOS panel: the summary, the streams' toggles, and the sections, Device being the controls.
pub fn panel(s: &State, t: Theme) -> El {
    let mut facts = col().w_full().gap(4.0);
    if let Some(d) = s.selected_info() {
        let (w, h) = s.screen_size();
        for (key, line) in
            [("ios-kind", d.label()), ("ios-runtime", crate::view::runtime_label(&d.runtime_id)), ("ios-screen", format!("{w}×{h} px"))]
        {
            facts = facts.child(text(line).key(key).font(type_::MONO_CAPTION).color(t.text_secondary).truncate());
        }
    }
    panel_with(s, t, "debug-panel", facts, device_tab(s, t), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_formatting() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(2048), "2 KB");
        assert_eq!(bytes(5 << 20), "5.0 MB");
        assert_eq!(bytes(3 << 30), "3.0 GB");
    }

    static GATE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);

    /// A stand-in for the API: listings wait on `GATE`, commands answer at once.
    fn fake_call(_: &mut Session, method: &str, _: &Value) -> Result<Value, String> {
        if method == "containers"
            && let Some(gate) = GATE.lock().map_err(|e| e.to_string())?.take()
        {
            gate.recv().ok();
        }
        Ok(json!([]))
    }

    /// A slow listing doesn't hold up a toggle queued after it; a command's follow-up reload
    /// stays behind the command.
    #[test]
    fn a_slow_listing_does_not_delay_a_toggle() {
        let (release, gate) = mpsc::channel::<()>();
        *GATE.lock().expect("gate") = Some(gate);
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), fake_call);
        d.submit("A1", Tag::Containers, "containers", json!({}));
        d.perform("A1", DebugAction::ToggleContrast);
        let start = std::time::Instant::now();
        let mut status = None;
        while status.is_none() {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the toggle finished while the listing waits");
            status = d.drain().1;
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(status.as_deref(), Some("contrast: done"));
        assert_eq!(d.busy, 1, "the listing is still running");
        release.send(()).expect("release");
        while d.busy > 0 {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the listing finished");
            d.drain();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(Tag::Containers.lane(), Lane::Slow);
        assert_eq!(Tag::Done("x").lane(), Lane::Quick);
    }

    static STALE_GATE: Mutex<Option<mpsc::Receiver<()>>> = Mutex::new(None);

    /// The listing asked for first (`{"before": true}`) waits on `STALE_GATE` and still shows
    /// the app; every later one sees it cleared.
    fn clearing_call(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        if method != "containers" {
            return Ok(json!({}));
        }
        if params["before"] == json!(true) {
            if let Some(gate) = STALE_GATE.lock().map_err(|e| e.to_string())?.take() {
                gate.recv().ok();
            }
            return Ok(json!([{"bundle_id": "com.example", "data": "Data/x", "bundle": null, "data_bytes": 9, "bundle_bytes": 0}]));
        }
        Ok(json!([]))
    }

    /// "Clear app data" while a slow Storage listing runs: the command's quick reload lands
    /// first, and the older listing finishing after it is dropped, not shown over it.
    #[test]
    fn an_older_listing_never_overwrites_a_newer_reload() {
        let (release, gate) = mpsc::channel::<()>();
        *STALE_GATE.lock().expect("gate") = Some(gate);
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), clearing_call);
        d.submit("A1", Tag::Containers, "containers", json!({"before": true}));
        d.perform("A1", DebugAction::Api { label: "cleared", method: "clear_container", params: json!({}), then: Some(Tag::Containers) });
        let start = std::time::Instant::now();
        while d.busy > 1 {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the command and its reload finished");
            d.drain();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(d.containers.is_empty(), "the reload after the clear");
        release.send(()).expect("release");
        while d.busy > 0 {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the listing finished");
            d.drain();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(d.containers.is_empty(), "the older listing was dropped: {:?}", d.containers);
        // Per tag, a result older than the newest applied is dropped.
        assert!(d.newest(Tag::Processes, 7) && !d.newest(Tag::Processes, 6) && d.newest(Tag::Processes, 8));
        assert!(d.newest(Tag::Done("x"), 1), "command results always report");
    }

    /// A listing asked for the old device that lands after the selection moved is dropped: its
    /// rows would sit under the new device's kill and clear buttons.
    #[test]
    fn a_listing_for_the_previous_device_is_dropped() {
        fn call(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
            match method {
                "processes" => Ok(
                    json!([{"pid": 7, "ppid": 1, "cpu": 0.0, "rss_kb": 1, "elapsed": "1s", "path": "/x", "name": format!("of-{}", p["device"].as_str().unwrap_or_default())}]),
                ),
                _ => Ok(json!([])),
            }
        }
        let mut d = Debug::default();
        d.start_with(Arc::new(|| {}), call);
        d.tab = Tab::Processes;
        d.aim("A", false);
        d.reload("A");
        d.aim("B", true);
        d.reload("B");
        let start = std::time::Instant::now();
        while d.busy > 0 {
            assert!(start.elapsed() < std::time::Duration::from_secs(5), "the jobs finished");
            d.drain();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let names: Vec<_> = d.processes.iter().map(|p| p.name.clone()).collect();
        assert_eq!(names, ["of-B"], "only B's rows");
    }

    /// The switches are each device's own (as last set), and Android's mute is read back.
    #[test]
    fn switches_belong_to_their_device() {
        let mut d = Debug::default();
        d.aim("A", false);
        d.muted = true;
        d.contrast = true;
        d.aim("B", true);
        assert!(!d.muted && !d.contrast, "B's own");
        d.hardware_keyboard = true;
        d.aim("A", false);
        assert!(d.muted && d.contrast && !d.hardware_keyboard);
        d.aim("B", true);
        assert!(d.hardware_keyboard && !d.muted);
    }
}
