//! The command palette (#279): ⌘⇧P (or the Tools pane's search button) opens a field over the
//! window that finds a tool, a pane, a Tools pane section or a device by name, and runs it with
//! Return. It is the same on iOS and Android: the tools are the device's
//! ([`crate::registry::Registry`]), the panes are the registered ones, and the devices are the
//! list's.
//!
//! The query matches fuzzily ([`sim_core::fuzzy`], as the device list's search does) on the name,
//! what it does, its id and where it lives (its section or pane), so "bio enroll" finds
//! Biometrics → Enroll and "net 3g" the 3G preset. With nothing typed it lists the pinned tools,
//! then the panes, the sections and the tools. ↑ and ↓ move, Return runs, ⌥Return pins or unpins
//! a tool, Escape closes. A tool that destroys something asks first, from here as from its pin or
//! its place in the pane ([`confirm`]): Cancel is focused, Escape cancels.
//!
//! ⌘K stays the device list's search (#565); ⌘⇧P is this.

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, El, Icon, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, icon, row, text};
use sim_core::fuzzy::{self, Field};
use sim_core::platform::Platform;

use crate::panes::Cause;
use crate::registry::{self, Context, Registry, SectionId};
use crate::sidebar::PaneId;
use crate::tools::{self, Tool};
use crate::{State, icons};

/// Its chord, as the Tools pane's button shows it: ⌘⇧P, Ctrl+Shift+P on Windows.
pub const SHORTCUT: crate::shortcut_label::Shortcut = crate::shortcut_label::PALETTE;

/// The field's key.
pub const INPUT_KEY: &str = "palette-input";

/// Rows listed at most: the best matches, so a long method table stays quick to draw.
pub const MAX_ROWS: usize = 60;

/// A row's height, and the list's at most.
const ROW_H: f32 = 36.0;
const ROWS_H: f32 = 400.0;

/// The palette, and the confirmation of a destructive tool.
#[derive(Debug, Default)]
pub struct Palette {
    pub open: bool,
    pub query: TextEdit,
    /// The highlighted row, an index into [`items`].
    pub highlight: usize,
    /// A destructive tool waiting for its answer.
    pub pending: Option<Tool>,
}

/// What a row does.
#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    Tool(Box<Tool>),
    /// A Tools pane section: shows the pane at it.
    Section(SectionId),
    Pane(PaneId),
    /// A device by UDID or AVD name: selects it, and boots it when it's shut down.
    Device(String),
    /// A recording by id: opens it (the Recordings pane lists them, #1065).
    Recording(String),
}

/// One row.
#[derive(Clone, Debug)]
pub struct Item {
    pub target: Pick,
    pub key: String,
    pub label: String,
    pub detail: String,
    /// Where it lives, or its kind, at the row's end.
    pub hint: String,
    pub icon: &'static Icon,
    pub pinned: bool,
}

/// The line under a pane's name: what it is for, or, while it has no data on this platform, why
/// it's empty (the pane's own empty state, with its issue).
fn pane_detail(pane: PaneId, platform: Option<Platform>) -> String {
    // With no device, the platform is unknown: a pane empty on both would still say so.
    match crate::data::placeholder(pane, platform.unwrap_or(Platform::Ios)) {
        Some(p) => format!("Empty for now: {} (#{})", p.why, p.issue),
        None => registry::about(pane).to_owned(),
    }
}

/// Every row the palette could list now, in the order an empty query shows them.
pub fn candidates(s: &State) -> Vec<Item> {
    let ctx = Context::of_state(s);
    let reg = Registry::standard();
    let prefs = &s.prefs.current.tool_layout;
    let mut pinned = Vec::new();
    let mut panes = Vec::new();
    let mut sections = Vec::new();
    let mut tool_rows = Vec::new();
    if let Some(ctx) = &ctx {
        for &pane in &reg.panes {
            panes.push(Item {
                target: Pick::Pane(pane),
                key: format!("palette-pane:{}", pane.id()),
                label: pane.name().to_owned(),
                detail: match ctx.pane_not_for(pane) {
                    Some(why) => format!("Not for this device: {why}"),
                    None => pane_detail(pane, ctx.platform),
                },
                hint: format!("Pane · {}", pane.shortcuts()),
                icon: pane.icon(),
                pinned: false,
            });
        }
        for slot in reg.layout(ctx, prefs, PaneId::Tools) {
            sections.push(Item {
                target: Pick::Section(slot.spec.id),
                key: format!("palette-section:{}", slot.spec.id),
                label: format!("{} section", slot.spec.label),
                detail: if slot.hidden { "Hidden: shows it in the Tools pane".into() } else { "Show it in the Tools pane".into() },
                hint: "Section".into(),
                icon: slot.spec.icon,
                pinned: false,
            });
        }
        for tool in reg.tools(ctx) {
            let place = reg.sections.iter().find(|sec| sec.id == tool.section).map_or("Tool", |sec| sec.label);
            let item = Item {
                key: format!("palette-tool:{}", tool.id),
                label: tool.label.clone(),
                detail: tool.why_not.clone().unwrap_or_else(|| tool.about.clone()),
                hint: place.to_owned(),
                icon: tool.icon,
                pinned: prefs.is_favorite(&tool.id),
                target: Pick::Tool(Box::new(tool)),
            };
            if item.pinned { pinned.push(item) } else { tool_rows.push(item) }
        }
    }
    let devices = s.devices.iter().map(|d| Item {
        target: Pick::Device(d.udid.clone()),
        key: format!("palette-device:{}", d.udid),
        label: d.name.clone(),
        detail: format!("{} · {:?}", crate::view::runtime_label(&d.runtime_id), d.state),
        hint: "Device".into(),
        icon: if d.platform == Platform::Ios { &icons::ISLAND } else { &icons::CAR },
        pinned: false,
    });
    let now = s.debug.recordings.now_ms;
    let recordings = s.debug.recordings.rows.iter().map(|r| Item {
        target: Pick::Recording(r.id.clone()),
        key: format!("palette-recording:{}", r.id),
        label: r.title().to_owned(),
        detail: format!("{} · {} · {} · {}", r.device_label(), r.length_label(), r.size_label(), r.started_label(now)),
        hint: "Recording".into(),
        icon: &icons::RECORDINGS,
        pinned: false,
    });
    let mut out = pinned;
    out.extend(panes);
    out.extend(sections);
    out.extend(tool_rows);
    out.extend(devices);
    out.extend(recordings);
    out
}

/// What the row matches a query on.
fn score(item: &Item, terms: &[String]) -> Option<u32> {
    let id = match &item.target {
        Pick::Tool(t) => t.id.as_str(),
        Pick::Section(id) => id,
        Pick::Pane(pane) => pane.id(),
        Pick::Device(udid) => udid,
        Pick::Recording(id) => id,
    };
    let kind = match item.target {
        Pick::Tool(_) => "tool",
        Pick::Section(_) => "section",
        Pick::Pane(_) => "pane",
        Pick::Device(_) => "device",
        Pick::Recording(_) => "recording",
    };
    let fields = [Field::words(&item.label), Field::words(&item.detail), Field::id(id), Field::words(&item.hint), Field::words(kind)];
    fuzzy::score(terms, &fields)
}

/// The rows for the query, best first: all of [`candidates`] when it is empty. The label counts
/// for most, so a name beats a description that mentions it.
pub fn items(s: &State) -> Vec<Item> {
    let all = candidates(s);
    let terms = fuzzy::terms(&s.palette.query.text);
    if terms.is_empty() {
        return all.into_iter().take(MAX_ROWS).collect();
    }
    let by_label = |item: &Item| score_label(item, &terms);
    let mut scored: Vec<(usize, u32, u32, Item)> =
        all.into_iter().enumerate().filter_map(|(i, item)| score(&item, &terms).map(|sc| (i, by_label(&item), sc, item))).collect();
    scored.sort_by_key(|(i, label, sc, item)| (std::cmp::Reverse(*label), std::cmp::Reverse(*sc), !item.pinned, *i));
    scored.into_iter().map(|(.., item)| item).take(MAX_ROWS).collect()
}

fn score_label(item: &Item, terms: &[String]) -> u32 {
    fuzzy::score(terms, &[Field::words(&item.label)]).unwrap_or(0)
}

// ----- opening, closing and running -------------------------------------------------------------

/// Opens the palette on an empty query, or closes it.
pub fn open(s: &mut State) {
    if s.palette.open {
        close(s);
        return;
    }
    s.palette.open = true;
    // The recordings are the host's: read them so they can be found by name before the pane was opened.
    s.debug.refresh_recordings();
    s.palette.query = TextEdit::default();
    s.palette.highlight = 0;
}

pub fn close(s: &mut State) {
    s.palette.open = false;
}

/// ⌘⇧P, from anywhere in the window.
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    if k.key != Key::Command('p') || !k.mods.shift || k.mods.alt {
        return false;
    }
    open(s);
    tx.request_poll();
    true
}

/// The footer's key help: "↑ ↓ move · Return runs · ⌥Return pins a tool · Esc closes", with
/// the host's words for Return and ⌥.
fn footer() -> String {
    use crate::shortcut_label::label;
    format!("↑ ↓ move · {} runs · {} pins a tool · Esc closes", label("return"), label("alt+return"))
}

/// The field's keys, before its editor.
fn input_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    match k.key {
        Key::Escape => close(s),
        Key::Down | Key::Up => {
            let last = items(s).len().saturating_sub(1);
            let to =
                if k.key == Key::Down { s.palette.highlight.saturating_add(1).min(last) } else { s.palette.highlight.saturating_sub(1) };
            s.palette.highlight = to;
            if let Some(item) = items(s).get(to) {
                tx.scroll_into_view(item.key.clone());
            }
        }
        Key::Enter => {
            if let Some(item) = items(s).into_iter().nth(s.palette.highlight) {
                crate::panes::sliding(s, tx, |s| run(s, &item, k.mods.alt));
            }
        }
        _ => return false,
    }
    tx.request_poll();
    true
}

/// Runs a row. `alt` (⌥Return) pins or unpins a tool and leaves the palette open; on anything
/// else it only changes how a device is picked (selected, never booted).
pub fn run(s: &mut State, item: &Item, alt: bool) {
    if alt && let Pick::Tool(tool) = &item.target {
        registry::toggle_favorite(s, tool);
        return;
    }
    close(s);
    match &item.target {
        Pick::Tool(tool) => tools::invoke(s, tool),
        Pick::Section(id) => {
            registry::reveal(s, id);
            crate::sidebar::select(s, PaneId::Tools, Cause::Key);
        }
        Pick::Pane(pane) => crate::sidebar::select(s, *pane, Cause::Key),
        Pick::Device(udid) => crate::list::activate(s, udid, alt),
        Pick::Recording(id) => {
            crate::sidebar::select(s, PaneId::Recordings, Cause::Key);
            s.debug.recordings.select(id);
            s.actions.push(crate::Action::OpenRecording(id.clone()));
        }
    }
}

// ----- the confirmation -------------------------------------------------------------------------

/// Asks before `tool` runs: it destroys something.
pub fn confirm(s: &mut State, tool: &Tool) {
    s.palette.pending = Some(tool.clone());
}

fn answer(s: &mut State, yes: bool) {
    if crate::settings_window::answer(s, yes) {
        return;
    }
    if let Some(tool) = s.palette.pending.take()
        && yes
    {
        tools::perform(s, &tool);
    }
}

/// A window that shows the confirmation ([`sheet`]): the main window and each pop-out.
pub trait Asks: 'static {
    /// Cancel (`false`) or Run (`true`) on the pending question.
    fn answer(&mut self, yes: bool);
}

impl Asks for State {
    fn answer(&mut self, yes: bool) {
        answer(self, yes);
    }
}

// ----- view -------------------------------------------------------------------------------------

fn error_color(dark: bool) -> Color {
    tok::accent(2, dark)
}

fn row_el(item: &Item, index: usize, of: usize, on: bool, dark: bool, t: Theme) -> El {
    let accent = tok::accent(0, dark);
    let mut r = row()
        .key(item.key.clone())
        .role("option")
        .label(item.label.clone())
        .position_in_set(index + 1, of)
        .checked(on)
        .w_full()
        .h(ROW_H)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(radius::SM)
        .hover(t.hover)
        .child(icon(item.icon, 15.0).color(t.text_secondary));
    if on {
        r = r.fill(accent.alpha(0.28));
    }
    let name = if matches!(&item.target, Pick::Tool(tool) if matches!(tool.look, tools::Look::Chip)) {
        text(item.label.clone()).font(type_::MONO_CAPTION).color(t.text)
    } else {
        text(item.label.clone()).font(type_::BODY).color(t.text)
    };
    r = r
        .child(name.truncate().shrink())
        .child(text(item.detail.clone()).font(type_::LABEL).color(t.text_secondary).grow(1.0).min_w(0.0).truncate());
    if item.pinned {
        r = r.child(icon(&icons::STAR, 12.0).color(accent));
    }
    r.child(text(item.hint.clone()).font(type_::MONO_CAPTION).color(t.text_secondary.alpha(0.8))).on_press_tx(
        move |s: &mut State, tx: &mut Tx| {
            if let Some(item) = items(s).into_iter().nth(index) {
                crate::panes::sliding(s, tx, |s| run(s, &item, false));
            }
        },
    )
}

fn palette(s: &State, t: Theme) -> El {
    let rows = items(s);
    let at = s.palette.highlight.min(rows.len().saturating_sub(1));
    let input = rune::text_input(&s.palette.query, type_::BODY)
        .key(INPUT_KEY)
        .label("Run a tool, open a pane or pick a device")
        .single_line()
        .placeholder("Run a tool, open a pane or pick a device…", t.text_secondary)
        .color(t.text)
        .autofocus()
        .w_full()
        .h(32.0)
        .px(10.0)
        .align_y(rune::Align::Center)
        .on_edit(|s: &mut State| &mut s.palette.query)
        .on_input_change(|s: &mut State, _: &mut Tx| s.palette.highlight = 0)
        .on_input_key(input_key);
    let mut list = col().key("palette-list").role("listbox").w_full().gap(1.0);
    for (i, item) in rows.iter().enumerate() {
        list = list.child(row_el(item, i, rows.len(), i == at, s.dark, t));
    }
    if rows.is_empty() {
        list = list.child(text("Nothing matches").key("palette-empty").font(type_::BODY).color(t.text_secondary).px(10.0).py(8.0));
    }
    // The list's height is its rows' (the scroll takes no height from its content), up to a screenful.
    let list_h = (rows.len().max(1) as f32 * (ROW_H + 1.0)).min(ROWS_H);
    let card = col()
        .key("palette")
        .role("dialog")
        .label("Command palette")
        .w(560.0)
        .padding(8.0)
        .gap(6.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(8.0, 24.0, Color::BLACK.alpha(0.5))
        .child(input)
        .child(list.scroll(ScrollSpec { stick_bottom: false }).w_full().h(list_h))
        .child(text(footer()).key("palette-footer").font(type_::MONO_CAPTION).color(t.text_secondary).px(4.0));
    col()
        .key("palette-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(Color::BLACK.alpha(0.35))
        .items_center()
        .modal(true, |s: &mut State| close(s))
        .child(el().h(crate::panes::title_h() + 24.0))
        .child(card)
}

/// A button of a sheet ([`alert`]).
pub fn sheet_button(key: &str, label: &str, fill: Color, color: Color) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .h(28.0)
        .px(12.0)
        .center_y()
        .radius(crate::host_look::control_radius())
        .fill(fill)
        .child(text(label.to_owned()).font(type_::LABEL).color(color))
}

/// The layer a dialog's `card` sits on, keyed `{key}-scrim`, modal: Escape is `dismiss`, and a
/// press outside the card answers nothing, as neither a macOS sheet nor a Fluent content dialog
/// is light-dismissed (#2021, #2401, `docs/design/desktop-windows.md` "Dialogs, focus and
/// controls"):
///
/// - **macOS:** a sheet from the top of the dimmed window, as ever.
/// - **Windows:** a content dialog, centered in the window below the title band over Windows'
///   smoke layer (`{key}-smoke`, `SmokeFillColorDefault`); the band stays clear.
///
/// The scrim keeps a title band of its own either way (`{key}-drag-band`): a modal blocks the
/// columns' `.window_drag()` beneath it, so without it the window couldn't be moved or zoomed
/// while a dialog is up (#588, #607).
pub fn dialog_layer<S: 'static>(key: &str, card: El, dismiss: fn(&mut S)) -> El {
    let band = crate::panes::title_h();
    let scrim = col().key(format!("{key}-scrim")).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).modal(false, dismiss);
    let drag = crate::panes::drag_band(row().key(format!("{key}-drag-band")).w_full().h(band).min_h(band));
    if crate::host_look::windows_controls() {
        let smoke = crate::host_look::neutrals::SMOKE.get(crate::host_look::current().dark);
        scrim
            .child(drag)
            .child(col().key(format!("{key}-smoke")).w_full().grow(1.0).fill(smoke).items_center().justify_center().child(card))
    } else {
        scrim.fill(Color::BLACK.alpha(0.45)).items_center().child(drag).child(el().h(8.0)).child(card)
    }
}

/// A dialog's buttons as the host lays them out (#2021, `docs/design/desktop-windows.md`
/// "Controls"), given in macOS order (Cancel first, the primary last), with `default` the index
/// of the one that opens focused:
///
/// - **macOS:** as given, the default focused, as ever.
/// - **Windows:** reversed (the primary first, Cancel last, still right-aligned by the caller),
///   and the default is the dialog's default button: Return presses it from anywhere in the
///   dialog, or presses the focused button once Tab moves focus to another, as Win32 dialogs do.
///
/// Escape is the dialog's modal's dismissal and Tab stays inside it (`El::modal`) on both.
pub fn dialog_buttons(buttons: Vec<El>, default: Option<usize>) -> Vec<El> {
    let windows = crate::host_look::windows_controls();
    let mut out: Vec<El> = buttons
        .into_iter()
        .enumerate()
        .map(|(i, b)| {
            let is_default = Some(i) == default;
            let b = if is_default { b.autofocus() } else { b };
            match (windows, is_default) {
                (false, _) => b,
                (true, false) => b.focusable(true).press_on_return(),
                (true, true) => b.focusable(true).press_on_return().default_button(),
            }
        })
        .collect();
    if windows {
        out.reverse();
    }
    out
}

/// A question over the window: `title`, `body` and `buttons` (right-aligned, in the host's order
/// from macOS's, [`dialog_buttons`], `default` focused) on a card, keys starting with `key`, on
/// the host's [`dialog_layer`]; Escape is `dismiss`.
pub fn alert<S: 'static>(
    key: &str,
    title: String,
    body: Vec<El>,
    buttons: Vec<El>,
    default: Option<usize>,
    dismiss: fn(&mut S),
    t: Theme,
) -> El {
    let row_of = dialog_buttons(buttons, default).into_iter().fold(row().w_full().gap(8.0).child(el().grow(1.0)), rune::El::child);
    let card = col()
        .key(format!("{key}-sheet"))
        .role("alertdialog")
        .label(title.clone())
        .w(380.0)
        .padding(16.0)
        .gap(10.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(8.0, 24.0, Color::BLACK.alpha(0.5))
        .child(text(title).key(format!("{key}-title")).font(type_::TITLE).color(t.text).wrap())
        .children(body)
        .child(row_of);
    dialog_layer(key, card, dismiss)
}

/// What a tool that asks first asks, over the window: Cancel focused (and Return's, on Windows),
/// Escape cancels.
pub fn sheet<S: Asks>(tool: &Tool, dark: bool, t: Theme) -> El {
    let title = format!("Run “{}”?", tool.label);
    let body = vec![text(tool.question()).key("tool-confirm-body").font(type_::BODY).color(t.text_secondary).wrap()];
    let buttons = vec![
        sheet_button("tool-confirm-cancel", "Cancel", t.control_off, t.text).on_press(|s: &mut S| s.answer(false)),
        sheet_button("tool-confirm-yes", "Run", error_color(dark), Color::WHITE).on_press(|s: &mut S| s.answer(true)),
    ];
    // It destroys something, so Cancel is the default on Windows too, as Microsoft's dialog
    // guidance asks of a destructive confirmation.
    alert::<S>("tool-confirm", title, body, buttons, Some(0), |s: &mut S| s.answer(false), t)
}

/// The palette and the confirmation, over the window.
pub fn overlay(s: &State, t: Theme) -> Vec<El> {
    let mut out = Vec::new();
    if s.palette.open {
        out.push(palette(s, t));
    }
    if let Some(tool) = &s.palette.pending {
        out.push(sheet::<State>(tool, s.dark, t));
    }
    out
}

// ----- scenes -----------------------------------------------------------------------------------

fn opened(s: &mut State, query: &str) {
    s.palette.open = true;
    s.palette.query = TextEdit::new(query);
}

/// `palette`: the iOS device's palette on "net": the Network pane and its presets.
pub fn scene(s: &mut State) {
    crate::demo(s);
    opened(s, "net");
}

/// `palette-light`: the same in the light theme.
pub fn light_scene(s: &mut State) {
    scene(s);
    s.dark = false;
}

/// `palette-android`: the Android phone's, with a tool pinned and nothing typed: the pinned tool,
/// the panes, the sections.
pub fn android_scene(s: &mut State) {
    crate::bodies::android_scene(s);
    s.prefs.current.tool_layout.toggle_favorite("screenshot");
    opened(s, "");
}

/// `tool-confirm`: iOS's Reset keychain asking first.
pub fn confirm_scene(s: &mut State) {
    crate::demo(s);
    if let Some(ctx) = Context::of_state(s)
        && let Some(tool) = Registry::standard().tools(&ctx).into_iter().find(|t| t.id == "reset_keychain")
    {
        confirm(s, &tool);
    }
}

/// The command palette's headless scenes (#279).
pub static SCENES: &[crate::Scene] =
    &[("palette", scene), ("palette-android", android_scene), ("palette-light", light_scene), ("tool-confirm", confirm_scene)];

#[cfg(test)]
mod tests {
    use rune::Key;
    use serde_json::json;

    use super::*;
    use crate::Action;
    use crate::debug::api;
    use crate::registry::Prefs;
    use crate::registry::testing::{chord, info, key, press, settle, typed, window};
    use sim_core::device::DeviceState;
    use sim_core::form_factor::FormFactor;

    fn open_with(rt: &mut rune::Runtime<State>) {
        chord(rt, Key::Command('p'), true, false);
        assert!(rt.state.palette.open, "⌘⇧P opens it");
    }

    fn first(rt: &rune::Runtime<State>) -> String {
        items(&rt.state).first().map(|i| i.key.clone()).unwrap_or_default()
    }

    #[test]
    fn the_chord_opens_and_closes_it_and_leaves_the_device_search_its_own() {
        let mut rt = window(crate::demo);
        open_with(&mut rt);
        assert!(info(&rt, "palette").is_some() && info(&rt, INPUT_KEY).is_some());
        key(&mut rt, Key::Escape);
        assert!(!rt.state.palette.open && info(&rt, "palette").is_none());
        // The Tools pane's button too, and the chord again closes it.
        press(&mut rt, "palette-open");
        assert!(rt.state.palette.open);
        chord(&mut rt, Key::Command('p'), true, false);
        assert!(!rt.state.palette.open, "the chord toggles");
        // ⌘K is still the device list's search (#565), and plain ⌘P isn't ours.
        chord(&mut rt, Key::Command('k'), false, false);
        assert!(rt.state.list.search.focused && !rt.state.palette.open);
        chord(&mut rt, Key::Command('p'), false, false);
        assert!(!rt.state.palette.open);
    }

    /// The palette finds a tool by name on iOS and runs it; Return acts on the best match.
    #[test]
    fn it_finds_and_runs_an_ios_tool() {
        let mut rt = window(crate::demo);
        open_with(&mut rt);
        typed(&mut rt, "bio enroll");
        assert_eq!(first(&rt), "palette-tool:biometric:enroll");
        rt.poll = None;
        key(&mut rt, Key::Enter);
        assert!(!rt.state.palette.open, "running closes it");
        assert_eq!(rt.state.actions, [Action::Debug(api("enroll", "biometric", json!({"action": "enroll"})))]);
    }

    /// And on Android, by the method's name.
    #[test]
    fn it_finds_and_runs_an_android_tool() {
        let mut rt = window(crate::bodies::android_scene);
        open_with(&mut rt);
        typed(&mut rt, "screens");
        assert_eq!(first(&rt), "palette-tool:screenshot");
        assert!(info(&rt, "palette-tool:screenshot").is_some(), "drawn");
        rt.poll = None;
        key(&mut rt, Key::Enter);
        assert_eq!(rt.state.actions, [Action::Screenshot]);
        // ↓ moves the highlight and Return runs that row; a click runs its row too.
        rt.state.actions.clear();
        rt.poll = Some(crate::poll);
        open_with(&mut rt);
        typed(&mut rt, "rotate");
        rt.poll = None;
        press(&mut rt, "palette-tool:rotate");
        assert_eq!(rt.state.actions, [Action::Rotate]);
    }

    /// Both platforms list every pane, the palette's own kind of row, and the same kinds of rows.
    #[test]
    fn it_lists_the_panes_sections_and_devices_on_both_platforms() {
        for scene in [crate::demo as fn(&mut State), crate::bodies::android_scene] {
            let mut rt = window(scene);
            open_with(&mut rt);
            for pane in PaneId::ALL {
                assert!(info(&rt, &format!("palette-pane:{}", pane.id())).is_some(), "{}", pane.id());
            }
            assert!(info(&rt, "palette-section:audio").is_some());
            assert!(info(&rt, "palette-list").is_some_and(|l| l.rect[3] > 100.0), "the list has room");
            assert!(items(&rt.state).len() <= MAX_ROWS);
            assert!(candidates(&rt.state).iter().any(|i| matches!(i.target, Pick::Device(_))), "devices");
        }
    }

    #[test]
    fn a_pane_opens_the_panel_there() {
        let mut rt = window(crate::demo);
        rt.state.prefs.current.inspector.visible = false;
        open_with(&mut rt);
        typed(&mut rt, "processes");
        assert_eq!(first(&rt), "palette-pane:processes", "the pane before a tool of the same name");
        rt.poll = None;
        key(&mut rt, Key::Enter);
        assert_eq!(crate::sidebar::selected(&rt.state), PaneId::Processes);
        assert!(rt.state.prefs.current.inspector.visible, "a hidden panel comes back");
        // The log is a pane of the same sidebar (#662).
        open_with(&mut rt);
        typed(&mut rt, "logs");
        key(&mut rt, Key::Enter);
        assert_eq!(crate::sidebar::selected(&rt.state), PaneId::Logs);
    }

    /// A pane with no data yet says why in its row, from the pane's own empty state, and one with
    /// data says what it is for (#662).
    #[test]
    fn a_pane_says_why_it_has_nothing_yet() {
        let detail = |s: &State, pane: PaneId| {
            candidates(s).into_iter().find(|i| i.key == format!("palette-pane:{}", pane.id())).expect("the pane's row").detail
        };
        let mut android = crate::init();
        crate::bodies::android_scene(&mut android);
        assert_eq!(detail(&android, PaneId::Preferences), registry::about(PaneId::Preferences), "Android's prefs are live (#180)");
        assert!(detail(&android, PaneId::Memory).contains("(#415)"));
        assert_eq!(detail(&android, PaneId::Database), registry::about(PaneId::Database), "the db methods exist (#1852)");
        assert_eq!(detail(&android, PaneId::Certificates), registry::about(PaneId::Certificates), "the certificates API exists (#685)");
        assert_eq!(detail(&android, PaneId::Logs), registry::about(PaneId::Logs));
        let mut ios = crate::init();
        crate::demo(&mut ios);
        assert_eq!(detail(&ios, PaneId::Preferences), registry::about(PaneId::Preferences), "iOS has them");
        assert_eq!(detail(&ios, PaneId::Memory), registry::about(PaneId::Memory));
        assert_eq!(detail(&ios, PaneId::Database), registry::about(PaneId::Database), "on both platforms");
        // No device: the platform is unknown; a pane with data on both says what it is for.
        assert_eq!(pane_detail(PaneId::Database, None), registry::about(PaneId::Database));
        assert_eq!(pane_detail(PaneId::Certificates, None), registry::about(PaneId::Certificates));
        assert_eq!(pane_detail(PaneId::Logs, None), registry::about(PaneId::Logs));
    }

    /// Picking a section while another pane is showing selects the Tools pane, then shows the
    /// section there (the reveal waits for the pane on the next poll).
    #[test]
    fn a_section_is_picked_while_another_pane_shows() {
        let mut rt = window(crate::demo);
        rt.update(|s, _| {
            registry::toggle_hidden(s, "audio");
            crate::sidebar::select(s, PaneId::Processes, Cause::Key);
        });
        settle(&mut rt);
        assert_eq!(crate::sidebar::selected(&rt.state), PaneId::Processes);
        assert!(info(&rt, "tools-header-audio").is_none());
        open_with(&mut rt);
        typed(&mut rt, "audio section");
        assert_eq!(first(&rt), "palette-section:audio");
        key(&mut rt, Key::Enter);
        settle(&mut rt);
        assert_eq!(crate::sidebar::selected(&rt.state), PaneId::Tools, "the Tools pane comes up");
        assert!(info(&rt, "tools-header-audio").is_some(), "with the section shown");
    }

    #[test]
    fn a_section_shows_itself_hidden_and_collapsed() {
        let mut rt = window(crate::demo);
        rt.update(|s, _| {
            registry::toggle_hidden(s, "audio");
            registry::toggle_collapsed(s, "audio");
        });
        settle(&mut rt);
        assert!(info(&rt, "tools-header-audio").is_none());
        open_with(&mut rt);
        typed(&mut rt, "audio section");
        assert_eq!(first(&rt), "palette-section:audio");
        key(&mut rt, Key::Enter);
        assert!(info(&rt, "tools-header-audio").is_some(), "shown");
        assert!(info(&rt, "toggle-mute").is_some(), "and open");
        assert_eq!(rt.state.prefs.current.tool_layout, Prefs::default());
    }

    /// A section far down the pane is scrolled into view when the palette shows it.
    #[test]
    fn a_section_far_down_is_scrolled_to() {
        let mut rt = window(crate::bodies::android_scene);
        let far = info(&rt, "tools-header-car").map(|h| h.rect[1]);
        assert!(far.is_none_or(|y| y > 870.0), "below the fold at first: {far:?}");
        open_with(&mut rt);
        typed(&mut rt, "car section");
        assert_eq!(first(&rt), "palette-section:car");
        key(&mut rt, Key::Enter);
        settle(&mut rt);
        let y = info(&rt, "tools-header-car").map(|h| h.rect[1]).expect("its header");
        assert!((0.0..870.0).contains(&y), "in view: {y}");
    }

    #[test]
    fn a_device_is_selected_by_name() {
        let mut rt = window(crate::demo);
        open_with(&mut rt);
        typed(&mut rt, "pixel");
        assert_eq!(first(&rt), "palette-device:pixel_9");
        rt.poll = None;
        key(&mut rt, Key::Enter);
        assert_eq!(rt.state.actions.first(), Some(&Action::Select("pixel_9".into())));
    }

    /// ⌥Return pins and unpins without leaving; pins list first.
    #[test]
    fn alt_return_pins_and_pinned_tools_come_first() {
        let mut rt = window(crate::bodies::android_scene);
        open_with(&mut rt);
        typed(&mut rt, "shake");
        chord(&mut rt, Key::Enter, false, true);
        assert!(rt.state.palette.open, "it stays open");
        assert_eq!(rt.state.prefs.current.tool_layout.favorites, ["shake"]);
        // Cleared, the pinned tool leads the list.
        rt.state.palette.query = TextEdit::default();
        settle(&mut rt);
        assert_eq!(first(&rt), "palette-tool:shake");
        chord(&mut rt, Key::Enter, false, true);
        assert!(rt.state.prefs.current.tool_layout.favorites.is_empty(), "again unpins");
    }

    /// The Pixel on an API 34 image: muting needs API 35, so its tool is dimmed.
    fn android_34_scene(s: &mut State) {
        crate::bodies::android_scene(s);
        let old = crate::android_info("pixel_9", FormFactor::Phone, "android-34;google_apis", DeviceState::Booted);
        if let Some(d) = s.devices.iter_mut().find(|d| d.udid == "pixel_9") {
            *d = old;
        }
    }

    /// A tool the device can't use says why; one that needs a target says how to reach it.
    #[test]
    fn a_tool_that_cant_run_says_so() {
        let mut rt = window(android_34_scene);
        open_with(&mut rt);
        typed(&mut rt, "audio_mute");
        assert_eq!(first(&rt), "palette-tool:audio_mute");
        rt.poll = None;
        key(&mut rt, Key::Enter);
        assert!(rt.state.actions.is_empty());
        assert!(rt.state.status.as_deref().is_some_and(|s| s.contains("API 35")), "{:?}", rt.state.status);
        // A phone has no hinge (#1350): the palette doesn't offer fold at all.
        open_with(&mut rt);
        typed(&mut rt, "fold");
        assert_ne!(first(&rt), "palette-tool:fold");
        key(&mut rt, Key::Escape);
        open_with(&mut rt);
        typed(&mut rt, "tap");
        key(&mut rt, Key::Enter);
        assert!(rt.state.actions.is_empty());
        assert!(rt.state.status.as_deref().is_some_and(|s| s.contains("simee tap")), "{:?}", rt.state.status);
    }

    /// Destructive tools ask first: from their button, from the palette, from a pin. Cancel is the
    /// default, Escape cancels, and only Run runs it.
    #[test]
    fn a_destructive_tool_confirms_wherever_it_runs_from() {
        let reset = Action::Debug(api("reset keychain", "reset_keychain", json!({})));
        let mut rt = window(crate::demo);
        rt.poll = None;
        // Its button in the pane.
        press(&mut rt, "reset-keychain");
        assert!(info(&rt, "tool-confirm-sheet").is_some() && rt.state.actions.is_empty(), "asked, not run");
        press(&mut rt, "tool-confirm-cancel");
        assert!(info(&rt, "tool-confirm-sheet").is_none() && rt.state.actions.is_empty(), "Cancel runs nothing");
        press(&mut rt, "reset-keychain");
        key(&mut rt, Key::Escape);
        assert!(info(&rt, "tool-confirm-sheet").is_none() && rt.state.actions.is_empty(), "Escape cancels");
        press(&mut rt, "reset-keychain");
        press(&mut rt, "tool-confirm-yes");
        assert_eq!(rt.state.actions, std::slice::from_ref(&reset));
        rt.state.actions.clear();
        // The palette.
        open_with(&mut rt);
        typed(&mut rt, "reset keychain");
        assert_eq!(first(&rt), "palette-tool:reset_keychain");
        key(&mut rt, Key::Enter);
        assert!(info(&rt, "tool-confirm-sheet").is_some() && rt.state.actions.is_empty());
        press(&mut rt, "tool-confirm-yes");
        assert_eq!(rt.state.actions, std::slice::from_ref(&reset));
        rt.state.actions.clear();
        // A pin.
        let tool = Registry::standard()
            .tools(&Context::of_state(&rt.state).expect("device"))
            .into_iter()
            .find(|t| t.id == "reset_keychain")
            .expect("tool");
        rt.update(move |s, _| registry::toggle_favorite(s, &tool));
        settle(&mut rt);
        press(&mut rt, "pin-reset-keychain");
        assert!(info(&rt, "tool-confirm-sheet").is_some() && rt.state.actions.is_empty());
        press(&mut rt, "tool-confirm-cancel");
        assert!(rt.state.actions.is_empty());
        // Android's destructive methods say how to reach them and run nothing.
        let mut rt = window(crate::bodies::android_scene);
        rt.poll = None;
        press(&mut rt, "tool-erase");
        assert!(rt.state.actions.is_empty() && rt.state.palette.pending.is_none(), "a chip that only says how: nothing to confirm");
    }

    /// #720: `kill`, `rm` and `clear_container` only select a pane from the Tools pane and the
    /// palette: no "can't be undone" sheet, the pane at once.
    #[test]
    fn a_tool_that_selects_a_pane_asks_nothing() {
        let mut rt = window(crate::bodies::android_scene);
        rt.poll = None;
        for (chip, pane) in [("tool-kill", PaneId::Processes), ("tool-rm", PaneId::Storage), ("tool-clear_container", PaneId::Storage)] {
            press(&mut rt, chip);
            assert!(info(&rt, "tool-confirm-sheet").is_none() && rt.state.palette.pending.is_none(), "{chip}: no question");
            assert_eq!(rt.state.actions, [Action::Pane(pane)], "{chip}");
            rt.state.actions.clear();
        }
        open_with(&mut rt);
        typed(&mut rt, "kill");
        assert_eq!(first(&rt), "palette-tool:kill");
        key(&mut rt, Key::Enter);
        assert!(info(&rt, "tool-confirm-sheet").is_none() && rt.state.palette.pending.is_none(), "palette: no question");
        assert_eq!(rt.state.actions, [Action::Pane(PaneId::Processes)], "the palette selects the pane");
    }

    /// #720: iOS's "Shape every process (reboots)" asks first from the palette and its button, and
    /// says the device reboots.
    #[test]
    fn the_rebooting_shape_asks_first() {
        let boots = |actions: &[Action]| matches!(actions, [Action::Debug(crate::debug::DebugAction::Api { method: "network_shape", .. })]);
        let mut rt = window(crate::demo);
        rt.poll = None;
        open_with(&mut rt);
        typed(&mut rt, "shape every process");
        assert_eq!(first(&rt), "palette-tool:network_shape:boot");
        key(&mut rt, Key::Enter);
        assert!(info(&rt, "tool-confirm-sheet").is_some() && rt.state.actions.is_empty(), "asked, not run");
        assert!(rt.state.palette.pending.as_ref().is_some_and(|t| t.consequence == tools::REBOOTS));
        let body = |rt: &rune::Runtime<State>| info(rt, "tool-confirm-body").and_then(|e| e.text);
        assert_eq!(body(&rt).as_deref(), Some(tools::REBOOTED_SHAPE_QUESTION), "#811: says it reboots once");
        press(&mut rt, "tool-confirm-yes");
        assert!(boots(&rt.state.actions), "{:?}", rt.state.actions);
        rt.state.actions.clear();
        // Its button in the Network pane.
        rt.update(|s, _| crate::sidebar::select(s, PaneId::Network, crate::panes::Cause::Key));
        settle(&mut rt);
        press(&mut rt, "net-boot");
        assert!(info(&rt, "tool-confirm-sheet").is_some() && rt.state.actions.is_empty(), "the pane's button asks, runs nothing");
        assert_eq!(body(&rt).as_deref(), Some(tools::REBOOTED_SHAPE_QUESTION));
        press(&mut rt, "tool-confirm-cancel");
        assert!(info(&rt, "tool-confirm-sheet").is_none() && rt.state.actions.is_empty(), "Cancel runs nothing");
        press(&mut rt, "net-boot");
        press(&mut rt, "tool-confirm-yes");
        assert!(boots(&rt.state.actions), "{:?}", rt.state.actions);
        rt.state.actions.clear();
        // A pin.
        let tool = Registry::standard()
            .tools(&Context::of_state(&rt.state).expect("device"))
            .into_iter()
            .find(|t| t.id == "network_shape:boot")
            .expect("tool");
        rt.update(move |s, _| registry::toggle_favorite(s, &tool));
        rt.update(|s, _| crate::sidebar::select(s, PaneId::Tools, crate::panes::Cause::Key));
        settle(&mut rt);
        press(&mut rt, "pin-net-boot");
        assert!(info(&rt, "tool-confirm-sheet").is_some() && rt.state.actions.is_empty(), "a pin asks, runs nothing");
        assert_eq!(body(&rt).as_deref(), Some(tools::REBOOTED_SHAPE_QUESTION));
        press(&mut rt, "tool-confirm-yes");
        assert!(boots(&rt.state.actions), "{:?}", rt.state.actions);
    }

    /// #2021: confirmation sheets as Windows dialogs under the Windows host, macOS's unchanged.
    mod windows_dialogs {
        use rune::Key;

        use super::super::*;
        use crate::host_terms::Host;
        use crate::registry::testing::{chord, info, key, press, window};
        use crate::shortcut_label::as_host;

        fn left(rt: &rune::Runtime<State>, key: &str) -> f32 {
            info(rt, key).unwrap_or_else(|| panic!("{key} is on screen")).rect[0]
        }

        fn focused(rt: &rune::Runtime<State>) -> Option<rune::ElementInfo> {
            rt.elements().into_iter().find(|e| e.focused && !e.exiting)
        }

        fn focused_key(rt: &rune::Runtime<State>) -> String {
            focused(rt).and_then(|e| e.key).unwrap_or_default()
        }

        /// The tool's confirmation, with the actions it queues left in place.
        fn sheet() -> rune::Runtime<State> {
            let mut rt = window(confirm_scene);
            rt.poll = None;
            rt
        }

        #[test]
        fn buttons_come_primary_first_on_windows_and_cancel_first_on_macos() {
            {
                let _host = as_host(Host::Windows);
                let rt = window(confirm_scene);
                assert!(left(&rt, "tool-confirm-yes") < left(&rt, "tool-confirm-cancel"), "Run, then Cancel");
                let rt = window(crate::device_menu::confirm_scene);
                assert!(left(&rt, "confirm-yes") < left(&rt, "confirm-cancel"), "Delete, then Cancel");
            }
            let _host = as_host(Host::Macos);
            let rt = window(confirm_scene);
            assert!(left(&rt, "tool-confirm-cancel") < left(&rt, "tool-confirm-yes"), "macOS keeps Cancel, then Run");
            let rt = window(crate::device_menu::confirm_scene);
            assert!(left(&rt, "confirm-cancel") < left(&rt, "confirm-yes"));
        }

        /// Enter presses the default (Cancel: the tool destroys something), or the button Tab
        /// moved to; Escape cancels.
        #[test]
        fn enter_presses_the_default_or_the_focused_button_and_escape_cancels() {
            let _host = as_host(Host::Windows);
            let mut rt = sheet();
            assert_eq!(focused_key(&rt), "tool-confirm-cancel", "Cancel opens focused");
            key(&mut rt, Key::Enter);
            assert!(rt.state.palette.pending.is_none() && rt.state.actions.is_empty(), "Enter cancelled: {:?}", rt.state.actions);

            let mut rt = sheet();
            key(&mut rt, Key::Tab);
            assert_eq!(focused_key(&rt), "tool-confirm-yes", "Tab goes on to Run");
            key(&mut rt, Key::Enter);
            assert!(rt.state.palette.pending.is_none() && !rt.state.actions.is_empty(), "Enter ran the focused Run");

            let mut rt = sheet();
            key(&mut rt, Key::Escape);
            assert!(rt.state.palette.pending.is_none() && rt.state.actions.is_empty() && info(&rt, "tool-confirm-sheet").is_none());
        }

        #[test]
        fn tab_and_shift_tab_cycle_inside_the_sheet() {
            let _host = as_host(Host::Windows);
            let mut rt = window(confirm_scene);
            let inside = ["tool-confirm-yes", "tool-confirm-cancel"];
            let mut seen = Vec::new();
            for shift in [false, false, false, true, true, true] {
                chord(&mut rt, Key::Tab, shift, false);
                let k = focused_key(&rt);
                assert!(inside.contains(&k.as_str()), "focus left the sheet for {k:?}");
                seen.push(k);
            }
            assert!(inside.iter().all(|k| seen.iter().any(|s| s == k)), "both buttons visited: {seen:?}");
            assert!(rt.state.palette.pending.is_some(), "Tab answers nothing");
        }

        /// `scene` in the window's root view, which draws the admission sheet too.
        fn root(scene: fn(&mut State)) -> rune::Runtime<State> {
            let mut s = crate::init();
            scene(&mut s);
            let mut rt = rune::Runtime::new(s, crate::admission::view, (1240.0, 870.0), rune::Env::new(true, 2.0));
            rt.poll = Some(crate::poll);
            rt.on_key = Some(crate::on_key);
            crate::registry::testing::settle(&mut rt);
            rt
        }

        fn rect(rt: &rune::Runtime<State>, key: &str) -> [f32; 4] {
            info(rt, key).unwrap_or_else(|| panic!("{key} is on screen")).rect
        }

        /// Windows: a content dialog, centered in the window below the title band over Windows'
        /// smoke layer (`SmokeFillColorDefault`), the band itself left clear. The tool's, the
        /// device menu's and the quit confirmations all share it.
        #[test]
        fn windows_centers_the_dialog_over_smoke_below_the_title_band() {
            let _host = as_host(Host::Windows);
            for (scene, key) in [
                (confirm_scene as fn(&mut State), "tool-confirm"),
                (crate::device_menu::confirm_scene, "confirm"),
                (crate::admission::scene, "admission"),
            ] {
                let rt = root(scene);
                let band = crate::panes::title_h();
                let smoke = info(&rt, &format!("{key}-smoke")).unwrap_or_else(|| panic!("{key}: a smoke layer"));
                assert_eq!(smoke.fill, crate::host_look::neutrals::SMOKE.get(rt.state.dark), "{key}: Windows' smoke");
                let [_, scrim_y, _, _] = rect(&rt, &format!("{key}-scrim"));
                assert!((smoke.rect[1] - (scrim_y + band)).abs() < 0.5, "{key}: the smoke starts below the band: {:?}", smoke.rect);
                let card = rect(&rt, &format!("{key}-sheet"));
                let (card_mid, smoke_mid) = (card[1] + card[3] / 2.0, smoke.rect[1] + smoke.rect[3] / 2.0);
                assert!((card_mid - smoke_mid).abs() < 1.0, "{key}: centered: card {card:?}, smoke {:?}", smoke.rect);
            }
        }

        /// macOS keeps its sheets: from the top over the dimmed window, no smoke layer.
        #[test]
        fn macos_keeps_the_sheet_at_the_top_of_the_window() {
            let _host = as_host(Host::Macos);
            for (scene, key) in [
                (confirm_scene as fn(&mut State), "tool-confirm"),
                (crate::device_menu::confirm_scene, "confirm"),
                (crate::admission::scene, "admission"),
            ] {
                let rt = root(scene);
                assert!(info(&rt, &format!("{key}-smoke")).is_none(), "{key}: no smoke on macOS");
                let scrim = info(&rt, &format!("{key}-scrim")).expect("scrim");
                assert_eq!(scrim.fill, Color::BLACK.alpha(0.45), "{key}: macOS's dimming");
                let card = rect(&rt, &format!("{key}-sheet"));
                assert!((card[1] - (scrim.rect[1] + crate::panes::title_h() + 8.0)).abs() < 0.5, "{key}: at the top: {card:?}");
            }
        }

        /// Windows' 4-pt control corners on a dialog's buttons; macOS keeps Rune's 6.
        #[test]
        fn dialog_buttons_have_windows_corners_on_windows_only() {
            for (host, r) in [(Host::Windows, 4.0), (Host::Macos, radius::SM)] {
                let _host = as_host(host);
                for (scene, button) in [
                    (confirm_scene as fn(&mut State), "tool-confirm-yes"),
                    (crate::device_menu::confirm_scene, "confirm-yes"),
                    (crate::admission::scene, "admission-cancel"),
                ] {
                    let rt = root(scene);
                    assert_eq!(info(&rt, button).expect(button).radius, r, "{host:?} {button}");
                }
                let rt = root(confirm_scene);
                assert_eq!(info(&rt, "tool-confirm-sheet").expect("card").radius, radius::MD, "8 pt dialogs on both");
            }
        }

        /// A dialog's primary button takes Windows' accent on the same switch as its layer and
        /// corners (`windows_controls`, #2401): the Windows host or the Windows look, so a
        /// Windows frame in the macOS look is a whole Windows dialog. macOS's blue otherwise. Each
        /// case names its host, so the result doesn't depend on the machine running it.
        #[test]
        fn the_primary_button_follows_the_windows_controls() {
            use crate::host_look::{HostLook, Look};
            for (host, look) in
                [(Host::Windows, Look::Host), (Host::Windows, Look::Windows), (Host::Macos, Look::Windows), (Host::Macos, Look::Host)]
            {
                let _host = as_host(host);
                // Under test the build's own host never makes the look Windows' (`HOST_IS_WINDOWS`
                // is off), and `as_host` sets the frame's: the same answer on every machine.
                let windows = host == Host::Windows || look == Look::Windows;
                for (scene, button) in
                    [(crate::admission::many_scene as fn(&mut State), "admission-boot-some"), (crate::record::quit_scene, "quit-save-yes")]
                {
                    let mut rt = root(scene);
                    rt.update(move |s, _| s.settings_ui.look = look);
                    crate::registry::testing::settle(&mut rt);
                    let dark = crate::host_look::current().dark;
                    let want = if windows {
                        HostLook::new(Look::Windows, dark).accent()
                    } else if button == "quit-save-yes" {
                        tok::accent(0, dark)
                    } else {
                        tok::accent(0, true)
                    };
                    if windows {
                        assert_ne!(want, tok::accent(0, true), "the Windows accent differs from macOS's");
                        assert_eq!(info(&rt, button).expect(button).radius, 4.0, "{host:?} {look:?} {button}: Windows corners too");
                    }
                    assert_eq!(info(&rt, button).expect(button).fill, want, "{host:?} {look:?} {button}");
                }
            }
        }

        /// A scene with a dialog up, and the dialog's key.
        type Dialog = (fn(&mut State), &'static str);

        /// The dialogs drawn in the window's root.
        const DIALOGS: [Dialog; 4] = [
            (confirm_scene, "tool-confirm"),
            (crate::device_menu::confirm_scene, "confirm"),
            (crate::admission::many_scene, "admission"),
            (crate::record::quit_scene, "quit-save"),
        ];

        /// `scene`'s dialog with nothing queued drained: what a key or press asks for stays in
        /// `actions`.
        fn quiet(scene: fn(&mut State)) -> rune::Runtime<State> {
            let mut rt = root(scene);
            rt.poll = None;
            rt.state.actions.clear();
            rt
        }

        /// Nothing answered: no action queued, the device kept, no quit.
        fn nothing_done(rt: &rune::Runtime<State>, key: &str) {
            assert!(rt.state.actions.is_empty(), "{key}: {:?}", rt.state.actions);
            assert!(rt.state.palette.pending.is_none() && rt.state.device_menu.confirm.is_none(), "{key}: closed");
            // Admission's Cancel says so in the status; the device's would say it's deleting.
            if key == "confirm" {
                assert!(rt.state.status.is_none(), "{key}: no job: {:?}", rt.state.status);
            }
            assert!(info(rt, &format!("{key}-sheet")).is_none() && info(rt, &format!("{key}-scrim")).is_none(), "{key}: gone");
        }

        /// A press on Windows' smoke layer, outside the card, answers nothing and keeps the
        /// dialog up, as a Fluent content dialog does (it isn't light-dismissed): the modal blocks
        /// the window beneath and takes no outside press (`modal(false, ..)`), so only its buttons
        /// and Escape, its `dismiss`, close it (#2401). macOS's sheets behave the same.
        #[test]
        fn a_press_on_the_smoke_keeps_the_dialog_and_answers_nothing() {
            for host in [Host::Windows, Host::Macos] {
                let _host = as_host(host);
                for (scene, key) in DIALOGS {
                    let mut rt = quiet(scene);
                    let scrim = rect(&rt, &format!("{key}-scrim"));
                    let card = rect(&rt, &format!("{key}-sheet"));
                    let (x, y) = (scrim[0] + 12.0, scrim[1] + crate::panes::title_h() + 12.0);
                    assert!(x < card[0] || y < card[1], "{host:?} {key}: the point is outside the card");
                    if host == Host::Windows {
                        let smoke = rect(&rt, &format!("{key}-smoke"));
                        assert!(x > smoke[0] && y > smoke[1], "{key}: the point is on the smoke");
                    }
                    let before = (
                        rt.state.palette.pending.is_some(),
                        rt.state.device_menu.confirm.is_some(),
                        rt.state.record.quit.asking(),
                        rt.state.admission.sheet.is_some(),
                    );
                    rt.pointer_down(x, y);
                    rt.pointer_up(x, y);
                    crate::registry::testing::settle(&mut rt);
                    assert!(info(&rt, &format!("{key}-sheet")).is_some(), "{host:?} {key}: still up");
                    assert!(rt.state.actions.is_empty(), "{host:?} {key}: {:?}", rt.state.actions);
                    let after = (
                        rt.state.palette.pending.is_some(),
                        rt.state.device_menu.confirm.is_some(),
                        rt.state.record.quit.asking(),
                        rt.state.admission.sheet.is_some(),
                    );
                    assert_eq!(before, after, "{host:?} {key}: nothing answered");
                    // Escape still reaches the dismiss afterwards.
                    crate::registry::testing::key(&mut rt, Key::Escape);
                    nothing_done(&rt, key);
                }
            }
        }

        /// Under the Windows host, Escape cancels every dialog, answering nothing.
        #[test]
        fn escape_cancels_every_dialog_on_windows() {
            let _host = as_host(Host::Windows);
            for (scene, key) in DIALOGS {
                let mut rt = quiet(scene);
                crate::registry::testing::key(&mut rt, Key::Escape);
                nothing_done(&rt, key);
                assert!(!rt.state.record.quit.asking(), "{key}: not quitting");
            }
        }

        /// Under the Windows host, Return presses each dialog's default button: Cancel where the
        /// dialog destroys something (the tool's, the device's, the quit's), Boot N where the
        /// host admits some.
        #[test]
        fn return_presses_every_dialogs_default_on_windows() {
            let _host = as_host(Host::Windows);
            for (scene, key) in DIALOGS {
                let mut rt = quiet(scene);
                crate::registry::testing::key(&mut rt, Key::Enter);
                if key == "admission" {
                    assert_eq!(rt.state.actions, [crate::Action::BootNow(vec!["pixel_9".into()])], "Boot 1 booted the first");
                    assert!(info(&rt, "admission-sheet").is_none(), "answered");
                } else {
                    nothing_done(&rt, key);
                    assert!(!rt.state.record.quit.asking(), "{key}: not quitting");
                }
            }
        }

        /// The focus rectangle is keyboard focus's: shown after Tab, not after a click.
        #[test]
        fn the_focus_rectangle_shows_after_tab_and_not_after_a_click() {
            let _host = as_host(Host::Windows);
            let mut rt = window(crate::demo);
            press(&mut rt, "device-row:B2");
            let clicked = focused(&rt).expect("the click focused the row");
            assert_eq!(clicked.key.as_deref(), Some("device-row:B2"));
            assert!(!clicked.focus_visible, "no rectangle after a click");
            key(&mut rt, Key::Tab);
            let tabbed = focused(&rt).expect("Tab moved focus");
            assert!(tabbed.focus_visible, "the rectangle shows after Tab on {:?}", tabbed.key);
            assert!(crate::host_look::windows_controls());
        }
    }
}
