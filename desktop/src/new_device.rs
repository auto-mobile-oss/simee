//! The device list's New device button and its create-device window (#602, #835): creates an iOS
//! device in the default device set or an Android AVD from an installed system image, through the
//! API's `create`, as `simee create` does.
//!
//! The window walks four steps, with Back and Next:
//!
//! 1. **Platform and form factor**: iOS or Android, then one tile per form factor, each with the
//!    device's icon from [`sim_core::device_icons`] (the website's devices page draws the same
//!    ones). A pair the support matrix refuses ([`Kind::new`]) is disabled with the matrix's
//!    reason, and so is one the host has no device type for once the catalog has loaded.
//! 2. **Device type** (iOS) or **hardware profile** (Android): the API's `device_types` of that
//!    form factor (a type the service names no form factor for is offered under every one).
//! 3. **Runtime** or **system image**: the API's `runtimes` that fit the device type
//!    ([`sim_core::form_factor::runtime_fits_profile`]: on Android the hardware profile too, so
//!    the XR headset never gets the glasses' image); when none fits, the step says so and Next
//!    is refused. The newest is the host's ABI's first, then by API level.
//! 4. **Options**: the name (the device type's on iOS; on Android the profile's with the API
//!    level, `pixel_fold_36`, unique in the list, until one is typed) and what the device gets
//!    from its profile: screen, density, shape, the fold and its inputs. `create` takes no screen,
//!    density or input of its own, so these are shown, not asked.
//!
//! ←/→ (and ↑/↓ a row of tiles) move between tiles, ↑/↓ through a step's list, Return is Next
//! (Create on the last step) and Escape cancels. A create outlives its window: closed and
//! reopened, its result is still reported. Create only creates: the new device is listed under
//! Not running, and booting it (a click on its row) goes through admission as any boot does.
//!
//! Every API call runs on a thread of its own (a device type listing asks the simulator service,
//! a create writes an AVD), so the window never waits; tests run them inline with a stand-in
//! [`Call`].

use std::sync::mpsc;

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, El, Icon, Key, KeyEvent, LineCap, Shape as Drawing, TextEdit, Tx, canvas, col, el, row, text};
use serde_json::{Value, json};
use sim_api::Session;
use sim_core::device::{DeviceTypeInfo, RuntimeInfo, runtime_runs};
use sim_core::device_icons::{self, BOX};
use sim_core::form_factor::{
    Density, FormFactor, InputMethod, Kind, Profile, Shape, Unsupported, host_abi, runtime_fits_profile, runtime_order,
};
use sim_core::platform::Platform;

use crate::State;
use crate::admission::Call;

/// What the window says while its create runs.
const CREATING: &str = "Creating…";

/// What the window says while it lists the platform's catalog.
const LOADING: &str = "Loading…";

/// What a window opened over a running create says, until the create lands.
const STILL_CREATING: &str = "A device is still being created";

/// The name field's key.
pub const NAME_KEY: &str = "new-device-name";

/// Tiles in a row of the first step.
const TILES_PER_ROW: usize = 4;

/// How the window checks a (platform, form factor) pair: [`Kind::new`], or a stand-in in tests.
pub type KindOf = fn(Platform, FormFactor) -> Result<Kind, Unsupported>;

/// The window's steps, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Kind,
    Type,
    Runtime,
    Options,
}

impl Step {
    pub const ALL: [Step; 4] = [Step::Kind, Step::Type, Step::Runtime, Step::Options];

    fn index(self) -> usize {
        Step::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    fn next(self) -> Option<Step> {
        Step::ALL.get(self.index() + 1).copied()
    }

    fn back(self) -> Option<Step> {
        self.index().checked_sub(1).map(|i| Step::ALL[i])
    }

    /// The step's name, in the platform's words.
    pub fn title(self, platform: Platform) -> &'static str {
        match (self, platform) {
            (Step::Kind, _) => "Form factor",
            (Step::Type, Platform::Ios) => "Device type",
            (Step::Type, Platform::Android) => "Hardware profile",
            (Step::Runtime, Platform::Ios) => "Runtime",
            (Step::Runtime, Platform::Android) => "System image",
            (Step::Options, _) => "Options",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Step::Kind => "kind",
            Step::Type => "type",
            Step::Runtime => "runtime",
            Step::Options => "options",
        }
    }
}

/// What the window shows and has chosen.
pub struct Form {
    pub platform: Platform,
    pub form_factor: FormFactor,
    pub step: Step,
    pub types: Vec<DeviceTypeInfo>,
    pub runtimes: Vec<RuntimeInfo>,
    /// The catalog has landed, so a form factor with no device type can say so.
    pub loaded: bool,
    /// The chosen device type, an index into `types`.
    pub device_type: Option<usize>,
    /// The chosen runtime or system image, by identifier.
    pub runtime: Option<String>,
    /// The name was typed, so a new device type no longer renames it.
    pub named: bool,
    pub error: Option<String>,
    /// What the window waits for ("Loading…", "Creating…").
    pub busy: Option<&'static str>,
    kind_of: KindOf,
}

impl Form {
    fn new(platform: Platform, kind_of: KindOf) -> Form {
        Form {
            platform,
            form_factor: FormFactor::Phone,
            step: Step::Kind,
            types: Vec::new(),
            runtimes: Vec::new(),
            loaded: false,
            device_type: None,
            runtime: None,
            named: false,
            error: None,
            busy: None,
            kind_of,
        }
    }

    /// The kind a form factor's tile makes on this platform, or why it's disabled: the support
    /// matrix's reason, or (once the catalog is in) that the host has no device type for it.
    pub fn tile(&self, form_factor: FormFactor) -> Result<Kind, String> {
        let kind = (self.kind_of)(self.platform, form_factor).map_err(|u| sentence(u.reason))?;
        if self.loaded && !self.types.iter().any(|t| t.form_factor == Some(form_factor)) {
            return Err(no_types(kind));
        }
        if self.loaded && !self.has_runtime_for(kind) {
            return Err(NEEDS_DUO_RUNTIME.into());
        }
        Ok(kind)
    }

    /// Whether some installed runtime runs a device type of `kind`: always true but for the iPhone
    /// Duo, which only iOS 27.1 and later runtimes have.
    fn has_runtime_for(&self, kind: Kind) -> bool {
        if kind.platform != Platform::Ios || kind.form_factor != FormFactor::Foldable {
            return true;
        }
        let of = || self.types.iter().filter(|t| t.form_factor == Some(FormFactor::Foldable));
        of().any(|t| self.runtimes.iter().any(|r| runs(self.platform, FormFactor::Foldable, t, r)))
    }

    /// The chosen kind, if its tile is enabled.
    pub fn kind(&self) -> Option<Kind> {
        self.tile(self.form_factor).ok()
    }

    /// The device types the chosen form factor offers, as indices into `types`: its own, then
    /// those the service names no form factor for.
    pub fn kind_types(&self) -> Vec<usize> {
        let of = |want: Option<FormFactor>| self.types.iter().enumerate().filter(move |(_, t)| t.form_factor == want).map(|(i, _)| i);
        of(Some(self.form_factor)).chain(of(None)).collect()
    }

    pub fn chosen_type(&self) -> Option<&DeviceTypeInfo> {
        self.device_type.filter(|i| self.kind_types().contains(i)).and_then(|i| self.types.get(i))
    }

    /// The runtimes the chosen device type (and, on Android, hardware profile) can run: none if
    /// none fits. A type that names no form factor takes every runtime that runs it; a runtime
    /// that lists the types it runs (the device-specific `iOS-27-2-iPhone19-4`) takes only those
    /// (#2893).
    pub fn fitting(&self) -> Vec<&RuntimeInfo> {
        let Some(t) = self.chosen_type() else { return Vec::new() };
        self.runtimes
            .iter()
            .filter(|r| {
                t.form_factor.is_none_or(|f| runtime_fits_profile(self.platform, f, &t.identifier, &r.identifier))
                    && runtime_runs(r, Some(&t.identifier))
            })
            .collect()
    }

    /// Why nothing can be created yet: the runtimes are installed, but none fits the chosen type.
    pub fn no_fit(&self) -> Option<String> {
        let t = self.chosen_type()?;
        if self.runtimes.is_empty() || !self.fitting().is_empty() {
            return None;
        }
        let hint = match self.platform {
            Platform::Android => "Install one with `emu -provision 36`, or choose another hardware profile",
            Platform::Ios => "Install the runtime in Xcode's Settings, Components, or choose another device type",
        };
        let what = if self.platform == Platform::Android { "image" } else { "runtime" };
        Some(format!("No installed {what} fits {}. {hint}", t.name))
    }

    fn chosen_runtime(&self) -> Option<&RuntimeInfo> {
        self.runtime.as_ref().and_then(|id| self.runtimes.iter().find(|r| &r.identifier == id))
    }

    /// What the new device gets: the kind's reference profile for the chosen image, with an iOS
    /// device type's own screen, or an Android foldable's hardware.
    pub fn profile(&self) -> Option<Profile> {
        let kind = self.kind()?;
        let t = self.chosen_type()?;
        let tag = self.runtime.as_deref().and_then(|r| r.split(';').nth(2)).unwrap_or_default();
        let mut p = kind.image_profile(tag);
        match self.platform {
            Platform::Ios if t.screen_width > 0.0 && t.screen_height > 0.0 => {
                let scale = Density::Scale(t.screen_scale.round().max(1.0) as u32);
                p = p.with_screen(t.screen_width as u32, t.screen_height as u32, scale);
            }
            Platform::Android if kind.form_factor == FormFactor::Foldable => {
                if let Some(h) = sim_core::fold::device(&t.identifier) {
                    p = p.with_screen(h.lcd.0, h.lcd.1, Density::Dpi(h.lcd.2));
                    if let Some(fold) = &mut p.fold {
                        fold.angle = h.hinge.default;
                        if let Some(r) = h.hinge.folded {
                            (fold.folded_width, fold.folded_height) = (r.width, r.height);
                        }
                    }
                }
            }
            _ => {}
        }
        Some(p)
    }

    /// Whether the step's choice lets Next go on, or why not.
    pub fn ready(&self) -> Result<(), String> {
        match self.step {
            Step::Kind => self.tile(self.form_factor).map(|_| ()),
            Step::Type => self.chosen_type().map(|_| ()).ok_or_else(|| format!("Choose a {}", self.type_word())),
            Step::Runtime => match self.no_fit() {
                Some(why) => Err(why),
                None if self.chosen_runtime().is_none() => Err(format!("Choose a {}", self.runtime_word())),
                None => Ok(()),
            },
            Step::Options => Ok(()),
        }
    }

    fn type_word(&self) -> &'static str {
        if self.platform == Platform::Android { "hardware profile" } else { "device type" }
    }

    fn runtime_word(&self) -> &'static str {
        if self.platform == Platform::Android { "system image" } else { "runtime" }
    }
}

/// Whether runtime `r` runs device type `t` of `form_factor`: the form factor's runtimes, and of
/// those the ones that run the type when the runtime lists its types.
fn runs(platform: Platform, form_factor: FormFactor, t: &DeviceTypeInfo, r: &RuntimeInfo) -> bool {
    runtime_fits_profile(platform, form_factor, &t.identifier, &r.identifier) && runtime_runs(r, Some(&t.identifier))
}

/// Why the iOS Foldable tile is disabled when the host has the iPhone Duo but no runtime for it.
const NEEDS_DUO_RUNTIME: &str = "Needs an iOS 27.1+ runtime with the iPhone Duo.";

/// A reason as a sentence: capitalized, with a full stop.
fn sentence(s: &str) -> String {
    let mut c = s.chars();
    let out: String = c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect());
    if out.ends_with('.') { out } else { format!("{out}.") }
}

/// Why a supported kind's tile is disabled: the host lists no device type for it.
fn no_types(kind: Kind) -> String {
    if kind.platform == Platform::Ios && kind.form_factor == FormFactor::Auto {
        return "CarPlay is a display an iPhone attaches, not a device type: create an iPhone and attach CarPlay from its toolbar.".into();
    }
    format!("No {} device types are available on this host.", kind.label())
}

/// A call in flight.
enum Job {
    Catalog(Platform),
    Create(String),
}

type Pending = Option<(Job, mpsc::Receiver<Result<Value, String>>)>;

/// The window and its line to the API.
pub struct NewDevice {
    call: Call,
    kind_of: KindOf,
    waker: Option<rune::Waker>,
    /// The catalog being listed. Closing the window leaves it to land on nothing.
    pending: Pending,
    /// The create being made. Kept on its own, so a window closed and opened again while it
    /// runs neither loses its result nor starts a second create.
    creating: Pending,
    pub form: Option<Form>,
    pub name: TextEdit,
    /// A click just focused the name field on a suggested name: the caret the click puts down
    /// selects the whole name instead (#660).
    select_on_click: bool,
    /// Whether this host can run iOS devices (#2016). Where it can't, the window is Android's
    /// alone: no platform switch, no iOS tile, no iOS-first default.
    ios: bool,
}

impl Default for NewDevice {
    fn default() -> Self {
        let mut n = Self::with_call(sim_api::call_method);
        n.ios = crate::host_terms::HOST == crate::host_terms::Host::Macos;
        n
    }
}

impl NewDevice {
    pub fn with_call(call: Call) -> Self {
        NewDevice {
            call,
            kind_of: Kind::new,
            waker: None,
            pending: None,
            creating: None,
            form: None,
            name: TextEdit::new(""),
            select_on_click: false,
            ios: true,
        }
    }

    /// Calls run on their own thread from now on, waking the window when they land.
    pub fn connect(&mut self, waker: rune::Waker) {
        self.waker = Some(waker);
    }

    pub fn showing(&self) -> bool {
        self.form.is_some()
    }

    /// Whether a call is in flight.
    pub fn busy(&self) -> bool {
        self.pending.is_some() || self.creating.is_some()
    }
}

/// The platform a new window starts on: iOS where the host has the simulator service.
fn first_platform(ios: bool) -> Platform {
    if ios { Platform::Ios } else { Platform::Android }
}

/// The New device button: opens the window and lists the first platform's catalog.
pub fn open(s: &mut State) {
    if s.new_device.form.is_some() {
        return;
    }
    let mut form = Form::new(first_platform(s.new_device.ios), s.new_device.kind_of);
    if s.new_device.creating.is_some() {
        form.error = Some(STILL_CREATING.into());
    }
    s.new_device.form = Some(form);
    s.new_device.name = TextEdit::new("");
    load(s, first_platform(s.new_device.ios));
}

/// Cancel, Escape or a press outside: closes the window. A create already sent still lands, and
/// says so on the status line.
pub fn cancel(s: &mut State) {
    s.new_device.form = None;
}

/// Shows `platform`'s form factors, once the API has listed its catalog. The chosen form factor
/// stays when the platform offers it.
pub fn set_platform(s: &mut State, platform: Platform) {
    let kind_of = s.new_device.kind_of;
    let ios = s.new_device.ios;
    let Some(form) = &mut s.new_device.form else { return };
    if (platform == Platform::Ios && !ios) || form.platform == platform || form.busy == Some(CREATING) {
        return;
    }
    let keep = kind_of(platform, form.form_factor).is_ok();
    let form_factor = if keep { form.form_factor } else { FormFactor::Phone };
    *form = Form { named: form.named, form_factor, ..Form::new(platform, kind_of) };
    load(s, platform);
}

fn load(s: &mut State, platform: Platform) {
    if let Some(form) = &mut s.new_device.form {
        form.busy = Some(LOADING);
    }
    let p = platform.as_str();
    start(s, Job::Catalog(platform), move |call| {
        let mut session = Session::default();
        let types = call(&mut session, "device_types", &json!({ "platform": p }))?;
        let runtimes = call(&mut session, "runtimes", &json!({ "platform": p }))?;
        Ok(json!({ "types": types, "runtimes": runtimes }))
    });
}

/// Runs `work` with the API: on a thread when the window is live, else at once.
fn start(s: &mut State, job: Job, work: impl FnOnce(Call) -> Result<Value, String> + Send + 'static) {
    let call = s.new_device.call;
    let Some(waker) = s.new_device.waker.clone() else {
        let answer = work(call);
        land(s, job, answer);
        return;
    };
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("simee-new-device".into()).spawn(move || {
        let _ = tx.send(work(call));
        waker();
    });
    match spawned {
        Ok(_) => {
            let create = matches!(job, Job::Create(_));
            *slot(&mut s.new_device, create) = Some((job, rx));
        }
        Err(e) => land(s, job, Err(format!("no thread: {e}"))),
    }
}

fn slot(n: &mut NewDevice, create: bool) -> &mut Pending {
    if create { &mut n.creating } else { &mut n.pending }
}

/// Every poll: applies the calls that have landed. Returns whether the window should redraw.
pub fn poll(s: &mut State) -> bool {
    let mut redraw = false;
    for create in [false, true] {
        let Some((_, rx)) = slot(&mut s.new_device, create) else { continue };
        let answer = match rx.try_recv() {
            Ok(a) => a,
            Err(mpsc::TryRecvError::Empty) => continue,
            Err(mpsc::TryRecvError::Disconnected) => Err("the call stopped".into()),
        };
        let Some((job, _)) = slot(&mut s.new_device, create).take() else { continue };
        land(s, job, answer);
        redraw = true;
    }
    redraw
}

fn land(s: &mut State, job: Job, answer: Result<Value, String>) {
    match job {
        Job::Catalog(platform) => {
            let names = taken(s);
            let Some(form) = s.new_device.form.as_mut().filter(|f| f.platform == platform) else { return };
            form.busy = None;
            match answer.and_then(|v| catalog(&v, platform)) {
                Ok((types, runtimes, unavailable)) => {
                    form.types = types;
                    form.runtimes = runtimes;
                    form.loaded = true;
                    // The chosen form factor if the host has it, else the first it has.
                    if form.tile(form.form_factor).is_err()
                        && let Some(f) = FormFactor::ALL.into_iter().find(|f| form.tile(*f).is_ok())
                    {
                        form.form_factor = f;
                    }
                    if form.types.is_empty() {
                        form.error = Some(format!("No {} device types are available on this host", platform.label()));
                    } else if form.runtimes.is_empty() {
                        form.error = Some(if platform == Platform::Android {
                            format!("No {} system images are installed", platform.label())
                        } else {
                            // The ones installed but unavailable, with why and what to do (#2379).
                            sim_core::runtime_why::none_usable(&unavailable, platform.label())
                        });
                    }
                    choose_defaults(form, &mut s.new_device.name, &names);
                }
                Err(e) => form.error = Some(e),
            }
        }
        // The window that sent it may be gone, or another opened since: the result is reported
        // either way, and only the window still waiting on it closes or shows the refusal.
        Job::Create(name) => {
            // A window opened over this create no longer has a reason to say it's running.
            if let Some(form) = s.new_device.form.as_mut().filter(|f| f.error.as_deref() == Some(STILL_CREATING)) {
                form.error = None;
            }
            let waiting = s.new_device.form.as_mut().filter(|f| f.busy == Some(CREATING));
            match (answer, waiting) {
                (Ok(_), waiting) => {
                    if waiting.is_some() {
                        s.new_device.form = None;
                    }
                    s.status = Some(format!("Created {name}: it's listed under Not running"));
                    s.rescan();
                }
                (Err(e), Some(form)) => {
                    form.busy = None;
                    form.error = Some(e);
                }
                (Err(e), None) => s.status = Some(format!("{name} wasn't created: {e}")),
            }
        }
    }
}

/// The names the list already has, which a suggested AVD name avoids.
fn taken(s: &State) -> Vec<String> {
    s.devices.iter().map(|d| d.udid.clone()).collect()
}

/// The runtimes a catalog answer lists as installed but unavailable.
type Unavailable = Vec<RuntimeInfo>;

/// The device types and available runtimes in a catalog answer, runtimes oldest first (the host's
/// ABI, then the API level, then the tag: the last is the one to prefer), and the unavailable ones
/// apart (their reasons say why none is offered).
fn catalog(v: &Value, platform: Platform) -> Result<(Vec<DeviceTypeInfo>, Vec<RuntimeInfo>, Unavailable), String> {
    let types: Vec<DeviceTypeInfo> = serde_json::from_value(v["types"].clone()).map_err(|e| format!("device types: {e}"))?;
    let all: Vec<RuntimeInfo> = serde_json::from_value(v["runtimes"].clone()).map_err(|e| format!("runtimes: {e}"))?;
    let (mut runtimes, unavailable): (Vec<RuntimeInfo>, Unavailable) = all.into_iter().partition(|r| r.available);
    runtimes.sort_by(|a, b| runtime_order(platform, &a.identifier, &b.identifier, host_abi()));
    Ok((types, runtimes, unavailable))
}

/// The form factor's first device type unless one of its own is chosen, the newest fitting
/// runtime unless the chosen one still fits, and the name the device type suggests until one is
/// typed.
fn choose_defaults(form: &mut Form, name: &mut TextEdit, taken: &[String]) {
    if form.chosen_type().is_none() {
        form.device_type = form.kind_types().first().copied();
    }
    let fitting: Vec<String> = form.fitting().iter().map(|r| r.identifier.clone()).collect();
    if !form.runtime.as_ref().is_some_and(|r| fitting.contains(r)) {
        form.runtime = fitting.last().cloned();
    }
    if !form.named {
        *name = TextEdit::new(default_name(form, taken));
        select_all(name);
    }
}

/// Selects every character, so typing replaces a suggested name (#660), as in a rename field.
fn select_all(name: &mut TextEdit) {
    name.set_selection(0, name.text.len());
}

/// An iOS device takes its type's name. An AVD's name is its id, so it's the profile's name in
/// lower case with the API level (`pixel_fold_36`), made unique among `taken`.
pub fn default_name(form: &Form, taken: &[String]) -> String {
    let Some(t) = form.chosen_type() else { return String::new() };
    if form.platform == Platform::Ios {
        return t.name.clone();
    }
    let base: String = t.name.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    let api = form.chosen_runtime().map(|r| r.version.clone());
    let base = match api.filter(|a| !a.is_empty()) {
        Some(api) => format!("{}_{api}", base.trim_matches('_')),
        None => base.trim_matches('_').to_owned(),
    };
    let mut name = base.clone();
    let mut n = 2;
    while taken.contains(&name) {
        name = format!("{base}_{n}");
        n += 1;
    }
    name
}

/// A press on a form factor's tile: chooses it, or says why it can't be (the matrix's reason).
pub fn choose_form_factor(s: &mut State, form_factor: FormFactor) {
    let names = taken(s);
    let Some(form) = &mut s.new_device.form else { return };
    if form.busy == Some(CREATING) {
        return;
    }
    if let Err(why) = form.tile(form_factor) {
        form.error = Some(why);
        return;
    }
    if form.form_factor != form_factor {
        form.form_factor = form_factor;
        form.device_type = None;
    }
    form.error = None;
    choose_defaults(form, &mut s.new_device.name, &names);
}

/// Picks entry `i` of the device type step's list.
pub fn pick_type(s: &mut State, i: usize) {
    let names = taken(s);
    let Some(form) = &mut s.new_device.form else { return };
    let Some(&index) = form.kind_types().get(i) else { return };
    form.device_type = Some(index);
    form.error = None;
    choose_defaults(form, &mut s.new_device.name, &names);
}

/// Picks entry `i` of the runtime step's list.
pub fn pick_runtime(s: &mut State, i: usize) {
    let names = taken(s);
    let Some(form) = &mut s.new_device.form else { return };
    let Some(id) = form.fitting().get(i).map(|r| r.identifier.clone()) else { return };
    form.runtime = Some(id);
    form.error = None;
    choose_defaults(form, &mut s.new_device.name, &names);
}

/// Next: on to the next step when this one's choice is made, else says what's missing. On the
/// last step it creates.
pub fn next(s: &mut State) {
    let Some(form) = &mut s.new_device.form else { return };
    if form.busy.is_some() {
        return;
    }
    if let Err(why) = form.ready() {
        form.error = Some(why);
        return;
    }
    match form.step.next() {
        Some(step) => {
            form.step = step;
            if form.error.as_deref() != Some(STILL_CREATING) {
                form.error = None;
            }
        }
        None => create(s),
    }
}

/// Back: the step before, keeping every choice.
pub fn back(s: &mut State) {
    let Some(form) = &mut s.new_device.form else { return };
    if form.busy == Some(CREATING) {
        return;
    }
    if let Some(step) = form.step.back() {
        form.step = step;
        if form.error.as_deref() != Some(STILL_CREATING) {
            form.error = None;
        }
    }
}

/// An arrow key on a step: moves the choice. Tiles move along their rows (←/→) and between rows
/// (↑/↓), skipping disabled ones; lists move by one.
fn step_by(s: &mut State, key: &Key) -> bool {
    let Some(form) = &s.new_device.form else { return false };
    let delta: isize = match (form.step, key) {
        (Step::Kind, Key::Left) | (Step::Type | Step::Runtime, Key::Up) => -1,
        (Step::Kind, Key::Right) | (Step::Type | Step::Runtime, Key::Down) => 1,
        (Step::Kind, Key::Up) => -(TILES_PER_ROW as isize),
        (Step::Kind, Key::Down) => TILES_PER_ROW as isize,
        _ => return false,
    };
    let moved = |at: usize, len: usize| -> Option<usize> {
        let to = at as isize + delta;
        (0..len as isize).contains(&to).then_some(to as usize)
    };
    enum Move {
        Tile(FormFactor),
        Type(usize),
        Runtime(usize),
        Nothing,
    }
    let to = match form.step {
        Step::Kind => {
            let all = FormFactor::ALL;
            let mut at = all.iter().position(|f| *f == form.form_factor).unwrap_or(0);
            let mut found = Move::Nothing;
            while let Some(to) = moved(at, all.len()) {
                at = to;
                if form.tile(all[to]).is_ok() {
                    found = Move::Tile(all[to]);
                    break;
                }
            }
            found
        }
        Step::Type => {
            let types = form.kind_types();
            let at = form.device_type.and_then(|d| types.iter().position(|i| *i == d)).unwrap_or(0);
            moved(at, types.len()).map_or(Move::Nothing, Move::Type)
        }
        Step::Runtime => {
            let fitting = form.fitting();
            let at = fitting.iter().position(|r| Some(&r.identifier) == form.runtime.as_ref()).unwrap_or(0);
            moved(at, fitting.len()).map_or(Move::Nothing, Move::Runtime)
        }
        Step::Options => Move::Nothing,
    };
    match to {
        Move::Tile(f) => choose_form_factor(s, f),
        Move::Type(i) => pick_type(s, i),
        Move::Runtime(i) => pick_runtime(s, i),
        Move::Nothing => {}
    }
    true
}

/// The window's keys while no text field has them: arrows move, Return is Next, Escape cancels.
/// The window's own `on_key` asks first too, so the keys work wherever focus is. On Windows
/// (#2021) Return presses Back or Cancel instead while Tab has put focus on it, as in a Win32
/// dialog, where the focused button is the default.
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    if s.new_device.form.is_none() || k.mods.cmd || k.mods.ctrl || k.mods.alt {
        return false;
    }
    let windows = crate::host_look::windows_controls();
    match &k.key {
        Key::Escape => cancel(s),
        Key::Enter if windows && tx.focus_within("new-device-cancel") => cancel(s),
        Key::Enter if windows && tx.focus_within("new-device-back") => back(s),
        Key::Enter => next(s),
        other => return step_by(s, other),
    }
    true
}

/// What `create` is asked, or why the form can't ask yet.
pub fn params(form: &Form, name: &str) -> Result<Value, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Give the device a name".into());
    }
    let kind = form.tile(form.form_factor)?;
    let t = form.chosen_type().ok_or("Choose a device type")?;
    if let Some(why) = form.no_fit() {
        return Err(why);
    }
    let runtime =
        form.runtime.as_deref().ok_or(if form.platform == Platform::Android { "Choose a system image" } else { "Choose a runtime" })?;
    Ok(match form.platform {
        Platform::Ios => json!({ "platform": "ios", "name": name, "device_type": t.identifier, "runtime": runtime }),
        Platform::Android => {
            if !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
                return Err("An AVD's name takes letters, digits, '.', '_' and '-' only".into());
            }
            let mut p = json!({ "platform": "android", "name": name, "system_image": runtime });
            // The form factor and the image (filtered to the profile by `Form::fitting`) decide
            // every other profile; `create`'s `device` takes a foldable's hardware only.
            let f = t.form_factor.unwrap_or(kind.form_factor);
            p["form_factor"] = json!(f.as_str());
            if f == FormFactor::Foldable {
                p["device"] = json!(t.identifier);
            }
            p
        }
    })
}

/// Create: asks the API to make the device, or says what's missing.
pub fn create(s: &mut State) {
    let name = s.new_device.name.text.trim().to_owned();
    let Some(form) = &mut s.new_device.form else { return };
    if form.busy.is_some() {
        return;
    }
    if s.new_device.creating.is_some() {
        form.error = Some(STILL_CREATING.into());
        return;
    }
    let p = match params(form, &name) {
        Ok(p) => p,
        Err(e) => {
            form.error = Some(e);
            return;
        }
    };
    form.error = None;
    form.busy = Some(CREATING);
    start(s, Job::Create(name), move |call| call(&mut Session::default(), "create", &p));
}

// ----- view -------------------------------------------------------------------------------------

/// A button of the window's footer: a Tab stop on Windows (#2021), where Tab visits every button.
fn button(key: &str, label: &str, primary: bool, enabled: bool, t: Theme) -> El {
    let b = row().focusable(crate::host_look::windows_controls());
    b.key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .disabled(!enabled)
        .h(28.0)
        .px(12.0)
        .center_y()
        .radius(radius::SM)
        .fill(if primary && enabled { tok::accent(0, true) } else { t.control_off })
        .child(text(label.to_owned()).font(type_::LABEL).color(if enabled { t.text } else { t.text_secondary }))
}

fn segment(key: &str, label: &str, on: bool, platform: Platform, enabled: bool, t: Theme) -> El {
    row()
        .key(key.to_owned())
        .role("radio")
        .label(label.to_owned())
        .checked(on)
        .disabled(!enabled)
        .h(28.0)
        .px(14.0)
        .center_y()
        .radius(radius::SM)
        .fill(if on { tok::accent(0, true) } else { t.control_off })
        .on_press(move |s: &mut State| set_platform(s, platform))
        .child(text(label.to_owned()).font(type_::LABEL).color(t.text))
}

/// A device's icon, as the website's devices page draws it: a drawing, or its screen's outline
/// with a hinge on a foldable.
pub fn device_icon(key: &str, kind: Kind, size: f32, color: Color, hinge: Color) -> El {
    let scale = size / BOX;
    let frame = col().key(format!("{key}-icon")).size(size, size).items_center().justify_center().a11y_hidden();
    match device_icons::for_kind(kind) {
        device_icons::Icon::Drawn(d) => {
            let shape = Drawing::new().view_box(BOX, BOX).stroke_svg(d, device_icons::STROKE, LineCap::Round, color);
            frame.child(canvas(shape).size(size, size))
        }
        device_icons::Icon::Screen { width, height, radius, hinge: folds } => {
            let (w, h) = (width * scale, height * scale);
            let mut screen = el().size(w, h).radius(radius * scale).border(device_icons::STROKE * scale, color);
            if folds {
                screen = screen.items_center().justify_center().child(el().w(1.0).h(h - device_icons::HINGE_INSET * scale).fill(hinge));
            }
            frame.child(screen)
        }
    }
}

/// The steps across the top: done, current and to come.
fn steps(form: &Form, t: Theme) -> El {
    let mut out = row().key("new-device-steps").role("list").label("Steps").w_full().gap(6.0).center_y();
    for (i, step) in Step::ALL.into_iter().enumerate() {
        let at = step.index().cmp(&form.step.index());
        let (dot, fg) = match at {
            std::cmp::Ordering::Less => (t.control_off, t.text),
            std::cmp::Ordering::Equal => (tok::accent(0, true), t.text),
            std::cmp::Ordering::Greater => (t.control_off, t.text_secondary),
        };
        if i > 0 {
            out = out.child(el().w(14.0).h(1.0).fill(t.separator));
        }
        out = out.child(
            row()
                .key(format!("new-device-step-{}", step.key()))
                .role("listitem")
                .label(format!("Step {} of 4: {}", i + 1, step.title(form.platform)))
                .checked(at == std::cmp::Ordering::Equal)
                .gap(6.0)
                .center_y()
                .child(
                    col()
                        .size(18.0, 18.0)
                        .radius(9.0)
                        .fill(dot)
                        .items_center()
                        .justify_center()
                        .child(text((i + 1).to_string()).font(type_::SECTION).color(fg)),
                )
                .child(text(step.title(form.platform)).font(type_::LABEL).color(fg)),
        );
    }
    out
}

/// One form factor's tile: its icon and name, chosen, or disabled with its reason.
fn tile(form: &Form, ff: FormFactor, enabled: bool, t: Theme) -> El {
    let kind = form.tile(ff);
    let on = form.form_factor == ff && kind.is_ok();
    let key = format!("new-device-ff-{}", ff.as_str());
    let ready = kind.is_ok() && enabled;
    let (fg, sub) = if ready { (t.text, t.text_secondary) } else { (t.text_secondary, t.text_secondary) };
    let below = match &kind {
        Ok(k) => k.sub_platform.label().to_owned(),
        Err(why) if why == NEEDS_DUO_RUNTIME => "Needs iOS 27.1+".to_owned(),
        Err(_) => "Unavailable".to_owned(),
    };
    let help = match &kind {
        Ok(k) => k.label(),
        Err(why) => why.clone(),
    };
    // A refused pair still shows its form factor's shape, from the other platform's kind.
    let shown = kind.clone().ok().or_else(|| Platform::ALL.into_iter().find_map(|p| Kind::new(p, ff).ok()));
    let mut tile = col()
        .key(key.clone())
        .role("radio")
        .label(format!("{} {}", form.platform.label(), ff.label()))
        .help(help)
        .checked(on)
        .disabled(!enabled)
        // A refused pair reads as unavailable but still takes a press, which says why.
        .aria_disabled(!ready)
        .aria_disabled_pressable(kind.is_err())
        .w(112.0)
        .h(104.0)
        .padding(6.0)
        .gap(2.0)
        .items_center()
        .justify_center()
        .radius(radius::MD)
        .fill(if on { tok::accent(0, true).alpha(0.22) } else { t.control_off })
        .border(1.0, if on { tok::accent(0, true) } else { Color::TRANSPARENT })
        .children(shown.map(|k| device_icon(&key, k, 48.0, fg, sub).opacity(if ready { 1.0 } else { 0.4 })))
        .child(text(ff.label()).font(type_::LABEL).color(fg))
        .child(text(below).font(type_::SECTION).color(sub));
    if ready {
        tile = tile.hover(t.hover).on_press(move |s: &mut State| choose_form_factor(s, ff));
    } else {
        // Pressed, it says why on the status line.
        tile = tile.on_press(move |s: &mut State| choose_form_factor(s, ff));
    }
    tile
}

fn kind_step(form: &Form, ios: bool, enabled: bool, t: Theme) -> El {
    let android = form.platform == Platform::Android;
    // Hidden, not disabled, where the host has no iOS: one platform is no choice (#2016).
    let platforms = ios.then(|| {
        row()
            .key("new-device-platform")
            .role("radiogroup")
            .label("Platform")
            .gap(4.0)
            .child(segment("new-device-ios", "iOS", !android, Platform::Ios, enabled, t))
            .child(segment("new-device-android", "Android", android, Platform::Android, enabled, t))
    });
    let mut tiles = col().key("new-device-tiles").role("radiogroup").label("Form factor").gap(8.0);
    for chunk in FormFactor::ALL.chunks(TILES_PER_ROW) {
        let mut line = row().gap(8.0);
        for ff in chunk {
            line = line.child(tile(form, *ff, enabled, t));
        }
        tiles = tiles.child(line);
    }
    let mut out = col().w_full().gap(12.0);
    if let Some(p) = platforms {
        out = out.child(p);
    }
    out.child(tiles)
}

/// A step's list of choices: one row each, the chosen one checked.
fn choices(prefix: &str, rows: Vec<(String, String, bool)>, pick: fn(&mut State, usize), t: Theme) -> El {
    let mut items = col().w_full().gap(2.0);
    for (i, (name, detail, chosen)) in rows.into_iter().enumerate() {
        let mark: Option<El> = chosen.then(|| rune::icon(&CHECK, 13.0).color(t.text));
        items = items.child(
            row()
                .key(format!("{prefix}-{i}"))
                .role("radio")
                .label(name.clone())
                .checked(chosen)
                .w_full()
                .h(36.0)
                .px(10.0)
                .gap(8.0)
                .center_y()
                .radius(radius::SM)
                .fill(if chosen { t.control_off } else { Color::TRANSPARENT })
                .hover(t.hover)
                .on_press(move |s: &mut State| pick(s, i))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(text(name).font(type_::BODY).color(t.text).truncate())
                        .child(text(detail).font(type_::SECTION).color(t.text_secondary).truncate()),
                )
                .children(mark),
        );
    }
    items.scroll(rune::ScrollSpec { stick_bottom: false }).max_h(250.0).shrink().min_h(0.0)
}

/// The chosen kind's icon and name, over the later steps.
fn chosen_kind(form: &Form, t: Theme) -> Option<El> {
    let kind = form.kind()?;
    Some(
        row()
            .key("new-device-chosen")
            .gap(10.0)
            .center_y()
            .child(device_icon("new-device-chosen", kind, 32.0, t.text, t.text_secondary))
            .child(text(kind.label()).font(type_::TITLE).color(t.text)),
    )
}

fn type_detail(t: &DeviceTypeInfo) -> String {
    if t.screen_width <= 0.0 || t.screen_height <= 0.0 {
        return t.identifier.rsplit('.').next().unwrap_or(&t.identifier).to_owned();
    }
    let density = match t.platform {
        Platform::Android => format!("{} dpi", (t.screen_scale * 160.0).round()),
        Platform::Ios => format!("@{}x", t.screen_scale.round()),
    };
    format!("{} × {} px, {density}", t.screen_width, t.screen_height)
}

fn type_step(form: &Form, t: Theme) -> El {
    let rows = form
        .kind_types()
        .into_iter()
        .filter_map(|i| form.types.get(i).map(|ty| (ty.name.clone(), type_detail(ty), form.device_type == Some(i))))
        .collect();
    col().w_full().gap(10.0).children(chosen_kind(form, t)).child(choices("new-device-type-item", rows, pick_type, t))
}

fn runtime_step(form: &Form, t: Theme) -> El {
    let rows =
        form.fitting().into_iter().map(|r| (r.name.clone(), r.identifier.clone(), Some(&r.identifier) == form.runtime.as_ref())).collect();
    col().w_full().gap(10.0).children(chosen_kind(form, t)).child(choices("new-device-runtime-item", rows, pick_runtime, t))
}

/// One line of what the device gets.
fn fact(name: &str, value: String, t: Theme) -> El {
    row()
        .key(format!("new-device-fact-{}", name.to_ascii_lowercase()))
        .w_full()
        .gap(10.0)
        .child(text(name.to_owned()).font(type_::LABEL).color(t.text_secondary).w(110.0))
        .child(text(value).font(type_::BODY).color(t.text).wrap().grow(1.0).min_w(0.0))
}

fn density(d: Density) -> String {
    match d {
        Density::Dpi(dpi) => format!("{dpi} dpi"),
        Density::Scale(s) => format!("@{s}x"),
    }
}

fn shape(s: Shape) -> &'static str {
    match s {
        Shape::Rectangle => "Rectangle",
        Shape::Rounded => "Rounded corners",
        Shape::Round => "Round",
    }
}

fn inputs(list: &[InputMethod], platform: Platform) -> String {
    list.iter().map(|i| i.label(platform)).collect::<Vec<_>>().join(", ")
}

/// The name field's keys: Return creates, Escape closes the window.
fn name_key(s: &mut State, k: &KeyEvent, _: &mut Tx) -> bool {
    match k.key {
        Key::Enter => create(s),
        Key::Escape => cancel(s),
        _ => return false,
    }
    true
}

fn options_step(s: &State, form: &Form, t: Theme) -> El {
    let android = form.platform == Platform::Android;
    let name = rune::text_input(&s.new_device.name, type_::BODY)
        .key(NAME_KEY)
        .label("Name")
        .single_line()
        .placeholder(if android { "AVD name" } else { "Device name" }, t.text_secondary)
        .color(t.text)
        .w_full()
        .px(8.0)
        .py(5.0)
        .radius(radius::SM)
        .fill(t.control_off)
        .on_edit(|s: &mut State| &mut s.new_device.name)
        .on_input_change(|s: &mut State, _: &mut Tx| {
            if let Some(form) = &mut s.new_device.form {
                form.named = true;
            }
        })
        // A suggested name is selected when the field gets focus, so typing replaces it. A click
        // puts its caret down after focus moves, so its selection change selects the name.
        .on_focus_change(|s: &mut State, focused: bool, tx: &mut Tx| {
            let suggested = focused && s.new_device.form.as_ref().is_some_and(|f| !f.named);
            s.new_device.select_on_click = suggested && !tx.focus_visible();
            if suggested {
                select_all(&mut s.new_device.name);
            }
        })
        .on_input_selection(|s: &mut State, _: &mut Tx| {
            if std::mem::take(&mut s.new_device.select_on_click) {
                select_all(&mut s.new_device.name);
            }
        })
        .on_input_key(name_key);
    let mut facts = col().key("new-device-facts").w_full().gap(4.0);
    if let Some(ty) = form.chosen_type() {
        facts = facts.child(fact(Step::Type.title(form.platform), ty.name.clone(), t));
    }
    if let Some(r) = form.chosen_runtime() {
        facts = facts.child(fact(Step::Runtime.title(form.platform), r.name.clone(), t));
    }
    if let Some(p) = form.profile() {
        facts = facts.child(fact("Screen", format!("{} × {} px, {}", p.width, p.height, density(p.density)), t)).child(fact(
            "Shape",
            shape(p.shape).to_owned(),
            t,
        ));
        if let Some(fold) = p.fold {
            let posture = format!("{:?}", fold.posture()).to_ascii_lowercase();
            facts =
                facts.child(fact("Fold", format!("{} × {} px outer screen, boots {posture}", fold.folded_width, fold.folded_height), t));
        }
        facts = facts.child(fact("Inputs", inputs(&p.inputs, form.platform), t));
    }
    col()
        .w_full()
        .gap(12.0)
        .children(chosen_kind(form, t))
        .child(col().w_full().gap(4.0).child(text("Name").font(type_::SECTION).color(t.text_secondary)).child(name))
        .child(facts)
}

/// The Health button's label: what the empty catalog is missing (#2385). Health installs Android
/// system images only; an iOS runtime comes from the command the status line names.
fn install_label(platform: Platform, no_types: bool) -> &'static str {
    match (platform, no_types) {
        (Platform::Android, true) => "Open Health to check the Android SDK",
        (Platform::Android, false) => "Open Health to install a system image",
        (_, true) => "Open Health to check Xcode",
        (_, false) => "Open Health to check the host",
    }
}

/// The window over the main window while it's open.
pub fn sheet(s: &State, t: Theme) -> Vec<El> {
    let Some(form) = &s.new_device.form else { return Vec::new() };
    let creating = form.busy == Some(CREATING);
    let ready = form.busy.is_none();
    let body = match form.step {
        Step::Kind => kind_step(form, s.new_device.ios, !creating, t),
        Step::Type => type_step(form, t),
        Step::Runtime => runtime_step(form, t),
        Step::Options => options_step(s, form, t),
    };
    let status = form.error.clone().map(|e| (e, tok::accent(2, true))).or(form.busy.map(|b| (b.to_owned(), t.text_secondary)));
    let status = status.map(|(line, color)| text(line).key("new-device-status").font(type_::LABEL).color(color).wrap());
    // Nothing to build a device from: the Health page names the cause (no Xcode, no SDK, no image
    // or runtime) and carries the fix, `tooling_install` behind its confirmation (#2385). The
    // sheet doesn't start a multi-gigabyte download itself.
    let install = (form.loaded && (form.types.is_empty() || form.runtimes.is_empty())).then(|| {
        button("new-device-open-health", install_label(form.platform, form.types.is_empty()), false, ready, t).on_press(|s: &mut State| {
            cancel(s);
            crate::empty_state::Fix::OpenHealth.perform(s);
        })
    });
    let last = form.step == Step::Options;
    let forward = if creating {
        CREATING
    } else if last {
        "Create"
    } else {
        "Next"
    };
    let can_go = ready && form.ready().is_ok();
    let cancel_button = button("new-device-cancel", "Cancel", false, true, t).on_press(cancel);
    let back_button = button("new-device-back", "Back", false, ready && form.step != Step::Kind, t).on_press(back);
    let forward_button = button(if last { "new-device-create" } else { "new-device-next" }, forward, true, can_go, t).on_press(next);
    let buttons = row().w_full().gap(8.0);
    // macOS: Cancel at the leading edge, Back and Next at the trailing one. Windows (#2021): a
    // wizard's Back, Next and Cancel together at the trailing edge, Cancel last.
    let buttons = if crate::host_look::windows_controls() {
        buttons.child(el().grow(1.0)).child(back_button).child(forward_button).child(cancel_button)
    } else {
        buttons.child(cancel_button).child(el().grow(1.0)).child(back_button).child(forward_button)
    };
    let card = col()
        .key("new-device-sheet")
        .role("dialog")
        .label("New device")
        .w(520.0)
        .padding(16.0)
        .gap(14.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(8.0, 24.0, Color::BLACK.alpha(0.5))
        .on_key(on_key)
        .child(text("New device").font(type_::TITLE).color(t.text))
        .child(steps(form, t))
        .child(body.key(format!("new-device-{}", form.step.key())))
        .children(status)
        .children(install)
        .child(buttons);
    // Like the admission sheet: dropped from the top over a dimmed window, with a top area of its
    // own that still moves the window (a modal blocks the columns' own beneath it).
    let scrim = col()
        .key("new-device-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(Color::BLACK.alpha(0.45))
        .items_center()
        .modal(false, cancel)
        .child(crate::panes::drag_band(
            row().key("new-device-drag-band").w_full().h(crate::panes::title_h()).min_h(crate::panes::title_h()),
        ))
        .child(el().h(8.0))
        .child(card);
    vec![scrim]
}

/// The chosen entry's check mark.
static CHECK: Icon = Icon {
    name: "simee-check",
    view: 24.0,
    body: r#"<path d="m5 12.5 4.5 4.5L19 7.5" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

// ----- scenes -----------------------------------------------------------------------------------

/// A stand-in API for the headless scenes and the tests: a few device types and runtimes per
/// platform, and a `create` that answers with the device it would make.
pub fn fake_call(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    let platform = p["platform"].as_str().unwrap_or("ios");
    let kind = |id: &str, name: &str, ff: &str, platform: &str, (w, h, scale): (f64, f64, f64)| {
        json!({"identifier": id, "name": name, "model": "", "product_family": "", "screen_width": w, "screen_height": h,
               "screen_scale": scale, "platform": platform, "form_factor": ff})
    };
    let none = (0.0, 0.0, 2.0);
    let runtime = |id: &str, name: &str, version: &str, platform: &str| json!({"identifier": id, "name": name, "version": version, "build": "", "available": true, "platform": platform});
    match (method, platform) {
        ("device_types", "ios") => Ok(json!([
            kind(
                "com.apple.CoreSimulator.SimDeviceType.Apple-Watch-Series-10-46mm",
                "Apple Watch Series 10 (46mm)",
                "watch",
                "ios",
                (416.0, 496.0, 2.0)
            ),
            kind("com.apple.CoreSimulator.SimDeviceType.iPhone-17", "iPhone 17", "phone", "ios", (1206.0, 2622.0, 3.0)),
            kind("com.apple.CoreSimulator.SimDeviceType.iPad-Pro-11-inch-M4", "iPad Pro 11-inch (M4)", "tablet", "ios", none),
            kind("com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro-Max", "iPhone 17 Pro Max", "phone", "ios", (1320.0, 2868.0, 3.0)),
            kind("com.apple.CoreSimulator.SimDeviceType.iPhone-Duo", "iPhone Duo", "foldable", "ios", (1398.0, 2034.0, 3.0)),
            kind("com.apple.CoreSimulator.SimDeviceType.Apple-TV-4K-3rd-generation-4K", "Apple TV 4K (3rd generation)", "tv", "ios", none),
            kind("com.apple.CoreSimulator.SimDeviceType.Apple-Vision-Pro", "Apple Vision Pro", "vision", "ios", none),
        ])),
        ("runtimes", "ios") => Ok(json!([
            runtime("com.apple.CoreSimulator.SimRuntime.iOS-26-5", "iOS 26.5", "26.5", "ios"),
            runtime("com.apple.CoreSimulator.SimRuntime.iOS-27-0", "iOS 27.0", "27.0", "ios"),
            runtime("com.apple.CoreSimulator.SimRuntime.iOS-27-2", "iOS 27.2", "27.2", "ios"),
            runtime("com.apple.CoreSimulator.SimRuntime.watchOS-26-0", "watchOS 26.0", "26.0", "ios"),
            runtime("com.apple.CoreSimulator.SimRuntime.tvOS-26-0", "tvOS 26.0", "26.0", "ios"),
        ])),
        ("device_types", "android") => Ok(json!([
            kind("phone", "Phone", "phone", "android", (720.0, 1280.0, 2.0)),
            kind("pixel_fold", "Pixel Fold", "foldable", "android", (2208.0, 1840.0, 2.625)),
            kind("wearos_large_round", "Wear OS Large Round", "watch", "android", (454.0, 454.0, 2.0)),
            kind("xr_headset_device", "XR Headset", "vision", "android", (2560.0, 2558.0, 1.5)),
            kind("ai_glasses_device", "AI Glasses", "vision", "android", (450.0, 450.0, 1.0)),
            kind("surface_duo", "Surface Duo", "foldable", "android", (2784.0, 1800.0, 2.5)),
            kind("tablet", "Tablet", "tablet", "android", (2560.0, 1600.0, 2.0)),
            kind("tv_1080p", "Television (1080p)", "tv", "android", (1920.0, 1080.0, 2.0)),
        ])),
        ("runtimes", "android") => Ok(json!([
            runtime("system-images;android-34;android-wear;arm64-v8a", "Android 34 (android-wear)", "34", "android"),
            runtime("system-images;android-36;google_apis;arm64-v8a", "Android 36 (google_apis)", "36", "android"),
            runtime("system-images;android-36;android-xr;arm64-v8a", "Android 36 (android-xr)", "36", "android"),
            runtime("system-images;android-37;ai-glasses;arm64-v8a", "Android 37 (ai-glasses)", "37", "android"),
        ])),
        ("create", _) => Ok(json!({"udid": p["name"], "name": p["name"], "platform": platform})),
        _ => Err(format!("{method} isn't in the stand-in")),
    }
}

/// The window open on `platform` with the stand-in API's catalog.
fn scene_on(s: &mut State, platform: Platform) {
    crate::demo(s);
    s.new_device = NewDevice::with_call(fake_call);
    open(s);
    set_platform(s, platform);
}

/// The headless `new-device` scene: step 1 on iOS, the iPhone chosen; the iPhone Duo enables the
/// Foldable tile, and the host has no CarPlay device type, so that tile says why.
pub fn scene(s: &mut State) {
    scene_on(s, Platform::Ios);
}

/// The headless `new-device-android` scene: step 1 on Android with the foldable chosen.
pub fn android_scene(s: &mut State) {
    scene_on(s, Platform::Android);
    choose_form_factor(s, FormFactor::Foldable);
}

/// The headless `new-device-type` scene: step 2, the iPhones.
pub fn type_scene(s: &mut State) {
    scene_on(s, Platform::Ios);
    next(s);
}

/// The headless `new-device-runtime` scene: step 3, the iOS runtimes an iPhone runs.
pub fn runtime_scene(s: &mut State) {
    type_scene(s);
    next(s);
}

/// The headless `new-device-options` scene: step 4 for an Android foldable, its name suggested
/// and what its profile gives it.
pub fn options_scene(s: &mut State) {
    android_scene(s);
    next(s);
    next(s);
    next(s);
}

/// The new-device sheet's headless scenes.
pub static SCENES: &[crate::Scene] = &[
    ("new-device", scene),
    ("new-device-android", android_scene),
    ("new-device-options", options_scene),
    ("new-device-runtime", runtime_scene),
    ("new-device-type", type_scene),
];

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};
    use std::cell::RefCell;

    thread_local! {
        /// What the recording stand-in was asked to create, on this test's thread.
        static CREATED: RefCell<Vec<Value>> = const { RefCell::new(Vec::new()) };
    }

    fn recording(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        if method == "create" {
            CREATED.with(|c| c.borrow_mut().push(p.clone()));
        }
        fake_call(s, method, p)
    }

    fn refusing(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        if method == "create" {
            return Err("an AVD named phone_36 already exists".into());
        }
        fake_call(s, method, p)
    }

    fn runtime(call: Call) -> Runtime<State> {
        let mut s = crate::init();
        crate::demo(&mut s);
        s.new_device = NewDevice::with_call(call);
        CREATED.with(|c| c.borrow_mut().clear());
        let mut rt = Runtime::new(s, crate::admission::view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.on_key = Some(crate::on_key);
        rt.frame(0.0);
        rt
    }

    fn press(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }

    fn key(rt: &mut Runtime<State>, k: Key) {
        rt.key(KeyEvent::from(k));
        rt.frame(1.0 / 60.0);
    }

    /// Next three times, to the Options step, and a frame to lay it out.
    fn to_options(rt: &mut Runtime<State>) {
        rt.update(|s, _| {
            next(s);
            next(s);
            next(s);
        });
        rt.frame(1.0 / 60.0);
    }

    fn created() -> Vec<Value> {
        CREATED.with(|c| c.borrow().clone())
    }

    fn form(rt: &Runtime<State>) -> &Form {
        rt.state.new_device.form.as_ref().expect("the window")
    }

    fn left(rt: &Runtime<State>, key: &str) -> f32 {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting).unwrap_or_else(|| panic!("{key}")).rect[0]
    }

    /// #2021: on Windows a wizard's Back, Next, Cancel at the trailing edge, and Return presses
    /// the button Tab moved to; macOS keeps Cancel at the leading edge.
    #[test]
    fn windows_orders_back_next_cancel_and_return_presses_the_focused_cancel() {
        {
            let _host = crate::shortcut_label::as_host(crate::host_terms::Host::Windows);
            let mut rt = runtime(recording);
            open_on(&mut rt, Platform::Ios);
            rt.frame(1.0 / 60.0);
            let (back, next, cancel) = (left(&rt, "new-device-back"), left(&rt, "new-device-next"), left(&rt, "new-device-cancel"));
            assert!(back < next && next < cancel, "Back {back}, Next {next}, Cancel {cancel}");
            rt.update(|_, tx| tx.focus("new-device-cancel", true));
            rt.frame(1.0 / 60.0);
            key(&mut rt, Key::Enter);
            assert!(rt.state.new_device.form.is_none(), "Return pressed the focused Cancel");
        }
        let _host = crate::shortcut_label::as_host(crate::host_terms::Host::Macos);
        let mut rt = runtime(recording);
        open_on(&mut rt, Platform::Ios);
        rt.frame(1.0 / 60.0);
        assert!(left(&rt, "new-device-cancel") < left(&rt, "new-device-back"));
        rt.update(|_, tx| tx.focus("new-device-cancel", true));
        key(&mut rt, Key::Enter);
        assert_eq!(form(&rt).step, Step::Type, "macOS: Return is Next wherever focus is");
    }

    /// Opens the window on `platform`.
    fn open_on(rt: &mut Runtime<State>, platform: Platform) {
        press(rt, "new-device-button");
        press(rt, if platform == Platform::Android { "new-device-android" } else { "new-device-ios" });
        assert_eq!(form(rt).platform, platform);
    }

    /// A catalog of the stand-in's, minus what `drop` matches in a type or runtime identifier.
    fn without(method: &str, p: &Value, drop: &str) -> Result<Value, String> {
        let mut v = fake_call(&mut Session::default(), method, p)?;
        v.as_array_mut().expect("a list").retain(|e| !e["identifier"].as_str().unwrap_or_default().contains(drop));
        Ok(v)
    }
    fn no_duo(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        without(method, p, "iPhone-Duo")
    }
    fn no_27_1(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        without(method, p, "iOS-27-2")
    }

    fn no_runtimes(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        if method == "runtimes" { Ok(json!([])) } else { fake_call(s, method, p) }
    }

    fn no_types(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        if method == "device_types" { Ok(json!([])) } else { fake_call(s, method, p) }
    }
    fn no_android_images(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        if method == "runtimes" && p["platform"] == "android" { Ok(json!([])) } else { fake_call(s, method, p) }
    }

    /// #2385: a catalog with no runtimes, images or device types says so and offers the Health
    /// page, which carries the install fix; the button closes the sheet.
    #[test]
    fn empty_catalogs_offer_health() {
        let mut rt = runtime(fake_call);
        open_on(&mut rt, Platform::Ios);
        assert!(rt.find("new-device-open-health").is_none(), "a catalog that has runtimes offers nothing");
        type Case = (Call, Platform, &'static str);
        let cases: [Case; 4] = [
            (no_runtimes, Platform::Ios, "Open Health to check the host"),
            (no_android_images, Platform::Android, "Open Health to install a system image"),
            (no_types, Platform::Ios, "Open Health to check Xcode"),
            (no_types, Platform::Android, "Open Health to check the Android SDK"),
        ];
        for (call, platform, label) in cases {
            let mut rt = runtime(call);
            open_on(&mut rt, platform);
            assert!(form(&rt).error.is_some(), "{label}: the sheet says why");
            rt.frame(1.0 / 60.0);
            let shown = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("new-device-open-health")).and_then(|e| e.label);
            assert_eq!(shown.as_deref(), Some(label));
            if label.ends_with("host") {
                assert!(
                    form(&rt).error.as_deref().is_some_and(|e| e.contains("simee tooling setup --runtime iOS")),
                    "the command is on the sheet"
                );
            }
            press(&mut rt, "new-device-open-health");
            assert!(rt.state.new_device.form.is_none(), "{label}: the sheet closed");
            assert_eq!(rt.state.layouts.page, Some(crate::sidebar::PaneId::Health), "{label}");
        }
    }

    /// #2016: as a Windows host would draw it, the window is Android's alone: no platform
    /// switch, no iOS segment, and nothing on screen names iOS or Apple.
    #[test]
    fn windows_host_shows_no_ios_control() {
        let mut rt = runtime(fake_call);
        rt.update(|s, _| s.new_device.ios = false);
        press(&mut rt, "new-device-button");
        assert_eq!(form(&rt).platform, Platform::Android, "no iOS-first default");
        for step in 0..4 {
            for e in rt.elements() {
                // The window's own elements; the device list behind it lists the demo's iPhones.
                let key = e.key.clone().unwrap_or_default();
                if !key.starts_with("new-device") {
                    continue;
                }
                assert!(!key.contains("ios") && key != "new-device-platform", "step {step}: {key}");
                for w in [e.text.as_deref(), e.label.as_deref()].into_iter().flatten() {
                    for banned in ["iOS", "iPhone", "iPad", "Xcode", "Apple", "watchOS", "tvOS"] {
                        assert!(!w.contains(banned), "step {step}: {w:?} says {banned}");
                    }
                }
            }
            if step < 3 {
                rt.update(|s, _| next(s));
                rt.frame(1.0 / 60.0);
            }
        }
        rt.update(|s, _| set_platform(s, Platform::Ios));
        assert_eq!(form(&rt).platform, Platform::Android, "iOS can't be switched to");
    }

    /// The owner's rule: the iPhone Duo enables iOS Foldable when its type exists and an iOS 27.1+
    /// runtime is installed; step 3 lists only the runtimes that have it.
    #[test]
    fn ios_foldable_follows_the_iphone_duo_and_its_runtimes() {
        let mut rt = runtime(recording);
        open_on(&mut rt, Platform::Ios);
        assert!(form(&rt).tile(FormFactor::Foldable).is_ok());
        press(&mut rt, "new-device-ff-foldable");
        assert_eq!(form(&rt).form_factor, FormFactor::Foldable);
        press(&mut rt, "new-device-next");
        press(&mut rt, "new-device-next");
        let ids: Vec<String> = form(&rt).fitting().iter().map(|r| r.identifier.clone()).collect();
        assert_eq!(ids, ["com.apple.CoreSimulator.SimRuntime.iOS-27-2"], "iOS 26.5 and 27.0 lack the Duo");

        let mut rt = runtime(no_duo);
        open_on(&mut rt, Platform::Ios);
        let why = form(&rt).tile(FormFactor::Foldable).expect_err("no Duo type");
        assert!(why.contains("No iOS · Foldable device types"), "{why}");

        let mut rt = runtime(no_27_1);
        open_on(&mut rt, Platform::Ios);
        let why = form(&rt).tile(FormFactor::Foldable).expect_err("no 27.1+ runtime");
        assert_eq!(why, "Needs an iOS 27.1+ runtime with the iPhone Duo.");
        press(&mut rt, "new-device-ff-foldable");
        assert_eq!(form(&rt).form_factor, FormFactor::Phone);
        assert_eq!(form(&rt).error.as_deref(), Some(why.as_str()));
    }

    /// The stand-in with Xcode 27.2's two iOS 27.2 runtimes: the general one, listing the types
    /// it runs (not the Duo), and the device-specific `iOS-27-2-iPhone19-4`, which runs only the
    /// Duo and sorts after the general one.
    fn two_27_2(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        let mut v = fake_call(s, method, p)?;
        if method == "runtimes" && p["platform"] == "ios" {
            const T: &str = "com.apple.CoreSimulator.SimDeviceType.";
            let list = v.as_array_mut().expect("a list");
            let general = list.iter_mut().find(|r| r["identifier"] == "com.apple.CoreSimulator.SimRuntime.iOS-27-2").expect("27.2");
            general["supported_device_types"] =
                json!([format!("{T}iPhone-17"), format!("{T}iPhone-17-Pro-Max"), format!("{T}iPad-Pro-11-inch-M4")]);
            list.push(
                json!({"identifier": "com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4", "name": "iOS 27.2", "version": "27.2",
                "build": "24B91016s", "available": true, "platform": "ios", "supported_device_types": [format!("{T}iPhone-Duo")]}),
            );
        }
        Ok(v)
    }

    /// #2893: with both iOS 27.2 runtimes installed, iPhone 17 defaults to the general one and
    /// isn't offered the Duo's; the iPhone Duo defaults to (and is offered only) its own.
    #[test]
    fn each_device_type_is_offered_the_runtimes_that_run_it() {
        let (general, specific) = ("com.apple.CoreSimulator.SimRuntime.iOS-27-2", "com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4");
        let mut rt = runtime(two_27_2);
        open_on(&mut rt, Platform::Ios);
        press(&mut rt, "new-device-next");
        assert_eq!(form(&rt).chosen_type().map(|t| t.name.as_str()), Some("iPhone 17"));
        press(&mut rt, "new-device-next");
        assert_eq!(form(&rt).runtime.as_deref(), Some(general), "iPhone 17 defaults to the general 27.2");
        let ids: Vec<String> = form(&rt).fitting().iter().map(|r| r.identifier.clone()).collect();
        assert!(!ids.iter().any(|id| id == specific), "the Duo's runtime isn't offered: {ids:?}");

        let mut rt = runtime(two_27_2);
        open_on(&mut rt, Platform::Ios);
        assert!(form(&rt).tile(FormFactor::Foldable).is_ok());
        press(&mut rt, "new-device-ff-foldable");
        press(&mut rt, "new-device-next");
        press(&mut rt, "new-device-next");
        let ids: Vec<String> = form(&rt).fitting().iter().map(|r| r.identifier.clone()).collect();
        assert_eq!(ids, [specific], "the general 27.2 doesn't run the Duo");
        assert_eq!(form(&rt).runtime.as_deref(), Some(specific));
    }

    fn no_ios_runtimes(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        if method == "runtimes" && p["platform"] == "ios" {
            return Ok(json!([]));
        }
        fake_call(s, method, p)
    }
    fn unavailable_ios_runtimes(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        if method == "runtimes" && p["platform"] == "ios" {
            return Ok(json!([{
                "identifier": "com.apple.CoreSimulator.SimRuntime.iOS-27-2", "name": "iOS 27.2", "version": "27.2", "build": "24C1",
                "available": false, "platform": "ios",
                "availability_error": "runtime profile not found using \"System\" match policy",
                "availability_fix": "/Applications/Xcode-27.2.0.app runs it: `simee tooling xcode /Applications/Xcode-27.2.0.app` makes simee use that Xcode"
            }]));
        }
        fake_call(s, method, p)
    }

    /// #2379: with no runtime to offer, the sheet says whether none is installed (and the command
    /// that downloads one) or which are installed but unavailable, Apple's reason and the fix.
    #[test]
    fn no_usable_runtime_says_why_and_what_to_run() {
        let mut rt = runtime(no_ios_runtimes);
        open_on(&mut rt, Platform::Ios);
        assert_eq!(form(&rt).error.as_deref(), Some("No iOS runtimes are installed: `simee tooling setup --runtime iOS` downloads one"));
        rt.frame(1.0 / 60.0);
        assert!(rt.find("new-device-status").is_some());

        let mut rt = runtime(unavailable_ios_runtimes);
        open_on(&mut rt, Platform::Ios);
        assert!(form(&rt).runtimes.is_empty(), "an unavailable runtime isn't offered");
        let why = form(&rt).error.clone().expect("the line");
        assert!(why.starts_with("1 runtime is installed but unavailable: iOS 27.2: runtime profile not found"), "{why}");
        assert!(why.contains("`simee tooling xcode /Applications/Xcode-27.2.0.app`"), "{why}");
        rt.frame(1.0 / 60.0);
        assert!(rt.find("new-device-status").is_some());
    }

    /// #835: step 1 has a tile per form factor with the shared icons; the host's catalog decides
    /// which are enabled, and a disabled one says why on its tooltip and when pressed.
    #[test]
    fn step_one_has_a_tile_per_form_factor() {
        let mut rt = runtime(recording);
        open_on(&mut rt, Platform::Ios);
        assert_eq!(form(&rt).step, Step::Kind);
        assert_eq!(form(&rt).form_factor, FormFactor::Phone, "the phone is the default");
        for ff in FormFactor::ALL {
            assert!(rt.find(&format!("new-device-ff-{}", ff.as_str())).is_some(), "{ff:?}'s tile");
            assert!(rt.find(&format!("new-device-ff-{}-icon", ff.as_str())).is_some(), "{ff:?}'s icon");
        }
        // The stand-in lists the iPhone Duo and an iOS 27.2 runtime; CarPlay is no device type.
        assert!(form(&rt).tile(FormFactor::Foldable).is_ok(), "the Duo enables Foldable");
        let carplay = form(&rt).tile(FormFactor::Auto).expect_err("no CarPlay type");
        assert!(carplay.contains("attach CarPlay"));
        press(&mut rt, "new-device-ff-auto");
        assert_eq!(form(&rt).form_factor, FormFactor::Phone, "a disabled tile isn't chosen");
        assert_eq!(form(&rt).error.as_deref(), Some(carplay.as_str()));
        press(&mut rt, "new-device-ff-watch");
        assert_eq!(form(&rt).form_factor, FormFactor::Watch);
        assert!(form(&rt).error.is_none());
        assert_eq!(rt.state.new_device.name.text, "Apple Watch Series 10 (46mm)");
    }

    fn refuses_ios_tv(platform: Platform, ff: FormFactor) -> Result<Kind, Unsupported> {
        if (platform, ff) == (Platform::Ios, FormFactor::Tv) {
            return Err(Unsupported { platform, form_factor: ff, reason: "tvOS is off on this test host" });
        }
        Kind::new(platform, ff)
    }

    /// #835: a pair the support matrix refuses is disabled with `Kind::new`'s reason, can't be
    /// chosen by a press or the arrows, and switching to a platform that refuses the chosen form
    /// factor falls back to the phone.
    #[test]
    fn an_unsupported_pair_is_refused_with_its_reason() {
        let mut rt = runtime(recording);
        rt.state.new_device.kind_of = refuses_ios_tv;
        open_on(&mut rt, Platform::Android);
        press(&mut rt, "new-device-ff-tv");
        assert_eq!(form(&rt).form_factor, FormFactor::Tv);
        press(&mut rt, "new-device-ios");
        assert_eq!(form(&rt).form_factor, FormFactor::Phone, "iOS refuses TV here");
        assert_eq!(form(&rt).tile(FormFactor::Tv), Err("TvOS is off on this test host.".into()));
        press(&mut rt, "new-device-ff-tv");
        assert_eq!(form(&rt).error.as_deref(), Some("TvOS is off on this test host."));
        assert_eq!(form(&rt).form_factor, FormFactor::Phone);
        // The arrows skip it: from Watch (index 3), → goes past TV to Vision.
        press(&mut rt, "new-device-ff-watch");
        key(&mut rt, Key::Right);
        assert_eq!(form(&rt).form_factor, FormFactor::Vision);
        // Kind::new itself refuses nothing today: every pair has a kind.
        assert!(sim_core::form_factor::matrix().iter().all(|(_, _, k)| k.is_ok()));
    }

    /// #602, #835: an iPhone, walked step by step: defaults at every step (the first phone, the
    /// newest iOS runtime, the type's name), Back keeps the choices, and Create asks `create` for
    /// exactly what was chosen, closes the window and rescans.
    #[test]
    fn creates_an_ios_device_step_by_step() {
        let mut rt = runtime(recording);
        open_on(&mut rt, Platform::Ios);
        press(&mut rt, "new-device-next");
        assert_eq!(form(&rt).step, Step::Type);
        assert!(rt.find("new-device-chosen-icon").is_some(), "the kind's icon heads the step");
        assert_eq!(form(&rt).chosen_type().map(|t| t.name.as_str()), Some("iPhone 17"));
        assert!(rt.find("new-device-type-item-1").is_some() && rt.find("new-device-type-item-2").is_none(), "the phones only");
        press(&mut rt, "new-device-type-item-1");
        assert_eq!(rt.state.new_device.name.text, "iPhone 17 Pro Max");
        press(&mut rt, "new-device-next");
        assert_eq!(form(&rt).step, Step::Runtime);
        assert_eq!(form(&rt).fitting().iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["iOS 26.5", "iOS 27.0", "iOS 27.2"]);
        assert_eq!(form(&rt).runtime.as_deref(), Some("com.apple.CoreSimulator.SimRuntime.iOS-27-2"), "the newest that fits");
        press(&mut rt, "new-device-runtime-item-0");
        press(&mut rt, "new-device-back");
        assert_eq!(form(&rt).step, Step::Type);
        assert_eq!(form(&rt).chosen_type().map(|t| t.name.as_str()), Some("iPhone 17 Pro Max"), "Back keeps the choice");
        press(&mut rt, "new-device-next");
        press(&mut rt, "new-device-next");
        assert_eq!(form(&rt).step, Step::Options);
        let screen = form(&rt).profile().expect("a profile");
        assert_eq!((screen.width, screen.height, screen.density), (1320, 2868, Density::Scale(3)), "the type's own screen");
        assert!(rt.find("new-device-fact-inputs").is_some());
        press(&mut rt, "new-device-create");
        assert_eq!(
            created(),
            [
                json!({"platform": "ios", "name": "iPhone 17 Pro Max", "device_type": "com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro-Max",
                    "runtime": "com.apple.CoreSimulator.SimRuntime.iOS-26-5"})
            ]
        );
        assert!(rt.state.new_device.form.is_none() && rt.find("new-device-sheet").is_none());
        assert_eq!(rt.state.status.as_deref(), Some("Created iPhone 17 Pro Max: it's listed under Not running"));
    }

    /// #602, #835: an Android foldable from the keyboard: the arrows choose the tile and the
    /// hardware, Return goes on, the wear image isn't offered, the AVD's name is safe and unique,
    /// the options show the fold, and `create` gets the form factor and the foldable's hardware.
    #[test]
    fn creates_an_android_foldable_from_the_keyboard() {
        let mut rt = runtime(recording);
        open_on(&mut rt, Platform::Android);
        rt.update(|s, _| {
            s.devices.push(crate::android_info(
                "surface_duo_36",
                FormFactor::Foldable,
                "android-36;google_apis",
                sim_core::device::DeviceState::Shutdown,
            ))
        });
        press(&mut rt, "new-device-ff-tablet");
        key(&mut rt, Key::Right);
        assert_eq!(form(&rt).form_factor, FormFactor::Foldable);
        key(&mut rt, Key::Enter);
        assert_eq!(form(&rt).step, Step::Type);
        assert_eq!(form(&rt).chosen_type().map(|t| t.identifier.as_str()), Some("pixel_fold"));
        key(&mut rt, Key::Down);
        assert_eq!(form(&rt).chosen_type().map(|t| t.identifier.as_str()), Some("surface_duo"));
        key(&mut rt, Key::Enter);
        assert_eq!(form(&rt).fitting().iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["Android 36 (google_apis)"]);
        key(&mut rt, Key::Enter);
        assert_eq!(form(&rt).step, Step::Options);
        assert_eq!(rt.state.new_device.name.text, "surface_duo_36_2", "unique in the list");
        let p = form(&rt).profile().expect("a profile");
        assert!(p.fold.is_some() && p.inputs.contains(&InputMethod::Hinge));
        assert!(rt.find("new-device-fact-fold").is_some());
        rt.update(|s, _| next(s));
        assert_eq!(
            created(),
            [json!({"platform": "android", "name": "surface_duo_36_2", "system_image": "system-images;android-36;google_apis;arm64-v8a",
                    "form_factor": "foldable", "device": "surface_duo"})]
        );
        assert!(rt.state.new_device.form.is_none());
    }

    /// Escape cancels from any step with nothing made; a refused create keeps the window with
    /// the API's reason; a bad AVD name is caught before any call.
    #[test]
    fn escape_cancels_and_a_refused_create_says_why() {
        let mut rt = runtime(refusing);
        open_on(&mut rt, Platform::Android);
        press(&mut rt, "new-device-next");
        key(&mut rt, Key::Escape);
        assert!(rt.state.new_device.form.is_none() && rt.find("new-device-scrim").is_none());
        open_on(&mut rt, Platform::Android);
        to_options(&mut rt);
        assert_eq!(rt.state.new_device.name.text, "phone_36");
        press(&mut rt, "new-device-create");
        assert_eq!(form(&rt).error.as_deref(), Some("an AVD named phone_36 already exists"));
        assert!(rt.find("new-device-status").is_some());
        rt.update(|s, _| s.new_device.name = TextEdit::new("my phone"));
        press(&mut rt, "new-device-create");
        assert!(form(&rt).error.as_deref().is_some_and(|e| e.contains("letters, digits")));
        press(&mut rt, "new-device-cancel");
        assert!(rt.state.new_device.form.is_none());
        assert!(rt.state.status.is_none());
    }

    /// #660: focusing the name field selects the prefilled name, so typing replaces it (as in a
    /// rename field). A name the user typed is theirs: a new type no longer renames it.
    #[test]
    fn typing_replaces_the_prefilled_name() {
        let mut rt = runtime(recording);
        open_on(&mut rt, Platform::Android);
        to_options(&mut rt);
        assert_eq!(rt.state.new_device.name.text, "phone_36");
        press(&mut rt, NAME_KEY);
        let edit = &rt.state.new_device.name;
        assert_eq!((edit.focused, edit.range()), (true, (0, 8)), "the prefilled name is selected");
        rt.key(KeyEvent::from(Key::Text("lane-smoke-sheet".into())));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.new_device.name.text, "lane-smoke-sheet", "typing replaced it");
        for _ in 0..3 {
            press(&mut rt, "new-device-back");
        }
        press(&mut rt, "new-device-ff-tablet");
        assert_eq!(form(&rt).chosen_type().map(|t| t.name.as_str()), Some("Tablet"));
        assert_eq!(rt.state.new_device.name.text, "lane-smoke-sheet", "a typed name stays");
        // A new window prefills again.
        press(&mut rt, "new-device-cancel");
        open_on(&mut rt, Platform::Android);
        to_options(&mut rt);
        press(&mut rt, NAME_KEY);
        assert_eq!(rt.state.new_device.name.range(), (0, 8));
    }

    /// In the live window the calls run on a thread: the window says Loading… until the lists land.
    #[test]
    fn the_lists_load_off_the_ui_thread() {
        let mut rt = runtime(fake_call);
        rt.state.new_device.connect(std::sync::Arc::new(|| {}));
        press(&mut rt, "new-device-button");
        wait(&mut rt);
        let form = form(&rt);
        assert!(form.busy.is_none() && !form.types.is_empty() && form.runtime.is_some());
    }

    /// The window's top area still moves the main window under the sheet, as the admission
    /// sheet's does (#2017): on macOS (a transparent titlebar, 40 pt) and on Windows (Rune's
    /// titlebar, 48 pt) simee draws the band, so a press drags and a double press zooms; Linux
    /// keeps the native frame's caption, and the band is a plain row.
    #[test]
    fn the_window_drags_under_the_sheet() {
        use crate::host_terms::Host;
        for h in [Host::Macos, Host::Windows, Host::Linux] {
            let _h = crate::shortcut_label::as_host(h);
            let mut rt = runtime(fake_call);
            crate::window_frame::report(&mut rt, h);
            press(&mut rt, "new-device-button");
            let band = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("new-device-drag-band")).expect("band");
            assert_eq!(band.rect, [0.0, 0.0, 1240.0, crate::window_frame::title_h_on(h)], "{h:?}: the band above the sheet");
            // The band's middle: the main window's toggles and toolbar lie under the scrim, so the
            // whole band is the sheet's to drag.
            crate::panes::assert_point_moves_window(&mut rt, "new-device-drag-band", (620.0, crate::window_frame::title_h_on(h) / 2.0));
        }
    }

    /// Whether the gated stand-ins may answer `create`.
    static GATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// `create` answers only once the test opens the gate, so the window closes while it runs.
    fn gated(inner: Call, s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        while method == "create" && !GATE.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        inner(s, method, p)
    }
    fn gated_ok(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        gated(fake_call, s, method, p)
    }
    fn gated_refusing(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        gated(refusing, s, method, p)
    }

    fn wait(rt: &mut Runtime<State>) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while rt.state.new_device.busy() {
            assert!(std::time::Instant::now() < deadline, "a call never landed");
            std::thread::sleep(std::time::Duration::from_millis(1));
            rt.frame(1.0 / 60.0);
        }
    }

    /// Opens a live window on Android and walks it to the Options step.
    fn live_to_options(rt: &mut Runtime<State>) {
        press(rt, "new-device-button");
        wait(rt);
        press(rt, "new-device-android");
        wait(rt);
        to_options(rt);
    }

    /// #627: an XR headset gets the headset image though the glasses image is newer, and the glasses
    /// profile gets only the glasses image; both ask `create` for a Vision device.
    #[test]
    fn the_xr_profile_picks_its_image() {
        let mut rt = runtime(recording);
        for (i, name, image, tag) in
            [(0, "XR Headset", "Android 36 (android-xr)", "android-xr"), (1, "AI Glasses", "Android 37 (ai-glasses)", "ai-glasses")]
        {
            open_on(&mut rt, Platform::Android);
            press(&mut rt, "new-device-ff-vision");
            press(&mut rt, "new-device-next");
            press(&mut rt, &format!("new-device-type-item-{i}"));
            assert_eq!(form(&rt).chosen_type().map(|t| t.name.as_str()), Some(name));
            assert_eq!(form(&rt).fitting().iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), [image], "{name}");
            rt.update(|s, _| {
                next(s);
                next(s);
            });
            rt.frame(1.0 / 60.0);
            press(&mut rt, "new-device-create");
            let made = created().pop().expect("a create");
            assert_eq!(made["form_factor"], "vision");
            assert!(made["system_image"].as_str().is_some_and(|i| i.contains(tag)), "{name}: {made}");
        }
    }

    /// #627: with no image for the type, the runtime step says so with a hint and Next is
    /// refused, not offering every image.
    #[test]
    fn a_type_no_image_fits_says_so() {
        let mut rt = runtime(recording);
        open_on(&mut rt, Platform::Android);
        rt.update(|s, _| {
            let form = s.new_device.form.as_mut().expect("the window");
            form.runtimes
                .retain(|r| !r.identifier.contains("google_apis") && !r.identifier.contains("xr") && !r.identifier.contains("glasses"));
            pick_type(s, 0);
            next(s);
            next(s);
        });
        let f = form(&rt);
        assert_eq!(f.step, Step::Runtime);
        assert!(f.fitting().is_empty() && f.runtime.is_none());
        rt.update(|s, _| next(s));
        rt.frame(1.0 / 60.0);
        let error = form(&rt).error.clone().expect("the line");
        assert!(error.starts_with("No installed image fits Phone.") && error.contains("emu -provision"), "{error}");
        assert_eq!(form(&rt).step, Step::Runtime, "Next is refused");
        rt.frame(1.0 / 60.0);
        assert!(rt.find("new-device-status").is_some());
        assert!(created().is_empty());
        // The wear profile still has its image.
        press(&mut rt, "new-device-back");
        press(&mut rt, "new-device-back");
        press(&mut rt, "new-device-ff-watch");
        assert_eq!(form(&rt).runtime.as_deref(), Some("system-images;android-34;android-wear;arm64-v8a"));
        assert!(form(&rt).error.is_none());
    }

    /// #627: canceling while Creating… and opening the window again keeps the create: its result
    /// is reported and rescanned, a refusal is reported, and the new window can't start another.
    #[test]
    fn a_reopened_window_keeps_its_create() {
        for (call, said) in [
            (gated_ok as Call, "Created phone_36: it's listed under Not running"),
            (gated_refusing as Call, "phone_36 wasn't created: an AVD named phone_36 already exists"),
        ] {
            GATE.store(false, std::sync::atomic::Ordering::SeqCst);
            let mut rt = runtime(call);
            rt.state.new_device.connect(std::sync::Arc::new(|| {}));
            live_to_options(&mut rt);
            press(&mut rt, "new-device-create");
            assert_eq!(rt.state.new_device.form.as_ref().and_then(|f| f.busy), Some("Creating…"));
            press(&mut rt, "new-device-cancel");
            press(&mut rt, "new-device-button");
            assert!(rt.state.new_device.form.is_some(), "reopened");
            GATE.store(true, std::sync::atomic::Ordering::SeqCst);
            wait(&mut rt);
            assert_eq!(rt.state.status.as_deref(), Some(said));
            let form = form(&rt);
            assert!(form.busy.is_none() && !form.types.is_empty());
        }
        // While the create runs, a reopened window's Create is refused.
        GATE.store(false, std::sync::atomic::Ordering::SeqCst);
        let mut rt = runtime(gated_ok);
        rt.state.new_device.connect(std::sync::Arc::new(|| {}));
        live_to_options(&mut rt);
        press(&mut rt, "new-device-create");
        press(&mut rt, "new-device-cancel");
        press(&mut rt, "new-device-button");
        rt.update(|s, _| create(s));
        assert!(form(&rt).error.as_deref().is_some_and(|e| e.contains("still being created")));
        GATE.store(true, std::sync::atomic::Ordering::SeqCst);
        wait(&mut rt);
        assert!(form(&rt).error.is_none(), "the line goes once the create has landed: {:?}", form(&rt).error);
    }

    /// #627: the newest image is the host's ABI's, whatever sorts last alphabetically.
    #[test]
    fn the_newest_image_is_the_hosts_abi_first() {
        let other = if host_abi() == "x86_64" { "arm64-v8a" } else { "x86_64" };
        let runtime = |abi: &str, api: &str| {
            let id = format!("system-images;android-{api};google_apis;{abi}");
            json!({"identifier": id, "name": id, "version": api, "build": "", "available": true, "platform": "android"})
        };
        let answer = json!({"types": [], "runtimes": [runtime(other, "37"), runtime(host_abi(), "9"), runtime(host_abi(), "36"), runtime(host_abi(), "35")]});
        let (_, runtimes, _) = catalog(&answer, Platform::Android).expect("a catalog");
        let ids: Vec<&str> = runtimes.iter().map(|r| r.version.as_str()).collect();
        assert_eq!(ids, ["37", "9", "35", "36"], "the other ABI first (the last resort), then by API");
    }

    /// Every step's scene builds and shows its step.
    #[test]
    fn every_step_has_a_scene() {
        for (scene, step) in [
            (scene as fn(&mut State), Step::Kind),
            (android_scene, Step::Kind),
            (type_scene, Step::Type),
            (runtime_scene, Step::Runtime),
            (options_scene, Step::Options),
        ] {
            let mut s = crate::init();
            scene(&mut s);
            let f = s.new_device.form.as_ref().expect("the window");
            assert_eq!(f.step, step);
            assert!(f.error.is_none(), "{:?}", f.error);
        }
    }
}
