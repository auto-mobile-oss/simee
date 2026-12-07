//! The main window's menu bar on Windows (#2018, #2008 "Menus"): File, View, Device and Help in
//! the title band, at the leading end of the stage's top area, as File Explorer and Windows
//! Terminal keep theirs in the window rather than in a global bar. macOS keeps its own menu bar
//! (`panes::sync_menu`) and draws none of this; Linux keeps its native frame and none either.
//!
//! - **Data:** every menu is built from the same [`MenuEntry`] items the macOS menus install
//!   (`panes::menu`, `panes::app_menu`), plus File's New Device and Exit, View's Full Screen, the
//!   device menu's actions (`device_menu::entries`) and Help. They are rebuilt every frame from the
//!   window's state, so checked and enabled states follow the panes as `panes::sync_menu`'s do.
//! - **Keyboard** (Rune's `on_menu_bar_key`, which tracks the lone-Alt tap, F10 and Alt+letter, and
//!   the access-key cues, #2007): Alt pressed and released on its own, or F10, focuses the bar and
//!   underlines the access keys; Alt+letter
//!   opens that menu; ← and → move between menus, ↓ or Return opens one, ↑ ↓ move in it, a
//!   letter picks its item, Escape steps back.
//! - **Narrow windows:** where the stage is too narrow for the four titles, one menu button opens
//!   a list of the menus instead.
//!
//! The pop-out's menu (`popout::menu`) is not here yet: a follow-up adds it to the pop-out's band.

use rune::tok::{Theme, radius};
use rune::{Align, Color, El, Icon, Key, KeyEvent, Side, Span, Tx, col, el, row, text};

use crate::State;
use crate::device_menu::{self, Entry, Facts, Pick};
use crate::host_terms::Host;
use crate::panes::MenuEntry;

/// The menus, in order: title and access key.
pub const MENUS: [(&str, char); 4] = [("File", 'f'), ("View", 'v'), ("Device", 'd'), ("Help", 'h')];

/// Below this much stage width the four titles fold into one menu button.
pub const COMPACT_BELOW: f32 = 640.0;

/// The menu button's key in a narrow window.
pub const BUTTON_KEY: &str = "menubar-button";

/// The open menu's key, wherever it is anchored.
pub const MENU_KEY: &str = "menubar-menu";

/// Where the documentation lives.
pub const DOCS_URL: &str = "https://simee.dev/docs/desktop/";

/// The menu button's glyph: three lines, drawn by simee on every host.
static MENU_GLYPH: Icon = Icon {
    name: "simee-menubar-menu",
    view: 24.0,
    body: r#"<path d="M4 7h16M4 12h16M4 17h16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/>"#,
};

/// The bar's own state (kept in `State::panes`, never saved).
#[derive(Debug, Default)]
pub struct Bar {
    /// The menu whose title the keyboard is on (Alt or F10), when the bar has focus.
    pub focused: Option<usize>,
    /// What is open: a menu, or (the narrow window's button) the list of menus.
    pub open: Option<Open>,
    /// The open menu's highlighted row (the keyboard's), an index into its rows.
    pub line: Option<usize>,
    /// The access keys are underlined: the keyboard reached the bar.
    pub cues: bool,
}

/// What the bar has open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Open {
    Menu(usize),
    /// The narrow window's menu button: the menus as a list.
    Overview,
}

/// One item of a menu: the shared [`MenuEntry`], whether it can be picked now (and why not), and
/// its access key.
pub struct Line {
    pub entry: MenuEntry<State>,
    pub why: Option<String>,
    pub access: Option<char>,
}

impl Line {
    fn new(entry: MenuEntry<State>) -> Line {
        Line { entry, why: None, access: None }
    }

    pub fn enabled(&self) -> bool {
        self.why.is_none()
    }
}

/// One row of a menu.
pub enum Row {
    Line(Line),
    Separator,
}

/// One menu: its title (its access key is [`MENUS`]') and rows.
pub struct Menu {
    pub title: &'static str,
    pub rows: Vec<Row>,
}

impl Menu {
    #[cfg(test)]
    pub fn lines(&self) -> impl Iterator<Item = &Line> {
        self.rows.iter().filter_map(|r| match r {
            Row::Line(l) => Some(l),
            Row::Separator => None,
        })
    }
}

/// Whether the main window draws the bar: on Windows (or a scene emulating it), in every layout
/// whose stage has its top area (the grid's band is its own and has no room yet).
pub fn shown(s: &State) -> bool {
    crate::window_frame::host() == Host::Windows && s.layout != crate::layouts::Layout::Grid
}

/// Whether the stage is too narrow for the titles, so one menu button stands in for them.
pub fn compact(s: &State) -> bool {
    use crate::panes::{Side, shown as pane_shown, shown_width};
    let w = s.panes.window_w.get();
    if w <= 0.0 {
        return false;
    }
    let taken: f32 =
        [Side::Sidebar, Side::Inspector].into_iter().filter(|&side| pane_shown(s, side)).map(|side| shown_width(s, side)).sum();
    w - taken < COMPACT_BELOW
}

/// A menu entry of the bar's own (not one macOS installs).
fn entry(
    id: &'static str,
    title: impl Into<String>,
    menu: &'static str,
    shortcut: &str,
    action: fn(&mut State, &mut Tx),
) -> MenuEntry<State> {
    MenuEntry { id, title: title.into(), menu: Some(menu), shortcut: shortcut.to_owned(), checked: false, action }
}

/// The four menus as the window is now.
pub fn menus(s: &State) -> Vec<Menu> {
    let host = crate::window_frame::host();
    let quit = host.terms().quit;
    // File: New Device, Settings (macOS's app menu item), Exit.
    let mut file = vec![Row::Line(Line::new(entry("file-new-device", "New Device…", "File", "", |s, _| crate::new_device::open(s))))];
    file.extend(crate::panes::app_menu_on(host).into_iter().map(|e| Row::Line(Line::new(MenuEntry { menu: Some("File"), ..e }))));
    file.push(Row::Separator);
    let mut exit = Line::new(entry("file-exit", quit, "File", "alt+f4", exit));
    exit.access = Some('x');
    file.push(Row::Line(exit));

    // View: macOS's View menu, then Full Screen.
    let mut view: Vec<Row> = crate::panes::menu_on(s, host).into_iter().map(|e| Row::Line(Line::new(e))).collect();
    view.push(Row::Separator);
    let mut full = entry("view-full-screen", "Full Screen", "View", "f11", |_, tx| tx.toggle_full_screen());
    full.checked = crate::panes::window_placement().is_some_and(|p| p.full_screen);
    view.push(Row::Line(Line::new(full)));

    let help = vec![
        Row::Line(Line::new(entry("help-docs", "simee Help", "Help", "f1", open_docs))),
        Row::Separator,
        Row::Line(Line::new(entry("help-about", "About simee", "Help", "", |s, _| {
            s.status = Some(format!("simee desktop {}", env!("CARGO_PKG_VERSION")));
        }))),
    ];

    let rows = [file, view, device(s), help];
    MENUS
        .iter()
        .zip(rows)
        .map(|(&(title, _), mut rows)| {
            assign_access(&mut rows);
            Menu { title, rows }
        })
        .collect()
}

/// Help > simee Help, and F1 on Windows: the documentation in the browser.
pub fn open_docs(s: &mut State, tx: &mut Tx) {
    if let Err(e) = tx.open_url(DOCS_URL) {
        s.status = Some(format!("couldn't open the documentation: {e:?}"));
    }
}

/// Exit: as the window's close button, asking first when a kept ring would go.
fn exit(s: &mut State, tx: &mut Tx) {
    if crate::record::may_quit(s) {
        tx.quit();
    } else {
        tx.request_poll();
    }
}

/// The Device menu: the device menu's actions for the selected device, its groups kept; one
/// dimmed line when no device is selected.
fn device(s: &State) -> Vec<Row> {
    let Some(d) = s.selected_info() else {
        let mut none = Line::new(entry("device-none", "No Device Selected", "Device", "", |_, _| {}));
        none.why = Some("Select a device in the list".into());
        return vec![Row::Line(none)];
    };
    let line = |i: &device_menu::Item| {
        let shortcut = if i.pick == Pick::OwnWindow { crate::shortcut_label::POP_OUT.spelling_on(crate::window_frame::host()) } else { "" };
        let mut e = entry(device_id(i.pick), i.label.clone(), "Device", shortcut, device_action(i.pick));
        e.checked = i.checked;
        Row::Line(Line { entry: e, why: i.why.clone(), access: Some(i.letter) })
    };
    let mut rows = Vec::new();
    for e in device_menu::entries(d, Facts::of(s, &d.udid)) {
        match e {
            Entry::Item(i) => rows.push(line(&i)),
            Entry::Submenu { items, .. } => rows.extend(items.iter().map(line)),
            Entry::Separator => rows.push(Row::Separator),
        }
    }
    rows
}

/// A device action's entry id.
fn device_id(p: Pick) -> &'static str {
    match p {
        Pick::MainWindow => "device-main-window",
        Pick::OwnWindow => "device-own-window",
        Pick::SplitRight => "device-split-right",
        Pick::SplitBelow => "device-split-below",
        Pick::Rename => "device-rename",
        Pick::Duplicate => "device-duplicate",
        Pick::Boot => "device-boot",
        Pick::ShutDown => "device-shutdown",
        Pick::Restart => "device-restart",
        Pick::Erase => "device-erase",
        Pick::Reveal => "device-reveal",
        Pick::Copy => "device-copy",
        Pick::Delete => "device-delete",
    }
}

/// A device action as a [`MenuEntry`]'s plain function: the device menu's pick for the selected
/// device.
fn device_action(p: Pick) -> fn(&mut State, &mut Tx) {
    macro_rules! picks {
        ($($name:ident),*) => {
            match p {
                $(Pick::$name => {
                    fn act(s: &mut State, tx: &mut Tx) {
                        pick_device(s, Pick::$name, tx);
                    }
                    act
                })*
            }
        };
    }
    picks!(MainWindow, OwnWindow, SplitRight, SplitBelow, Rename, Duplicate, Boot, ShutDown, Restart, Erase, Reveal, Copy, Delete)
}

fn pick_device(s: &mut State, p: Pick, tx: &mut Tx) {
    if let Some(udid) = s.selected.clone() {
        device_menu::pick(s, &udid, p, tx);
    }
}

/// Gives each line without an access key the first letter of its title no earlier line of the
/// menu has.
fn assign_access(rows: &mut [Row]) {
    let mut used: Vec<char> = rows
        .iter()
        .filter_map(|r| match r {
            Row::Line(l) => l.access,
            Row::Separator => None,
        })
        .collect();
    for r in rows.iter_mut() {
        if let Row::Line(l) = r
            && l.access.is_none()
        {
            l.access = l.entry.title.chars().map(|c| c.to_ascii_lowercase()).find(|c| c.is_ascii_alphabetic() && !used.contains(c));
            used.extend(l.access);
        }
    }
}

/// The byte range of `access` in `title` (case-insensitive), to underline.
pub fn access_range(title: &str, access: char) -> Option<(usize, usize)> {
    title.char_indices().find(|(_, c)| c.eq_ignore_ascii_case(&access)).map(|(i, c)| (i, i + c.len_utf8()))
}

/// `title` with its access key underlined while the cues show.
fn label_text(title: &str, access: Option<char>, cues: bool, color: Color) -> El {
    let t = text(title.to_owned()).font(crate::type_ramp::body()).color(color);
    match access.filter(|_| cues).and_then(|a| access_range(title, a)) {
        Some((start, end)) => t.spans(vec![Span { underline: Some(color), ..Span::new(start, end) }]),
        None => t,
    }
}

/// A title's key: `menubar-title-view`.
pub fn title_key(i: usize) -> String {
    format!("menubar-title-{}", MENUS[i].0.to_ascii_lowercase())
}

/// What the keyboard focuses for menu `i`: its title, or the narrow window's button.
fn focus_key(s: &State, i: usize) -> String {
    if compact(s) { BUTTON_KEY.to_owned() } else { title_key(i) }
}

/// A line's key: `menubar-item-view-logs`.
pub fn line_key(id: &str) -> String {
    format!("menubar-item-{id}")
}

/// Whether the access keys are underlined: the keyboard reached the bar, or Rune says so (Alt held
/// over the bar, Windows' "Underline access keys when available").
fn cues(bar: &Bar) -> bool {
    bar.cues || rune::runtime::keyboard_cues_visible()
}

/// The bar for the stage's top area, at its leading end; `None` where the window draws none.
pub fn band(s: &State) -> Option<El> {
    if !shown(s) {
        return None;
    }
    let t = crate::host_look::current().theme();
    let bar = &s.panes.bar;
    let cues = cues(bar);
    let lit = |on: bool| if on { t.hover } else { Color::TRANSPARENT };
    let cell = |key: String| {
        row().key(key).role("menuitem").h(28.0).px(10.0).center_y().radius(radius::SM).focusable(true).tab_index(-1).hover(t.hover)
    };
    // Focus leaving the bar (a press elsewhere) with no menu open takes its keyboard state along.
    let band = row()
        .key("menubar")
        .role("menubar")
        .label("Menu bar")
        .min_w(0.0)
        .center_y()
        .on_key(bar_key)
        .on_menu_bar_key(menu_bar_key)
        .on_focus_within_change(|s: &mut State, within: bool, _: &mut Tx| {
            if !within && s.panes.bar.open.is_none() {
                leave(s);
            }
        });
    if compact(s) {
        let on = bar.open.is_some() || bar.focused.is_some();
        let button = cell(BUTTON_KEY.to_owned())
            .label("Menu")
            .help("Menu")
            .help_keys(["Alt".to_owned()])
            .fill(lit(on))
            .on_press(|s: &mut State| toggle(s, Open::Overview))
            .child(rune::icon(&MENU_GLYPH, 16.0).color(t.text));
        return Some(band.child(button));
    }
    let titles = MENUS.iter().enumerate().map(|(i, &(title, access))| {
        let on = bar.open == Some(Open::Menu(i)) || bar.focused == Some(i);
        cell(title_key(i)).label(title).fill(lit(on)).on_press(move |s: &mut State| toggle(s, Open::Menu(i))).child(label_text(
            title,
            Some(access),
            cues,
            t.text,
        ))
    });
    Some(band.children(titles))
}

/// The open menu, under its title (or the menu button), over the window.
pub fn dropdown(s: &State, t: Theme) -> Option<El> {
    if !shown(s) {
        return None;
    }
    let bar = &s.panes.bar;
    let open = bar.open?;
    let anchor = match open {
        Open::Menu(i) => focus_key(s, i),
        Open::Overview => BUTTON_KEY.to_owned(),
    };
    let card = col()
        .key(MENU_KEY)
        .role("menu")
        .min_w(240.0)
        .padding(4.0)
        .gap(1.0)
        .radius(radius::MD)
        .fill(t.card)
        .border(1.0, t.card_border)
        .shadow(6.0, 18.0, Color::BLACK.alpha(0.45))
        .anchored(anchor, Side::Bottom, Align::Start, 2.0)
        .modal(true, close)
        .on_key_preview(menu_key)
        // The modal card hides the bar from Rune's Alt and F10, so it takes them while it is open.
        .on_menu_bar_key(menu_bar_key);
    let card = match open {
        Open::Overview => card.label("Menu").children(MENUS.iter().enumerate().map(|(i, &(title, access))| {
            let lit = bar.line == Some(i);
            let line = row()
                .key(format!("menubar-overview-{}", title.to_ascii_lowercase()))
                .role("menuitem")
                .label(title)
                .w_full()
                .h(28.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(radius::SM)
                .focusable(true)
                .hover(t.hover)
                .fill(if lit { t.hover } else { Color::TRANSPARENT })
                .on_press(move |s: &mut State| open_menu(s, i, false))
                .child(label_text(title, Some(access), cues(bar), t.text).grow(1.0))
                .child(rune::icon(&crate::icons::CHEVRON_RIGHT, 12.0).color(t.text_secondary));
            if lit { line.autofocus() } else { line }
        })),
        Open::Menu(i) => {
            let menus = menus(s);
            let menu = menus.into_iter().nth(i)?;
            let rows = menu.rows.iter().enumerate().map(|(n, r)| match r {
                Row::Separator => el().w_full().h(1.0).my(3.0).fill(t.separator),
                Row::Line(l) => line(l, bar.line == Some(n), cues(bar), s.dark, t),
            });
            card.label(menu.title).children(rows.collect::<Vec<_>>())
        }
    };
    Some(card)
}

/// One item's line: a check slot, its title (access key underlined while the cues show) and its
/// shortcut in the host's spelling; dimmed, with the reason as its tooltip, when it can't be
/// picked.
fn line(l: &Line, lit: bool, cues: bool, dark: bool, t: Theme) -> El {
    let e = &l.entry;
    let enabled = l.enabled();
    let color = if enabled { t.text } else { t.text_secondary.alpha(0.55) };
    let mark = el().w(12.0).min_w(12.0).h(12.0).center().children(
        e.checked.then(|| el().key(format!("{}-checked", line_key(e.id))).size(6.0, 6.0).radius(3.0).fill(rune::tok::accent(0, dark))),
    );
    let shortcut = (!e.shortcut.is_empty())
        .then(|| text(crate::shortcut_label::label(&e.shortcut)).font(crate::type_ramp::label()).color(t.text_secondary).ml(24.0));
    let row = row()
        .key(line_key(e.id))
        .role("menuitem")
        .label(e.title.clone())
        .help(l.why.clone().unwrap_or_else(|| e.title.clone()))
        .checked(e.checked)
        .disabled(!enabled)
        .w_full()
        .h(28.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(radius::SM)
        .child(mark)
        .child(label_text(&e.title, l.access, cues, color).grow(1.0).min_w(0.0).truncate())
        .children(shortcut);
    if !enabled {
        return row;
    }
    let action = e.action;
    let row = row.focusable(true).hover(t.hover).fill(if lit { t.hover } else { Color::TRANSPARENT }).on_press_tx(
        move |s: &mut State, tx: &mut Tx| {
            leave(s);
            action(s, tx);
            tx.request_poll();
        },
    );
    if lit { row.autofocus() } else { row }
}

// ----- state changes ------------------------------------------------------------------------------

/// Closes everything and gives the keyboard back.
fn leave(s: &mut State) {
    let bar = &mut s.panes.bar;
    (bar.focused, bar.open, bar.line, bar.cues) = (None, None, None, false);
}

/// The modal's dismissal (a press outside, Escape): closes everything.
fn close(s: &mut State) {
    leave(s);
}

/// A press on a title or the menu button: opens what it opens, or closes it when it is open.
fn toggle(s: &mut State, what: Open) {
    if s.panes.bar.open == Some(what) {
        leave(s);
        return;
    }
    let bar = &mut s.panes.bar;
    (bar.open, bar.line, bar.cues) = (Some(what), None, false);
    bar.focused = match what {
        Open::Menu(i) => Some(i),
        Open::Overview => Some(0),
    };
}

/// Opens menu `i`; from the keyboard (`keys`), with its first item highlighted and the cues on.
pub fn open_menu(s: &mut State, i: usize, keys: bool) {
    let first = if keys { menus(s).get(i).and_then(|m| first_line(&m.rows, None, 1)) } else { None };
    let bar = &mut s.panes.bar;
    (bar.open, bar.focused, bar.line) = (Some(Open::Menu(i)), Some(i), first);
    bar.cues |= keys;
}

/// Alt or F10: focuses the bar (its first title), or leaves it when it has focus.
fn toggle_focus(s: &mut State, tx: &mut Tx) {
    if s.panes.bar.focused.is_some() || s.panes.bar.open.is_some() {
        leave(s);
        tx.blur();
        return;
    }
    let bar = &mut s.panes.bar;
    (bar.focused, bar.cues) = (Some(0), true);
    tx.focus(focus_key(s, 0), true);
}

/// The next enabled line after `from` (`step` 1) or before it (`step` -1), wrapping; the first
/// (or last) with no `from`.
fn first_line(rows: &[Row], from: Option<usize>, step: isize) -> Option<usize> {
    let n = rows.len() as isize;
    if n == 0 {
        return None;
    }
    let start = from.map_or(if step > 0 { -1 } else { n }, |f| f as isize);
    (1..=n).map(|k| (start + step * k).rem_euclid(n) as usize).find(|&i| matches!(&rows[i], Row::Line(l) if l.enabled()))
}

/// Which menu has `c` as its access key.
fn menu_for(c: char) -> Option<usize> {
    MENUS.iter().position(|&(_, a)| a == c.to_ascii_lowercase())
}

/// The single character a plain press typed.
fn typed(k: &KeyEvent) -> Option<char> {
    if k.mods.cmd || k.mods.ctrl || k.mods.alt {
        return None;
    }
    match &k.key {
        Key::Text(t) => {
            let mut chars = t.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) => Some(c.to_ascii_lowercase()),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The letter of an Alt+letter press (not AltGr, which is Ctrl+Alt on Windows).
fn alt_letter(k: &KeyEvent) -> Option<char> {
    if !k.mods.alt || k.mods.ctrl || k.mods.cmd {
        return None;
    }
    let c = match &k.key {
        Key::Text(t) => t.chars().next()?,
        Key::Command(c) => *c,
        _ => return None,
    };
    c.is_ascii_alphabetic().then(|| c.to_ascii_lowercase())
}

/// Every key the window's root sees first. Rune now tracks the lone-Alt tap itself (a key between
/// Alt's press and release, a pointer press or focus loss disarms it), so it takes nothing.
pub fn preview(_: &mut State, _: &KeyEvent, _: &mut Tx) -> bool {
    false
}

/// Alt went to something other than the bar (an Alt-drag's two fingers, #1176): Rune's lone-Alt
/// tap is disarmed by the pointer press, so there is nothing left to cancel.
pub(crate) fn cancel_alt_tap(_: &mut State) {}

/// Whether a menu, sheet, form, the palette or Settings is up over the window: the bar's keys then
/// do nothing, as its menu would open beneath them.
fn covered(s: &State) -> bool {
    use crate::registry::{ViewCx, ViewSlot, views};
    let cx = ViewCx { t: rune::tok::theme(s.dark), live: true, stage_w: None };
    s.panes.toolbar_menu
        || s.sidebar.menu
        || s.admission.sheet.is_some()
        || [ViewSlot::WindowMenu, ViewSlot::WindowOverlay].into_iter().any(|slot| !views(slot, s, &cx).is_empty())
}

/// The bar's activation keys, from Rune's `on_menu_bar_key` (lone Alt's release, plain F10, and
/// Alt+letter nobody else took; Rune keeps them from a modal or inert subtree and from AltGr, IME
/// composition and chords). None of them do anything while something is up over the window
/// ([`covered`]).
fn menu_bar_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    if !shown(s) || covered(s) {
        return false;
    }
    if let Some(i) = alt_letter(k).and_then(menu_for) {
        open_menu(s, i, true);
        return true;
    }
    if matches!(k.key, Key::Modifier { .. }) || k.key == Key::Function(10) {
        toggle_focus(s, tx);
        return true;
    }
    false
}

/// The window's keys for the bar (from `panes::on_key`): while a title has focus [`bar_key`]'s
/// keys. Alt and F10 are Rune's ([`menu_bar_key`]).
pub fn on_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    if !shown(s) {
        return false;
    }
    // Focus went elsewhere with no menu open: the bar no longer has the keyboard.
    if s.panes.bar.open.is_none() && s.panes.bar.focused.is_some() && !tx.focus_within("menubar") {
        leave(s);
    }
    s.panes.bar.focused.is_some() && s.panes.bar.open.is_none() && bar_key(s, k, tx)
}

/// Keys while a title (or the menu button) has focus: ← → move between menus, ↓ Return or Space
/// opens the focused one, a menu's letter opens it, Escape leaves the bar.
fn bar_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(at) = s.panes.bar.focused else { return false };
    if s.panes.bar.open.is_some() {
        return false;
    }
    let compact = compact(s);
    match &k.key {
        Key::Left | Key::Right if !compact => {
            let step = if k.key == Key::Left { MENUS.len() - 1 } else { 1 };
            let next = (at + step) % MENUS.len();
            s.panes.bar.focused = Some(next);
            tx.focus(title_key(next), true);
            true
        }
        Key::Down | Key::Enter => {
            open_keys(s, at, compact);
            true
        }
        Key::Text(t) if t == " " => {
            open_keys(s, at, compact);
            true
        }
        Key::Escape => {
            leave(s);
            tx.blur();
            true
        }
        _ => match typed(k) {
            Some(c) => {
                if let Some(i) = menu_for(c) {
                    open_menu(s, i, true);
                }
                true
            }
            None => false,
        },
    }
}

/// Opens from the keyboard what the focused title (or the narrow window's button) opens.
fn open_keys(s: &mut State, at: usize, compact: bool) {
    if compact {
        let bar = &mut s.panes.bar;
        (bar.open, bar.line, bar.cues) = (Some(Open::Overview), Some(0), true);
    } else {
        open_menu(s, at, true);
    }
}

/// Keys while a menu is open (its preview, so they come before a focused item's own): ↑ ↓ move,
/// ← → switch menus, Return or Space picks, an access key picks its item, Escape goes back to the
/// bar, Alt alone leaves it. Every other key stays in the menu.
fn menu_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(open) = s.panes.bar.open else { return false };
    // Alt+letter opens that menu in this one's place.
    if let Some(i) = alt_letter(k).and_then(menu_for) {
        open_menu(s, i, true);
        return true;
    }
    if k.key == Key::Escape {
        let at = match open {
            Open::Menu(i) => i,
            Open::Overview => 0,
        };
        let bar = &mut s.panes.bar;
        (bar.open, bar.line, bar.focused, bar.cues) = (None, None, Some(at), true);
        tx.focus(focus_key(s, at), true);
        return true;
    }
    match open {
        Open::Overview => overview_key(s, k, tx),
        Open::Menu(i) => {
            let menus = menus(s);
            let Some(menu) = menus.get(i) else { return false };
            let line = s.panes.bar.line;
            match &k.key {
                Key::Down | Key::Up => {
                    let step = if k.key == Key::Down { 1 } else { -1 };
                    let next = first_line(&menu.rows, line, step);
                    s.panes.bar.line = next;
                    if let Some(Row::Line(l)) = next.map(|n| &menu.rows[n]) {
                        tx.focus(line_key(l.entry.id), true);
                    }
                }
                Key::Left | Key::Right if !compact(s) => {
                    let step = if k.key == Key::Left { MENUS.len() - 1 } else { 1 };
                    open_menu(s, (i + step) % MENUS.len(), true);
                    let first = s.panes.bar.line.and_then(|n| match &menus[(i + step) % MENUS.len()].rows[n] {
                        Row::Line(l) => Some(line_key(l.entry.id)),
                        Row::Separator => None,
                    });
                    if let Some(key) = first {
                        tx.focus_when_shown(key, true);
                    }
                }
                Key::Enter => pick_line(s, menu, line, tx),
                Key::Text(t) if t == " " => pick_line(s, menu, line, tx),
                _ => {
                    if let Some(c) = typed(k)
                        && let Some(n) = menu.rows.iter().position(|r| matches!(r, Row::Line(l) if l.access == Some(c)))
                    {
                        pick_line(s, menu, Some(n), tx);
                    }
                }
            }
            true
        }
    }
}

/// Picks row `n` of `menu` when it is an enabled line: closes the bar, then does what it says.
fn pick_line(s: &mut State, menu: &Menu, n: Option<usize>, tx: &mut Tx) {
    let Some(Row::Line(l)) = n.and_then(|n| menu.rows.get(n)) else { return };
    if !l.enabled() {
        return;
    }
    leave(s);
    (l.entry.action)(s, tx);
    tx.request_poll();
}

/// Keys in the narrow window's list of menus: ↑ ↓ move, Return, Space or → opens the highlighted
/// menu, a menu's letter opens it.
fn overview_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    let at = s.panes.bar.line.unwrap_or(0);
    let n = MENUS.len();
    let step = match &k.key {
        Key::Down => Some(1),
        Key::Up => Some(n - 1),
        _ => None,
    };
    if let Some(step) = step {
        let next = (at + step) % n;
        s.panes.bar.line = Some(next);
        tx.focus(format!("menubar-overview-{}", MENUS[next].0.to_ascii_lowercase()), true);
        return true;
    }
    let open = match &k.key {
        Key::Enter | Key::Right => Some(at),
        Key::Text(t) if t == " " => Some(at),
        _ => typed(k).and_then(menu_for),
    };
    if let Some(i) = open {
        open_menu(s, i, true);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Mods, Runtime};

    use crate::shortcut_label::as_host;

    fn window(scene: fn(&mut State), size: (f32, f32)) -> Runtime<State> {
        let mut s = crate::init();
        s.layout = crate::layouts::Layout::Panes;
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::admission::view, size, Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.on_key = Some(crate::on_key);
        rt.set_modifier_keys(true);
        settle(&mut rt);
        rt
    }

    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn key(rt: &mut Runtime<State>, key: Key, mods: Mods) {
        rt.key(KeyEvent { key, mods });
        settle(rt);
    }

    fn alt_tap(rt: &mut Runtime<State>) {
        let alt = Mods { alt: true, ..Mods::default() };
        key(rt, Key::Modifier { modifier: rune::Modifier::AltLeft, pressed: true }, alt);
        key(rt, Key::Modifier { modifier: rune::Modifier::AltLeft, pressed: false }, Mods::default());
    }

    fn alt(c: char) -> (Key, Mods) {
        (Key::Text(c.to_string()), Mods { alt: true, ..Mods::default() })
    }

    fn press(rt: &mut Runtime<State>, k: &str) {
        let (x, y) = rt.find(k).unwrap_or_else(|| panic!("{k} is on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }

    fn label(rt: &Runtime<State>, k: &str) -> Option<String> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k) && !e.exiting).and_then(|e| e.label)
    }

    const WIDE: (f32, f32) = (1340.0, 870.0);

    /// Every item of macOS's View menu and app menu is in the bar, under View and File, with its
    /// shortcut in Windows' spelling; File, View, Device and Help each have their access key.
    #[test]
    fn the_bar_lists_every_macos_menu_item() {
        let _h = as_host(Host::Windows);
        let s = {
            let mut s = crate::init();
            crate::demo(&mut s);
            s
        };
        let menus = menus(&s);
        assert_eq!(menus.iter().map(|m| m.title).collect::<Vec<_>>(), MENUS.map(|(t, _)| t).to_vec());
        let ids = |m: &Menu| m.lines().map(|l| l.entry.id).collect::<Vec<_>>();
        for e in crate::panes::menu(&s) {
            assert!(ids(&menus[1]).contains(&e.id), "View has {}", e.id);
        }
        for e in crate::panes::app_menu() {
            assert!(ids(&menus[0]).contains(&e.id), "File has {}", e.id);
        }
        assert!(ids(&menus[0]).contains(&"file-new-device") && ids(&menus[0]).contains(&"file-exit"));
        assert!(ids(&menus[1]).contains(&"view-full-screen"));
        assert!(ids(&menus[2]).contains(&"device-rename"), "the device menu's actions: {:?}", ids(&menus[2]));
        assert!(ids(&menus[3]).contains(&"help-docs") && ids(&menus[3]).contains(&"help-about"));
        let exit = menus[0].lines().find(|l| l.entry.id == "file-exit").expect("Exit");
        assert_eq!(exit.entry.title, "Exit");
        let sidebar = menus[1].lines().next().expect("the list's item");
        assert_eq!(crate::shortcut_label::label(&sidebar.entry.shortcut), "Ctrl+Shift+S");
        for m in &menus {
            let keys: Vec<char> = m.lines().filter_map(|l| l.access).collect();
            let mut unique = keys.clone();
            unique.dedup();
            unique.sort_unstable();
            unique.dedup();
            assert_eq!(unique.len(), keys.len(), "{}: access keys are unique: {keys:?}", m.title);
        }
    }

    #[test]
    fn access_keys_underline_their_letter() {
        assert_eq!(access_range("View", 'v'), Some((0, 1)));
        assert_eq!(access_range("Exit", 'x'), Some((1, 2)));
        assert_eq!(access_range("Help", 'q'), None);
    }

    /// The bar is in the title band on Windows: the four titles at the stage top area's leading
    /// end, clear of the caption buttons; Alt alone and F10 focus it (access keys underlined), and
    /// a second press leaves it.
    #[test]
    fn alt_and_f10_focus_the_bar() {
        let _h = as_host(Host::Windows);
        let mut rt = window(crate::demo, WIDE);
        for (i, (title, _)) in MENUS.iter().enumerate() {
            let k = title_key(i);
            let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(k.as_str())).unwrap_or_else(|| panic!("{title}")).rect;
            assert!(r[1] >= 0.0 && r[1] + r[3] <= crate::panes::title_h(), "{title} is in the title band: {r:?}");
            assert!(r[0] + r[2] <= WIDE.0 - crate::window_frame::trailing_on(Host::Windows), "{title}: clear of the caption buttons");
        }
        alt_tap(&mut rt);
        assert_eq!(rt.state.panes.bar.focused, Some(0));
        assert!(rt.state.panes.bar.cues, "access keys underlined");
        assert!(rt.elements().iter().any(|e| e.focused && e.key.as_deref() == Some("menubar-title-file")), "File has focus");
        key(&mut rt, Key::Right, Mods::default());
        assert_eq!(rt.state.panes.bar.focused, Some(1));
        alt_tap(&mut rt);
        assert_eq!(rt.state.panes.bar.focused, None, "Alt again leaves the bar");
        key(&mut rt, Key::Function(10), Mods::default());
        assert_eq!(rt.state.panes.bar.focused, Some(0), "F10 focuses it");
        key(&mut rt, Key::Escape, Mods::default());
        assert_eq!(rt.state.panes.bar.focused, None);
        // Alt held for a chord focuses nothing.
        let alt_mods = Mods { alt: true, ..Mods::default() };
        rt.key(KeyEvent { key: Key::Modifier { modifier: rune::Modifier::AltLeft, pressed: true }, mods: alt_mods });
        rt.key(KeyEvent { key: Key::Function(4), mods: alt_mods });
        key(&mut rt, Key::Modifier { modifier: rune::Modifier::AltLeft, pressed: false }, Mods::default());
        assert_eq!(rt.state.panes.bar.focused, None);
    }

    /// Alt+V opens View; picking the list's item hides the list, and the menu says so when it
    /// opens again; Frame Rate's check follows the HUD.
    #[test]
    fn alt_v_opens_view_and_its_items_follow_the_panes() {
        let _h = as_host(Host::Windows);
        let mut rt = window(crate::demo, WIDE);
        assert!(crate::panes::shown(&rt.state, crate::panes::Side::Sidebar));
        let (k, m) = alt('v');
        key(&mut rt, k, m);
        assert_eq!(rt.state.panes.bar.open, Some(Open::Menu(1)));
        assert_eq!(label(&rt, MENU_KEY).as_deref(), Some("View"));
        assert_eq!(label(&rt, "menubar-item-view-device-list").as_deref(), Some("Hide Device List"));
        press(&mut rt, "menubar-item-view-device-list");
        assert_eq!(rt.state.panes.bar.open, None, "a pick closes the menu");
        assert!(!crate::panes::shown(&rt.state, crate::panes::Side::Sidebar), "the list is hidden");
        let (k, m) = alt('v');
        key(&mut rt, k, m);
        assert_eq!(label(&rt, "menubar-item-view-device-list").as_deref(), Some("Show Device List"));
        assert!(rt.find("menubar-item-view-frame-rate-checked").is_none());
        // F picks Frame Rate by its access key.
        key(&mut rt, Key::Text("f".into()), Mods::default());
        assert!(rt.state.prefs.current.frame_rate, "Frame Rate is on");
        press(&mut rt, "menubar-title-view");
        assert!(rt.find("menubar-item-view-frame-rate-checked").is_some(), "checked as the HUD shows");
        key(&mut rt, Key::Escape, Mods::default());
        assert_eq!(rt.state.panes.bar.open, None);
        assert_eq!(rt.state.panes.bar.focused, Some(1), "Escape goes back to the bar");
    }

    /// Alt+V opens View and Escape closes it, back to View's title, with the keys paired physical
    /// and logical as the Windows host delivers them and sent the way the Windows smoke job sends
    /// them (Alt down, V down, V up, Alt up in one batch, then Escape).
    #[test]
    fn escape_closes_the_menu_alt_v_opened() {
        use rune::{PhysicalInput, PhysicalKeyCode as Code};
        let _h = as_host(Host::Windows);
        let mut rt = window(crate::demo, WIDE);
        let send = |rt: &mut Runtime<State>, code: Code, mods: Mods, pressed: bool, key: Key| {
            rt.physical_input(PhysicalInput::Modifiers(mods));
            let ev = PhysicalInput::Key { key: code, mods, pressed, repeat: false, text: None, consumed_mods: Mods::default() };
            rt.physical_key_input(ev, KeyEvent { key, mods }, None);
        };
        let alt = Mods { alt: true, ..Mods::default() };
        let none = Mods::default();
        send(&mut rt, Code::AltLeft, alt, true, Key::Modifier { modifier: rune::Modifier::AltLeft, pressed: true });
        send(&mut rt, Code::KeyV, alt, true, Key::Text("v".into()));
        send(&mut rt, Code::KeyV, alt, false, Key::Text("v".into()));
        send(&mut rt, Code::AltLeft, none, false, Key::Modifier { modifier: rune::Modifier::AltLeft, pressed: false });
        settle(&mut rt);
        assert_eq!(rt.state.panes.bar.open, Some(Open::Menu(1)), "Alt+V opened View");
        assert_eq!(label(&rt, MENU_KEY).as_deref(), Some("View"));
        assert_eq!(focused_key(&rt).as_deref(), Some("menubar-item-view-device-list"), "its first item has focus");
        send(&mut rt, Code::Escape, none, true, Key::Escape);
        send(&mut rt, Code::Escape, none, false, Key::Escape);
        settle(&mut rt);
        assert_eq!(rt.state.panes.bar.open, None, "Escape closed View");
        assert!(rt.find(MENU_KEY).is_none(), "the menu is gone");
        assert_eq!(rt.state.panes.bar.focused, Some(1), "Escape goes back to the bar");
        assert_eq!(focused_key(&rt).as_deref(), Some("menubar-title-view"));
    }

    /// The keyboard walks a menu: ↓ opens the focused title's menu on its first item, → moves to
    /// the next menu, and Return picks.
    #[test]
    fn arrows_walk_the_menus() {
        let _h = as_host(Host::Windows);
        let mut rt = window(crate::demo, WIDE);
        key(&mut rt, Key::Function(10), Mods::default());
        key(&mut rt, Key::Down, Mods::default());
        assert_eq!(rt.state.panes.bar.open, Some(Open::Menu(0)));
        assert_eq!(rt.state.panes.bar.line, Some(0), "New Device highlighted");
        key(&mut rt, Key::Right, Mods::default());
        assert_eq!(rt.state.panes.bar.open, Some(Open::Menu(1)));
        key(&mut rt, Key::Enter, Mods::default());
        assert_eq!(rt.state.panes.bar.open, None);
        assert!(!crate::panes::shown(&rt.state, crate::panes::Side::Sidebar), "Return picked Hide Device List");
    }

    /// A narrow window folds the titles into one menu button, whose list opens each menu.
    #[test]
    fn a_narrow_window_has_a_menu_button() {
        let _h = as_host(Host::Windows);
        let mut rt = window(crate::demo, (600.0, 700.0));
        assert!(rt.find(BUTTON_KEY).is_some(), "the menu button");
        assert!(rt.find("menubar-title-file").is_none());
        press(&mut rt, BUTTON_KEY);
        assert_eq!(rt.state.panes.bar.open, Some(Open::Overview));
        press(&mut rt, "menubar-overview-help");
        assert_eq!(rt.state.panes.bar.open, Some(Open::Menu(3)));
        assert!(rt.find("menubar-item-help-about").is_some());
        let (k, m) = alt('v');
        key(&mut rt, k, m);
        assert_eq!(rt.state.panes.bar.open, Some(Open::Menu(1)), "Alt+V opens View from the button");
    }

    /// macOS keeps its own menu bar: no bar in the window, and Alt, F10 and Alt+V do nothing to it.
    #[test]
    fn macos_draws_no_bar() {
        let _h = as_host(Host::Macos);
        let mut rt = window(crate::demo, WIDE);
        assert!(rt.find("menubar").is_none());
        assert!(rt.elements().iter().all(|e| !e.key.as_deref().is_some_and(|k| k.starts_with("menubar"))));
        alt_tap(&mut rt);
        key(&mut rt, Key::Function(10), Mods::default());
        let (k, m) = alt('v');
        key(&mut rt, k, m);
        assert_eq!(rt.state.panes.bar.focused, None);
        assert_eq!(rt.state.panes.bar.open, None);
        assert!(rt.find(MENU_KEY).is_none());
    }

    /// Alt's tap while a menu is open closes it (a second tap leaves the bar), through Rune's
    /// lone-Alt tap rather than the window's own key tracking (#2007).
    #[test]
    fn alt_tap_closes_an_open_menu() {
        let _h = as_host(Host::Windows);
        let mut rt = window(crate::demo, WIDE);
        let (k, m) = alt('v');
        key(&mut rt, k, m);
        assert_eq!(rt.state.panes.bar.open, Some(Open::Menu(1)));
        alt_tap(&mut rt);
        assert_eq!(rt.state.panes.bar.open, None, "Alt closed the menu");
        assert_eq!(rt.state.panes.bar.focused, None, "and left the bar");
    }

    /// The access keys' underline follows Rune's keyboard-cues setting (Windows' "Underline access
    /// keys when available", read in the view by `cues`) apart from the bar's own state.
    #[test]
    fn rune_keyboard_cues_are_not_the_bars_own_state() {
        let _h = as_host(Host::Windows);
        let mut rt = window(crate::demo, WIDE);
        assert!(!rt.keyboard_cues());
        rt.set_keyboard_cues(true);
        settle(&mut rt);
        assert!(rt.keyboard_cues(), "Rune reports the cues on");
        assert!(!rt.state.panes.bar.cues, "the bar's own state is untouched");
    }

    fn focused_key(rt: &Runtime<State>) -> Option<String> {
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
    }

    /// Alt+V typed into the focused device is the device's: Alt's release doesn't focus the bar.
    #[test]
    fn an_alt_chord_a_focused_device_takes_leaves_the_bar_alone() {
        let _h = as_host(Host::Windows);
        let mut rt = window(crate::demo, WIDE);
        press(&mut rt, "device-screen");
        assert_eq!(focused_key(&rt).as_deref(), Some("device-screen"));
        let alt_mods = Mods { alt: true, ..Mods::default() };
        key(&mut rt, Key::Modifier { modifier: rune::Modifier::AltLeft, pressed: true }, alt_mods);
        let (k, m) = alt('v');
        key(&mut rt, k, m);
        assert_eq!(rt.state.panes.bar.open, None, "the device took Alt+V");
        key(&mut rt, Key::Modifier { modifier: rune::Modifier::AltLeft, pressed: false }, Mods::default());
        assert_eq!(rt.state.panes.bar.focused, None, "Alt's release after a chord focuses nothing");
        assert_eq!(focused_key(&rt).as_deref(), Some("device-screen"), "the device keeps focus");
    }

    /// Alt held as the window loses focus (Alt+Tab): the release Rune sends then focuses nothing.
    #[test]
    fn alt_released_by_focus_loss_leaves_the_bar_alone() {
        let _h = as_host(Host::Windows);
        let mut rt = window(crate::demo, WIDE);
        let alt_mods = Mods { alt: true, ..Mods::default() };
        rt.physical_input(rune::PhysicalInput::Key {
            key: rune::PhysicalKeyCode::AltLeft,
            mods: alt_mods,
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Mods::default(),
        });
        settle(&mut rt);
        // What main's `on_focus` does as the window deactivates, before Rune releases held keys.
        rt.state.focused = false;
        rt.window_focus(false);
        settle(&mut rt);
        assert_eq!(rt.state.panes.bar.focused, None);
        assert!(!rt.state.panes.bar.cues);
    }

    /// Alt held for a two-finger drag on the phone's screen (#1176): its release focuses nothing,
    /// where the same press and release with no drag would.
    #[test]
    fn an_alt_drag_pinch_leaves_the_bar_alone() {
        let _h = as_host(Host::Windows);
        let mut rt = window(crate::demo, WIDE);
        let alt = |rt: &mut Runtime<State>, pressed: bool| {
            let mods = Mods { alt: pressed, ..Mods::default() };
            // The host's order: the modifier state first, then the key (the release's state is
            // already Alt-less, which Rune's lone-Alt tap allows for).
            rt.physical_input(rune::PhysicalInput::Modifiers(mods));
            rt.physical_input(rune::PhysicalInput::Key {
                key: rune::PhysicalKeyCode::AltLeft,
                mods,
                pressed,
                repeat: false,
                text: None,
                consumed_mods: Mods::default(),
            });
            settle(rt);
        };
        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("device-screen")).expect("the screen").rect;
        let (cx, cy) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        alt(&mut rt, true);
        rt.pointer_move(cx - 40.0, cy - 60.0);
        rt.pointer_down(cx - 40.0, cy - 60.0);
        rt.pointer_move(cx - 80.0, cy - 120.0);
        rt.pointer_up(cx - 80.0, cy - 120.0);
        settle(&mut rt);
        alt(&mut rt, false);
        assert_eq!(rt.state.panes.bar.focused, None, "the pinch's Alt focuses nothing");
        // The same Alt with no drag between is a tap.
        alt(&mut rt, true);
        alt(&mut rt, false);
        assert_eq!(rt.state.panes.bar.focused, Some(0), "an Alt tap focuses the bar");
    }

    /// F10, then a press elsewhere: the bar lets go, and Space and letters aren't its own.
    #[test]
    fn focus_leaving_the_bar_gives_its_keys_back() {
        let _h = as_host(Host::Windows);
        let mut rt = window(crate::demo, WIDE);
        key(&mut rt, Key::Function(10), Mods::default());
        assert_eq!(rt.state.panes.bar.focused, Some(0));
        press(&mut rt, "device-screen");
        assert_ne!(focused_key(&rt).as_deref(), Some("menubar-title-file"));
        assert_eq!(rt.state.panes.bar.focused, None, "the bar let go with focus");
        assert!(!rt.state.panes.bar.cues, "its access keys no longer underlined");
        // Whatever has focus now (or nothing), Space and a menu's letter open nothing.
        key(&mut rt, Key::Text(" ".into()), Mods::default());
        key(&mut rt, Key::Text("v".into()), Mods::default());
        assert_eq!(rt.state.panes.bar.open, None);
        // Stale state with focus elsewhere (no focus change heard) is dropped on the next key the
        // window hears (F5: the device passes it on).
        rt.state.panes.bar.focused = Some(0);
        rt.state.panes.bar.cues = true;
        key(&mut rt, Key::Function(5), Mods::default());
        assert_eq!(rt.state.panes.bar.focused, None);
        key(&mut rt, Key::Text(" ".into()), Mods::default());
        assert_eq!(rt.state.panes.bar.open, None, "Space isn't the bar's");
    }

    /// With a confirmation sheet, the palette or the new-device form up, F10, Alt and Alt+V do
    /// nothing to the bar.
    #[test]
    fn the_bar_ignores_its_keys_under_a_sheet_or_the_palette() {
        let _h = as_host(Host::Windows);
        fn confirm(s: &mut State) {
            let (udid, name) = (s.devices[0].udid.clone(), s.devices[0].name.clone());
            s.device_menu.confirm = Some(crate::device_menu::Confirm { udid, name, pick: Pick::Erase });
        }
        for open in [confirm as fn(&mut State), crate::palette::open, crate::new_device::open] {
            let mut rt = window(crate::demo, WIDE);
            open(&mut rt.state);
            settle(&mut rt);
            assert!(covered(&rt.state), "something is up over the window");
            key(&mut rt, Key::Function(10), Mods::default());
            assert_eq!(rt.state.panes.bar.focused, None, "F10");
            alt_tap(&mut rt);
            assert_eq!(rt.state.panes.bar.focused, None, "Alt");
            let (k, m) = alt('v');
            key(&mut rt, k, m);
            assert_eq!(rt.state.panes.bar.open, None, "Alt+V");
            assert!(rt.find(MENU_KEY).is_none());
        }
    }
}
