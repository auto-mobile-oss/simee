//! Moving an app between a device and Host App (#6472, part of #6465): an app that runs as one
//! process on this computer, with no emulator.
//!
//! - **Open in Host App**: in the device header, the device's menu and the menu bar. It takes the
//!   app in front of a running device. [`watch`] asks `host_app {from_device, dry_run}` whether it
//!   can work, so the action is dimmed with the API's reason and never hidden. A press asks
//!   `host_app_setup {dry_run}` what is missing: nothing, and the app opens; else the components
//!   sheet ([`Setup`]) lists each with its size, the license to read, and one button to get them.
//! - **The result** ([`Run`]): the app's picture and elements, how many answers were stand-ins,
//!   Run Again and Send to Device…. It gives way to a live window once runs stay (#5838, #6473).
//! - **Send to Device…** ([`Picker`]): `host_app_push {dry_run}` lists the devices, shut-down ones
//!   included, those that can't take the app dimmed with the reason; a pick installs and opens it.
//!
//! The API decides and this file shows: no check of the host, list of components or license rule
//! is made here. Getting components, opening and sending are jobs ([`crate::jobs`]), one at a
//! time, each with its progress and Cancel in its sheet or the strip under the stage ([`strip`]).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, El, Pixels, ScrollSpec, SurfaceFit, Tx, col, el, row, text};
use serde_json::{Value, json};
use sim_api::{CallHooks, Progress, Session};
use sim_core::device::{DeviceInfo, DeviceState};
use sim_core::frame::Frame;
use sim_core::platform::Platform;
use sim_core::storage::human_bytes;

use crate::panes::MenuEntry;
use crate::{Action, State, icons};

/// What the action is called, everywhere it shows.
pub const OPEN: &str = "Open in Host App";
/// What the other direction is called.
pub const SEND: &str = "Send to Device…";

/// The labels this file's jobs run under.
const GETTING: &str = "Getting what Host App needs…";
const OPENING: &str = "Opening in Host App…";
const SENDING: &str = "Sending the app…";

/// The steps of a run: what the result sheet shows.
const STEPS: [&str; 2] = ["observe", "screenshot"];

/// The result's picture in points.
const PICTURE: (f32, f32) = (250.0, 500.0);
/// The most of a list a sheet shows before it scrolls.
const LIST_MAX_H: f32 = 320.0;

// ----- what the API says --------------------------------------------------------------------------

/// Whether a device's app in front can open here, per `host_app {from_device, dry_run}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Support {
    Checking,
    /// It can. `no_data` is why its data can't come along, when it can't.
    Yes {
        no_data: Option<String>,
    },
    /// It can't, in the API's words.
    No(String),
    /// The check itself failed.
    Failed(String),
}

impl Support {
    pub fn parse(answer: Result<Value, String>) -> Support {
        let v = match answer {
            Ok(v) => v,
            Err(e) => return Support::Failed(e),
        };
        match v["supported"].as_bool() {
            Some(true) => {
                let data = &v["data"];
                let no_data = (data["supported"] != true)
                    .then(|| data["reason"].as_str().unwrap_or("This version of simee can't move an app's data yet").to_owned());
                Support::Yes { no_data }
            }
            Some(false) => Support::No(reason(&v)),
            None => Support::Failed("the answer doesn't say whether it is supported".into()),
        }
    }
}

fn reason(v: &Value) -> String {
    brief(v["reason"].as_str().unwrap_or("The API gave no reason"))
}

/// The most of a reason a tooltip shows: the launcher's goes on to name up to 30 apps.
const REASON_MAX: usize = 200;

/// `why`, cut after a whole word when it is too long for a tooltip.
fn brief(why: &str) -> String {
    let Some((end, _)) = why.char_indices().nth(REASON_MAX) else { return why.to_owned() };
    let cut = &why[..end];
    let cut = cut.rfind(' ').map_or(cut, |at| &cut[..at]);
    format!("{}…", cut.trim_end_matches([',', ':', ';', ' ']))
}

/// The license a component comes under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct License {
    pub title: String,
    pub url: Option<String>,
}

/// One component of `host_app_setup`'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// What a progress message about it begins with.
    pub id: String,
    pub name: String,
    pub status: String,
    pub bytes: Option<u64>,
    /// `bytes` is the most it can be: Apple's exact size isn't known before the download.
    pub at_most: bool,
    pub source: Option<String>,
    pub license: Option<License>,
    /// That license is still to be accepted. A dry run says so beside `would_install`, a real one as
    /// the status; a license without either was accepted before.
    pub needs_license: bool,
    /// What only the person can do (install a compiler, Xcode).
    pub action: Option<String>,
    /// Why it has its status.
    pub reason: Option<String>,
    pub optional: bool,
    /// What an app lacks without it.
    pub without: Option<String>,
}

impl Item {
    fn parse(v: &Value) -> Option<Item> {
        let own = |k: &str| v[k].as_str().map(str::to_owned);
        let license = &v["license"];
        Some(Item {
            id: own("id")?,
            name: own("name")?,
            status: own("status")?,
            bytes: v["archive_bytes"].as_u64().or_else(|| v["archive_bytes_at_most"].as_u64()),
            at_most: v["archive_bytes"].as_u64().is_none() && v["archive_bytes_at_most"].is_u64(),
            source: own("source"),
            license: license["title"].as_str().map(|t| License { title: t.to_owned(), url: license["url"].as_str().map(str::to_owned) }),
            needs_license: v["needs_license"] == true || v["status"] == "needs_license",
            action: own("action"),
            reason: own("reason"),
            optional: v["optional"] == true,
            without: own("without"),
        })
    }

    pub fn here(&self) -> bool {
        matches!(self.status.as_str(), "have" | "installed" | "made")
    }

    /// Whether a yes gets it: not here, not refused, nothing only the person can do, and not made on
    /// this computer once the rest is there.
    pub fn gettable(&self) -> bool {
        let other = matches!(self.status.as_str(), "refused" | "needs_action" | "would_make" | "waits" | "skipped");
        !self.here() && !other && self.action.is_none()
    }

    /// What a progress message says of it, without its prefix: `id:`, or `ios:BUILD:` for an iOS
    /// runtime. `None` when the message is about something else.
    fn step(&self, message: &str) -> Option<String> {
        let rest = message.strip_prefix(self.id.as_str()).and_then(|m| m.strip_prefix(':')).or_else(|| {
            let (_build, rest) = message.strip_prefix("ios:")?.split_once(':')?;
            self.id.starts_with("ios").then_some(rest)
        })?;
        Some(rest.trim().to_owned()).filter(|m| !m.is_empty())
    }

    /// What its row says of it.
    fn says(&self) -> String {
        let state = match self.status.as_str() {
            "have" => "Here",
            "made" => "Made here",
            "would_make" => "Will be made here",
            "waits" => "Waits for the rest",
            "skipped" => "Skipped",
            "canceled" => "Canceled",
            "needs_action" => "For you to do",
            "installed" => "Installed",
            "refused" => "Not allowed",
            "failed" => "Failed",
            _ if self.action.is_some() => "For you to do",
            _ => "Missing",
        };
        let size = self.bytes.filter(|_| !self.here()).map(|b| sized(b, self.at_most));
        let optional = (self.optional && !self.here()).then(|| "optional".to_owned());
        [Some(state.to_owned()), size, optional].into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }

    /// The lines under it: what to do or what went wrong, and where it comes from.
    fn details(&self) -> Vec<String> {
        if self.here() {
            return Vec::new();
        }
        let from = self.source.as_ref().map(|s| format!("From {s}"));
        let without = self.without.as_ref().map(|w| format!("Without it: {w}"));
        [self.action.clone(), self.reason.clone(), without, from].into_iter().flatten().collect()
    }
}

/// A size to fetch: "1.6 GB", or "up to 8.0 GB" where only the most is known.
fn sized(bytes: u64, at_most: bool) -> String {
    let size = human_bytes(bytes);
    if at_most { format!("up to {size}") } else { size }
}

/// What `host_app_setup` answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Needs {
    /// Why this computer can't at all.
    pub unsupported: Option<String>,
    pub ready: bool,
    pub items: Vec<Item>,
}

impl Needs {
    pub fn parse(v: &Value) -> Needs {
        Needs {
            unsupported: (v["supported"] != true).then(|| reason(v)),
            ready: v["ready"] == true,
            items: v["items"].as_array().into_iter().flatten().filter_map(Item::parse).collect(),
        }
    }
}

/// One element of the run's screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Element {
    pub role: String,
    pub label: String,
}

/// A finished run: what the result sheet shows, and what Send to Device… sends.
#[derive(Clone, Debug)]
pub struct Run {
    pub app: App,
    /// The kept copy of the app, as `host_app_push {app}` takes it.
    pub path: Option<String>,
    /// Why the run stopped early; `None` when it did every step.
    pub stopped: Option<String>,
    pub picture: Option<Pixels>,
    pub elements: Vec<Element>,
    /// What had only a default answer, one line each.
    pub stood_in: Vec<String>,
    pub with_data: bool,
}

impl Run {
    fn parse(mut app: App, with_data: bool, v: &Value, picture: Option<Frame>) -> Run {
        let from = &v["from"];
        if let Some(id) = from["bundle_id"].as_str().or(v["package"].as_str()) {
            app.bundle_id = Some(id.to_owned());
        }
        let steps = v["steps"].as_array().map_or(&[][..], Vec::as_slice);
        let elements = steps.iter().rev().find_map(|s| s["elements"].as_array()).into_iter().flatten().filter_map(element).collect();
        let mut stood_in: Vec<String> = Vec::new();
        for one in std::iter::once(v).chain(steps).filter_map(|s| s["stood_in"].as_array()).flatten() {
            let line = match (one["kind"].as_str(), one["name"].as_str()) {
                (Some(kind), Some(name)) => format!("{kind}: {name}"),
                (None, Some(name)) => name.to_owned(),
                _ => continue,
            };
            if !stood_in.contains(&line) {
                stood_in.push(line);
            }
        }
        let status = v["status"].as_str().unwrap_or("unknown");
        let stopped = (v["ok"] == false || !matches!(status, "done" | "ok")).then(|| {
            let said = v["error"].as_str().or_else(|| steps.iter().rev().find_map(|s| s["error"].as_str()));
            said.map_or_else(|| format!("The run ended with {}", status.replace('_', " ")), str::to_owned)
        });
        Run {
            app,
            path: from["path"].as_str().map(str::to_owned),
            stopped,
            picture: picture.map(|f| Pixels::from_rgba(f.width, f.height, f.rgba)),
            elements,
            stood_in,
            with_data,
        }
    }
}

/// An element with something to read: its label, value or identifier.
fn element(v: &Value) -> Option<Element> {
    let said = |k: &str| v[k].as_str().filter(|s| !s.trim().is_empty());
    let label = said("label").or_else(|| said("value")).or_else(|| said("identifier"))?.to_owned();
    Some(Element { role: v["role"].as_str().unwrap_or("element").replace('_', " "), label })
}

/// The last step's inline picture, decoded (on the job's thread).
fn picture(v: &Value) -> Option<Frame> {
    let png = v["steps"].as_array()?.iter().rev().find_map(|s| s["screenshot"]["png"].as_str())?;
    let png = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, png).ok()?;
    sim_core::frame::decode_png(&png).ok()
}

/// A device as `host_app_push {dry_run}` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub device: String,
    pub name: String,
    pub state: String,
    /// Why it can't take the app.
    pub why: Option<String>,
}

fn targets(v: &Value) -> Result<Vec<Target>, String> {
    let all = v["devices"].as_array().ok_or("the answer lists no devices")?;
    Ok(all
        .iter()
        .filter_map(|d| {
            let device = d["device"].as_str()?.to_owned();
            Some(Target {
                name: d["name"].as_str().unwrap_or(&device).to_owned(),
                state: d["state"].as_str().unwrap_or_default().to_owned(),
                why: (d["supported"] != true).then(|| reason(d)),
                device,
            })
        })
        .collect())
}

// ----- state --------------------------------------------------------------------------------------

/// The app a move is about, and the device it comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub device: String,
    pub platform: Platform,
    /// `None` takes whichever app is in front.
    pub bundle_id: Option<String>,
}

impl App {
    /// What a sentence calls it.
    pub fn name(&self) -> String {
        self.bundle_id.as_deref().map_or_else(|| "the app in front".to_owned(), crate::app_follow::name)
    }

    /// [`App::name`] at the start of a sentence.
    fn title(&self) -> String {
        self.bundle_id.as_deref().map_or_else(|| "The app in front".to_owned(), crate::app_follow::name)
    }

    fn params(&self) -> Value {
        let mut p = json!({"from_device": self.device});
        if let Some(id) = &self.bundle_id {
            p["bundle_id"] = json!(id);
        }
        p
    }
}

/// The components sheet: what is missing before the app can open.
#[derive(Clone, Debug, PartialEq)]
pub struct Setup {
    pub app: App,
    pub with_data: bool,
    pub items: Vec<Item>,
    /// The person ticked that they accept the licenses listed.
    pub accepted: bool,
    /// What the last try said.
    pub note: Option<String>,
    /// Out of sight while the job goes on; it comes back if something is still missing.
    pub hidden: bool,
}

impl Setup {
    /// The licenses still to accept, each once.
    pub fn licenses(&self) -> Vec<License> {
        let mut out: Vec<License> = Vec::new();
        for l in self.items.iter().filter(|i| i.needs_license).filter_map(|i| i.license.clone()) {
            if !out.contains(&l) {
                out.push(l);
            }
        }
        out
    }

    fn needs_license(&self) -> bool {
        self.items.iter().any(|i| i.needs_license)
    }

    /// How many components the button gets, and their size where it is known.
    pub fn to_get(&self) -> (usize, Option<String>) {
        let items: Vec<&Item> = self.items.iter().filter(|i| i.gettable()).collect();
        let bytes: u64 = items.iter().filter_map(|i| i.bytes).sum();
        (items.len(), (bytes > 0).then(|| sized(bytes, items.iter().any(|i| i.at_most))))
    }

    /// The button: get them, or look again when what is left is the person's to do.
    pub fn button(&self) -> String {
        match self.to_get() {
            (0, _) => "Check Again".into(),
            (n, size) => {
                let what = if n == 1 { "1 Component".to_owned() } else { format!("{n} Components") };
                size.map_or_else(|| format!("Get {what}"), |size| format!("Get {what} ({size})"))
            }
        }
    }

    /// Why the button can't be pressed yet.
    pub fn why(&self) -> Option<&'static str> {
        (self.to_get().0 > 0 && self.needs_license() && !self.accepted).then_some("Read and accept the license first")
    }
}

/// The device picker.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Picker {
    /// `None` while the API is asked.
    pub devices: Option<Result<Vec<Target>, String>>,
}

/// A move that failed, and what Try Again does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub title: String,
    pub reason: String,
    retry: Retry,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Retry {
    Open { app: App, with_data: bool },
    Send,
}

/// The sheet over the window.
#[derive(Clone, Debug, PartialEq)]
pub enum Sheet {
    Setup(Setup),
    /// [`HostApp::last`], with its stand-ins listed or only counted.
    Result {
        stand_ins: bool,
    },
    Devices(Picker),
    Problem(Problem),
}

/// What a job or a question came back with.
enum Landed {
    Support { device: String, app: Option<String>, answer: Result<Value, String> },
    Checked { seq: u64, app: App, with_data: bool, answer: Result<Value, String> },
    Got { app: App, with_data: bool, answer: Result<Value, String> },
    Opened { app: App, with_data: bool, answer: Result<(Value, Option<Frame>), String> },
    Devices { seq: u64, answer: Result<Value, String> },
    Sent { device: String, answer: Result<Value, String> },
}

/// The job in flight: what its line says, its last step and its Cancel.
struct Running {
    /// Its key in [`crate::jobs`]: [`crate::jobs::HOST_APP`], or the device an app is sent to.
    key: String,
    /// "Opening Settings in Host App".
    what: String,
    /// The components being got: a step about one is shown with its name, not its id.
    items: Vec<Item>,
    progress: Arc<Mutex<Option<Progress>>>,
    cancel: Arc<AtomicBool>,
}

impl Running {
    fn canceled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn step(&self) -> Option<Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// A step's message, a component's id in it replaced by its name.
    fn says(&self, message: &str) -> String {
        let about = self.items.iter().find_map(|i| Some(format!("{}: {}", i.name, i.step(message)?)));
        about.unwrap_or_else(|| message.to_owned())
    }

    /// The line under the stage and in the sheet.
    fn line(&self) -> String {
        if self.canceled() {
            return format!("{}: canceling…", self.what);
        }
        match self.step() {
            Some(p) => format!("{}: {}{}", self.what, self.says(&p.message), count(&p)),
            None => format!("{}…", self.what),
        }
    }
}

/// " (2 of 5)" after a step's message, or " (12 MB of 40 MB)" in the phases that count bytes; empty
/// for a step that counts nothing.
fn count(p: &Progress) -> String {
    match p.total {
        None => String::new(),
        Some(n) if matches!(p.phase.as_str(), "copy" | "copying" | "downloading" | "storing") => {
            format!(" ({} of {})", human_bytes(p.done), human_bytes(n))
        }
        Some(n) => format!(" ({} of {n})", p.done),
    }
}

/// What a device was asked about, and the answer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Asked {
    app: Option<String>,
    support: Support,
}

#[derive(Default)]
pub struct HostApp {
    support: BTreeMap<String, Asked>,
    pub sheet: Option<Sheet>,
    /// The last run: what Send to Device… sends.
    pub last: Option<Run>,
    running: Option<Running>,
    /// The question whose answer still counts: closing a sheet or asking again outdates it.
    seq: u64,
    /// A check before opening is out.
    checking: bool,
    inbox: Arc<Mutex<Vec<Landed>>>,
}

impl HostApp {
    fn post(inbox: &Mutex<Vec<Landed>>, landed: Landed) {
        inbox.lock().unwrap_or_else(PoisonError::into_inner).push(landed);
    }

    /// Whether the app in front of `device` can open here, once asked.
    pub fn support(&self, device: &str) -> Option<&Support> {
        self.support.get(device).map(|a| &a.support)
    }

    /// A move is checked or under way.
    pub fn busy(&self) -> bool {
        self.running.is_some() || self.checking
    }
}

/// Asks the API on a thread of its own; `land` makes the message from the answer.
fn ask(s: &State, method: &'static str, params: Value, land: impl FnOnce(Result<Value, String>) -> Landed + Send + 'static) {
    let (call, inbox, waker) = (s.api, s.host_app.inbox.clone(), s.waker.clone());
    let run = move || {
        HostApp::post(&inbox, land(call(&mut Session::default(), method, &params)));
        if let Some(w) = waker {
            w();
        }
    };
    if let Err(e) = std::thread::Builder::new().name("simee-host-app".into()).spawn(run) {
        dlog!("simee-desktop: host app: no thread: {e}");
    }
}

/// Runs `method` as `key`'s job under `label`, with progress and Cancel. Whether it started.
fn job(
    s: &mut State,
    key: &str,
    label: &'static str,
    what: String,
    method: &'static str,
    params: Value,
    land: impl FnOnce(Result<Value, String>) -> Landed + Send + 'static,
) -> bool {
    if let Some(r) = &s.host_app.running {
        s.status = Some(format!("{} first: wait for it or cancel it", r.what));
        return false;
    }
    let items = match &s.host_app.sheet {
        Some(Sheet::Setup(setup)) => setup.items.clone(),
        _ => Vec::new(),
    };
    let running = Running { key: key.to_owned(), what, items, progress: Arc::default(), cancel: Arc::default() };
    let (call, inbox) = (s.api, s.host_app.inbox.clone());
    let (progress, cancel, watch) = (running.progress.clone(), running.cancel.clone(), running.cancel.clone());
    let waker = s.waker.clone();
    let started = s.run_job(key, label, move || {
        let hooks = CallHooks {
            canceled: Box::new(move || watch.load(Ordering::SeqCst)),
            progress: Box::new(move |p| {
                *progress.lock().unwrap_or_else(PoisonError::into_inner) = Some(p.clone());
                if let Some(w) = &waker {
                    w();
                }
            }),
        };
        let answer = sim_api::with_call_hooks(hooks, || call(&mut Session::default(), method, &params));
        // A canceled job isn't a failed one.
        let failed = answer.as_ref().err().filter(|_| !cancel.load(Ordering::SeqCst)).cloned();
        HostApp::post(&inbox, land(answer));
        failed.map_or(Ok(()), Err)
    });
    if started {
        s.host_app.running = Some(running);
    }
    started
}

// ----- the actions --------------------------------------------------------------------------------

/// Why [`OPEN`] can't be picked for `d` now; `None` when it can.
pub fn why(s: &State, d: &DeviceInfo) -> Option<String> {
    if d.state != DeviceState::Booted {
        return Some(format!("Boot {} to open its app in Host App", crate::list::display_name(d)));
    }
    if let Some(r) = &s.host_app.running {
        return Some(format!("{}: wait for it or cancel it", r.what));
    }
    match s.host_app.support(&d.udid) {
        Some(Support::Yes { .. }) => None,
        Some(Support::No(why)) => Some(why.clone()),
        Some(Support::Failed(e)) => Some(format!("Couldn't check whether the app can open here: {e}")),
        Some(Support::Checking) | None => Some("Checking whether the app can open here…".into()),
    }
}

/// Why [`SEND`] can't be picked now; `None` when it can.
pub fn send_why(s: &State) -> Option<String> {
    match (&s.host_app.running, &s.host_app.last) {
        (Some(r), _) => Some(format!("{}: wait for it or cancel it", r.what)),
        (None, None) => Some("Open an app in Host App first".into()),
        (None, Some(run)) if run.path.is_none() => Some("The run's answer doesn't say where the app's copy is".into()),
        (None, Some(_)) => None,
    }
}

/// [`OPEN`] for device `udid`: its app in front.
pub fn open(s: &mut State, udid: &str) {
    let Some(d) = s.devices.iter().find(|d| d.udid == udid).cloned() else { return };
    if let Some(why) = why(s, &d) {
        s.status = Some(why);
        return;
    }
    // The app the check was about, so that another one coming to the front meanwhile isn't taken.
    let bundle_id = s.host_app.support.get(udid).and_then(|a| a.app.clone());
    check(s, App { device: d.udid, platform: d.platform, bundle_id }, false);
}

/// Asks what is missing, then opens the app or the components sheet.
fn check(s: &mut State, app: App, with_data: bool) {
    if s.host_app.busy() {
        return;
    }
    s.host_app.seq += 1;
    s.host_app.checking = true;
    let seq = s.host_app.seq;
    s.status = Some("Checking what Host App needs…".into());
    let params = json!({"platform": app.platform.as_str(), "dry_run": true});
    ask(s, "host_app_setup", params, move |answer| Landed::Checked { seq, app, with_data, answer });
}

/// The components sheet's button.
fn get(s: &mut State) {
    let Some(Sheet::Setup(setup)) = &s.host_app.sheet else { return };
    if setup.why().is_some() || s.host_app.busy() {
        return;
    }
    let (app, with_data) = (setup.app.clone(), setup.with_data);
    if setup.to_get().0 == 0 {
        check(s, app, with_data);
        return;
    }
    let mut params = json!({"platform": app.platform.as_str(), "confirm": true});
    // Passed on only for a license that is shown and was ticked.
    if setup.accepted && setup.needs_license() {
        params["accept_android_sdk_license"] = json!(true);
    }
    let what = "Getting what Host App needs".to_owned();
    job(s, crate::jobs::HOST_APP, GETTING, what, "host_app_setup", params, move |answer| Landed::Got { app, with_data, answer });
    if let Some(Sheet::Setup(setup)) = &mut s.host_app.sheet {
        setup.note = None;
    }
}

/// Starts the app in Host App.
fn start(s: &mut State, app: App, with_data: bool) {
    let mut params = app.params();
    params["steps"] = json!(STEPS);
    if with_data {
        params["include"] = json!(["binary", "data"]);
    }
    let what = format!("Opening {} in Host App", app.name());
    s.status = None;
    job(s, crate::jobs::HOST_APP, OPENING, what, "host_app", params, move |answer| Landed::Opened {
        app,
        with_data,
        answer: answer.map(|v| {
            let frame = picture(&v);
            (v, frame)
        }),
    });
}

/// Run Again: the same app from the same device.
fn again(s: &mut State) {
    let Some(run) = &s.host_app.last else { return };
    let (app, with_data) = (run.app.clone(), run.with_data);
    close(s);
    check(s, app, with_data);
}

/// [`SEND`]: the picker, filled by the API.
pub fn send(s: &mut State) {
    if let Some(why) = send_why(s) {
        s.status = Some(why);
        return;
    }
    let Some(path) = s.host_app.last.as_ref().and_then(|r| r.path.clone()) else { return };
    s.host_app.seq += 1;
    let seq = s.host_app.seq;
    s.host_app.sheet = Some(Sheet::Devices(Picker::default()));
    ask(s, "host_app_push", json!({"app": path, "dry_run": true}), move |answer| Landed::Devices { seq, answer });
}

/// A pick in the picker: installs the app there and opens it.
fn send_to(s: &mut State, target: &Target) {
    let Some(run) = &s.host_app.last else { return };
    let Some(path) = run.path.clone() else { return };
    let what = format!("Sending {} to {}", run.app.name(), target.name);
    let device = target.device.clone();
    let params = json!({"app": path, "device": device});
    if job(s, &target.device, SENDING, what, "host_app_push", params, move |answer| Landed::Sent { device, answer }) {
        s.host_app.sheet = None;
    }
}

/// Cancel: the job stops at its next safe point.
pub fn cancel(s: &mut State) {
    if let Some(r) = &s.host_app.running {
        r.cancel.store(true, Ordering::SeqCst);
    }
}

/// Closes the sheet: Escape, Close and Done. A running download goes on, out of sight.
fn close(s: &mut State) {
    let getting = s.host_app.running.is_some();
    match &mut s.host_app.sheet {
        Some(Sheet::Setup(setup)) if getting => setup.hidden = true,
        _ => s.host_app.sheet = None,
    }
    // An answer still out belongs to what was closed.
    s.host_app.seq += 1;
    if std::mem::take(&mut s.host_app.checking) {
        s.status = None;
    }
}

fn retry(s: &mut State) {
    let Some(Sheet::Problem(p)) = s.host_app.sheet.take() else { return };
    match p.retry {
        Retry::Open { app, with_data } => check(s, app, with_data),
        Retry::Send => send(s),
    }
}

// ----- the poll -----------------------------------------------------------------------------------

/// Every poll: applies what landed. Returns whether the window should redraw.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    watch(s);
    // A job leaves its answer a moment before it is done. Until then its key is taken, and the
    // job that follows it (opening the app once its components are here) would be refused.
    let ending = s.host_app.running.as_ref().is_some_and(|r| s.jobs.label(&r.key).is_some());
    let landed: Vec<Landed> = s
        .host_app
        .inbox
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .extract_if(.., |l| !(ending && matches!(l, Landed::Got { .. } | Landed::Opened { .. } | Landed::Sent { .. })))
        .collect();
    let changed = !landed.is_empty();
    for one in landed {
        land(s, one);
    }
    if changed {
        tx.request_poll();
    }
    changed || s.host_app.running.is_some()
}

/// Asks whether the app in front can open here, for the device shown and the one whose menu is
/// open, once per app.
fn watch(s: &mut State) {
    if s.offline {
        return;
    }
    let mut wanted: Vec<(String, Option<String>)> = Vec::new();
    // The device shown, once its foreground app was read.
    if let Some(d) = s.selected_info().filter(|d| d.state == DeviceState::Booted)
        && let Some(front) = s.foreground.front(&d.udid)
    {
        wanted.push((d.udid.clone(), front));
    }
    if let Some(open) = &s.device_menu.open
        && !wanted.iter().any(|(u, _)| *u == open.udid)
        && s.devices.iter().any(|d| d.udid == open.udid && d.state == DeviceState::Booted)
    {
        // Its app in front isn't read here: the check finds it.
        wanted.push((open.udid.clone(), None));
    }
    // A device on neither may have another app in front by the next look. The shown device keeps
    // its answer while its foreground is read again.
    let shown = s.selected.clone();
    s.host_app.support.retain(|u, _| wanted.iter().any(|(w, _)| w == u) || shown.as_ref() == Some(u));
    for (device, app) in wanted {
        if s.host_app.support.get(&device).is_some_and(|a| a.app == app) {
            continue;
        }
        let mut params = json!({"from_device": device, "dry_run": true});
        if let Some(id) = &app {
            params["bundle_id"] = json!(id);
        }
        s.host_app.support.insert(device.clone(), Asked { app: app.clone(), support: Support::Checking });
        ask(s, "host_app", params, move |answer| Landed::Support { device, app, answer });
    }
}

fn problem(s: &mut State, title: String, reason: String, retry: Retry) {
    s.host_app.sheet = Some(Sheet::Problem(Problem { title, reason, retry }));
}

fn land(s: &mut State, landed: Landed) {
    match landed {
        Landed::Support { device, app, answer } => {
            // Another app came to the front meanwhile: its own answer is on the way.
            if let Some(asked) = s.host_app.support.get_mut(&device).filter(|a| a.app == app) {
                asked.support = Support::parse(answer);
            }
        }
        Landed::Checked { seq, app, with_data, answer } => {
            if seq != s.host_app.seq {
                return;
            }
            s.host_app.checking = false;
            s.status = None;
            checked(s, app, with_data, answer, None);
        }
        Landed::Got { app, with_data, answer } => {
            let canceled = s.host_app.running.take().is_some_and(|r| r.canceled());
            // The sheet may have changed its mind about the data while it ran.
            let with_data = if let Some(Sheet::Setup(setup)) = &s.host_app.sheet { setup.with_data } else { with_data };
            match answer {
                Ok(v) if canceled => checked_again(s, &v, "Canceled".into()),
                Ok(v) => {
                    let note = "Something is still missing".to_owned();
                    checked(s, app, with_data, Ok(v), Some(note));
                }
                Err(_) if canceled => note(s, "Canceled. Getting them again goes on from here".into()),
                Err(e) => note(s, e),
            }
        }
        Landed::Opened { app, with_data, answer } => {
            let canceled = s.host_app.running.take().is_some_and(|r| r.canceled());
            match answer {
                _ if canceled => s.status = Some(format!("Canceled opening {}", app.name())),
                Ok((v, frame)) => {
                    s.host_app.last = Some(Run::parse(app, with_data, &v, frame));
                    s.host_app.sheet = Some(Sheet::Result { stand_ins: false });
                }
                Err(e) => {
                    let title = format!("{} didn't open in Host App", app.title());
                    problem(s, title, e, Retry::Open { app, with_data });
                }
            }
        }
        Landed::Devices { seq, answer } => {
            if let Some(Sheet::Devices(p)) = &mut s.host_app.sheet
                && seq == s.host_app.seq
            {
                p.devices = Some(answer.and_then(|v| targets(&v)));
            }
        }
        Landed::Sent { device, answer } => {
            let canceled = s.host_app.running.take().is_some_and(|r| r.canceled());
            let app = s.host_app.last.as_ref().map_or_else(|| "The app".to_owned(), |r| r.app.title());
            let name = s.device_name(&device);
            match answer {
                // It was there before the cancel reached it: what happened, not what was asked.
                Ok(v) => {
                    let done = if v["launched"] == true { "is open on" } else { "is installed on" };
                    s.status = Some(format!("{app} {done} {name}"));
                    s.actions.push(Action::Select(device));
                }
                Err(_) if canceled => s.status = Some(format!("Canceled sending {app} to {name}")),
                Err(e) => problem(s, format!("{app} didn't get to {name}"), e, Retry::Send),
            }
        }
    }
}

/// `host_app_setup`'s answer: the app opens when all is there, else the sheet lists what isn't,
/// with `note` over it.
fn checked(s: &mut State, app: App, with_data: bool, answer: Result<Value, String>, note: Option<String>) {
    let needs = match answer {
        Ok(v) => Needs::parse(&v),
        Err(e) => return problem(s, "Couldn't check what Host App needs".into(), e, Retry::Open { app, with_data }),
    };
    if let Some(why) = needs.unsupported {
        return problem(s, format!("{} can't open here", app.title()), why, Retry::Open { app, with_data });
    }
    if needs.ready {
        s.host_app.sheet = None;
        return start(s, app, with_data);
    }
    s.host_app.sheet = Some(Sheet::Setup(Setup { app, with_data, items: needs.items, accepted: false, note, hidden: false }));
}

/// Shows `text` over the components sheet, in sight again.
fn note(s: &mut State, text: String) {
    if let Some(Sheet::Setup(setup)) = &mut s.host_app.sheet {
        setup.note = Some(text);
        setup.hidden = false;
    }
}

/// A canceled download that had an answer: its components, without opening the app.
fn checked_again(s: &mut State, v: &Value, text: String) {
    if let Some(Sheet::Setup(setup)) = &mut s.host_app.sheet {
        setup.items = Needs::parse(v).items;
    }
    note(s, text);
}

// ----- view ---------------------------------------------------------------------------------------

/// The button beside the app in the device header: dimmed, with the reason as its tooltip, while
/// the app can't open here.
pub fn header_button(s: &State, t: Theme) -> Option<El> {
    let d = s.selected_info()?;
    let why = why(s, d);
    let udid = d.udid.clone();
    let b = crate::debug::icon_button("host-app-open", &icons::TERMINAL, OPEN, false, t, move |s: &mut State| open(s, &udid))
        .focusable(true)
        .help("Run this app on this computer, without the device (experimental)");
    Some(match why {
        Some(why) => off(b, &why),
        None => b,
    })
}

/// The menu bar's two lines, with why each can't be picked: macOS's Device menu and, for
/// [`SEND`], the one Windows draws.
pub fn menu(s: &State) -> [(MenuEntry<State>, Option<String>); 2] {
    let entry = |id, title: &str, action| MenuEntry {
        id,
        title: title.to_owned(),
        menu: Some("Device"),
        shortcut: String::new(),
        checked: false,
        action,
    };
    let open_why = s.selected_info().map_or_else(|| Some("Select a device in the list".into()), |d| why(s, d));
    [
        (
            entry("device-host-app", OPEN, |s: &mut State, tx: &mut Tx| {
                if let Some(udid) = s.selected.clone() {
                    open(s, &udid);
                    tx.request_poll();
                }
            }),
            open_why,
        ),
        (
            entry("device-host-app-send", SEND, |s: &mut State, tx: &mut Tx| {
                send(s);
                tx.request_poll();
            }),
            send_why(s),
        ),
    ]
}

/// The job's line under the stage, with Cancel; none while the components sheet shows it.
pub fn strip(s: &State, t: Theme) -> Option<El> {
    let r = s.host_app.running.as_ref()?;
    if matches!(&s.host_app.sheet, Some(Sheet::Setup(setup)) if !setup.hidden) {
        return None;
    }
    Some(progress(r, "host-app-strip", false, t))
}

/// The job's line with Cancel: on one line under the stage, in full (`wrap`) on the sheet.
fn progress(r: &Running, key: &str, wrap: bool, t: Theme) -> El {
    let line = r.line();
    let words = text(line.clone()).key(format!("{key}-text")).font(type_::LABEL).color(t.text_secondary);
    let cancel = crate::palette::sheet_button("host-app-cancel", "Cancel", t.control_off, t.text)
        .focusable(true)
        .on_press(|s: &mut State| cancel(s));
    row()
        .key(key.to_owned())
        .w_full()
        .gap(8.0)
        .center_y()
        .child(row().key(format!("{key}-line")).role("status").label(line).grow(1.0).min_w(0.0).child(if wrap {
            words.wrap().grow(1.0).min_w(0.0)
        } else {
            words.truncate()
        }))
        .child(if r.canceled() { off(cancel, "Canceling…") } else { cancel })
}

/// The sheet over the window, while one is open.
pub fn sheet(s: &State, t: Theme) -> Option<El> {
    let card = match s.host_app.sheet.as_ref()? {
        Sheet::Setup(setup) if setup.hidden => return None,
        Sheet::Setup(setup) => setup_card(s, setup, t),
        Sheet::Result { stand_ins } => result_card(s, s.host_app.last.as_ref()?, *stand_ins, t),
        Sheet::Devices(p) => devices_card(s, p, t),
        Sheet::Problem(p) => problem_card(s, p, t),
    };
    Some(crate::palette::dialog_layer::<State>("host-app", card, close))
}

fn card(title: String, w: f32, t: Theme) -> El {
    col()
        .key("host-app-sheet")
        .role("dialog")
        .label(title.clone())
        .w(w)
        .padding(18.0)
        .gap(12.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(8.0, 24.0, Color::BLACK.alpha(0.5))
        .child(text(title).key("host-app-title").font(type_::TITLE).color(t.text).wrap())
}

fn body(words: impl Into<String>, t: Theme) -> El {
    text(words.into()).font(type_::LABEL).color(t.text_secondary).wrap()
}

fn alert(words: &str, dark: bool) -> El {
    text(words.to_owned())
        .key("host-app-note")
        .role("alert")
        .label(words.to_owned())
        .font(type_::BODY)
        .color(crate::device_menu::error_color(dark))
        .wrap()
}

/// A sheet's buttons, the last the default, in the host's order.
fn buttons(all: Vec<El>) -> El {
    let last = all.len().checked_sub(1);
    row().w_full().gap(8.0).center_y().child(el().grow(1.0)).children(crate::palette::dialog_buttons(all, last))
}

/// A control that can't be used now: dimmed, out of reach, its tooltip the reason.
fn off(b: El, why: &str) -> El {
    b.help(why.to_owned()).disabled(true).opacity(0.5)
}

fn plain(key: &str, label: &str, t: Theme) -> El {
    crate::palette::sheet_button(key, label, t.control_off, t.text).focusable(true)
}

fn primary(key: &str, label: &str, dark: bool) -> El {
    crate::palette::sheet_button(key, label, crate::host_look::dialog_accent(tok::accent(0, dark)), Color::WHITE).focusable(true)
}

/// The "With its data" switch, off at first; dimmed with the reason where the data can't come.
fn data_switch(s: &State, app: &App, on: bool, t: Theme, set: fn(&mut State)) -> El {
    let no = match s.host_app.support(&app.device) {
        Some(Support::Yes { no_data }) => no_data.clone(),
        _ => None,
    };
    let about = "Copies the app's data too, which can include a signed-in session.";
    let line = row()
        .key("host-app-data")
        .role("switch")
        .label("With its data")
        .checked(on)
        .w_full()
        .gap(8.0)
        .center_y()
        .child(crate::debug::switch(on, t))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(text("With its data").font(type_::LABEL).color(t.text))
                .child(body(no.clone().unwrap_or_else(|| about.into()), t)),
        );
    match no {
        Some(why) => off(line, &why),
        None => line.focusable(true).on_press(set),
    }
}

fn setup_card(s: &State, setup: &Setup, t: Theme) -> El {
    let running = s.host_app.running.as_ref();
    let step = running.and_then(Running::step);
    let mut list = col().w_full().gap(10.0);
    for (i, item) in setup.items.iter().enumerate() {
        let says = step.as_ref().and_then(|p| item.step(&p.message)).unwrap_or_else(|| item.says());
        let about = col().w_full().gap(2.0).children(item.details().into_iter().map(|d| body(d, t)).collect::<Vec<_>>());
        list = list.child(
            col()
                .key(format!("host-app-item-{i}"))
                .role("group")
                .label(format!("{}: {says}", item.name))
                .w_full()
                .gap(2.0)
                .child(
                    row()
                        .w_full()
                        .gap(8.0)
                        .child(text(item.name.clone()).font(type_::BODY).color(t.text).wrap().grow(1.0).min_w(0.0))
                        .child(text(says).key(format!("host-app-item-{i}-says")).font(type_::LABEL).color(t.text_secondary)),
                )
                .child(about),
        );
    }
    let mut c = card(format!("What Host App needs to open {}", setup.app.name()), 520.0, t)
        .child(body("Host App runs the app on this computer, without the device. It is experimental.", t))
        .child(col().key("host-app-items").w_full().max_h(LIST_MAX_H).child(list).scroll(ScrollSpec { stick_bottom: false }));
    let licenses = setup.licenses();
    for (i, l) in licenses.iter().enumerate() {
        let Some(url) = l.url.clone() else { continue };
        let label = format!("Read the {}", l.title);
        c = c.child(
            text(label.clone())
                .key(format!("host-app-license-{i}"))
                .role("link")
                .label(label)
                .help(url.clone())
                .font(type_::LABEL)
                .color(tok::accent(0, s.dark))
                .focusable(true)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    if let Err(e) = tx.open_url(&url) {
                        s.status = Some(format!("{url} didn't open: {e}"));
                    }
                }),
        );
    }
    if setup.needs_license() {
        let titles: Vec<String> = licenses.into_iter().map(|l| l.title).collect();
        let what = if titles.is_empty() { "license".to_owned() } else { titles.join(" and the ") };
        let label = format!("I have read and accept the {what}");
        let tick = row()
            .key("host-app-accept-checkbox")
            .role("checkbox")
            .label(label.clone())
            .checked(setup.accepted)
            .w_full()
            .gap(8.0)
            .center_y()
            .child(crate::debug::switch(setup.accepted, t))
            .child(text(label).font(type_::LABEL).color(t.text).wrap().grow(1.0).min_w(0.0));
        c = c.child(if running.is_some() {
            off(tick, "Accepted: the components are on their way")
        } else {
            tick.focusable(true).on_press(|s: &mut State| {
                if let Some(Sheet::Setup(setup)) = &mut s.host_app.sheet {
                    setup.accepted = !setup.accepted;
                }
            })
        });
    }
    c = c.child(data_switch(s, &setup.app, setup.with_data, t, |s| {
        if let Some(Sheet::Setup(setup)) = &mut s.host_app.sheet {
            setup.with_data = !setup.with_data;
        }
    }));
    if let Some(n) = &setup.note {
        c = c.child(alert(n, s.dark));
    }
    if let Some(r) = running {
        return c.child(progress(r, "host-app-progress", true, t)).child(buttons(vec![
            plain("host-app-hide", "Hide", t).help("It goes on; the line under the device shows it").on_press(close),
        ]));
    }
    let why = setup.why();
    let label = setup.button();
    let mut go = primary("host-app-get", &label, s.dark).on_press(get);
    if let Some(why) = why {
        go = off(go, why);
    }
    if s.host_app.checking {
        go = off(go, "Checking…");
    }
    c.child(buttons(vec![plain("host-app-close", "Close", t).on_press(close), go]))
}

fn result_card(s: &State, run: &Run, stand_ins: bool, t: Theme) -> El {
    let name = run.app.title();
    let shot = match &run.picture {
        Some(px) => el()
            .key("host-app-picture")
            .role("img")
            .label(format!("{name}'s screen in Host App"))
            .size(PICTURE.0, PICTURE.1)
            .radius(radius::SM)
            .fill(t.hover)
            .pixels_fit(px, SurfaceFit::Fit),
        None => col()
            .key("host-app-no-picture")
            .size(PICTURE.0, PICTURE.1)
            .radius(radius::SM)
            .fill(t.hover)
            .items_center()
            .justify_center()
            .child(text("No picture").font(type_::LABEL).color(t.text_secondary)),
    };
    let n = run.elements.len();
    let mut list = col().w_full().gap(6.0);
    for (i, e) in run.elements.iter().enumerate() {
        list = list.child(
            row()
                .key(format!("host-app-element-{i}"))
                .w_full()
                .gap(8.0)
                .child(text(e.label.clone()).font(type_::LABEL).color(t.text).wrap().grow(1.0).min_w(0.0))
                .child(text(e.role.clone()).font(type_::MONO_CAPTION).color(t.text_secondary)),
        );
    }
    let mut side = col().grow(1.0).min_w(0.0).gap(10.0);
    if let Some(why) = &run.stopped {
        side = side.child(alert(why, s.dark));
    }
    side = side
        .child(
            text(if n == 1 { "1 element".to_owned() } else { format!("{n} elements") })
                .key("host-app-count")
                .font(type_::BODY)
                .color(t.text),
        )
        .child(col().key("host-app-elements").w_full().max_h(LIST_MAX_H).child(list).scroll(ScrollSpec { stick_bottom: false }));
    let k = run.stood_in.len();
    if k > 0 {
        let label = if k == 1 { "1 stand-in".to_owned() } else { format!("{k} stand-ins") };
        side = side.child(
            plain("host-app-stand-ins", &label, t)
                .help("What the app asked of its phone and got only a default answer for")
                .expanded(stand_ins)
                .on_press(|s: &mut State| {
                    if let Some(Sheet::Result { stand_ins }) = &mut s.host_app.sheet {
                        *stand_ins = !*stand_ins;
                    }
                }),
        );
        if stand_ins {
            let lines = run.stood_in.iter().map(|l| body(l.clone(), t)).collect::<Vec<_>>();
            side = side.child(
                col()
                    .key("host-app-stand-in-list")
                    .w_full()
                    .max_h(110.0)
                    .child(col().w_full().gap(4.0).children(lines))
                    .scroll(ScrollSpec { stick_bottom: false }),
            );
        }
    }
    let mut send_button = plain("host-app-send", SEND, t).on_press(send);
    if let Some(why) = send_why(s) {
        send_button = off(send_button, &why);
    }
    card(format!("{name} in Host App"), 640.0, t)
        .child(body("Experimental. A device is where you confirm that an app works.", t))
        .child(row().w_full().gap(16.0).child(shot).child(side))
        .child(data_switch(s, &run.app, run.with_data, t, |s| {
            if let Some(run) = &mut s.host_app.last {
                run.with_data = !run.with_data;
            }
        }))
        .child(buttons(vec![
            send_button,
            plain("host-app-again", "Run Again", t).on_press(again),
            primary("host-app-done", "Done", s.dark).on_press(close),
        ]))
}

fn devices_card(s: &State, p: &Picker, t: Theme) -> El {
    let app = s.host_app.last.as_ref().map_or_else(|| "the app".to_owned(), |r| r.app.name());
    let c = card(format!("Send {app} to a device"), 460.0, t)
        .child(body("It is installed there and opened. A device that is shut down is booted first.", t));
    let c = match &p.devices {
        None => c.child(
            row()
                .key("host-app-devices-status")
                .role("status")
                .label("Looking for devices that can take it…")
                .child(body("Looking for devices that can take it…", t)),
        ),
        // The copy may be gone from its cache: Run Again makes another.
        Some(Err(e)) => {
            return c.child(alert(e, s.dark)).child(buttons(vec![
                plain("host-app-close", "Cancel", t).on_press(close),
                primary("host-app-again", "Run Again", s.dark).on_press(again),
            ]));
        }
        Some(Ok(all)) if all.is_empty() => c.child(body("There are no devices.", t)),
        Some(Ok(all)) => {
            let mut list = col().w_full().gap(2.0);
            // Those that can take it first, running ones before the rest; else in the API's order.
            let mut all: Vec<&Target> = all.iter().collect();
            all.sort_by_key(|d| (d.why.is_some(), d.state != "Booted"));
            for d in all {
                list = list.child(target_row(d, t));
            }
            c.child(col().key("host-app-devices").w_full().max_h(LIST_MAX_H).child(list).scroll(ScrollSpec { stick_bottom: false }))
        }
    };
    c.child(buttons(vec![plain("host-app-close", "Cancel", t).on_press(close)]))
}

fn target_row(d: &Target, t: Theme) -> El {
    let under = d.why.clone().unwrap_or_else(|| d.state.clone());
    let color = if d.why.is_some() { t.text_secondary } else { t.text };
    let line = col()
        .key(format!("host-app-device-{}", d.device))
        .role("button")
        .label(format!("{}, {under}", d.name))
        .w_full()
        .px(8.0)
        .py(6.0)
        .gap(2.0)
        .radius(radius::SM)
        .child(text(d.name.clone()).font(type_::BODY).color(color))
        .child(body(under, t));
    if d.why.is_some() {
        // The reason is the line under the name, so it keeps its contrast: only the name is dimmed.
        return line.disabled(true);
    }
    let target = d.clone();
    line.focusable(true).hover(t.hover).on_press(move |s: &mut State| send_to(s, &target))
}

fn problem_card(s: &State, p: &Problem, t: Theme) -> El {
    let mut row = vec![plain("host-app-close", "Close", t).on_press(close)];
    if p.retry == Retry::Send {
        // The copy may be gone from its cache: this makes another.
        row.push(plain("host-app-again", "Run Again", t).on_press(again));
    }
    row.push(primary("host-app-retry", "Try Again", s.dark).on_press(retry));
    card(p.title.clone(), 440.0, t).child(alert(&p.reason, s.dark)).child(buttons(row))
}

// ----- scenes -------------------------------------------------------------------------------------

const DEMO_APP: &str = "dev.simee.playground";

fn demo_app() -> App {
    App { device: "pixel_9".into(), platform: Platform::Android, bundle_id: Some(DEMO_APP.into()) }
}

/// The demo window on the running Pixel with the Playground in front, and `answer` to whether it
/// can open here.
fn front(s: &mut State, answer: Value) {
    crate::demo(s);
    s.selected = Some("pixel_9".into());
    s.foreground.device = s.selected.clone();
    s.foreground.header.apply(Ok(json!({"bundle_id": DEMO_APP})));
    s.host_app.support.insert("pixel_9".into(), Asked { app: Some(DEMO_APP.into()), support: Support::parse(Ok(answer)) });
}

fn ready_scene(s: &mut State) {
    front(s, json!({"supported": true, "data": {"supported": true}}));
}

fn unsupported_scene(s: &mut State) {
    front(s, json!({"supported": false, "reason": "host_app needs an Apple silicon Mac or Linux x86_64; this is an Intel Mac"}));
}

fn launcher_scene(s: &mut State) {
    // As long as `host_app` makes it: it names up to 30 of the user's apps.
    let apps: Vec<String> = (1..=30).map(|i| format!("com.example.android.app{i}")).collect();
    let why = format!(
        "com.google.android.apps.nexuslauncher is the device's launcher, which host_app doesn't run: open an app on the device, or name it with `bundle_id`; the user's apps: {}",
        apps.join(", ")
    );
    front(s, json!({"supported": false, "reason": why}));
}

/// A made-up `host_app_setup` answer with these statuses for the runtime, the image and the compiler.
pub fn demo_needs(runtime: &str, image: &str, compiler: &str) -> Value {
    let action = (compiler != "have").then_some("Run xcode-select --install in a terminal");
    let here = |s: &str| matches!(s, "have" | "installed");
    json!({
        "supported": true,
        "ready": here(runtime) && here(image) && here(compiler),
        "items": [
            {"id": "host-art", "name": "Android runtime for this computer", "status": runtime, "archive_bytes": 48_000_000, "source": "github.com/auto-mobile-oss"},
            {"id": "system-image", "name": "Android 16 system image", "status": image, "archive_bytes": 1_610_000_000_u64, "source": "dl.google.com",
             "license": {"title": "Android SDK License", "url": "https://developer.android.com/studio/terms"}},
            {"id": "compiler", "name": "C compiler", "status": compiler, "action": action},
            {"id": "renderer", "name": "Renderer", "status": "would_install", "archive_bytes": 31_000_000, "source": "github.com/auto-mobile-oss",
             "optional": true, "without": "no OpenGL"},
        ]
    })
}

fn setup_scene(s: &mut State, needs: &Value, accepted: bool, note: Option<&str>) {
    ready_scene(s);
    let items = Needs::parse(needs).items;
    let setup = Setup { app: demo_app(), with_data: false, items, accepted, note: note.map(str::to_owned), hidden: false };
    s.host_app.sheet = Some(Sheet::Setup(setup));
}

fn missing_scene(s: &mut State) {
    setup_scene(s, &demo_needs("would_install", "needs_confirmation", "have"), false, None);
}

fn license_scene(s: &mut State) {
    setup_scene(s, &demo_needs("would_install", "needs_license", "have"), false, None);
}

fn compiler_scene(s: &mut State) {
    let mut needs = demo_needs("installed", "installed", "missing");
    needs["items"][3]["status"] = json!("installed");
    setup_scene(s, &needs, false, Some("Something is still missing"));
}

fn demo_running(what: &str, done: u64, total: u64, message: &str) -> Running {
    let p = Progress { phase: "working".into(), done, total: Some(total), message: message.into() };
    let items = Needs::parse(&demo_needs("installed", "needs_license", "have")).items;
    Running { key: crate::jobs::HOST_APP.into(), what: what.into(), items, progress: Arc::new(Mutex::new(Some(p))), cancel: Arc::default() }
}

fn getting_scene(s: &mut State) {
    setup_scene(s, &demo_needs("installed", "needs_license", "have"), true, None);
    s.host_app.running = Some(demo_running("Getting what Host App needs", 1, 3, "system-image: 640 MB of 1.6 GB"));
}

fn opening_scene(s: &mut State) {
    ready_scene(s);
    s.host_app.running =
        Some(demo_running("Opening Playground in Host App", 12_000_000, 41_000_000, "copying dev.simee.playground from pixel_9"));
    if let Some(r) = &s.host_app.running
        && let Some(p) = &mut *r.progress.lock().unwrap_or_else(PoisonError::into_inner)
    {
        p.phase = "copy".into();
    }
}

fn failed_scene(s: &mut State) {
    ready_scene(s);
    let app = demo_app();
    let title = format!("{} didn't open in Host App", app.title());
    let reason = "the copy of the app from pixel_9 stopped: the device went offline".to_owned();
    problem(s, title, reason, Retry::Open { app, with_data: false });
}

/// A made-up `host_app` answer.
fn demo_run() -> Value {
    let e = |role: &str, label: &str| json!({"role": role, "label": label});
    json!({
        "status": "done", "ok": true, "package": DEMO_APP,
        "from": {"device": "pixel_9", "bundle_id": DEMO_APP, "version": "1.4", "copied": true, "path": "/cache/host-app/playground"},
        "stood_in": [{"kind": "service", "name": "android.hardware.ISensorManager.getSensorList"}],
        "steps": [
            {"step": "observe", "ok": true, "elements": [
                e("text", "Playground"), e("button", "Tap"), e("button", "Scroll"), e("button", "Text"), e("button", "Network"),
                e("switch", "Animations"), {"role": "container"},
            ]},
            {"step": "screenshot", "ok": true, "stood_in": [{"kind": "outside", "name": "the clipboard"}]},
        ]
    })
}

fn result_scene(s: &mut State) {
    ready_scene(s);
    let (w, h) = (216, 480);
    let frame = Frame { width: w, height: h, rgba: crate::thumbs::fake_frame(3, w, h) };
    s.host_app.last = Some(Run::parse(demo_app(), false, &demo_run(), Some(frame)));
    s.host_app.sheet = Some(Sheet::Result { stand_ins: false });
}

fn crashed_scene(s: &mut State) {
    ready_scene(s);
    let v = json!({"status": "exit", "ok": false, "error": "java.lang.IllegalStateException: no account", "from": {"bundle_id": DEMO_APP}});
    s.host_app.last = Some(Run::parse(demo_app(), false, &v, None));
    s.host_app.sheet = Some(Sheet::Result { stand_ins: false });
}

/// A made-up `host_app_push {dry_run}` answer over the demo's devices.
fn demo_targets() -> Value {
    let d = |device: &str, name: &str, state: &str, why: Option<&str>| json!({"device": device, "name": name, "state": state, "supported": why.is_none(), "reason": why});
    json!({"devices": [
        d("A1", "iPhone 17", "Booted", Some("it is an iOS device and this is an Android app")),
        d("pixel_9", "pixel_9", "Booted", None),
        d("pixel_fold", "pixel_fold", "Shutdown", None),
        d("wear_round", "wear_round", "Shutdown", Some("the app needs Android 15 and this device has Android 14")),
    ]})
}

fn devices_scene(s: &mut State) {
    result_scene(s);
    s.host_app.sheet = Some(Sheet::Devices(Picker { devices: Some(targets(&demo_targets())) }));
}

fn light(s: &mut State, scene: fn(&mut State)) {
    scene(s);
    s.dark = false;
}

/// Host App's headless scenes, one for each state.
pub static SCENES: &[crate::Scene] = &[
    ("host-app-compiler", compiler_scene),
    ("host-app-crashed", crashed_scene),
    ("host-app-devices", devices_scene),
    ("host-app-failed", failed_scene),
    ("host-app-getting", getting_scene),
    ("host-app-launcher", launcher_scene),
    ("host-app-license", license_scene),
    ("host-app-license-light", |s| light(s, license_scene)),
    ("host-app-missing", missing_scene),
    ("host-app-opening", opening_scene),
    ("host-app-ready", ready_scene),
    ("host-app-result", result_scene),
    ("host-app-result-light", |s| light(s, result_scene)),
    ("host-app-unsupported", unsupported_scene),
];

#[cfg(test)]
#[path = "host_app/tests.rs"]
mod tests;
