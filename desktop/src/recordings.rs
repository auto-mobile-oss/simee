//! The Recordings pane (#1065, part of #1031): every recording on this host, newest first, with
//! what each one is, how long and how big, and where its video is (waiting for the transcode,
//! transcoding, WebM, failed). You can open one, keep it (pin it against the quota's pruning),
//! rename it, export it (`recording_export`) or attach a file (`recording_attach`), and delete it. The same `recordings`, `recording` and `recording_delete` methods the
//! CLI and MCP use, on the debug panel's API worker ([`crate::debug`]); the pure part (order,
//! words, sizes) is [`sim_recording::recording::listing`].
//!
//! - **Host-wide:** a recording belongs to a device but the list is the host's, so the pane needs
//!   no device on the stage and names none in its calls.
//! - **Reading:** opening the pane lists once; while a recording is being written or transcoded
//!   it lists again every [`INTERVAL`] seconds so its state and progress move, and stops when
//!   nothing is moving.
//! - **Delete asks first** ([`crate::palette::confirm`]), like every destructive tool; the API
//!   refuses a recording still being written, and the button says so instead.
//! - **Open** selects the row and emits [`crate::Action::OpenRecording`] (a double-click on the
//!   row, or its Open button). The player ([`#1031`]) handles that action; until it exists, opening
//!   only selects.

use rune::tok::{self, Theme, radius, type_};
use rune::{Drag, El, Key, KeyEvent, Phase, TextEdit, Tx, col, row, text};
use serde_json::{Value, json};
use sim_recording::recording::listing::{self, ExportFormat, Row};

use crate::debug::{DebugAction, icon_button};
use crate::device_menu::row_menu::{self, Item, Open};
use crate::sidebar::{PaneId, header};
use crate::tools::{Does, Tool};
use crate::{Action, State, icons};

/// Seconds between reads while a recording is being written or transcoded.
pub const INTERVAL: f64 = 2.0;

/// A change the pane makes to a recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// `recording_delete`, once the confirmation said yes.
    Delete(String),
    /// `recording {id, keep}`: pin or unpin.
    Keep(String, bool),
    /// `recording {id, label}`: name it (empty clears the name).
    Rename(String, String),
    /// `recording_export {id, format, path}`; `reveal` asks for the secrets too (confirmed first).
    Export { id: String, format: ExportFormat, reveal: bool, path: String },
    /// `recording_attach {id, path, kind}`: a file or directory on this host.
    Attach { id: String, path: String, kind: String },
}

impl Op {
    /// What the status line calls it, the API method and its parameters.
    pub fn call(&self) -> (&'static str, &'static str, Value) {
        match self {
            Op::Delete(id) => ("delete recording", "recording_delete", json!({"id": id})),
            Op::Keep(id, keep) => (if *keep { "keep recording" } else { "unpin recording" }, "recording", json!({"id": id, "keep": keep})),
            Op::Rename(id, label) => ("rename recording", "recording", json!({"id": id, "label": label})),
            Op::Export { id, format, reveal, path } => {
                let mut p = json!({"id": id, "format": format.id(), "path": path, "replace": false});
                if *reveal && format.has_secrets() {
                    p["reveal"] = json!(true);
                }
                (EXPORT_LABEL, "recording_export", p)
            }
            Op::Attach { id, path, kind } => ("attach to recording", "recording_attach", json!({"id": id, "path": path, "kind": kind})),
        }
    }
}

/// The form open under a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    /// Write the recording out: the format, and whether secrets stay in.
    Export { format: ExportFormat, reveal: bool },
    /// Attach a file or directory: its path and kind are the model's fields.
    Attach,
}

/// Whether `kind` is one `recording_attach` takes: lowercase letters, digits, `_` and `-`.
pub fn kind_ok(kind: &str) -> bool {
    !kind.is_empty() && kind.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// Where exports go: the Desktop under `home`, else the temp directory.
pub fn export_dir(home: Option<std::path::PathBuf>) -> std::path::PathBuf {
    home.map(|h| h.join("Desktop")).filter(|d| d.is_dir()).unwrap_or_else(std::env::temp_dir)
}

/// Where an export is first tried: the file's name in `dir`, or its first `-2`…[`MAX_SUFFIX`]
/// name that nothing is at yet, so the form shows the file an export will write. Only a guess
/// until the write: the API still refuses a name taken since (`replace: false`) and [`call`]
/// tries the next. All taken: the plain name, which the API then refuses with what to do.
pub fn export_path(dir: &std::path::Path, id: &str, format: ExportFormat) -> String {
    let first = dir.join(listing::export_file_name(id, format)).to_string_lossy().into_owned();
    let free = |p: &String| std::path::Path::new(p).symlink_metadata().is_err();
    std::iter::once(first.clone()).chain((2..=MAX_SUFFIX).map(|n| suffixed(&first, n))).find(free).unwrap_or(first)
}

/// What the status line calls an export.
pub const EXPORT_LABEL: &str = "export recording";

/// The last `-N` suffix [`call`] tries before giving up.
pub const MAX_SUFFIX: u32 = 99;

/// `path` with `-n` before its extension: `a/x.har` is `a/x-2.har` for 2.
pub fn suffixed(path: &str, n: u32) -> String {
    let name_at = path.rfind(['/', '\\']).map_or(0, |i| i + 1);
    match path[name_at..].rfind('.') {
        Some(dot) => format!("{}-{n}{}", &path[..name_at + dot], &path[name_at + dot..]),
        None => format!("{path}-{n}"),
    }
}

/// Runs `method` through `call`. An export asks not to replace a file (`replace: false`); when the
/// API says the name is taken it is tried again as `-2`, `-3`… up to [`MAX_SUFFIX`], so an earlier
/// export is never overwritten, atomically (no look-then-write). The answer's `path` is the file
/// written. Anything else goes straight through.
pub fn call(call: &mut dyn FnMut(&Value) -> Result<Value, String>, method: &str, params: &Value) -> Result<Value, String> {
    if method != "recording_export" || params["replace"] != json!(false) {
        return call(params);
    }
    let first = params["path"].as_str().unwrap_or_default().to_owned();
    let mut tried = params.clone();
    for n in 1..=MAX_SUFFIX {
        if n > 1 {
            tried["path"] = json!(suffixed(&first, n));
        }
        match call(&tried) {
            Err(e) if e.contains("already exists") => {}
            other => return other,
        }
    }
    Err(format!("{first} and its -2 to -{MAX_SUFFIX} names are all taken: move or delete some exports"))
}

fn home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME").map(Into::into)
}

/// The pane's state.
#[derive(Default)]
pub struct Model {
    /// `recordings`' last answer, in list order.
    pub rows: Vec<Row>,
    /// Whether a listing has answered since the pane opened.
    pub loaded: bool,
    pub error: Option<String>,
    /// The row last pressed or opened.
    pub selected: Option<String>,
    /// The row being renamed, and its text.
    pub editing: Option<String>,
    pub rename: TextEdit,
    /// The name the field began with: the recorded one, which a listing may show with `~`.
    rename_from: String,
    /// The recording whose recorded name was asked for, to rename it.
    pub naming: Option<String>,
    /// The search box.
    pub query: TextEdit,
    /// The row menu (#2021), opened on a recording: its id.
    pub menu: Option<Open<String>>,
    /// The recording whose export or attach form is open.
    pub form: Option<(String, Form)>,
    /// The attach form's path and kind.
    pub attach_path: TextEdit,
    pub attach_kind: TextEdit,
    /// Where exports go; `None`: [`export_dir`] of `$HOME`.
    pub export_dir: Option<std::path::PathBuf>,
    /// The file the open export form writes ([`export_path`]): looked up when the form opens, its
    /// format changes or the list is read again (an export is followed by a listing).
    pub export_path: String,
    /// Unix milliseconds at the last listing: "3 min ago" counts from here.
    pub now_ms: u64,
    /// The Logs and Network searches while a recording plays, and the list last pressed
    /// ([`crate::events`], #1056).
    pub finds: crate::events::Finds,
    next_read: Option<f64>,
}

impl Model {
    /// Takes a `recordings` answer.
    pub fn listed(&mut self, answer: &Value) {
        self.rows = listing::parse(answer);
        self.loaded = true;
        self.error = None;
        self.now_ms = now_ms();
        if self.selected.as_ref().is_some_and(|id| !self.rows.iter().any(|r| &r.id == id)) {
            self.selected = None;
        }
        if self.editing.as_ref().is_some_and(|id| !self.rows.iter().any(|r| &r.id == id)) {
            self.editing = None;
        }
        if self.form.as_ref().is_some_and(|(id, _)| !self.rows.iter().any(|r| &r.id == id)) {
            self.form = None;
        }
        if self.menu.as_ref().is_some_and(|m| !self.rows.iter().any(|r| r.id == m.target)) {
            self.menu = None;
        }
        self.find_export_path();
    }

    /// Opens the row menu on recording `id`, under its row.
    pub fn open_menu(&mut self, id: &str) {
        let Some(r) = self.row(id) else { return };
        self.menu = Some(Open { target: id.to_owned(), anchor: format!("recording-{id}"), items: menu_items(r) });
    }

    /// Opens the export form under `id` unless it is open there already (the menu's Export is not
    /// the button's toggle).
    fn show_export(&mut self, id: &str) {
        if !matches!(self.form, Some((ref f, Form::Export { .. })) if f == id) {
            self.toggle_export(id);
        }
    }

    /// Looks up the open export form's file again: the name it shows is the one an export writes.
    fn find_export_path(&mut self) {
        if let Some((id, Form::Export { format, .. })) = &self.form {
            let dir = self.export_dir.clone().unwrap_or_else(|| export_dir(home()));
            self.export_path = export_path(&dir, id, *format);
        }
    }

    /// A failed listing: said in the pane, the old rows left on screen.
    pub fn failed(&mut self, error: String) {
        self.loaded = true;
        self.error = Some(error);
    }

    /// The row with `id`.
    pub fn row(&self, id: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.id == id)
    }

    /// The rows the search keeps.
    pub fn shown(&self) -> Vec<&Row> {
        listing::filter(&self.rows, self.query.text.trim())
    }

    /// Selects a row.
    pub fn select(&mut self, id: &str) {
        self.selected = Some(id.to_owned());
    }

    /// Opens the export form under `id` (again: closes it), in the first format it can write.
    pub fn toggle_export(&mut self, id: &str) {
        if matches!(self.form, Some((ref f, Form::Export { .. })) if f == id) {
            self.form = None;
            return;
        }
        let first = self.row(id).and_then(|r| ExportFormat::ALL.into_iter().find(|f| f.offered_for(r)));
        if let Some(format) = first {
            self.form = Some((id.to_owned(), Form::Export { format, reveal: false }));
            self.find_export_path();
            self.select(id);
        }
    }

    /// Opens the attach form under `id` (again, with no path: closes it); a dropped file's path fills it.
    pub fn toggle_attach(&mut self, id: &str, path: Option<String>) {
        let open = matches!(self.form, Some((ref f, Form::Attach)) if f == id);
        if open && path.is_none() {
            self.form = None;
            return;
        }
        if !open {
            self.attach_path = TextEdit::default();
            self.attach_kind = TextEdit::new("file".to_owned());
        }
        if let Some(p) = path {
            self.attach_path = TextEdit::new(p);
        }
        self.form = Some((id.to_owned(), Form::Attach));
        self.select(id);
    }

    /// Picks the export's format.
    pub fn set_format(&mut self, format: ExportFormat) {
        if let Some((_, Form::Export { format: f, .. })) = &mut self.form {
            *f = format;
        }
        self.find_export_path();
    }

    /// Flips whether the export keeps secrets.
    pub fn toggle_reveal(&mut self) {
        if let Some((_, Form::Export { reveal, .. })) = &mut self.form {
            *reveal = !*reveal;
        }
    }

    /// The export the open form asks for, to the file it shows.
    pub fn export_op(&self) -> Option<Op> {
        let (id, Form::Export { format, reveal }) = self.form.as_ref()? else { return None };
        let path = self.export_path.clone();
        Some(Op::Export { id: id.clone(), format: *format, reveal: *reveal && format.has_secrets(), path })
    }

    /// The attach the open form asks for, or what is wrong with it.
    pub fn attach_op(&self) -> Result<Op, String> {
        let Some((id, Form::Attach)) = self.form.as_ref() else { return Err("no attach form is open".into()) };
        let (path, kind) = (self.attach_path.text.trim(), self.attach_kind.text.trim());
        if path.is_empty() {
            return Err("Say which file or directory to attach (or drop one on the recording)".into());
        }
        if !kind_ok(kind) {
            return Err("The kind is lowercase letters, digits, _ and - (trace, log, screenshot…)".into());
        }
        Ok(Op::Attach { id: id.clone(), path: path.to_owned(), kind: kind.to_owned() })
    }

    /// Whether the listing shortened a home directory in the name of `id` to `~`: its editor needs the recorded one.
    fn name_is_shortened(&self, id: &str) -> bool {
        self.name_of(id).contains('~')
    }

    /// The recorded name asked for has come ([`Self::naming`]): its field opens with it.
    pub fn recorded_name(&mut self, manifest: &Value) {
        if let Some(id) = self.naming.take_if(|id| manifest["id"] == json!(id)) {
            self.rename_as(&id, manifest["label"].as_str().unwrap_or_default());
        }
    }

    /// The name of `id`, as listed; empty when it has none.
    fn name_of(&self, id: &str) -> String {
        self.row(id).filter(|r| r.is_named()).map(|r| r.title().to_owned()).unwrap_or_default()
    }

    /// Starts renaming `id`, the field holding its name now.
    pub fn begin_rename(&mut self, id: &str) {
        let name = self.name_of(id);
        self.rename_as(id, &name);
    }

    fn rename_as(&mut self, id: &str, name: &str) {
        self.naming = None;
        self.rename_from = name.to_owned();
        self.rename = TextEdit::new(name.to_owned());
        self.editing = Some(id.to_owned());
        self.select(id);
    }

    /// The rename the field says, ending the edit: `None` when nothing is being renamed, or the name is as it was.
    pub fn commit_rename(&mut self) -> Option<Op> {
        let id = self.editing.take()?;
        let name = self.rename.text.trim();
        (name != self.rename_from).then(|| Op::Rename(id, name.to_owned()))
    }

    pub fn cancel_rename(&mut self) {
        self.editing = None;
    }

    /// What a change leaves behind in the pane (the listing follows it).
    pub fn did(&mut self, op: &Op) {
        if matches!(op, Op::Export { .. } | Op::Attach { .. }) {
            self.form = None;
        }
        if let Op::Delete(id) = op {
            self.menu = None;
            self.rows.retain(|r| &r.id != id);
            if self.selected.as_ref() == Some(id) {
                self.selected = None;
            }
        }
    }

    /// While something is being written or transcoded: `(read now, seconds until the next)`;
    /// `None` when nothing moves and the list needs no more reads. `idle`: no job is out.
    pub fn due(&mut self, now: f64, idle: bool) -> Option<(bool, f64)> {
        if !listing::any_busy(&self.rows) {
            self.next_read = None;
            return None;
        }
        if !idle {
            return Some((false, 0.5));
        }
        let at = *self.next_read.get_or_insert(now + INTERVAL);
        if now >= at {
            self.next_read = None;
            Some((true, INTERVAL))
        } else {
            Some((false, at - now))
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

// ----- presses -------------------------------------------------------------------------------

/// A press on a row: selects it, and a second one opens it.
fn click(s: &mut State, id: &str, clicks: u32) {
    s.debug.recordings.select(id);
    if clicks >= 2 {
        s.actions.push(Action::OpenRecording(id.to_owned()));
    }
}

fn open(s: &mut State, id: &str) {
    click(s, id, 2);
}

fn keep(s: &mut State, id: &str, on: bool) {
    s.actions.push(Action::Debug(DebugAction::Recordings(Op::Keep(id.to_owned(), on))));
}

/// Starts renaming `id`, at once or when its recorded name has come.
fn rename(s: &mut State, id: &str) {
    if s.debug.recordings.name_is_shortened(id) {
        s.debug.read_recorded_name(id);
    } else {
        s.debug.recordings.begin_rename(id);
    }
}

fn commit(s: &mut State) {
    if let Some(op) = s.debug.recordings.commit_rename() {
        s.actions.push(Action::Debug(DebugAction::Recordings(op)));
    }
}

fn export(s: &mut State) {
    let Some(op) = s.debug.recordings.export_op() else { return };
    let Op::Export { id, reveal: true, path, .. } = &op else {
        s.actions.push(Action::Debug(DebugAction::Recordings(op)));
        return;
    };
    // Secrets leave the host's store for a plain file: ask first, as the API's `reveal` does.
    let about = format!("Export the recording “{id}” with its secrets (credential headers, typed text, tokens) unredacted to {path}");
    let mut t = Tool::new("recording_export", "recording-export", "Export with secrets").about(about);
    t.does = Does::Act(Action::Debug(DebugAction::Recordings(op.clone())));
    (t.destructive, t.consequence) = (true, "The file holds everything the recording saw, in the clear.");
    crate::palette::confirm(s, &t);
}

fn attach(s: &mut State) {
    match s.debug.recordings.attach_op() {
        Ok(op) => s.actions.push(Action::Debug(DebugAction::Recordings(op))),
        Err(e) => s.status = Some(e),
    }
}

/// Asks before deleting: the video, the tracks and the manifest all go.
pub fn ask_delete(s: &mut State, id: &str) {
    let Some(r) = s.debug.recordings.row(id) else { return };
    if !r.can_delete() {
        s.status = Some(format!("{} is still being recorded: stop it first", r.title()));
        return;
    }
    let about = format!("Delete the recording “{}” ({}, {}) from {}", r.title(), r.length_label(), r.size_label(), r.device_label());
    let mut t = Tool::new("recording_delete", "recording-delete", "Delete recording").about(about);
    t.does = Does::Act(Action::Debug(DebugAction::Recordings(Op::Delete(id.to_owned()))));
    (t.destructive, t.consequence) = (true, crate::tools::UNDONE);
    crate::palette::confirm(s, &t);
}

// ----- the row menu ----------------------------------------------------------------------------

/// What a recording's menu offers: Rename, Export and Delete say why not for a take still being
/// written (it has no finished file to rename the video of, write out or remove).
fn menu_items(r: &Row) -> Vec<Item> {
    let live = r.is_live().then(|| format!("{} is still being recorded: stop it first", r.title()));
    let export = ExportFormat::ALL.into_iter().all(|f| !f.offered_for(r)).then(|| format!("{} can't be exported yet", r.title()));
    vec![
        Item::new("open", "Open", 'o', &icons::PLAY),
        Item::new("rename", "Rename", 'r', &icons::PEN),
        Item::new("export", "Export…", 'e', &icons::EXPORT).unless(export),
        Item::new("delete", "Delete…", 'd', &icons::TRASH).destructive().unless(live),
    ]
}

fn close_menu(s: &mut State) {
    s.debug.recordings.menu = None;
}

/// Does what item `id` says to the recording the menu is on, and closes the menu. Open and Rename
/// do what the row's buttons do; Export opens its form (the export runs from Export there); Delete
/// asks first.
fn pick(s: &mut State, id: &'static str, _: &mut Tx) {
    let Some(menu) = s.debug.recordings.menu.take() else { return };
    if menu.pickable(id).is_none() {
        return;
    }
    let rec = menu.target;
    match id {
        "open" => open(s, &rec),
        "rename" => rename(s, &rec),
        "export" => s.debug.recordings.show_export(&rec),
        "delete" => ask_delete(s, &rec),
        _ => {}
    }
}

// ----- view ------------------------------------------------------------------------------------

fn note(key: &str, line: String, t: Theme) -> El {
    text(line).key(key.to_owned()).font(type_::LABEL).color(t.text_secondary).wrap()
}

fn rename_key(s: &mut State, k: &KeyEvent, _: &mut Tx) -> bool {
    match k.key {
        Key::Enter => commit(s),
        Key::Escape => s.debug.recordings.cancel_rename(),
        _ => return false,
    }
    true
}

fn row_el(r: &Row, place: (usize, usize), now_ms: u64, m: &Model, dark: bool, t: Theme) -> El {
    let selected = m.selected.as_deref() == Some(r.id.as_str());
    let editing = m.editing.as_deref() == Some(r.id.as_str());
    let id = r.id.clone();
    let key = |part: &str| format!("recording-{}-{part}", r.id);
    let mut head = row().w_full().gap(6.0).center_y();
    if editing {
        head = head
            .child(
                rune::text_input(&m.rename, type_::MONO_CAPTION)
                    .key("recording-rename")
                    .label("Recording name")
                    .placeholder("A name (empty: the device's)", t.text_secondary)
                    .single_line()
                    .color(t.text)
                    .grow(1.0)
                    .min_w(0.0)
                    .h(24.0)
                    .px(4.0)
                    .radius(radius::SM)
                    .fill(t.control_off)
                    .on_edit(|s: &mut State| &mut s.debug.recordings.rename)
                    .on_input_key(rename_key),
            )
            .child(icon_button("recording-rename-save", &icons::PEN, "Save name", false, t, commit))
            .child(icon_button("recording-rename-cancel", &icons::CLOSE, "Cancel", false, t, |s: &mut State| {
                s.debug.recordings.cancel_rename()
            }));
    } else {
        let (pressed, menu_id) = (id.clone(), id.clone());
        head = head
            .child(
                row()
                    .key(key("title"))
                    .role("option")
                    .label(r.title().to_owned())
                    .position_in_set(place.0, place.1)
                    .checked(selected)
                    .focusable(true)
                    .on_secondary_press(move |s: &mut State, _, _: &mut Tx| s.debug.recordings.open_menu(&menu_id))
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(6.0)
                    .center_y()
                    .child(text(r.title().to_owned()).key(key("name")).font(type_::MONO_CAPTION).color(t.text).wrap().min_w(0.0))
                    .on_drag(move |s: &mut State, d: &mut Drag, _: &mut Tx| {
                        if d.phase == Phase::Down {
                            click(s, &pressed, d.clicks);
                        }
                    }),
            )
            .child(text(r.started_label(now_ms)).font(type_::LABEL).color(t.text_secondary));
    }
    let state = r.state_label();
    let mut facts = vec![r.length_label(), r.size_label(), r.video_label()];
    if !state.is_empty() {
        facts.insert(0, state.to_owned());
    }
    let mut c = col()
        .key(format!("recording-{}", r.id))
        .w_full()
        .gap(3.0)
        .px(6.0)
        .py(5.0)
        .radius(radius::SM)
        .fill(if selected { t.control_off } else { t.bg })
        .child(head)
        .child(text(facts.join("  ·  ")).key(key("facts")).font(type_::LABEL).color(t.text).wrap())
        .child(
            text(format!(
                "{}  ·  {}{}",
                r.device_label(),
                r.origin_label(),
                if r.markers > 0 { format!("  ·  {} markers", r.markers) } else { String::new() }
            ))
            .key(key("origin"))
            .font(type_::LABEL)
            .color(t.text_secondary)
            .wrap(),
        );
    for (i, w) in r.warnings.iter().enumerate() {
        c = c.child(text(w.clone()).key(key(&format!("warning-{i}"))).font(type_::LABEL).color(tok::accent(1, dark)).wrap());
    }
    let (open_id, keep_id, rename_id, delete_id) = (id.clone(), id.clone(), id.clone(), id.clone());
    let (export_id, attach_id, menu_id, drop_id) = (id.clone(), id.clone(), id.clone(), id);
    let form = m.form.as_ref().filter(|(f, _)| *f == r.id).map(|(_, f)| form_el(r, *f, m, t));
    let on = r.keep;
    let delete = icon_button(key("delete"), &icons::TRASH, "Delete…", false, t, move |s: &mut State| ask_delete(s, &delete_id));
    let mut c = c
        .on_secondary_press(move |s: &mut State, _, _: &mut Tx| s.debug.recordings.open_menu(&menu_id))
        .on_drop_files(move |s: &mut State, files: &[std::path::PathBuf], tx: &mut Tx| {
            if let Some(f) = files.first() {
                s.debug.recordings.toggle_attach(&drop_id, Some(f.to_string_lossy().into_owned()));
                tx.request_poll();
            }
        })
        .child(
            row()
                .gap(4.0)
                .child(icon_button(key("open"), &icons::PLAY, "Open", false, t, move |s: &mut State| open(s, &open_id)))
                .child(icon_button(key("keep"), &icons::STAR, if on { "Unpin" } else { "Keep" }, true, t, move |s: &mut State| {
                    keep(s, &keep_id, !on)
                }))
                .child(icon_button(key("rename"), &icons::PEN, "Rename", false, t, move |s: &mut State| rename(s, &rename_id)))
                .child(icon_button(key("export"), &icons::EXPORT, "Export…", false, t, move |s: &mut State| {
                    s.debug.recordings.toggle_export(&export_id)
                }))
                .child(icon_button(key("attach"), &icons::PLUS, "Attach a file…", false, t, move |s: &mut State| {
                    s.debug.recordings.toggle_attach(&attach_id, None)
                }))
                .child(if r.can_delete() { delete } else { delete.disabled(true) }),
        );
    if let Some(f) = form {
        c = c.child(f);
    }
    c
}

fn field(
    m_edit: &TextEdit,
    key: &'static str,
    label: &'static str,
    hint: &'static str,
    t: Theme,
    on: fn(&mut State) -> &mut TextEdit,
) -> El {
    rune::text_input(m_edit, type_::MONO_CAPTION)
        .key(key)
        .label(label)
        .placeholder(hint, t.text_secondary)
        .single_line()
        .color(t.text)
        .w_full()
        .h(24.0)
        .px(4.0)
        .radius(radius::SM)
        .fill(t.control_off)
        .on_edit(on)
}

/// The export or attach form under a row.
fn form_el(r: &Row, form: Form, m: &Model, t: Theme) -> El {
    let mut c = col().key(format!("recording-{}-form", r.id)).w_full().gap(4.0).pt(2.0);
    match form {
        Form::Export { format, reveal } => {
            let mut formats = row().gap(4.0);
            for f in ExportFormat::ALL.into_iter().filter(|f| f.offered_for(r)) {
                let on = f == format;
                formats = formats.child(
                    row()
                        .key(format!("recording-export-{}", f.id()))
                        .role("button")
                        .label(f.label().to_owned())
                        .checked(on)
                        .h(24.0)
                        .px(8.0)
                        .center_y()
                        .radius(radius::SM)
                        .fill(if on { t.control_off } else { t.control_track })
                        .on_press(move |s: &mut State| s.debug.recordings.set_format(f))
                        .child(text(f.label().to_owned()).font(type_::LABEL).color(t.text)),
                );
            }
            c = c.child(formats);
            if format.has_secrets() {
                c = c.child(
                    row()
                        .key("recording-export-reveal")
                        .role("checkbox")
                        .label("Keep secrets in the file")
                        .checked(reveal)
                        .gap(6.0)
                        .center_y()
                        .on_press(|s: &mut State| s.debug.recordings.toggle_reveal())
                        .child(crate::debug::switch(reveal, t))
                        .child(text("Keep secrets in the file (asks first)".to_owned()).font(type_::LABEL).color(t.text)),
                );
            }
            let note_line = if format.has_secrets() && !reveal {
                "Credential headers, typed text and tokens read [redacted]."
            } else if format.has_secrets() {
                "Secrets are written in the clear."
            } else {
                "The video is never redacted."
            };
            c = c.child(note("recording-export-note", format!("{note_line} Saves to {}", m.export_path), t)).child(icon_button(
                "recording-export-run",
                &icons::EXPORT,
                "Export",
                true,
                t,
                export,
            ));
        }
        Form::Attach => {
            c = c
                .child(field(
                    &m.attach_path,
                    "recording-attach-path",
                    "File or directory to attach",
                    "/path/to/file (or drop one here)",
                    t,
                    |s| &mut s.debug.recordings.attach_path,
                ))
                .child(field(&m.attach_kind, "recording-attach-kind", "Kind", "kind: trace, log, screenshot…", t, |s| {
                    &mut s.debug.recordings.attach_kind
                }))
                .child(icon_button("recording-attach-run", &icons::PLUS, "Attach", true, t, attach));
        }
    }
    c
}

/// The pane's body in the main window.
pub fn body(s: &State, t: Theme) -> El {
    let m = &s.debug.recordings;
    let trailing = vec![icon_button("recordings-refresh", &icons::REFRESH, "Reload", false, t, |s: &mut State| {
        s.actions.push(Action::Debug(DebugAction::Reload))
    })];
    let mut c = col().key("panel-recordings").w_full().gap(6.0).child(header(PaneId::Recordings, trailing, t));
    if let Some(e) = &m.error {
        c = c.child(text(e.clone()).key("recordings-error").font(type_::LABEL).color(tok::accent(2, s.dark)).wrap());
    }
    c = c.child(
        rune::text_input(&m.query, type_::MONO_CAPTION)
            .key("recordings-search")
            .label("Search recordings")
            .placeholder("Search by name, device or reason", t.text_secondary)
            .single_line()
            .color(t.text)
            .w_full()
            .h(24.0)
            .px(4.0)
            .radius(radius::SM)
            .fill(t.control_off)
            .on_edit(|s: &mut State| &mut s.debug.recordings.query),
    );
    if !m.loaded {
        return c.child(note("recordings-loading", "Reading the recordings…".to_owned(), t));
    }
    if m.rows.is_empty() {
        return c.child(note(
            "recordings-empty",
            "No recordings yet. Record a device (the record button on its screen, or `simee record start`) and it lands here.".to_owned(),
            t,
        ));
    }
    let (bytes, pinned) = listing::totals(&m.rows);
    c = c.child(note(
        "recordings-total",
        format!("{} recording{}, {} of video, {pinned} kept", m.rows.len(), if m.rows.len() == 1 { "" } else { "s" }, listing::size(bytes)),
        t,
    ));
    let shown = m.shown();
    if shown.is_empty() {
        return c.child(note("recordings-none", format!("No recording matches “{}”", m.query.text.trim()), t));
    }
    let of = shown.len();
    for (i, r) in shown.into_iter().enumerate() {
        c = c.child(row_el(r, (i + 1, of), m.now_ms, m, s.dark, t));
    }
    c.children(m.menu.as_ref().map(|menu| {
        row_menu::card_for::<State>(
            "recordings-row-menu",
            "Actions for this recording".into(),
            &menu.anchor,
            &menu.items,
            t,
            pick,
            close_menu,
        )
    }))
}

// ----- scenes ----------------------------------------------------------------------------------

/// The fixture list: one of each state a recording shows (running, partial, transcoding, WebM,
/// waiting for the transcode, a failed transcode).
pub fn demo(m: &mut Model) {
    m.listed(&demo_answer());
    m.selected = Some("20261201-110000".into());
}

fn demo_answer() -> Value {
    let line = |id: &str, name: &str, state: &str, started: u64, secs: u64, video: Value, extra: Value| {
        let mut v = json!({"id": id, "device": "emulator-5554", "name": name, "platform": "android", "state": state,
            "origin": {"kind": "manual"}, "keep": true, "label": null, "started_unix_ms": started,
            "span": {"t0_ns": 0, "t1_ns": secs * 1_000_000_000}, "video": video, "markers": 0, "warnings": []});
        for (k, x) in extra.as_object().into_iter().flatten() {
            v[k] = x.clone();
        }
        v
    };
    let vid = |state: &str, bytes: u64| json!({"state": state, "codec": "h264", "width": 1080, "height": 2400, "bytes": bytes});
    let now = now_ms();
    let mut transcoding = vid("transcoding", 48 << 20);
    transcoding["progress"] = json!(0.42);
    json!({"recordings": [
        line("20261201-120000", "Pixel 9", "recording", now - 20_000, 18, vid("segments", 3 << 20), json!({})),
        line("20261201-110000", "Pixel 9", "complete", now - 3_600_000, 95, transcoding, json!({"markers": 3, "label": "Checkout crash"})),
        line("20261201-100000", "iPhone 17 Pro", "complete", now - 7_200_000, 312, vid("webm", 21 << 20),
             json!({"platform": "ios", "device": "A1B2", "keep": false, "origin": {"kind": "ring_save", "reason": "crash seen in the logs"}})),
        line("20261130-230000", "Pixel 9", "partial", now - 90_000_000, 41, vid("segments", 9 << 20),
             json!({"warnings": ["crashed: the process writing it died"], "keep": false})),
        line("20261129-090000", "Pixel Tablet", "complete", now - 3 * 86_400_000, 1201, vid("failed", 160 << 20),
             json!({"warnings": ["transcode_failed: ffmpeg not found"]})),
        line("20261128-090000", "Pixel 9", "complete", now - 4 * 86_400_000, 60, vid("segments", 12 << 20), json!({"keep": false})),
    ]})
}

/// `recordings-delete`: the confirmation sheet before a delete.
pub fn delete_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Recordings, false, true);
    ask_delete(s, "20261201-110000");
}

/// `pane-recordings-empty`: a host with no recordings.
pub fn empty_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Recordings, false, true);
    s.debug.recordings = Model::default();
    s.debug.recordings.listed(&json!({"recordings": []}));
}

/// `recordings-export`: the export form open under a row.
pub fn export_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Recordings, false, true);
    s.debug.recordings.toggle_export("20261201-110000");
}

/// `recordings-attach`: the attach form open under a row.
pub fn attach_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Recordings, false, true);
    s.debug.recordings.toggle_attach("20261201-110000", Some("/tmp/perfetto-trace.pftrace".into()));
    s.debug.recordings.attach_kind = TextEdit::new("trace".to_owned());
}

/// `recordings-rename`: a row's name being edited.
pub fn rename_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Recordings, false, true);
    s.debug.recordings.begin_rename("20261201-110000");
}

/// `recordings-row-menu` (#2021): a recording's menu, right-clicked.
pub fn row_menu_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Recordings, false, true);
    s.debug.recordings.open_menu("20261201-110000");
}

/// `windows-recordings-row-menu`: the same under the Windows look and frame.
pub fn windows_row_menu_scene(s: &mut State) {
    crate::host_look::as_windows(s, row_menu_scene);
}

/// The Recordings pane's headless scenes (#1065).
pub static SCENES: &[crate::Scene] = &[
    ("pane-recordings-empty", empty_scene),
    ("recordings-attach", attach_scene),
    ("recordings-delete", delete_scene),
    ("recordings-export", export_scene),
    ("recordings-rename", rename_scene),
    ("recordings-row-menu", row_menu_scene),
    ("windows-recordings-row-menu", windows_row_menu_scene),
];

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use sim_api::Session;

    use super::*;
    use crate::registry::testing::{info, press, settle, window};

    /// The calls the fake API got, in order; tests that read it take [`SERIAL`] first.
    static CALLS: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());
    static SERIAL: Mutex<()> = Mutex::new(());
    /// What the fake's `recordings` answers.
    static ANSWER: Mutex<Option<Value>> = Mutex::new(None);

    fn fake(_: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        CALLS.lock().expect("calls").push((method.to_owned(), params.clone()));
        match method {
            "recordings" => ANSWER.lock().expect("answer").clone().ok_or_else(|| "no recordings store".to_owned()),
            "recording" if params["reveal"] == json!(true) => Ok(json!({"id": params["id"], "label": "demo in /Users/zelda/x"})),
            "recording" | "recording_delete" | "recording_export" | "recording_attach" => Ok(json!({})),
            other => Err(format!("unexpected {other}")),
        }
    }

    /// [`fake`], but `recording_export` writes the file as the API does: one already at the path is
    /// refused with sim-api's words (`replace: false`; its export tests pin `already exists`).
    fn writing(session: &mut Session, method: &str, params: &Value) -> Result<Value, String> {
        if method != "recording_export" {
            return fake(session, method, params);
        }
        CALLS.lock().expect("calls").push((method.to_owned(), params.clone()));
        let path = std::path::Path::new(params["path"].as_str().unwrap_or_default());
        if params["replace"] == json!(false) && path.symlink_metadata().is_ok() {
            return Err(format!("{} already exists: pick another name, or pass `replace: true`", path.display()));
        }
        std::fs::write(path, "{}").map_err(|e| e.to_string())?;
        Ok(json!({"id": params["id"], "format": params["format"], "path": path, "bytes": 2, "redacted": true}))
    }

    /// An empty directory of this test's own.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("simee-desktop-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn scene(s: &mut State) {
        crate::sidebar::scene(s, PaneId::Recordings, false, true);
    }

    fn texts(rt: &rune::Runtime<State>, key: &str) -> String {
        info(rt, key).and_then(|e| e.text).unwrap_or_default()
    }

    fn pump(s: &mut State) {
        let (start, mut idle) = (Instant::now(), 0);
        while idle < 3 {
            assert!(start.elapsed() < Duration::from_secs(10), "the jobs finished");
            let (changed, _) = s.debug.drain();
            idle = if s.debug.busy == 0 && !changed { idle + 1 } else { 0 };
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A window on the pane with the fake API behind the debug panel's worker.
    fn live(answer: Value) -> rune::Runtime<State> {
        live_with(answer, fake)
    }

    fn live_with(answer: Value, call: crate::debug::Call) -> rune::Runtime<State> {
        *ANSWER.lock().expect("answer") = Some(answer);
        CALLS.lock().expect("calls").clear();
        let mut rt = window(|s| {
            crate::sidebar::scene(s, PaneId::Recordings, false, true);
            s.debug.recordings = Model::default();
        });
        rt.poll = None;
        rt.state.debug.start_with(Arc::new(|| {}), call);
        rt
    }

    fn fixture() -> Value {
        demo_answer()
    }

    #[test]
    fn the_list_shows_each_state_a_recording_can_be_in() {
        let mut rt = window(scene);
        rt.poll = None;
        assert!(info(&rt, "panel-recordings").is_some());
        let facts = |id: &str| texts(&rt, &format!("recording-{id}-facts"));
        assert!(facts("20261201-120000").starts_with("Recording  ·  0:18"), "{}", facts("20261201-120000"));
        assert!(
            facts("20261201-110000").contains("Transcoding 42%") && facts("20261201-110000").contains("1:35"),
            "{}",
            facts("20261201-110000")
        );
        assert!(facts("20261201-100000").ends_with("WebM") && facts("20261201-100000").contains("21.0 MB"));
        assert!(facts("20261130-230000").starts_with("Partial"), "{}", facts("20261130-230000"));
        assert!(facts("20261129-090000").contains("Transcode failed"));
        assert!(facts("20261128-090000").contains("H.264, waiting to transcode"));
        assert_eq!(texts(&rt, "recording-20261201-110000-name"), "Checkout crash", "a label before the device's name");
        assert!(texts(&rt, "recording-20261201-100000-origin").contains("Saved from the ring: crash seen in the logs"));
        assert!(texts(&rt, "recording-20261130-230000-warning-0").contains("the process writing it died"));
        assert!(texts(&rt, "recordings-total").starts_with("6 recordings"), "{}", texts(&rt, "recordings-total"));
    }

    #[test]
    fn the_running_recording_is_first_and_cannot_be_deleted() {
        let mut rt = window(scene);
        rt.poll = None;
        assert_eq!(rt.state.debug.recordings.rows[0].id, "20261201-120000");
        press(&mut rt, "recording-20261201-120000-delete");
        assert!(rt.state.palette.pending.is_none(), "it is still being written: the button is off");
        press(&mut rt, "recording-20261130-230000-delete");
        assert!(rt.state.palette.pending.is_some(), "a crashed one can go, after asking");
    }

    #[test]
    fn pressing_a_row_selects_it_and_open_emits_the_open_action() {
        let mut rt = window(scene);
        rt.poll = None;
        press(&mut rt, "recording-20261201-100000-title");
        assert_eq!(rt.state.debug.recordings.selected.as_deref(), Some("20261201-100000"));
        assert!(rt.state.actions.is_empty(), "one press opens nothing");
        press(&mut rt, "recording-20261201-100000-open");
        assert_eq!(rt.state.actions, [Action::OpenRecording("20261201-100000".into())]);
        // The player doesn't exist yet: the action only selects.
        rt.state.debug.recordings.selected = None;
        for a in std::mem::take(&mut rt.state.actions) {
            if let Action::OpenRecording(id) = a {
                rt.state.debug.recordings.select(&id);
            }
        }
        assert_eq!(rt.state.debug.recordings.selected.as_deref(), Some("20261201-100000"));
    }

    #[test]
    fn a_double_click_on_the_row_opens_it() {
        let mut rt = window(scene);
        rt.poll = None;
        let (x, y) = rt.find("recording-20261201-100000-title").expect("title");
        for _ in 0..2 {
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        }
        settle(&mut rt);
        assert_eq!(rt.state.actions, [Action::OpenRecording("20261201-100000".into())]);
    }

    #[test]
    fn delete_asks_first_and_runs_only_after_a_yes() {
        let mut rt = window(scene);
        rt.poll = None;
        press(&mut rt, "recording-20261201-110000-delete");
        assert!(info(&rt, "tool-confirm-sheet").is_some(), "asked");
        assert!(rt.state.actions.is_empty(), "nothing ran");
        let body = texts(&rt, "tool-confirm-body");
        assert!(body.contains("Checkout crash") && body.contains("1:35"), "{body}");
        press(&mut rt, "tool-confirm-cancel");
        assert!(rt.state.actions.is_empty(), "Cancel deletes nothing");
        press(&mut rt, "recording-20261201-110000-delete");
        press(&mut rt, "tool-confirm-yes");
        assert_eq!(rt.state.actions, [Action::Debug(DebugAction::Recordings(Op::Delete("20261201-110000".into())))]);
    }

    #[test]
    fn a_running_recording_says_why_it_cannot_be_deleted_and_asks_nothing() {
        let mut rt = window(scene);
        rt.poll = None;
        ask_delete(&mut rt.state, "20261201-120000");
        assert!(rt.state.palette.pending.is_none());
        assert!(rt.state.status.as_deref().is_some_and(|s| s.contains("still being recorded")), "{:?}", rt.state.status);
    }

    #[test]
    fn the_calls_go_through_the_debug_workers_api_and_name_no_device() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut rt = live(fixture());
        rt.state.debug.perform("A", DebugAction::Showing(Some(PaneId::Recordings)));
        pump(&mut rt.state);
        assert_eq!(rt.state.debug.recordings.rows.len(), 6, "listed");
        for op in [
            Op::Keep("20261128-090000".into(), true),
            Op::Rename("20261128-090000".into(), "  Old run ".into()),
            Op::Delete("20261130-230000".into()),
        ] {
            rt.state.debug.perform("A", DebugAction::Recordings(op));
            pump(&mut rt.state);
        }
        let calls = CALLS.lock().expect("calls").clone();
        let methods: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(
            methods,
            ["recordings", "recording", "recordings", "recording", "recordings", "recording_delete", "recordings"],
            "each change is followed by a fresh listing"
        );
        assert_eq!(calls[1].1, json!({"id": "20261128-090000", "keep": true}));
        assert_eq!(calls[3].1, json!({"id": "20261128-090000", "label": "  Old run "}));
        assert_eq!(calls[5].1, json!({"id": "20261130-230000"}));
        assert!(calls.iter().all(|(_, p)| p.get("device").is_none()), "the list is the host's: {calls:?}");
    }

    #[test]
    fn it_lists_with_no_device_on_the_stage() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut rt = live(fixture());
        rt.state.debug.set_pane(Some(PaneId::Recordings));
        rt.state.debug.load_host();
        pump(&mut rt.state);
        assert_eq!(rt.state.debug.recordings.rows.len(), 6, "an answer is applied with no device aimed");
        // The window opened Recordings as a page in the stage's place (#1372): with it still open,
        // another pane leaves the page reading.
        assert_eq!(rt.state.debug.page, Some(PaneId::Recordings), "the scene's page");
        rt.state.debug.set_pane(Some(PaneId::Logs));
        let count = || CALLS.lock().expect("calls").len();
        let before = count();
        rt.state.debug.load_host();
        pump(&mut rt.state);
        assert_eq!(count(), before + 1, "the open page reads once");
        // Count only after the worker drains: a call still queued would pass by timing alone.
        rt.state.debug.set_page(None);
        let before = count();
        rt.state.debug.load_host();
        pump(&mut rt.state);
        assert_eq!(count(), before, "another pane, and no page, reads no recordings");
    }

    #[test]
    fn a_failed_listing_says_so_and_keeps_the_rows() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut rt = live(fixture());
        rt.state.debug.perform("A", DebugAction::Showing(Some(PaneId::Recordings)));
        pump(&mut rt.state);
        *ANSWER.lock().expect("answer") = None;
        rt.update(|s, _| {
            s.debug.perform("A", DebugAction::Reload);
            pump(s);
        });
        assert_eq!(rt.state.debug.recordings.error.as_deref(), Some("no recordings store"));
        assert_eq!(rt.state.debug.recordings.rows.len(), 6, "what was listed stays");
        settle(&mut rt);
        assert!(info(&rt, "recordings-error").is_some());
    }

    #[test]
    fn rename_edits_in_place_and_sends_the_trimmed_name() {
        let mut rt = window(scene);
        rt.poll = None;
        press(&mut rt, "recording-20261128-090000-rename");
        assert!(info(&rt, "recording-rename").is_some(), "a field in the row");
        assert_eq!(rt.state.debug.recordings.rename.text, "", "an unnamed recording starts empty");
        rt.state.debug.recordings.rename = TextEdit::new("  bug 1234 ");
        press(&mut rt, "recording-rename-save");
        assert_eq!(rt.state.actions, [Action::Debug(DebugAction::Recordings(Op::Rename("20261128-090000".into(), "bug 1234".into())))]);
        assert!(rt.state.debug.recordings.editing.is_none());
        press(&mut rt, "recording-20261201-110000-rename");
        assert_eq!(rt.state.debug.recordings.rename.text, "Checkout crash", "a named one starts with its name");
        press(&mut rt, "recording-rename-cancel");
        assert!(rt.state.debug.recordings.editing.is_none() && info(&rt, "recording-rename").is_none());
        assert_eq!(rt.state.actions.len(), 1, "Cancel sends nothing");
        press(&mut rt, "recording-20261201-110000-rename");
        press(&mut rt, "recording-rename-save");
        assert!(rt.state.debug.recordings.editing.is_none());
        assert_eq!(rt.state.actions.len(), 1, "nor does Save with the name as it was");
    }

    #[test]
    fn keep_toggles_the_pin() {
        let mut rt = window(scene);
        rt.poll = None;
        press(&mut rt, "recording-20261128-090000-keep");
        press(&mut rt, "recording-20261201-110000-keep");
        assert_eq!(
            rt.state.actions,
            [
                Action::Debug(DebugAction::Recordings(Op::Keep("20261128-090000".into(), true))),
                Action::Debug(DebugAction::Recordings(Op::Keep("20261201-110000".into(), false))),
            ],
            "an unpinned one pins, a pinned one unpins"
        );
    }

    #[test]
    fn the_search_narrows_the_list_and_says_when_nothing_matches() {
        let mut rt = window(scene);
        rt.poll = None;
        rt.update(|s, _| s.debug.recordings.query = TextEdit::new("checkout"));
        settle(&mut rt);
        assert!(info(&rt, "recording-20261201-110000").is_some() && info(&rt, "recording-20261201-100000").is_none());
        rt.update(|s, _| s.debug.recordings.query = TextEdit::new("nope"));
        settle(&mut rt);
        assert!(texts(&rt, "recordings-none").contains("nope"));
    }

    #[test]
    fn empty_and_loading_say_what_they_are() {
        let mut rt = window(|s| {
            scene(s);
            s.debug.recordings = Model::default();
        });
        rt.poll = None;
        assert!(info(&rt, "recordings-loading").is_some());
        rt.update(|s, _| s.debug.recordings.listed(&json!({"recordings": []})));
        settle(&mut rt);
        assert!(texts(&rt, "recordings-empty").contains("No recordings yet"));
    }

    #[test]
    fn it_reads_again_only_while_something_is_moving() {
        let mut m = Model::default();
        assert_eq!(m.due(0.0, true), None, "nothing listed, nothing moving");
        demo(&mut m);
        assert_eq!(m.due(10.0, false), Some((false, 0.5)), "a job out: look again soon, ask for nothing");
        assert_eq!(m.due(10.0, true), Some((false, INTERVAL)), "the first look schedules");
        assert_eq!(m.due(11.0, true), Some((false, 1.0)));
        assert_eq!(m.due(12.0, true), Some((true, INTERVAL)), "due");
        m.listed(&json!({"recordings": [{"id": "a", "state": "complete", "video": {"state": "webm"}}]}));
        assert_eq!(m.due(14.0, true), None, "everything settled: no more reads");
    }

    #[test]
    fn a_deleted_row_leaves_the_list_and_the_selection_at_once() {
        let mut m = Model::default();
        demo(&mut m);
        assert_eq!(m.selected.as_deref(), Some("20261201-110000"));
        m.did(&Op::Delete("20261201-110000".into()));
        assert!(m.row("20261201-110000").is_none() && m.selected.is_none());
        m.begin_rename("20261128-090000");
        m.listed(&json!({"recordings": []}));
        assert!(m.editing.is_none(), "a rename of a row that is gone ends");
    }

    #[test]
    fn the_calls_are_the_documented_methods() {
        assert_eq!(Op::Delete("a".into()).call().1, "recording_delete");
        assert_eq!(Op::Keep("a".into(), false).call().2, json!({"id": "a", "keep": false}));
        assert_eq!(Op::Rename("a".into(), String::new()).call().2, json!({"id": "a", "label": ""}), "empty clears the name");
    }

    #[test]
    fn export_offers_the_formats_a_recording_can_write_and_redacts_by_default() {
        let mut rt = window(scene);
        rt.poll = None;
        press(&mut rt, "recording-20261201-110000-export");
        assert!(info(&rt, "recording-export-har").is_some() && info(&rt, "recording-export-perfetto").is_some());
        assert!(info(&rt, "recording-export-webm").is_none(), "its video is still transcoding");
        press(&mut rt, "recording-export-perfetto");
        assert!(texts(&rt, "recording-export-note").contains("[redacted]"), "{}", texts(&rt, "recording-export-note"));
        press(&mut rt, "recording-export-run");
        let [Action::Debug(DebugAction::Recordings(op))] = &rt.state.actions[..] else { panic!("one export: {:?}", rt.state.actions) };
        let (label, method, params) = op.call();
        assert_eq!((label, method), (EXPORT_LABEL, "recording_export"));
        assert_eq!(params["replace"], false);
        assert_eq!(params["format"], "perfetto");
        assert!(params["path"].as_str().is_some_and(|p| p.ends_with("simee-recording-20261201-110000.pftrace")), "{params}");
        assert!(params.get("reveal").is_none(), "no secrets unless asked");
        assert!(rt.state.palette.pending.is_none());
    }

    #[test]
    fn a_finished_webm_exports_as_webm_and_a_live_take_not_at_all() {
        let mut rt = window(scene);
        rt.poll = None;
        press(&mut rt, "recording-20261201-100000-export");
        assert!(info(&rt, "recording-export-webm").is_some());
        press(&mut rt, "recording-export-webm");
        assert!(info(&rt, "recording-export-reveal").is_none(), "the video has no secrets to keep");
        assert!(texts(&rt, "recording-export-note").contains("never redacted"));
        press(&mut rt, "recording-20261201-120000-export");
        assert!(
            rt.state.debug.recordings.form.as_ref().is_some_and(|(id, _)| id == "20261201-100000"),
            "a take being written has no export"
        );
    }

    #[test]
    fn keeping_secrets_in_an_export_asks_first() {
        let mut rt = window(scene);
        rt.poll = None;
        press(&mut rt, "recording-20261201-110000-export");
        press(&mut rt, "recording-export-reveal");
        press(&mut rt, "recording-export-run");
        assert!(rt.state.actions.is_empty(), "nothing is written before the answer");
        let tool = rt.state.palette.pending.clone().expect("the confirmation");
        assert!(tool.destructive && tool.about.contains("unredacted"));
        let Does::Act(Action::Debug(DebugAction::Recordings(op))) = &tool.does else { panic!("{:?}", tool.does) };
        assert_eq!(op.call().2["reveal"], true);
    }

    #[test]
    fn attach_needs_a_path_and_a_kind_and_sends_both() {
        let mut rt = window(scene);
        rt.poll = None;
        press(&mut rt, "recording-20261201-110000-attach");
        assert_eq!(rt.state.debug.recordings.attach_kind.text, "file");
        press(&mut rt, "recording-attach-run");
        assert!(
            rt.state.actions.is_empty() && rt.state.status.as_deref().is_some_and(|s| s.contains("which file")),
            "{:?}",
            rt.state.status
        );
        rt.update(|s, _| {
            s.debug.recordings.attach_path = TextEdit::new("  /tmp/trace.pftrace ");
            s.debug.recordings.attach_kind = TextEdit::new("Trace!");
        });
        press(&mut rt, "recording-attach-run");
        assert!(rt.state.actions.is_empty() && rt.state.status.as_deref().is_some_and(|s| s.contains("lowercase")));
        rt.update(|s, _| s.debug.recordings.attach_kind = TextEdit::new("trace"));
        press(&mut rt, "recording-attach-run");
        let [Action::Debug(DebugAction::Recordings(op))] = &rt.state.actions[..] else { panic!("{:?}", rt.state.actions) };
        assert_eq!(op.call().1, "recording_attach");
        assert_eq!(op.call().2, json!({"id": "20261201-110000", "path": "/tmp/trace.pftrace", "kind": "trace"}));
    }

    #[test]
    fn a_dropped_file_fills_the_attach_form_and_the_forms_close_when_done() {
        let mut m = Model::default();
        demo(&mut m);
        m.toggle_attach("20261128-090000", Some("/tmp/a.log".into()));
        assert_eq!(m.attach_path.text, "/tmp/a.log");
        assert_eq!(m.selected.as_deref(), Some("20261128-090000"));
        m.toggle_attach("20261128-090000", Some("/tmp/b.log".into()));
        assert_eq!(m.attach_path.text, "/tmp/b.log", "a second drop replaces the path and keeps the form open");
        m.toggle_attach("20261128-090000", None);
        assert!(m.form.is_none(), "pressing Attach again closes it");
        m.toggle_export("20261128-090000");
        m.did(&Op::Export { id: "x".into(), format: ExportFormat::Har, reveal: false, path: String::new() });
        assert!(m.form.is_none(), "an export in flight closes its form");
        m.toggle_export("20261128-090000");
        m.listed(&json!({"recordings": []}));
        assert!(m.form.is_none(), "a form of a row that is gone closes");
        assert!(kind_ok("ui_updates") && kind_ok("heap-dump") && !kind_ok("") && !kind_ok("Trace") && !kind_ok("a b"));
    }

    #[test]
    fn export_and_attach_go_through_the_api_without_a_device() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut rt = live(fixture());
        rt.state.debug.load_host();
        pump(&mut rt.state);
        CALLS.lock().expect("calls").clear();
        rt.state.debug.recordings_do(Op::Attach { id: "a".into(), path: "/tmp/x".into(), kind: "log".into() });
        rt.state.debug.recordings_do(Op::Export { id: "a".into(), format: ExportFormat::Har, reveal: false, path: "/tmp/a.har".into() });
        pump(&mut rt.state);
        let calls = CALLS.lock().expect("calls").iter().map(|(m, _)| m.clone()).collect::<Vec<_>>();
        assert_eq!(calls, ["recording_attach", "recordings", "recording_export", "recordings"]);
    }

    #[test]
    fn the_palette_finds_a_recording_by_name_and_opens_it() {
        let mut rt = window(scene);
        rt.poll = None;
        rt.update(|s, _| {
            s.palette.query = TextEdit::new("checkout");
        });
        let found = crate::palette::items(&rt.state);
        let item = found.iter().find(|i| i.key == "palette-recording:20261201-110000").expect("the named recording");
        assert_eq!((item.label.as_str(), item.hint.as_str()), ("Checkout crash", "Recording"));
        let item = item.clone();
        crate::palette::run(&mut rt.state, &item, false);
        assert!(rt.state.actions.contains(&Action::OpenRecording("20261201-110000".into())));
        assert_eq!(rt.state.debug.recordings.selected.as_deref(), Some("20261201-110000"));
    }

    #[test]
    fn the_empty_scene_says_how_to_make_a_recording() {
        let mut rt = window(empty_scene);
        rt.poll = None;
        assert!(texts(&rt, "recordings-empty").contains("No recordings yet"));
        assert!(info(&rt, "recordings-search").is_some(), "the search stays");
    }

    /// Settles the window, its poll draining the worker, until `done` holds.
    fn until(rt: &mut rune::Runtime<State>, what: &str, done: impl Fn(&State) -> bool) {
        let start = Instant::now();
        while !(done(&rt.state) && rt.state.debug.busy == 0) {
            let calls: Vec<String> = CALLS.lock().expect("calls").iter().map(|(m, _)| m.clone()).collect();
            assert!(start.elapsed() < Duration::from_secs(10), "{what}: status {:?}, calls {calls:?}", rt.state.status);
            settle(rt);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn exporting_twice_from_the_pane_writes_two_files_the_second_named_2() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("export-twice");
        let mut rt = live_with(fixture(), writing);
        rt.poll = Some(crate::poll);
        rt.update(|s, _| s.debug.recordings.export_dir = Some(dir.clone()));
        rt.state.debug.load_host();
        until(&mut rt, "listed", |s| s.debug.recordings.rows.len() == 6);
        let first = dir.join("simee-recording-20261201-110000.har");
        let second = dir.join("simee-recording-20261201-110000-2.har");
        for (n, want) in [(1, &first), (2, &second)] {
            press(&mut rt, "recording-20261201-110000-export");
            press(&mut rt, "recording-export-har");
            let note = texts(&rt, "recording-export-note");
            assert!(note.ends_with(&format!("Saves to {}", want.display())), "export {n}: the form names the file it writes: {note}");
            press(&mut rt, "recording-export-run");
            let saved = format!("export recording: saved {}", want.display());
            until(&mut rt, "exported", |s| s.status.as_deref() == Some(saved.as_str()));
        }
        let mut files: Vec<_> = std::fs::read_dir(&dir).expect("dir").map(|e| e.expect("entry").path()).collect();
        files.sort();
        assert_eq!(files, [second.clone(), first.clone()], "the first export is never overwritten");
        let exports: Vec<Value> =
            CALLS.lock().expect("calls").iter().filter(|(m, _)| m == "recording_export").map(|(_, p)| p["path"].clone()).collect();
        assert_eq!(exports, [json!(first), json!(second)], "the second asks for the -2 name it showed, first try");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_name_taken_after_the_form_opened_still_gets_the_next_one() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("export-race");
        let mut rt = live_with(fixture(), writing);
        rt.poll = Some(crate::poll);
        rt.update(|s, _| s.debug.recordings.export_dir = Some(dir.clone()));
        rt.state.debug.load_host();
        until(&mut rt, "listed", |s| s.debug.recordings.rows.len() == 6);
        press(&mut rt, "recording-20261201-110000-export");
        press(&mut rt, "recording-export-har");
        // Another export takes the name the form shows before this one runs.
        std::fs::write(dir.join("simee-recording-20261201-110000.har"), "theirs").expect("taken");
        press(&mut rt, "recording-export-run");
        let saved = format!("export recording: saved {}", dir.join("simee-recording-20261201-110000-2.har").display());
        until(&mut rt, "exported", |s| s.status.as_deref() == Some(saved.as_str()));
        assert_eq!(std::fs::read_to_string(dir.join("simee-recording-20261201-110000.har")).expect("theirs"), "theirs");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_export_path_is_the_first_name_nothing_is_at() {
        let dir = scratch("export-path");
        let at = |n: &str| dir.join(n).to_string_lossy().into_owned();
        assert_eq!(export_path(&dir, "r1", ExportFormat::Har), at("simee-recording-r1.har"));
        std::fs::write(dir.join("simee-recording-r1.har"), "").expect("taken");
        std::fs::write(dir.join("simee-recording-r1-2.har"), "").expect("taken");
        assert_eq!(export_path(&dir, "r1", ExportFormat::Har), at("simee-recording-r1-3.har"));
        assert_eq!(export_path(&dir, "r1", ExportFormat::Perfetto), at("simee-recording-r1.pftrace"), "per format");
        for n in 3..=MAX_SUFFIX {
            std::fs::write(suffixed(&at("simee-recording-r1.har"), n), "").expect("taken");
        }
        assert_eq!(export_path(&dir, "r1", ExportFormat::Har), at("simee-recording-r1.har"), "all taken: the API says so");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fake `recording_export` over a set of taken paths: refuses one as the API does.
    fn exporting(taken: &[&str]) -> (std::cell::RefCell<Vec<String>>, std::cell::RefCell<Vec<String>>) {
        (std::cell::RefCell::new(taken.iter().map(|s| (*s).to_owned()).collect()), std::cell::RefCell::new(Vec::new()))
    }

    fn export_to(files: &(std::cell::RefCell<Vec<String>>, std::cell::RefCell<Vec<String>>), path: &str) -> Result<Value, String> {
        let op = Op::Export { id: "r1".into(), format: ExportFormat::Har, reveal: false, path: path.into() };
        let (_, method, params) = op.call();
        call(
            &mut |p: &Value| {
                let at = p["path"].as_str().unwrap_or_default().to_owned();
                files.1.borrow_mut().push(at.clone());
                assert_eq!(p["replace"], false, "an export never asks to replace");
                if files.0.borrow().contains(&at) {
                    return Err(format!("{at} already exists: pick another name, or pass `replace: true`"));
                }
                files.0.borrow_mut().push(at.clone());
                Ok(json!({"path": at}))
            },
            method,
            &params,
        )
    }

    #[test]
    fn two_exports_to_the_same_name_both_succeed_with_different_files() {
        let files = exporting(&[]);
        let a = export_to(&files, "/d/simee-recording-r1.har").expect("first");
        let b = export_to(&files, "/d/simee-recording-r1.har").expect("second");
        let c = export_to(&files, "/d/simee-recording-r1.har").expect("third");
        assert_eq!(
            [&a, &b, &c].map(|v| v["path"].as_str().unwrap_or_default().to_owned()),
            ["/d/simee-recording-r1.har", "/d/simee-recording-r1-2.har", "/d/simee-recording-r1-3.har"]
        );
    }

    #[test]
    fn the_retry_is_bounded_and_only_for_a_taken_name() {
        let taken: Vec<String> = std::iter::once("/d/x.har".to_owned()).chain((2..=MAX_SUFFIX).map(|n| suffixed("/d/x.har", n))).collect();
        let files = exporting(&taken.iter().map(String::as_str).collect::<Vec<_>>());
        let e = export_to(&files, "/d/x.har").unwrap_err();
        assert!(e.contains("all taken") && files.1.borrow().len() == MAX_SUFFIX as usize, "{e}");
        let other = call(
            &mut |_| Err("recording is still being recorded".into()),
            "recording_export",
            &json!({"path": "/d/y.har", "replace": false}),
        );
        assert_eq!(other.unwrap_err(), "recording is still being recorded", "other refusals stop at once");
        let plain = call(&mut |p| Ok(p.clone()), "recording_attach", &json!({"path": "/d/y"}));
        assert_eq!(plain.expect("through"), json!({"path": "/d/y"}));
    }

    #[test]
    fn suffixes_go_before_the_extension_of_the_file_name_only() {
        assert_eq!(suffixed("/a.b/x.har", 2), "/a.b/x-2.har");
        assert_eq!(suffixed("/a.b/x", 3), "/a.b/x-3");
        assert_eq!(suffixed("x.webm", 9), "x-9.webm");
    }

    // ----- the row menu (#2021) -----------------------------------------------------------------

    use crate::registry::testing as t;

    const MENU: &str = "recordings-row-menu";
    const ID: &str = "20261201-110000";

    fn menu_target(rt: &rune::Runtime<State>) -> Option<String> {
        rt.state.debug.recordings.menu.as_ref().map(|m| m.target.clone())
    }

    #[test]
    fn a_right_click_opens_the_recordings_menu() {
        let mut rt = window(scene);
        rt.poll = None;
        assert!(info(&rt, MENU).is_none());
        t::right_click(&mut rt, &format!("recording-{ID}-title"));
        assert_eq!(menu_target(&rt).as_deref(), Some(ID));
        for item in ["open", "rename", "export", "delete"] {
            assert!(info(&rt, &format!("{MENU}-{item}")).is_some(), "{item}");
        }
    }

    /// Shift+F10 and the Menu key open the focused row's menu, as a right click does.
    #[test]
    fn shift_f10_and_the_menu_key_open_a_focused_rows_menu() {
        let mut rt = window(scene);
        rt.poll = None;
        press(&mut rt, "recording-20261201-100000-title");
        assert_eq!(menu_target(&rt), None, "a plain press opens nothing");
        t::chord(&mut rt, rune::Key::Function(10), true, false);
        assert_eq!(menu_target(&rt).as_deref(), Some("20261201-100000"), "Shift+F10");
        t::key(&mut rt, rune::Key::Escape);
        assert_eq!(menu_target(&rt), None, "Escape closes it");
        press(&mut rt, "recording-20261201-100000-title");
        t::key(&mut rt, rune::Key::ContextMenu);
        assert_eq!(menu_target(&rt).as_deref(), Some("20261201-100000"), "the Menu key");
    }

    #[test]
    fn open_selects_and_emits_the_open_action() {
        let mut rt = window(scene);
        rt.poll = None;
        t::right_click(&mut rt, "recording-20261201-100000-title");
        press(&mut rt, &format!("{MENU}-open"));
        assert_eq!(rt.state.actions, [Action::OpenRecording("20261201-100000".into())]);
        assert_eq!(menu_target(&rt), None, "a pick closes the menu");
    }

    /// A name listed with `~` is edited as it was recorded.
    #[test]
    fn a_name_with_a_home_directory_is_renamed_from_the_recorded_one() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut list = fixture();
        list["recordings"][1]["label"] = json!("demo in ~/x");
        let id = list["recordings"][1]["id"].as_str().expect("id").to_owned();
        let mut rt = live(list);
        rt.update(|s, _| {
            s.debug.perform("A", DebugAction::Showing(Some(PaneId::Recordings)));
            pump(s);
        });
        settle(&mut rt);
        CALLS.lock().expect("calls").clear();
        let open = |rt: &mut rune::Runtime<State>| {
            press(rt, &format!("recording-{id}-rename"));
            rt.update(|s, _| pump(s));
            settle(rt);
            assert_eq!(rt.state.debug.recordings.rename.text, "demo in /Users/zelda/x");
        };
        open(&mut rt);
        assert_eq!(CALLS.lock().expect("calls")[0], ("recording".to_owned(), json!({"id": id, "reveal": true})));
        press(&mut rt, "recording-rename-save");
        assert!(rt.state.actions.is_empty(), "as it was: nothing is sent");
        open(&mut rt);
        rt.state.debug.recordings.rename = TextEdit::new("demo in /Users/zelda/x, again");
        press(&mut rt, "recording-rename-save");
        assert_eq!(rt.state.actions, [Action::Debug(DebugAction::Recordings(Op::Rename(id, "demo in /Users/zelda/x, again".into())))]);
    }

    /// Rename turns the row's name into its field; Return sends the trimmed name through the API.
    #[test]
    fn rename_edits_in_place_and_reaches_the_api() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut rt = live(fixture());
        rt.update(|s, _| {
            s.debug.perform("A", DebugAction::Showing(Some(PaneId::Recordings)));
            pump(s);
        });
        settle(&mut rt);
        t::right_click(&mut rt, "recording-20261128-090000-title");
        t::typed(&mut rt, "r");
        assert_eq!(rt.state.debug.recordings.editing.as_deref(), Some("20261128-090000"));
        assert!(info(&rt, "recording-rename").is_some(), "the field is in the row");
        rt.state.debug.recordings.rename = TextEdit::new("  bug 1234 ");
        press(&mut rt, "recording-rename-save");
        let [Action::Debug(DebugAction::Recordings(op))] = &rt.state.actions[..] else { panic!("{:?}", rt.state.actions) };
        let op = op.clone();
        CALLS.lock().expect("calls").clear();
        rt.state.debug.perform("A", DebugAction::Recordings(op));
        pump(&mut rt.state);
        let calls = CALLS.lock().expect("calls").clone();
        assert_eq!(calls[0], ("recording".to_owned(), json!({"id": "20261128-090000", "label": "bug 1234"})));
    }

    /// Export opens the export form under the row (and not twice: a second Export keeps it open);
    /// its Export button writes through the API, redacted.
    #[test]
    fn export_opens_the_form_and_reaches_the_api() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut rt = live(fixture());
        rt.update(|s, _| {
            s.debug.perform("A", DebugAction::Showing(Some(PaneId::Recordings)));
            pump(s);
        });
        settle(&mut rt);
        t::right_click(&mut rt, &format!("recording-{ID}-title"));
        press(&mut rt, &format!("{MENU}-export"));
        assert!(rt.state.debug.recordings.form.as_ref().is_some_and(|(id, f)| id == ID && matches!(f, Form::Export { .. })));
        t::right_click(&mut rt, &format!("recording-{ID}-title"));
        press(&mut rt, &format!("{MENU}-export"));
        assert!(rt.state.debug.recordings.form.is_some(), "the menu opens the form, it doesn't toggle it");
        press(&mut rt, "recording-export-run");
        let [Action::Debug(DebugAction::Recordings(op))] = &rt.state.actions[..] else { panic!("{:?}", rt.state.actions) };
        let op = op.clone();
        CALLS.lock().expect("calls").clear();
        rt.state.debug.perform("A", DebugAction::Recordings(op));
        pump(&mut rt.state);
        let calls = CALLS.lock().expect("calls").clone();
        assert_eq!(calls[0].0, "recording_export");
        assert_eq!(calls[0].1["id"], ID);
        assert!(calls[0].1.get("reveal").is_none(), "no secrets unless asked");
    }

    /// Delete asks first, in the host's button order; only a Yes reaches the API, and it names no device.
    #[test]
    fn delete_asks_first_and_only_a_yes_reaches_the_api() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut rt = live(fixture());
        rt.update(|s, _| {
            s.debug.perform("A", DebugAction::Showing(Some(PaneId::Recordings)));
            pump(s);
        });
        settle(&mut rt);
        t::right_click(&mut rt, "recording-20261130-230000-title");
        press(&mut rt, &format!("{MENU}-delete"));
        assert!(rt.state.palette.pending.is_some(), "asked");
        assert!(rt.state.actions.is_empty(), "nothing sent yet");
        assert_eq!(rt.state.debug.recordings.rows.len(), 6);
        press(&mut rt, "tool-confirm-cancel");
        assert!(rt.state.actions.is_empty(), "Cancel sends nothing");
        t::right_click(&mut rt, "recording-20261130-230000-title");
        press(&mut rt, &format!("{MENU}-delete"));
        press(&mut rt, "tool-confirm-yes");
        let [Action::Debug(DebugAction::Recordings(op))] = &rt.state.actions[..] else { panic!("{:?}", rt.state.actions) };
        assert_eq!(*op, Op::Delete("20261130-230000".into()));
        let op = op.clone();
        CALLS.lock().expect("calls").clear();
        rt.state.debug.perform("A", DebugAction::Recordings(op));
        pump(&mut rt.state);
        let calls = CALLS.lock().expect("calls").clone();
        assert_eq!(calls[0], ("recording_delete".to_owned(), json!({"id": "20261130-230000"})));
    }

    /// A take still being written can be opened and renamed, but not exported or deleted, and the
    /// menu says why; a press on a dimmed item does nothing.
    #[test]
    fn a_running_recording_cannot_be_exported_or_deleted() {
        let mut rt = window(scene);
        rt.poll = None;
        t::right_click(&mut rt, "recording-20261201-120000-title");
        let items = rt.state.debug.recordings.menu.as_ref().expect("open").items.clone();
        let why = |id: &str| items.iter().find(|i| i.id == id).and_then(|i| i.why.clone());
        assert_eq!((why("open"), why("rename")), (None, None));
        assert!(why("delete").is_some_and(|w| w.contains("still being recorded")), "{:?}", why("delete"));
        assert!(why("export").is_some_and(|w| w.contains("can't be exported")), "{:?}", why("export"));
        press(&mut rt, &format!("{MENU}-delete"));
        assert!(rt.state.palette.pending.is_none(), "dimmed: nothing asked");
        assert!(crate::device_menu::row_menu::letters_distinct(&items));
    }
}
