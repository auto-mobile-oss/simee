//! Which app the Preferences, Database and Memory panes show (#4021, part of #4024): the app in
//! front unless the person pinned another.
//!
//! [`Follow`] is pure state, one per device, shared by the three panes so the choice survives
//! moving between them. The launcher in front never replaces the app shown, and an app with
//! nothing to show gives way to the last one that had data.

use rune::tok::{self, Theme, radius, type_};
use rune::{El, col, el, row, text};

use crate::State;
use crate::debug::{Debug, DebugAction, act};

/// The most apps the open picker lists.
const SHOWN: usize = 8;

/// Bundle ids that are the device's launcher, not an app to inspect.
pub fn is_launcher(id: &str) -> bool {
    let l = id.to_ascii_lowercase();
    l == "com.apple.springboard"
        || l == "com.android.systemui"
        || l.ends_with(".launcher")
        || l.contains(".launcher.")
        || l.contains("launcher3")
        || l.ends_with(".home")
}

/// An app's name from its bundle id: the last part, capitalized (`foreground` has no label).
pub fn name(id: &str) -> String {
    // The few system apps whose bundle id's last part isn't what the device calls them.
    let known = match id {
        "com.apple.mobilesafari" => Some("Safari"),
        "com.apple.Preferences" => Some("Settings"),
        "com.apple.mobilemail" => Some("Mail"),
        "com.apple.mobilephone" => Some("Phone"),
        "com.apple.MobileSMS" => Some("Messages"),
        "com.apple.mobilenotes" => Some("Notes"),
        _ => None,
    };
    if let Some(n) = known {
        return n.to_owned();
    }
    let last = id.rsplit('.').find(|p| !p.is_empty()).unwrap_or(id);
    let mut c = last.chars();
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

/// Whether `app` matches a search: its name or bundle id contains `query`, ignoring case.
pub fn matches(app: &str, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty() || app.to_lowercase().contains(&q) || name(app).to_lowercase().contains(&q)
}

/// The apps the picker lists: those used here first, newest first, then the device's own, then
/// the system's, each alphabetically.
pub fn picker(apps: &[String], recent: &[String]) -> Vec<String> {
    let mut out: Vec<String> = recent.iter().filter(|r| apps.contains(r)).cloned().collect();
    for a in crate::prefs_pane::picker_order(apps) {
        if !out.contains(&a) {
            out.push(a);
        }
    }
    out
}

/// The most apps remembered as recently used.
const RECENT: usize = 8;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Follow {
    pinned: Option<String>,
    /// The newest app in front that wasn't the launcher.
    front: Option<String>,
    /// The last app a pane found data for.
    data: Option<String>,
    /// Apps in front that a pane found nothing for.
    empty: Vec<String>,
    recent: Vec<String>,
}

impl Follow {
    /// The app the panes show: the pinned one; else the app in front, unless it has nothing to
    /// show and another had.
    pub fn target(&self) -> Option<&str> {
        if let Some(p) = &self.pinned {
            return Some(p);
        }
        match (&self.front, &self.data) {
            (Some(f), Some(d)) if self.empty.contains(f) => Some(d),
            (Some(f), _) => Some(f),
            (None, d) => d.as_deref(),
        }
    }

    pub fn pinned(&self) -> bool {
        self.pinned.as_deref().is_some()
    }

    pub fn recent(&self) -> &[String] {
        &self.recent
    }

    /// The app in front is `id` (none: not known). The launcher changes nothing.
    pub fn note_front(&mut self, id: Option<&str>) {
        let Some(id) = id.filter(|i| !is_launcher(i)) else { return };
        if self.front.as_deref() != Some(id) {
            self.front = Some(id.to_owned());
            self.empty.retain(|e| e != id);
            self.used(id);
        }
    }

    /// The person picked `app`: it stays when the app in front changes.
    pub fn pin(&mut self, app: &str) {
        self.pinned = Some(app.to_owned());
        self.used(app);
    }

    /// Back to following the app in front.
    pub fn unpin(&mut self) {
        self.pinned = None;
    }

    /// A pane read `app` and found `data` or nothing.
    pub fn found(&mut self, app: &str, data: bool) {
        if data {
            self.empty.retain(|e| e != app);
            self.data = Some(app.to_owned());
        } else if !self.empty.iter().any(|e| e == app) {
            self.empty.push(app.to_owned());
        }
    }

    fn used(&mut self, app: &str) {
        self.recent.retain(|r| r != app);
        self.recent.insert(0, app.to_owned());
        self.recent.truncate(RECENT);
    }
}

/// The line saying which app a pane shows and why.
pub fn status(app: &str, pinned: bool) -> String {
    if pinned { format!("{}, picked", name(app)) } else { format!("{}, the app in front", name(app)) }
}

fn tile(app: &str, t: Theme) -> El {
    let initial = name(app).chars().next().map_or_else(String::new, |c| c.to_uppercase().collect());
    el().size(22.0, 22.0).radius(radius::SM).fill(tok::accent(0, true)).center().child(text(initial).font(type_::LABEL).color(t.text))
}

fn button(key: &str, label: &str, help: &str, t: Theme, a: DebugAction) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .help(help.to_owned())
        .h(22.0)
        .px(8.0)
        .center_y()
        .radius(radius::SM)
        .fill(t.control_off)
        .hover(t.hover)
        .on_press(act::<State>(a))
        .child(text(label.to_owned()).font(type_::LABEL).color(t.text))
}

/// The one row the Preferences, Database and Memory panes pick their app with: the app shown
/// (icon and name, and why), Follow when another was picked, and Change, which opens a search
/// over the device's apps, those used here first.
pub fn picker_row(d: &Debug, key: &str, t: Theme) -> El {
    let follow = d.follow();
    let pinned = follow.is_some_and(Follow::pinned);
    let app = follow.and_then(Follow::target).map(str::to_owned);
    let mut head = row().key(format!("{key}-app")).w_full().gap(6.0).center_y();
    match &app {
        Some(app) => {
            head = head.child(tile(app, t)).child(
                text(status(app, pinned)).key(format!("{key}-following")).font(type_::LABEL).color(t.text).grow(1.0).truncate().min_w(0.0),
            );
        }
        None => {
            head = head.child(
                text("Waiting for an app to be in front")
                    .key(format!("{key}-following"))
                    .font(type_::LABEL)
                    .color(t.text_secondary)
                    .grow(1.0),
            );
        }
    }
    if pinned {
        head = head.child(button(
            &format!("{key}-follow"),
            "Follow the app in front",
            "Show whichever app is in front",
            t,
            DebugAction::Follow,
        ));
    }
    head = head.child(button(&format!("{key}-change"), "Change", "Pick another app", t, DebugAction::TogglePicker));
    let mut c = col().key(key.to_owned()).w_full().gap(4.0).child(head);
    if !d.app_picker {
        return c;
    }
    c = c.child(
        rune::text_input(&d.app_search, type_::MONO_CAPTION)
            .key(format!("{key}-search"))
            .label("Search apps".to_owned())
            .single_line()
            .color(t.text)
            .w_full()
            .px(4.0)
            .radius(radius::SM)
            .fill(t.control_off)
            .border(1.0, tok::accent(0, true))
            .on_edit(|s: &mut State| &mut s.debug.app_search),
    );
    let apps = picker(&d.prefs.apps, follow.map_or(&[][..], Follow::recent));
    let found: Vec<&String> = apps.iter().filter(|a| matches(a, &d.app_search.text)).collect();
    for a in found.iter().take(SHOWN) {
        c = c.child(
            row()
                .key(format!("{key}-pick-{a}"))
                .role("button")
                .label(name(a))
                .w_full()
                .h(26.0)
                .gap(6.0)
                .px(4.0)
                .center_y()
                .radius(radius::SM)
                .hover(t.hover)
                .on_press(act::<State>(DebugAction::PickApp((*a).clone())))
                .child(tile(a, t))
                .child(text(name(a)).font(type_::LABEL).color(t.text).truncate().min_w(0.0))
                .child(text((*a).clone()).font(type_::MONO_CAPTION).color(t.text_secondary).grow(1.0).truncate().min_w(0.0)),
        );
    }
    if found.is_empty() {
        c = c.child(text("No app matches").key(format!("{key}-none")).font(type_::LABEL).color(t.text_secondary));
    } else if found.len() > SHOWN {
        c = c.child(text(format!("{} more: type to narrow", found.len() - SHOWN)).font(type_::LABEL).color(t.text_secondary));
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_the_app_in_front() {
        let mut f = Follow::default();
        assert_eq!(f.target(), None);
        f.note_front(Some("com.apple.Preferences"));
        assert_eq!(f.target(), Some("com.apple.Preferences"));
        f.note_front(Some("com.apple.mobilesafari"));
        assert_eq!(f.target(), Some("com.apple.mobilesafari"));
    }

    #[test]
    fn the_launcher_in_front_keeps_the_app() {
        let mut f = Follow::default();
        f.note_front(Some("com.apple.mobilesafari"));
        f.note_front(Some("com.apple.springboard"));
        f.note_front(None);
        assert_eq!(f.target(), Some("com.apple.mobilesafari"));
        assert!(is_launcher("com.google.android.apps.nexuslauncher.launcher") || is_launcher("com.android.launcher3"));
    }

    #[test]
    fn a_pinned_app_stays_until_unpinned() {
        let mut f = Follow::default();
        f.note_front(Some("a.one"));
        f.pin("b.two");
        f.note_front(Some("c.three"));
        assert!(f.pinned());
        assert_eq!(f.target(), Some("b.two"));
        f.unpin();
        assert_eq!(f.target(), Some("c.three"));
    }

    #[test]
    fn an_app_with_nothing_gives_way_to_the_last_with_data() {
        let mut f = Follow::default();
        f.note_front(Some("a.one"));
        f.found("a.one", true);
        f.note_front(Some("b.two"));
        f.found("b.two", false);
        assert_eq!(f.target(), Some("a.one"));
        f.note_front(Some("a.one"));
        f.note_front(Some("b.two"));
        // In front again, it is read again.
        assert_eq!(f.target(), Some("b.two"));
    }

    #[test]
    fn nothing_anywhere_still_shows_the_front_app() {
        let mut f = Follow::default();
        f.note_front(Some("b.two"));
        f.found("b.two", false);
        assert_eq!(f.target(), Some("b.two"));
    }

    #[test]
    fn the_picker_lists_recent_first_and_filters() {
        let apps: Vec<String> = ["com.apple.x", "z.app", "a.app"].map(String::from).into();
        let mut f = Follow::default();
        f.note_front(Some("z.app"));
        f.pin("com.apple.x");
        assert_eq!(picker(&apps, f.recent()), ["com.apple.x", "z.app", "a.app"]);
        assert!(matches("com.apple.mobilesafari", "Safari") && !matches("a.app", "safari"));
        assert_eq!(name("com.apple.mobilesafari"), "Safari");
    }
}
