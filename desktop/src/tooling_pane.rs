//! The Tooling pane (#868, part of #834): the host's tooling in one section a platform.
//!
//! - **Android SDK:** what the SDK takes on this host, which installed packages have an update,
//!   staging and applying them with progress, and the cleanup plan with a check box for each
//!   candidate.
//! - **Xcode and simulator runtimes** (#1371): the Xcodes, the simulator runtimes with the devices
//!   on each, the SDKs paired with a runtime build that isn't installed (`mismatches`), and the
//!   simulator cleanup plan (device caches, runtimes nothing uses). Off macOS the inventory answers
//!   that Apple's tools need macOS, and the section says so.
//!
//! The same `tooling_*` methods the CLI and MCP use, on a worker thread of its own (the data is the
//! host's, not one device's, so the pane doesn't need a device on the stage).
//!
//! - **Reading:** opening the pane lists `tooling_inventory` for each platform and reads
//!   `tooling_check` from the cached manifests (`offline`, no network); Check now fetches them.
//!   Nothing else runs on its own.
//! - **Changing goes through the confirmation sheet** ([`crate::palette::confirm`]): Stage updates,
//!   Apply staged, and Clean up each build a [`Tool`] whose [`Op`] runs only after a yes, with
//!   `confirm: true`, as the MCP confirmation does. A plan (`tooling_cleanup`'s default dry run)
//!   deletes nothing and needs none. The policy still decides: a pin or `never` refuses whatever
//!   was confirmed, and the results say so.
//! - **Cleanup** runs exactly the plan on screen: its `plan_token` goes back with the checked
//!   candidates (by path); a plan that changed since comes back as the new plan and nothing runs.
//!   Devices (AVDs) are listed only when asked for, start unchecked, and are deleted by name, never
//!   in bulk.
//! - **Progress:** the call's steps (`staging 1/2: platform-tools: downloading`) come from the
//!   API's call hooks ([`sim_api::with_call_hooks`]) into a shared slot the poll reads; Cancel
//!   sets the flag the call polls at its safe points.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune::tok::{self, Theme, type_};
use rune::{El, Tx, col, row, text};
use serde_json::{Value, json};
use sim_api::{CallHooks, Progress, Session};

use crate::debug::{bytes, icon_button, switch};
use crate::sidebar::{PaneId, header};
use crate::tools::{Does, Tool};
use crate::{Action, State, icons};

pub type Call = fn(&mut Session, &str, &Value) -> Result<Value, String>;

/// What a finished job updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Inventory,
    Check,
    Plan,
    Stage,
    Apply,
    Cleanup,
    /// `tooling_inventory {platform: ios}`.
    AppleInventory,
    /// `tooling_cleanup {platform: ios}`'s dry run.
    ApplePlan,
    /// The simulator cleanup plan, run.
    AppleCleanup,
    /// `storage`: what everything takes (the Disk use section, #1495).
    Storage,
    /// `reclaim`'s dry run: what a removal would take.
    ReclaimPlan,
    /// The reviewed removal, run.
    Reclaim,
    /// `storage_mark {keep}`.
    Mark,
}

impl Kind {
    /// What a running change is called in the progress line.
    fn working(self) -> &'static str {
        match self {
            Kind::Inventory => "Reading the SDK",
            Kind::Check => "Checking for updates",
            Kind::Plan => "Planning cleanup",
            Kind::Stage => "Staging updates",
            Kind::Apply => "Applying updates",
            Kind::Cleanup => "Cleaning up",
            Kind::AppleInventory => "Reading Xcode and the simulator runtimes",
            Kind::ApplePlan => "Planning simulator cleanup",
            Kind::AppleCleanup => "Cleaning up simulators",
            Kind::Storage => "Measuring disk use",
            Kind::ReclaimPlan => "Planning what to remove",
            Kind::Reclaim => "Removing",
            Kind::Mark => "Marking",
        }
    }

    /// A call that changes the host (the others read).
    fn changes(self) -> bool {
        matches!(self, Kind::Stage | Kind::Apply | Kind::Cleanup | Kind::AppleCleanup | Kind::Reclaim | Kind::Mark)
    }

    /// A call Cancel can stop: every change, and measuring, which walks every file.
    fn cancels(self) -> bool {
        self.changes() || self == Kind::Storage
    }
}

/// Which platform's tooling a plan or press is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Android,
    Apple,
}

impl Side {
    /// The prefix of its plan's element keys: `tooling-cand-0`, `tooling-apple-cand-0`.
    fn key(self) -> &'static str {
        match self {
            Side::Android => "tooling",
            Side::Apple => "tooling-apple",
        }
    }
}

/// A press the confirmation sheet holds back until a yes ([`Action::Tooling`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// `tooling_stage` for every package with an update.
    Stage,
    /// `tooling_apply` for every staged package.
    Apply,
    /// `tooling_cleanup` with the plan on screen: the token and the checked candidates.
    Clean,
    /// `tooling_cleanup {platform: ios}` with the simulator plan on screen, the same way.
    CleanApple,
    /// `reclaim` with the plan the Disk use section reviewed: its parameters, its token, the yes.
    Reclaim,
}

pub(crate) struct Job {
    pub(crate) kind: Kind,
    pub(crate) method: &'static str,
    pub(crate) params: Value,
}

/// What the worker shares with the poll: the running call's last step, and the Cancel flag.
#[derive(Default)]
struct Shared {
    progress: Mutex<Option<Progress>>,
    cancel: AtomicBool,
}

type Outcome = (Kind, Result<Value, String>);

struct Worker {
    jobs: mpsc::Sender<Job>,
    results: Arc<Mutex<Vec<Outcome>>>,
    /// The thread, which runs until `jobs` is dropped and its last job is done; tests join it.
    #[cfg_attr(not(test), allow(dead_code))]
    thread: std::thread::JoinHandle<()>,
}

impl Worker {
    fn spawn(call: Call, shared: Arc<Shared>, waker: rune::Waker) -> Option<Worker> {
        let (tx, rx) = mpsc::channel::<Job>();
        let results: Arc<Mutex<Vec<Outcome>>> = Arc::default();
        let out = results.clone();
        std::thread::Builder::new()
            .name("simee-tooling".into())
            .spawn(move || {
                let mut session = Session::default();
                for job in rx {
                    shared.cancel.store(false, Ordering::SeqCst);
                    let (watch, progress) = (shared.clone(), shared.clone());
                    let hooks = CallHooks {
                        canceled: Box::new(move || watch.cancel.load(Ordering::SeqCst)),
                        progress: Box::new(move |p| {
                            if let Ok(mut slot) = progress.progress.lock() {
                                *slot = Some(p.clone());
                            }
                        }),
                    };
                    let result = sim_api::with_call_hooks(hooks, || call(&mut session, job.method, &job.params));
                    if let Ok(mut slot) = shared.progress.lock() {
                        *slot = None;
                    }
                    if let Ok(mut r) = out.lock() {
                        r.push((job.kind, result));
                    }
                    waker();
                }
            })
            .ok()
            .map(|thread| Worker { jobs: tx, results, thread })
    }
}

/// What one [`Tooling::tick`] did.
#[derive(Debug, Default, PartialEq)]
pub struct Tick {
    pub changed: bool,
    pub status: Option<String>,
    /// Seconds until the progress line wants refreshing.
    pub wake: Option<f64>,
}

/// A cleanup plan on screen (`tooling_cleanup`'s dry run, or a re-plan) and what is checked in it.
#[derive(Default)]
pub struct Plan {
    pub value: Option<Value>,
    /// Candidates (by path) unchecked in the plan; devices are the other way round.
    unchecked: BTreeSet<String>,
    checked_devices: BTreeSet<String>,
}

impl Plan {
    /// A new plan (or none): every plain candidate checked, every device unchecked.
    fn set(&mut self, v: Option<Value>) {
        self.unchecked.clear();
        self.checked_devices.clear();
        self.value = v;
    }

    /// The plan's candidates.
    pub fn candidates(&self) -> Vec<Candidate> {
        self.value.as_ref().and_then(|p| p["candidates"].as_array()).map(|a| a.iter().map(Candidate::of).collect()).unwrap_or_default()
    }

    /// Checks or unchecks a candidate, by path.
    pub fn toggle(&mut self, path: &str) {
        let device = self.candidates().iter().any(|c| c.path == path && c.device);
        let set = if device { &mut self.checked_devices } else { &mut self.unchecked };
        if !set.remove(path) {
            set.insert(path.to_owned());
        }
    }

    /// Whether the candidate at `path` is checked.
    pub fn is_checked(&self, path: &str) -> bool {
        if self.candidates().iter().any(|c| c.path == path && c.device) {
            self.checked_devices.contains(path)
        } else {
            !self.unchecked.contains(path)
        }
    }

    /// The checked candidates, as paths: those that aren't devices and those that are.
    pub fn picked(&self) -> (Vec<String>, Vec<String>) {
        let all = self.candidates();
        let items = all.iter().filter(|c| !c.device && self.is_checked(&c.path)).map(|c| c.path.clone()).collect();
        // By path: the API deletes every candidate a name matches, and AVD homes can share names.
        let devices = all.iter().filter(|c| c.device && self.is_checked(&c.path)).map(|c| c.path.clone()).collect();
        (items, devices)
    }

    /// Bytes the checked candidates free (compactions estimated).
    pub fn picked_bytes(&self) -> u64 {
        self.candidates().iter().filter(|c| self.is_checked(&c.path)).filter_map(|c| c.bytes).sum()
    }

    fn token(&self) -> Option<String> {
        self.value.as_ref().and_then(|p| p["plan_token"].as_str()).map(str::to_owned)
    }
}

/// The Apple half (#1371): Xcodes, simulator runtimes and SDK mismatches, and the simulator
/// cleanup plan.
#[derive(Default)]
pub struct Apple {
    /// `tooling_inventory {platform: ios}`'s last answer, or why there is none (off macOS: Apple's
    /// tools need macOS). Said in the section, not as the pane's error.
    pub inventory: Option<Result<Value, String>>,
    pub plan: Plan,
}

impl Apple {
    /// The inventory, when it was read.
    pub fn listed(&self) -> Option<&Value> {
        self.inventory.as_ref().and_then(|r| r.as_ref().ok())
    }

    /// The inventory's items of one kind.
    fn items(&self, kind: &str) -> Vec<&Value> {
        let items = self.listed().and_then(|i| i["items"].as_array());
        items.into_iter().flatten().filter(|i| i["kind"] == kind).collect()
    }
}

/// The pane's state.
pub struct Tooling {
    /// `tooling_inventory`'s last answer (Android's).
    pub inventory: Option<Value>,
    /// `tooling_check`'s.
    pub check: Option<Value>,
    /// The Android cleanup plan on screen.
    pub plan: Plan,
    pub apple: Apple,
    /// The Disk use section (#1495).
    pub disk: crate::disk_use::Disk,
    /// What the last stage, apply or cleanup said, one line a package or candidate.
    pub last: Vec<String>,
    pub error: Option<String>,
    /// Plan with holes punched in idle images (reads every image once).
    pub compact: bool,
    /// Plan with the user's AVDs listed (unchecked: a device goes only when checked).
    pub include_devices: bool,
    /// The call in flight: what it is, and its last step.
    pub running: Option<Kind>,
    pub step: Option<String>,
    pub(crate) queued: Vec<Job>,
    /// Opened once: the first look at the host.
    loaded: bool,
    call: Call,
    waker: Option<rune::Waker>,
    worker: Option<Worker>,
    shared: Arc<Shared>,
}

impl Default for Tooling {
    fn default() -> Self {
        Tooling::with_call(sim_api::call_method)
    }
}

impl Tooling {
    pub fn with_call(call: Call) -> Tooling {
        Tooling {
            inventory: None,
            check: None,
            plan: Plan::default(),
            apple: Apple::default(),
            disk: crate::disk_use::Disk::default(),
            last: Vec::new(),
            error: None,
            compact: false,
            include_devices: false,
            running: None,
            step: None,
            queued: Vec::new(),
            loaded: false,
            call,
            waker: None,
            worker: None,
            shared: Arc::default(),
        }
    }

    /// Lets the pane reach the API; its thread starts at the first job.
    pub fn connect(&mut self, waker: rune::Waker) {
        self.waker = Some(waker);
    }

    fn send(&mut self, job: Job) -> bool {
        if self.worker.is_none()
            && let Some(waker) = self.waker.clone()
        {
            self.worker = Worker::spawn(self.call, self.shared.clone(), waker);
        }
        self.worker.as_ref().is_some_and(|w| w.jobs.send(job).is_ok())
    }

    /// Ends the worker after the job it is running, and waits for it: a test's calls end with the
    /// test, not in the next one's (#2069).
    #[cfg(test)]
    fn stop(&mut self) {
        if let Some(Worker { jobs, thread, .. }) = self.worker.take() {
            drop(jobs);
            thread.join().expect("the tooling worker");
        }
    }

    pub(crate) fn queue(&mut self, kind: Kind, method: &'static str, params: Value) {
        self.queued.push(Job { kind, method, params });
    }

    /// The Android reads: the SDK's inventory and the cached update check. Each platform is asked
    /// by name, so the Android call doesn't also walk Apple's tools.
    fn read_android(&mut self) {
        self.queue(Kind::Inventory, "tooling_inventory", json!({"platform": "android"}));
        self.queue(Kind::Check, "tooling_check", json!({"platform": "android", "offline": true}));
    }

    /// The Apple read, after Android's: it sizes every Xcode, which takes longer.
    fn read_apple(&mut self) {
        self.queue(Kind::AppleInventory, "tooling_inventory", json!({"platform": "ios"}));
    }

    /// A platform's cleanup plan.
    pub fn plan_of(&self, side: Side) -> &Plan {
        match side {
            Side::Android => &self.plan,
            Side::Apple => &self.apple.plan,
        }
    }

    fn plan_mut(&mut self, side: Side) -> &mut Plan {
        match side {
            Side::Android => &mut self.plan,
            Side::Apple => &mut self.apple.plan,
        }
    }

    // ----- presses ------------------------------------------------------------------------

    /// Reads both platforms' inventories and the cached update check again.
    pub fn refresh(&mut self) {
        if self.busy() {
            return;
        }
        self.error = None;
        self.read_android();
        self.read_apple();
        // Last: it measures every device, image and runtime, the slowest read.
        self.read_disk();
    }

    /// Fetches the SDK manifests older than a day, then compares.
    pub fn check_now(&mut self) {
        if self.busy() {
            return;
        }
        self.error = None;
        self.queue(Kind::Check, "tooling_check", json!({"platform": "android"}));
    }

    /// The cleanup's plan with the options on screen: deletes nothing.
    pub fn plan_cleanup(&mut self) {
        if self.busy() {
            return;
        }
        self.error = None;
        self.queue(Kind::Plan, "tooling_cleanup", json!({"compact": self.compact, "include_devices": self.include_devices}));
    }

    /// The simulator cleanup's plan: deletes nothing.
    pub fn plan_apple_cleanup(&mut self) {
        if self.busy() {
            return;
        }
        self.error = None;
        self.queue(Kind::ApplePlan, "tooling_cleanup", json!({"platform": "ios"}));
    }

    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::SeqCst);
    }

    pub fn set_compact(&mut self, on: bool) {
        self.compact = on;
        self.plan.set(None);
    }

    pub fn set_include_devices(&mut self, on: bool) {
        self.include_devices = on;
        self.plan.set(None);
    }

    /// Checks or unchecks a candidate of the Android plan, by path.
    pub fn toggle(&mut self, path: &str) {
        self.plan.toggle(path);
    }

    /// Whether the Android plan's candidate at `path` is checked.
    pub fn is_checked(&self, path: &str) -> bool {
        self.plan.is_checked(path)
    }

    /// The Android plan's candidates.
    pub fn candidates(&self) -> Vec<Candidate> {
        self.plan.candidates()
    }

    /// The Android plan's checked candidates: those that aren't devices and those that are.
    pub fn picked(&self) -> (Vec<String>, Vec<String>) {
        self.plan.picked()
    }

    /// Bytes the Android plan's checked candidates free.
    pub fn picked_bytes(&self) -> u64 {
        self.plan.picked_bytes()
    }

    /// How many packages have an update, per the last check.
    pub fn updates(&self) -> usize {
        self.check.as_ref().and_then(|c| c["updates"].as_u64()).unwrap_or(0) as usize
    }

    /// How many packages are staged and waiting for Apply, per the inventory.
    pub fn staged(&self) -> usize {
        let items = self.inventory.as_ref().and_then(|i| i["items"].as_array());
        items.into_iter().flatten().filter(|i| i["kind"] == "downloads").filter_map(|i| i["staged"].as_array()).map(Vec::len).sum()
    }

    /// How many calls are queued or running.
    pub fn busy(&self) -> bool {
        self.running.is_some() || !self.queued.is_empty()
    }

    /// What a confirmed [`Op`] runs (the sheet's yes).
    pub fn perform(&mut self, op: Op) {
        self.error = None;
        self.last.clear();
        match op {
            Op::Stage => self.queue(Kind::Stage, "tooling_stage", json!({"confirm": true})),
            Op::Apply => self.queue(Kind::Apply, "tooling_apply", json!({"confirm": true})),
            Op::Clean => {
                let Some(token) = self.plan.token() else {
                    self.error = Some("Plan the cleanup first".into());
                    return;
                };
                let (only, devices) = self.picked();
                self.queue(
                    Kind::Cleanup,
                    "tooling_cleanup",
                    json!({"dry_run": false, "plan_token": token, "compact": self.compact, "include_devices": self.include_devices,
                           "only": only, "devices": devices, "confirm": true}),
                );
            }
            Op::CleanApple => {
                let Some(token) = self.apple.plan.token() else {
                    self.error = Some("Plan the simulator cleanup first".into());
                    return;
                };
                // A runtime's path is its disk image's id, a device's caches its directory:
                // both are what `only` matches.
                let (only, _) = self.apple.plan.picked();
                self.queue(
                    Kind::AppleCleanup,
                    "tooling_cleanup",
                    json!({"platform": "ios", "dry_run": false, "plan_token": token, "only": only, "confirm": true}),
                );
            }
            Op::Reclaim => self.run_reclaim(),
        }
    }

    // ----- the poll -----------------------------------------------------------------------

    /// One poll: applies what the worker finished, starts the next queued call (one at a time, in
    /// order), and on the pane's first showing reads the host.
    pub fn tick(&mut self, showing: bool) -> Tick {
        let mut tick = Tick::default();
        if showing && !self.loaded {
            self.loaded = true;
            self.refresh();
        }
        let done: Vec<Outcome> = match &self.worker {
            Some(w) => w.results.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default(),
            None => Vec::new(),
        };
        for (kind, result) in done {
            self.running = None;
            self.step = None;
            tick.changed = true;
            match result {
                Ok(v) => tick.status = self.apply(kind, v).or(tick.status.take()),
                // Why there is no Apple inventory is the section's to say (off macOS, always).
                Err(e) if kind == Kind::AppleInventory => self.apple.inventory = Some(Err(e)),
                Err(e) => {
                    self.error = Some(format!("{}: {e}", kind.working()));
                    tick.status = Some(format!("tooling: {e}"));
                }
            }
        }
        if self.running.is_none() && !self.queued.is_empty() {
            let job = self.queued.remove(0);
            let kind = job.kind;
            if self.send(job) {
                self.running = Some(kind);
            } else {
                self.error = Some("no API in this window".into());
                self.queued.clear();
            }
            tick.changed = true;
        }
        if self.running.is_some() {
            let step = self.shared.progress.lock().ok().and_then(|p| p.as_ref().map(step_line));
            if step != self.step {
                self.step = step;
                tick.changed = true;
            }
            tick.wake = Some(0.4);
        }
        tick
    }

    /// Takes a finished call's answer; returns a status line.
    fn apply(&mut self, kind: Kind, v: Value) -> Option<String> {
        match kind {
            Kind::Inventory => self.inventory = Some(v),
            Kind::Check => self.check = Some(v),
            Kind::AppleInventory => self.apple.inventory = Some(Ok(v)),
            Kind::Plan => self.plan.set(Some(v)),
            Kind::ApplePlan => self.apple.plan.set(Some(v)),
            Kind::Stage | Kind::Apply => {
                self.last = result_lines(&v);
                let line = format!("{}: {} done", if kind == Kind::Stage { "stage" } else { "apply" }, v["done"].as_u64().unwrap_or(0));
                // What changed: read it again, behind the call.
                if self.queued.is_empty() {
                    self.read_android();
                }
                return Some(line);
            }
            Kind::Cleanup => return Some(self.cleaned(Side::Android, v)),
            Kind::AppleCleanup => return Some(self.cleaned(Side::Apple, v)),
            Kind::Storage | Kind::ReclaimPlan | Kind::Reclaim | Kind::Mark => return self.disk_done(kind, v),
        }
        None
    }

    /// A cleanup's answer: a plan that changed replaces the one on screen and nothing ran;
    /// otherwise the results, and that platform read again.
    fn cleaned(&mut self, side: Side, v: Value) -> String {
        let what = if side == Side::Apple { "simulator cleanup" } else { "cleanup" };
        if v["status"] == "replanned" {
            self.last = vec![v["note"].as_str().unwrap_or("the plan changed: review it again").to_owned()];
            self.plan_mut(side).set(Some(v));
            return format!("{what}: the plan changed, nothing ran");
        }
        self.last = result_lines(&v);
        let line = format!("{what}: freed {}", bytes(v["freed_bytes"].as_u64().unwrap_or(0)));
        self.plan_mut(side).set(None);
        if self.queued.is_empty() {
            match side {
                Side::Android => self.read_android(),
                Side::Apple => self.read_apple(),
            }
        }
        line
    }
}

/// `staging 1/2: platform-tools: downloading`.
fn step_line(p: &Progress) -> String {
    match p.total {
        Some(total) => format!("{} {}/{}: {}", p.phase, p.done + 1, total, p.message),
        None => p.message.clone(),
    }
}

/// One line a result: `deleted system_image x (freed 2.0 GB)`, or the reason it didn't.
fn result_lines(v: &Value) -> Vec<String> {
    let t = |x: &Value| x.as_str().unwrap_or("").to_owned();
    v["results"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            let detail = if let Some(b) = r["freed_bytes"].as_u64() {
                format!(" (freed {})", bytes(b))
            } else if let Some(why) = r["reason"].as_str() {
                format!(": {why}")
            } else if let (Some(from), Some(to)) = (r["from"].as_str(), r["to"].as_str()) {
                format!(" ({from} → {to})")
            } else {
                String::new()
            };
            let kind = r["kind"].as_str().map(|k| format!("{k} ")).unwrap_or_default();
            format!("{} {kind}{}{detail}", t(&r["status"]).replace('_', " "), t(&r["id"]))
        })
        .collect()
}

/// One candidate of a plan, as the pane lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub step: String,
    pub kind: String,
    pub id: String,
    pub path: String,
    pub bytes: Option<u64>,
    pub reason: String,
    pub device: bool,
}

impl Candidate {
    fn of(v: &Value) -> Candidate {
        let s = |k: &str| v[k].as_str().unwrap_or("").to_owned();
        Candidate {
            step: s("step"),
            kind: s("kind"),
            id: s("id"),
            path: s("path"),
            bytes: v["bytes"].as_u64(),
            reason: s("reason"),
            device: v["device"] == true,
        }
    }
}

/// Apply staged is on only with something staged and no call running.
pub fn apply_enabled(m: &Tooling) -> bool {
    !m.busy() && m.staged() > 0
}

/// Whether the pane's data is on screen: chosen, in a visible window.
pub fn showing(s: &State) -> bool {
    s.visible && (crate::sidebar::on_screen(s) == Some(PaneId::Tooling) || crate::placement::open_page(s) == Some(PaneId::Tooling))
}

/// The main window's poll step; returns whether something on screen changed.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let on = showing(s);
    let tick = s.tooling.tick(on);
    if let Some(line) = tick.status {
        s.status = Some(line);
    }
    if let Some(secs) = tick.wake {
        tx.wake_after(Duration::from_secs_f64(secs));
    }
    // A removal's dry run came back: its plan is the question.
    if s.tooling.disk.ask {
        crate::disk_use::ask(s);
    }
    tick.changed
}

// ----- the confirmation sheet ----------------------------------------------------------------

fn confirm_tool(id: &str, label: &str, about: String, consequence: &'static str, op: Op) -> Tool {
    let mut t = Tool::new(id, format!("tooling-{id}"), label).about(about);
    t.does = Does::Act(Action::Tooling(op));
    (t.destructive, t.consequence) = (true, consequence);
    t
}

/// Asks before staging: it downloads.
pub fn ask_stage(s: &mut State) {
    let n = s.tooling.updates();
    let tool = confirm_tool(
        "stage-updates",
        "Stage updates",
        format!("Download and unpack {n} update{} beside the SDK", if n == 1 { "" } else { "s" }),
        "Gigabytes may download; nothing installed changes until you apply.",
        Op::Stage,
    );
    crate::palette::confirm(s, &tool);
}

/// Asks before applying: it replaces installed packages.
pub fn ask_apply(s: &mut State) {
    let tool = confirm_tool(
        "apply-updates",
        "Apply staged updates",
        "Switch every staged package in over the installed one".to_owned(),
        "The installed copy is kept as the rollback copy for 7 days. A package a running device uses is refused.",
        Op::Apply,
    );
    crate::palette::confirm(s, &tool);
}

/// Asks before running the plan on screen, saying what goes.
pub fn ask_clean(s: &mut State) {
    let (items, devices) = s.tooling.picked();
    if items.is_empty() && devices.is_empty() {
        s.status = Some("Nothing is checked in the plan".into());
        return;
    }
    let mut about = format!(
        "Run the cleanup plan: {} item{} ({})",
        items.len(),
        if items.len() == 1 { "" } else { "s" },
        bytes(s.tooling.picked_bytes())
    );
    if !devices.is_empty() {
        about.push_str(&format!(", and delete the device{} {}", if devices.len() == 1 { "" } else { "s" }, devices.join(", ")));
    }
    let tool = confirm_tool("clean-up", "Clean up", about, crate::tools::UNDONE, Op::Clean);
    crate::palette::confirm(s, &tool);
}

/// Asks before running the simulator plan on screen: how many devices' caches are emptied and
/// which runtimes are deleted.
pub fn ask_clean_apple(s: &mut State) {
    let plan = &s.tooling.apple.plan;
    let picked: Vec<Candidate> = plan.candidates().into_iter().filter(|c| plan.is_checked(&c.path)).collect();
    if picked.is_empty() {
        s.status = Some("Nothing is checked in the simulator plan".into());
        return;
    }
    let caches = picked.iter().filter(|c| c.kind == "sim_cache").count();
    let runtimes: Vec<String> = picked.iter().filter(|c| c.kind == "sim_runtime").map(|c| apple_label(&s.tooling.apple, c)).collect();
    let mut parts = Vec::new();
    if caches > 0 {
        parts.push(format!("empty the caches and tmp of {caches} device{}", if caches == 1 { "" } else { "s" }));
    }
    if !runtimes.is_empty() {
        parts.push(format!("delete the runtime{} {}", if runtimes.len() == 1 { "" } else { "s" }, runtimes.join(", ")));
    }
    let about = format!("Run the simulator cleanup plan: {} ({})", parts.join(", and "), bytes(plan.picked_bytes()));
    let tool = confirm_tool("clean-up-simulators", "Clean up simulators", about, crate::tools::UNDONE, Op::CleanApple);
    crate::palette::confirm(s, &tool);
}

/// What a simulator candidate is called: a runtime by its OS and version (`iOS 18.2 (22C150)`),
/// a device's caches by the device's name, from the inventory; its id when the inventory doesn't
/// list it.
fn apple_label(apple: &Apple, c: &Candidate) -> String {
    let (kind, key) = if c.kind == "sim_runtime" { ("sim_runtime", "image_id") } else { ("sim_device", "path") };
    let Some(item) = apple.items(kind).into_iter().find(|i| i[key].as_str() == Some(c.path.as_str())) else {
        return c.id.clone();
    };
    if kind == "sim_runtime" { runtime_name(item) } else { item["name"].as_str().map_or_else(|| c.id.clone(), str::to_owned) }
}

/// What a runtime is to the host: booted devices use it, devices sit on it, only an installed
/// Xcode's SDK is paired with it, or nothing (what the simulator cleanup offers).
fn runtime_state(r: &Value) -> &'static str {
    let devices = r["devices"].as_u64().unwrap_or(0);
    let paired = r["referenced_by"].as_array().is_some_and(|refs| refs.iter().any(|x| x["kind"] == "sdk"));
    match (r["in_use"].as_bool(), devices, paired) {
        (Some(true), _, _) => "in use",
        (None, _, _) => "use unknown",
        (Some(false), 1.., _) => "idle",
        (Some(false), 0, true) => "paired with an SDK",
        (Some(false), 0, false) => "unused",
    }
}

/// `iOS 18.2 (22C150)`.
fn runtime_name(r: &Value) -> String {
    let os = serde_json::from_value::<sim_core::platform::AppleOs>(r["platform"].clone()).map_or("runtime", |os| os.label());
    match (r["version"].as_str(), r["revision"].as_str()) {
        (Some(v), Some(b)) => format!("{os} {v} ({b})"),
        (Some(v), None) => format!("{os} {v}"),
        _ => r["id"].as_str().unwrap_or(os).to_owned(),
    }
}

// ----- view ------------------------------------------------------------------------------------

/// A platform's part of the page: the title its sections sit under.
fn platform_heading(key: &str, title: &str, t: Theme) -> El {
    text(title.to_owned()).key(key.to_owned()).font(type_::BODY).color(t.text).pt(8.0)
}

fn section(title: &str, t: Theme) -> El {
    text(title.to_owned()).font(type_::SECTION).color(t.text_secondary).padding(2.0)
}

fn note(key: &str, line: String, t: Theme) -> El {
    text(line).key(key.to_owned()).font(type_::LABEL).color(t.text_secondary).wrap()
}

fn button(key: &str, glyph: &'static rune::Icon, label: &str, enabled: bool, t: Theme, on: impl Fn(&mut State) + 'static) -> El {
    let b = icon_button(key, glyph, label, true, t, on);
    if enabled { b } else { b.disabled(true) }
}

fn check_row(key: String, on: bool, label: String, detail: String, t: Theme, press: impl Fn(&mut State) + 'static) -> El {
    row()
        .key(key)
        .role("checkbox")
        .checked(on)
        .label(label.clone())
        .w_full()
        .gap(8.0)
        .center_y()
        .py(3.0)
        .on_press(press)
        .child(switch(on, t))
        .child(text(label).font(type_::MONO_CAPTION).color(t.text).wrap().grow(1.0).min_w(0.0))
        .child(text(detail).font(type_::LABEL).color(t.text_secondary))
}

/// The pane's body in the main window.
pub fn body(s: &State, t: Theme) -> El {
    let m = &s.tooling;
    let idle = !m.busy();
    let enabled = |b: El| if idle { b } else { b.disabled(true) };
    let trailing = vec![
        enabled(icon_button("tooling-refresh", &icons::REFRESH, "Reload", false, t, |s: &mut State| s.tooling.refresh())),
        enabled(icon_button("tooling-check", &icons::GLOBE, "Check now", false, t, |s: &mut State| s.tooling.check_now())),
    ];
    let mut c = col().key("panel-tooling").w_full().gap(8.0).child(header(PaneId::Tooling, trailing, t));
    if let Some(e) = &m.error {
        c = c.child(text(e.clone()).key("tooling-error").font(type_::LABEL).color(tok::accent(2, s.dark)).wrap());
    }
    if let Some(kind) = m.running {
        let line = match &m.step {
            Some(step) => format!("{}: {step}", kind.working()),
            None => format!("{}…", kind.working()),
        };
        let mut r = row()
            .key("tooling-progress")
            .w_full()
            .gap(8.0)
            .center_y()
            .child(text(line).font(type_::LABEL).color(t.text).wrap().grow(1.0).min_w(0.0));
        if kind.cancels() {
            r = r.child(icon_button("tooling-cancel", &icons::CLOSE, "Cancel", true, t, |s: &mut State| s.tooling.cancel()));
        }
        c = c.child(r);
    }
    c = c
        .child(crate::disk_use::section(s, t))
        .child(platform_heading("tooling-platform-android", "Android SDK", t))
        .child(inventory(m, t))
        .child(updates(m, t))
        .child(cleanup(m, t))
        .child(platform_heading("tooling-platform-apple", "Xcode and simulator runtimes", t))
        .child(apple(m, s.dark, t));
    if !m.last.is_empty() {
        let mut r = col().key("tooling-last").w_full().gap(2.0).child(section("Last run", t));
        for (i, l) in m.last.iter().enumerate() {
            r = r.child(note(&format!("tooling-last-{i}"), l.clone(), t));
        }
        c = c.child(r);
    }
    c
}

fn inventory(m: &Tooling, t: Theme) -> El {
    let mut c = col().key("tooling-inventory").w_full().gap(2.0).child(section("Inventory", t));
    let Some(inv) = &m.inventory else {
        return c.child(note("tooling-inventory-empty", "Reading the SDK…".to_owned(), t));
    };
    if let Some(n) = inv["note"].as_str() {
        c = c.child(note("tooling-inventory-note", n.to_owned(), t));
    }
    let updates = m.check.as_ref().and_then(|c| c["items"].as_array());
    let newest = |id: &str| -> Option<String> {
        let i = updates?.iter().find(|i| i["id"] == id && i["status"] == "update")?;
        Some(format!("update {} → {}", i["installed"].as_str().unwrap_or("?"), i["newest"]["revision"].as_str().unwrap_or("?")))
    };
    for i in inv["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| matches!(i["kind"].as_str(), Some("system_image" | "renderer" | "platform_tools" | "sdk_emulator")))
    {
        let id = i["id"].as_str().unwrap_or("").to_owned();
        let state = match (i["in_use"].as_bool(), i["referenced_by"].as_array().is_some_and(|r| !r.is_empty())) {
            (Some(true), _) => "in use",
            (None, _) => "use unknown",
            (Some(false), true) => "idle",
            (Some(false), false) => "unreferenced",
        };
        let mut parts = vec![i["bytes"].as_u64().map_or(String::new(), bytes), state.to_owned()];
        parts.extend(newest(&id));
        parts.retain(|p| !p.is_empty());
        let r = row()
            .key(format!("tooling-item-{id}"))
            .w_full()
            .gap(8.0)
            .center_y()
            .child(text(id).font(type_::MONO_CAPTION).color(t.text).wrap().grow(1.0).min_w(0.0))
            .child(text(parts.join("  ")).font(type_::LABEL).color(t.text_secondary));
        c = c.child(r);
    }
    if let Some(total) = inv["bytes"].as_u64() {
        c = c.child(note("tooling-inventory-total", format!("{} on disk", bytes(total)), t));
    }
    c
}

fn updates(m: &Tooling, t: Theme) -> El {
    let n = m.updates();
    let line = match &m.check {
        None => "Not checked yet".to_owned(),
        Some(c) => {
            let mut l = format!("{n} update{} available", if n == 1 { "" } else { "s" });
            if c["stale"] == true {
                l.push_str(&format!(" (stale: {})", c["stale_reason"].as_str().unwrap_or("the manifests are old")));
            }
            l
        }
    };
    let idle = !m.busy();
    col().key("tooling-updates").w_full().gap(4.0).child(section("Updates", t)).child(note("tooling-updates-line", line, t)).child(
        row()
            .gap(6.0)
            .child(button("tooling-stage", &icons::EXPORT, "Stage updates", idle && n > 0, t, |s: &mut State| ask_stage(s)))
            .child(button("tooling-apply", &icons::PLAY, "Apply staged", apply_enabled(m), t, |s: &mut State| ask_apply(s))),
    )
}

fn cleanup(m: &Tooling, t: Theme) -> El {
    let idle = !m.busy();
    let c = col()
        .key("tooling-cleanup")
        .w_full()
        .gap(4.0)
        .child(section("Cleanup", t))
        .child(check_row(
            "tooling-compact".into(),
            m.compact,
            "Compact idle images".into(),
            "holes, nothing lost".into(),
            t,
            |s: &mut State| {
                let on = !s.tooling.compact;
                s.tooling.set_compact(on);
            },
        ))
        .child(check_row(
            "tooling-devices".into(),
            m.include_devices,
            "List devices".into(),
            "deleted one by one".into(),
            t,
            |s: &mut State| {
                let on = !s.tooling.include_devices;
                s.tooling.set_include_devices(on);
            },
        ))
        .child(button("tooling-plan", &icons::SEARCH, "Plan cleanup", idle, t, |s: &mut State| s.tooling.plan_cleanup()));
    plan_rows(m, Side::Android, c, t)
}

/// A plan's candidates with their check boxes, what it keeps, the checked total and the button
/// that asks before running it; nothing before a plan was made.
fn plan_rows(m: &Tooling, side: Side, mut c: El, t: Theme) -> El {
    let plan = m.plan_of(side);
    let Some(value) = &plan.value else { return c };
    let p = side.key();
    let cands = plan.candidates();
    if cands.is_empty() {
        c = c.child(note(&format!("{p}-plan-empty"), "Nothing to clean up".to_owned(), t));
    }
    for (i, cand) in cands.iter().enumerate() {
        let path = cand.path.clone();
        let what = match (side, cand.step.as_str(), cand.kind.as_str()) {
            (_, "compact", _) => "compact".to_owned(),
            (Side::Apple, _, "sim_cache") => "caches and tmp".to_owned(),
            (Side::Apple, _, "sim_runtime") => "runtime".to_owned(),
            (_, _, kind) => kind.replace('_', " "),
        };
        let detail = [cand.bytes.map(bytes), Some(what)].into_iter().flatten().collect::<Vec<_>>().join("  ");
        let label = match side {
            Side::Apple => apple_label(&m.apple, cand),
            Side::Android if cand.device => format!("{} (device)", cand.id),
            Side::Android => cand.id.clone(),
        };
        let toggle = move |s: &mut State| s.tooling.plan_mut(side).toggle(&path);
        c = c.child(
            col()
                .key(format!("{p}-cand-{i}"))
                .w_full()
                .child(check_row(format!("{p}-check-{i}"), plan.is_checked(&cand.path), label, detail, t, toggle))
                .child(text(cand.reason.clone()).font(type_::LABEL).color(t.text_secondary).wrap().padding(0.0)),
        );
    }
    let kept = value["kept"].as_array().map_or(0, Vec::len);
    if kept > 0 {
        let why = match side {
            Side::Android => "in use, referenced, pinned or current",
            Side::Apple => "running, used by a device, paired with an SDK, pinned or unsettled",
        };
        c = c.child(note(&format!("{p}-kept"), format!("{kept} kept: {why}"), t));
    }
    let (items, devices) = plan.picked();
    let n = items.len() + devices.len();
    let ask: fn(&mut State) = match side {
        Side::Android => ask_clean,
        Side::Apple => ask_clean_apple,
    };
    c.child(note(&format!("{p}-plan-total"), format!("{n} checked, {}", bytes(plan.picked_bytes())), t)).child(button(
        &format!("{p}-run"),
        &icons::TRASH,
        "Clean up…",
        !m.busy() && n > 0,
        t,
        ask,
    ))
}

/// What the SDK pairings of `inv` are limited to, and by what (#6185); `None`: every OS's are there.
fn scope_note(inv: &Value) -> Option<String> {
    let oses: Vec<&str> = inv["scoped_to"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(|os| match os {
            "ios" => "iOS",
            "tvos" => "tvOS",
            "watchos" => "watchOS",
            "visionos" => "visionOS",
            other => other,
        })
        .collect();
    let by = inv["scoped_by"].as_str().map_or(String::new(), |by| format!(" ({by})"));
    Some(format!("Limited to {}{by}", oses.join(", ")))
}

/// The Apple half (#1371): Xcodes, runtimes, SDK mismatches and the simulator cleanup plan.
fn apple(m: &Tooling, dark: bool, t: Theme) -> El {
    let mut c = col().key("tooling-apple").w_full().gap(4.0);
    let inv = match &m.apple.inventory {
        None => return c.child(note("tooling-apple-empty", "Reading Xcode and the simulator runtimes…".to_owned(), t)),
        Some(Err(e)) => return c.child(note("tooling-apple-unavailable", e.clone(), t)),
        Some(Ok(inv)) => inv,
    };
    for (i, e) in inv["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).enumerate() {
        c = c.child(text(e.to_owned()).key(format!("tooling-apple-error-{i}")).font(type_::LABEL).color(tok::accent(2, dark)).wrap());
    }
    let item_row = |key: String, label: String, detail: Vec<String>| {
        row()
            .key(key)
            .w_full()
            .gap(8.0)
            .center_y()
            .child(text(label).font(type_::MONO_CAPTION).color(t.text).wrap().grow(1.0).min_w(0.0))
            .child(
                text(detail.into_iter().filter(|d| !d.is_empty()).collect::<Vec<_>>().join("  "))
                    .font(type_::LABEL)
                    .color(t.text_secondary),
            )
    };

    c = c.child(section("Xcode", t));
    let xcodes = m.apple.items("xcode");
    if xcodes.is_empty() {
        c = c.child(note("tooling-xcode-none", "No Xcode is installed".to_owned(), t));
    }
    for (i, x) in xcodes.iter().enumerate() {
        let mut detail = vec![x["bytes"].as_u64().map_or(String::new(), bytes)];
        if x["simee"] == true {
            detail.push("simee uses it".into());
        }
        if x["selected"] == true {
            detail.push("xcode-select".into());
        }
        c = c.child(item_row(format!("tooling-xcode-{i}"), x["id"].as_str().unwrap_or("Xcode").to_owned(), detail));
    }

    c = c.child(section("Runtimes", t));
    let runtimes = m.apple.items("sim_runtime");
    if runtimes.is_empty() {
        c = c.child(note("tooling-runtime-none", "No simulator runtime disk images".to_owned(), t));
    }
    for (i, r) in runtimes.iter().enumerate() {
        let devices = r["devices"].as_u64().unwrap_or(0);
        let detail = vec![
            r["bytes"].as_u64().map_or(String::new(), bytes),
            format!("{devices} device{}", if devices == 1 { "" } else { "s" }),
            runtime_state(r).to_owned(),
        ];
        let mut cell =
            col().key(format!("tooling-runtime-{i}")).w_full().child(item_row(format!("tooling-runtime-row-{i}"), runtime_name(r), detail));
        if let Some(n) = r["note"].as_str() {
            cell = cell.child(text(n.to_owned()).font(type_::LABEL).color(t.text_secondary).wrap());
        }
        c = c.child(cell);
    }

    let mismatches = inv["mismatches"].as_array().map(Vec::as_slice).unwrap_or_default();
    let limit = scope_note(inv);
    if !mismatches.is_empty() || limit.is_some() {
        c = c.child(section("SDK mismatches", t));
        if let Some(limit) = limit {
            c = c.child(note("tooling-apple-scope", limit, t));
        }
        for (i, mm) in mismatches.iter().enumerate() {
            let s = |k: &str| mm[k].as_str().unwrap_or("?");
            let line = format!("{} {}: runtime {} {}", s("xcode"), s("sdk"), s("runtime"), s("status"));
            let mut cell =
                col().key(format!("tooling-mismatch-{i}")).w_full().child(text(line).font(type_::MONO_CAPTION).color(t.text).wrap());
            for k in ["reason", "fix"] {
                if let Some(v) = mm[k].as_str() {
                    cell = cell.child(text(v.to_owned()).font(type_::LABEL).color(t.text_secondary).wrap());
                }
            }
            c = c.child(cell);
        }
    }
    if let Some(total) = inv["bytes"].as_u64() {
        c = c.child(note("tooling-apple-total", format!("{} on disk: Xcodes, runtimes and devices", bytes(total)), t));
    }

    c = c.child(section("Simulator cleanup", t)).child(note(
        "tooling-apple-cleanup-about",
        "Empties the caches of devices that aren't running and deletes runtimes no device or SDK uses. Devices stay.".to_owned(),
        t,
    ));
    c = c.child(button("tooling-apple-plan", &icons::SEARCH, "Plan cleanup", !m.busy(), t, |s: &mut State| s.tooling.plan_apple_cleanup()));
    plan_rows(m, Side::Apple, c, t)
}

// ----- scenes ----------------------------------------------------------------------------------

/// The demo's data: an SDK with an image nothing uses, an update, and a cleanup plan.
pub fn demo(m: &mut Tooling) {
    m.inventory = Some(json!({"platform": "android", "bytes": 21_400_000_000u64, "items": [
        {"kind": "system_image", "id": "system-images;android-36;google_apis;arm64-v8a", "bytes": 4_300_000_000u64, "in_use": true,
         "in_use_by": ["emulator-5554"], "referenced_by": [{"kind": "avd", "id": "Pixel_9"}]},
        {"kind": "system_image", "id": "system-images;android-35;default;arm64-v8a", "bytes": 2_800_000_000u64, "in_use": false,
         "in_use_by": [], "referenced_by": []},
        {"kind": "system_image", "id": "system-images;android-36;google-tv;arm64-v8a", "bytes": 8_100_000_000u64, "in_use": false,
         "in_use_by": [], "referenced_by": []},
        {"kind": "renderer", "id": "emulator;37.3.10", "bytes": 310_000_000u64, "in_use": false, "in_use_by": [], "referenced_by": []},
        {"kind": "platform_tools", "id": "platform-tools", "bytes": 24_000_000u64, "in_use": null, "in_use_by": [], "referenced_by": []},
        {"kind": "downloads", "id": ".downloads", "bytes": 17_000_000u64, "in_use": false, "in_use_by": [], "referenced_by": [],
         "staged": ["platform-tools@37.0.3"]}]}));
    m.check = Some(json!({"updates": 1, "stale": false, "items": [
        {"id": "platform-tools", "installed": "37.0.1", "status": "update", "newest": {"revision": "37.0.3"}}]}));
    m.plan.value = Some(json!({"plan_token": "0123456789abcdef", "kept": [{"id": "x", "why": "in use"}], "candidates": [
        {"step": "delete", "kind": "system_image", "id": "system-images;android-35;default;arm64-v8a", "path": "/sdk/system-images/android-35",
         "bytes": 2_800_000_000u64, "reason": "no AVD or golden in the 2 scanned homes uses it", "device": false},
        {"step": "delete", "kind": "system_image", "id": "system-images;android-36;google-tv;arm64-v8a", "path": "/sdk/system-images/android-36/google-tv",
         "bytes": 8_100_000_000u64, "reason": "no AVD or golden in the 2 scanned homes uses it", "device": false},
        {"step": "compact", "kind": "system_image", "id": "system-images;android-33;google_apis;arm64-v8a", "path": "/sdk/system-images/android-33",
         "bytes": 5_400_000_000u64, "reason": "zero runs in its disk images take space: holes give it back", "device": false},
        {"step": "delete", "kind": "avd", "id": "Old_Tablet", "path": "/avd/Old_Tablet.avd", "bytes": 1_200_000_000u64,
         "reason": "a device, deleted only by name", "device": true}]}));
    m.include_devices = true;
    m.compact = true;
    m.plan.unchecked.insert("/sdk/system-images/android-36/google-tv".into());
    apple_demo(&mut m.apple);
    crate::disk_use::demo(&mut m.disk);
    m.loaded = true;
}

/// The demo's Apple half: an Xcode, three runtimes (one in use, one only an SDK points at, one
/// nothing uses), a tvOS SDK whose runtime isn't installed, and a simulator plan.
fn apple_demo(a: &mut Apple) {
    a.inventory = Some(Ok(json!({"platform": "ios", "bytes": 61_300_000_000u64, "items": [
        {"kind": "xcode", "id": "Xcode 27.2.0 (27C82)", "path": "/Applications/Xcode-27.2.0.app", "bytes": 12_600_000_000u64,
         "simee": true, "selected": true, "in_use": true, "referenced_by": []},
        {"kind": "sim_runtime", "id": "com.apple.CoreSimulator.SimRuntime.iOS-27-2", "platform": "ios", "version": "27.2",
         "revision": "24C101", "image_id": "6E1D4C7A-1111-4E0C-9A57-0F3C7B9E2A01", "bytes": 9_800_000_000u64, "devices": 14,
         "in_use": true, "in_use_by": ["A1"], "referenced_by": [{"kind": "sdk", "id": "iphoneos27.2"}]},
        {"kind": "sim_runtime", "id": "com.apple.CoreSimulator.SimRuntime.watchOS-27-2", "platform": "watchos", "version": "27.2",
         "revision": "24S95", "image_id": "6E1D4C7A-2222-4E0C-9A57-0F3C7B9E2A02", "bytes": 4_100_000_000u64, "devices": 0,
         "in_use": false, "in_use_by": [], "referenced_by": [{"kind": "sdk", "id": "watchos27.2"}]},
        {"kind": "sim_runtime", "id": "com.apple.CoreSimulator.SimRuntime.iOS-18-2", "platform": "ios", "version": "18.2",
         "revision": "22C150", "image_id": "6E1D4C7A-3333-4E0C-9A57-0F3C7B9E2A03", "bytes": 7_900_000_000u64, "devices": 0,
         "in_use": false, "in_use_by": [], "referenced_by": []},
        {"kind": "sim_device", "id": "B7F0C2D4-0000-4A1B-8C3D-5E6F7A8B9C0D", "name": "iPhone 17 Pro", "set": "/devices",
         "path": "/devices/B7F0C2D4-0000-4A1B-8C3D-5E6F7A8B9C0D", "in_use": false, "referenced_by": []}],
        "mismatches": [{"xcode": "Xcode 27.2.0 (27C82)", "sdk": "appletvos27.2", "platform": "tvos", "runtime": "24K122",
         "status": "missing", "reason": "no tvOS runtime is installed", "fix": "xcodebuild -downloadPlatform tvOS"}]})));
    a.plan.value = Some(json!({"platform": "ios", "plan_token": "fedcba9876543210", "kept": [
        {"kind": "sim_runtime", "id": "com.apple.CoreSimulator.SimRuntime.iOS-27-2", "why": "14 devices use it"}], "candidates": [
        {"step": "clear", "kind": "sim_cache", "id": "B7F0C2D4-0000-4A1B-8C3D-5E6F7A8B9C0D",
         "path": "/devices/B7F0C2D4-0000-4A1B-8C3D-5E6F7A8B9C0D", "bytes": 640_000_000u64,
         "reason": "Library/Caches and tmp in 23 containers of iPhone 17 Pro: apps rebuild them", "device": false},
        {"step": "delete", "kind": "sim_runtime", "id": "com.apple.CoreSimulator.SimRuntime.iOS-18-2",
         "path": "6E1D4C7A-3333-4E0C-9A57-0F3C7B9E2A03", "bytes": 7_900_000_000u64,
         "reason": "no device uses it and no installed Xcode's SDK is paired with it", "device": false}]}));
}

/// `tooling-running`: a stage in flight, with its step.
pub fn running_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Tooling, false, true);
    s.tooling.running = Some(Kind::Stage);
    s.tooling.step = Some("staging 1/1: platform-tools: downloading 17.0 MB".into());
}

/// `tooling-confirm`: the confirmation sheet before running the plan.
pub fn confirm_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Tooling, false, true);
    s.tooling.toggle("/avd/Old_Tablet.avd");
    ask_clean(s);
}

/// `tooling-apple`: a Mac with no Android SDK, so the Xcode section is the page: its Xcode,
/// runtimes, the SDK mismatch and the simulator plan, all on screen.
pub fn apple_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Tooling, false, true);
    s.tooling.inventory = Some(json!({"platform": "android", "items": []}));
    s.tooling.check = None;
    s.tooling.plan.set(None);
}

/// `tooling-apple-confirm`: the confirmation sheet before running the simulator plan.
pub fn apple_confirm_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Tooling, false, true);
    ask_clean_apple(s);
}

/// The Tooling pane's headless scenes (#868, #1371).
pub static SCENES: &[crate::Scene] = &[
    ("tooling-apple", apple_scene),
    ("tooling-apple-confirm", apple_confirm_scene),
    ("tooling-confirm", confirm_scene),
    ("tooling-running", running_scene),
];

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::registry::testing::{info, press, window};

    /// The calls the fake API got, in order; tests that read it take [`SERIAL`] first, and stop
    /// their pane's worker ([`Tooling::stop`]) before letting it go: a call still in flight would
    /// land in the next test's list.
    static CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());
    static SERIAL: Mutex<()> = Mutex::new(());
    /// What the API answers for Apple's half off macOS.
    const APPLE_NOT_HERE: &str = "Apple's tools (Xcode, simulator runtimes, device sets) are only on macOS";

    fn fake(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        CALLS.lock().expect("calls").push((method.to_owned(), params.clone()));
        match method {
            "tooling_inventory" if params["platform"] == "ios" => Err(APPLE_NOT_HERE.into()),
            "tooling_inventory" => {
                Ok(json!({"items": [{"kind": "platform_tools", "id": "platform-tools", "in_use": false, "referenced_by": []}]}))
            }
            "tooling_check" => Ok(json!({"updates": 1, "items": []})),
            "tooling_stage" => {
                sim_api::call_step("staging", 0, 2, "platform-tools: downloading");
                let until = Instant::now() + Duration::from_secs(10);
                while !sim_api::call_canceled() && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(json!({"done": 0, "results": [{"id": "platform-tools", "status": "canceled", "reason": "canceled while staging"}]}))
            }
            "tooling_cleanup" if params["platform"] == "ios" && params["dry_run"] == false => Ok(json!({"freed_bytes": 7_900_000_000u64,
                "results": [{"id": "com.apple.CoreSimulator.SimRuntime.iOS-18-2", "kind": "sim_runtime", "status": "deleted",
                             "freed_bytes": 7_900_000_000u64}]})),
            "tooling_cleanup" if params["platform"] == "ios" => Ok(json!({"plan_token": "abab", "candidates": [], "kept": []})),
            "tooling_cleanup" if params["dry_run"] == false => {
                Ok(json!({"status": "replanned", "note": "the plan changed", "plan_token": "ffff", "candidates": []}))
            }
            "tooling_cleanup" => Ok(json!({"plan_token": "0123456789abcdef", "candidates": [], "kept": []})),
            "storage" => Ok(json!({"items": [], "bytes": 0, "reclaimable_bytes": 0, "suggestions": [], "now_unix": 0})),
            other => Err(format!("unexpected {other}")),
        }
    }

    fn live() -> Tooling {
        let mut m = Tooling::with_call(fake);
        m.connect(Arc::new(|| {}));
        m
    }

    /// Ticks until `done`, as the window's polls would.
    fn until(m: &mut Tooling, showing: bool, done: impl Fn(&Tooling) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done(m) {
            assert!(Instant::now() < end, "timed out");
            m.tick(showing);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn scene(s: &mut State) {
        crate::sidebar::scene(s, PaneId::Tooling, false, true);
    }

    /// Scrolls the pane until the Android SDK's heading is at its top: Disk use sits above it.
    fn show_android(rt: &mut rune::Runtime<State>) {
        let top = |rt: &rune::Runtime<State>, key: &str| info(rt, key).map_or(0.0, |e| e.rect[1]);
        let y = top(rt, "tooling-platform-android") - top(rt, "sidebar-body");
        rt.update(move |_, tx| tx.scroll_to_instant("sidebar-body", 0.0, y));
        crate::registry::testing::settle(rt);
    }

    /// Scrolls the pane until the Apple section's heading is at its top: it sits below the
    /// Android SDK's sections, past the window's height.
    fn show_apple(rt: &mut rune::Runtime<State>) {
        let top = |rt: &rune::Runtime<State>, key: &str| info(rt, key).map_or(0.0, |e| e.rect[1]);
        let y = top(rt, "tooling-platform-apple") - top(rt, "sidebar-body");
        rt.update(move |_, tx| tx.scroll_to_instant("sidebar-body", 0.0, y));
        crate::registry::testing::settle(rt);
    }

    fn texts(rt: &rune::Runtime<State>, key: &str) -> String {
        info(rt, key).and_then(|e| e.text).unwrap_or_default()
    }

    #[test]
    fn the_pane_lists_the_inventory_the_update_and_the_plan_with_check_boxes() {
        let mut rt = window(scene);
        rt.poll = None;
        assert!(info(&rt, "panel-tooling").is_some());
        for key in [
            "tooling-item-system-images;android-35;default;arm64-v8a",
            "tooling-item-platform-tools",
            "tooling-updates",
            "tooling-cleanup",
            "tooling-cand-0",
            "tooling-cand-3",
        ] {
            assert!(info(&rt, key).is_some(), "{key}");
        }
        assert!(texts(&rt, "tooling-updates-line").contains("1 update available"));
        let m = &rt.state.tooling;
        assert!(m.is_checked("/sdk/system-images/android-35"), "a plain candidate starts checked");
        assert!(!m.is_checked("/sdk/system-images/android-36/google-tv"), "unless the demo unchecked it");
        assert!(!m.is_checked("/avd/Old_Tablet.avd"), "a device starts unchecked");
        assert!(texts(&rt, "tooling-plan-total").starts_with("2 checked"), "{}", texts(&rt, "tooling-plan-total"));
        press(&mut rt, "tooling-check-1");
        assert!(rt.state.tooling.is_checked("/sdk/system-images/android-36/google-tv"), "a press checks it");
        assert!(texts(&rt, "tooling-plan-total").starts_with("3 checked"));
    }

    #[test]
    fn cleaning_up_asks_first_and_runs_the_reviewed_token_with_the_checked_paths_and_devices() {
        let mut rt = window(scene);
        rt.poll = None;
        show_android(&mut rt);
        press(&mut rt, "tooling-check-3");
        press(&mut rt, "tooling-run");
        assert!(info(&rt, "tool-confirm-sheet").is_some() && rt.state.actions.is_empty(), "asked, not run");
        let body = texts(&rt, "tool-confirm-body");
        assert!(body.contains("2 items") && body.contains("delete the device /avd/Old_Tablet.avd"), "{body}");
        press(&mut rt, "tool-confirm-cancel");
        assert!(rt.state.actions.is_empty(), "Cancel runs nothing");
        press(&mut rt, "tooling-run");
        press(&mut rt, "tool-confirm-yes");
        assert_eq!(rt.state.actions, [Action::Tooling(Op::Clean)]);
        rt.state.tooling.perform(Op::Clean);
        let job = rt.state.tooling.queued.last().expect("queued");
        assert_eq!((job.kind, job.method), (Kind::Cleanup, "tooling_cleanup"));
        let p = &job.params;
        assert_eq!(
            (p["dry_run"].clone(), p["plan_token"].clone(), p["confirm"].clone()),
            (json!(false), json!("0123456789abcdef"), json!(true))
        );
        assert_eq!(p["only"], json!(["/sdk/system-images/android-35", "/sdk/system-images/android-33"]));
        assert_eq!(p["devices"], json!(["/avd/Old_Tablet.avd"]), "a device goes by path: homes can share a name");
        assert_eq!((p["compact"].clone(), p["include_devices"].clone()), (json!(true), json!(true)), "the options of the reviewed plan");
    }

    #[test]
    fn nothing_checked_asks_nothing() {
        let mut rt = window(scene);
        rt.poll = None;
        for i in [0, 2] {
            press(&mut rt, &format!("tooling-check-{i}"));
        }
        press(&mut rt, "tooling-run");
        assert!(info(&rt, "tool-confirm-sheet").is_none(), "nothing to run");
        assert!(!rt.state.tooling.busy());
    }

    #[test]
    fn changing_the_options_drops_the_plan_it_was_made_with() {
        let mut m = Tooling::with_call(fake);
        demo(&mut m);
        assert!(m.plan.value.is_some());
        m.set_compact(false);
        assert!(m.plan.value.is_none() && m.candidates().is_empty(), "a plan is for its options");
        m.perform(Op::Clean);
        assert!(m.error.is_some() && m.queued.is_empty(), "no plan, no run");
    }

    #[test]
    fn the_first_showing_reads_the_host_from_the_cache_and_a_hidden_pane_reads_nothing() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        CALLS.lock().expect("calls").clear();
        let mut m = live();
        for _ in 0..3 {
            m.tick(false);
        }
        assert!(CALLS.lock().expect("calls").is_empty(), "closed: nothing is asked");
        until(&mut m, true, |m| m.inventory.is_some() && m.check.is_some());
        let calls = CALLS.lock().expect("calls").clone();
        assert_eq!(calls[0].0, "tooling_inventory");
        assert_eq!(calls[0].1, json!({"platform": "android"}), "the Android call walks no Apple tools");
        assert_eq!(calls[1], ("tooling_check".to_owned(), json!({"platform": "android", "offline": true})), "no network on opening");
        assert_eq!(m.updates(), 1);
        // Apple's read is in flight: it ends here.
        m.stop();
    }

    /// #1412: under `placed` Tooling is a stage page while the inspector shows Tools; the window's
    /// own poll (not `demo`) still reads the host, and a closed page reads nothing.
    #[test]
    fn the_placed_page_loads_its_data_through_the_window_poll() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        CALLS.lock().expect("calls").clear();
        let mut rt = window(|s| {
            s.layout = crate::layouts::Layout::Placed;
            s.tooling = live();
        });
        for _ in 0..5 {
            rt.frame(1.0 / 60.0);
        }
        assert!(CALLS.lock().expect("calls").is_empty(), "no page, no tab: nothing is asked");
        rt.update(|s, _| s.layouts.page = Some(PaneId::Tooling));
        assert!(rt.state.visible && showing(&rt.state));
        let end = Instant::now() + Duration::from_secs(5);
        while rt.state.tooling.inventory.is_none() && Instant::now() < end {
            rt.frame(1.0 / 60.0);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(rt.state.tooling.inventory.is_some(), "the page's first showing read the inventory");
        rt.state.tooling.stop();
    }

    #[test]
    fn a_stage_shows_its_step_and_cancel_stops_it() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        CALLS.lock().expect("calls").clear();
        let mut m = live();
        m.loaded = true;
        m.perform(Op::Stage);
        until(&mut m, false, |m| m.step.is_some());
        assert_eq!(m.running, Some(Kind::Stage));
        assert_eq!(m.step.as_deref(), Some("staging 1/2: platform-tools: downloading"));
        assert_eq!(CALLS.lock().expect("calls")[0].1["confirm"], json!(true), "the sheet's yes goes to the method");
        m.cancel();
        until(&mut m, false, |m| m.running.is_none() && !m.last.is_empty());
        assert!(m.last[0].starts_with("canceled platform-tools"), "{:?}", m.last);
        m.stop();
    }

    #[test]
    fn a_plan_that_changed_replaces_the_one_on_screen_and_nothing_is_reported_freed() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut m = live();
        m.loaded = true;
        demo(&mut m);
        m.perform(Op::Clean);
        until(&mut m, false, |m| {
            m.running.is_none() && m.queued.is_empty() && m.plan.value.as_ref().is_some_and(|p| p["status"] == "replanned")
        });
        assert_eq!(m.plan.value.as_ref().expect("plan")["plan_token"], "ffff", "the new plan is the one to review");
        assert_eq!(m.last, ["the plan changed"]);
        m.stop();
    }

    #[test]
    fn a_failed_call_is_said_in_the_pane() {
        let mut m = Tooling::with_call(|_, _, _| Err("no SDK".into()));
        m.connect(Arc::new(|| {}));
        m.plan_cleanup();
        until(&mut m, false, |m| m.error.is_some());
        assert_eq!(m.error.as_deref(), Some("Planning cleanup: no SDK"));
    }

    #[test]
    fn the_progress_line_counts_from_one_and_a_wait_counts_nothing() {
        let step = Progress { phase: "applying".into(), done: 1, total: Some(3), message: "x: checking".into() };
        assert_eq!(step_line(&step), "applying 2/3: x: checking");
        let wait = Progress { phase: "waiting".into(), done: 0, total: None, message: "x: waiting for emulator-5554 to stop".into() };
        assert_eq!(step_line(&wait), "x: waiting for emulator-5554 to stop");
    }

    #[test]
    fn results_read_as_one_line_each() {
        let v = json!({"results": [
            {"id": "a", "kind": "system_image", "status": "deleted", "freed_bytes": 2u64 << 30},
            {"id": "b", "status": "needs_confirmation", "reason": "the policy asks a person first"},
            {"id": "platform-tools", "status": "applied", "from": "36", "to": "37"}]});
        assert_eq!(
            result_lines(&v),
            [
                "deleted system_image a (freed 2.0 GB)",
                "needs confirmation b: the policy asks a person first",
                "applied platform-tools (36 → 37)"
            ]
        );
    }

    #[test]
    fn two_devices_sharing_a_name_are_told_apart_by_their_paths() {
        let mut m = Tooling::with_call(fake);
        m.plan.value = Some(json!({"plan_token": "0123456789abcdef", "candidates": [
            {"step": "delete", "kind": "avd", "id": "Pixel_8", "path": "/home-a/Pixel_8.avd", "device": true, "reason": "a device"},
            {"step": "delete", "kind": "avd", "id": "Pixel_8", "path": "/home-b/Pixel_8.avd", "device": true, "reason": "a device"}]}));
        m.toggle("/home-b/Pixel_8.avd");
        assert!(!m.is_checked("/home-a/Pixel_8.avd") && m.is_checked("/home-b/Pixel_8.avd"), "one is checked, not both");
        m.perform(Op::Clean);
        let job = m.queued.last().expect("queued");
        assert_eq!(job.params["devices"], json!(["/home-b/Pixel_8.avd"]), "the checked one, by path");
    }

    #[test]
    fn apply_needs_something_staged_and_a_busy_pane_queues_no_reads() {
        let mut m = Tooling::with_call(fake);
        assert_eq!(m.staged(), 0);
        demo(&mut m);
        assert_eq!(m.staged(), 1);
        let mut rt = window(scene);
        rt.poll = None;
        press(&mut rt, "tooling-apply");
        assert!(info(&rt, "tool-confirm-sheet").is_some(), "staged: Apply asks");
        press(&mut rt, "tool-confirm-cancel");
        rt.state.tooling.inventory = Some(json!({"items": []}));
        assert!(!apply_enabled(&rt.state.tooling), "nothing staged: Apply is off");
        rt.state.tooling.inventory = None;
        assert!(!apply_enabled(&rt.state.tooling));
        // While a job runs, Reload, Check now and Plan queue nothing.
        let mut m = Tooling::with_call(fake);
        m.running = Some(Kind::Stage);
        m.refresh();
        m.check_now();
        m.plan_cleanup();
        assert!(m.queued.is_empty(), "a running job isn't joined by reads");
    }

    /// #6185: a host limited to some OSes hides the others' pairings, so the pane says so, with or without rows.
    #[test]
    fn the_sdk_mismatches_say_what_the_host_limits_them_to() {
        let mut rt = window(scene);
        rt.poll = None;
        assert!(info(&rt, "tooling-apple-scope").is_none(), "nothing is limited");
        for rows in [json!([]), json!([{"xcode": "Xcode 27.1", "sdk": "iphoneos27.1", "runtime": "24A94232", "status": "missing"}])] {
            let some = rows.as_array().is_some_and(|r| !r.is_empty());
            rt.update(|s, _| {
                s.tooling.apple.inventory = Some(Ok(json!({"platform": "ios", "items": [], "mismatches": rows,
                    "scoped_to": ["ios", "tvos"], "scoped_by": "SIMEE_APPLE_OSES"})));
            });
            show_apple(&mut rt);
            assert_eq!(texts(&rt, "tooling-apple-scope"), "Limited to iOS, tvOS (SIMEE_APPLE_OSES)");
            assert_eq!(info(&rt, "tooling-mismatch-0").is_some(), some);
        }
    }

    /// #1371: Apple's half under its own heading: the Xcode, each runtime by OS and version with
    /// its devices and state, the SDK whose runtime isn't installed, and the simulator plan.
    #[test]
    fn the_apple_section_lists_xcodes_runtimes_mismatches_and_the_simulator_plan() {
        let mut rt = window(scene);
        rt.poll = None;
        for key in [
            "tooling-platform-android",
            "tooling-platform-apple",
            "tooling-xcode-0",
            "tooling-runtime-0",
            "tooling-runtime-2",
            "tooling-mismatch-0",
            "tooling-apple-cand-0",
            "tooling-apple-cand-1",
            "tooling-apple-kept",
        ] {
            assert!(info(&rt, key).is_some(), "{key}");
        }
        assert!(info(&rt, "tooling-apple-unavailable").is_none());
        let a = &rt.state.tooling.apple;
        let runtimes = a.items("sim_runtime");
        let named: Vec<(String, &str)> = runtimes.iter().map(|r| (runtime_name(r), runtime_state(r))).collect();
        assert_eq!(
            named,
            [
                ("iOS 27.2 (24C101)".to_owned(), "in use"),
                ("watchOS 27.2 (24S95)".to_owned(), "paired with an SDK"),
                ("iOS 18.2 (22C150)".to_owned(), "unused")
            ]
        );
        let cands = a.plan.candidates();
        assert_eq!(apple_label(a, &cands[0]), "iPhone 17 Pro", "a device's caches go by the device's name");
        assert_eq!(apple_label(a, &cands[1]), "iOS 18.2 (22C150)", "a runtime by its OS and version");
        assert!(texts(&rt, "tooling-apple-plan-total").starts_with("2 checked"), "{}", texts(&rt, "tooling-apple-plan-total"));
        assert!(texts(&rt, "tooling-plan-total").starts_with("2 checked"), "the Android plan is its own");
    }

    #[test]
    fn a_runtime_is_in_use_idle_paired_or_unused_and_unknown_when_a_set_was_unlisted() {
        let r = |in_use: Value, devices: u64, sdk: bool| {
            let refs = if sdk { json!([{"kind": "sdk", "id": "iphoneos27.2"}]) } else { json!([]) };
            runtime_state(&json!({"in_use": in_use, "devices": devices, "referenced_by": refs}))
        };
        assert_eq!(r(json!(true), 3, true), "in use");
        assert_eq!(r(json!(false), 3, false), "idle");
        assert_eq!(r(json!(false), 0, true), "paired with an SDK");
        assert_eq!(r(json!(false), 0, false), "unused");
        assert_eq!(r(Value::Null, 0, false), "use unknown");
        assert_eq!(runtime_name(&json!({"platform": "visionos", "version": "27.2"})), "visionOS 27.2");
        assert_eq!(runtime_name(&json!({"id": "com.apple.CoreSimulator.SimRuntime.x"})), "com.apple.CoreSimulator.SimRuntime.x");
    }

    #[test]
    fn simulator_cleanup_asks_first_and_runs_the_reviewed_token_with_the_checked_paths() {
        let mut rt = window(scene);
        rt.poll = None;
        show_apple(&mut rt);
        press(&mut rt, "tooling-apple-check-0");
        assert!(!rt.state.tooling.apple.plan.is_checked("/devices/B7F0C2D4-0000-4A1B-8C3D-5E6F7A8B9C0D"), "a press unchecks it");
        assert!(rt.state.tooling.is_checked("/sdk/system-images/android-35"), "the Android plan isn't touched");
        press(&mut rt, "tooling-apple-run");
        assert!(info(&rt, "tool-confirm-sheet").is_some() && rt.state.actions.is_empty(), "asked, not run");
        let body = texts(&rt, "tool-confirm-body");
        assert!(body.contains("delete the runtime iOS 18.2 (22C150)") && !body.contains("caches"), "{body}");
        press(&mut rt, "tool-confirm-yes");
        assert_eq!(rt.state.actions, [Action::Tooling(Op::CleanApple)]);
        rt.state.tooling.perform(Op::CleanApple);
        let job = rt.state.tooling.queued.last().expect("queued");
        assert_eq!((job.kind, job.method), (Kind::AppleCleanup, "tooling_cleanup"));
        assert_eq!(
            job.params,
            json!({"platform": "ios", "dry_run": false, "plan_token": "fedcba9876543210",
                   "only": ["6E1D4C7A-3333-4E0C-9A57-0F3C7B9E2A03"], "confirm": true}),
            "the runtime by its disk image's id, as the plan named it"
        );
    }

    #[test]
    fn the_simulator_plan_is_asked_by_platform_and_nothing_checked_asks_nothing() {
        let mut m = Tooling::with_call(fake);
        m.plan_apple_cleanup();
        let job = m.queued.last().expect("queued");
        assert_eq!((job.kind, job.params.clone()), (Kind::ApplePlan, json!({"platform": "ios"})), "a dry run: no dry_run, no token");
        let mut m = Tooling::with_call(fake);
        m.perform(Op::CleanApple);
        assert!(m.error.is_some() && m.queued.is_empty(), "no plan, no run");
        let mut rt = window(scene);
        rt.poll = None;
        show_apple(&mut rt);
        for i in [0, 1] {
            press(&mut rt, &format!("tooling-apple-check-{i}"));
        }
        press(&mut rt, "tooling-apple-run");
        assert!(info(&rt, "tool-confirm-sheet").is_none(), "nothing checked: nothing to run");
        ask_clean_apple(&mut rt.state);
        assert!(rt.state.status.as_deref() == Some("Nothing is checked in the simulator plan"));
    }

    /// Off macOS the API answers that Apple's tools need macOS: the section says it, the pane shows
    /// no error, the Android half reads as before, Apple's call comes after Android's, and the
    /// Disk use section's `storage` after both.
    #[test]
    fn off_macos_the_apple_section_says_why_and_the_pane_has_no_error() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        CALLS.lock().expect("calls").clear();
        let mut m = live();
        until(&mut m, true, |m| m.apple.inventory.is_some() && !m.busy());
        assert_eq!(m.apple.inventory, Some(Err(APPLE_NOT_HERE.to_owned())));
        assert!(m.error.is_none() && m.inventory.is_some() && m.check.is_some());
        m.stop();
        let calls: Vec<(String, Value)> = CALLS.lock().expect("calls").clone();
        // Apple's read after Android's, and Disk use's measuring, the slowest, last.
        let tail: Vec<&(String, Value)> = calls.iter().rev().take(2).rev().collect();
        assert_eq!(tail, [&("tooling_inventory".to_owned(), json!({"platform": "ios"})), &("storage".to_owned(), json!({}))]);
        let mut rt = window(scene);
        rt.poll = None;
        rt.update(|s, _| s.tooling.apple.inventory = Some(Err(APPLE_NOT_HERE.into())));
        show_apple(&mut rt);
        assert_eq!(texts(&rt, "tooling-apple-unavailable"), APPLE_NOT_HERE);
        assert!(info(&rt, "tooling-apple-plan").is_none(), "no plan to make without Apple's tools");
        assert!(info(&rt, "tooling-error").is_none());
    }

    #[test]
    fn a_simulator_cleanup_reports_what_it_freed_and_reads_only_the_apple_half_again() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        CALLS.lock().expect("calls").clear();
        let mut m = live();
        m.loaded = true;
        apple_demo(&mut m.apple);
        m.perform(Op::CleanApple);
        until(&mut m, false, |m| m.apple.plan.value.is_none() && !m.busy() && CALLS.lock().expect("calls").len() == 2);
        assert_eq!(m.last, ["deleted sim_runtime com.apple.CoreSimulator.SimRuntime.iOS-18-2 (freed 7.4 GB)"]);
        let methods: Vec<(String, Value)> = CALLS.lock().expect("calls").iter().map(|(m, p)| (m.clone(), p["platform"].clone())).collect();
        assert_eq!(
            methods,
            [("tooling_cleanup".to_owned(), json!("ios")), ("tooling_inventory".to_owned(), json!("ios"))],
            "the Android SDK isn't walked again"
        );
        m.stop();
    }

    #[test]
    fn the_tools_pane_methods_open_this_pane() {
        for m in ["tooling_inventory", "tooling_check", "tooling_stage", "tooling_apply", "tooling_cleanup"] {
            assert_eq!(crate::tools::does(m), Does::Pane(PaneId::Tooling), "{m}");
        }
    }
}
