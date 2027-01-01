//! Notifications as a tray shows them in an observe frame (#2471): Android's shade and iOS's
//! Notification Center, and which of them a call asks for. Pure: the caller reads the frames and
//! sends the gestures. The rules are AutoMobile's `systemTray`: a title or text matches whole
//! first, ignoring case, then in part.
//!
//! - Android: a row is SystemUI's `expandableNotificationRow`, or on API 30, where it has no id,
//!   what holds the parts of one; a group holds its children's rows.
//!   The list itself comes from `dumpsys notification`, so a row is only looked up by what a listed
//!   notification reads.
//! - iOS: a row is a `ListCell` whose label is `APP, now, Title, Body` (a stack adds `Grouped`). No
//!   service lists them, so the rows are the list.

use serde_json::{Value, json};

use sim_core::a11y::wire::{Node, ObserveFrame, Window};
use sim_core::a11y::{Bounds, Role};

const SYSTEM_UI: &str = "com.android.systemui";
const ROW: &str = "expandableNotificationRow";
/// The parts a row holds directly: its content, open, on a lock screen, or its children's rows.
const ROW_PARTS: [&str; 3] = ["expanded", "expandedPublic", "notification_children_container"];
/// The fewest pixels of a row in view that a finger is put on.
const MIN_IN_VIEW: i32 = 8;
/// What only an open shade holds, beside its rows.
const SHADE: [&str; 3] = ["notification_stack_scroller", "notification_panel", ROW];

// ---- Which one -------------------------------------------------------------------------------

/// What a call matches a notification by; `app` is a package on Android and a name on iOS.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wanted {
    pub key: Option<String>,
    pub app: Option<String>,
    pub title: Option<String>,
    pub text: Option<String>,
    /// Part of the title, the text or what else the notification draws.
    pub contains: Option<String>,
}

/// A notification as [`Wanted`] compares it.
#[derive(Clone, Debug, Default)]
pub struct Item<'a> {
    pub key: Option<&'a str>,
    pub app: Option<&'a str>,
    pub title: Option<&'a str>,
    pub text: Option<&'a str>,
    /// What else its row draws: Android's styles have a big text, lines, messages and senders.
    pub drawn: Vec<&'a str>,
}

/// Whether two texts are the same to a reader: case and runs of spaces aside.
pub fn same(a: &str, b: &str) -> bool {
    plain(a) == plain(b)
}

fn plain(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

impl Wanted {
    /// Whether it names anything narrower than an app.
    pub fn by_content(&self) -> bool {
        self.key.is_some() || self.title.is_some() || self.text.is_some() || self.contains.is_some()
    }

    /// Whether `n` is of the app asked for, if one is.
    pub fn of_app(&self, n: &Item<'_>) -> bool {
        self.app.as_deref().is_none_or(|a| n.app.is_some_and(|n| same(a, n)))
    }

    fn takes(&self, n: &Item<'_>, whole: bool) -> bool {
        let is = |want: &Option<String>, has: Option<&str>| want.as_deref().is_none_or(|w| has.is_some_and(|h| same(w, h)));
        let part = |w: &str, has: Option<&str>| has.is_some_and(|h| plain(h).contains(&plain(w)));
        let reads =
            |want: &Option<String>, has: Option<&str>| if whole { is(want, has) } else { want.as_deref().is_none_or(|w| part(w, has)) };
        self.key.as_deref().is_none_or(|k| n.key == Some(k))
            && self.of_app(n)
            && reads(&self.title, n.title)
            && reads(&self.text, n.text)
            && self.contains.as_deref().is_none_or(|c| part(c, n.title) || part(c, n.text) || n.drawn.iter().any(|d| part(c, Some(d))))
    }

    /// The items asked for, in order: those whose title and text are the given ones, else those
    /// that hold them.
    pub fn pick<'t, T>(&self, items: &'t [T], view: impl Fn(&T) -> Item<'_>) -> Vec<&'t T> {
        let found = |whole| items.iter().filter(|i| self.takes(&view(i), whole)).collect::<Vec<_>>();
        let exact = found(true);
        if exact.is_empty() { found(false) } else { exact }
    }
}

// ---- Nodes -----------------------------------------------------------------------------------

/// `n`'s identifier without Android's `package:id/`.
fn id(n: &Node) -> &str {
    let id = n.identifier.as_deref().unwrap_or_default();
    id.rsplit_once(":id/").map_or(id, |(_, name)| name)
}

pub fn has_id(n: &Node, name: &str) -> bool {
    id(n) == name
}

pub fn offers(n: &Node, action: &str) -> bool {
    n.actions.iter().any(|a| a == action)
}

fn says(n: &Node) -> impl Iterator<Item = &str> {
    let native = ["text", "desc"].into_iter().filter_map(|k| n.native.get(k).and_then(Value::as_str));
    [n.label.as_deref(), n.value.as_deref()].into_iter().flatten().chain(native).filter(|s| !s.trim().is_empty())
}

/// Whether one of `n`'s texts is `text`.
pub fn reads(n: &Node, text: &str) -> bool {
    says(n).any(|s| same(s, text))
}

// ---- Android's shade -------------------------------------------------------------------------

/// SystemUI's windows in use. A `uiautomator dump` holds the active window alone and doesn't say it
/// has the focus, so there SystemUI's is in use when no other has nodes (#5745).
fn in_use(frame: &ObserveFrame) -> impl Iterator<Item = &Window> {
    let read = |w: &&Window| w.root.is_some();
    let alone = frame.source == "uiautomator" && frame.windows.iter().filter(read).count() == 1;
    frame.windows.iter().filter(read).filter(move |w| (w.focused || alone) && w.app.as_deref() == Some(SYSTEM_UI))
}

/// Whether the shade is open: a heads-up banner has the same rows, in a window that isn't in use.
pub fn shade_open(frame: &ObserveFrame) -> bool {
    in_use(frame).filter_map(|w| w.root.as_ref()).flat_map(Node::walk).any(|n| SHADE.contains(&id(n)))
}

/// Whether `n` is a notification's row.
fn is_row(n: &Node) -> bool {
    has_id(n, ROW) || (id(n).is_empty() && n.children.iter().any(|c| ROW_PARTS.contains(&id(c))))
}

/// Where the shade's parts are, open or on their way out: a closed shade slides away for a moment
/// after it lost the focus, and takes the taps meant for what is under it. A banner's row stays put.
pub fn shade_parts(frame: &ObserveFrame) -> Vec<Option<Bounds>> {
    let roots = frame.windows.iter().filter(|w| w.app.as_deref() == Some(SYSTEM_UI)).filter_map(|w| w.root.as_ref());
    roots.flat_map(Node::walk).filter(|n| SHADE.contains(&id(n))).map(|n| n.bounds).collect()
}

/// A notification's row in the shade.
#[derive(Clone, Copy, Debug)]
pub struct ShadeRow<'a> {
    pub window: i64,
    pub node: &'a Node,
    /// The group row it is in.
    pub group: Option<&'a Node>,
}

/// The rows shown, each group before its children.
pub fn shade_rows(frame: &ObserveFrame) -> Vec<ShadeRow<'_>> {
    fn collect<'a>(window: i64, n: &'a Node, group: Option<&'a Node>, out: &mut Vec<ShadeRow<'a>>) {
        let row = is_row(n) && n.bounds.is_some_and(|b| b.width > 0 && b.height > 0);
        if row {
            out.push(ShadeRow { window, node: n, group });
        }
        n.children.iter().for_each(|c| collect(window, c, if row { Some(n) } else { group }, out));
    }
    let mut out = Vec::new();
    for w in frame.windows.iter().filter(|w| w.app.as_deref() == Some(SYSTEM_UI)) {
        w.root.iter().for_each(|r| collect(w.id, r, None, &mut out));
    }
    out
}

/// What scrolls the shade on: never an app behind it.
pub fn shade_scroller(frame: &ObserveFrame) -> Option<(i64, &Node)> {
    in_use(frame).filter_map(|w| Some((w.id, w.root.as_ref()?.walk().into_iter().find(|n| offers(n, "scroll_forward"))?))).next()
}

/// The part of `row` a finger reaches: the list's end cuts the last rows off, and the shelf (the
/// icons of the ones below) lies over them (#5745). `None` when next to nothing of it is left.
pub fn in_view(frame: &ObserveFrame, row: &Node) -> Option<Bounds> {
    let mut b = row.bounds?;
    let list = in_use(frame).filter_map(|w| w.root.as_ref()).flat_map(Node::walk).find(|n| has_id(n, SHADE[0]));
    if let Some(list) = list {
        let holds = |n: &Node| n.walk().iter().any(|n| n.key == row.key);
        let over = list.children.iter().skip_while(|n| !holds(n)).skip(1).filter(|n| !is_row(n)).filter_map(|n| n.bounds);
        let over = over.filter(|o| o.width > 0 && o.height > 0).map(|o| o.y);
        let end = over.chain(list.bounds.map(|l| l.y + l.height)).fold(b.y + b.height, i32::min);
        b.height = end - b.y;
    }
    (b.width > 0 && b.height >= MIN_IN_VIEW).then_some(b)
}

/// The nodes of `row` itself, without the rows of a group's children.
pub fn own(row: &Node) -> Vec<&Node> {
    let mut out = vec![row];
    for c in row.children.iter().filter(|c| !is_row(c)) {
        out.extend(own(c));
    }
    out
}

/// The row that reads as the notification of `title` and `text`. A row can show other text than the
/// listed one (a conversation, a big text), so `title_is_its_own`, no other notification has that
/// title, lets the title alone name it.
pub fn shade_row<'a>(frame: &'a ObserveFrame, title: Option<&str>, text: Option<&str>, title_is_its_own: bool) -> Option<ShadeRow<'a>> {
    let line = |s: Option<&str>| s.map(plain).filter(|s| !s.is_empty());
    let (title, text) = (line(title), line(text));
    let shown = |r: &ShadeRow<'_>, want: &str, start: bool| {
        own(r.node).into_iter().any(|n| says(n).any(|s| if start { plain(s).starts_with(want) } else { plain(s) == want }))
    };
    let titled = |r: &ShadeRow<'_>| title.as_deref().is_none_or(|t| shown(r, t, false));
    let rows = shade_rows(frame);
    let both = |r: &&ShadeRow<'_>| titled(r) && text.as_deref().is_none_or(|t| shown(r, t, true));
    if title.is_none() && text.is_none() {
        return None;
    }
    let by_title = || (title_is_its_own && title.is_some()).then(|| rows.iter().find(|r| titled(r))).flatten();
    rows.iter().find(both).or_else(by_title).copied()
}

/// A closed group's expander: the row itself when the reader can expand it, else its button.
pub fn closed_group(group: &Node) -> Option<&Node> {
    if own(group).len() == group.walk().len() {
        return None;
    }
    if offers(group, "expand") {
        return Some(group);
    }
    own(group).into_iter().find(|n| has_id(n, "expand_button") && reads(n, "Expand"))
}

/// The button of `row` that says `label`.
pub fn shade_button<'a>(row: &'a Node, label: &str) -> Option<&'a Node> {
    own(row).into_iter().skip(1).find(|n| (offers(n, "click") || has_id(n, "action0")) && reads(n, label))
}

// ---- iOS's Notification Center -----------------------------------------------------------------

/// A row of Notification Center.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayRow {
    pub window: i64,
    pub key: String,
    /// All that the row says, which names it where a key may be another row's by now.
    pub label: String,
    pub bounds: Bounds,
    /// The app's name as the row shows it, often in capitals; none on a banner that leaves it out.
    pub app: Option<String>,
    pub title: Option<String>,
    pub text: Option<String>,
    /// When, as the row says it (`now`, `5m ago`).
    pub time: Option<String>,
    /// It is the top of a stack of its app's notifications.
    pub stacked: bool,
}

impl TrayRow {
    pub fn item(&self) -> Item<'_> {
        Item { key: None, app: self.app.as_deref(), title: self.title.as_deref(), text: self.text.as_deref(), drawn: Vec::new() }
    }

    /// Whether it reads as `other` does, wherever it is.
    pub fn reads_as(&self, other: &TrayRow) -> bool {
        (&self.app, &self.title, &self.text) == (&other.app, &other.title, &other.text)
    }

    /// A stack that may hold what `wanted` asks for under the notification on its top.
    pub fn hides(&self, wanted: &Wanted) -> bool {
        self.stacked && wanted.by_content() && wanted.of_app(&self.item())
    }

    pub fn to_json(&self) -> Value {
        json!({"app": self.app, "title": self.title, "text": self.text, "time": self.time, "stacked": self.stacked})
    }
}

/// The rows with a place of their own on the screen, top to bottom: not those iOS piles up at the
/// bottom edge, where a touch on one lands on another. Scrolled on, they have one.
pub fn tray_rows(frame: &ObserveFrame) -> Vec<TrayRow> {
    let height = frame.displays.first().map(|d| d.height);
    let rows = laid_rows(frame);
    let own = |i: usize| height.is_none_or(|h| on_screen(&rows[i], h)) && !overlapped(&rows, i);
    (0..rows.len()).filter(|i| own(*i)).map(|i| rows[i].clone()).collect()
}

fn on_screen(r: &TrayRow, height: i32) -> bool {
    (0..height).contains(&(r.bounds.y + r.bounds.height / 2))
}

/// Whether the `i`th shares its place with the row above or below it.
fn overlapped(rows: &[TrayRow], i: usize) -> bool {
    let end = |r: &TrayRow| r.bounds.y + r.bounds.height * 9 / 10;
    i.checked_sub(1).is_some_and(|above| rows[i].bounds.y < end(&rows[above]))
        || rows.get(i + 1).is_some_and(|below| below.bounds.y < end(&rows[i]))
}

/// Whether the `i`th of [`laid_rows`] can be touched: on a screen of `height`, below the status bar
/// (a touch there scrolls the list to its top), and clear of the rows around it.
pub fn in_reach(rows: &[TrayRow], i: usize, height: i32) -> bool {
    on_screen(&rows[i], height) && rows[i].bounds.y >= height / 10 && !overlapped(rows, i)
}

/// Every row Notification Center has laid out, those above and below the screen too, top to bottom.
pub fn laid_rows(frame: &ObserveFrame) -> Vec<TrayRow> {
    let named = |name: &str| -> Vec<TrayRow> {
        let nodes = frame.windows.iter().flat_map(|w| w.root.iter().flat_map(Node::walk).map(move |n| (w.id, n)));
        nodes.filter(|(_, n)| has_id(n, name)).filter_map(|(w, n)| tray_row(w, n)).collect()
    };
    let mut rows = named("ListCell");
    if rows.is_empty() {
        rows = named("NotificationShortLookView");
    }
    rows.retain(|r| r.bounds.height > 0);
    rows.sort_by_key(|r| r.bounds.y);
    rows
}

fn tray_row(window: i64, cell: &Node) -> Option<TrayRow> {
    // The cell over the clock is one too, with no label.
    let label = cell.label.as_deref().filter(|l| !l.trim().is_empty())?;
    let part = |name: &str| cell.walk().into_iter().find(|n| has_id(n, name)).and_then(|n| says(n).next().map(str::to_owned));
    let (title, text) = (part("NotificationTitle"), part("TextContent.Primary"));
    if title.is_none() && text.is_none() {
        return None;
    }
    // Before the title: `APP, now`, `APP, Grouped, now`, or `now` alone.
    let parts: Vec<&str> = [&title, &text].into_iter().flatten().map(String::as_str).collect();
    let end = label.len().checked_sub(parts.join(", ").len()).filter(|at| label.ends_with(&parts.join(", ")) && *at > 0);
    let end = end.or_else(|| parts.iter().filter_map(|t| label.find(&format!(", {t}"))).min()).unwrap_or(0);
    let head = &label[..end];
    let words: Vec<&str> = head.split(", ").filter(|w| !w.is_empty()).collect();
    Some(TrayRow {
        window,
        key: cell.key.clone(),
        label: label.to_owned(),
        bounds: cell.bounds?,
        app: (words.len() > 1).then(|| words[0].to_owned()),
        title,
        text,
        time: words.last().map(|w| (*w).to_owned()),
        stacked: words.len() > 2,
    })
}

/// Where Notification Center's clock shows, clear of the rows: an element that a press does nothing to.
pub fn clock(frame: &ObserveFrame) -> Option<Bounds> {
    let views = frame.windows.iter().filter_map(|w| w.root.as_ref()).flat_map(Node::walk);
    let view = views.into_iter().find(|n| has_id(n, "lockscreen-date-view"))?;
    let rows = laid_rows(frame);
    let clear = |b: &Bounds| {
        let y = b.y + b.height / 2;
        b.width > 0 && b.height > 0 && b.y >= 0 && !rows.iter().any(|r| (r.bounds.y..r.bounds.y + r.bounds.height).contains(&y))
    };
    view.walk().into_iter().filter(|n| n.role == Role::Text && says(n).next().is_some()).filter_map(|n| n.bounds).rfind(clear)
}

/// The buttons a swipe drew out beside `row`, left to right: as high as it is, from its top. iOS
/// puts others with the same identifier under a row's text (`Keep…` and `Turn Off…`, which ask
/// whether its app may go on notifying).
pub fn drawn_out<'a>(frame: &'a ObserveFrame, row: &TrayRow) -> Vec<(i64, &'a Node)> {
    let level = row.bounds.y - row.bounds.height / 4..row.bounds.y + row.bounds.height / 4;
    let nodes = frame.windows.iter().flat_map(|w| w.root.iter().flat_map(Node::walk).map(move |n| (w.id, n)));
    let beside = |n: &Node| n.bounds.is_some_and(|b| b.width > 0 && level.contains(&b.y));
    let mut out: Vec<_> = nodes.filter(|(_, n)| has_id(n, "swipe-action-button-identifier") && beside(n)).collect();
    out.sort_by_key(|(_, n)| n.bounds.map(|b| b.x));
    out
}

/// Draws the notifications: what another process shows, as the app under Notification Center, isn't theirs.
const SPRINGBOARD: &str = "com.apple.springboard";

/// An opened notification's reply field and the Send button beside it. The message above them reads
/// as a text field too, in another window.
pub fn reply_field(frame: &ObserveFrame) -> Option<(i64, &Node, &Node)> {
    frame.windows.iter().filter(|w| w.app.as_deref() == Some(SPRINGBOARD)).find_map(|w| {
        let nodes = || w.root.iter().flat_map(Node::walk);
        let send = nodes().find(|n| n.role == Role::Button && offers(n, "click") && reads(n, "Send"))?;
        Some((w.id, nodes().find(|n| n.role == Role::TextField)?, send))
    })
}

/// The buttons an opened notification shows, without those of its row in the list and of the headers
/// there (`Clear`, and `Show less` beside it).
pub fn own_buttons(frame: &ObserveFrame) -> Vec<(i64, &Node)> {
    const ROWS: [&str; 3] = ["ListCell", "ShortLook.Platter.Content.Seamless", "swipe-action-button-identifier"];
    let windows = frame.windows.iter().filter(|w| w.kind != "keyboard" && w.app.as_deref() == Some(SPRINGBOARD));
    let nodes = windows.flat_map(|w| w.root.iter().flat_map(Node::walk).map(move |n| (w.id, n)));
    let buttons: Vec<_> = nodes.filter(|(_, n)| n.role == Role::Button && !ROWS.iter().any(|id| has_id(n, id))).collect();
    let within = |n: &Node| n.key.rsplit_once('/').map(|(container, _)| container.to_owned());
    let headers: Vec<_> = buttons.iter().filter(|(_, n)| has_id(n, "clear-button")).map(|(w, n)| (*w, within(n))).collect();
    buttons.into_iter().filter(|(w, n)| !has_id(n, "clear-button") && !headers.contains(&(*w, within(n)))).collect()
}

/// `page`'s rows after `seen`'s, whose last ones a scroll left on screen.
pub fn append_page(seen: &mut Vec<TrayRow>, page: Vec<TrayRow>) {
    let overlaps = |n: &usize| seen[seen.len() - n..].iter().zip(&page).all(|(a, b)| a.reads_as(b));
    let n = (1..=seen.len().min(page.len())).rev().find(overlaps).unwrap_or(0);
    seen.extend(page.into_iter().skip(n));
}

#[cfg(test)]
#[path = "notification_tray_tests.rs"]
mod tests;
