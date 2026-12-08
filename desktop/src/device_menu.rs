//! The device's actions menu (#608, #278), as Claude desktop's session title has: the chevron
//! beside the device's name in the stage's top bar opens it, and so does a right-click on the
//! device's row in the list. Both draw [`entries`], one definition, so the two never drift apart.
//!
//! - **Open In ›**: the main window or a window of its own ([`crate::popout`]; ⌘⇧O still toggles).
//! - **Rename** (R): the title (or the row's name) turns into a field in place, every character
//!   selected. Return commits through the API's `rename`, which checks the name (trimmed, unique,
//!   no id or reserved word); a refusal keeps the field, with the API's reason under it. Escape
//!   cancels; clicking away commits a changed name, as Finder does. A double-click on the title
//!   renames too.
//! - **Duplicate** (U): the API's `clone`, shut-down devices only.
//! - **Boot** (B), **Shut Down** (S), **Restart** (T): whichever apply to the device's state.
//! - **Erase Content and Settings…** (E) and **Delete…** (D, in red): behind a confirmation that
//!   names the device, shut-down devices only.
//! - **Show in Finder** (F; File Explorer on Windows, Files on Linux: [`crate::host_terms`]) and **Copy UDID** or the serial (C).
//!
//! While the menu is open its letters pick its items. Every API call names its device and
//! platform explicitly; long ones run as the device's job ([`crate::jobs`]), so its row and the
//! stage show the work and a second one can't race it. The ones that answer at once (rename, a
//! device's folder or serial) run on a thread of their own in the live window, inline in tests.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;

use rune::tok::{self, Theme, radius, type_};
use rune::{Align, Color, El, Icon, Key, KeyEvent, PointerPress, Side, TextEdit, Tx, col, el, row, text};
use serde_json::{Value, json};
use sim_api::Session;
use sim_core::device::{DeviceInfo, DeviceState};
use sim_core::platform::Platform;

use crate::{Action, State, icons};

/// The rename field's key, wherever it shows.
pub const RENAME_KEY: &str = "rename-field";

/// The chevron's key, beside the stage's title.
pub const CHEVRON_KEY: &str = "title-menu-button";

/// What a menu item does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    MainWindow,
    OwnWindow,
    /// A new pane beside the focused one ([`crate::split_view::open_in_split`], #1458).
    SplitRight,
    SplitBelow,
    Rename,
    Duplicate,
    Boot,
    ShutDown,
    Restart,
    Erase,
    Reveal,
    Copy,
    Delete,
}

impl Pick {
    /// The item's key part: `device-menu-rename`.
    pub fn id(self) -> &'static str {
        match self {
            Pick::MainWindow => "main-window",
            Pick::OwnWindow => "own-window",
            Pick::SplitRight => "split-right",
            Pick::SplitBelow => "split-below",
            Pick::Rename => "rename",
            Pick::Duplicate => "duplicate",
            Pick::Boot => "boot",
            Pick::ShutDown => "shutdown",
            Pick::Restart => "restart",
            Pick::Erase => "erase",
            Pick::Reveal => "reveal",
            Pick::Copy => "copy",
            Pick::Delete => "delete",
        }
    }

    fn icon(self) -> &'static Icon {
        match self {
            Pick::MainWindow => &icons::SIDEBAR_LEFT,
            Pick::OwnWindow => &icons::REVEAL,
            Pick::SplitRight => &icons::SPLIT_RIGHT,
            Pick::SplitBelow => &icons::SPLIT_DOWN,
            Pick::Rename => &icons::PEN,
            Pick::Duplicate => &icons::LAYERS,
            Pick::Boot => &icons::PLAY,
            Pick::ShutDown => &icons::POWER,
            Pick::Restart => &icons::REFRESH,
            Pick::Erase => &icons::CLOSE,
            Pick::Reveal => &icons::FOLDER,
            Pick::Copy => &icons::FINGERPRINT,
            Pick::Delete => &icons::TRASH,
        }
    }
}

/// One item of the menu.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub pick: Pick,
    pub label: String,
    /// The letter that picks it while the menu is open.
    pub letter: char,
    /// Why it can't be picked now (dimmed, with this as its tooltip); `None` when it can.
    pub why: Option<String>,
    /// A mark beside it: where the device is now (Open In's choices).
    pub checked: bool,
    /// Drawn in red: it destroys something (after a confirmation).
    pub destructive: bool,
    /// A shortcut that does the same outside the menu.
    pub shortcut: Option<String>,
}

impl Item {
    fn new(pick: Pick, label: impl Into<String>, letter: char) -> Item {
        Item { pick, label: label.into(), letter, why: None, checked: false, destructive: false, shortcut: None }
    }

    fn why(mut self, why: Option<String>) -> Item {
        self.why = why;
        self
    }

    pub fn enabled(&self) -> bool {
        self.why.is_none()
    }
}

/// One line of the menu: an item, a submenu, or the separator between groups.
#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    Item(Item),
    Submenu { label: &'static str, letter: char, items: Vec<Item> },
    Separator,
}

/// What the menu needs to know besides the device: whether it's out in a window of its own, and
/// the job running on it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Facts {
    pub popped: bool,
    pub job: Option<&'static str>,
}

impl Facts {
    pub fn of(s: &State, udid: &str) -> Facts {
        Facts { popped: s.popouts.is_open(udid), job: s.jobs.label(udid) }
    }
}

/// What the files item says on this host.
pub fn reveal_label() -> String {
    crate::host_terms::show_in_files()
}

/// The menu for device `d`, top to bottom, in groups: where it shows; its name and a copy; its
/// state; its files and id; and Delete, alone at the end.
pub fn entries(d: &DeviceInfo, f: Facts) -> Vec<Entry> {
    let busy = f.job.map(|job| format!("Wait for {job} to finish"));
    let shut = d.state == DeviceState::Shutdown;
    // Copies, erases and deletes need the device shut down (the API refuses a running one).
    let stopped = |verb: &str| busy.clone().or_else(|| (!shut).then(|| format!("Shut down {} to {verb} it", crate::list::display_name(d))));
    let mut out = Vec::new();

    let mut main = Item::new(Pick::MainWindow, "Main Window", 'm');
    main.checked = !f.popped;
    let own_why = (!f.popped && d.state != DeviceState::Booted)
        .then(|| format!("Boot {} to open it in its own window", crate::list::display_name(d)));
    let mut own = Item::new(Pick::OwnWindow, "New Window", 'n').why(own_why);
    own.checked = f.popped;
    own.shortcut = Some(crate::shortcut_label::POP_OUT.label());
    // A pane of the main window's stage beside the focused one (#1458); not while it's out.
    let split_why = f.popped.then(|| format!("Pop {} back in to show it in a pane", crate::list::display_name(d)));
    let right = Item::new(Pick::SplitRight, "Split Right", 'p').why(split_why.clone());
    let below = Item::new(Pick::SplitBelow, "Split Below", 'w').why(split_why);
    out.push(Entry::Submenu { label: "Open In", letter: 'o', items: vec![main, own, right, below] });
    out.push(Entry::Separator);

    out.push(Entry::Item(Item::new(Pick::Rename, "Rename", 'r').why(busy.clone())));
    out.push(Entry::Item(Item::new(Pick::Duplicate, "Duplicate", 'u').why(stopped("duplicate"))));
    out.push(Entry::Separator);

    let restart_why = busy.clone().or_else(|| f.popped.then(|| format!("Pop {} back in to restart it", crate::list::display_name(d))));
    let lifecycle = match d.state {
        DeviceState::Shutdown => vec![Item::new(Pick::Boot, "Boot", 'b').why(busy.clone())],
        DeviceState::Booted => {
            vec![Item::new(Pick::ShutDown, "Shut Down", 's').why(busy.clone()), Item::new(Pick::Restart, "Restart", 't').why(restart_why)]
        }
        DeviceState::Booting => vec![Item::new(Pick::ShutDown, "Shut Down", 's').why(busy.clone())],
        DeviceState::Creating | DeviceState::ShuttingDown | DeviceState::Unknown => Vec::new(),
    };
    out.extend(lifecycle.into_iter().map(Entry::Item));
    out.push(Entry::Item(Item::new(Pick::Erase, "Erase Content and Settings…", 'e').why(stopped("erase"))));
    out.push(Entry::Separator);

    out.push(Entry::Item(Item::new(Pick::Reveal, reveal_label(), 'f')));
    out.push(Entry::Item(Item::new(Pick::Copy, copy_label(d), 'c')));
    out.push(Entry::Separator);

    let mut delete = Item::new(Pick::Delete, "Delete…", 'd').why(stopped("delete"));
    delete.destructive = true;
    out.push(Entry::Item(delete));
    out
}

/// iOS devices copy their UDID; a running Android device its adb serial, else its AVD name.
fn copy_label(d: &DeviceInfo) -> &'static str {
    match (d.platform, d.state) {
        (Platform::Ios, _) => "Copy UDID",
        (Platform::Android, DeviceState::Booted) => "Copy Serial",
        (Platform::Android, _) => "Copy AVD Name",
    }
}

/// Every item in `entries`, submenus' included, in order.
pub fn items(entries: &[Entry]) -> Vec<&Item> {
    let mut out = Vec::new();
    for e in entries {
        match e {
            Entry::Item(i) => out.push(i),
            Entry::Submenu { items, .. } => out.extend(items),
            Entry::Separator => {}
        }
    }
    out
}

// ----- state ------------------------------------------------------------------------------------

/// Where the menu or the rename field is: the stage's title, or the device's row in the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Title,
    Row,
}

/// The open menu.
#[derive(Clone, Debug, PartialEq)]
pub struct Open {
    pub udid: String,
    pub place: Place,
    /// Open In's submenu shows.
    pub submenu: bool,
}

/// The rename in progress (its text is [`DeviceMenu::name`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Rename {
    pub udid: String,
    pub place: Place,
    /// The name the device had when the field opened.
    pub was: String,
    /// The API's answer is awaited.
    pub busy: bool,
    /// The API's refusal, shown under the field until the next edit.
    pub error: Option<String>,
}

/// A destructive pick waiting for its confirmation.
#[derive(Clone, Debug, PartialEq)]
pub struct Confirm {
    pub udid: String,
    pub name: String,
    pub pick: Pick,
}

/// A call in flight that isn't a device job.
enum Asked {
    Rename { udid: String },
    Reveal { name: String },
    Copy { name: String },
}

/// Shows a folder in the file manager (a stand-in in tests).
pub type Reveal = fn(&str) -> Result<(), String>;

/// The menu, the rename field and the confirmation, and the calls they have in flight.
pub struct DeviceMenu {
    pub open: Option<Open>,
    pub rename: Option<Rename>,
    /// The rename field's text.
    pub name: TextEdit,
    pub confirm: Option<Confirm>,
    pub reveal: Reveal,
    waker: Option<rune::Waker>,
    pending: Vec<(Asked, mpsc::Receiver<Result<Value, String>>)>,
    /// What a device's job says when it worked (`Duplicated …`), and whether it deleted it.
    notes: HashMap<String, (String, bool)>,
    /// Devices whose job is a restart's shutdown: the Boot button's way follows it.
    restarts: HashSet<String>,
}

impl Default for DeviceMenu {
    fn default() -> Self {
        DeviceMenu {
            open: None,
            rename: None,
            name: TextEdit::new(""),
            confirm: None,
            reveal: reveal_in_files,
            waker: None,
            pending: Vec::new(),
            notes: HashMap::new(),
            restarts: HashSet::new(),
        }
    }
}

impl DeviceMenu {
    /// Calls run on their own thread from now on, waking the window when they land.
    pub fn connect(&mut self, waker: rune::Waker) {
        self.waker = Some(waker);
    }

    /// The rename for `udid` at `place`, while its field shows.
    pub fn renaming(&self, udid: &str, place: Place) -> Option<&Rename> {
        self.rename.as_ref().filter(|r| r.udid == udid && r.place == place)
    }
}

/// Opens (or closes, when it's open there) the menu for `udid` at `place`.
pub fn toggle(s: &mut State, udid: &str, place: Place) {
    let here = s.device_menu.open.as_ref().is_some_and(|o| o.udid == udid && o.place == place);
    s.device_menu.open = (!here).then(|| Open { udid: udid.to_owned(), place, submenu: false });
}

/// A right-click on a device's row: its menu, under the row.
pub fn row_menu(s: &mut State, udid: &str, _: PointerPress, _: &mut Tx) {
    toggle(s, udid, Place::Row);
}

fn close(s: &mut State) {
    s.device_menu.open = None;
}

/// Does what an item says for device `udid`, and closes the menu. A disabled item says why on
/// the status line instead.
pub fn pick(s: &mut State, udid: &str, pick: Pick, tx: &mut Tx) {
    let place = s.device_menu.open.as_ref().map_or(Place::Title, |o| o.place);
    close(s);
    let Some(d) = s.devices.iter().find(|d| d.udid == udid).cloned() else { return };
    let entries = entries(&d, Facts::of(s, udid));
    let Some(item) = items(&entries).into_iter().find(|i| i.pick == pick).cloned() else { return };
    if let Some(why) = item.why {
        s.status = Some(why);
        return;
    }
    match pick {
        Pick::MainWindow if s.popouts.is_open(udid) => s.actions.push(Action::PopIn(udid.to_owned())),
        // Already here: nothing to move.
        Pick::MainWindow => {}
        // Selecting a device that's out focuses its window (`popout::perform`).
        Pick::OwnWindow if s.popouts.is_open(udid) => s.actions.push(Action::Select(udid.to_owned())),
        Pick::OwnWindow => s.actions.push(Action::PopOut(udid.to_owned())),
        Pick::SplitRight => crate::split_view::open_in_split(s, udid, crate::split::Edge::Right),
        Pick::SplitBelow => crate::split_view::open_in_split(s, udid, crate::split::Edge::Bottom),
        Pick::Rename => start_rename(s, udid, place),
        Pick::Duplicate => duplicate(s, &d),
        // The Boot button's way: past admission, with the window's own booter.
        Pick::Boot => s.actions.push(Action::Boot(udid.to_owned())),
        Pick::ShutDown => shut_down(s, &d),
        Pick::Restart => restart(s, &d),
        Pick::Erase | Pick::Delete => {
            s.device_menu.confirm = Some(Confirm { udid: udid.to_owned(), name: crate::list::display_name(&d), pick })
        }
        Pick::Reveal => start(s, Asked::Reveal { name: crate::list::display_name(&d) }, "info", target(&d), tx),
        Pick::Copy if d.platform == Platform::Ios => {
            tx.copy(d.udid.clone());
            s.status = Some(format!("Copied the UDID of {}", crate::list::display_name(&d)));
        }
        Pick::Copy => start(s, Asked::Copy { name: crate::list::display_name(&d) }, "info", target(&d), tx),
    }
    tx.request_poll();
}

/// The params every call starts from: the device, by id, and its platform.
fn target(d: &DeviceInfo) -> Value {
    json!({"device": d.udid, "platform": d.platform.as_str()})
}

/// Runs the API's `method` for `d` as the device's job, under `label`; `done` is the status line
/// when it works.
fn job(s: &mut State, d: &DeviceInfo, label: &'static str, method: &'static str, params: Value, done: String, deletes: bool) {
    let call = s.api;
    let udid = d.udid.clone();
    let started = s.run_job(&d.udid.clone(), label, move || {
        if method == "shutdown" {
            // A pop-out or split pane lets go only after this works: restore the layout first (#1244).
            crate::keyboard_follow::restore_before_stop(&udid);
        }
        call(&mut Session::default(), method, &params).map(drop)
    });
    if started {
        s.device_menu.notes.insert(d.udid.clone(), (done, deletes));
        if crate::jobs::stops(label) {
            s.stop_started(&d.udid);
        }
    }
}

fn duplicate(s: &mut State, d: &DeviceInfo) {
    let name = copy_name(d, &s.devices);
    let mut p = target(d);
    p["name"] = json!(name);
    job(s, d, "Duplicating…", "clone", p, format!("Duplicated {} as {name}", crate::list::display_name(d)), false);
}

/// A free name for a copy of `d`: `iPhone 17 copy` (then `copy 2`, …) for iOS; an AVD id,
/// `pixel_9_copy` (then `_copy_2`, …), for Android, whose ids allow only letters, digits, `.`,
/// `_` and `-`. Free of every listed device's id and name, ignoring case.
pub fn copy_name(d: &DeviceInfo, devices: &[DeviceInfo]) -> String {
    let taken = |n: &str| devices.iter().any(|o| o.udid.eq_ignore_ascii_case(n) || o.name.eq_ignore_ascii_case(n));
    let (base, sep) = match d.platform {
        Platform::Ios => (format!("{} copy", crate::list::display_name(d)), " "),
        Platform::Android => (format!("{}_copy", d.udid), "_"),
    };
    (1..).map(|n| if n == 1 { base.clone() } else { format!("{base}{sep}{n}") }).find(|n| !taken(n)).unwrap_or(base)
}

/// Whether `udid` is the device on the main window's stage, connected.
fn shown(s: &State, udid: &str) -> bool {
    !s.popouts.is_open(udid) && s.selected.as_deref() == Some(udid) && s.showing_screen()
}

/// Shut Down: the device on the stage as the toolbar's button does (its screen and connection
/// close with it); any other, one out in its own window included, through the API.
fn shut_down(s: &mut State, d: &DeviceInfo) {
    if shown(s, &d.udid) {
        s.actions.push(Action::Shutdown);
    } else {
        job(s, d, crate::jobs::SHUTTING_DOWN, "shutdown", target(d), format!("Shut down {}", crate::list::display_name(d)), false);
    }
}

/// Restart: the API's `shutdown` as the device's job, then the Boot button's own path
/// (`Action::Boot`: admission, the window's booter, audio) when that job finishes. The stage lets
/// go of the device's screen first.
fn restart(s: &mut State, d: &DeviceInfo) {
    let call = s.api;
    let p = target(d);
    let screen = if shown(s, &d.udid) { s.release_screen() } else { None };
    let udid = d.udid.clone();
    let started = s.run_job(&d.udid.clone(), crate::jobs::RESTARTING, move || {
        drop(screen);
        // Windows still on the device keep it past this call: restore its keyboard first (#1244).
        crate::keyboard_follow::restore_before_stop(&udid);
        call(&mut Session::default(), "shutdown", &p).map(drop)
    });
    if started {
        s.device_menu.restarts.insert(d.udid.clone());
        s.stop_started(&d.udid);
    }
}

/// The labels an erase and a delete run under.
const ERASING: &str = "Erasing…";
const DELETING: &str = "Deleting…";

/// A confirmation's answer: the destructive call on yes, nothing on no.
pub fn answer(s: &mut State, yes: bool) {
    let Some(c) = s.device_menu.confirm.take() else { return };
    if !yes {
        return;
    }
    let Some(d) = s.devices.iter().find(|d| d.udid == c.udid).cloned() else { return };
    // Checked again: the device may have booted while the sheet was up.
    if d.state != DeviceState::Shutdown {
        s.status = Some(format!("Shut down {} first", crate::list::display_name(&d)));
        return;
    }
    match c.pick {
        Pick::Erase => job(s, &d, ERASING, "erase", target(&d), format!("Erased {}", crate::list::display_name(&d)), false),
        Pick::Delete => job(s, &d, DELETING, "delete", target(&d), format!("Deleted {}", crate::list::display_name(&d)), true),
        _ => {}
    }
}

/// A device job finished: the line its pick left, when it worked; a deleted device leaves the
/// list (and the selection) at once, before the rescan says so.
pub fn finished(s: &mut State, done: &crate::jobs::Finished) {
    // An erased (or deleted) device's last frame went with its content: its tile says so now,
    // not at its next capture (#1351; the API removed the kept file).
    if matches!(done.label, ERASING | DELETING) && done.result.is_ok() {
        s.thumbs.cache.remove(&done.udid);
    }
    if s.device_menu.restarts.remove(&done.udid) && done.result.is_ok() {
        // The scan still says Booted: the device is down now, and Boot ignores a booted one.
        if let Some(d) = s.devices.iter_mut().find(|d| d.udid == done.udid) {
            d.state = DeviceState::Shutdown;
        }
        s.actions.push(Action::Boot(done.udid.clone()));
    }
    let Some((line, deletes)) = s.device_menu.notes.remove(&done.udid) else { return };
    if done.result.is_err() {
        return;
    }
    s.status = Some(line);
    if deletes {
        s.devices.retain(|d| d.udid != done.udid);
        if s.selected.as_deref() == Some(done.udid.as_str()) {
            s.selected = None;
        }
    }
}

// ----- rename -----------------------------------------------------------------------------------

/// Opens the rename field for `udid` at `place`, its name selected and focused.
pub fn start_rename(s: &mut State, udid: &str, place: Place) {
    let Some(d) = s.devices.iter().find(|d| d.udid == udid) else { return };
    let mut name = TextEdit::new(d.name.clone());
    name.set_selection(0, name.text.len());
    name.focused = true;
    s.device_menu.name = name;
    s.device_menu.rename = Some(Rename { udid: udid.to_owned(), place, was: d.name.clone(), busy: false, error: None });
}

/// Escape: the field closes, the name as it was.
pub fn cancel_rename(s: &mut State) {
    s.device_menu.rename = None;
}

/// Return: the API's `rename` with the field's name. An unchanged or empty name just closes it.
pub fn commit_rename(s: &mut State, tx: &mut Tx) {
    let name = s.device_menu.name.text.trim().to_owned();
    let Some(r) = s.device_menu.rename.as_mut().filter(|r| !r.busy) else { return };
    let udid = r.udid.clone();
    let device = s.devices.iter().find(|d| d.udid == udid).cloned();
    let Some(d) = device.filter(|_| !name.is_empty() && name != r.was) else {
        s.device_menu.rename = None;
        return;
    };
    r.busy = true;
    r.error = None;
    let mut p = target(&d);
    p["name"] = json!(name);
    start(s, Asked::Rename { udid }, "rename", p, tx);
}

fn rename_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    match k.key {
        Key::Enter => commit_rename(s, tx),
        Key::Escape => cancel_rename(s),
        _ => return false,
    }
    true
}

/// The rename field, in the title or a row.
pub fn rename_field(r: &Rename, edit: &TextEdit, font: rune::TextStyle, dark: bool, t: Theme) -> El {
    rune::text_input(edit, font)
        .key(RENAME_KEY)
        .label("Device name")
        .single_line()
        .color(t.text)
        .w_full()
        .px(6.0)
        .py(2.0)
        .radius(radius::SM)
        .fill(t.control_off)
        .border(1.0, if r.error.is_some() { error_color(dark) } else { tok::accent(0, dark) })
        .on_edit(|s: &mut State| &mut s.device_menu.name)
        .on_input_change(|s: &mut State, _: &mut Tx| {
            if let Some(r) = &mut s.device_menu.rename {
                r.error = None;
            }
        })
        .on_input_key(rename_key)
        // Clicking away keeps a changed name, as Finder does.
        .on_focus_change(|s: &mut State, focused: bool, tx: &mut Tx| {
            if !focused {
                commit_rename(s, tx);
            }
        })
}

/// The rename's refusal, under its field.
pub fn rename_error(s: &State, t: Theme) -> Option<El> {
    let e = s.device_menu.rename.as_ref()?.error.as_ref()?;
    let msg = text(format!("Can't rename: {e}")).key("rename-error").role("alert").font(type_::LABEL).color(error_color(s.dark)).wrap();
    // Under the field it belongs to, over the window.
    Some(
        col()
            .key("rename-error-card")
            .max_w(360.0)
            .px(8.0)
            .py(6.0)
            .radius(radius::SM)
            .fill(t.card)
            .border(1.0, t.card_border)
            .anchored(RENAME_KEY, Side::Bottom, Align::Start, 4.0)
            .child(msg),
    )
}

/// The app's red (the resource panel's).
pub(crate) fn error_color(dark: bool) -> Color {
    tok::accent(2, dark)
}

// ----- calls that answer at once ----------------------------------------------------------------

/// Runs `method` with the API: on a thread when the window is live, else at once.
fn start(s: &mut State, asked: Asked, method: &'static str, p: Value, tx: &mut Tx) {
    let call = s.api;
    let Some(waker) = s.device_menu.waker.clone() else {
        let answer = call(&mut Session::default(), method, &p);
        land(s, asked, answer, tx);
        return;
    };
    let (send, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("simee-device-menu".into()).spawn(move || {
        let _ = send.send(call(&mut Session::default(), method, &p));
        waker();
    });
    match spawned {
        Ok(_) => s.device_menu.pending.push((asked, rx)),
        Err(e) => land(s, asked, Err(format!("no thread: {e}")), tx),
    }
}

/// Every poll: applies the calls that have landed. Returns whether the window should redraw.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    let mut landed = Vec::new();
    for (asked, rx) in std::mem::take(&mut s.device_menu.pending) {
        match rx.try_recv() {
            Ok(answer) => landed.push((asked, answer)),
            Err(mpsc::TryRecvError::Empty) => s.device_menu.pending.push((asked, rx)),
            Err(mpsc::TryRecvError::Disconnected) => landed.push((asked, Err("the call stopped".into()))),
        }
    }
    let changed = !landed.is_empty();
    for (asked, answer) in landed {
        land(s, asked, answer, tx);
    }
    changed
}

fn land(s: &mut State, asked: Asked, answer: Result<Value, String>, tx: &mut Tx) {
    match asked {
        Asked::Rename { udid } => {
            let Some(r) = s.device_menu.rename.as_mut().filter(|r| r.udid == udid) else {
                // The field closed meanwhile: the rename still lands.
                match answer {
                    Ok(_) => s.rescan(),
                    Err(e) => s.status = Some(format!("Can't rename: {e}")),
                }
                return;
            };
            match answer {
                Ok(v) => {
                    let typed = s.device_menu.name.text.trim().to_owned();
                    let name = v["name"].as_str().map_or(typed, str::to_owned);
                    s.device_menu.rename = None;
                    if let Some(d) = s.devices.iter_mut().find(|d| d.udid == udid) {
                        d.name = name;
                    }
                    s.rescan();
                }
                // The field stays, with what was typed, for another try.
                Err(e) => {
                    r.busy = false;
                    r.error = Some(e);
                }
            }
        }
        Asked::Reveal { name } => {
            let shown = answer.and_then(|v| folder_of(&v)).and_then(|path| (s.device_menu.reveal)(&path));
            if let Err(e) = shown {
                s.status = Some(format!("Can't show {name}'s files: {e}"));
            }
        }
        Asked::Copy { name } => match answer {
            Ok(v) => {
                let (what, id) = match v["running"]["serial"].as_str() {
                    Some(serial) => ("serial", serial),
                    None => ("AVD name", v["device"]["udid"].as_str().unwrap_or_default()),
                };
                if id.is_empty() {
                    s.status = Some(format!("{name} has no {what} to copy"));
                } else {
                    tx.copy(id.to_owned());
                    s.status = Some(format!("Copied the {what} of {name}"));
                }
            }
            Err(e) => s.status = Some(format!("Can't copy {name}'s serial: {e}")),
        },
    }
}

/// The folder `info` names: an iOS device's data folder, an AVD's folder.
fn folder_of(v: &Value) -> Result<String, String> {
    v["data_path"].as_str().or(v["avd_dir"].as_str()).map(str::to_owned).ok_or_else(|| "the API named no folder".to_owned())
}

/// Shows `path` selected in the host's file manager (Finder, File Explorer), or its folder where
/// there is no select verb.
fn reveal_in_files(path: &str) -> Result<(), String> {
    crate::host_terms::reveal(std::path::Path::new(path))
}

// ----- view -------------------------------------------------------------------------------------

/// The stage's title: the selected device's name and the chevron that opens its menu, or the
/// rename field. Its details (`iOS · Phone · Booted`) are its tooltip; the panel shows them too.
pub fn title(s: &State, t: Theme) -> El {
    let area = row().key("title-area").grow(1.0).min_w(0.0).gap(2.0).center_y();
    let Some(d) = s.selected_info() else {
        return area.child(text("Select a device").key("device-title").font(type_::SECTION).color(t.text).min_w(0.0).truncate());
    };
    if let Some(r) = s.device_menu.renaming(&d.udid, Place::Title) {
        return area.child(rename_field(r, &s.device_menu.name, type_::SECTION, s.dark, t));
    }
    let udid = d.udid.clone();
    let name = text(crate::list::display_name(d))
        .key("device-title")
        .font(type_::SECTION)
        .color(t.text)
        .help(details(s).unwrap_or_default())
        .shrink()
        .min_w(0.0)
        .truncate()
        .on_double_press(move |s: &mut State| start_rename(s, &udid, Place::Title));
    let open = s.device_menu.open.as_ref().is_some_and(|o| o.place == Place::Title);
    let udid = d.udid.clone();
    let chevron = row()
        .key(CHEVRON_KEY)
        .role("button")
        .label(format!("Actions for {}", crate::list::display_name(d)))
        .help("Rename, duplicate, erase, delete and more")
        .checked(open)
        .h(24.0)
        .px(5.0)
        .center_y()
        .radius(radius::SM)
        .hover(t.hover)
        .fill(if open { t.control_off } else { Color::TRANSPARENT })
        .on_press(move |s: &mut State| toggle(s, &udid, Place::Title))
        .child(rune::icon(&icons::CHEVRON_DOWN, 12.0).color(t.text_secondary));
    area.child(name).child(chevron)
}

/// What the title's tooltip says of the selected device: `iPhone 17 · iOS · Phone · Booted`. A
/// boot from here says Booting before the service or the emulator does.
pub fn details(s: &State) -> Option<String> {
    let d = s.selected_info()?;
    let state = if s.jobs.booting(&d.udid) && d.state != DeviceState::Booted { "Booting" } else { d.state.as_str() };
    Some(format!("{} · {} · {state}", crate::list::display_name(d), d.label()))
}

/// A menu's card.
fn card(menu: El, t: Theme) -> El {
    menu.role("menu").min_w(230.0).padding(4.0).gap(1.0).radius(radius::MD).fill(t.card).border(1.0, t.card_border).shadow(
        6.0,
        18.0,
        Color::BLACK.alpha(0.45),
    )
}

/// The open menu, under the chevron or the row it opened from, over the window. A pick, a press
/// outside or Escape closes it; while it's open, an item's letter picks it.
pub fn menu(s: &State, t: Theme) -> Option<El> {
    let open = s.device_menu.open.as_ref()?;
    let d = s.devices.iter().find(|d| d.udid == open.udid)?;
    let anchor = match open.place {
        Place::Title => CHEVRON_KEY.to_owned(),
        Place::Row => crate::view::row_key("device-row", &d.udid),
    };
    let mut menu = card(col().key("device-menu").label(format!("Actions for {}", crate::list::display_name(d))), t)
        .anchored(anchor, Side::Bottom, Align::Start, 4.0)
        .modal(true, close)
        .on_key(menu_key);
    let mut sub = None;
    for e in entries(d, Facts::of(s, &d.udid)) {
        menu = menu.child(match e {
            Entry::Separator => el().w_full().h(1.0).my(3.0).fill(t.separator),
            Entry::Item(i) => line(&i, &d.udid, false, s.dark, t),
            Entry::Submenu { label, letter, items } => {
                if open.submenu {
                    let mut panel = card(col().key("device-menu-open-in-menu").label(label), t).anchored(
                        "device-menu-open-in",
                        Side::Right,
                        Align::Start,
                        2.0,
                    );
                    for i in &items {
                        panel = panel.child(line(i, &d.udid, true, s.dark, t));
                    }
                    sub = Some(panel);
                }
                submenu_line(label, letter, open.submenu, t).autofocus()
            }
        });
    }
    Some(menu.children(sub))
}

/// What a line shows at its end: a letter or a shortcut, quietly.
fn hint(s: String, t: Theme) -> El {
    text(s).font(type_::MONO_CAPTION).color(t.text_secondary)
}

/// One item's line: its icon, label, mark and letter; dimmed, with the reason as its tooltip,
/// when it can't be picked.
fn line(i: &Item, udid: &str, nested: bool, dark: bool, t: Theme) -> El {
    let enabled = i.enabled();
    let color = if !enabled {
        t.text_secondary.alpha(0.55)
    } else if i.destructive {
        error_color(dark)
    } else {
        t.text
    };
    let mark =
        i.checked.then(|| el().key(format!("device-menu-{}-checked", i.pick.id())).size(6.0, 6.0).radius(3.0).fill(tok::accent(0, dark)));
    let line = row()
        .key(format!("device-menu-{}", i.pick.id()))
        .role("menuitem")
        .label(i.label.clone())
        .help(i.why.clone().unwrap_or_else(|| i.label.clone()))
        .checked(i.checked)
        .disabled(!enabled)
        .w_full()
        .h(28.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(radius::SM)
        .child(rune::icon(i.pick.icon(), 15.0).color(color))
        .child(text(i.label.clone()).font(type_::LABEL).color(color).grow(1.0).min_w(0.0).truncate())
        .children(mark)
        .children(i.shortcut.clone().map(|k| hint(k, t)))
        .child(hint(i.letter.to_ascii_uppercase().to_string(), t));
    // Another of the menu's lines under the pointer closes Open In's submenu.
    let line = if nested {
        line
    } else {
        line.on_hover_change(|s: &mut State, on: bool, _: &mut Tx| {
            if on {
                set_submenu(s, false);
            }
        })
    };
    if !enabled {
        return line;
    }
    let (udid, p) = (udid.to_owned(), i.pick);
    line.focusable(true).hover(t.hover).on_press_tx(move |s: &mut State, tx: &mut Tx| pick(s, &udid, p, tx))
}

/// Open In's line: a press, the pointer over it, its letter or → shows its submenu.
fn submenu_line(label: &'static str, letter: char, open: bool, t: Theme) -> El {
    row()
        .key("device-menu-open-in")
        .role("menuitem")
        .label(label)
        .w_full()
        .h(28.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(radius::SM)
        .focusable(true)
        .hover(t.hover)
        .fill(if open { t.hover } else { Color::TRANSPARENT })
        .on_press(|s: &mut State| set_submenu(s, true))
        .on_hover_change(|s: &mut State, on: bool, _: &mut Tx| {
            if on {
                set_submenu(s, true);
            }
        })
        .child(rune::icon(&icons::REVEAL, 15.0).color(t.text))
        .child(text(label).font(type_::LABEL).color(t.text).grow(1.0).min_w(0.0))
        .child(hint(letter.to_ascii_uppercase().to_string(), t))
        .child(rune::icon(&icons::CHEVRON_RIGHT, 12.0).color(t.text_secondary))
}

fn set_submenu(s: &mut State, on: bool) {
    if let Some(o) = &mut s.device_menu.open {
        o.submenu = on;
    }
}

/// Keys while the menu is open: an item's letter picks it (the submenu's first while it shows),
/// → and ← open and close the submenu. Escape is the modal's.
fn menu_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(open) = s.device_menu.open.clone() else { return false };
    if k.mods.cmd || k.mods.ctrl || k.mods.alt {
        return false;
    }
    let letter = match &k.key {
        Key::Right => {
            set_submenu(s, true);
            return true;
        }
        Key::Left => {
            set_submenu(s, false);
            return true;
        }
        Key::Text(typed) => {
            let mut chars = typed.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => c.to_ascii_lowercase(),
                _ => return false,
            }
        }
        _ => return false,
    };
    let Some(d) = s.devices.iter().find(|d| d.udid == open.udid).cloned() else { return false };
    let entries = entries(&d, Facts::of(s, &d.udid));
    let submenu = entries.iter().find_map(|e| match e {
        Entry::Submenu { letter, items, .. } => Some((*letter, items.clone())),
        _ => None,
    });
    if let Some((_, items)) = submenu.as_ref().filter(|_| open.submenu)
        && let Some(i) = items.iter().find(|i| i.letter == letter)
    {
        pick(s, &d.udid, i.pick, tx);
        return true;
    }
    if submenu.as_ref().is_some_and(|(l, _)| *l == letter) {
        set_submenu(s, true);
        return true;
    }
    let found = entries.iter().find_map(|e| match e {
        Entry::Item(i) if i.letter == letter => Some(i.pick),
        _ => None,
    });
    if let Some(p) = found {
        pick(s, &d.udid, p, tx);
    }
    // Every other letter is the menu's too: none reaches the device behind it.
    true
}

/// The confirmation over the window while one is asked: what it destroys, named, with Cancel
/// focused; Escape cancels.
pub fn sheet(s: &State, t: Theme) -> Option<El> {
    let c = s.device_menu.confirm.as_ref()?;
    let (title, body, verb) = match c.pick {
        Pick::Erase => (
            format!("Erase “{}”?", c.name),
            "Its apps, data and settings are removed; it keeps its name and type. This can't be undone.",
            "Erase",
        ),
        _ => (format!("Delete “{}”?", c.name), "The device and all of its data are removed. This can't be undone.", "Delete"),
    };
    let button = |key: &str, label: &str, fill: Color, color: Color| {
        row()
            .key(key.to_owned())
            .role("button")
            .label(label.to_owned())
            .h(28.0)
            .px(12.0)
            .center_y()
            .radius(radius::SM)
            .fill(fill)
            .child(text(label.to_owned()).font(type_::LABEL).color(color))
    };
    // In the host's order (#2021); Cancel is the default on Windows too: this destroys a device.
    let buttons = row().w_full().gap(8.0).child(el().grow(1.0)).children(crate::palette::dialog_buttons(
        vec![
            button("confirm-cancel", "Cancel", t.control_off, t.text).on_press(|s: &mut State| answer(s, false)),
            button("confirm-yes", verb, error_color(s.dark), Color::WHITE).on_press(|s: &mut State| answer(s, true)),
        ],
        Some(0),
    ));
    let card = col()
        .key("confirm-sheet")
        .role("alertdialog")
        .label(title.clone())
        .w(380.0)
        .padding(16.0)
        .gap(10.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(8.0, 24.0, Color::BLACK.alpha(0.5))
        .child(text(title).key("confirm-title").font(type_::TITLE).color(t.text).wrap())
        .child(text(body).font(type_::BODY).color(t.text_secondary).wrap())
        .child(buttons);
    // As the New device sheet: from the top over a dimmed window, its top area still moving it.
    Some(
        col()
            .key("confirm-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(Color::BLACK.alpha(0.45))
            .items_center()
            .modal(false, |s: &mut State| answer(s, false))
            .child(crate::panes::drag_band(row().w_full().h(crate::panes::title_h()).min_h(crate::panes::title_h())))
            .child(el().h(8.0))
            .child(card),
    )
}

// ----- scenes -----------------------------------------------------------------------------------

/// The headless `title-menu` scene: the demo's iPhone with its title's menu open.
pub fn menu_scene(s: &mut State) {
    crate::demo(s);
    toggle(s, "A1", Place::Title);
}

/// `title-menu-light`: the same in the light theme.
pub fn menu_light_scene(s: &mut State) {
    menu_scene(s);
    s.dark = false;
}

/// `title-menu-open-in`: the menu with Open In's submenu showing.
pub fn open_in_scene(s: &mut State) {
    menu_scene(s);
    set_submenu(s, true);
}

/// `title-rename`: the title turned into the rename field, its name selected.
pub fn rename_scene(s: &mut State) {
    crate::demo(s);
    start_rename(s, "A1", Place::Title);
}

/// `title-rename-light`: the same in the light theme.
pub fn rename_light_scene(s: &mut State) {
    rename_scene(s);
    s.dark = false;
}

/// `title-rename-error`: a rename the API refused, its reason under the field.
pub fn rename_error_scene(s: &mut State) {
    rename_scene(s);
    s.device_menu.name = TextEdit::new("booted");
    if let Some(r) = &mut s.device_menu.rename {
        r.error = Some("`booted` is reserved: it names the running device in a device reference".into());
    }
}

/// `row-menu`: a shut-down iPhone's row right-clicked: its menu, the title's own.
pub fn row_menu_scene(s: &mut State) {
    crate::demo(s);
    toggle(s, "B2", Place::Row);
}

/// `row-menu-light`: the same in the light theme.
pub fn row_menu_light_scene(s: &mut State) {
    row_menu_scene(s);
    s.dark = false;
}

/// `confirm-delete`: Delete's confirmation for a shut-down iPhone.
pub fn confirm_scene(s: &mut State) {
    crate::demo(s);
    s.device_menu.confirm = Some(Confirm { udid: "B2".into(), name: "iPhone 17 Pro Max".into(), pick: Pick::Delete });
}

/// `confirm-delete-light`: the same in the light theme.
pub fn confirm_light_scene(s: &mut State) {
    confirm_scene(s);
    s.dark = false;
}

/// The device's actions menu, rename and delete (#608).
pub static SCENES: &[crate::Scene] = &[
    ("confirm-delete", confirm_scene),
    ("confirm-delete-light", confirm_light_scene),
    ("row-menu", row_menu_scene),
    ("row-menu-light", row_menu_light_scene),
    ("title-menu", menu_scene),
    ("title-menu-light", menu_light_scene),
    ("title-menu-open-in", open_in_scene),
    ("title-rename", rename_scene),
    ("title-rename-error", rename_error_scene),
    ("title-rename-light", rename_light_scene),
];

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    /// The calls the stand-in API was asked, across the job threads; one test at a time uses it.
    static CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    static REVEALED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    /// The devices the window's own booter was asked for.
    static WINDOW_BOOTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// The admission check, admitting; the call log shows it was asked.
    fn admit(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        CALLS.lock().unwrap_or_else(PoisonError::into_inner).push((method.to_owned(), p.clone()));
        Ok(json!({"verdict": "admit"}))
    }

    fn fake(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        CALLS.lock().unwrap_or_else(PoisonError::into_inner).push((method.to_owned(), p.clone()));
        let device = p["device"].as_str().unwrap_or_default();
        match method {
            "rename" if p["name"] == "booted" => Err("`booted` is reserved: it names the running device in a device reference".into()),
            "rename" => Ok(json!({"device": device, "name": p["name"], "previous": "was"})),
            "info" if p["platform"] == "android" => {
                Ok(json!({"device": {"udid": device}, "avd_dir": format!("/avd/{device}.avd"), "running": {"serial": "emulator-5560"}}))
            }
            "info" => Ok(json!({"device": {"udid": device}, "data_path": format!("/sim/{device}/data")})),
            _ => Ok(Value::Null),
        }
    }

    fn fake_reveal(path: &str) -> Result<(), String> {
        REVEALED.lock().unwrap_or_else(PoisonError::into_inner).push(path.to_owned());
        Ok(())
    }

    fn calls() -> Vec<(String, Value)> {
        CALLS.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn methods() -> Vec<String> {
        calls().into_iter().map(|(m, _)| m).collect()
    }

    /// The demo window with the stand-in API, polled as the app is; the guard keeps other tests
    /// off the shared call log.
    fn window() -> (Runtime<State>, MutexGuard<'static, ()>) {
        let guard = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        CALLS.lock().unwrap_or_else(PoisonError::into_inner).clear();
        REVEALED.lock().unwrap_or_else(PoisonError::into_inner).clear();
        let mut s = crate::init();
        crate::demo(&mut s);
        s.api = fake;
        s.device_menu.reveal = fake_reveal;
        // Tall enough for the demo's whole list above the left pane's bottom group, whose pages
        // are Tooling, Recordings and Camera sources (#1349, #1372).
        let mut rt = Runtime::new(s, crate::view::view, (1240.0, 970.0), Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.on_key = Some(crate::on_key);
        rt.frame(0.0);
        (rt, guard)
    }

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn press(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }

    fn right_click(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        settle(rt);
    }

    fn typed(rt: &mut Runtime<State>, s: &str) {
        rt.key(KeyEvent::from(Key::Text(s.into())));
        settle(rt);
    }

    fn key(rt: &mut Runtime<State>, k: Key) {
        rt.key(KeyEvent::from(k));
        settle(rt);
    }

    fn text_of(rt: &Runtime<State>, key: &str) -> Option<String> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.text)
    }

    /// Frames until no device has a job.
    fn jobs_done(rt: &mut Runtime<State>) {
        let start = Instant::now();
        while rt.state.jobs.any() {
            assert!(start.elapsed() < Duration::from_secs(5), "the jobs finished");
            std::thread::sleep(Duration::from_millis(2));
            rt.frame(1.0 / 60.0);
        }
        settle(rt);
    }

    /// The menu's lines as drawn, top to bottom: each item's label, `-` for a separator.
    fn drawn(rt: &Runtime<State>) -> Vec<String> {
        let all = rt.elements();
        let Some(menu) = all.iter().position(|e| e.key.as_deref() == Some("device-menu") && !e.exiting) else { return Vec::new() };
        all.iter()
            .filter(|e| e.parent == Some(menu) && !e.exiting && e.key.as_deref() != Some("device-menu-open-in-menu"))
            .map(|e| if e.role == "menuitem" { e.label.clone().unwrap_or_default() } else { "-".into() })
            .collect()
    }

    fn labels(d: &DeviceInfo, f: Facts) -> Vec<(String, bool)> {
        entries(d, f)
            .iter()
            .map(|e| match e {
                Entry::Item(i) => (i.label.clone(), i.enabled()),
                Entry::Submenu { label, .. } => ((*label).to_owned(), true),
                Entry::Separator => ("-".into(), true),
            })
            .collect()
    }

    fn ios(state: DeviceState) -> DeviceInfo {
        crate::info("A1", "iPhone 17", "iPhone-17", "iOS-26-5", state)
    }

    fn android(state: DeviceState) -> DeviceInfo {
        crate::android_info("pixel_9", sim_core::form_factor::FormFactor::Phone, "android-36;google_apis", state)
    }

    /// The items each state gets: Boot for a shut-down device, Shut Down and Restart for a running
    /// one; Duplicate, Erase and Delete only for a shut-down device; the copy names the
    /// platform's id. Delete is last and red, behind its own separator.
    #[test]
    fn the_menu_has_the_items_each_state_allows() {
        let on = |l: &str| (l.to_owned(), true);
        let off = |l: &str| (l.to_owned(), false);
        let sep = || ("-".to_owned(), true);
        assert_eq!(
            labels(&ios(DeviceState::Booted), Facts::default()),
            [
                on("Open In"),
                sep(),
                on("Rename"),
                off("Duplicate"),
                sep(),
                on("Shut Down"),
                on("Restart"),
                off("Erase Content and Settings…"),
                sep(),
                on(&reveal_label()),
                on("Copy UDID"),
                sep(),
                off("Delete…")
            ]
        );
        assert_eq!(
            labels(&ios(DeviceState::Shutdown), Facts::default()),
            [
                on("Open In"),
                sep(),
                on("Rename"),
                on("Duplicate"),
                sep(),
                on("Boot"),
                on("Erase Content and Settings…"),
                sep(),
                on(&reveal_label()),
                on("Copy UDID"),
                sep(),
                on("Delete…")
            ]
        );
        let booted = labels(&android(DeviceState::Booted), Facts::default());
        assert!(booted.contains(&on("Copy Serial")) && booted.contains(&off("Delete…")) && booted.contains(&on("Restart")), "{booted:?}");
        let stopped = labels(&android(DeviceState::Shutdown), Facts::default());
        assert!(stopped.contains(&on("Copy AVD Name")) && stopped.contains(&on("Delete…")) && stopped.contains(&on("Boot")), "{stopped:?}");
        // A booting device can only be shut down, once its boot is done.
        let booting = labels(&android(DeviceState::Booting), Facts { popped: false, job: Some(crate::jobs::BOOTING) });
        assert!(booting.contains(&off("Shut Down")) && !booting.iter().any(|(l, _)| l == "Boot" || l == "Restart"), "{booting:?}");
        // Rename waits for a running job like the others.
        let busy = labels(&ios(DeviceState::Shutdown), Facts { popped: false, job: Some("Deleting…") });
        assert!(busy.contains(&off("Rename")) && busy.contains(&off("Duplicate")), "{busy:?}");
        // The reasons name the device.
        let all = entries(&ios(DeviceState::Booted), Facts::default());
        let delete = items(&all).into_iter().find(|i| i.pick == Pick::Delete).cloned().expect("Delete");
        assert!(delete.destructive && delete.letter == 'd');
        assert_eq!(delete.why.as_deref(), Some("Shut down iPhone 17 to delete it"));
        // Open In: where the device is now is checked; a stopped device can't have a window.
        let open_in = |d: &DeviceInfo, f| match entries(d, f).remove(0) {
            Entry::Submenu { items, .. } => {
                items.into_iter().map(|i| (i.enabled(), i)).map(|(on, i)| (i.label, i.checked, on)).collect::<Vec<_>>()
            }
            e => panic!("{e:?}"),
        };
        assert_eq!(
            open_in(&ios(DeviceState::Booted), Facts::default()),
            [
                ("Main Window".to_owned(), true, true),
                ("New Window".to_owned(), false, true),
                ("Split Right".to_owned(), false, true),
                ("Split Below".to_owned(), false, true)
            ]
        );
        // A device out in its own window can't also be in a pane (#1458).
        assert_eq!(
            open_in(&ios(DeviceState::Booted), Facts { popped: true, job: None }),
            [
                ("Main Window".to_owned(), false, true),
                ("New Window".to_owned(), true, true),
                ("Split Right".to_owned(), false, false),
                ("Split Below".to_owned(), false, false)
            ]
        );
        assert_eq!(open_in(&ios(DeviceState::Shutdown), Facts::default())[1], ("New Window".to_owned(), false, false));
    }

    /// Each item has its own letter, the submenu's too; R renames and D deletes.
    #[test]
    fn every_item_has_its_own_letter() {
        for d in [ios(DeviceState::Booted), ios(DeviceState::Shutdown), android(DeviceState::Booted)] {
            let all = entries(&d, Facts::default());
            let mut letters: Vec<char> = items(&all).iter().map(|i| i.letter).collect();
            letters.push('o');
            let n = letters.len();
            letters.sort_unstable();
            letters.dedup();
            assert_eq!(letters.len(), n, "{letters:?}");
        }
        let all = entries(&ios(DeviceState::Shutdown), Facts::default());
        let letter = |p: Pick| items(&all).into_iter().find(|i| i.pick == p).map(|i| i.letter);
        assert_eq!((letter(Pick::Rename), letter(Pick::Delete)), (Some('r'), Some('d')));
    }

    /// #608: the title is the device's name and a chevron; the chevron opens the menu under it,
    /// grouped by separators, and a second press closes it.
    #[test]
    fn the_chevron_opens_the_menu_under_the_title() {
        let (mut rt, _g) = window();
        assert_eq!(text_of(&rt, "device-title").as_deref(), Some("iPhone 17"));
        let (_, ty) = rt.find(CHEVRON_KEY).expect("the chevron");
        press(&mut rt, CHEVRON_KEY);
        let (_, my) = rt.find("device-menu").expect("the menu");
        assert!(my > ty, "under the chevron: {my} vs {ty}");
        assert_eq!(
            drawn(&rt),
            [
                "Open In",
                "-",
                "Rename",
                "Duplicate",
                "-",
                "Shut Down",
                "Restart",
                "Erase Content and Settings…",
                "-",
                &reveal_label(),
                "Copy UDID",
                "-",
                "Delete…"
            ]
        );
        press(&mut rt, CHEVRON_KEY);
        assert!(rt.find("device-menu").is_none(), "closed");
    }

    /// The row's right-click draws the same definition as the title's chevron: one device, one
    /// menu, whichever opened it.
    #[test]
    fn a_rows_right_click_opens_the_same_menu() {
        let (mut rt, _g) = window();
        press(&mut rt, CHEVRON_KEY);
        let from_title = drawn(&rt);
        key(&mut rt, Key::Escape);
        assert!(rt.find("device-menu").is_none());
        right_click(&mut rt, "device-row:A1");
        assert_eq!(drawn(&rt), from_title);
        assert_eq!(rt.state.device_menu.open.as_ref().map(|o| o.place), Some(Place::Row));
        // Another device's row: its own state's items.
        key(&mut rt, Key::Escape);
        right_click(&mut rt, "device-row:B2");
        let b2 = rt.state.devices.iter().find(|d| d.udid == "B2").cloned().expect("B2");
        let want: Vec<String> = labels(&b2, Facts::default()).into_iter().map(|(l, _)| l).collect();
        assert_eq!(drawn(&rt), want);
        assert_eq!(rt.state.selected.as_deref(), Some("A1"), "a right-click selects nothing");
    }

    /// While the menu is open its letters pick; R renames, and no letter reaches the device.
    #[test]
    fn letters_pick_while_the_menu_is_open() {
        let (mut rt, _g) = window();
        press(&mut rt, CHEVRON_KEY);
        typed(&mut rt, "x");
        assert!(rt.find("device-menu").is_some(), "a letter with no item does nothing");
        assert!(rt.state.inputs.is_empty(), "and doesn't reach the device");
        typed(&mut rt, "R");
        assert!(rt.find("device-menu").is_none(), "a pick closes the menu");
        assert!(rt.find(RENAME_KEY).is_some(), "R renames");
        key(&mut rt, Key::Escape);
        // D on a running device says why it can't, and asks nothing.
        press(&mut rt, CHEVRON_KEY);
        typed(&mut rt, "d");
        assert!(rt.state.device_menu.confirm.is_none());
        assert_eq!(rt.state.status.as_deref(), Some("Shut down iPhone 17 to delete it"));
        // O opens Open In; its own letters then pick.
        press(&mut rt, CHEVRON_KEY);
        typed(&mut rt, "o");
        assert!(rt.find("device-menu-open-in-menu").is_some());
        typed(&mut rt, "n");
        assert!(rt.state.popouts.is_open("A1"), "N: a window of its own");
        assert!(calls().is_empty(), "nothing called the API: {:?}", calls());
    }

    /// Rename: the title becomes a field with the name selected; typing replaces it, and Return
    /// asks the API's `rename` for exactly this device, then shows the new name.
    #[test]
    fn rename_commits_with_return() {
        let (mut rt, _g) = window();
        press(&mut rt, CHEVRON_KEY);
        press(&mut rt, "device-menu-rename");
        assert!(rt.find("device-title").is_none() && rt.find(CHEVRON_KEY).is_none());
        let edit = &rt.state.device_menu.name;
        assert_eq!((edit.text.as_str(), edit.range()), ("iPhone 17", (0, 9)), "every character selected");
        typed(&mut rt, "Work Phone");
        assert_eq!(rt.state.device_menu.name.text, "Work Phone", "typing replaced the selection");
        key(&mut rt, Key::Enter);
        assert_eq!(calls(), [("rename".to_owned(), json!({"device": "A1", "platform": "ios", "name": "Work Phone"}))]);
        assert!(rt.find(RENAME_KEY).is_none());
        assert_eq!(text_of(&rt, "device-title").as_deref(), Some("Work Phone"));
    }

    /// Escape cancels: no call, the name as it was. An unchanged name closes without one.
    #[test]
    fn rename_cancels_with_escape() {
        let (mut rt, _g) = window();
        rt.update(|s, _| start_rename(s, "A1", Place::Title));
        settle(&mut rt);
        typed(&mut rt, "Other");
        key(&mut rt, Key::Escape);
        assert!(rt.find(RENAME_KEY).is_none() && rt.state.device_menu.rename.is_none());
        assert_eq!(text_of(&rt, "device-title").as_deref(), Some("iPhone 17"));
        rt.update(|s, _| start_rename(s, "A1", Place::Title));
        settle(&mut rt);
        key(&mut rt, Key::Enter);
        assert!(rt.state.device_menu.rename.is_none());
        assert!(calls().is_empty(), "{:?}", calls());
    }

    /// A name the API refuses keeps the field, with what was typed and the API's reason under it;
    /// the next edit clears the reason.
    #[test]
    fn a_refused_rename_shows_the_apis_reason() {
        let (mut rt, _g) = window();
        rt.update(|s, _| start_rename(s, "A1", Place::Title));
        settle(&mut rt);
        typed(&mut rt, "booted");
        key(&mut rt, Key::Enter);
        assert_eq!(methods(), ["rename"]);
        assert!(rt.find(RENAME_KEY).is_some(), "the field stays");
        assert_eq!(rt.state.device_menu.name.text, "booted");
        assert_eq!(
            text_of(&rt, "rename-error").as_deref(),
            Some("Can't rename: `booted` is reserved: it names the running device in a device reference")
        );
        assert_eq!(rt.state.devices[0].name, "iPhone 17");
        typed(&mut rt, "s");
        assert!(rt.find("rename-error").is_none(), "an edit clears it");
    }

    /// A double-click on the title renames, as Rename does.
    #[test]
    fn a_double_click_on_the_title_renames() {
        let (mut rt, _g) = window();
        let (x, y) = rt.find("device-title").expect("title");
        for _ in 0..2 {
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        }
        settle(&mut rt);
        assert!(rt.find(RENAME_KEY).is_some());
        assert_eq!(rt.state.device_menu.rename.as_ref().map(|r| r.place), Some(Place::Title));
    }

    /// Renaming from a row's menu edits the row's name in place.
    #[test]
    fn a_rows_rename_is_in_the_row() {
        let (mut rt, _g) = window();
        right_click(&mut rt, "device-row:B2");
        press(&mut rt, "device-menu-rename");
        assert_eq!(rt.state.device_menu.rename.as_ref().map(|r| (r.udid.as_str(), r.place)), Some(("B2", Place::Row)));
        let find = |rt: &Runtime<State>, k: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k)).expect(k);
        let (field, row) = (find(&rt, RENAME_KEY), find(&rt, "device-row:B2"));
        assert!(field.rect[1] >= row.rect[1] - 0.5 && field.rect[1] + field.rect[3] <= row.rect[1] + row.rect[3] + 0.5, "in the row");
        typed(&mut rt, "Big Phone");
        key(&mut rt, Key::Enter);
        assert_eq!(calls(), [("rename".to_owned(), json!({"device": "B2", "platform": "ios", "name": "Big Phone"}))]);
        assert!(rt.state.devices.iter().any(|d| d.udid == "B2" && d.name == "Big Phone"));
    }

    /// Delete asks first, naming the device; Cancel and Escape call nothing; Delete calls the
    /// API's `delete` for that device, and it leaves the list.
    #[test]
    fn delete_asks_first() {
        let (mut rt, _g) = window();
        right_click(&mut rt, "device-row:B2");
        press(&mut rt, "device-menu-delete");
        assert_eq!(text_of(&rt, "confirm-title").as_deref(), Some("Delete “iPhone 17 Pro Max”?"));
        assert!(calls().is_empty(), "nothing deleted yet");
        press(&mut rt, "confirm-cancel");
        assert!(rt.find("confirm-sheet").is_none());
        jobs_done(&mut rt);
        assert!(calls().is_empty(), "Cancel deletes nothing");
        right_click(&mut rt, "device-row:B2");
        typed(&mut rt, "d");
        assert!(rt.find("confirm-sheet").is_some(), "D asks too");
        key(&mut rt, Key::Escape);
        assert!(rt.find("confirm-sheet").is_none() && calls().is_empty());
        right_click(&mut rt, "device-row:B2");
        press(&mut rt, "device-menu-delete");
        press(&mut rt, "confirm-yes");
        jobs_done(&mut rt);
        assert_eq!(calls(), [("delete".to_owned(), json!({"device": "B2", "platform": "ios"}))]);
        assert!(rt.find("device-row:B2").is_none(), "gone from the list");
        assert_eq!(rt.state.status.as_deref(), Some("Deleted iPhone 17 Pro Max"));
    }

    /// Erase asks first too, then calls `erase` for the device.
    #[test]
    fn erase_asks_first() {
        let (mut rt, _g) = window();
        // The list's last rows sit under its bottom group until scrolled to, as a user would.
        rt.update(|_, tx| tx.scroll_into_view("device-row:pixel_fold".to_owned()));
        settle(&mut rt);
        right_click(&mut rt, "device-row:pixel_fold");
        press(&mut rt, "device-menu-erase");
        assert_eq!(text_of(&rt, "confirm-title").as_deref(), Some("Erase “pixel_fold”?"));
        jobs_done(&mut rt);
        assert!(calls().is_empty());
        press(&mut rt, "confirm-yes");
        jobs_done(&mut rt);
        assert_eq!(calls(), [("erase".to_owned(), json!({"device": "pixel_fold", "platform": "android"}))]);
        assert_eq!(rt.state.status.as_deref(), Some("Erased pixel_fold"));
    }

    /// No destructive pick calls the API without its confirmation, and none on a running device.
    #[test]
    fn destructive_picks_never_run_unconfirmed() {
        let (mut rt, _g) = window();
        for udid in ["A1", "B2", "pixel_9", "pixel_fold"] {
            for p in [Pick::Erase, Pick::Delete] {
                rt.update(|s, tx| {
                    toggle(s, udid, Place::Row);
                    pick(s, udid, p, tx);
                });
                settle(&mut rt);
                jobs_done(&mut rt);
                assert!(calls().is_empty(), "{udid} {p:?}: {:?}", calls());
                let running = rt.state.devices.iter().any(|d| d.udid == udid && d.state == DeviceState::Booted);
                assert_eq!(rt.state.device_menu.confirm.is_some(), !running, "{udid} {p:?}");
                rt.update(|s, _| answer(s, false));
            }
        }
        // A device that booted while the sheet was up is refused at the answer.
        rt.update(|s, tx| {
            toggle(s, "B2", Place::Row);
            pick(s, "B2", Pick::Delete, tx);
            if let Some(d) = s.devices.iter_mut().find(|d| d.udid == "B2") {
                d.state = DeviceState::Booted;
            }
            answer(s, true);
        });
        jobs_done(&mut rt);
        assert!(calls().is_empty(), "{:?}", calls());
        assert_eq!(rt.state.status.as_deref(), Some("Shut down iPhone 17 Pro Max first"));
    }

    /// Duplicate, Shut Down, Restart, Show in Finder and Copy each name their device to the API.
    #[test]
    fn the_other_picks_reach_the_api_for_their_device() {
        let (mut rt, _g) = window();
        WINDOW_BOOTS.lock().unwrap_or_else(PoisonError::into_inner).clear();
        rt.state.admission = crate::admission::Gate::with_call(admit);
        rt.state.booter = Some(std::sync::Arc::new(|d: &DeviceInfo| {
            WINDOW_BOOTS.lock().unwrap_or_else(PoisonError::into_inner).push(d.udid.clone());
            Some(Box::new(|| Ok(())))
        }));
        for (udid, p) in [
            ("B2", Pick::Duplicate),
            ("pixel_fold", Pick::Duplicate),
            // pixel_9 runs but isn't on the stage: through the API.
            ("pixel_9", Pick::ShutDown),
            ("A1", Pick::Restart),
            ("B2", Pick::Reveal),
            ("pixel_9", Pick::Copy),
        ] {
            rt.update(|s, tx| {
                toggle(s, udid, Place::Row);
                pick(s, udid, p, tx);
            });
            jobs_done(&mut rt);
        }
        let target = |d: &str, p: &str| json!({"device": d, "platform": p});
        assert_eq!(
            calls(),
            [
                ("clone".to_owned(), json!({"device": "B2", "platform": "ios", "name": "iPhone 17 Pro Max copy"})),
                ("clone".to_owned(), json!({"device": "pixel_fold", "platform": "android", "name": "pixel_fold_copy"})),
                ("shutdown".to_owned(), target("pixel_9", "android")),
                ("shutdown".to_owned(), target("A1", "ios")),
                ("admission_check".to_owned(), json!({"platform": "ios", "form_factor": "phone", "count": 1})),
                ("info".to_owned(), target("B2", "ios")),
                ("info".to_owned(), target("pixel_9", "android")),
            ]
        );
        // Restart's boot is the Boot button's (admission, the window's booter), never the API's.
        assert!(!methods().contains(&"boot".to_owned()), "{:?}", methods());
        // Past admission (its check lands a frame or two later), then the window's booter.
        let start = Instant::now();
        while WINDOW_BOOTS.lock().unwrap_or_else(PoisonError::into_inner).is_empty() && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(2));
            rt.frame(1.0 / 60.0);
        }
        assert!(methods().contains(&"admission_check".to_owned()), "{:?}", methods());
        assert_eq!(*WINDOW_BOOTS.lock().unwrap_or_else(PoisonError::into_inner), ["A1"], "the window's booter booted it");
        assert_eq!(*REVEALED.lock().unwrap_or_else(PoisonError::into_inner), ["/sim/B2/data"]);
        assert_eq!(rt.state.status.as_deref(), Some("Copied the serial of pixel_9"));
        // The device on the stage shuts down as the toolbar's button does.
        rt.poll = None;
        rt.state.actions.clear();
        // (Restart left A1 shut down, with the booter's job running.)
        rt.state.devices.iter_mut().filter(|d| d.udid == "A1").for_each(|d| d.state = DeviceState::Booted);
        rt.update(|s, tx| {
            toggle(s, "A1", Place::Title);
            pick(s, "A1", Pick::ShutDown, tx);
        });
        assert_eq!(rt.state.actions, [Action::Shutdown]);
    }

    /// The devices whose `shutdown` the holding stand-in API keeps waiting: each test holds its
    /// own, through a [`Hold`] that lets go when the test ends, however it ends.
    static HELD: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// A hold on one device's `shutdown`, let go by [`Hold::release`] or when dropped (a failed
    /// test leaves nothing waiting).
    struct Hold(String);

    impl Hold {
        fn on(udid: &str) -> Hold {
            HELD.lock().unwrap_or_else(PoisonError::into_inner).push(udid.to_owned());
            Hold(udid.to_owned())
        }

        fn release(&self) {
            HELD.lock().unwrap_or_else(PoisonError::into_inner).retain(|u| *u != self.0);
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            self.release();
        }
    }

    /// The stand-in API, with a held device's `shutdown` waiting (a device taking its time to
    /// stop); a `shutdown` of `refuse` fails.
    fn holding(session: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        let held = |p: &Value| HELD.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|u| p["device"] == u.as_str());
        while method == "shutdown" && held(p) {
            std::thread::sleep(Duration::from_millis(1));
        }
        if method == "shutdown" && p["device"] == "refuse" {
            return Err("device busy".into());
        }
        fake(session, method, p)
    }

    fn state_of(rt: &Runtime<State>, udid: &str) -> DeviceState {
        rt.state.devices.iter().find(|d| d.udid == udid).map(|d| d.state).expect("listed")
    }

    /// A scan of `devices` with `udid` in `state`.
    fn scan_with(devices: &[DeviceInfo], udid: &str, state: DeviceState) -> crate::scan::Scan {
        let mut devices = devices.to_vec();
        devices.iter_mut().filter(|d| d.udid == udid).for_each(|d| d.state = state);
        crate::scan::Scan { devices, ..crate::scan::Scan::default() }
    }

    /// Shut Down changes the device's state in the frame of the click (#1462): it leaves "Booted"
    /// before the API answers, a scan taken before the stop landed doesn't put it back, and the
    /// moment the stop is done it reads Shutdown, before any rescan says so.
    #[test]
    fn shut_down_shows_at_once_and_stale_scans_do_not_undo_it() {
        let (mut rt, _g) = window();
        rt.state.api = holding;
        let listed = rt.state.devices.clone();
        assert_eq!(state_of(&rt, "pixel_9"), DeviceState::Booted);
        let hold = Hold::on("pixel_9");
        let clicked = Instant::now();
        rt.update(|s, tx| {
            toggle(s, "pixel_9", Place::Row);
            pick(s, "pixel_9", Pick::ShutDown, tx);
        });
        let shown = clicked.elapsed();
        println!("click to stopping shown: {shown:?}");
        assert_eq!(state_of(&rt, "pixel_9"), DeviceState::ShuttingDown, "in the click's own update");
        assert!(!crate::list::up(&rt.state, &rt.state.devices.iter().find(|d| d.udid == "pixel_9").cloned().expect("listed")));
        // The 2 s scan arrives while the emulator is still going down.
        rt.state.apply_scan(scan_with(&listed, "pixel_9", DeviceState::Booted));
        assert_eq!(state_of(&rt, "pixel_9"), DeviceState::ShuttingDown, "a stale scan doesn't undo it");
        assert_eq!(state_of(&rt, "pixel_fold"), listed.iter().find(|d| d.udid == "pixel_fold").expect("listed").state);
        hold.release();
        jobs_done(&mut rt);
        println!("click to stopped shown: {:?}", clicked.elapsed());
        assert_eq!(state_of(&rt, "pixel_9"), DeviceState::Shutdown, "down when the stop is, not on the next scan");
        rt.state.apply_scan(scan_with(&listed, "pixel_9", DeviceState::Booted));
        assert_eq!(state_of(&rt, "pixel_9"), DeviceState::Shutdown, "a scan begun before the stop finished");
        rt.state.apply_scan(scan_with(&listed, "pixel_9", DeviceState::Shutdown));
        assert!(!rt.state.stopping.contains("pixel_9"), "the scan agrees: it's the truth again");
    }

    /// A shutdown the API refuses hands the device back to the scan: it still runs.
    #[test]
    fn a_refused_shut_down_shows_the_device_running_again() {
        let (mut rt, _g) = window();
        rt.state.api = holding;
        let mut refuse = rt.state.devices.iter().find(|d| d.udid == "pixel_9").cloned().expect("listed");
        refuse.udid = "refuse".into();
        rt.state.devices.push(refuse);
        let listed = rt.state.devices.clone();
        rt.update(|s, tx| {
            toggle(s, "refuse", Place::Row);
            pick(s, "refuse", Pick::ShutDown, tx);
        });
        jobs_done(&mut rt);
        assert!(!rt.state.stopping.contains("refuse"));
        assert_eq!(state_of(&rt, "refuse"), DeviceState::Booted, "at once, not on the next scan");
        rt.state.apply_scan(scan_with(&listed, "refuse", DeviceState::Booted));
        assert_eq!(state_of(&rt, "refuse"), DeviceState::Booted);
    }

    /// Copy UDID puts an iOS device's UDID on the clipboard.
    #[test]
    fn copy_udid_copies() {
        let (mut rt, _g) = window();
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        press(&mut rt, CHEVRON_KEY);
        typed(&mut rt, "c");
        assert_eq!(clipboard.content().map(|c| c.text().to_owned()).as_deref(), Some("A1"));
        assert_eq!(rt.state.status.as_deref(), Some("Copied the UDID of iPhone 17"));
    }

    /// A copy's name is free of every listed id and name, ignoring case, and an Android copy's is
    /// an AVD id.
    #[test]
    fn copies_get_free_names() {
        let mut devices = vec![ios(DeviceState::Shutdown), android(DeviceState::Shutdown)];
        assert_eq!(copy_name(&devices[0], &devices), "iPhone 17 copy");
        assert_eq!(copy_name(&devices[1], &devices), "pixel_9_copy");
        devices.push(crate::info("X", "IPHONE 17 COPY", "iPhone-17", "iOS-26-5", DeviceState::Shutdown));
        let phone = sim_core::form_factor::FormFactor::Phone;
        devices.push(crate::android_info("pixel_9_copy", phone, "android-36;google_apis", DeviceState::Shutdown));
        assert_eq!(copy_name(&devices[0], &devices), "iPhone 17 copy 2");
        assert_eq!(copy_name(&devices[1], &devices), "pixel_9_copy_2");
    }

    /// #2021: Shift+F10 and the Menu key open a focused device row's menu, as a right click does.
    #[test]
    fn shift_f10_and_the_menu_key_open_a_focused_rows_menu() {
        let _host = crate::shortcut_label::as_host(crate::host_terms::Host::Windows);
        let mut rt = crate::registry::testing::window(crate::demo);
        crate::registry::testing::press(&mut rt, "device-row:B2");
        rt.update(|s, _| close(s));
        crate::registry::testing::chord(&mut rt, rune::Key::Function(10), true, false);
        let open = rt.state.device_menu.open.as_ref().map(|o| (o.udid.clone(), o.place));
        assert_eq!(open, Some(("B2".to_owned(), Place::Row)), "Shift+F10");
        rt.update(|s, _| close(s));
        crate::registry::testing::key(&mut rt, rune::Key::ContextMenu);
        assert!(rt.state.device_menu.open.as_ref().is_some_and(|o| o.udid == "B2" && o.place == Place::Row), "the Menu key");
    }
}
