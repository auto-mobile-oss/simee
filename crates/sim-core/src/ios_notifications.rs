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
use crate::plist::archive::{Error, Obj, decode_bytes};

/// The store's folder in a device's data directory.
pub const FOLDER: &str = "Library/UserNotifications";
/// Which folder is which app's.
pub const INDEX: &str = "Library.plist";
/// An app's delivered notifications, in its folder.
pub const DELIVERED: &str = "DeliveredNotifications.plist";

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
}

impl Listed<'_> {
    /// Whether `row` may draw it. One without a title has another in its place, the app's.
    fn reads_as(&self, row: &TrayRow, list: &[Listed<'_>]) -> bool {
        let agree = |listed: Option<&str>, drawn: &Option<String>| match (listed, drawn) {
            (Some(l), Some(d)) => same(l, d),
            (Some(_), None) => false,
            (None, _) => true,
        };
        self.of(row, list) && agree(self.title, &row.title) && agree(self.text, &row.text)
    }

    /// Whether its app may be the row's. A name that is no listed app's is drawn in the device's
    /// language, and may be that of any app.
    fn of(&self, row: &TrayRow, list: &[Listed<'_>]) -> bool {
        let Some(drawn) = row.app.as_deref() else { return true };
        self.app.is_some_and(|a| same(a, drawn)) || !list.iter().any(|n| n.app.is_some_and(|a| same(a, drawn)))
    }
}

/// Which of `list` (newest first) each of `rows` (top to bottom, a run without gaps) can be: a
/// stack's are all it holds. More than one for a row that isn't a stack means that they read the
/// same and nothing tells them apart; none, that no notification reads like the row.
///
/// Notification Center draws a stack per app and thread, newest first, and draws those that came
/// since the device was last unlocked above the older ones, in stacks of their own. When that was
/// isn't known, so every answer that draws exactly these rows counts.
/// With `top`, the first row is the first of all.
pub fn place(rows: &[TrayRow], list: &[Listed<'_>], top: bool) -> Vec<BTreeSet<usize>> {
    let mut can = vec![BTreeSet::new(); rows.len()];
    let headed = headed(rows);
    let mut tried: Vec<Vec<Vec<usize>>> = Vec::new();
    for unlocked in 0..=list.len() {
        let mut stacks = stacks(list, 0..unlocked);
        stacks.extend(self::stacks(list, unlocked..list.len()));
        if tried.contains(&stacks) {
            continue;
        }
        for (s, stack) in stacks.iter().enumerate().take(if top { 1 } else { usize::MAX }) {
            for first in 0..if top { 1 } else { stack.len() } {
                if let Some(held) = walk(rows, &headed, list, &stacks[s..], first) {
                    can.iter_mut().zip(held).for_each(|(can, held)| can.extend(held));
                }
            }
        }
        tried.push(stacks);
    }
    if can.iter().any(BTreeSet::is_empty) {
        // Drawn another way (grouped by app, or not at all; still moving): by what they read alone.
        for (row, can) in rows.iter().zip(&mut can) {
            let may = |n: &Listed<'_>| if row.stacked { n.of(row, list) } else { n.reads_as(row, list) };
            *can = (0..list.len()).filter(|i| may(&list[*i])).collect();
        }
    }
    can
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

/// Whether each row has room for a header above it, as the first of an opened stack has (its app's
/// name and `Show less`) and the first of the older ones; `None` where that can't be told: for the
/// first row and the last, and in the pile at the bottom edge, where rows cover each other.
fn headed(rows: &[TrayRow]) -> Vec<Option<bool>> {
    let gap = |i: usize| Some(rows.get(i)?.bounds.y - rows[i.checked_sub(1)?].bounds.y - rows[i - 1].bounds.height);
    let told = |i: usize| {
        let (above, below) = (gap(i)?, gap(i + 1)?);
        (above >= 0 && below >= 0).then(|| above > rows[i].bounds.height.min(rows[i - 1].bounds.height) / 2)
    };
    (0..rows.len()).map(told).collect()
}

/// What each row holds if the first is the `at`th of the first stack; `None` when they don't fit.
fn walk(rows: &[TrayRow], headed: &[Option<bool>], list: &[Listed<'_>], stacks: &[Vec<usize>], mut at: usize) -> Option<Vec<Vec<usize>>> {
    let mut left = stacks.iter();
    let mut stack = left.next()?;
    let mut held = Vec::with_capacity(rows.len());
    for (row, headed) in rows.iter().zip(headed) {
        if at == stack.len() {
            (stack, at) = (left.next()?, 0);
        }
        if !list[stack[at]].reads_as(row, list) || (row.stacked && (at > 0 || stack.len() == 1)) {
            return None;
        }
        // A header is above an opened stack, and never within one.
        let opened = at == 0 && stack.len() > 1 && !row.stacked;
        if headed.is_some_and(|h| if h { at > 0 } else { opened }) {
            return None;
        }
        let end = if row.stacked { stack.len() } else { at + 1 };
        held.push(stack[at..end].to_vec());
        at = end;
    }
    Some(held)
}

#[cfg(test)]
#[path = "ios_notifications_tests.rs"]
mod tests;
