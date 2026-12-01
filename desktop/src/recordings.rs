//! The Recordings pane (#1065, part of #1031): every recording on this host, newest first, with
//! what each one is, how long and how big, and where its video is (waiting for the transcode,
//! transcoding, WebM, failed). You can open one, keep it (pin it against the quota's pruning),
//! rename it and delete it. The same `recordings`, `recording` and `recording_delete` methods the
//! CLI and MCP use, on the debug panel's API worker ([`crate::debug`]); the pure part (order,
//! words, sizes) is [`sim_core::recording::listing`].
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
use sim_core::recording::listing::{self, Row};

use crate::debug::{DebugAction, icon_button};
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
}

impl Op {
    /// What the status line calls it, the API method and its parameters.
    pub fn call(&self) -> (&'static str, &'static str, Value) {
        match self {
            Op::Delete(id) => ("delete recording", "recording_delete", json!({"id": id})),
            Op::Keep(id, keep) => (if *keep { "keep recording" } else { "unpin recording" }, "recording", json!({"id": id, "keep": keep})),
            Op::Rename(id, label) => ("rename recording", "recording", json!({"id": id, "label": label})),
        }
    }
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
    /// The search box.
    pub query: TextEdit,
    /// Unix milliseconds at the last listing: "3 min ago" counts from here.
    pub now_ms: u64,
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

    /// Starts renaming `id`, the field holding its name now.
    pub fn begin_rename(&mut self, id: &str) {
        let current = self.row(id).filter(|r| r.is_named()).map(|r| r.title().to_owned()).unwrap_or_default();
        self.rename = TextEdit::new(current);
        self.editing = Some(id.to_owned());
        self.select(id);
    }

    /// The rename the field says, ending the edit: `None` when nothing is being renamed.
    pub fn commit_rename(&mut self) -> Option<Op> {
        let id = self.editing.take()?;
        Some(Op::Rename(id, self.rename.text.trim().to_owned()))
    }

    pub fn cancel_rename(&mut self) {
        self.editing = None;
    }

    /// What a change leaves behind in the pane (the listing follows it).
    pub fn did(&mut self, op: &Op) {
        if let Op::Delete(id) = op {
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

fn commit(s: &mut State) {
    if let Some(op) = s.debug.recordings.commit_rename() {
        s.actions.push(Action::Debug(DebugAction::Recordings(op)));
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

fn row_el(r: &Row, selected: bool, editing: bool, now_ms: u64, m: &Model, dark: bool, t: Theme) -> El {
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
        let pressed = id.clone();
        head = head
            .child(
                row()
                    .key(key("title"))
                    .role("option")
                    .label(r.title().to_owned())
                    .checked(selected)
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
    let (open_id, keep_id, rename_id, delete_id) = (id.clone(), id.clone(), id.clone(), id);
    let on = r.keep;
    let delete = icon_button(key("delete"), &icons::TRASH, "Delete…", false, t, move |s: &mut State| ask_delete(s, &delete_id));
    c.child(
        row()
            .gap(4.0)
            .child(icon_button(key("open"), &icons::PLAY, "Open", false, t, move |s: &mut State| open(s, &open_id)))
            .child(icon_button(key("keep"), &icons::STAR, if on { "Unpin" } else { "Keep" }, true, t, move |s: &mut State| {
                keep(s, &keep_id, !on)
            }))
            .child(icon_button(key("rename"), &icons::PEN, "Rename", false, t, move |s: &mut State| {
                s.debug.recordings.begin_rename(&rename_id)
            }))
            .child(if r.can_delete() { delete } else { delete.disabled(true) }),
    )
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
    for r in shown {
        let selected = m.selected.as_deref() == Some(r.id.as_str());
        c = c.child(row_el(r, selected, m.editing.as_deref() == Some(r.id.as_str()), m.now_ms, m, s.dark, t));
    }
    c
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

/// `recordings-rename`: a row's name being edited.
pub fn rename_scene(s: &mut State) {
    crate::sidebar::scene(s, PaneId::Recordings, false, true);
    s.debug.recordings.begin_rename("20261201-110000");
}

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
            "recording" | "recording_delete" => Ok(json!({})),
            other => Err(format!("unexpected {other}")),
        }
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
        *ANSWER.lock().expect("answer") = Some(answer);
        CALLS.lock().expect("calls").clear();
        let mut rt = window(|s| {
            crate::sidebar::scene(s, PaneId::Recordings, false, true);
            s.debug.recordings = Model::default();
        });
        rt.poll = None;
        rt.state.debug.start_with(Arc::new(|| {}), fake);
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
        rt.state.debug.set_pane(Some(PaneId::Logs));
        let before = CALLS.lock().expect("calls").len();
        rt.state.debug.load_host();
        assert_eq!(CALLS.lock().expect("calls").len(), before, "another pane reads no recordings");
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
}
