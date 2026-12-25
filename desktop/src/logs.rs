//! The Logs pane's view of a log (#1468): Android's logcat and iOS's unified log in a monospaced
//! font, one line to a row without an ellipsis, scrolling both ways (the time and level gutter
//! staying in view), or wrapped, with each line colored by its level, a find box that marks its
//! matches (plain text or a regex, with case) and highlight rules kept in the settings.
//!
//! The rows are Rune's `virtual_rows`: only the lines in view and a little past them are built,
//! and a build reads the line it is for. What is worked out once per change of the log, not per
//! row or frame, is cached in [`LogView`]: each line's gutter and width ([`Index`]) and the
//! compiled find and rules ([`Marks`]). The log itself, its 300-line ring and its refresh are
//! [`crate::debug::Debug`]'s, unchanged.

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::tok::{self, TextStyle, Theme, radius, type_};
use rune::{Color, El, GrowthSpec, ScrollSpec, Span, TextEdit, Tx, col, row, text};
use serde::{Deserialize, Serialize};
use sim_core::logview::{Highlighter, Hit, Index, Level, Line, Mark, Rule, Tint};

use crate::debug::{Debug, Queue};
use crate::device_menu::row_menu::{self, Item, Open};
use crate::icons;

/// The log's font: the caption size, monospaced so the columns of a line up from row to row.
pub const FONT: TextStyle = type_::MONO_CAPTION.mono();

/// One column of [`FONT`], in points: what a line's width is measured in.
const ADVANCE: f32 = 7.3;

/// A row's height with its line on one line.
const ROW_H: f32 = 16.0;

/// Room around a row's text, and between its gutter and body.
const PAD: f32 = 4.0;
const GAP: f32 = 6.0;

/// What the pane keeps between runs, per window ([`crate::settings::Settings::logs`] and, for a
/// pop-out, `popout_logs`): wrap, the find box's options and the highlight rules. The text in
/// the find box is not kept.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LogPrefs {
    /// Long lines wrap; off, a line is one line and the pane scrolls sideways.
    pub wrap: bool,
    /// The find box and its rule match case.
    pub case: bool,
    /// The find box is a regex.
    pub regex: bool,
    pub rules: Vec<Rule>,
}

/// What a window's Logs pane holds: its prefs, the find box and what is worked out from them.
#[derive(Default)]
pub struct LogView {
    /// The lines the pane shows: the unified log's last read, or an Android guest's stream.
    pub logs: Vec<String>,
    /// Android `logs` reads submitted and not yet back: no more are asked for meanwhile.
    pub(crate) tail_pending: usize,
    /// Whether the guest log was being read at the last [`crate::debug::Debug`] due check: it
    /// reads at once when a pane showing it comes up, not at the next interval.
    pub(crate) log_on: bool,
    /// The reader has scrolled up from the newest line: the oldest lines stay, so what they read
    /// keeps its place while new lines arrive ([`LogView::keeps`]).
    pub(crate) held: bool,
    pub find: TextEdit,
    pub prefs: LogPrefs,
    /// The window's settings were read into `prefs` ([`sync_main`]).
    pub loaded: bool,
    /// The row menu (#2021): the line it was opened on, as the line read then (the log moves on).
    pub menu: Option<Open<String>>,
    index: RefCell<Option<Cached>>,
    /// Counts the logs the index was built for: the marks' key, so nothing hashes the lines.
    generation: Cell<u64>,
    marks: RefCell<Option<(u64, Rc<Marks>)>>,
}

/// The lines the pane keeps while it follows the newest one.
pub const LINES: usize = 300;
/// The most it keeps for a reader who has scrolled up: about 13 minutes of a busy simulator's log.
pub const HELD_LINES: usize = 10_000;

/// The compiled find and rules, and how many lines the find matches.
pub struct Marks {
    high: Highlighter,
    /// Why the find isn't a pattern.
    pub error: Option<String>,
    pub matching: usize,
}

/// The lines an index was built from, its key and the index.
struct Cached {
    key: u64,
    lines: Vec<String>,
    index: Rc<Index>,
}

fn hash_of(f: impl FnOnce(&mut DefaultHasher)) -> u64 {
    let mut h = DefaultHasher::new();
    f(&mut h);
    h.finish()
}

impl LogView {
    /// How many lines a follow read keeps now.
    pub(crate) fn keeps(&self) -> usize {
        if self.held { HELD_LINES } else { LINES }
    }

    /// `lines` read once: the same index until the log changes. A window rebuilds its view every
    /// device frame, so the check is a comparison against the lines the index was built from
    /// (it stops at the first difference, and a log that didn't change costs a memcmp), not a hash
    /// of every line.
    fn index(&self, lines: &[String]) -> (u64, Rc<Index>) {
        let mut cache = self.index.borrow_mut();
        if let Some(c) = cache.as_ref()
            && c.lines == lines
        {
            return (c.key, c.index.clone());
        }
        let key = self.generation.get() + 1;
        self.generation.set(key);
        let index = Rc::new(Index::build(lines));
        *cache = Some(Cached { key, lines: lines.to_vec(), index: index.clone() });
        (key, index)
    }

    /// The find and rules compiled for `lines`, again only when one of them or the log changed.
    fn marks(&self, lines: &[String], log_key: u64) -> (u64, Rc<Marks>) {
        let key = hash_of(|h| {
            (log_key, &self.find.text, self.prefs.case, self.prefs.regex).hash(h);
            for r in &self.prefs.rules {
                (&r.pattern, r.regex, r.case, r.tint).hash(h);
            }
        });
        let mut cache = self.marks.borrow_mut();
        if let Some((k, m)) = cache.as_ref()
            && *k == key
        {
            return (key, m.clone());
        }
        let (high, error) = Highlighter::new(&self.find.text, self.prefs.case, self.prefs.regex, &self.prefs.rules);
        let matching = if error.is_none() && !self.find.text.is_empty() { lines.iter().filter(|l| high.finds(l)).count() } else { 0 };
        let marks = Rc::new(Marks { high, error, matching });
        *cache = Some((key, marks.clone()));
        (key, marks)
    }

    /// Saves the find box as a rule in the next color, and empties the box. Returns whether it did.
    pub fn add_rule(&mut self) -> bool {
        let pattern = self.find.text.trim().to_owned();
        let added = self.add_rule_for(pattern, self.prefs.regex);
        if added {
            self.find = TextEdit::default();
        }
        added
    }

    /// Saves `pattern` as a rule in the next color, unless the rule is empty or already there.
    pub fn add_rule_for(&mut self, pattern: String, regex: bool) -> bool {
        if pattern.is_empty() || self.prefs.rules.iter().any(|r| r.pattern == pattern && r.regex == regex) {
            return false;
        }
        let tint = self.prefs.rules.last().map_or(Tint::Green, |r| r.tint.next());
        self.prefs.rules.push(Rule { pattern, regex, case: self.prefs.case, tint });
        true
    }

    /// Puts `text` in the find box, matched as written: in regex mode it is escaped first.
    pub fn find_literal(&mut self, text: &str) {
        let pattern = if self.prefs.regex { sim_core::logview::literal(text) } else { text.to_owned() };
        self.find = TextEdit::new(pattern);
    }

    pub fn remove_rule(&mut self, i: usize) {
        if i < self.prefs.rules.len() {
            self.prefs.rules.remove(i);
        }
    }
}

/// A window with a Logs pane: the main window and each pop-out.
pub trait LogHost: Queue {
    fn log_data(&self) -> &Debug;
    fn log_edit(&mut self) -> &mut LogView;
}

// ----- colors -----------------------------------------------------------------------------------

/// The accent behind each [`Level`]: quiet ones stay dim, a warning is orange, an error red.
fn level_color(level: Option<Level>, t: Theme) -> Color {
    match level {
        None | Some(Level::Info) => t.text,
        Some(Level::Verbose | Level::Debug) => t.text_secondary,
        Some(Level::Warn) => tok::accent(3, true),
        Some(Level::Error) => tok::accent(2, true),
        Some(Level::Fatal) => tok::accent(1, true),
    }
}

/// The gutter's color: the level's, with Info in green so it reads as a column.
fn gutter_color(level: Option<Level>, t: Theme) -> Color {
    match level {
        Some(Level::Info) => tok::accent(4, true),
        _ => level_color(level, t),
    }
}

/// The color behind a highlight rule's matches.
pub fn tint_color(tint: Tint) -> Color {
    match tint {
        Tint::Yellow => rune::oklch(0.85, 0.16, 95.0),
        Tint::Green => rune::oklch(0.75, 0.16, 150.0),
        Tint::Blue => rune::oklch(0.72, 0.14, 250.0),
        Tint::Pink => rune::oklch(0.76, 0.16, 350.0),
        Tint::Orange => rune::oklch(0.76, 0.16, 55.0),
        Tint::Red => rune::oklch(0.66, 0.2, 25.0),
    }
}

/// The ink on a marked range: dark on every tint, in both themes.
fn marked_ink() -> Color {
    rune::oklch(0.2, 0.0, 0.0)
}

fn mark_color(mark: Mark, rules: &[Rule]) -> Color {
    match mark {
        Mark::Find => tint_color(Tint::Yellow),
        Mark::Rule(i) => rules.get(i).map_or_else(|| tint_color(Tint::Green), |r| tint_color(r.tint)),
    }
}

// ----- rows -------------------------------------------------------------------------------------

/// The spans a row's text gets for the hits that fall in `start..end` (the hits' offsets are in
/// that text's own bytes).
fn spans(hits: &[Hit], rules: &[Rule]) -> Vec<Span> {
    hits.iter().map(|h| Span::new(h.range.start, h.range.end).bg(mark_color(h.mark, rules), 0.0).color(marked_ink())).collect()
}

/// What one row is built from.
struct Look<'a> {
    marks: &'a Marks,
    rules: &'a [Rule],
    wrap: bool,
    /// The gutter column's width, and a row's whole width unwrapped.
    gutter_w: f32,
    row_w: f32,
    t: Theme,
}

/// One log line as a row: its gutter (time and level) and body. Unwrapped, the row is as wide as
/// the widest line and its gutter holds to the left edge while the body scrolls under it.
fn log_row(line: &str, info: &Line, key: String, look: &Look) -> El {
    let (mut gutter, mut body) = (String::new(), String::new());
    info.gutter(line, &mut gutter);
    info.body(line, &mut body);
    let (mut gutter_hits, mut body_hits) = (Vec::new(), Vec::new());
    if !look.marks.high.is_empty() {
        look.marks.high.hits(&gutter, &mut gutter_hits);
        look.marks.high.hits(&body, &mut body_hits);
    }
    let g_color = gutter_color(info.level, look.t);
    let mut g = text(gutter)
        .font(if info.level == Some(Level::Fatal) { TextStyle { weight: 700.0, ..FONT } } else { FONT })
        .color(g_color)
        .nowrap();
    if !gutter_hits.is_empty() {
        g = g.spans(spans(&gutter_hits, look.rules));
    }
    let mut b = text(body).font(FONT).color(level_color(info.level, look.t));
    if !body_hits.is_empty() {
        b = b.spans(spans(&body_hits, look.rules));
    }
    // A line with no time has no gutter: its body starts at the edge.
    let gutter_w = if info.gutter_cols > 0 { look.gutter_w } else { 0.0 };
    if look.wrap {
        let gutter_box = row().w(gutter_w).min_w(gutter_w).child(g);
        return row()
            .key(key)
            .w_full()
            .px(PAD)
            .gap(if gutter_w > 0.0 { GAP } else { 0.0 })
            .child(gutter_box)
            .child(b.wrap().grow(1.0).min_w(0.0));
    }
    let gutter_box = row()
        .key(format!("{key}-gutter"))
        .w(gutter_w)
        .min_w(gutter_w)
        .h(ROW_H)
        .fill(crate::panes::pane_fill(look.t))
        .sticky_left(PAD)
        .child(g);
    row()
        .key(key)
        .w(look.row_w)
        .min_w(look.row_w)
        .h(ROW_H)
        .center_y()
        .px(PAD)
        .gap(if gutter_w > 0.0 { GAP } else { 0.0 })
        .child(gutter_box)
        .child(b.nowrap())
}

/// The rows of a log, virtualized: `prefix-<line>` for each, in a column inside the scroll viewport
/// that follows the newest line and, with wrap off, scrolls sideways too.
fn rows<S: LogHost>(d: &Debug, prefix: &str, t: Theme) -> El {
    let v = &d.log_view;
    let (log_key, index) = v.index(&d.log_view.logs);
    let (marks_key, marks) = v.marks(&d.log_view.logs, log_key);
    let wrap = v.prefs.wrap;
    let gutter_w = if index.max_gutter_cols > 0 { index.max_gutter_cols as f32 * ADVANCE } else { 0.0 };
    // The widest line's body, the gutter before it and the padding either side.
    let gap = if gutter_w > 0.0 { GAP } else { 0.0 };
    let row_w = (index.max_cols as f32 * ADVANCE + gutter_w + gap + PAD * 2.0).ceil();
    let rules: Rc<[Rule]> = v.prefs.rules.clone().into();
    let version = hash_of(|h| {
        (log_key, marks_key, wrap).hash(h);
        // A theme change rebuilds the rows.
        (t.bg.r.to_bits(), t.text.r.to_bits()).hash(h);
    });
    let key_prefix = prefix.to_owned();
    // Wrapped and unwrapped lists are different elements: one keeps no width of the other's.
    let list = col()
        .key(if wrap { format!("{prefix}-wrapped") } else { prefix.to_owned() })
        .growth(GrowthSpec::default())
        .virtual_rows(
            d.log_view.logs.len(),
            ROW_H,
            {
                let p = key_prefix.clone();
                move |_: &S, i| std::borrow::Cow::Owned(format!("{p}-{i}"))
            },
            move |s: &S, i| {
                let lines = &s.log_data().log_view.logs;
                let line = lines.get(i).map_or("", String::as_str);
                let info = index.lines.get(i).cloned().unwrap_or_else(|| sim_core::logview::parse(line));
                let look = Look { marks: &marks, rules: &rules, wrap, gutter_w, row_w, t };
                let anchor = format!("{key_prefix}-{i}");
                // Right-click, and Shift+F10 or the Menu key on the focused row (#2021).
                log_row(line, &info, anchor.clone(), &look)
                    .role("row")
                    .label(line.to_owned())
                    .focusable(true)
                    .on_secondary_press(move |s: &mut S, _, _: &mut Tx| open_menu(s, i, &anchor))
            },
        )
        .virtual_rows_version(version);
    if wrap { list.w_full() } else { list.w(row_w).min_w(row_w) }
}

// ----- the pane ---------------------------------------------------------------------------------

/// A chip with a word on it: a toggle while `on`.
fn chip<S: LogHost>(key: &str, label: &str, help: &str, on: bool, t: Theme, press: impl Fn(&mut LogView) + 'static) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(help.to_owned())
        .help(help.to_owned())
        .checked(on)
        .h(22.0)
        .px(7.0)
        .center_y()
        .radius(radius::SM)
        .fill(if on { tok::accent(0, true) } else { t.control_off })
        .hover(t.hover)
        .on_press(move |s: &mut S| press(s.log_edit()))
        .child(text(label.to_owned()).font(FONT).color(t.text))
}

/// The find row: the box, then its options.
fn controls<S: LogHost>(d: &Debug, prefix: &str, t: Theme) -> El {
    let v = &d.log_view;
    let find = rune::text_input(&v.find, type_::BODY)
        .key(format!("{prefix}-find"))
        .label("Find in the log")
        .single_line()
        .placeholder("Find in the log", t.text_secondary)
        .color(t.text)
        .px(8.0)
        .py(4.0)
        .radius(radius::SM)
        .fill(t.control_off)
        .on_edit(|s: &mut S| &mut s.log_edit().find);
    let options = row()
        .key(format!("{prefix}-options"))
        .w_full()
        .gap(4.0)
        .center_y()
        .child(chip::<S>(&format!("{prefix}-case"), "Aa", "Match case", v.prefs.case, t, |v| v.prefs.case = !v.prefs.case))
        .child(chip::<S>(&format!("{prefix}-regex"), ".*", "Regular expression", v.prefs.regex, t, |v| v.prefs.regex = !v.prefs.regex))
        .child(chip::<S>(&format!("{prefix}-wrap"), "Wrap", "Wrap long lines", v.prefs.wrap, t, |v| v.prefs.wrap = !v.prefs.wrap))
        .child(chip::<S>(&format!("{prefix}-add-rule"), "+ Rule", "Keep the find as a highlight rule", false, t, |v| {
            v.add_rule();
        }));
    col().key(format!("{prefix}-controls")).w_full().gap(6.0).child(find).child(options)
}

/// One line under the controls: why the find isn't a pattern, or how many lines it matches.
fn status(marks: &Marks, find: &str, lines: usize, prefix: &str, t: Theme) -> Option<El> {
    let (word, color) = match (&marks.error, find.is_empty()) {
        (Some(e), _) => (format!("Not a pattern: {e}"), tok::accent(2, true)),
        (None, true) => return None,
        (None, false) => (format!("{} of {lines} lines match", marks.matching), t.text_secondary),
    };
    Some(text(word).key(format!("{prefix}-status")).font(type_::LABEL).color(color).wrap())
}

/// The saved rules as chips in their colors; a press removes one.
fn rule_chips<S: LogHost>(rules: &[Rule], prefix: &str, t: Theme) -> Option<El> {
    if rules.is_empty() {
        return None;
    }
    let mut c = row().key(format!("{prefix}-rules")).w_full().gap(4.0).flex_wrap();
    for (i, r) in rules.iter().enumerate() {
        c = c.child(
            row()
                .key(format!("{prefix}-rule-{i}"))
                .role("button")
                .label(format!("Remove the highlight rule {}", r.pattern))
                .help(format!("Remove “{}”", r.pattern))
                .h(22.0)
                .px(7.0)
                .gap(5.0)
                .center_y()
                .radius(radius::SM)
                .fill(tint_color(r.tint))
                .on_press(move |s: &mut S| s.log_edit().remove_rule(i))
                .child(text(r.pattern.clone()).font(FONT).color(marked_ink()))
                .child(text("×").font(FONT).color(marked_ink())),
        );
    }
    let _ = t;
    Some(c)
}

/// What an empty log says.
fn empty(note: &str, prefix: &str, t: Theme) -> El {
    text(note.to_owned()).key(format!("{prefix}-empty")).font(type_::BODY).color(t.text_secondary).wrap()
}

// ----- the row menu -----------------------------------------------------------------------------

/// What a line's menu offers, given the rules already saved: its tag or process (what the find box
/// and a rule match) is what Filter and Highlight use, so a line with none can't be either.
fn menu_items(line: &str, rules: &[Rule]) -> Vec<Item> {
    let f = sim_core::logview::fields(line);
    let no_source = || f.source.is_none().then(|| "This line has no tag or process".to_owned());
    let saved = f.source.as_ref().is_some_and(|src| rules.iter().any(|r| !r.regex && &r.pattern == src));
    vec![
        Item::new("copy-line", "Copy line", 'c', &icons::COPY),
        Item::new("copy-message", "Copy message", 'm', &icons::COPY)
            .unless(f.message.is_empty().then(|| "This line has no message".to_owned())),
        Item::new("filter", "Mark this tag/process", 'f', &icons::SEARCH).unless(no_source()),
        Item::new("highlight", "Highlight like this", 'h', &icons::STAR)
            .unless(no_source().or_else(|| saved.then(|| "A rule already highlights this tag or process".to_owned()))),
    ]
}

/// Opens the menu on `line`, under the row keyed `anchor`.
fn open_on(v: &mut LogView, line: String, anchor: &str) {
    let items = menu_items(&line, &v.prefs.rules);
    v.menu = Some(Open { target: line, anchor: anchor.to_owned(), items });
}

/// Opens the menu on line `i` of the log.
fn open_menu<S: LogHost>(s: &mut S, i: usize, anchor: &str) {
    let Some(line) = s.log_data().log_view.logs.get(i).cloned() else { return };
    open_on(s.log_edit(), line, anchor);
}

fn close<S: LogHost>(s: &mut S) {
    s.log_edit().menu = None;
}

/// Does what item `id` says to the line the menu is on, and closes the menu.
fn pick<S: LogHost>(s: &mut S, id: &'static str, tx: &mut Tx) {
    let v = s.log_edit();
    let Some(menu) = v.menu.take() else { return };
    if menu.pickable(id).is_none() {
        return;
    }
    let f = sim_core::logview::fields(&menu.target);
    match id {
        "copy-line" => tx.copy(menu.target),
        "copy-message" => tx.copy(f.message),
        "filter" => {
            if let Some(src) = &f.source {
                v.find_literal(src);
            }
        }
        "highlight" => {
            if let Some(src) = f.source {
                v.add_rule_for(src, false);
            }
        }
        _ => {}
    }
}

/// The Logs pane's body under its header: the find row, the rules, and the log filling the rest
/// of the pane, which scrolls itself. `lead` goes above the find row (iOS's 30 s and 2 min
/// buttons); `none` is what an empty log says. Rows are keyed `prefix-<line>`.
pub fn pane<S: LogHost>(d: &Debug, prefix: &str, lead: Option<El>, none: &str, t: Theme) -> El {
    let v = &d.log_view;
    let (log_key, _) = v.index(&d.log_view.logs);
    let (_, marks) = v.marks(&d.log_view.logs, log_key);
    let mut c = col().key(format!("{prefix}-pane")).w_full().h_full().gap(6.0);
    if let Some(lead) = lead {
        c = c.child(lead);
    }
    c = c.child(controls::<S>(d, prefix, t));
    if let Some(r) = rule_chips::<S>(&v.prefs.rules, prefix, t) {
        c = c.child(r);
    }
    if let Some(s) = status(&marks, &v.find.text, d.log_view.logs.len(), prefix, t) {
        c = c.child(s);
    }
    if d.log_view.logs.is_empty() {
        return c.child(empty(none, prefix, t));
    }
    c = c.children(v.menu.as_ref().map(|m| {
        row_menu::card_for::<S>(
            &format!("{prefix}-row-menu"),
            "Actions for this log line".into(),
            &m.anchor,
            &m.items,
            t,
            pick::<S>,
            close::<S>,
        )
    }));
    let mut scroll = col()
        .key(format!("{prefix}-scroll"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(rows::<S>(d, prefix, t))
        .scroll(ScrollSpec { stick_bottom: true })
        // Nothing drawn depends on it: the next read does.
        .on_at_bottom_if(|s: &mut S, at| {
            s.log_edit().held = !at;
            false
        });
    if !v.prefs.wrap {
        scroll = scroll.scroll_xy();
    }
    c.child(scroll)
}

// ----- settings ---------------------------------------------------------------------------------

/// Keeps the main window's Logs prefs and its settings the same, each poll: the settings are read
/// into the pane once, then what the pane changes goes to them. Returns whether it read them.
pub fn sync_main(s: &mut crate::State) -> bool {
    let v = &mut s.debug.log_view;
    if !v.loaded {
        v.prefs = s.prefs.current.logs.clone();
        v.loaded = true;
        return v.prefs != LogPrefs::default();
    }
    if v.prefs != s.prefs.current.logs {
        s.prefs.current.logs = v.prefs.clone();
    }
    false
}

// ----- headless scenes --------------------------------------------------------------------------

/// A logcat of `n` lines: every level, a line long enough to run past the pane, and the repeats a
/// real log has.
pub fn demo_logcat(n: usize) -> Vec<String> {
    const LEVELS: [char; 6] = ['V', 'D', 'I', 'I', 'W', 'E'];
    (0..n)
        .map(|i| {
            let level = if i == n - 3 { 'F' } else { LEVELS[i % LEVELS.len()] };
            let (tag, msg) = match i % 6 {
                0 => ("SurfaceFlinger", format!("vsync period 16666666 ns, present fence {} signaled", 4000 + i)),
                1 => ("ActivityTaskManager", format!("Displayed com.example.shop/.MainActivity for user 0: +{}ms", 400 + i * 3)),
                2 => ("OkHttp", format!("--> GET https://api.example.com/v1/feed?page={i}&include=comments,reactions,authors&locale=en-US&client=android-14 http/1.1")),
                3 => ("Choreographer", format!("Skipped {} frames! The application may be doing too much work on its main thread.", 30 + i)),
                4 => ("ShopRepository", format!("request timed out after {} ms: retry {} of 3 for GET /v1/feed", 5000 + i, i % 3 + 1)),
                _ => ("AndroidRuntime", "FATAL EXCEPTION: main java.lang.IllegalStateException: Fragment not attached to an activity".to_owned()),
            };
            format!("11-29 10:41:{:02}.{:03}  {:4}  {:4} {level} {tag}: {msg}", i % 60, i * 37 % 1000, 1000 + i % 7, 1000 + i % 3 * 11)
        })
        .collect()
}

/// A unified log of `n` lines, in `log show`'s default style.
pub fn demo_unified(n: usize) -> Vec<String> {
    const KINDS: [&str; 5] = ["Default", "Info", "Debug", "Error", "Fault"];
    (0..n)
        .map(|i| {
            let kind = KINDS[i % KINDS.len()];
            format!(
                "2026-11-28 10:41:{:02}.{:06}+0000 0x{:x} {kind:<7} 0x0 812 0 Shop: (Networking) request {i} to https://api.example.com/v1/feed?page={i}&include=comments,reactions finished in {} ms",
                i % 60,
                i * 3719 % 1_000_000,
                0x1f3 + i,
                40 + i * 7
            )
        })
        .collect()
}

/// The sidebar's Logs pane on the demo Pixel with `lines`, wrapped or not and with `find`.
fn scene_with(s: &mut crate::State, android: bool, dark: bool, wrap: bool, find: &str, rules: bool) {
    crate::sidebar::scene(s, crate::sidebar::PaneId::Logs, android, dark);
    s.debug.log_view.logs = if android { demo_logcat(40) } else { demo_unified(40) };
    s.debug.log_view.prefs.wrap = wrap;
    s.debug.log_view.find = TextEdit::new(find);
    if rules {
        s.debug.log_view.prefs.rules = vec![
            Rule { pattern: "timed out".into(), tint: Tint::Orange, ..Rule::default() },
            Rule { pattern: r"https?://\S+".into(), regex: true, tint: Tint::Blue, ..Rule::default() },
        ];
    }
    s.debug.log_view.loaded = true;
    s.prefs.current.logs = s.debug.log_view.prefs.clone();
}

/// `logs-row-menu`: a line's menu, opened on a logcat line in the pane.
fn row_menu_scene(s: &mut crate::State, dark: bool) {
    scene_with(s, true, dark, false, "", true);
    let line = s.debug.log_view.logs[37].clone();
    open_on(&mut s.debug.log_view, line, "pane-log-37");
}

pub static SCENES: [crate::Scene; 10] = [
    ("logs-row-menu", |s| row_menu_scene(s, true)),
    ("logs-row-menu-light", |s| row_menu_scene(s, false)),
    ("windows-logs-row-menu", |s| crate::host_look::as_windows(s, |s| row_menu_scene(s, true))),
    // Unwrapped: one line to a row, the pane scrolling sideways, the gutter in place.
    ("logs-wrap-off", |s| scene_with(s, true, true, false, "", false)),
    ("logs-wrap-off-light", |s| scene_with(s, true, false, false, "", false)),
    ("logs-wrap-on", |s| scene_with(s, true, true, true, "", false)),
    ("logs-wrap-on-light", |s| scene_with(s, true, false, true, "", false)),
    // Levels colored, a find with its matches marked, and two saved rules.
    ("logs-highlighted", |s| scene_with(s, true, true, false, "Skipped", true)),
    ("logs-highlighted-light", |s| scene_with(s, true, false, false, "Skipped", true)),
    ("logs-highlighted-ios", |s| scene_with(s, false, true, false, "request 1", true)),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::State;
    use rune::{Env, Runtime};

    fn window(scene: fn(&mut State)) -> Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::view::view, (1340.0, 870.0), Env::new(true, 2.0));
        rt.on_key = Some(crate::on_key);
        rt.poll = Some(crate::poll);
        for _ in 0..6 {
            rt.frame(1.0 / 60.0);
        }
        rt
    }

    fn rows_built(rt: &Runtime<State>) -> Vec<String> {
        rt.elements()
            .into_iter()
            .filter_map(|e| e.key)
            .filter(|k| k.starts_with("pane-log-") && k.rsplit('-').next().is_some_and(|n| n.parse::<usize>().is_ok()))
            .collect()
    }

    fn press(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        for _ in 0..8 {
            rt.frame(1.0 / 60.0);
        }
    }

    /// Where `key` is drawn: scrolled, and held in place if it's sticky.
    fn rect(rt: &Runtime<State>, key: &str) -> [f32; 4] {
        rt.presented(key).unwrap_or_else(|| panic!("{key} built")).0
    }

    /// A long log builds the rows in and near the viewport, not every line.
    #[test]
    fn a_long_log_builds_only_the_rows_in_view() {
        let rt = window(|s| {
            crate::sidebar::scene(s, crate::sidebar::PaneId::Logs, true, true);
            s.debug.log_view.logs = demo_logcat(5000);
        });
        let built = rows_built(&rt);
        assert!(!built.is_empty() && built.len() < 200, "built {} of 5000 rows", built.len());
        assert!(rt.find("pane-log-0").is_none(), "the log follows its newest line");
        assert!(rt.find("pane-log-4999").is_some());
    }

    /// #5025: lines arriving while the reader is scrolled up leave what they read where it is, and
    /// going back to the end follows, and trims, again.
    #[test]
    fn a_reader_scrolled_up_keeps_their_place_until_they_go_back_to_the_end() {
        fn arrive(rt: &mut Runtime<State>, batch: usize, n: usize) {
            rt.update(move |s, _| {
                let v = &mut s.debug.log_view;
                let fresh = (0..n).map(|i| format!("arrived {batch} {i}")).collect();
                v.logs = crate::data::follow_log(&v.logs, fresh, v.keeps());
            });
            settle(rt);
        }
        fn settle(rt: &mut Runtime<State>) {
            for _ in 0..30 {
                rt.frame(1.0 / 60.0);
            }
        }
        let mut rt = window(|s| {
            crate::sidebar::scene(s, crate::sidebar::PaneId::Logs, true, true);
            s.debug.log_view.logs = (0..LINES).map(|i| format!("line {i}")).collect();
        });
        settle(&mut rt);
        assert!(!rt.state.debug.log_view.held, "it opens on the newest line");
        arrive(&mut rt, 0, 50);
        assert_eq!((rt.state.debug.log_view.logs.len(), rt.state.debug.log_view.logs[0].as_str()), (LINES, "line 50"), "the oldest go");

        rt.update(|_, tx| tx.scroll_to_instant("pane-log-scroll", 0.0, 100.0 * ROW_H));
        settle(&mut rt);
        assert!(rt.state.debug.log_view.held);
        let (line, at) = (rt.state.debug.log_view.logs[102].clone(), rect(&rt, "pane-log-102"));
        for batch in 1..=8 {
            arrive(&mut rt, batch, 50);
        }
        assert_eq!(rt.state.debug.log_view.logs.len(), LINES + 400);
        assert_eq!((&rt.state.debug.log_view.logs[102], rect(&rt, "pane-log-102")), (&line, at), "the line stays put");

        rt.update(|_, tx| tx.scroll_to_bottom("pane-log-scroll"));
        for _ in 0..10 {
            settle(&mut rt);
        }
        assert!(!rt.state.debug.log_view.held);
        arrive(&mut rt, 9, 1);
        assert_eq!(rt.state.debug.log_view.logs.len(), LINES);
        assert!(rt.find(&format!("pane-log-{}", LINES - 1)).is_some(), "it follows the newest line again");
    }

    /// Wrap is off at first: every row is one line high and as wide as the widest line, so
    /// nothing is cut with an ellipsis; on, the rows are the pane's width and the long ones are taller.
    /// #1618: a window rebuilds its view every device frame, so an unchanged log must cost no
    /// rebuilt index (and a changed one must).
    #[test]
    fn the_index_is_built_once_while_the_log_holds_still() {
        let v = LogView::default();
        let mut lines = demo_logcat(200);
        let (k, first) = v.index(&lines);
        for _ in 0..600 {
            let (k2, again) = v.index(&lines);
            assert_eq!(k2, k);
            assert!(Rc::ptr_eq(&first, &again), "an unchanged log was indexed again");
        }
        lines.push(lines[0].clone());
        let (k3, next) = v.index(&lines);
        assert_ne!(k3, k);
        assert_eq!(next.lines.len(), 201);
        assert_ne!(v.marks(&lines, k3).0, v.marks(&lines, k).0, "the marks follow the log");
    }

    #[test]
    fn wrap_off_is_one_line_a_row_and_wrap_on_wraps() {
        let mut rt = window(|s| scene_with(s, true, true, false, "", false));
        assert!(!rt.state.debug.log_view.prefs.wrap);
        let long = rect(&rt, "pane-log-2");
        let short = rect(&rt, "pane-log-0");
        let pane = rect(&rt, "pane-log-scroll");
        assert_eq!((long[3], short[3]), (ROW_H, ROW_H));
        assert!(long[2] > pane[2] * 1.5, "the row is wider than the pane: {long:?} in {pane:?}");
        press(&mut rt, "pane-log-wrap");
        assert!(rt.state.debug.log_view.prefs.wrap, "pressing Wrap wraps");
        let long = rect(&rt, "pane-log-2");
        let short = rect(&rt, "pane-log-0");
        let pane = rect(&rt, "pane-log-scroll");
        assert!(long[2] <= pane[2] + 0.5, "wrapped rows fit the pane: {long:?} in {pane:?}");
        assert!(long[3] > short[3], "the long line wraps onto more lines: {long:?} vs {short:?}");
        press(&mut rt, "pane-log-wrap");
        assert!(!rt.state.debug.log_view.prefs.wrap);
    }

    /// Scrolling sideways moves the body and leaves the time and level in place.
    #[test]
    fn the_gutter_holds_while_the_line_scrolls_sideways() {
        let mut rt = window(|s| scene_with(s, true, true, false, "", false));
        let (g0, b0) = (rect(&rt, "pane-log-2-gutter"), rect(&rt, "pane-log-2"));
        rt.update(|_, tx| tx.scroll_to_instant("pane-log-scroll", 300.0, 0.0));
        for _ in 0..8 {
            rt.frame(1.0 / 60.0);
        }
        let (g1, b1) = (rect(&rt, "pane-log-2-gutter"), rect(&rt, "pane-log-2"));
        assert!((b1[0] - b0[0] + 300.0).abs() < 1.0, "the row moved left: {b0:?} -> {b1:?}");
        assert!((g1[0] - g0[0]).abs() < 1.0, "the gutter stayed: {g0:?} -> {g1:?}");
    }

    /// The find box compiles once per change, counts its lines and explains a bad regex.
    #[test]
    fn the_find_counts_matches_and_a_bad_regex_says_why() {
        let mut v = LogView::default();
        let lines = demo_logcat(12);
        let (_, a) = v.marks(&lines, 1);
        let (_, b) = v.marks(&lines, 1);
        assert!(Rc::ptr_eq(&a, &b), "the same compile until something changes");
        v.find = TextEdit::new("skipped");
        let (_, m) = v.marks(&lines, 1);
        assert_eq!(m.matching, lines.iter().filter(|l| l.contains("Skipped")).count(), "case is ignored");
        v.prefs.case = true;
        assert_eq!(v.marks(&lines, 1).1.matching, 0, "unless asked");
        v.prefs.case = false;
        v.prefs.regex = true;
        v.find = TextEdit::new("(oops");
        let (_, m) = v.marks(&lines, 1);
        assert!(m.error.is_some() && m.matching == 0);
        v.find = TextEdit::new(r"Skipped \d+ frames");
        assert!(v.marks(&lines, 1).1.matching > 0, "a regex matches");
    }

    /// Typing in the box shows the count; a regex that isn't one shows why.
    #[test]
    fn the_find_row_reports_in_the_pane() {
        let mut rt = window(|s| scene_with(s, true, true, false, "Skipped", false));
        assert!(rt.find("pane-log-status").is_some());
        rt.update(|s, _| {
            s.debug.log_view.prefs.regex = true;
            s.debug.log_view.find = TextEdit::new("(oops");
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.find("pane-log-status").is_some());
        press(&mut rt, "pane-log-case");
        assert!(rt.state.debug.log_view.prefs.case);
        press(&mut rt, "pane-log-regex");
        assert!(!rt.state.debug.log_view.prefs.regex);
    }

    #[test]
    fn a_rule_keeps_the_find_in_the_next_color_once_and_a_press_removes_it() {
        let mut v = LogView::default();
        assert!(!v.add_rule(), "an empty find is no rule");
        v.find = TextEdit::new(" timeout ");
        assert!(v.add_rule());
        assert_eq!((v.prefs.rules[0].pattern.as_str(), v.prefs.rules[0].tint), ("timeout", Tint::Green));
        assert!(v.find.text.is_empty());
        v.find = TextEdit::new("timeout");
        assert!(!v.add_rule(), "the same rule twice is one");
        v.find = TextEdit::new("oom");
        assert!(v.add_rule());
        assert_eq!(v.prefs.rules[1].tint, Tint::Green.next());
        v.remove_rule(0);
        v.remove_rule(9);
        assert_eq!(v.prefs.rules.len(), 1);
    }

    #[test]
    fn the_rules_row_and_its_buttons_work_in_the_window() {
        let mut rt = window(|s| scene_with(s, true, true, false, "", true));
        assert!(rt.find("pane-log-rule-0").is_some() && rt.find("pane-log-rule-1").is_some());
        press(&mut rt, "pane-log-rule-0");
        assert_eq!(rt.state.debug.log_view.prefs.rules.len(), 1);
        rt.update(|s, _| s.debug.log_view.find = TextEdit::new("Choreographer"));
        rt.frame(1.0 / 60.0);
        press(&mut rt, "pane-log-add-rule");
        assert_eq!(rt.state.debug.log_view.prefs.rules.len(), 2);
        assert!(rt.state.debug.log_view.find.text.is_empty());
    }

    #[test]
    fn levels_have_their_own_colors() {
        let t = tok::theme(true);
        let colors: Vec<Color> = Level::ALL.iter().map(|l| level_color(Some(*l), t)).collect();
        assert_eq!(colors[0], colors[1], "verbose and debug are both dim");
        assert!(colors[3] != colors[4] && colors[4] != colors[5] && colors[2] != colors[3]);
        assert_eq!(level_color(None, t), level_color(Some(Level::Info), t));
        assert!(gutter_color(Some(Level::Info), t) != level_color(Some(Level::Info), t));
    }

    /// The main window's prefs are read from the settings once and written back when they change.
    #[test]
    fn the_main_window_keeps_its_prefs_in_the_settings() {
        let mut s = crate::init();
        s.prefs.current.logs = LogPrefs { wrap: true, regex: true, ..LogPrefs::default() };
        assert!(sync_main(&mut s));
        assert!(s.debug.log_view.prefs.wrap && s.debug.log_view.prefs.regex);
        s.debug.log_view.prefs.wrap = false;
        s.debug.log_view.find = TextEdit::new("kept?");
        s.debug.log_view.add_rule();
        assert!(!sync_main(&mut s));
        assert!(!s.prefs.current.logs.wrap && s.prefs.current.logs.rules.len() == 1);
    }

    #[test]
    fn prefs_survive_the_settings_file_and_an_older_file_has_defaults() {
        let logs = LogPrefs { wrap: true, case: true, regex: false, rules: vec![Rule { pattern: "x".into(), ..Rule::default() }] };
        let st = crate::settings::Settings {
            logs: logs.clone(),
            popout_logs: std::collections::BTreeMap::from([("A".to_owned(), logs)]),
            ..Default::default()
        };
        let json = serde_json::to_string(&st).expect("writes");
        let back = crate::settings::parse(&json).expect("reads");
        assert_eq!(back.logs, st.logs);
        assert_eq!(back.popout_logs.get("A"), Some(&st.logs));
        let old = crate::settings::parse(r#"{"version": 1}"#).expect("parses");
        assert_eq!(old.logs, LogPrefs::default());
        assert!(!old.logs.wrap, "wrap is off by default");
        let mut gone = back;
        gone.prune_popouts(|_| false);
        assert!(gone.popout_logs.is_empty());
    }

    /// An iOS device's pane has the same controls under its loaders, and an empty log says what to press.
    #[test]
    fn the_ios_pane_has_the_same_controls() {
        let mut rt = window(|s| scene_with(s, false, true, false, "", false));
        for key in ["logs-30s", "pane-log-find", "pane-log-wrap", "pane-log-0"] {
            assert!(rt.find(key).is_some(), "{key}");
        }
        rt.update(|s, _| s.debug.log_view.logs.clear());
        rt.frame(1.0 / 60.0);
        assert!(rt.find("pane-log-empty").is_some());
    }

    // ----- the row menu (#2021) -----------------------------------------------------------------

    use crate::registry::testing as t;

    const MENU: &str = "pane-log-row-menu";

    /// The left end of row `key`: unwrapped rows are as wide as the longest line, so their middle is
    /// scrolled out of view.
    fn row_start(rt: &Runtime<State>, key: &str) -> (f32, f32) {
        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key} is built")).target;
        (r[0] + 40.0, r[1] + r[3] / 2.0)
    }

    fn click_row(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = row_start(rt, key);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        t::settle(rt);
    }

    fn right_click_row(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = row_start(rt, key);
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        t::settle(rt);
    }

    fn logs_window() -> Runtime<State> {
        window(|s| scene_with(s, true, true, false, "", false))
    }

    fn menu_line(rt: &Runtime<State>) -> Option<String> {
        rt.state.debug.log_view.menu.as_ref().map(|m| m.target.clone())
    }

    /// A right click on a row opens its menu under it, with the four items.
    #[test]
    fn a_right_click_opens_the_rows_menu() {
        let mut rt = logs_window();
        assert!(rt.find(MENU).is_none());
        right_click_row(&mut rt, "pane-log-39");
        assert_eq!(menu_line(&rt).as_deref(), Some(rt.state.debug.log_view.logs[39].as_str()));
        assert!(rt.find(MENU).is_some(), "the card is drawn");
        for id in ["copy-line", "copy-message", "filter", "highlight"] {
            assert!(rt.find(&format!("{MENU}-{id}")).is_some(), "{id}");
        }
    }

    /// Shift+F10 and the Menu key open the focused row's menu, as a right click does.
    #[test]
    fn shift_f10_and_the_menu_key_open_a_focused_rows_menu() {
        let mut rt = logs_window();
        click_row(&mut rt, "pane-log-38");
        assert!(rt.state.debug.log_view.menu.is_none(), "a plain press opens nothing");
        t::chord(&mut rt, rune::Key::Function(10), true, false);
        assert_eq!(menu_line(&rt).as_deref(), Some(rt.state.debug.log_view.logs[38].as_str()), "Shift+F10");
        t::key(&mut rt, rune::Key::Escape);
        assert!(rt.state.debug.log_view.menu.is_none(), "Escape closes it");
        click_row(&mut rt, "pane-log-38");
        t::key(&mut rt, rune::Key::ContextMenu);
        assert_eq!(menu_line(&rt).as_deref(), Some(rt.state.debug.log_view.logs[38].as_str()), "the Menu key");
    }

    #[test]
    fn escape_and_a_press_outside_close_it() {
        let mut rt = logs_window();
        right_click_row(&mut rt, "pane-log-39");
        t::key(&mut rt, rune::Key::Escape);
        assert!(rt.state.debug.log_view.menu.is_none(), "Escape");
        right_click_row(&mut rt, "pane-log-39");
        t::press(&mut rt, "pane-log-find");
        assert!(rt.state.debug.log_view.menu.is_none(), "a press outside");
    }

    #[test]
    fn copy_line_and_copy_message_copy_to_the_clipboard() {
        let mut rt = logs_window();
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        let line = rt.state.debug.log_view.logs[39].clone();
        right_click_row(&mut rt, "pane-log-39");
        t::press(&mut rt, &format!("{MENU}-copy-line"));
        assert_eq!(clipboard.content().map(|c| c.text().to_owned()).as_deref(), Some(line.as_str()));
        assert!(rt.state.debug.log_view.menu.is_none(), "a pick closes the menu");
        right_click_row(&mut rt, "pane-log-39");
        t::press(&mut rt, &format!("{MENU}-copy-message"));
        let message = sim_core::logview::fields(&line).message;
        assert!(message.starts_with("Skipped 69 frames!"), "{message}");
        assert_eq!(clipboard.content().map(|c| c.text().to_owned()), Some(message));
    }

    /// Filter puts the line's tag in the find box, escaped when the box is a regex; the box then
    /// marks the lines with that tag.
    #[test]
    fn filter_sets_the_find_box_to_the_lines_tag() {
        let mut rt = logs_window();
        right_click_row(&mut rt, "pane-log-39");
        t::press(&mut rt, &format!("{MENU}-filter"));
        assert_eq!(rt.state.debug.log_view.find.text, "Choreographer");
        assert!(rt.state.debug.log_view.prefs.rules.is_empty(), "no rule is saved");
        let v = &mut rt.state.debug.log_view;
        v.prefs.regex = true;
        v.find_literal("a.b");
        assert_eq!(v.find.text, r"a\.b", "a regex box gets it literally");
    }

    /// Highlight saves the tag as a rule (the next color); a second menu says it's saved.
    #[test]
    fn highlight_saves_the_tag_as_a_rule_once() {
        let mut rt = logs_window();
        right_click_row(&mut rt, "pane-log-39");
        t::press(&mut rt, &format!("{MENU}-highlight"));
        let rules = &rt.state.debug.log_view.prefs.rules;
        assert_eq!(rules.len(), 1);
        assert_eq!((rules[0].pattern.as_str(), rules[0].regex), ("Choreographer", false));
        right_click_row(&mut rt, "pane-log-39");
        let again =
            rt.state.debug.log_view.menu.as_ref().and_then(|m| m.items.iter().find(|i| i.id == "highlight")).and_then(|i| i.why.clone());
        assert!(again.is_some_and(|w| w.contains("already")));
        t::press(&mut rt, &format!("{MENU}-highlight"));
        assert_eq!(rt.state.debug.log_view.prefs.rules.len(), 1, "a dimmed item does nothing");
    }

    /// A line with no tag can be copied but not filtered or highlighted, and says why.
    #[test]
    fn a_line_with_no_tag_cannot_be_filtered() {
        let items = menu_items("just some text", &[]);
        let why = |id: &str| items.iter().find(|i| i.id == id).and_then(|i| i.why.clone());
        assert_eq!((why("copy-line"), why("copy-message")), (None, None));
        assert!(why("filter").is_some_and(|w| w.contains("no tag")));
        assert!(why("highlight").is_some());
        assert!(row_menu::letters_distinct(&items));
    }

    /// An item's letter picks it while the menu is open, and other letters reach nothing behind it.
    #[test]
    fn letters_pick_while_the_menu_is_open() {
        let mut rt = logs_window();
        right_click_row(&mut rt, "pane-log-39");
        t::typed(&mut rt, "z");
        assert!(rt.state.debug.log_view.menu.is_some(), "an unknown letter keeps it open");
        t::typed(&mut rt, "f");
        assert_eq!(rt.state.debug.log_view.find.text, "Choreographer");
        assert!(rt.state.debug.log_view.menu.is_none());
    }
}
