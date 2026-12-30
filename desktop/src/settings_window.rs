//! The Settings window (#1370, part of #1348): configuration that is set once rather than used while
//! working, for the host and every device, not the selected one.
//!
//! It follows the macOS settings window (Apple's Human Interface Guidelines, "Settings"): ⌘, (and
//! Settings… in the app menu, and the Settings entry in the left pane's bottom group) opens it or
//! brings it forward; a toolbar of pages that always shows which one is open; the title names the page; it
//! reopens on the page last left; there is no OK or Cancel, each change takes effect as it is made.
//! The few that are hard to take back (resetting the pane widths or the Tools sections, showing every hidden device,
//! letting cleanup delete without asking) ask first with the confirmation sheet
//! ([`crate::palette::sheet`]) in whichever window draws the pages.
//!
//! The pages ([`Page`]):
//!
//! - **General**: where ⌘S saves screenshots, and how the device list sorts.
//! - **Layout**: the window's layout (rail or tabs, the supported ones, #1348's owner decision) and
//!   the panes' defaults: their widths, the Tools pane's sections, the devices hidden from the list.
//! - **Android**: the console ports simee's boots pick from (`emu_ports`, #658), and whether they
//!   start emu with its Metal renderer, whose frames the window shows zero-copy (`android_gpu_metal`,
//!   #1642; macOS only).
//! - **Network**: the host's half of HTTPS inspection (#1372): simee's inspection CA and every
//!   device given it, with its proxy's port, read through the API's `inspect_ca` (no device). Each
//!   device's half (Inspect HTTPS, its trust store) stays in its Network and Certificates panes,
//!   and the Certificates pane links here ([`open_on`]).
//! - **Tooling**: the tooling approval policy and pins (#863), through the API's `tooling_policy` and
//!   `tooling_pin` on a worker thread of the window's own, as the CLI and MCP set them.
//! - **API & MCP**: where this window serves simee's API and how MCP clients reach the host; these
//!   are set by the environment and flags, and the page says which.
//!
//! Every page is written once over [`Host`], so the same elements run in the window's own native
//! window ([`Window`]) and, where Rune opens no native windows (headless scenes and tests, #1362),
//! drawn over the main window ([`overlay`]). Either way an edit is a [`Change`] the main window
//! applies to its settings store ([`crate::settings`]), which writes it; what the pages show comes
//! back as [`Facts`] read from the main window. The window and the main window take turns on the UI
//! thread, so the [`Hub`] between them is an `Rc`.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use rune::tok::{self, Theme, radius};
use rune::{AppSpec, Color, Cx, El, Icon, Key, KeyEvent, TextEdit, Tx, Waker, col, el, row, text};
use serde_json::{Value, json};
use sim_api::Session;

use crate::layouts::Layout;
use crate::settings::Settings;
use crate::{State, icons, type_ramp};

/// The window's content size: the macOS settings window's usual width, tall enough for the longest
/// page; it doesn't resize (the guidelines dim zoom: a page fits the window).
pub const SIZE: (f32, f32) = (620.0, 520.0);

/// The window's title before a page names it, and the app menu item's.
pub const TITLE: &str = "Settings";

/// The layouts the window offers (#1348's owner decision: rail, the default, and tabs).
pub const LAYOUTS: [Layout; 2] = [Layout::Rail, Layout::Tabs];

/// The tooling policy's action classes, as `tooling_policy` names them, with what each covers.
const CLASSES: [(&str, &str, &str); 3] = [
    ("download", "Download", "Fetching an update into the staging area"),
    ("apply", "Apply", "Switching a package to its staged update"),
    ("delete", "Delete", "Removing what cleanup found"),
];

/// The variable that chooses the console ports over the setting (`emu`'s, as `sim_android` reads it).
const PORTS_VAR: &str = "SIMEE_EMU_PORTS";

/// What a class set to `mode` does, for a sentence.
fn does(mode: &str) -> &'static str {
    match mode {
        "auto" => "runs without asking",
        "never" => "refuses",
        _ => "asks",
    }
}

/// What each class can be set to.
const MODES: [(&str, &str); 3] = [("ask", "Ask"), ("auto", "Auto"), ("never", "Never")];

/// A page of the window, in its toolbar's order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Page {
    #[default]
    General,
    Layout,
    Android,
    Network,
    Tooling,
    Api,
}

impl Page {
    pub const ALL: [Page; 6] = [Page::General, Page::Layout, Page::Android, Page::Network, Page::Tooling, Page::Api];

    /// Its id in keys and the settings' `settings_page`.
    pub fn id(self) -> &'static str {
        match self {
            Page::General => "general",
            Page::Layout => "layout",
            Page::Android => "android",
            Page::Network => "network",
            Page::Tooling => "tooling",
            Page::Api => "api",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Page::General => "General",
            Page::Layout => "Layout",
            Page::Android => "Android",
            Page::Network => "Network",
            Page::Tooling => "Tooling",
            Page::Api => "API & MCP",
        }
    }

    fn icon(self) -> &'static Icon {
        match self {
            Page::General => &icons::SLIDERS,
            Page::Layout => &icons::SIDEBAR_LEFT,
            Page::Android => &icons::CPU,
            Page::Network => &icons::GLOBE,
            Page::Tooling => &icons::WRENCH,
            Page::Api => &icons::TERMINAL,
        }
    }

    /// The page an id names; the first for one this build doesn't have (an empty setting).
    pub fn named(id: &str) -> Page {
        Page::ALL.into_iter().find(|p| p.id() == id).unwrap_or_default()
    }

    /// The window's title while it shows this page, as the guidelines ask.
    pub fn title(self) -> String {
        self.name().to_owned()
    }
}

/// One edit, made in the window and applied by the main window ([`apply`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// Where ⌘S saves; `None` is the Desktop.
    ScreenshotDir(Option<PathBuf>),
    /// The device list's sort, by [`crate::list::SortKey::id`].
    Sort(String),
    /// The window's layout.
    Layout(Layout),
    /// Both side panes back to their default widths.
    ResetPaneWidths,
    /// The Tools pane's sections back to their order, all open and shown; pinned tools stay.
    ResetToolSections,
    /// Every device and group hidden from the list shows again.
    ShowHiddenDevices,
    /// The console ports' range (`5700-5798`); `None` is stock's.
    EmuPorts(Option<String>),
    /// The window's Android boots start emu with `-gpu metal` (`true`) or its default renderer.
    AndroidGpuMetal(bool),
    /// Choose the Android SDK's folder with the host's dialog and save it
    /// ([`crate::empty_state::SdkPick`], the same picker as the empty state's).
    ChooseSdkFolder,
    /// The page the window is on, to reopen there.
    Page(Page),
}

/// What the pages show, read from the main window each poll ([`facts`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub settings: Settings,
    /// The layout the window has now.
    pub layout: Layout,
    /// `SIMEE_LAYOUT`, which chooses the layout over the settings.
    pub layout_env: Option<String>,
    /// `SIMEE_EMU_PORTS`, which chooses the console ports over the settings.
    pub ports_env: Option<String>,
    /// The range this process's boots use now (the setting is read at start).
    pub ports_now: String,
    /// What the last SDK folder pick said, and which variable wins over a saved folder.
    pub sdk_message: Option<String>,
    pub sdk_env: Option<String>,
    /// The SDK the last scan used.
    pub sdk_root: Option<PathBuf>,
    /// Where this window serves the API, or why it couldn't.
    pub socket: Option<String>,
    pub socket_error: Option<String>,
    /// Whether the settings reach a file, and which.
    pub settings_file: Option<PathBuf>,
    pub dark: bool,
    pub look: crate::host_look::Look,
    pub contrast: Option<rune::SystemContrast>,
}

/// The main window's facts for the pages.
pub fn facts(s: &State) -> Facts {
    Facts {
        settings: s.prefs.current.clone(),
        layout: s.layout,
        layout_env: s.settings_ui.layout_env.clone(),
        ports_env: s.settings_ui.ports_env.clone(),
        ports_now: s.settings_ui.ports_now.clone(),
        sdk_message: s.sdk_pick.message.clone(),
        sdk_env: s.sdk_pick.env_note.clone(),
        sdk_root: s.scan.sdk_root.clone(),
        socket: s.socket.clone(),
        socket_error: s.socket_error.clone(),
        settings_file: s.prefs.path().map(std::path::Path::to_path_buf),
        dark: s.dark,
        look: crate::host_look::look_of(s),
        contrast: s.settings_ui.contrast,
    }
}

/// Applies one edit to the main window's settings (the store writes it a moment later) and says
/// what it did on the status line.
pub fn apply(s: &mut State, change: Change) {
    let c = &mut s.prefs.current;
    let said = match change {
        Change::ScreenshotDir(dir) => {
            let line = match &dir {
                Some(d) => format!("Screenshots save to {}", d.display()),
                None => "Screenshots save to the Desktop".to_owned(),
            };
            c.screenshot_dir = dir;
            Some(line)
        }
        Change::Sort(id) => {
            c.device_sort = id;
            None
        }
        Change::Layout(layout) => {
            // `SIMEE_LAYOUT` keeps the layout it chose; the choice is kept for the next start without it.
            match s.settings_ui.layout_env.clone() {
                Some(env) => {
                    c.layout = layout.id().to_owned();
                    Some(format!("SIMEE_LAYOUT={env} chooses the layout; {} is kept for when it is unset", layout_name(layout)))
                }
                None => {
                    crate::layouts::choose(s, layout);
                    None
                }
            }
        }
        Change::ResetPaneWidths => {
            c.sidebar.width = 0.0;
            c.inspector.width = 0.0;
            Some("The panes are back to their default widths".to_owned())
        }
        Change::ResetToolSections => {
            let favorites = std::mem::take(&mut c.tool_layout.favorites);
            c.tool_layout = crate::registry::Prefs { favorites, ..crate::registry::Prefs::default() };
            Some("The Tools pane's sections are back in their order, open and shown".to_owned())
        }
        Change::ShowHiddenDevices => {
            c.hidden_devices.clear();
            c.hidden_groups.clear();
            Some("Every hidden device shows in the list again".to_owned())
        }
        Change::EmuPorts(range) => {
            let line = match &range {
                Some(r) => format!("Android boots will use console ports {r} from the next start"),
                None => "Android boots will use stock's console ports from the next start".to_owned(),
            };
            c.emu_ports = range;
            Some(line)
        }
        Change::AndroidGpuMetal(on) => {
            c.android_gpu_metal = on;
            crate::android::set_gpu_metal(on);
            Some(gpu_line(on).to_owned())
        }
        Change::ChooseSdkFolder => {
            s.sdk_pick.start();
            None
        }
        Change::Page(page) => {
            c.settings_page = if page == Page::default() { String::new() } else { page.id().to_owned() };
            None
        }
    };
    if let Some(line) = said {
        s.status = Some(line);
    }
}

/// What the status line says when the Android renderer setting changes.
fn gpu_line(on: bool) -> &'static str {
    if on {
        "Android boots from here start emu with -gpu metal: frames show zero-copy (a running emulator keeps its renderer)"
    } else {
        "Android boots from here start emu with its default renderer: frames are read back (a running emulator keeps its renderer)"
    }
}

fn layout_name(layout: Layout) -> &'static str {
    match layout {
        Layout::Rail => "Rail",
        Layout::Tabs => "Tabs",
        Layout::Panes => "Panes",
        Layout::Grid => "Grid",
        Layout::Placed => "Placed",
    }
}

fn layout_about(layout: Layout) -> &'static str {
    match layout {
        Layout::Rail => "The device list, the screen and the inspector; a closed inspector leaves a rail of its panes",
        Layout::Tabs => "A tab per group of devices: Booted, then one per runtime",
        _ => "",
    }
}

// ----- the tooling policy ------------------------------------------------------------------------

/// How the Tooling page reaches the API: `sim_api::call`, or a stand-in in tests.
pub type Call = fn(&mut Session, &str, &Value) -> Result<Value, String>;

/// A call that came back: its method and the API's answer.
type Landed = (String, Result<Value, String>);

/// The Tooling page's state: the last `tooling_policy` report, and the calls in flight.
pub struct Policy {
    call: Call,
    /// The worker's queue; `None` before [`Policy::connect`].
    jobs: Option<mpsc::Sender<(String, Value)>>,
    /// Calls made before the worker started: [`Policy::connect`] hands them to it, or, where
    /// there is no worker (tests, headless scenes), [`Policy::run_queued`] makes them. Never made
    /// on the UI thread from [`open`]: `tooling_policy` scans the SDK and every AVD.
    queued: Vec<(String, Value)>,
    results: Arc<Mutex<Vec<Landed>>>,
    /// Calls sent and not back yet.
    pending: usize,
    /// The last full report (`tooling_policy` with no parameters, or after a change).
    pub report: Option<Value>,
    /// The last call's refusal, as the API said it.
    pub error: Option<String>,
    /// The Network page's last `inspect_ca` report: the host's inspection CA and the devices given it.
    pub ca: Option<Value>,
    /// Why the last `inspect_ca` failed, as the API said it.
    pub ca_error: Option<String>,
    /// An `inspect_ca` is on its way.
    pub ca_reading: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Policy::with_call(sim_api::call_method)
    }
}

impl std::fmt::Debug for Policy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Policy").field("pending", &self.pending).field("report", &self.report).field("error", &self.error).finish()
    }
}

impl Policy {
    pub fn with_call(call: Call) -> Policy {
        Policy {
            call,
            jobs: None,
            queued: Vec::new(),
            results: Arc::default(),
            pending: 0,
            report: None,
            error: None,
            ca: None,
            ca_error: None,
            ca_reading: false,
        }
    }

    /// Starts the worker thread; `waker` wakes the window each call lands in.
    pub fn connect(&mut self, waker: Waker) {
        if self.jobs.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel::<(String, Value)>();
        let (call, out) = (self.call, self.results.clone());
        let spawned = std::thread::Builder::new().name("simee-settings".into()).spawn(move || {
            let mut session = Session::default();
            for (method, params) in rx {
                let result = call(&mut session, &method, &params);
                if let Ok(mut r) = out.lock() {
                    r.push((method, result));
                }
                waker();
            }
        });
        if spawned.is_ok() {
            for job in self.queued.drain(..) {
                // The worker holds the receiver for as long as `tx` lives.
                let _ = tx.send(job);
            }
            self.jobs = Some(tx);
        }
    }

    pub fn connected(&self) -> bool {
        self.jobs.is_some()
    }

    /// Calls `method` on the worker, or queues it until there is one ([`Policy::connect`]).
    fn send(&mut self, method: &str, params: Value) {
        self.pending += 1;
        let job = (method.to_owned(), params);
        let Some(jobs) = &self.jobs else {
            self.queued.push(job);
            return;
        };
        if let Err(mpsc::SendError((method, _))) = jobs.send(job)
            && let Ok(mut r) = self.results.lock()
        {
            // The worker is gone (its thread ended): the call fails as the API would.
            r.push((method, Err("the settings worker stopped".to_owned())));
        }
    }

    /// Makes the queued calls here, where no worker will (tests, headless scenes); true when one ran.
    pub fn run_queued(&mut self) -> bool {
        let jobs = std::mem::take(&mut self.queued);
        let ran = !jobs.is_empty();
        for (method, params) in jobs {
            let result = (self.call)(&mut Session::default(), &method, &params);
            if let Ok(mut r) = self.results.lock() {
                r.push((method, result));
            }
        }
        ran
    }

    /// Reads the policy: what each class is set to and does now, the lock, the pins.
    pub fn read(&mut self) {
        self.send("tooling_policy", json!({}));
    }

    /// Sets one class (`download`, `apply`, `delete`) to a mode (`ask`, `auto`, `never`).
    pub fn set(&mut self, class: &str, mode: &str) {
        self.send("tooling_policy", json!({ class: mode }));
    }

    /// The maintenance window (`HH:MM-HH:MM`), or `none` to clear it.
    pub fn set_window(&mut self, window: &str) {
        let window = window.trim();
        self.send("tooling_policy", json!({"window": if window.is_empty() { "none" } else { window }}));
    }

    /// Writes a lock file from what is installed (never over one).
    pub fn snapshot_lock(&mut self) {
        self.send("tooling_policy", json!({"snapshot_lock": true}));
    }

    /// Reads the host's inspection CA and the devices given it (`inspect_ca` names no device).
    pub fn read_ca(&mut self) {
        self.ca_reading = true;
        self.send("inspect_ca", json!({}));
    }

    pub fn pin(&mut self, item: &str, unpin: bool) {
        self.send("tooling_pin", json!({"item": item.trim(), "unpin": unpin}));
    }

    pub fn busy(&self) -> bool {
        self.pending > 0
    }

    /// Takes in the calls that landed; true when one did. A pin's answer lists only the pins, so
    /// the full report is read again after it.
    pub fn tick(&mut self) -> bool {
        let landed: Vec<_> = self.results.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default();
        if landed.is_empty() {
            return false;
        }
        for (method, result) in landed {
            self.pending = self.pending.saturating_sub(1);
            match result {
                Ok(v) if method == "inspect_ca" => {
                    (self.ca, self.ca_error, self.ca_reading) = (Some(v), None, false);
                }
                Err(e) if method == "inspect_ca" => (self.ca_error, self.ca_reading) = (Some(e), false),
                Ok(v) if method == "tooling_policy" => {
                    self.report = Some(v);
                    self.error = None;
                }
                Ok(_) => {
                    self.error = None;
                    self.read();
                }
                Err(e) => self.error = Some(e),
            }
        }
        true
    }

    /// What a class is set to, and what it does now (an `auto` with no usable lock asks).
    pub fn mode(&self, class: &str) -> (Option<&str>, Option<&str>) {
        let r = self.report.as_ref();
        (r.and_then(|r| r["policy"][class].as_str()), r.and_then(|r| r["effective"][class].as_str()))
    }

    fn pins(&self) -> Vec<String> {
        self.report
            .as_ref()
            .and_then(|r| r["pins"].as_array())
            .map(|a| a.iter().filter_map(|p| p.as_str().map(str::to_owned)).collect())
            .unwrap_or_default()
    }
}

// ----- the window's state ------------------------------------------------------------------------

/// What every page's elements edit: the page, the fields being typed in, the tooling policy, and
/// the edits waiting for the main window.
#[derive(Debug)]
pub struct Model {
    pub page: Page,
    pub facts: Facts,
    /// The screenshot folder being typed.
    pub shots: TextEdit,
    pub shots_error: Option<String>,
    /// The console ports being typed.
    pub ports: TextEdit,
    pub ports_error: Option<String>,
    /// The tooling policy's maintenance window being typed.
    pub window: TextEdit,
    /// The package id being typed to pin.
    pub pin: TextEdit,
    pub policy: Policy,
    /// Edits for the main window, taken by its poll.
    pub outbox: Vec<Change>,
    /// A change that asks first, waiting on its answer ([`crate::palette::sheet`]).
    pub confirm: Option<(crate::tools::Tool, Ask)>,
}

/// What a confirmed question does.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    Change(Change),
    /// Sets a tooling policy class to a mode.
    Policy(&'static str, &'static str),
}

/// The question a change that is hard to take back asks ([`Model::press`]), or `None` to make it at once.
fn question(ask: &Ask) -> Option<crate::tools::Tool> {
    let (id, label, about, consequence) = match ask {
        Ask::Change(Change::ResetPaneWidths) => (
            "reset-widths",
            "Reset pane widths",
            "Put the device list and the inspector back at their default widths",
            "The widths you dragged them to are lost.",
        ),
        Ask::Change(Change::ResetToolSections) => (
            "reset-sections",
            "Reset Tools sections",
            "Put the Tools pane's sections back in their order, open and shown, on iOS and Android",
            "Pinned tools stay; the order, collapsed and hidden sections you chose are lost.",
        ),
        Ask::Change(Change::ShowHiddenDevices) => (
            "show-hidden",
            "Show hidden devices",
            "Show every hidden device and group in the device list again",
            "Hiding them again is one at a time.",
        ),
        Ask::Policy("delete", "auto") => (
            "policy-delete-auto",
            "Delete automatically",
            "Let cleanup delete what it finds without asking, for every device on this host, from the desktop, the CLI and MCP clients",
            "Deleted images, AVDs and caches can't be brought back.",
        ),
        _ => return None,
    };
    let mut t = crate::tools::Tool::new(id, format!("settings-confirm-{id}"), label).about(about);
    (t.destructive, t.consequence) = (true, consequence);
    Some(t)
}

impl Model {
    pub fn new(facts: Facts) -> Model {
        let page = Page::named(&facts.settings.settings_page);
        let mut m = Model {
            page,
            shots: TextEdit::new(""),
            shots_error: None,
            ports: TextEdit::new(""),
            ports_error: None,
            window: TextEdit::new(""),
            pin: TextEdit::new(""),
            policy: Policy::default(),
            outbox: Vec::new(),
            confirm: None,
            facts: Facts::default(),
        };
        m.refresh(facts);
        m
    }

    /// Takes the main window's facts: a field shows a changed value unless what it holds was typed.
    pub fn refresh(&mut self, facts: Facts) {
        let shots = |f: &Facts| f.settings.screenshot_dir.as_ref().map(|d| d.display().to_string()).unwrap_or_default();
        let ports = |f: &Facts| f.settings.emu_ports.clone().unwrap_or_default();
        let first = self.facts == Facts::default();
        if first || (shots(&self.facts) != shots(&facts) && self.shots.text == shots(&self.facts)) {
            self.shots = TextEdit::new(shots(&facts));
        }
        if first || (ports(&self.facts) != ports(&facts) && self.ports.text == ports(&self.facts)) {
            self.ports = TextEdit::new(ports(&facts));
        }
        self.facts = facts;
    }

    /// A press that makes `ask`: at once, or after a question when it is hard to take back.
    pub fn press(&mut self, ask: Ask) {
        match question(&ask) {
            Some(tool) => self.confirm = Some((tool, ask)),
            None => self.make(ask),
        }
    }

    /// Cancel (`false`) or Run (`true`) on the waiting question.
    pub fn answer(&mut self, yes: bool) {
        if let Some((_, ask)) = self.confirm.take()
            && yes
        {
            self.make(ask);
        }
    }

    fn make(&mut self, ask: Ask) {
        match ask {
            Ask::Change(c) => self.outbox.push(c),
            Ask::Policy(class, mode) => self.policy.set(class, mode),
        }
    }

    pub fn go(&mut self, page: Page) {
        if self.page == page {
            return;
        }
        self.page = page;
        self.outbox.push(Change::Page(page));
        if page == Page::Tooling && self.policy.report.is_none() && !self.policy.busy() {
            self.policy.read();
        }
        if page == Page::Network && self.policy.ca.is_none() && !self.policy.ca_reading {
            self.policy.read_ca();
        }
    }

    /// The screenshot folder as typed: empty is the Desktop, a path must be absolute.
    pub fn save_shots(&mut self) {
        let typed = self.shots.text.trim().to_owned();
        let dir = if typed.is_empty() { None } else { Some(PathBuf::from(&typed)) };
        if let Some(d) = &dir
            && !d.is_absolute()
        {
            self.shots_error = Some(format!("{typed} isn't an absolute path"));
            return;
        }
        self.shots_error = None;
        if dir != self.facts.settings.screenshot_dir {
            self.outbox.push(Change::ScreenshotDir(dir));
        }
    }

    /// The console ports as typed: empty is stock's range, else `<first>-<last>` as `emu` takes it.
    pub fn save_ports(&mut self) {
        let typed = self.ports.text.trim().to_owned();
        let range = if typed.is_empty() { None } else { Some(typed.clone()) };
        if let Some(r) = &range
            && let Err(e) = sim_android::parse_ports(r)
        {
            self.ports_error = Some(e.replace(&format!("{}=", PORTS_VAR), ""));
            return;
        }
        self.ports_error = None;
        if range != self.facts.settings.emu_ports {
            self.outbox.push(Change::EmuPorts(range));
        }
    }
}

/// Who holds a [`Model`]: the window's own state, or the main window while it draws the pages.
/// Every element's handler reaches the model through it, so one set of pages serves both; its
/// confirmation sheet answers [`Model::answer`] ([`crate::palette::Asks`]).
pub trait Host: crate::palette::Asks + 'static {
    fn model(&mut self) -> Option<&mut Model>;

    /// The text a field edits: the model's (`at`), or a scratch one when no model is held (a
    /// field's last edit arriving after its pages closed).
    fn text(&mut self, at: fn(&mut Model) -> &mut TextEdit) -> &mut TextEdit;
}

impl Host for State {
    fn model(&mut self) -> Option<&mut Model> {
        self.settings_ui.inline.as_mut()
    }

    fn text(&mut self, at: fn(&mut Model) -> &mut TextEdit) -> &mut TextEdit {
        let Main { inline, scratch, .. } = &mut self.settings_ui;
        match inline {
            Some(m) => at(m),
            None => scratch,
        }
    }
}

/// A handler that edits the model, wherever it is held.
fn edit<W: Host>(f: impl Fn(&mut Model) + 'static) -> impl Fn(&mut W) + 'static {
    move |w: &mut W| {
        if let Some(m) = w.model() {
            f(m);
        }
    }
}

/// What the main window and the native window share.
#[derive(Default)]
pub struct Hub {
    /// The main window's facts, newest first read by the window's poll.
    facts: Option<Facts>,
    /// Edits the window made, for the main window's poll.
    changes: Vec<Change>,
    /// Whether the window is open, and its handle (which Rune gives only to windows it opens).
    open: bool,
    handle: Option<rune::WindowHandle>,
    /// Wakes the window (a fact changed) and the main window (an edit is waiting).
    waker: Option<Waker>,
    main_waker: Option<Waker>,
    /// The page the main window asked the open window to turn to ([`open_on`]).
    go: Option<Page>,
}

/// The main window's side: the window it opened, or the pages it draws itself, and the facts only
/// the binary's startup reads.
#[derive(Default)]
pub struct Main {
    pub hub: Rc<RefCell<Hub>>,
    /// The pages drawn over this window ([`overlay`]): where there are no native windows.
    pub inline: Option<Model>,
    /// The look a scene draws the window in ([`crate::host_look::look_of`]); `Host` otherwise.
    pub look: crate::host_look::Look,
    /// A contrast theme a scene forces on the window.
    pub contrast: Option<rune::SystemContrast>,
    /// The host whose window frame a scene draws (`windows-main`, #2017); `None` is this build's.
    pub frame: Option<crate::host_terms::Host>,
    /// The text scale a scene draws the Windows look at (`windows-text-150`, #2020); `None` reads
    /// the system's.
    pub text_scale: Option<f32>,
    /// `SIMEE_LAYOUT`, read once at start.
    pub layout_env: Option<String>,
    /// `SIMEE_EMU_PORTS`, and the range in use, read once at start ([`Main::read_env`]).
    pub ports_env: Option<String>,
    pub ports_now: String,
    /// The facts last handed to the window.
    sent: Option<Facts>,
    /// What a field edits when no model is held ([`Host::text`]).
    scratch: TextEdit,
    /// How the Tooling page reaches the API; `None` is `sim_api::call_method` (tests set a stand-in).
    pub call: Option<Call>,
}

impl Main {
    /// Whether the window is open (native or drawn).
    pub fn is_open(&self) -> bool {
        self.inline.is_some() || self.hub.borrow().open
    }

    /// The console ports' variable and the range this process uses (startup only).
    pub fn read_env(&mut self) {
        self.ports_env = std::env::var(PORTS_VAR).ok().filter(|v| !v.is_empty());
        self.ports_now = match sim_android::emu_ports() {
            Ok(r) => format!("{}-{}", r.start(), r.end()),
            Err(e) => e,
        };
    }
}

/// ⌘, and Settings…: opens the window on the page last left, or brings it forward.
pub fn open(s: &mut State, tx: &mut Tx) {
    if s.settings_ui.is_open() {
        if let Some(h) = s.settings_ui.hub.borrow().handle.clone() {
            h.focus();
        }
        return;
    }
    if s.settings_ui.ports_now.is_empty() {
        s.settings_ui.read_env();
    }
    let now = facts(s);
    let mut model = Model::new(now.clone());
    model.policy = Policy::with_call(s.settings_ui.call.unwrap_or(sim_api::call_method));
    match model.page {
        Page::Tooling => model.policy.read(),
        Page::Network => model.policy.read_ca(),
        _ => {}
    }
    s.settings_ui.sent = Some(now);
    // Tests and headless runs can't open native windows (#1362): the main window draws the pages,
    // its policy calls on a worker woken through the main window when it has a waker, else made
    // by the main window's poll (tests), never here.
    if s.offline || cfg!(test) {
        if let Some(waker) = s.waker.clone() {
            model.policy.connect(waker);
        }
        s.settings_ui.inline = Some(model);
        return;
    }
    {
        let mut hub = s.settings_ui.hub.borrow_mut();
        hub.main_waker = s.waker.clone();
        hub.facts = None;
    }
    let w = Window { hub: s.settings_ui.hub.clone(), model, inactive: false };
    let handle = rune::open_window(spec(w));
    let mut hub = s.settings_ui.hub.borrow_mut();
    hub.open = true;
    hub.handle = Some(handle);
    tx.request_poll();
}

/// Opens the window on `page`, or turns the open window to it and brings it forward: a pane's link
/// to the host's half of what it shows (the Certificates pane's to the Network page).
pub fn open_on(s: &mut State, tx: &mut Tx, page: Page) {
    if let Some(m) = &mut s.settings_ui.inline {
        m.go(page);
    } else if s.settings_ui.hub.borrow().open {
        let mut hub = s.settings_ui.hub.borrow_mut();
        hub.go = Some(page);
        if let Some(w) = &hub.waker {
            w();
        }
    } else {
        apply(s, Change::Page(page));
    }
    open(s, tx);
}

/// The confirmation sheet's answer in the main window while it draws the pages: true when the
/// question was the pages' ([`crate::palette::Asks`] for [`State`] asks here first).
pub fn answer(s: &mut State, yes: bool) -> bool {
    match &mut s.settings_ui.inline {
        Some(m) if m.confirm.is_some() => {
            m.answer(yes);
            true
        }
        _ => false,
    }
}

/// Closes the window.
pub fn close(s: &mut State) {
    s.settings_ui.inline = None;
    let handle = {
        let mut hub = s.settings_ui.hub.borrow_mut();
        hub.open = false;
        hub.handle.take()
    };
    if let Some(h) = handle {
        h.close();
    }
}

/// Every main-window poll: applies the window's edits, and hands it the facts when they changed.
pub fn poll(s: &mut State) -> bool {
    let mut changes = std::mem::take(&mut s.settings_ui.hub.borrow_mut().changes);
    let mut changed = false;
    if let Some(m) = &mut s.settings_ui.inline {
        changes.append(&mut m.outbox);
        // A pin's answer queues a re-read: run until nothing is left (once more at most).
        while !m.policy.connected() && m.policy.run_queued() {
            changed |= m.policy.tick();
        }
        changed |= m.policy.tick();
    }
    changed |= !changes.is_empty();
    for c in changes {
        apply(s, c);
    }
    if !s.settings_ui.is_open() {
        s.settings_ui.sent = None;
        return changed;
    }
    let now = facts(s);
    if s.settings_ui.sent.as_ref() == Some(&now) {
        return changed;
    }
    s.settings_ui.sent = Some(now.clone());
    if let Some(m) = &mut s.settings_ui.inline {
        m.refresh(now);
        return true;
    }
    let mut hub = s.settings_ui.hub.borrow_mut();
    hub.facts = Some(now);
    if let Some(w) = &hub.waker {
        w();
    }
    changed
}

/// ⌘, in the main window (the menu item's shortcut comes here first), and Escape or ⌘W while it
/// draws the pages itself.
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    if is_open_key(k) {
        open(s, tx);
        tx.request_poll();
        return true;
    }
    if k.key == Key::Escape && answer(s, false) {
        return true;
    }
    if s.settings_ui.inline.is_some() && (k.key == Key::Escape || is_close_key(k)) {
        close(s);
        return true;
    }
    false
}

fn is_open_key(k: &KeyEvent) -> bool {
    k.key == Key::Command(',') && !k.mods.shift && !k.mods.alt
}

fn is_close_key(k: &KeyEvent) -> bool {
    k.key == Key::Command('w') && !k.mods.shift && !k.mods.alt
}

// ----- the native window -------------------------------------------------------------------------

/// The window's own state.
pub struct Window {
    hub: Rc<RefCell<Hub>>,
    pub model: Model,
    /// Whether the window lacks the focus: its title band dims on Windows (#2017).
    inactive: bool,
}

impl Default for Window {
    fn default() -> Self {
        Window { hub: Rc::default(), model: Model::new(Facts::default()), inactive: false }
    }
}

impl crate::palette::Asks for Window {
    fn answer(&mut self, yes: bool) {
        self.model.answer(yes);
    }
}

impl Host for Window {
    fn model(&mut self) -> Option<&mut Model> {
        Some(&mut self.model)
    }

    fn text(&mut self, at: fn(&mut Model) -> &mut TextEdit) -> &mut TextEdit {
        at(&mut self.model)
    }
}

fn spec(w: Window) -> rune::WindowSpec<Window> {
    let h = crate::host_terms::HOST;
    let size = window_size(h);
    let spec = AppSpec::<Window> {
        setup: Some(setup_window),
        poll: Some(poll_window),
        on_key: Some(window_key),
        min_size: Some(size),
        ..AppSpec::new(TITLE, size, Window::default, window_view)
    };
    // Mica behind the pages on Windows 11 (#2019), as the main window has it.
    let app = rune::App::new(spec).on_close(on_window_close).on_focus(on_window_focus).window_backdrop(crate::host_look::backdrop());
    // Windows: Rune's titlebar over the window's own band (#2017); macOS and Linux keep the
    // native title bar.
    let app = match crate::window_frame::titlebar_on(h) {
        Some(titlebar) => app.titlebar(titlebar),
        None => app,
    };
    let options = rune::WindowOptions::default().min_size(size).max_size(size);
    rune::WindowSpec::from_app("settings", app).state(w).options(crate::host_look::options(Some(options)).unwrap_or_default())
}

/// The native window's size on `h`: [`SIZE`] for the pages, and on Windows the title band above
/// them ([`window_band`]), which takes the native title bar's place inside the window.
pub(crate) fn window_size(h: crate::host_terms::Host) -> (f32, f32) {
    let band = if crate::window_frame::titlebar_on(h).is_some() { crate::window_frame::title_h_on(h) } else { 0.0 };
    (SIZE.0, SIZE.1 + band)
}

/// The native window's title band on Windows (#2017, docs/design/desktop-windows.md "Window
/// frame"): the title "Settings" at its left, no menu bar, as Windows' Settings app; its blank
/// part moves the window, and it ends before Rune's caption buttons (`caption` points). Its title
/// is in `ink`, dimmed while the window is inactive. macOS and Linux keep the native title bar, so
/// none.
fn window_band(caption: f32, ink: Color) -> Option<El> {
    crate::window_frame::titlebar_on(crate::window_frame::host())?;
    let band = row()
        .key("settings-window-band")
        .w_full()
        .h(crate::panes::title_h())
        .min_h(crate::panes::title_h())
        .pl(16.0)
        .pr(caption.max(0.0))
        .center_y()
        .child(text(TITLE).key("settings-window-title").font(type_ramp::label()).color(ink));
    Some(crate::panes::drag_band(band))
}

fn setup_window(w: &mut Window, waker: Waker) {
    w.hub.borrow_mut().waker = Some(waker.clone());
    w.model.policy.connect(waker);
}

/// The window's poll: takes the main window's facts, sends its edits, takes in the policy's calls,
/// and keeps its title on the page.
fn poll_window(w: &mut Window, _: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    let go = w.hub.borrow_mut().go.take();
    if let Some(page) = go {
        w.model.go(page);
        changed = true;
    }
    let facts = w.hub.borrow_mut().facts.take();
    if let Some(f) = facts {
        w.model.refresh(f);
        changed = true;
    }
    if !w.model.outbox.is_empty() {
        let mut hub = w.hub.borrow_mut();
        hub.changes.append(&mut w.model.outbox);
        if let Some(main) = &hub.main_waker {
            main();
        }
        changed = true;
    }
    changed |= w.model.policy.tick();
    tx.set_title(w.model.page.title());
    changed
}

/// ⌘W closes the window; ⌘, keeps it (it's already here); Escape cancels a question.
fn window_key(w: &mut Window, k: &KeyEvent, _: &mut Tx) -> bool {
    if k.key == Key::Escape && w.model.confirm.is_some() {
        w.model.answer(false);
        return true;
    }
    if is_close_key(k) {
        let handle = w.hub.borrow().handle.clone();
        if let Some(h) = handle {
            h.close();
        }
        return true;
    }
    is_open_key(k)
}

fn on_window_close(w: &mut Window, _: &mut Tx) {
    let mut hub = w.hub.borrow_mut();
    hub.open = false;
    hub.handle = None;
    hub.waker = None;
    hub.changes.append(&mut w.model.outbox);
}

/// The window gained or lost the focus: its title band dims while it is inactive (#2017).
fn on_window_focus(w: &mut Window, focused: bool, _: &mut Tx) {
    w.inactive = !focused;
}

fn window_view(w: &Window, cx: &mut Cx<Window>) -> El {
    let f = &w.model.facts;
    let host = crate::host_look::HostLook::resolve(f.look, f.dark, f.contrast, crate::host_look::Sys::read(cx));
    crate::host_look::begin_frame(host);
    // Windows' text size (#2020), as the main window follows it.
    cx.zoom(crate::host_look::text_zoom(host.windows(), cx.system_text_scale(), None));
    crate::host_look::apply_focus_visual(cx);
    let t = host.theme();
    // The frame's facts (#2017): this build's host, and what the caption buttons take.
    crate::window_frame::begin_frame(None, cx.chrome_insets());
    // An inactive window dims its title and caption glyphs on Windows, as Windows does (#2017).
    let inactive = crate::window_frame::inactive_ink(crate::window_frame::host(), !w.inactive, host.dark, host.contrast);
    if let Some(ink) = inactive {
        cx.caption_color(ink);
    }
    col()
        .key("settings-window")
        .w_full()
        .h_full()
        .fill(if host.windows() { host.window_fill() } else { t.bg })
        .children(window_band(cx.chrome_insets().trailing, inactive.unwrap_or(t.text)))
        .child(content::<Window>(&w.model, t))
        .children(w.model.confirm.as_ref().map(|(tool, _)| crate::palette::sheet::<Window>(tool, w.model.facts.dark, t)))
}

/// The pages drawn over the main window where there are no native windows: the window's own
/// content in a frame with its title, over a dimmed main window.
pub fn overlay(s: &State, t: Theme) -> Option<El> {
    let m = s.settings_ui.inline.as_ref()?;
    let title = row()
        .key("settings-titlebar")
        .w_full()
        .h(crate::panes::title_h())
        .center()
        .child(text(m.page.title()).key("settings-title").font(type_ramp::title()).color(t.text));
    let frame = col()
        .key("settings-frame")
        .role("dialog")
        .label(TITLE)
        .w(SIZE.0)
        .h(SIZE.1 + crate::panes::title_h())
        .radius(radius::LG)
        .fill(t.bg)
        .border(1.0, t.card_border)
        .shadow(8.0, 24.0, Color::BLACK.alpha(0.5))
        .clip_rounded(radius::LG)
        .child(title)
        .child(content::<State>(m, t))
        .children(m.confirm.as_ref().map(|(tool, _)| crate::palette::sheet::<State>(tool, m.facts.dark, t)));
    Some(
        col()
            .key("settings-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(Color::BLACK.alpha(0.45))
            .center()
            .modal(false, |s: &mut State| {
                if !answer(s, false) {
                    close(s);
                }
            })
            .child(frame),
    )
}

// ----- the pages ---------------------------------------------------------------------------------

/// The toolbar and the open page.
fn content<W: Host>(m: &Model, t: Theme) -> El {
    let body = match m.page {
        Page::General => general::<W>(m, t),
        Page::Layout => layout::<W>(m, t),
        Page::Android => android::<W>(m, t),
        Page::Network => network::<W>(m, t),
        Page::Tooling => tooling::<W>(m, t),
        Page::Api => api(m, t),
    };
    col().w_full().grow(1.0).min_h(0.0).child(toolbar::<W>(m, t)).child(el().w_full().h(1.0).fill(t.separator)).child(
        col()
            .key(format!("settings-page-{}", m.page.id()))
            .w_full()
            .padding(20.0)
            .gap(16.0)
            .child(body)
            .scroll(rune::ScrollSpec { stick_bottom: false })
            .grow(1.0)
            .shrink()
            .min_h(0.0),
    )
}

/// The toolbar: one button per page, the open one marked, as the guidelines ask.
fn toolbar<W: Host>(m: &Model, t: Theme) -> El {
    let buttons = Page::ALL.into_iter().map(|p| {
        let on = p == m.page;
        col()
            .key(format!("settings-tab-{}", p.id()))
            .role("tab")
            .label(p.name())
            // Focusable, so the group's arrows reach the tabs, as the sidebar's tab bar's do.
            .focusable(true)
            .focus_selected(on)
            .w(84.0)
            .h(52.0)
            .gap(3.0)
            .center()
            .radius(radius::SM)
            .fill(if on { t.control_off } else { Color::TRANSPARENT })
            .hover_fill(t.hover)
            .on_press(edit::<W>(move |m| m.go(p)))
            .child(rune::icon(p.icon(), 18.0).color(if on { tok::accent(0, true) } else { t.text }))
            .child(text(p.name()).font(type_ramp::label()).color(if on { t.text } else { t.text_secondary }))
    });
    row().key("settings-toolbar").role("tablist").label(TITLE).focus_group().w_full().py(8.0).gap(4.0).center().children(buttons)
}

/// A labeled group: the label on the left, the controls and their notes on the right.
fn group(key: &str, label: &str, controls: Vec<El>, t: Theme) -> El {
    row()
        .key(format!("settings-group-{key}"))
        .w_full()
        .gap(16.0)
        .child(text(label.to_owned()).font(type_ramp::body()).color(t.text).w(150.0).padding(4.0))
        .child(col().grow(1.0).shrink().min_w(0.0).gap(8.0).children(controls))
}

fn note(key: &str, line: impl Into<String>, t: Theme) -> El {
    text(line.into()).key(format!("settings-{key}")).font(type_ramp::label()).color(t.text_secondary).wrap()
}

fn error(key: &str, line: &str) -> El {
    text(line.to_owned()).key(format!("settings-{key}")).font(type_ramp::label()).color(tok::accent(2, true)).wrap()
}

fn button<W: Host>(key: &str, label: &str, enabled: bool, t: Theme, on: impl Fn(&mut Model) + 'static) -> El {
    let b = row()
        .key(format!("settings-{key}"))
        .role("button")
        .label(label.to_owned())
        .disabled(!enabled)
        .h(26.0)
        .px(12.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .child(text(label.to_owned()).font(type_ramp::label()).color(if enabled { t.text } else { t.text_secondary }));
    if enabled { b.on_press(edit::<W>(on)) } else { b }
}

/// One choice of a set: the open one filled with the accent.
fn segment<W: Host>(key: String, label: &str, on: bool, enabled: bool, t: Theme, press: impl Fn(&mut Model) + 'static) -> El {
    let s = row()
        .key(key)
        .role("radio")
        .label(label.to_owned())
        .checked(on)
        .disabled(!enabled)
        .h(26.0)
        .px(12.0)
        .center_y()
        .radius(radius::SM)
        .fill(if on { tok::accent(0, true) } else { t.control_off })
        .child(text(label.to_owned()).font(type_ramp::label()).color(if enabled || on { t.text } else { t.text_secondary }));
    if enabled { s.on_press(edit::<W>(press)) } else { s }
}

/// A one-line field that saves on Return and when it loses focus.
fn field<W: Host>(
    key: &str,
    label: &str,
    value: &TextEdit,
    placeholder: &str,
    t: Theme,
    at: fn(&mut Model) -> &mut TextEdit,
    save: fn(&mut Model),
) -> El {
    rune::text_input(value, type_ramp::body())
        .key(format!("settings-{key}"))
        .label(label.to_owned())
        .single_line()
        .placeholder(placeholder.to_owned(), t.text_secondary)
        .color(t.text)
        .w_full()
        .px(8.0)
        .py(5.0)
        .radius(radius::SM)
        .fill(t.control_off)
        .on_edit(move |w: &mut W| w.text(at))
        .on_submit(move |w: &mut W, _: &mut Tx| {
            if let Some(m) = w.model() {
                save(m);
            }
        })
        .on_focus_change(move |w: &mut W, focused: bool, _: &mut Tx| {
            if !focused && let Some(m) = w.model() {
                save(m);
            }
        })
}

fn general<W: Host>(m: &Model, t: Theme) -> El {
    let shots = {
        let mut c = vec![
            field::<W>("screenshot-dir", "Screenshot folder", &m.shots, "The Desktop", t, |m| &mut m.shots, Model::save_shots),
            row().gap(8.0).child(button::<W>("screenshot-desktop", "Use the Desktop", m.facts.settings.screenshot_dir.is_some(), t, |m| {
                m.shots = TextEdit::new("");
                m.save_shots();
            })),
        ];
        c.push(match &m.shots_error {
            Some(e) => error("screenshot-dir-error", e),
            None => note(
                "screenshot-dir-note",
                format!(
                    "Where {} saves the screen. Empty is the Desktop; {} saves.",
                    crate::shortcut_label::SCREENSHOT.label(),
                    crate::shortcut_label::label("return")
                ),
                t,
            ),
        });
        c
    };
    let current = crate::list::SORTS.iter().find(|k| k.id == m.facts.settings.device_sort).map_or(crate::list::SORTS[0].id, |k| k.id);
    let sorts = row().gap(6.0).children(crate::list::SORTS.iter().map(|k| {
        let id = k.id;
        segment::<W>(format!("settings-sort-{id}"), k.label, current == id, true, t, move |m| {
            m.outbox.push(Change::Sort(id.to_owned()));
        })
    }));
    col().w_full().gap(18.0).child(group("screenshots", "Screenshots", shots, t)).child(group(
        "sort",
        "Device list order",
        vec![sorts, note("sort-note", "How the device list sorts its groups.", t)],
        t,
    ))
}

fn layout<W: Host>(m: &Model, t: Theme) -> El {
    let f = &m.facts;
    let locked = f.layout_env.is_some();
    let chosen = if locked { Layout::saved(&f.settings.layout) } else { f.layout };
    let layouts = row().gap(6.0).children(LAYOUTS.into_iter().map(|l| {
        segment::<W>(format!("settings-layout-{}", l.id()), layout_name(l), chosen == l, true, t, move |m| {
            m.outbox.push(Change::Layout(l));
        })
    }));
    let mut window = vec![layouts, note("layout-about", layout_about(chosen), t)];
    if let Some(env) = &f.layout_env {
        window.push(note("layout-env", format!("SIMEE_LAYOUT={env} chooses the layout now; this choice is kept for when it is unset."), t));
    }
    let s = &f.settings;
    let widths = s.sidebar.width != 0.0 || s.inspector.width != 0.0;
    let tools = s.tool_layout.order.len() + s.tool_layout.collapsed.len() + s.tool_layout.hidden.len() > 0;
    let hidden = s.hidden_devices.len() + s.hidden_groups.len();
    let defaults = vec![
        row()
            .gap(8.0)
            .child(button::<W>("reset-widths", "Reset pane widths", widths, t, |m| m.press(Ask::Change(Change::ResetPaneWidths))))
            .child(button::<W>("reset-sections", "Reset Tools sections", tools, t, |m| m.press(Ask::Change(Change::ResetToolSections)))),
        row().gap(8.0).child(button::<W>(
            "show-hidden",
            &if hidden == 0 { "No hidden devices".to_owned() } else { format!("Show {hidden} hidden in the list") },
            hidden > 0,
            t,
            |m| m.press(Ask::Change(Change::ShowHiddenDevices)),
        )),
        note(
            "defaults-note",
            "The device list and the inspector at their default widths; the Tools pane's sections in their order, open and shown (pinned tools stay); every hidden device and group back in the list.",
            t,
        ),
    ];
    col().w_full().gap(18.0).child(group("window-layout", "Window layout", window, t)).child(group("defaults", "Panes", defaults, t))
}

fn android<W: Host>(m: &Model, t: Theme) -> El {
    let f = &m.facts;
    let mut ports = vec![field::<W>("emu-ports", "Console ports", &m.ports, "5554-5682 (stock's)", t, |m| &mut m.ports, Model::save_ports)];
    ports.push(match &m.ports_error {
        Some(e) => error("emu-ports-error", e),
        None => note(
            "emu-ports-note",
            "The console ports the window's Android boots pick from, each with the adb port after it: an even first port, such as 5700-5798, keeps them apart from a stock emulator's. Empty is stock's range. It takes effect the next time simee starts.",
            t,
        ),
    });
    if let Some(env) = &f.ports_env {
        ports.push(note("emu-ports-env", format!("{}={env} chooses the ports over this setting.", PORTS_VAR), t));
    }
    if !f.ports_now.is_empty() {
        ports.push(note("emu-ports-now", format!("In use now: {}", f.ports_now), t));
    }
    let metal = f.settings.android_gpu_metal;
    let macos = cfg!(target_os = "macos");
    let renderers = row().gap(6.0).children([(false, "Default"), (true, "Metal, zero-copy")].map(|(on, label)| {
        segment::<W>(format!("settings-android-gpu-{}", if on { "metal" } else { "default" }), label, metal == on, macos, t, move |m| {
            if m.facts.settings.android_gpu_metal != on {
                m.outbox.push(Change::AndroidGpuMetal(on));
            }
        })
    }));
    let about = if macos {
        "Metal starts emu with -gpu metal: each full-size frame comes as the emulator's IOSurface and the window draws it as is, with no readback and no copy (the HUD's zero-copy count). Default reads every frame back into pixels. It applies to the next boot from this window; a running emulator keeps its renderer."
    } else {
        "emu's Metal renderer, whose frames this window shows zero-copy, needs macOS: boots here use the default renderer."
    };
    let in_use = match &f.sdk_root {
        Some(p) => format!("In use now: {}", p.display()),
        None => "No Android SDK found.".to_owned(),
    };
    let mut sdk = vec![
        row()
            .gap(8.0)
            .child(button::<W>("android-sdk-choose", "Choose SDK folder…", true, t, |m| m.outbox.push(Change::ChooseSdkFolder))),
        note("android-sdk-now", in_use, t),
        note("android-sdk-note", "The Android SDK the desktop app, the CLI and the MCP server use, saved in simee's own config.", t),
    ];
    // The variable's note says it wins, so no fixed sentence says it again.
    if let Some(env) = &f.sdk_env {
        sdk.push(note("android-sdk-env", env.clone(), t));
    }
    if let Some(said) = &f.sdk_message {
        sdk.push(note("android-sdk-said", said.clone(), t));
    }
    col().w_full().gap(18.0).child(group("sdk", "SDK location", sdk, t)).child(group("ports", "Emulator ports", ports, t)).child(group(
        "android-gpu",
        "Screen frames",
        vec![renderers, note("android-gpu-note", about, t)],
        t,
    ))
}

fn tooling<W: Host>(m: &Model, t: Theme) -> El {
    let p = &m.policy;
    let busy = p.busy();
    let classes: Vec<El> = CLASSES
        .iter()
        .map(|&(class, label, about)| {
            let (set, now) = p.mode(class);
            let modes = row().gap(6.0).children(MODES.iter().map(|&(mode, name)| {
                segment::<W>(format!("settings-policy-{class}-{mode}"), name, set == Some(mode), !busy && p.report.is_some(), t, move |m| {
                    m.press(Ask::Policy(class, mode));
                })
            }));
            let effect = match (set, now) {
                (Some(s), Some(n)) if s != n => {
                    format!("{about}. Set to {s}, it {} for now: auto needs a lock file naming the exact revisions.", does(n))
                }
                _ => format!("{about}."),
            };
            group(&format!("policy-{class}"), label, vec![modes, note(&format!("policy-{class}-note"), effect, t)], t)
        })
        .collect();
    let report = p.report.as_ref();
    let window_now = report.and_then(|r| r["policy"]["window"].as_str()).unwrap_or("");
    let window = vec![
        field::<W>("policy-window", "Maintenance window", &m.window, if window_now.is_empty() { "HH:MM-HH:MM" } else { window_now }, t, |m| &mut m.window, |m| {
            if !m.window.text.trim().is_empty() {
                let typed = m.window.text.clone();
                m.policy.set_window(&typed);
                m.window = TextEdit::new("");
            }
        }),
        row().gap(8.0).child(button::<W>("policy-window-clear", "No window", !busy && !window_now.is_empty(), t, |m| m.policy.set_window("none"))),
        note(
            "policy-window-note",
            match window_now {
                "" => "An auto apply runs only while no device uses the package. A window (local time, may wrap midnight) lets it run then too.".to_owned(),
                w => format!("An auto apply also runs from {w}, local time."),
            },
            t,
        ),
    ];
    let lock = report.map(|r| &r["lock"]);
    let lock_line = match lock {
        None => "Reading…".to_owned(),
        Some(l) if l["error"].is_string() => {
            format!("{}: {}", l["path"].as_str().unwrap_or("lock"), l["error"].as_str().unwrap_or_default())
        }
        Some(l) if l["exists"] == true => {
            let drift = l["drift"].as_array().map_or(0, Vec::len);
            let packages = l["packages"].as_u64().unwrap_or(0);
            let drifted =
                if drift == 0 { "all match what is installed".to_owned() } else { format!("{drift} differ from what is installed") };
            format!("{}: {packages} packages, {drifted}", l["path"].as_str().unwrap_or("lock"))
        }
        Some(l) => format!("No lock file at {}", l["path"].as_str().unwrap_or("its default path")),
    };
    let has_lock = lock.is_some_and(|l| l["exists"] == true);
    let locks = vec![
        note("policy-lock", lock_line, t),
        row().gap(8.0).child(button::<W>(
            "policy-snapshot",
            "Write a lock from what is installed",
            !busy && report.is_some() && !has_lock,
            t,
            |m| m.policy.snapshot_lock(),
        )),
    ];
    let pins = p.pins();
    let mut pin_rows: Vec<El> = pins
        .iter()
        .map(|id| {
            let item = id.clone();
            row()
                .key(format!("settings-pin-{id}"))
                .w_full()
                .gap(8.0)
                .center_y()
                .child(rune::icon(&icons::PIN, 13.0).color(t.text_secondary))
                .child(text(id.clone()).font(type_ramp::mono_caption()).color(t.text).grow(1.0))
                .child(button::<W>(&format!("unpin-{id}"), "Unpin", !busy, t, move |m| m.policy.pin(&item, true)))
        })
        .collect();
    if pins.is_empty() {
        pin_rows.push(note("pins-none", "Nothing is pinned.", t));
    }
    pin_rows.push(field::<W>(
        "pin",
        "Pin a package",
        &m.pin,
        "Package id: platform-tools, a system image's id",
        t,
        |m| &mut m.pin,
        |m| {
            let id = m.pin.text.trim().to_owned();
            if !id.is_empty() {
                m.policy.pin(&id, false);
                m.pin = TextEdit::new("");
            }
        },
    ));
    pin_rows.push(note("pins-note", "A pinned package is never downloaded, applied or deleted. Return pins what is typed.", t));
    let mut out = col()
        .w_full()
        .gap(18.0)
        .child(note(
            "policy-about",
            "Whether tooling updates and cleanup ask first, for every device on this host. The CLI and MCP clients follow the same policy.",
            t,
        ))
        .children(classes)
        .child(group("policy-window", "Maintenance window", window, t))
        .child(group("policy-lock", "Lock file", locks, t))
        .child(group("pins", "Pins", pin_rows, t));
    if let Some(e) = &p.error {
        out = out.child(error("policy-error", e));
    }
    if let Some(e) = report.and_then(|r| r["state_error"].as_str()) {
        out = out.child(error("policy-state-error", e));
    }
    out
}

/// A SHA-256 as certificate viewers write it: colon-separated uppercase pairs, in two halves of
/// 16 so the line wraps between them in the page's width.
fn fingerprint(sha: &str) -> String {
    let pairs: Vec<String> = sha.as_bytes().chunks(2).map(|p| String::from_utf8_lossy(p).to_uppercase()).collect();
    pairs.chunks(16).map(|h| h.join(":")).collect::<Vec<_>>().join(" ")
}

/// One device's line on the Network page: inspecting through its proxy, or left over by a simee
/// that exited, and whether it was given an older CA than the one on disk.
fn device_state(d: &Value) -> String {
    let line = match (d["inspecting"] == true, d["proxy_port"].as_u64()) {
        (true, Some(port)) => format!("Inspecting through its proxy on 127.0.0.1:{port}"),
        (true, None) => "Inspecting".to_owned(),
        (false, _) => "Left over by a simee that exited: Clean up in its Network pane removes the CA and its proxy setting".to_owned(),
    };
    if d["current"] == true { line } else { format!("{line}. It was given an older CA.") }
}

fn network<W: Host>(m: &Model, t: Theme) -> El {
    let p = &m.policy;
    let report = p.ca.as_ref();
    let mut ca: Vec<El> = match report.map(|r| &r["ca"]) {
        None if p.ca_reading => vec![note("ca-reading", "Reading…", t)],
        None => Vec::new(),
        Some(c) if !c.is_object() => vec![note(
            "ca-none",
            "No simee inspection CA on this host yet. Inspect HTTPS, in a device's Network pane, makes one; every device inspected after that is given the same CA.",
            t,
        )],
        Some(c) => {
            let expires = c["expires"].as_str().unwrap_or_default();
            vec![
                text(c["label"].as_str().unwrap_or("simee inspection CA").to_owned())
                    .key("settings-ca-name")
                    .font(type_ramp::body())
                    .color(t.text),
                text(format!("SHA-256 {}", fingerprint(c["sha256"].as_str().unwrap_or_default())))
                    .key("settings-ca-sha256")
                    .font(type_ramp::mono_caption())
                    .color(t.text_secondary)
                    .wrap(),
                if c["expired"] == true {
                    error("ca-expires", &format!("Expired {expires}: the next Inspect HTTPS makes a new one"))
                } else {
                    note("ca-expires", format!("Expires {expires}"), t)
                },
                note(
                    "ca-file",
                    format!(
                        "Its certificate is {}; the key beside it never leaves this host.",
                        c["certificate"].as_str().unwrap_or_default()
                    ),
                    t,
                ),
            ]
        }
    };
    ca.push(row().gap(8.0).child(button::<W>("ca-refresh", "Refresh", !p.ca_reading, t, |m| m.policy.read_ca())));
    if let Some(e) = &p.ca_error {
        ca.push(error("ca-error", e));
    }
    let devices = report.and_then(|r| r["devices"].as_array()).map(Vec::as_slice).unwrap_or_default();
    let mut rows: Vec<El> = devices
        .iter()
        .map(|d| {
            let (platform, device) = (d["platform"].as_str().unwrap_or_default(), d["device"].as_str().unwrap_or_default());
            let key = format!("ca-device-{platform}-{device}");
            let name = match platform {
                "android" => "Android",
                "ios" => "iOS",
                other => other,
            };
            col()
                .w_full()
                .gap(2.0)
                .child(text(format!("{device} ({name})")).key(format!("settings-{key}")).font(type_ramp::body()).color(t.text))
                .child(note(&format!("{key}-state"), device_state(d), t))
        })
        .collect();
    if report.is_some() && devices.is_empty() {
        rows.push(note("ca-devices-none", "No device has been given a simee CA.", t));
    }
    col()
        .w_full()
        .gap(18.0)
        .child(note(
            "ca-about",
            "Inspect HTTPS decrypts a device's traffic through a proxy on this host, with one CA this host makes and every inspected device trusts. A device's own Inspect HTTPS and trust store are in its Network and Certificates panes.",
            t,
        ))
        .child(group("ca", "Inspection CA", ca, t))
        .child(group("ca-devices", "Devices given it", rows, t))
}

fn api(m: &Model, t: Theme) -> El {
    let f = &m.facts;
    let (state, line) = match (&f.socket, &f.socket_error) {
        (Some(sock), _) => ("On", format!("This window serves the simee API on {sock}: scripts and `simee` reach its devices there.")),
        (None, Some(why)) => ("Off", format!("This window isn't serving the simee API: {why}")),
        (None, None) => ("Off", "This window isn't serving the simee API.".to_owned()),
    };
    let api = vec![
        text(state.to_owned()).key("settings-api-state").font(type_ramp::title()).color(if f.socket.is_some() {
            tok::accent(4, true)
        } else {
            t.text_secondary
        }),
        note("api-line", line, t),
        note("api-env", "SIMEE_SOCKET, set before simee starts, serves it on another path.", t),
    ];
    let mcp = vec![
        note(
            "mcp-serve",
            "`simee mcp` serves this host's devices to MCP clients over stdio, through the same methods; `simee mcp install` adds it to a client.",
            t,
        ),
        note(
            "mcp-policy",
            "What a client may do (devices, toolsets, read-only) is `simee mcp`'s flags or a policy file (--policy); every call is audited in simee's state directory.",
            t,
        ),
    ];
    let file = match &f.settings_file {
        Some(p) => format!("These settings are kept in {}.", p.display()),
        None => "These settings aren't saved in this session.".to_owned(),
    };
    col().w_full().gap(18.0).child(group("api", "API", api, t)).child(group("mcp", "MCP", mcp, t)).child(group(
        "file",
        "Settings file",
        vec![note("file-line", file, t)],
        t,
    ))
}

// ----- scenes ------------------------------------------------------------------------------------

/// The fake API the scenes' Tooling page reads: a policy with one class on auto and no lock.
fn scene_call(_: &mut Session, method: &str, _: &Value) -> Result<Value, String> {
    match method {
        "tooling_policy" => Ok(json!({
            "policy": {"download": "auto", "apply": "ask", "delete": "never", "window": "02:00-05:00"},
            "effective": {"download": "ask", "apply": "ask", "delete": "never"},
            "lock": {"path": "~/.simee/tooling/simee-tooling.lock", "exists": false, "packages": null},
            "pins": ["platform-tools", "system-images;android-36;google_apis;arm64-v8a"],
            "note": "`auto` needs a lock file that names the exact revisions: until one reads, those classes ask",
        })),
        "inspect_ca" => Ok(json!({
            "ca": {"label": "simee inspection CA 1a2b3c4d", "subject": "CN=simee inspection CA 1a2b3c4d, O=simee",
                "sha256": "f17c965e96132e569f8973da929c0c14380c63753a5c579dc1f9d0b03c614bf0",
                "expires": "2027-12-31", "expired": false, "certificate": "~/.simee/inspect/ca.pem"},
            "directory": "~/.simee/inspect",
            "devices": [
                {"platform": "ios", "device": "iPhone-17", "inspecting": true, "proxy_port": 50123, "current": true},
                {"platform": "android", "device": "pixel_9", "inspecting": false, "proxy_port": 50200, "current": false},
            ],
        })),
        other => Err(format!("{other} isn't in the scene")),
    }
}

fn scene_on(s: &mut State, page: Page, dark: bool) {
    crate::demo(s);
    s.dark = dark;
    s.socket = Some("/tmp/simee-desktop.sock".into());
    s.settings_ui.ports_now = "5554-5682".into();
    s.prefs.current.settings_page = page.id().into();
    s.prefs.current.screenshot_dir = Some(PathBuf::from("/Users/me/Pictures/simee"));
    s.prefs.current.hidden_devices = vec!["A2".into()];
    s.prefs.current.sidebar.width = 300.0;
    let mut m = Model::new(facts(s));
    m.policy = Policy::with_call(scene_call);
    m.policy.read();
    m.policy.read_ca();
    m.policy.run_queued();
    m.policy.tick();
    s.settings_ui.sent = Some(facts(s));
    s.settings_ui.inline = Some(m);
    s.actions.clear();
    s.status = None;
}

/// `settings`: the Settings window on its General page, over the demo.
pub fn scene(s: &mut State) {
    scene_on(s, Page::General, true);
}

/// `settings-light`: the General page in the light theme.
pub fn light_scene(s: &mut State) {
    scene_on(s, Page::General, false);
}

/// `settings-layout`: the Layout page, with pane widths, and a hidden device to show again.
pub fn layout_scene(s: &mut State) {
    scene_on(s, Page::Layout, true);
}

/// `settings-android`: the Android page with a console-port range typed wrong.
pub fn android_scene(s: &mut State) {
    scene_on(s, Page::Android, true);
    if let Some(m) = &mut s.settings_ui.inline {
        m.ports = TextEdit::new("5701-5798");
        m.save_ports();
    }
}

/// `settings-tooling`: the tooling policy, one class set to auto with no lock, and two pins.
pub fn tooling_scene(s: &mut State) {
    scene_on(s, Page::Tooling, true);
}

/// `settings-tooling-light`: the same in the light theme.
pub fn tooling_light_scene(s: &mut State) {
    scene_on(s, Page::Tooling, false);
}

/// `settings-confirm`: the Tooling page asking before cleanup may delete without asking.
pub fn confirm_scene(s: &mut State) {
    scene_on(s, Page::Tooling, true);
    if let Some(m) = &mut s.settings_ui.inline {
        m.press(Ask::Policy("delete", "auto"));
    }
}

/// `settings-network`: the host's inspection CA, one device inspecting and one left over.
pub fn network_scene(s: &mut State) {
    scene_on(s, Page::Network, true);
}

/// `settings-network-light`: the same in the light theme.
pub fn network_light_scene(s: &mut State) {
    scene_on(s, Page::Network, false);
}

/// `settings-api`: the API and MCP page.
pub fn api_scene(s: &mut State) {
    scene_on(s, Page::Api, true);
}

pub const SCENES: [crate::Scene; 10] = [
    ("settings", scene),
    ("settings-light", light_scene),
    ("settings-layout", layout_scene),
    ("settings-android", android_scene),
    ("settings-network", network_scene),
    ("settings-network-light", network_light_scene),
    ("settings-tooling", tooling_scene),
    ("settings-tooling-light", tooling_light_scene),
    ("settings-api", api_scene),
    ("settings-confirm", confirm_scene),
];

#[cfg(test)]
mod tests;
