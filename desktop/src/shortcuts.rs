//! The keyboard shortcut cheat sheet and the keymap editor (part of #2501; AutoMobile's
//! `shell/ShortcutCheatSheet.kt` and `KeymapSettings.kt`).
//!
//! - **Cheat sheet**: ⌘/ (Ctrl+/ on Windows), or Help > Keyboard Shortcuts, draws every shortcut
//!   the window answers, grouped, each written for the host it is drawn for
//!   ([`crate::shortcut_label`]). Escape or ⌘/ again closes it.
//! - **Keymap editor**: the sheet's Customize… lists the shortcuts that can be rebound
//!   ([`REBINDABLE`]). Pressing one's chord records the next key press as its new chord; Escape
//!   cancels. A chord another shortcut (or the host: copy, paste, quit) already has is refused and
//!   says whose it is ([`bind`]); so is Ctrl+Alt on Windows, which is AltGr there
//!   ([`crate::shortcut_label::is_altgr_on`]). The changes are the settings' `keymap`
//!   ([`crate::settings::Settings::keymap`]), action id to chord in Rune's spelling, written like
//!   every other setting; Reset drops one, Reset All drops them all.
//!
//! What the sheet lists is data ([`rows_on`]) and so is its Help menu entry ([`menu_on`]), built
//! on every host so their tests run everywhere; installing the entry in the native menu is macOS's
//! (`panes::sync_menu`), and Windows' in-window bar draws the same entry ([`crate::menubar`]).
//!
//! A rebound shortcut takes effect where the window matches it through
//! [`crate::shortcut_label::Shortcut`] ([`bound`]). The other shortcuts are listed and fixed for
//! now: their handlers match their chords directly.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};

use rune::tok::{Theme, radius};
use rune::{Chord, Color, El, Key, KeyEvent, LiveRegion, Tx, col, el, row, text};

use crate::host_terms::Host;
use crate::panes::{MenuEntry, ViewItem};
use crate::shortcut_label::{self as sl, Shortcut, label_on, platform};
use crate::sidebar::PaneId;
use crate::{State, type_ramp};

/// The user's rebindings: an action's id ([`REBINDABLE`]) to its chord in Rune's spelling.
pub type Keymap = BTreeMap<String, String>;

/// The cheat sheet: ⌘/ on macOS, Ctrl+/ elsewhere. It is fixed, so the sheet and its editor can
/// always be reached.
pub const SHEET: Shortcut = Shortcut::new("mod+/");

/// The dialog's size in points.
const SIZE: (f32, f32) = (560.0, 560.0);

/// The dialog's title, and the Help menu item's.
pub const TITLE: &str = "Keyboard Shortcuts";

/// Where a shortcut is listed on the sheet, in the sheet's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    General,
    Panes,
    Device,
    View3d,
    Host,
}

impl Group {
    pub const ALL: [Group; 4] = [Group::General, Group::Panes, Group::Device, Group::View3d];

    pub fn id(self) -> &'static str {
        match self {
            Group::General => "general",
            Group::Panes => "panes",
            Group::Device => "device",
            Group::View3d => "view3d",
            Group::Host => "host",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Group::General => "General",
            Group::Panes => "Panes and windows",
            Group::Device => "Device",
            Group::View3d => "3D view",
            Group::Host => "The host's",
        }
    }
}

/// A shortcut the editor can rebind: its id in the keymap, what it does, its group and its
/// default chords.
#[derive(Clone, Copy, Debug)]
pub struct Rebindable {
    pub id: &'static str,
    pub name: &'static str,
    pub group: Group,
    pub shortcut: Shortcut,
}

/// The shortcuts whose handlers match through [`Shortcut`], so a rebinding takes effect there.
pub const REBINDABLE: [Rebindable; 5] = [
    Rebindable { id: "record", name: "Record or stop", group: Group::Device, shortcut: sl::RECORD },
    Rebindable { id: "pop-out", name: "Pop the device out, or back in", group: Group::Panes, shortcut: sl::POP_OUT },
    Rebindable { id: "split-right", name: "Split the pane right", group: Group::Panes, shortcut: sl::SPLIT_RIGHT },
    Rebindable { id: "split-down", name: "Split the pane down", group: Group::Panes, shortcut: sl::SPLIT_DOWN },
    Rebindable { id: "close-pane", name: "Close the split pane", group: Group::Panes, shortcut: sl::CLOSE_PANE },
];

/// The host's own chords on `h`: a rebinding may not take them.
fn host_chords(h: Host) -> Vec<(&'static str, &'static str)> {
    let mut v = vec![("Copy", "mod+c"), ("Paste", "mod+v"), ("Cut", "mod+x"), ("Undo", "mod+z"), ("Select all", "mod+a")];
    match h {
        Host::Macos => v.extend([("Close the window", "mod+w"), ("Quit", "mod+q"), ("Hide", "mod+h"), ("Minimize", "mod+m")]),
        // Ctrl+W is the sheet's own row there: it closes a pop-out.
        Host::Windows => v.push(("Exit", "alt+f4")),
        Host::Linux => v.extend([("Close the window", "mod+w"), ("Quit", "mod+q")]),
    }
    v
}

/// One line of the sheet: what a shortcut does and its chords on the host, in Rune's spelling.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// Its key's suffix: a [`Rebindable`]'s id, or the fixed shortcut's.
    pub id: String,
    pub name: String,
    pub group: Group,
    pub chords: Vec<String>,
    /// Whether the editor can rebind it.
    pub rebindable: bool,
    /// Whether the keymap changed it.
    pub changed: bool,
}

impl Row {
    fn fixed(id: impl Into<String>, name: impl Into<String>, group: Group, chords: Vec<String>) -> Row {
        Row { id: id.into(), name: name.into(), group, chords, rebindable: false, changed: false }
    }

    /// Its chords as `h` draws them: "⌘D", "Ctrl+D".
    pub fn labels_on(&self, h: Host) -> Vec<String> {
        self.chords.iter().map(|c| label_on(h, c)).collect()
    }
}

/// Why Ctrl+Alt can't be a shortcut on Windows, in the editor's refusal and the sheet's report of
/// a hand-edited chord alike.
const ALTGR_REASON: &str = "Ctrl+Alt is AltGr on Windows";

/// A rebindable shortcut's chord on `h` with `keymap` applied: the user's when it parses and `h`
/// allows it (not AltGr), else the default.
pub fn chord_of(keymap: &Keymap, r: &Rebindable, h: Host) -> String {
    match keymap.get(r.id) {
        Some(c) if Chord::parse(c).is_ok_and(|ch| !sl::is_altgr_on(h, &ch)) => canonical(c),
        _ => r.shortcut.spelling_on(h).to_owned(),
    }
}

/// `spelling` as Rune writes it back ("Mod + Shift + R" → "mod+shift+r"); itself when it doesn't
/// parse.
fn canonical(spelling: &str) -> String {
    Chord::parse(spelling).map(|c| c.to_string()).unwrap_or_else(|_| spelling.to_owned())
}

/// Every shortcut the window answers on `h`, `keymap` applied, in the sheet's order: by group,
/// then as listed. The host's own chords ([`Group::Host`]) are last; the sheet leaves them out.
pub fn rows_on(h: Host, keymap: &Keymap) -> Vec<Row> {
    let arrows = ["left", "right", "up", "down"];
    let mut rows = vec![
        Row::fixed("palette", "Command palette", Group::General, vec![sl::PALETTE.spelling_on(h).into()]),
        Row::fixed("settings", crate::settings_window::TITLE, Group::General, vec![sl::SETTINGS.spelling_on(h).into()]),
        Row::fixed("search", "Search devices", Group::General, vec![sl::SEARCH.spelling_on(h).into()]),
        Row::fixed("sheet", TITLE, Group::General, vec![SHEET.spelling_on(h).into()]),
        Row::fixed("help", "simee Help", Group::General, vec!["f1".into()]),
        Row::fixed("screenshot", "Save a screenshot", Group::Device, vec![sl::SCREENSHOT.spelling_on(h).into()]),
        Row::fixed("run-query", "Run the Database pane's query", Group::Device, vec![sl::RUN_QUERY.spelling_on(h).into()]),
        Row::fixed("view3d", "The 3D view", Group::View3d, vec![sl::VIEW3D.spelling_on(h).into()]),
        Row::fixed("face-on", "Face on", Group::View3d, vec![sl::FACE_ON.spelling_on(h).into()]),
        Row::fixed("flip", "Flip the device over", Group::View3d, vec![sl::FLIP.spelling_on(h).into()]),
        Row::fixed(
            "view3d-presets",
            "Three-quarter, front, side and back views",
            Group::View3d,
            ["1", "2", "4", "5"].map(|d| format!("mod+{d}")).to_vec(),
        ),
        Row::fixed("view3d-spin", "Turn the device", Group::View3d, vec!["mod+[".into(), "mod+]".into()]),
        Row::fixed("next-tab", "Next and previous tab (tabs layout)", Group::Panes, vec!["mod+tab".into(), "mod+shift+tab".into()]),
        Row::fixed("focus-pane", "Focus the split pane toward an arrow", Group::Panes, arrows.map(|a| sl::focus_pane_on(h, a)).to_vec()),
        Row::fixed("swap-pane", "Swap the split pane toward an arrow", Group::Panes, arrows.map(|a| sl::swap_pane_on(h, a)).to_vec()),
        Row::fixed(
            "sidebar-pane",
            "Show a sidebar pane by its place",
            Group::Panes,
            PaneId::ALL.into_iter().filter_map(PaneId::digit).map(|d| sl::sidebar_pane_on(h, d)).collect(),
        ),
    ];
    if h == Host::Windows {
        rows.push(Row::fixed("close-window", "Close a pop-out", Group::Panes, vec![sl::CLOSE_WINDOW.spelling_on(h).into()]));
        rows.push(Row::fixed("full-screen", "Full screen", Group::Panes, vec!["f11".into()]));
    }
    rows.extend(ViewItem::ALL.into_iter().map(|v| Row::fixed(v.id(), view_name(v), Group::Panes, vec![v.chord_on(h)])));
    rows.extend(REBINDABLE.iter().map(|r| Row {
        id: r.id.into(),
        name: r.name.into(),
        group: r.group,
        chords: vec![chord_of(keymap, r, h)],
        rebindable: true,
        changed: keymap.get(r.id).is_some_and(|c| canonical(c) != canonical(r.shortcut.spelling_on(h))),
    }));
    rows.extend(
        host_chords(h).into_iter().map(|(name, c)| Row::fixed(format!("host-{}", c.replace('+', "-")), name, Group::Host, vec![c.into()])),
    );
    rows.sort_by_key(|r| r.group);
    rows
}

/// A View menu item as the sheet names it, whether it is on or off.
fn view_name(v: ViewItem) -> String {
    match v {
        ViewItem::Sidebar => "Show or hide the device list".into(),
        ViewItem::Inspector => "Show or hide the panel".into(),
        ViewItem::Resources => "Resource mode".into(),
        ViewItem::Data(p) => format!("The {} pane", p.name()),
        ViewItem::FrameRate => "The framerate HUD".into(),
        ViewItem::TabsLayout => "The tabs layout".into(),
        ViewItem::Presentation => "Presentation mode".into(),
    }
}

/// Two shortcuts on the same keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// The rows' ids, the earlier one on the sheet first.
    pub ids: (String, String),
    pub names: (String, String),
    /// The chord, in Rune's spelling.
    pub chord: String,
}

/// Every pair of shortcuts on `h` that share keys with `keymap` applied: none with the defaults
/// (a test checks), one or more when a hand-edited keymap gives two the same chord.
pub fn conflicts_on(h: Host, keymap: &Keymap) -> Vec<Conflict> {
    let rows = rows_on(h, keymap);
    let chords: Vec<(&Row, Chord, &String)> =
        rows.iter().flat_map(|r| r.chords.iter().filter_map(move |c| Chord::parse(c).ok().map(|ch| (r, ch, c)))).collect();
    let mut out = Vec::new();
    for (i, (a, ca, spelling)) in chords.iter().enumerate() {
        for (b, cb, _) in &chords[i + 1..] {
            if a.id != b.id && ca.same_keys(cb, platform(h)) {
                out.push(Conflict {
                    ids: (a.id.clone(), b.id.clone()),
                    names: (a.name.clone(), b.name.clone()),
                    chord: (*spelling).clone(),
                });
            }
        }
    }
    out
}

/// A hand-edited keymap entry `h` doesn't take, so the default stays in force.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dropped {
    /// The shortcut's id and name.
    pub id: String,
    pub name: String,
    /// The chord the file has, in Rune's spelling.
    pub chord: String,
    /// Why, as the sheet says it.
    pub why: String,
}

impl Dropped {
    /// The sheet's line.
    pub fn message(&self) -> String {
        format!("dropped: {}", self.why)
    }
}

/// Every keymap entry [`chord_of`] ignores on `h` though it parses: Ctrl+Alt on Windows.
pub fn dropped_on(h: Host, keymap: &Keymap) -> Vec<Dropped> {
    REBINDABLE
        .iter()
        .filter_map(|r| {
            let chord = Chord::parse(keymap.get(r.id)?).ok()?;
            sl::is_altgr_on(h, &chord).then(|| Dropped {
                id: r.id.into(),
                name: r.name.into(),
                chord: chord.to_string(),
                why: ALTGR_REASON.into(),
            })
        })
        .collect()
}

/// Why a chord can't be bound.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No rebindable shortcut has this id.
    Unknown(String),
    /// Rune can't read the chord.
    Unreadable(String),
    /// A key alone, or with Shift alone, types: a shortcut needs ⌘, Ctrl or Alt, or a function key.
    Types(String),
    /// Ctrl+Alt on Windows, which is AltGr there and types (ł, €) ([`sl::is_altgr_on`]).
    AltGr(String),
    /// Another shortcut, or the host, has these keys: its name and the chord.
    Taken { by: String, chord: String },
}

impl Refusal {
    /// What the editor says, with the chord written for `h`.
    pub fn message_on(&self, h: Host) -> String {
        match self {
            Refusal::Unknown(id) => format!("No shortcut is called {id}"),
            Refusal::Unreadable(c) => format!("{c} isn't a key simee can bind"),
            Refusal::Types(c) => format!("{} types: add {} or Alt", label_on(h, c), sl::modifier_on(h, "mod")),
            Refusal::AltGr(c) => {
                format!("{} can't be bound: {ALTGR_REASON}, which types characters; use Ctrl+Shift or Alt instead", label_on(h, c))
            }
            Refusal::Taken { by, chord } => format!("{} is already {by}'s", label_on(h, chord)),
        }
    }
}

/// Binds the rebindable shortcut `id` to `spelling` on `h` in `keymap`, unless another shortcut
/// or the host has its keys, or it is Ctrl+Alt on Windows (AltGr). Binding the default drops the rebinding.
pub fn bind(keymap: &mut Keymap, h: Host, id: &str, spelling: &str) -> Result<(), Refusal> {
    let r = REBINDABLE.iter().find(|r| r.id == id).ok_or_else(|| Refusal::Unknown(id.into()))?;
    let chord = Chord::parse(spelling).map_err(|_| Refusal::Unreadable(spelling.into()))?;
    let spelling = chord.to_string();
    if !commands(&chord, h) {
        return Err(Refusal::Types(spelling));
    }
    if sl::is_altgr_on(h, &chord) {
        return Err(Refusal::AltGr(spelling));
    }
    let taken = rows_on(h, keymap)
        .into_iter()
        .filter(|row| row.id != id)
        .find(|row| row.chords.iter().filter_map(|c| Chord::parse(c).ok()).any(|c| c.same_keys(&chord, platform(h))));
    if let Some(row) = taken {
        return Err(Refusal::Taken { by: row.name, chord: spelling });
    }
    if canonical(r.shortcut.spelling_on(h)) == spelling {
        keymap.remove(id);
    } else {
        keymap.insert(id.into(), spelling);
    }
    Ok(())
}

/// Whether `chord` is a command rather than typing: it holds ⌘/Ctrl or Alt, or is a function key.
fn commands(chord: &Chord, h: Host) -> bool {
    use rune::{ChordKey, ChordMod};
    let mods = chord.mods_on(platform(h));
    matches!(chord.key(), ChordKey::Function(_))
        || mods.iter().any(|m| matches!(m, ChordMod::Primary | ChordMod::Ctrl | ChordMod::Alt | ChordMod::Super))
}

/// A key press in Rune's spelling on `h`, for the editor to record: "mod+shift+r". `None` for a
/// modifier alone or a key a chord can't name.
pub fn spell(k: &KeyEvent, h: Host) -> Option<String> {
    let key = match &k.key {
        Key::Command(c) => char_name(*c)?,
        Key::Text(t) => {
            let mut cs = t.chars();
            let c = cs.next()?;
            if cs.next().is_some() {
                return None;
            }
            char_name(c.to_ascii_lowercase())?
        }
        Key::Enter => "enter".into(),
        Key::Tab => "tab".into(),
        Key::Backspace => "backspace".into(),
        Key::Delete => "delete".into(),
        Key::Left => "left".into(),
        Key::Right => "right".into(),
        Key::Up => "up".into(),
        Key::Down => "down".into(),
        Key::Home => "home".into(),
        Key::End => "end".into(),
        Key::PageUp => "pageup".into(),
        Key::PageDown => "pagedown".into(),
        Key::Function(n) => format!("f{n}"),
        _ => return None,
    };
    let m = k.mods;
    let mut parts: Vec<&str> = Vec::new();
    if h == Host::Macos && m.ctrl {
        parts.push("ctrl");
    }
    if m.cmd || (h != Host::Macos && m.ctrl) {
        parts.push("mod");
    }
    if m.alt {
        parts.push("alt");
    }
    if m.shift {
        parts.push("shift");
    }
    parts.push(&key);
    Some(parts.join("+"))
}

/// A character key as a chord names it.
fn char_name(c: char) -> Option<String> {
    match c {
        ',' => Some("comma".into()),
        '+' => Some("plus".into()),
        ' ' => Some("space".into()),
        c if c.is_control() => None,
        c => Some(c.to_ascii_lowercase().to_string()),
    }
}

// ----- the keymap in force ------------------------------------------------------------------------

thread_local! {
    /// The keymap [`bound`] answers from (the window's, on the UI thread), and its chords as
    /// `'static` spellings, each interned once.
    static IN_FORCE: RefCell<(Keymap, Vec<(Shortcut, &'static str)>)> = RefCell::default();
    static INTERNED: RefCell<HashSet<&'static str>> = RefCell::default();
}

/// Makes `keymap` the one [`bound`] answers from on this thread. Cheap when it hasn't changed.
pub fn sync(keymap: &Keymap) {
    IN_FORCE.with(|cell| {
        let mut f = cell.borrow_mut();
        if f.0 == *keymap {
            return;
        }
        let h = sl::host();
        f.1 = REBINDABLE
            .iter()
            .filter(|r| keymap.contains_key(r.id))
            .map(|r| (r.shortcut, intern(chord_of(keymap, r, h))))
            .filter(|(s, c)| *c != s.spelling_on(h))
            .collect();
        f.0 = keymap.clone();
    });
}

/// The user's chord for `s` here, when they rebound it.
pub fn bound(s: Shortcut) -> Option<&'static str> {
    IN_FORCE.with(|cell| cell.borrow().1.iter().find(|(at, _)| *at == s).map(|(_, c)| *c))
}

/// A spelling that lives as long as the process: each distinct one is leaked once, and there are
/// as many as chords the user has bound.
fn intern(spelling: String) -> &'static str {
    INTERNED.with(|cell| {
        let mut set = cell.borrow_mut();
        if let Some(s) = set.get(spelling.as_str()) {
            return *s;
        }
        let s: &'static str = Box::leak(spelling.into_boxed_str());
        set.insert(s);
        s
    })
}

// ----- the window's state, keys and menu ----------------------------------------------------------

/// What the dialog shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Sheet,
    Editor,
}

/// The dialog's state in the main window.
#[derive(Clone, Debug, Default)]
pub struct Ui {
    /// The dialog's page while it shows.
    pub open: Option<Mode>,
    /// The rebindable shortcut whose next key press is recorded.
    pub recording: Option<&'static str>,
    /// Why the last recorded chord wasn't bound.
    pub refused: Option<String>,
}

/// Opens the cheat sheet, or closes it when it shows.
pub fn toggle(s: &mut State, _: &mut Tx) {
    s.shortcuts = match s.shortcuts.open {
        Some(_) => Ui::default(),
        None => Ui { open: Some(Mode::Sheet), ..Ui::default() },
    };
}

pub fn close(s: &mut State) {
    s.shortcuts = Ui::default();
}

/// Escape or a click outside the dialog (Rune's modal answers Escape before the window's keys):
/// stops a recording first, then closes.
fn dismiss(s: &mut State) {
    if s.shortcuts.recording.is_some() {
        s.shortcuts.recording = None;
        s.shortcuts.refused = None;
    } else {
        close(s);
    }
}

fn edit(s: &mut State) {
    s.shortcuts = Ui { open: Some(Mode::Editor), ..Ui::default() };
}

fn record(s: &mut State, id: &'static str) {
    s.shortcuts.recording = Some(id);
    s.shortcuts.refused = None;
}

fn reset(s: &mut State, id: &str) {
    s.prefs.current.keymap.remove(id);
    s.shortcuts.refused = None;
    sync(&s.prefs.current.keymap);
}

fn reset_all(s: &mut State) {
    s.prefs.current.keymap.clear();
    s.shortcuts.recording = None;
    s.shortcuts.refused = None;
    sync(&s.prefs.current.keymap);
}

/// ⌘/ anywhere in the main window; while the dialog shows, Escape, and every key while a chord
/// is being recorded. First in the window's keys, so a recorded chord reaches nothing else.
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    sync(&s.prefs.current.keymap);
    if let Some(id) = s.shortcuts.recording {
        if k.key == Key::Escape {
            s.shortcuts.recording = None;
        } else if let Some(spelling) = spell(k, sl::host()) {
            match bind(&mut s.prefs.current.keymap, sl::host(), id, &spelling) {
                Ok(()) => {
                    s.shortcuts.recording = None;
                    s.shortcuts.refused = None;
                    sync(&s.prefs.current.keymap);
                }
                Err(e) => s.shortcuts.refused = Some(e.message_on(sl::host())),
            }
        }
        tx.request_poll();
        return true;
    }
    if SHEET.matches(k) {
        toggle(s, tx);
        tx.request_poll();
        return true;
    }
    if s.shortcuts.open.is_some() && k.key == Key::Escape {
        close(s);
        tx.request_poll();
        return true;
    }
    false
}

/// Help > Keyboard Shortcuts, as `h` spells its chord: macOS's menu bar and Windows' in-window
/// one draw it.
pub fn menu_on(h: Host) -> MenuEntry<State> {
    MenuEntry {
        id: "help-shortcuts",
        title: TITLE.into(),
        menu: Some("Help"),
        shortcut: SHEET.spelling_on(h).into(),
        checked: false,
        action: toggle,
    }
}

/// [`menu_on`] for the build's host, which macOS installs.
#[cfg_attr(not(target_os = "macos"), expect(dead_code, reason = "only macOS installs the menu from the build host's spellings"))]
pub fn menu() -> MenuEntry<State> {
    menu_on(sl::host())
}

// ----- the dialog ---------------------------------------------------------------------------------

/// The cheat sheet or the editor over the main window while one is open.
pub fn overlay(s: &State, t: Theme) -> Option<El> {
    sync(&s.prefs.current.keymap);
    let mode = s.shortcuts.open?;
    let h = sl::shown();
    let body = match mode {
        Mode::Sheet => sheet(s, h, t),
        Mode::Editor => editor(s, h, t),
    };
    let title = row()
        .key("shortcuts-titlebar")
        .w_full()
        .h(crate::panes::title_h())
        .center()
        .child(text(TITLE).key("shortcuts-title").font(type_ramp::title()).color(t.text));
    let frame = col()
        .key("shortcuts-frame")
        .role("dialog")
        .label(TITLE)
        .w(SIZE.0)
        .h(SIZE.1)
        .radius(radius::LG)
        .fill(t.bg)
        .border(1.0, t.card_border)
        .shadow(8.0, 24.0, Color::BLACK.alpha(0.5))
        .clip_rounded(radius::LG)
        .child(title)
        .child(el().w_full().h(1.0).fill(t.separator))
        .child(
            col()
                .key(format!("shortcuts-page-{}", if mode == Mode::Sheet { "sheet" } else { "editor" }))
                .w_full()
                .padding(20.0)
                .gap(14.0)
                .child(body)
                .scroll(rune::ScrollSpec { stick_bottom: false })
                .grow(1.0)
                .shrink()
                .min_h(0.0),
        )
        .child(el().w_full().h(1.0).fill(t.separator))
        .child(footer(s, mode, t));
    Some(
        col()
            .key("shortcuts-scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(Color::BLACK.alpha(0.45))
            .center()
            .modal(false, dismiss)
            .child(frame),
    )
}

/// The cheat sheet: each group's shortcuts, the host's own left out.
fn sheet(s: &State, h: Host, t: Theme) -> El {
    let rows = rows_on(h, &s.prefs.current.keymap);
    let mut c = col().w_full().gap(16.0);
    for g in Group::ALL {
        let lines: Vec<El> = rows.iter().filter(|r| r.group == g).map(|r| sheet_line(r, h, t)).collect();
        if !lines.is_empty() {
            c = c.child(group(g, lines, t));
        }
    }
    c
}

fn group(g: Group, lines: Vec<El>, t: Theme) -> El {
    col()
        .key(format!("shortcuts-group-{}", g.id()))
        .w_full()
        .gap(6.0)
        .child(text(g.name()).font(type_ramp::label()).color(t.text_secondary).role("heading").label(g.name()))
        .children(lines)
}

fn sheet_line(r: &Row, h: Host, t: Theme) -> El {
    let keys = r.labels_on(h).join("  ");
    row()
        .key(format!("shortcuts-row-{}", r.id))
        .label(format!("{}: {keys}", r.name))
        .w_full()
        .gap(12.0)
        .center_y()
        .child(text(r.name.clone()).font(type_ramp::body()).color(t.text).grow(1.0).shrink().wrap())
        .child(keycaps(format!("shortcuts-keys-{}", r.id), &keys, r.changed, t))
}

fn keycaps(key: String, keys: &str, changed: bool, t: Theme) -> El {
    row()
        .key(key)
        .px(8.0)
        .h(22.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .child(text(keys.to_owned()).font(type_ramp::mono_caption()).color(if changed { crate::host_look::accent() } else { t.text }))
}

/// The editor: the rebindable shortcuts, each with its chord to press and Reset, the reason a
/// recorded chord was refused, and any conflict a hand-edited keymap left.
fn editor(s: &State, h: Host, t: Theme) -> El {
    let keymap = &s.prefs.current.keymap;
    let mut c = col().w_full().gap(10.0).child(note(
        "shortcuts-editor-note",
        format!(
            "Press a shortcut's keys to record new ones; Escape cancels. The others are fixed for now. {} shows this sheet.",
            label_on(h, SHEET.spelling_on(h))
        ),
        t,
    ));
    if let Some(why) = &s.shortcuts.refused {
        c = c.child(problem("shortcuts-refused", why.clone()));
    }
    for (i, x) in conflicts_on(h, keymap).iter().enumerate() {
        c = c.child(problem(
            &format!("shortcuts-conflict-{i}"),
            format!("{} and {} are both {}", x.names.0, x.names.1, label_on(h, &x.chord)),
        ));
    }
    for (i, d) in dropped_on(h, keymap).iter().enumerate() {
        c = c.child(problem(&format!("shortcuts-dropped-{i}"), d.message()));
    }
    for r in rows_on(h, keymap).into_iter().filter(|r| r.rebindable) {
        c = c.child(editor_line(s, &r, h, t));
    }
    c
}

fn editor_line(s: &State, r: &Row, h: Host, t: Theme) -> El {
    let id = REBINDABLE.iter().find(|x| x.id == r.id).map(|x| x.id).unwrap_or_default();
    let recording = s.shortcuts.recording == Some(id);
    let keys = r.labels_on(h).join("  ");
    let shown = if recording { "Type a shortcut…".to_owned() } else { keys.clone() };
    let chord = row()
        .key(format!("shortcuts-bind-{id}"))
        .role("button")
        .label(format!("{}: {keys}", r.name))
        .help(if recording { "Press the new keys, or Escape" } else { "Record new keys" })
        .checked(recording)
        .min_w(120.0)
        .h(26.0)
        .px(10.0)
        .center()
        .radius(radius::SM)
        .fill(if recording { crate::host_look::accent().alpha(0.25) } else { t.control_off })
        .on_press(move |s: &mut State| record(s, id))
        .child(text(shown).font(type_ramp::mono_caption()).color(if r.changed { crate::host_look::accent() } else { t.text }));
    row()
        .key(format!("shortcuts-edit-{id}"))
        .w_full()
        .gap(10.0)
        .center_y()
        .child(text(r.name.clone()).font(type_ramp::body()).color(t.text).grow(1.0).shrink().wrap())
        .child(chord)
        .child(button(&format!("shortcuts-reset-{id}"), "Reset", r.changed, t, move |s: &mut State| reset(s, id)))
}

fn footer(s: &State, mode: Mode, t: Theme) -> El {
    let bar = row().key("shortcuts-footer").w_full().padding(12.0).gap(8.0).center_y();
    match mode {
        Mode::Sheet => bar.child(el().grow(1.0)).child(button("shortcuts-customize", "Customize…", true, t, edit)),
        Mode::Editor => bar
            .child(button("shortcuts-reset-all", "Reset All", !s.prefs.current.keymap.is_empty(), t, reset_all))
            .child(el().grow(1.0))
            .child(button("shortcuts-done", "Done", true, t, |s: &mut State| {
                s.shortcuts = Ui { open: Some(Mode::Sheet), ..Ui::default() };
            })),
    }
}

fn note(key: &str, line: String, t: Theme) -> El {
    text(line).key(key.to_owned()).font(type_ramp::label()).color(t.text_secondary).wrap()
}

/// A refused chord or a conflict: announced as it appears.
fn problem(key: &str, line: String) -> El {
    text(line.clone())
        .key(key.to_owned())
        .role("status")
        .label(line)
        .live_region(LiveRegion::Polite)
        .font(type_ramp::label())
        .color(rune::tok::accent(2, true))
        .wrap()
}

fn button(key: &str, label: &str, enabled: bool, t: Theme, press: impl Fn(&mut State) + 'static) -> El {
    let b = row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .disabled(!enabled)
        .h(26.0)
        .px(12.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .child(text(label.to_owned()).font(type_ramp::label()).color(if enabled { t.text } else { t.text_secondary }));
    if enabled { b.on_press(press) } else { b }
}

// ----- scenes -------------------------------------------------------------------------------------

fn scene_on(s: &mut State, mode: Mode) {
    crate::demo(s);
    s.shortcuts = Ui { open: Some(mode), ..Ui::default() };
    // Ctrl+Alt is AltGr on Windows, so the rebinding is one every host can bind.
    s.prefs.current.keymap.insert("record".into(), "alt+shift+r".into());
    s.actions.clear();
    s.status = None;
}

/// `shortcuts`: the cheat sheet over the demo, Record rebound.
pub fn scene(s: &mut State) {
    scene_on(s, Mode::Sheet);
}

/// `shortcuts-editor`: the keymap editor, Record rebound.
pub fn editor_scene(s: &mut State) {
    scene_on(s, Mode::Editor);
}

/// `shortcuts-editor-refused`: the editor recording Split right, which was given the palette's
/// chord and refused.
pub fn refused_scene(s: &mut State) {
    scene_on(s, Mode::Editor);
    s.shortcuts.recording = Some("split-right");
    let h = sl::host();
    s.shortcuts.refused = bind(&mut s.prefs.current.keymap, h, "split-right", sl::PALETTE.spelling_on(h)).err().map(|e| e.message_on(h));
}

pub const SCENES: [crate::Scene; 3] =
    [("shortcuts", scene), ("shortcuts-editor", editor_scene), ("shortcuts-editor-refused", refused_scene)];

#[cfg(test)]
mod tests;
