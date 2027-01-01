//! An iOS simulator's delivered notifications (#5632): what `usernotificationsd` keeps of them under
//! `Library/UserNotifications`, one folder per app named in `Library.plist`, each with a keyed
//! archive, `DeliveredNotifications.plist`. A post, a dismissal and an app that takes one back are
//! in it within milliseconds, whatever the screen shows, a locked one included.
//!
//! Notification Center draws the same notifications without their identifiers; [`place`] says which
//! of them each drawn row can be.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::notification_tray::{TrayRow, same};
use sim_core::plist::archive::{Error, Obj, decode_bytes};

/// The store's folder in a device's data directory.
pub const FOLDER: &str = "Library/UserNotifications";
/// Which folder is which app's.
pub const INDEX: &str = "Library.plist";
/// An app's delivered notifications, in its folder.
pub const DELIVERED: &str = "DeliveredNotifications.plist";

/// An app's registration for pushes, in its folder: there from the moment it asks for a device token
/// until it is uninstalled.
pub const REGISTRATION: &str = "PushRegistration.plist";

/// 2001-01-01, where the store's times count from, in seconds since 1970.
const EPOCH: f64 = 978_307_200.0;

/// One delivered notification.
#[derive(Clone, Debug, PartialEq)]
pub struct Delivered {
    pub bundle_id: String,
    /// What the app (or, for a push, the system) calls the request: a later one with the same
    /// identifier takes its place.
    pub identifier: String,
    pub title: Option<String>,
    pub subtitle: Option<String>,
    pub text: Option<String>,
    /// Notifications of one thread are drawn as one stack.
    pub thread: Option<String>,
    /// By the device's clock, ms since 1970.
    pub posted_ms: i64,
}

impl Delivered {
    /// `ios|bundle id|identifier`: the same for as long as the notification is there, across a
    /// reboot too.
    pub fn key(&self) -> String {
        format!("ios|{}|{}", self.bundle_id, self.identifier)
    }

    /// As `notifications` lists it; `app` is the app's name, where the device has one.
    pub fn to_json(&self, app: Option<&str>) -> Value {
        json!({"key": self.key(), "bundle_id": self.bundle_id, "app": app, "identifier": self.identifier, "title": self.title, "subtitle": self.subtitle,
            "text": self.text, "thread": self.thread, "posted_ms": self.posted_ms, "updated_ms": self.posted_ms})
    }
}

/// The apps in [`INDEX`], each with its folder's name.
pub fn apps(index: &[u8]) -> Result<Vec<(String, String)>, Error> {
    let Obj::Dict(entries) = decode_bytes(index)? else { return Err(Error::NotAnArchive("the index isn't a dictionary")) };
    let named = |o: &Obj| match o {
        Obj::Uuid(b) => {
            let hex: String = b.iter().map(|b| format!("{b:02X}")).collect();
            Some([&hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]].join("-"))
        }
        other => text(Some(other)),
    };
    let entry = |(app, folder): &(Obj, Obj)| Some((text(Some(app))?, named(folder)?));
    entries.iter().map(|e| entry(e).ok_or(Error::NotAnArchive("the index names an app or its folder another way"))).collect()
}

/// The notifications in an app's [`DELIVERED`] that Notification Center holds, in the file's order.
pub fn delivered(bundle_id: &str, archive: &[u8]) -> Result<Vec<Delivered>, Error> {
    let items = match decode_bytes(archive)? {
        Obj::Null => return Ok(Vec::new()),
        Obj::Array(items) => items,
        _ => return Err(Error::NotAnArchive("the delivered notifications aren't a list")),
    };
    let held = |n: &&Obj| n.get("UNNotificationNotificationCenterDestination") != Some(&Obj::Bool(false));
    let read = |n: &Obj| {
        let given = |k: &str| text(n.get(k)).filter(|t| !t.is_empty());
        let n = Delivered {
            bundle_id: bundle_id.to_owned(),
            identifier: given("AppNotificationIdentifier")?,
            title: given("AppNotificationTitle"),
            subtitle: given("AppNotificationSubtitle"),
            text: given("AppNotificationMessage"),
            thread: given("SBSPushStoreNotificationThreadKey"),
            posted_ms: date(n.get("AppNotificationCreationDate")?)?,
        };
        // A push that shows nothing (a badge, a sound) isn't delivered: without a text, the format is another.
        (n.title.is_some() || n.subtitle.is_some() || n.text.is_some()).then_some(n)
    };
    items
        .iter()
        .filter(held)
        .map(|n| read(n).ok_or(Error::NotAnArchive("a delivered notification lacks its identifier, its date or any text")))
        .collect()
}

/// Where an app is with its device token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushRegistration {
    /// There is no [`REGISTRATION`]: it hasn't called `registerForRemoteNotifications` since it was
    /// installed, or did without the `aps-environment` entitlement.
    Never,
    /// It asked, and Apple's push service hasn't answered.
    Asked,
    Token,
}

/// An app's [`REGISTRATION`]. Only whether there is a token is read out, never the token.
pub fn registration(archive: &[u8]) -> Result<PushRegistration, Error> {
    let kept = decode_bytes(archive)?;
    match kept.get("Token") {
        Some(Obj::Data(token)) if !token.is_empty() => Ok(PushRegistration::Token),
        None | Some(Obj::Null) if kept.get("TokenIdentifier").is_some() => Ok(PushRegistration::Asked),
        _ => Err(Error::NotAnArchive("the push registration has another form")),
    }
}

/// Newest first, as `notifications` lists them.
pub fn sort(all: &mut [Delivered]) {
    all.sort_by_key(|n| std::cmp::Reverse(n.posted_ms));
}

fn text(o: Option<&Obj>) -> Option<String> {
    match o? {
        Obj::String(s) => Some(s.clone()),
        Obj::Object { class, fields } if class == "NSMutableString" => {
            fields.iter().find(|(k, _)| k == "NS.string")?.1.as_str().map(str::to_owned)
        }
        _ => None,
    }
}

fn date(o: &Obj) -> Option<i64> {
    let Obj::Object { class, fields } = o else { return None };
    let time = fields.iter().find(|(k, _)| k == "NS.time" && class == "NSDate")?;
    let seconds = match time.1 {
        Obj::Real(s) => s,
        Obj::Int(s) => s as f64,
        _ => return None,
    };
    Some(((seconds + EPOCH) * 1000.0).round() as i64)
}

/// A listed notification as [`place`] compares it with a row.
#[derive(Clone, Copy, Debug, Default)]
pub struct Listed<'a> {
    pub bundle_id: &'a str,
    pub thread: &'a str,
    /// The app's name on the screen, where it is known.
    pub app: Option<&'a str>,
    pub title: Option<&'a str>,
    pub text: Option<&'a str>,
    /// Seconds since it was posted.
    pub age: Option<i64>,
}

impl Listed<'_> {
    /// Whether `row` may draw it. One without a title has another in its place, the app's.
    fn reads_as(&self, row: &TrayRow, rows: &[TrayRow], list: &[Listed<'_>]) -> bool {
        let agree = |listed: Option<&str>, drawn: &Option<String>| match (listed, drawn) {
            (Some(l), Some(d)) => same(l, d),
            (Some(_), None) => false,
            (None, _) => true,
        };
        self.of(row, rows, list) && agree(self.title, &row.title) && agree(self.text, &row.text) && self.aged_as(row)
    }

    /// Whether its age may be what the row says: the minutes, rounded down, in the device's language,
    /// and up to one behind. Only for those of the last hour; what a row says later isn't known here.
    fn aged_as(&self, row: &TrayRow) -> bool {
        let numbers = |s: &str| s.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse::<i64>().ok()).collect::<Vec<_>>();
        match (self.age, row.time.as_deref().map(numbers).as_deref()) {
            (Some(age), Some([minutes])) if age < 58 * 60 => age + 10 >= minutes * 60 && age < (minutes + 2) * 60,
            _ => true,
        }
    }

    /// Whether its app may be the row's. A name that is no listed app's is drawn in the device's
    /// language, and may be that of any app but those `rows` draw by the name listed.
    fn of(&self, row: &TrayRow, rows: &[TrayRow], list: &[Listed<'_>]) -> bool {
        let Some(drawn) = row.app.as_deref() else { return true };
        let named = |app: Option<&str>, drawn: &str| app.is_some_and(|a| same(a, drawn));
        let elsewhere = || rows.iter().any(|r| r.app.as_deref().is_some_and(|d| named(self.app, d)));
        named(self.app, drawn) || (!elsewhere() && !list.iter().any(|n| named(n.app, drawn)))
    }
}

/// Which of `list` (newest first) each of `rows` (top to bottom, a run without gaps) can be: a
/// stack's are all it holds. More than one for a row that isn't a stack means that they read the
/// same and nothing tells them apart; none, that no notification reads like the row.
///
/// Notification Center draws a stack per app and thread, and draws those that came since the device
/// was last unlocked above the older ones, in a section and in stacks of their own. When that was
/// isn't known, so every answer that draws exactly these rows counts. The order of the stacks says
/// nothing: one keeps its place when its newest is dismissed. The time a row shows does.
/// With `ends.0` the first row is the first of all, with `ends.1` the last is the last. The `fresh` newest of the list may not be drawn yet.
pub fn place(rows: &[TrayRow], list: &[Listed<'_>], ends: (bool, bool), fresh: usize) -> Vec<BTreeSet<usize>> {
    let mut can = vec![BTreeSet::new(); rows.len()];
    if let Some(groups) = groups(rows, ends) {
        let mut tried = BTreeSet::new();
        for from in 0..=fresh.min(list.len()) {
            for unlocked in from..=list.len() {
                let sections = [stacks(list, from..unlocked), stacks(list, unlocked..list.len())];
                if tried.insert(sections.clone()) {
                    fit(rows, &groups, list, &sections, ends, &mut can);
                }
            }
        }
    }
    if can.iter().any(BTreeSet::is_empty) {
        // Drawn another way (grouped by app, or not at all; still moving): by what they read alone.
        for (row, can) in rows.iter().zip(&mut can) {
            let may = |n: &Listed<'_>| if row.stacked { n.of(row, rows, list) } else { n.reads_as(row, rows, list) };
            *can = (0..list.len()).filter(|i| may(&list[*i])).collect();
        }
    }
    can
}

/// Rows of one stack: a closed one's, or those drawn of one that is opened or holds a single notification.
struct Group {
    rows: std::ops::Range<usize>,
    /// The first section drawn, or the second.
    section: usize,
    /// Whether the stack's first and last notifications are among them.
    first: bool,
    last: bool,
}

/// iOS keeps each stack's rows in a container of their own, and each section's stacks in another.
/// `None` where the rows' keys don't say so.
fn groups(rows: &[TrayRow], ends: (bool, bool)) -> Option<Vec<Group>> {
    let mut out: Vec<Group> = Vec::new();
    let mut sections: Vec<&str> = Vec::new();
    let mut stack = None;
    for (i, row) in rows.iter().enumerate() {
        let within = if row.stacked { row.key.as_str() } else { row.key.rsplit_once('/').filter(|(_, own)| own.starts_with("button"))?.0 };
        if stack == Some(within) && !row.stacked {
            out.last_mut()?.rows.end = i + 1;
            continue;
        }
        stack = Some(within);
        let section = within.rsplit_once('/')?.0;
        if sections.last() != Some(&section) {
            sections.push(section);
        }
        out.push(Group { rows: i..i + 1, section: sections.len() - 1, first: ends.0 || i > 0, last: true });
    }
    // More of it may be below the screen.
    out.last_mut()?.last = ends.1;
    (sections.len() <= 2).then_some(out)
}

/// Adds what each row holds in every way to give each group a stack of its own.
fn fit(
    rows: &[TrayRow],
    groups: &[Group],
    list: &[Listed<'_>],
    sections: &[Vec<Vec<usize>>; 2],
    ends: (bool, bool),
    can: &mut [BTreeSet<usize>],
) {
    let [new, old] = sections;
    let both = groups.last().is_some_and(|g| g.section == 1);
    let ways: &[usize] = if both || ends.0 { &[0] } else { &[0, 1] };
    for first in ways {
        // A section whose ends are both on the screen is drawn whole.
        let whole = |s: usize| (s > *first || ends.0) && (s < first + usize::from(both) || ends.1);
        let drawn = |s: usize| groups.iter().filter(|g| g.section + first == s).count();
        if (both && old.is_empty()) || [new, old].iter().enumerate().any(|(s, all)| whole(s) && drawn(s) != all.len()) {
            continue;
        }
        let stacks: Vec<(usize, &Vec<usize>)> =
            sections.iter().enumerate().flat_map(|(s, all)| all.iter().map(move |one| (s, one))).collect();
        // Where in each stack a group's rows can begin.
        let begins = |g: &Group, (s, stack): (usize, &Vec<usize>)| -> Vec<usize> {
            let (len, row) = (g.rows.len(), &rows[g.rows.start]);
            if s != g.section + first || len > stack.len() {
                return Vec::new();
            }
            if row.stacked {
                return if stack.len() > 1 && list[stack[0]].reads_as(row, rows, list) { vec![0] } else { Vec::new() };
            }
            let reads = |at: usize| rows[g.rows.clone()].iter().zip(&stack[at..]).all(|(row, i)| list[*i].reads_as(row, rows, list));
            let ends = 0..=stack.len() - len;
            ends.filter(|at| (!g.first || *at == 0) && (!g.last || at + len == stack.len()) && reads(*at)).collect()
        };
        let begins: Vec<Vec<Vec<usize>>> = groups.iter().map(|g| stacks.iter().map(|s| begins(g, *s)).collect()).collect();
        let may: Vec<Vec<usize>> = begins.iter().map(|of| (0..of.len()).filter(|s| !of[*s].is_empty()).collect()).collect();
        for (g, group) in groups.iter().enumerate() {
            for s in &may[g] {
                let mut only = may.clone();
                only[g] = vec![*s];
                if !each_its_own(&only, stacks.len()) {
                    continue;
                }
                let stack = stacks[*s].1;
                for at in &begins[g][*s] {
                    for (n, row) in group.rows.clone().enumerate() {
                        let end = if rows[row].stacked { stack.len() } else { at + n + 1 };
                        can[row].extend(&stack[at + n..end]);
                    }
                }
            }
        }
    }
}

/// Whether every group can have a stack, of those it `may` be, that no other has.
fn each_its_own(may: &[Vec<usize>], stacks: usize) -> bool {
    fn give(g: usize, may: &[Vec<usize>], seen: &mut [bool], held: &mut [Option<usize>]) -> bool {
        may[g].iter().any(|s| {
            if std::mem::replace(&mut seen[*s], true) {
                return false;
            }
            let free = held[*s].is_none_or(|other| give(other, may, seen, held));
            if free {
                held[*s] = Some(g);
            }
            free
        })
    }
    let mut held = vec![None; stacks];
    (0..may.len()).all(|g| give(g, may, &mut vec![false; stacks], &mut held))
}

/// `range` of the list as stacks, in the order of their newest.
fn stacks(list: &[Listed<'_>], range: std::ops::Range<usize>) -> Vec<Vec<usize>> {
    let mut out: Vec<Vec<usize>> = Vec::new();
    for i in range {
        let with = |s: &&mut Vec<usize>| (list[s[0]].bundle_id, list[s[0]].thread) == (list[i].bundle_id, list[i].thread);
        match out.iter_mut().find(with) {
            Some(stack) => stack.push(i),
            None => out.push(vec![i]),
        }
    }
    out
}

#[cfg(test)]
#[path = "ios_notifications_tests.rs"]
mod tests;
