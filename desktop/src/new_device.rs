//! The device list's New device button and its sheet (#602): creates an iOS device in the default
//! device set or an Android AVD from an installed system image, through the API's `create`, as
//! `simee create` does.
//!
//! The sheet asks for the platform, the device type (iOS) or hardware profile (Android), the
//! runtime or system image, and a name. Its lists come from the API's `device_types` and
//! `runtimes` for the platform; the runtimes offered are the ones that fit the device type
//! ([`sim_core::form_factor::runtime_fits_profile`]: on Android the hardware profile too, so the XR
//! headset never gets the glasses' image); when none fits, the sheet says so and offers nothing.
//! The newest is the host's ABI's first, then by API level. A create outlives its sheet: closed
//! and reopened, its result is still reported. Create only creates: the new device is listed under
//! Not running, and booting it (a click on its row) goes through admission as any boot does.
//!
//! Every API call runs on a thread of its own (a device type listing asks the simulator service,
//! a create writes an AVD), so the window never waits; tests run them inline with a stand-in
//! [`Call`].

use std::sync::mpsc;

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, El, Icon, Key, KeyEvent, TextEdit, Tx, col, el, row, text};
use serde_json::{Value, json};
use sim_api::Session;
use sim_core::device::{DeviceTypeInfo, RuntimeInfo};
use sim_core::form_factor::{FormFactor, host_abi, runtime_fits_profile, runtime_order};
use sim_core::platform::Platform;

use crate::admission::Call;
use crate::{State, icons};

/// What the sheet says while its create runs.
const CREATING: &str = "Creating…";

/// What a sheet opened over a running create says, until the create lands.
const STILL_CREATING: &str = "A device is still being created";

/// The name field's key.
pub const NAME_KEY: &str = "new-device-name";

/// Which list is open over the sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picker {
    Type,
    Runtime,
}

/// What the sheet shows and has chosen.
pub struct Form {
    pub platform: Platform,
    pub types: Vec<DeviceTypeInfo>,
    pub runtimes: Vec<RuntimeInfo>,
    /// The chosen device type, an index into `types`.
    pub device_type: Option<usize>,
    /// The chosen runtime or system image, by identifier.
    pub runtime: Option<String>,
    /// The name was typed, so a new device type no longer renames it.
    pub named: bool,
    pub picking: Option<Picker>,
    pub error: Option<String>,
    /// What the sheet waits for ("Loading…", "Creating…").
    pub busy: Option<&'static str>,
}

impl Form {
    fn new(platform: Platform) -> Form {
        Form {
            platform,
            types: Vec::new(),
            runtimes: Vec::new(),
            device_type: None,
            runtime: None,
            named: false,
            picking: None,
            error: None,
            busy: None,
        }
    }

    pub fn chosen_type(&self) -> Option<&DeviceTypeInfo> {
        self.device_type.and_then(|i| self.types.get(i))
    }

    /// The runtimes the chosen device type (and, on Android, hardware profile) can run: none if
    /// none fits. A type that names no form factor takes every runtime.
    pub fn fitting(&self) -> Vec<&RuntimeInfo> {
        let Some(t) = self.chosen_type() else { return Vec::new() };
        self.runtimes
            .iter()
            .filter(|r| t.form_factor.is_none_or(|f| runtime_fits_profile(self.platform, f, &t.identifier, &r.identifier)))
            .collect()
    }

    /// Why nothing can be created yet: the runtimes are installed, but none fits the chosen type.
    pub fn no_fit(&self) -> Option<String> {
        let t = self.chosen_type()?;
        if self.runtimes.is_empty() || !self.fitting().is_empty() {
            return None;
        }
        let hint = match self.platform {
            Platform::Android => "Install one with `emu -provision`, or choose another hardware profile",
            Platform::Ios => "Install the runtime in Xcode's Settings, Components, or choose another device type",
        };
        let what = if self.platform == Platform::Android { "image" } else { "runtime" };
        Some(format!("No installed {what} fits {}. {hint}", t.name))
    }
}

/// A call in flight.
enum Job {
    Catalog(Platform),
    Create(String),
}

type Pending = Option<(Job, mpsc::Receiver<Result<Value, String>>)>;

/// The sheet and its line to the API.
pub struct NewDevice {
    call: Call,
    waker: Option<rune::Waker>,
    /// The catalog being listed. Closing the sheet leaves it to land on nothing.
    pending: Pending,
    /// The create being made. Kept on its own, so a sheet closed and opened again while it runs
    /// neither loses its result nor starts a second create.
    creating: Pending,
    pub form: Option<Form>,
    pub name: TextEdit,
    /// A click just focused the name field on a suggested name: the caret the click puts down
    /// selects the whole name instead (#660).
    select_on_click: bool,
}

impl Default for NewDevice {
    fn default() -> Self {
        Self::with_call(sim_api::call_method)
    }
}

impl NewDevice {
    pub fn with_call(call: Call) -> Self {
        NewDevice { call, waker: None, pending: None, creating: None, form: None, name: TextEdit::new(""), select_on_click: false }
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

/// The platform a new sheet starts on: iOS where the host has the simulator service.
fn first_platform() -> Platform {
    if cfg!(target_os = "macos") { Platform::Ios } else { Platform::Android }
}

/// The New device button: opens the sheet and lists the first platform's device types.
pub fn open(s: &mut State) {
    if s.new_device.form.is_some() {
        return;
    }
    let mut form = Form::new(first_platform());
    if s.new_device.creating.is_some() {
        form.error = Some(STILL_CREATING.into());
    }
    s.new_device.form = Some(form);
    s.new_device.name = TextEdit::new("");
    load(s, first_platform());
}

/// Cancel, Escape or a press outside: closes the sheet. A create already sent still lands, and
/// says so on the status line.
pub fn cancel(s: &mut State) {
    s.new_device.form = None;
}

/// Shows `platform`'s device types and runtimes, once the API has listed them.
pub fn set_platform(s: &mut State, platform: Platform) {
    let Some(form) = &mut s.new_device.form else { return };
    if form.platform == platform || form.busy == Some(CREATING) {
        return;
    }
    *form = Form { named: form.named, ..Form::new(platform) };
    load(s, platform);
}

fn load(s: &mut State, platform: Platform) {
    if let Some(form) = &mut s.new_device.form {
        form.busy = Some("Loading…");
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
            let names: Vec<String> = s.devices.iter().map(|d| d.udid.clone()).collect();
            let Some(form) = s.new_device.form.as_mut().filter(|f| f.platform == platform) else { return };
            form.busy = None;
            match answer.and_then(|v| catalog(&v, platform)) {
                Ok((types, runtimes)) => {
                    form.types = types;
                    form.runtimes = runtimes;
                    let phone = form.types.iter().position(|t| t.form_factor == Some(FormFactor::Phone));
                    form.device_type = phone.or((!form.types.is_empty()).then_some(0));
                    if form.types.is_empty() {
                        form.error = Some(format!("No {} device types are available on this host", platform.label()));
                    } else if form.runtimes.is_empty() {
                        let what = if platform == Platform::Android { "system images are installed" } else { "runtimes are installed" };
                        form.error = Some(format!("No {} {what}", platform.label()));
                    }
                    choose_defaults(form, &mut s.new_device.name, &names);
                }
                Err(e) => form.error = Some(e),
            }
        }
        // The sheet that sent it may be gone, or another opened since: the result is reported
        // either way, and only the sheet still waiting on it closes or shows the refusal.
        Job::Create(name) => {
            // A sheet opened over this create no longer has a reason to say it's running.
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

/// The device types and available runtimes in a catalog answer, runtimes oldest first (the host's
/// ABI, then the API level, then the tag: the last is the one to prefer).
fn catalog(v: &Value, platform: Platform) -> Result<(Vec<DeviceTypeInfo>, Vec<RuntimeInfo>), String> {
    let types: Vec<DeviceTypeInfo> = serde_json::from_value(v["types"].clone()).map_err(|e| format!("device types: {e}"))?;
    let mut runtimes: Vec<RuntimeInfo> = serde_json::from_value(v["runtimes"].clone()).map_err(|e| format!("runtimes: {e}"))?;
    runtimes.retain(|r| r.available);
    runtimes.sort_by(|a, b| runtime_order(platform, &a.identifier, &b.identifier, host_abi()));
    Ok((types, runtimes))
}

/// The newest fitting runtime, kept if the one chosen still fits, and the name the device type
/// suggests until one is typed.
fn choose_defaults(form: &mut Form, name: &mut TextEdit, taken: &[String]) {
    let fitting: Vec<String> = form.fitting().iter().map(|r| r.identifier.clone()).collect();
    if !form.runtime.as_ref().is_some_and(|r| fitting.contains(r)) {
        form.runtime = fitting.last().cloned();
    }
    if let Some(why) = form.no_fit() {
        form.error = Some(why);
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
    let api = form.runtimes.iter().find(|r| Some(&r.identifier) == form.runtime.as_ref()).map(|r| r.version.clone());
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

/// Picks entry `i` of the open list.
pub fn pick(s: &mut State, picker: Picker, i: usize) {
    let names: Vec<String> = s.devices.iter().map(|d| d.udid.clone()).collect();
    let Some(form) = &mut s.new_device.form else { return };
    form.picking = None;
    match picker {
        Picker::Type if i < form.types.len() => form.device_type = Some(i),
        Picker::Runtime => form.runtime = form.fitting().get(i).map(|r| r.identifier.clone()),
        Picker::Type => return,
    }
    form.error = None;
    choose_defaults(form, &mut s.new_device.name, &names);
}

/// What `create` is asked, or why the form can't ask yet.
pub fn params(form: &Form, name: &str) -> Result<Value, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Give the device a name".into());
    }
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
            if let Some(f) = t.form_factor {
                // The form factor and the image (filtered to the profile by `Form::fitting`) decide
                // every other profile; `create`'s `device` takes a foldable's hardware only.
                p["form_factor"] = json!(f.as_str());
                if f == FormFactor::Foldable {
                    p["device"] = json!(t.identifier);
                }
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

fn button(key: &str, label: &str, primary: bool, enabled: bool, t: Theme) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .disabled(!enabled)
        .h(28.0)
        .px(12.0)
        .center_y()
        .radius(radius::SM)
        .fill(if primary { tok::accent(0, true) } else { t.control_off })
        .child(text(label.to_owned()).font(type_::LABEL).color(if enabled { t.text } else { t.text_secondary }))
}

fn field(label: &str, control: El, t: Theme) -> El {
    col().w_full().gap(4.0).child(text(label.to_owned()).font(type_::SECTION).color(t.text_secondary)).child(control)
}

/// A picker's face: what's chosen, and a chevron; a press opens its list.
fn picker(key: &str, what: &str, chosen: Option<String>, picker: Picker, enabled: bool, t: Theme) -> El {
    let shown = chosen.clone().unwrap_or_else(|| "—".into());
    row()
        .key(key.to_owned())
        .role("button")
        .label(format!("{what}: {shown}"))
        .disabled(!enabled)
        .w_full()
        .h(30.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .on_press(move |s: &mut State| {
            if let Some(form) = &mut s.new_device.form {
                form.picking = if form.picking == Some(picker) { None } else { Some(picker) };
            }
        })
        .child(text(shown).font(type_::BODY).color(t.text).grow(1.0).min_w(0.0).truncate())
        .child(rune::icon(&icons::CHEVRON_DOWN, 13.0).color(t.text_secondary))
}

fn segment(key: &str, label: &str, on: bool, platform: Platform, t: Theme) -> El {
    row()
        .key(key.to_owned())
        .role("radio")
        .label(label.to_owned())
        .checked(on)
        .h(28.0)
        .px(14.0)
        .center_y()
        .radius(radius::SM)
        .fill(if on { tok::accent(0, true) } else { t.control_off })
        .on_press(move |s: &mut State| set_platform(s, platform))
        .child(text(label.to_owned()).font(type_::LABEL).color(t.text))
}

/// The name field's keys: Return creates, Escape closes the sheet.
fn name_key(s: &mut State, k: &KeyEvent, _: &mut Tx) -> bool {
    match k.key {
        Key::Enter => create(s),
        Key::Escape => cancel(s),
        _ => return false,
    }
    true
}

/// The sheet over the window while it's open, and the list a picker opened over the sheet.
pub fn sheet(s: &State, t: Theme) -> Vec<El> {
    let Some(form) = &s.new_device.form else { return Vec::new() };
    let creating = form.busy == Some(CREATING);
    let ready = form.busy.is_none();
    let android = form.platform == Platform::Android;
    let platforms = row()
        .key("new-device-platform")
        .role("radiogroup")
        .label("Platform")
        .gap(4.0)
        .child(segment("new-device-ios", "iOS", !android, Platform::Ios, t))
        .child(segment("new-device-android", "Android", android, Platform::Android, t));
    let (type_label, runtime_label) = if android { ("Hardware profile", "System image") } else { ("Device type", "Runtime") };
    let runtime_name =
        form.runtime.as_ref().map(|id| form.runtimes.iter().find(|r| &r.identifier == id).map_or(id.clone(), |r| r.name.clone()));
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
    let status = form.error.clone().map(|e| (e, tok::accent(2, true))).or(form.busy.map(|b| (b.to_owned(), t.text_secondary)));
    let status = status.map(|(line, color)| text(line).key("new-device-status").font(type_::LABEL).color(color).wrap());
    let buttons = row()
        .w_full()
        .gap(8.0)
        .child(el().grow(1.0))
        .child(button("new-device-cancel", "Cancel", false, true, t).on_press(cancel))
        .child(button("new-device-create", if creating { "Creating…" } else { "Create" }, true, ready, t).on_press(create));
    let card = col()
        .key("new-device-sheet")
        .role("dialog")
        .label("New device")
        .w(420.0)
        .padding(16.0)
        .gap(12.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(8.0, 24.0, Color::BLACK.alpha(0.5))
        .child(text("New device").font(type_::TITLE).color(t.text))
        .child(platforms)
        .child(field(
            type_label,
            picker("new-device-type", type_label, form.chosen_type().map(|t| t.name.clone()), Picker::Type, ready, t),
            t,
        ))
        .child(field(runtime_label, picker("new-device-runtime", runtime_label, runtime_name, Picker::Runtime, ready, t), t))
        .child(field("Name", name, t))
        .children(status)
        .child(buttons);
    // Like the admission sheet: dropped from the top over a dimmed window, with a top area of its
    // own that still moves the window (a modal blocks the columns' own beneath it).
    let scrim = col()
        .key("new-device-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(Color::BLACK.alpha(0.45))
        .items_center()
        .modal(false, cancel)
        .child(crate::panes::drag_band(row().key("new-device-drag-band").w_full().h(crate::panes::TITLE_H).min_h(crate::panes::TITLE_H)))
        .child(el().h(8.0))
        .child(card);
    let mut out = vec![scrim];
    if let Some(which) = form.picking {
        out.push(list(form, which, t));
    }
    out
}

/// The open picker's list, under its face; a pick or a press outside closes it.
fn list(form: &Form, which: Picker, t: Theme) -> El {
    let (anchor, prefix) = match which {
        Picker::Type => ("new-device-type", "new-device-type-item"),
        Picker::Runtime => ("new-device-runtime", "new-device-runtime-item"),
    };
    let chosen = |i: usize| match which {
        Picker::Type => form.device_type == Some(i),
        Picker::Runtime => form.fitting().get(i).map(|r| &r.identifier) == form.runtime.as_ref(),
    };
    let names: Vec<String> = match which {
        Picker::Type => form.types.iter().map(|t| t.name.clone()).collect(),
        Picker::Runtime => form.fitting().iter().map(|r| r.name.clone()).collect(),
    };
    let mut items = col().w_full().gap(2.0);
    for (i, name) in names.into_iter().enumerate() {
        let mark: Option<El> = chosen(i).then(|| rune::icon(&CHECK, 13.0).color(t.text));
        items = items.child(
            row()
                .key(format!("{prefix}-{i}"))
                .role("menuitem")
                .label(name.clone())
                .w_full()
                .h(28.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(radius::SM)
                .hover(t.hover)
                .on_press(move |s: &mut State| pick(s, which, i))
                .child(text(name).font(type_::BODY).color(t.text).grow(1.0).min_w(0.0).truncate())
                .children(mark),
        );
    }
    col()
        .key("new-device-list")
        .role("menu")
        .anchored(anchor, rune::Side::Bottom, rune::Align::Start, 4.0)
        .modal(true, |s: &mut State| {
            if let Some(form) = &mut s.new_device.form {
                form.picking = None;
            }
        })
        .w(388.0)
        .max_h(280.0)
        .padding(4.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(6.0, 18.0, Color::BLACK.alpha(0.45))
        .child(items.scroll(rune::ScrollSpec { stick_bottom: false }).shrink().min_h(0.0))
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
    let kind = |id: &str, name: &str, ff: &str, platform: &str| {
        json!({"identifier": id, "name": name, "model": "", "product_family": "", "screen_width": 0.0, "screen_height": 0.0,
               "screen_scale": 2.0, "platform": platform, "form_factor": ff})
    };
    let runtime = |id: &str, name: &str, version: &str, platform: &str| json!({"identifier": id, "name": name, "version": version, "build": "", "available": true, "platform": platform});
    match (method, platform) {
        ("device_types", "ios") => Ok(json!([
            kind("com.apple.CoreSimulator.SimDeviceType.Apple-Watch-Series-10-46mm", "Apple Watch Series 10 (46mm)", "watch", "ios"),
            kind("com.apple.CoreSimulator.SimDeviceType.iPhone-17", "iPhone 17", "phone", "ios"),
            kind("com.apple.CoreSimulator.SimDeviceType.iPad-Pro-11-inch-M4", "iPad Pro 11-inch (M4)", "tablet", "ios"),
        ])),
        ("runtimes", "ios") => Ok(json!([
            runtime("com.apple.CoreSimulator.SimRuntime.iOS-26-5", "iOS 26.5", "26.5", "ios"),
            runtime("com.apple.CoreSimulator.SimRuntime.iOS-27-0", "iOS 27.0", "27.0", "ios"),
            runtime("com.apple.CoreSimulator.SimRuntime.watchOS-26-0", "watchOS 26.0", "26.0", "ios"),
        ])),
        ("device_types", "android") => Ok(json!([
            kind("phone", "Phone", "phone", "android"),
            kind("pixel_fold", "Pixel Fold", "foldable", "android"),
            kind("wearos_large_round", "Wear OS Large Round", "watch", "android"),
            kind("xr_headset_device", "XR Headset", "vision", "android"),
            kind("ai_glasses_device", "AI Glasses", "vision", "android"),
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

/// The headless `new-device` scene: the sheet open on iOS, its lists from the stand-in API.
pub fn scene(s: &mut State) {
    crate::demo(s);
    s.new_device = NewDevice::with_call(fake_call);
    open(s);
}

/// The headless `new-device-android` scene: the sheet on Android with a foldable chosen.
pub fn android_scene(s: &mut State) {
    scene(s);
    set_platform(s, Platform::Android);
    pick(s, Picker::Type, 1);
}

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
        rt.frame(0.0);
        rt
    }

    fn press(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }

    fn created() -> Vec<Value> {
        CREATED.with(|c| c.borrow().clone())
    }

    /// #602: New device opens the sheet on iOS with its lists from the API, a phone and the newest
    /// iOS runtime chosen and the type's name; Create asks `create` for exactly that, closes the
    /// sheet, says where the device is and rescans.
    #[test]
    fn creates_an_ios_device() {
        let mut rt = runtime(recording);
        press(&mut rt, "new-device-button");
        let form = rt.state.new_device.form.as_ref().expect("the sheet");
        assert_eq!(form.platform, first_platform());
        if form.platform == Platform::Android {
            return; // A host without the simulator service starts on Android: the next test.
        }
        assert_eq!(form.chosen_type().map(|t| t.name.as_str()), Some("iPhone 17"));
        assert_eq!(form.runtime.as_deref(), Some("com.apple.CoreSimulator.SimRuntime.iOS-27-0"), "the newest that fits");
        assert_eq!(rt.state.new_device.name.text, "iPhone 17");
        // The watch's runtimes are watchOS's only.
        press(&mut rt, "new-device-type");
        assert!(rt.find("new-device-list").is_some());
        press(&mut rt, "new-device-type-item-0");
        let form = rt.state.new_device.form.as_ref().expect("the sheet");
        assert_eq!(form.fitting().iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["watchOS 26.0"]);
        assert_eq!(rt.state.new_device.name.text, "Apple Watch Series 10 (46mm)");
        press(&mut rt, "new-device-type");
        press(&mut rt, "new-device-type-item-1");
        press(&mut rt, "new-device-runtime");
        press(&mut rt, "new-device-runtime-item-0");
        press(&mut rt, "new-device-create");
        assert_eq!(
            created(),
            [json!({"platform": "ios", "name": "iPhone 17", "device_type": "com.apple.CoreSimulator.SimDeviceType.iPhone-17",
                    "runtime": "com.apple.CoreSimulator.SimRuntime.iOS-26-5"})]
        );
        assert!(rt.state.new_device.form.is_none() && rt.find("new-device-sheet").is_none());
        assert_eq!(rt.state.status.as_deref(), Some("Created iPhone 17: it's listed under Not running"));
    }

    /// #602: on Android, a foldable profile and an installed image: the wear image isn't
    /// offered, the AVD's name is safe and unique, and `create` gets the form factor and the
    /// foldable's hardware.
    #[test]
    fn creates_an_android_foldable() {
        let mut rt = runtime(recording);
        press(&mut rt, "new-device-button");
        press(&mut rt, "new-device-android");
        press(&mut rt, "new-device-type");
        press(&mut rt, "new-device-type-item-1");
        let form = rt.state.new_device.form.as_ref().expect("the sheet");
        assert_eq!(form.fitting().iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["Android 36 (google_apis)"]);
        assert_eq!(rt.state.new_device.name.text, "pixel_fold_36");
        // A name the list already has gets a suffix.
        rt.update(|s, _| {
            s.devices.push(crate::android_info(
                "pixel_fold_36",
                FormFactor::Foldable,
                "android-36;google_apis",
                sim_core::device::DeviceState::Shutdown,
            ))
        });
        rt.update(|s, _| pick(s, Picker::Type, 1));
        assert_eq!(rt.state.new_device.name.text, "pixel_fold_36_2");
        press(&mut rt, "new-device-create");
        assert_eq!(
            created(),
            [json!({"platform": "android", "name": "pixel_fold_36_2", "system_image": "system-images;android-36;google_apis;arm64-v8a",
                    "form_factor": "foldable", "device": "pixel_fold"})]
        );
        assert!(rt.state.new_device.form.is_none());
    }

    /// A refused create keeps the sheet with the API's reason; a bad name is caught before any
    /// call; Cancel closes it with nothing made.
    #[test]
    fn a_refused_create_says_why_and_cancel_makes_nothing() {
        let mut rt = runtime(refusing);
        press(&mut rt, "new-device-button");
        press(&mut rt, "new-device-android");
        press(&mut rt, "new-device-create");
        let form = rt.state.new_device.form.as_ref().expect("still open");
        assert_eq!(form.error.as_deref(), Some("an AVD named phone_36 already exists"));
        assert!(rt.find("new-device-status").is_some());
        rt.update(|s, _| s.new_device.name = TextEdit::new("my phone"));
        press(&mut rt, "new-device-create");
        assert!(rt.state.new_device.form.as_ref().and_then(|f| f.error.as_deref()).is_some_and(|e| e.contains("letters, digits")));
        press(&mut rt, "new-device-cancel");
        assert!(rt.state.new_device.form.is_none() && rt.find("new-device-scrim").is_none());
        assert!(rt.state.status.is_none());
    }

    /// #660: focusing the name field selects the prefilled name, so typing replaces it (as in a
    /// rename field). A name the user typed is theirs: focusing it again selects nothing.
    #[test]
    fn typing_replaces_the_prefilled_name() {
        let mut rt = runtime(recording);
        press(&mut rt, "new-device-button");
        press(&mut rt, "new-device-android");
        assert_eq!(rt.state.new_device.name.text, "phone_36");
        press(&mut rt, NAME_KEY);
        let edit = &rt.state.new_device.name;
        assert_eq!((edit.focused, edit.range()), (true, (0, 8)), "the prefilled name is selected");
        rt.key(KeyEvent::from(Key::Text("lane-smoke-sheet".into())));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.new_device.name.text, "lane-smoke-sheet", "typing replaced it");
        // Away and back: the typed name keeps the caret where it was put, nothing selected.
        press(&mut rt, "new-device-platform");
        press(&mut rt, NAME_KEY);
        let edit = &rt.state.new_device.name;
        assert_eq!(edit.text, "lane-smoke-sheet");
        assert_eq!(edit.range().0, edit.range().1, "a typed name isn't selected on focus");
        // A new sheet prefills and selects again.
        press(&mut rt, "new-device-cancel");
        press(&mut rt, "new-device-button");
        press(&mut rt, "new-device-android");
        press(&mut rt, NAME_KEY);
        assert_eq!(rt.state.new_device.name.range(), (0, 8));
    }

    /// In the live window the calls run on a thread: the sheet says Loading… until the lists land.
    #[test]
    fn the_lists_load_off_the_ui_thread() {
        let mut rt = runtime(fake_call);
        rt.state.new_device.connect(std::sync::Arc::new(|| {}));
        press(&mut rt, "new-device-button");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while rt.state.new_device.busy() {
            assert!(std::time::Instant::now() < deadline, "the lists never landed");
            std::thread::sleep(std::time::Duration::from_millis(1));
            rt.frame(1.0 / 60.0);
        }
        let form = rt.state.new_device.form.as_ref().expect("the sheet");
        assert!(form.busy.is_none() && !form.types.is_empty() && form.runtime.is_some());
    }

    /// The sheet's top area still moves the window, as the admission sheet's does.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_window_drags_under_the_sheet() {
        let mut rt = runtime(fake_call);
        press(&mut rt, "new-device-button");
        let (x, y) = (620.0, crate::panes::TITLE_H / 2.0);
        rt.pointer_down(x, y);
        assert_eq!(rt.take_titlebar_action(), Some(rune::TitlebarAction::Drag));
        rt.pointer_up(x, y);
    }

    /// Whether the gated stand-ins may answer `create`.
    static GATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// `create` answers only once the test opens the gate, so the sheet closes while it runs.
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

    /// #627: an XR headset gets the headset image though the glasses image is newer, and the glasses
    /// profile gets only the glasses image; both ask `create` for a Vision device.
    #[test]
    fn the_xr_profile_picks_its_image() {
        let mut rt = runtime(recording);
        press(&mut rt, "new-device-button");
        press(&mut rt, "new-device-android");
        for (i, name, image, tag) in
            [(3, "XR Headset", "Android 36 (android-xr)", "android-xr"), (4, "AI Glasses", "Android 37 (ai-glasses)", "ai-glasses")]
        {
            press(&mut rt, "new-device-type");
            press(&mut rt, &format!("new-device-type-item-{i}"));
            let form = rt.state.new_device.form.as_ref().expect("the sheet");
            assert_eq!(form.chosen_type().map(|t| t.name.as_str()), Some(name));
            assert_eq!(form.fitting().iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), [image], "{name}");
            press(&mut rt, "new-device-create");
            let made = created().pop().expect("a create");
            assert_eq!(made["form_factor"], "vision");
            assert!(made["system_image"].as_str().is_some_and(|i| i.contains(tag)), "{name}: {made}");
            rt.update(|s, _| open(s));
            press(&mut rt, "new-device-button");
            press(&mut rt, "new-device-android");
        }
    }

    /// #627: with no image for the type, the sheet says so with a hint and creates nothing, not
    /// offering every image.
    #[test]
    fn a_type_no_image_fits_says_so() {
        let mut rt = runtime(recording);
        press(&mut rt, "new-device-button");
        press(&mut rt, "new-device-android");
        rt.update(|s, _| {
            let form = s.new_device.form.as_mut().expect("the sheet");
            form.runtimes
                .retain(|r| !r.identifier.contains("google_apis") && !r.identifier.contains("xr") && !r.identifier.contains("glasses"));
            pick(s, Picker::Type, 0);
        });
        let form = rt.state.new_device.form.as_ref().expect("the sheet");
        assert!(form.fitting().is_empty() && form.runtime.is_none());
        let error = form.error.clone().expect("the line");
        assert!(error.starts_with("No installed image fits Phone.") && error.contains("emu -provision"), "{error}");
        rt.frame(1.0 / 60.0);
        assert!(rt.find("new-device-status").is_some());
        press(&mut rt, "new-device-create");
        assert!(created().is_empty());
        // The wear profile still has its image.
        rt.update(|s, _| pick(s, Picker::Type, 2));
        let form = rt.state.new_device.form.as_ref().expect("the sheet");
        assert_eq!(form.runtime.as_deref(), Some("system-images;android-34;android-wear;arm64-v8a"));
        assert!(form.error.is_none());
    }

    /// #627: cancelling while Creating… and opening the sheet again keeps the create: its result
    /// is reported and rescanned, a refusal is reported, and the new sheet can't start another.
    #[test]
    fn a_reopened_sheet_keeps_its_create() {
        for (call, said) in [
            (gated_ok as Call, "Created phone_36: it's listed under Not running"),
            (gated_refusing as Call, "phone_36 wasn't created: an AVD named phone_36 already exists"),
        ] {
            GATE.store(false, std::sync::atomic::Ordering::SeqCst);
            let mut rt = runtime(call);
            rt.state.new_device.connect(std::sync::Arc::new(|| {}));
            press(&mut rt, "new-device-button");
            wait(&mut rt);
            press(&mut rt, "new-device-android");
            wait(&mut rt);
            press(&mut rt, "new-device-create");
            assert_eq!(rt.state.new_device.form.as_ref().and_then(|f| f.busy), Some("Creating…"));
            press(&mut rt, "new-device-cancel");
            press(&mut rt, "new-device-button");
            assert!(rt.state.new_device.form.is_some(), "reopened");
            GATE.store(true, std::sync::atomic::Ordering::SeqCst);
            wait(&mut rt);
            assert_eq!(rt.state.status.as_deref(), Some(said));
            let form = rt.state.new_device.form.as_ref().expect("the reopened sheet stays");
            assert!(form.busy.is_none() && !form.types.is_empty());
        }
        // While the create runs, a reopened sheet's Create is refused.
        GATE.store(false, std::sync::atomic::Ordering::SeqCst);
        let mut rt = runtime(gated_ok);
        rt.state.new_device.connect(std::sync::Arc::new(|| {}));
        press(&mut rt, "new-device-button");
        wait(&mut rt);
        press(&mut rt, "new-device-android");
        wait(&mut rt);
        press(&mut rt, "new-device-create");
        press(&mut rt, "new-device-cancel");
        press(&mut rt, "new-device-button");
        rt.update(|s, _| create(s));
        assert!(rt.state.new_device.form.as_ref().and_then(|f| f.error.as_deref()).is_some_and(|e| e.contains("still being created")));
        GATE.store(true, std::sync::atomic::Ordering::SeqCst);
        wait(&mut rt);
        let form = rt.state.new_device.form.as_ref().expect("the reopened sheet stays");
        assert!(form.error.is_none(), "the line goes once the create has landed: {:?}", form.error);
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
        let (_, runtimes) = catalog(&answer, Platform::Android).expect("a catalog");
        let ids: Vec<&str> = runtimes.iter().map(|r| r.version.as_str()).collect();
        assert_eq!(ids, ["37", "9", "35", "36"].map(|v| v), "the other ABI first (the last resort), then by API");
    }
}
