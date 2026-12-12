//! The approval policy for simee's tooling (#863, design in docs/research/tooling-updates.md
//! "Approval"): three action classes, each `ask`, `auto` or `never`, the lock file that makes
//! `auto` safe, and pins. Pure: `sim-api` keeps the files and reads the host; this decides.
//!
//! The rules, all conservative:
//!
//! - `ask` is every class's default, and what an unusable `auto` falls back to: `auto` is allowed
//!   only for an item a lock file names at exactly the revision in question, so a policy of
//!   `auto` with no lock file (or one that doesn't name the item) still asks.
//! - A pinned item is never downloaded, applied or deleted, whatever the mode.
//! - `apply` is `auto` only while no device uses the target, or inside the maintenance window.
//! - `delete` is `auto` only for an item nothing references and nothing uses, never one the lock
//!   names.
//! - The policy never says yes to something `never` forbids.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// What happens to an action of one class.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// A person says yes first: the CLI prompt (`--yes` answers it), the MCP confirmation, the
    /// desktop's sheet, `confirm: true` on the socket.
    #[default]
    Ask,
    /// No prompt, within the limits in the module's rules.
    Auto,
    /// Refused, with what would have happened.
    Never,
}

impl Mode {
    pub const NAMES: &'static [&'static str] = &["ask", "auto", "never"];

    pub fn parse(text: &str) -> Result<Mode, String> {
        match text {
            "ask" => Ok(Mode::Ask),
            "auto" => Ok(Mode::Auto),
            "never" => Ok(Mode::Never),
            other => Err(format!("unknown mode '{other}': one of {}", Mode::NAMES.join(", "))),
        }
    }

    pub fn name(self) -> &'static str {
        Mode::NAMES[self as usize]
    }
}

/// The kinds of action a policy governs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Fetching bytes onto the host (`stage`).
    Download,
    /// Swapping a staged package in (`apply`, `rollback`).
    Apply,
    /// Removing something (`cleanup`).
    Delete,
}

impl Class {
    pub const ALL: [Class; 3] = [Class::Download, Class::Apply, Class::Delete];

    pub fn name(self) -> &'static str {
        match self {
            Class::Download => "download",
            Class::Apply => "apply",
            Class::Delete => "delete",
        }
    }
}

/// `<state dir>/tooling.json`'s policy: a mode per class and the maintenance window.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    #[serde(default)]
    pub download: Mode,
    #[serde(default)]
    pub apply: Mode,
    #[serde(default)]
    pub delete: Mode,
    /// `HH:MM-HH:MM` in the host's local time (see [`Window`]); `None`: no window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
}

impl Policy {
    pub fn mode(&self, class: Class) -> Mode {
        match class {
            Class::Download => self.download,
            Class::Apply => self.apply,
            Class::Delete => self.delete,
        }
    }

    pub fn set(&mut self, class: Class, mode: Mode) {
        match class {
            Class::Download => self.download = mode,
            Class::Apply => self.apply = mode,
            Class::Delete => self.delete = mode,
        }
    }

    /// Whether any class is `auto`.
    pub fn any_auto(&self) -> bool {
        Class::ALL.iter().any(|c| self.mode(*c) == Mode::Auto)
    }

    /// The window, parsed (a stored value that no longer parses is no window: it never widens
    /// what `auto` may do).
    pub fn window(&self) -> Option<Window> {
        self.window.as_deref().and_then(|w| Window::parse(w).ok())
    }
}

/// A daily maintenance window, minutes after local midnight; `start > end` wraps midnight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    start: u32,
    end: u32,
}

impl Window {
    /// `HH:MM-HH:MM`; the ends must differ.
    pub fn parse(text: &str) -> Result<Window, String> {
        let bad = || format!("window '{text}' isn't HH:MM-HH:MM (24-hour, local time)");
        let (a, b) = text.split_once('-').ok_or_else(bad)?;
        let (start, end) = (clock(a).ok_or_else(bad)?, clock(b).ok_or_else(bad)?);
        if start == end {
            return Err(format!("window '{text}' is empty: its ends are the same"));
        }
        Ok(Window { start, end })
    }

    /// Whether `minute` (after local midnight) is inside it; the start is in, the end is out.
    pub fn contains(self, minute: u32) -> bool {
        if self.start < self.end { (self.start..self.end).contains(&minute) } else { minute >= self.start || minute < self.end }
    }
}

fn clock(text: &str) -> Option<u32> {
    let (h, m) = text.split_once(':')?;
    if h.len() != 2 || m.len() != 2 {
        return None;
    }
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// The file that makes `auto` possible: exact revisions, what a farm's hosts all converge on.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lock {
    pub version: u32,
    pub packages: Vec<Locked>,
}

/// One package the lock names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Locked {
    /// The SDK package path, as `tooling_inventory` ids it (`system-images;android-36;...`).
    pub id: String,
    pub revision: String,
    /// The archive's checksum, when the lock was written from a manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
}

pub const LOCK_VERSION: u32 = 1;

impl Lock {
    /// Reads and checks a lock file's text: version 1, at least one package, each id once, each
    /// revision exact (no `latest`, no range or wildcard).
    pub fn parse(text: &str) -> Result<Lock, String> {
        let lock: Lock = serde_json::from_str(text).map_err(|e| format!("lock file doesn't parse: {e}"))?;
        lock.check()?;
        Ok(lock)
    }

    pub fn check(&self) -> Result<(), String> {
        if self.version != LOCK_VERSION {
            return Err(format!("lock file version {} isn't supported (this simee reads version {LOCK_VERSION})", self.version));
        }
        if self.packages.is_empty() {
            return Err("lock file names no packages".into());
        }
        let mut seen = BTreeSet::new();
        for p in &self.packages {
            if p.id.trim().is_empty() {
                return Err("lock file has a package with no id".into());
            }
            if !exact_revision(&p.revision) {
                return Err(format!(
                    "lock file's revision '{}' for {} isn't exact (a number such as 5 or 36.1.9, never a range or latest)",
                    p.revision, p.id
                ));
            }
            if let Some(sha) = &p.sha1
                && (sha.len() != 40 || !sha.chars().all(|c| c.is_ascii_hexdigit()))
            {
                return Err(format!("lock file's sha1 for {} isn't 40 hex digits", p.id));
            }
            if !seen.insert(p.id.as_str()) {
                return Err(format!("lock file names {} twice", p.id));
            }
        }
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&Locked> {
        self.packages.iter().find(|p| p.id == id)
    }

    /// A lock of exactly `installed` (`(id, revision)`), sorted; items without a revision are
    /// left out, since nothing exact can be said of them. `Err` when none is left.
    pub fn from_installed(installed: &[(String, Option<String>)]) -> Result<Lock, String> {
        let mut packages: Vec<Locked> = installed
            .iter()
            .filter_map(|(id, rev)| Some(Locked { id: id.clone(), revision: rev.clone()?, sha1: None }))
            .filter(|p| exact_revision(&p.revision))
            .collect();
        packages.sort_by(|a, b| a.id.cmp(&b.id));
        packages.dedup_by(|a, b| a.id == b.id);
        let lock = Lock { version: LOCK_VERSION, packages };
        lock.check().map_err(|_| "nothing installed has a known revision to lock".to_owned())?;
        Ok(lock)
    }

    /// How `installed` differs from the lock, per locked package, in the lock's order.
    pub fn drift(&self, installed: &[(String, Option<String>)]) -> Vec<Drift> {
        self.packages
            .iter()
            .filter_map(|p| {
                let have = installed.iter().find(|(id, _)| *id == p.id).map(|(_, rev)| rev.clone());
                let (kind, installed) = match have {
                    None => (DriftKind::Missing, None),
                    Some(None) => (DriftKind::Unknown, None),
                    Some(Some(r)) if r == p.revision => return None,
                    Some(Some(r)) => (DriftKind::Different, Some(r)),
                };
                Some(Drift { id: p.id.clone(), locked: p.revision.clone(), installed, kind })
            })
            .collect()
    }
}

/// A revision that names one build: letters, digits and `.`, `_`, `-`, and not a moving name.
pub fn exact_revision(rev: &str) -> bool {
    !rev.is_empty()
        && rev.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && rev.chars().any(|c| c.is_ascii_digit())
        && !matches!(rev.to_ascii_lowercase().as_str(), "latest" | "stable" | "newest")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftKind {
    /// Locked, and not installed.
    Missing,
    /// Installed, at another revision.
    Different,
    /// Installed, its revision unreadable.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Drift {
    pub id: String,
    pub locked: String,
    pub installed: Option<String>,
    pub kind: DriftKind,
}

/// The package ids excluded from updates and cleanup.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Pins(pub BTreeSet<String>);

impl Pins {
    pub fn contains(&self, id: &str) -> bool {
        self.0.contains(id)
    }

    /// Pins `id`; whether it was new.
    pub fn pin(&mut self, id: &str) -> bool {
        self.0.insert(id.to_owned())
    }

    /// Unpins `id`; whether it was pinned.
    pub fn unpin(&mut self, id: &str) -> bool {
        self.0.remove(id)
    }
}

/// What a decision is about.
#[derive(Clone, Debug)]
pub struct Action<'a> {
    pub class: Class,
    /// The package id.
    pub id: &'a str,
    /// The revision the action leads to (download, apply); `None` for a delete.
    pub revision: Option<&'a str>,
    /// What an `apply` replaces or a `delete` removes is used by no device (`Some(false)`);
    /// `None` is not knowing, which never counts as idle.
    pub in_use: Option<bool>,
    /// Nothing references it (a delete's candidate).
    pub unreferenced: bool,
}

/// The host's clock and conditions a decision reads.
#[derive(Clone, Copy, Debug, Default)]
pub struct Context {
    /// Minutes after local midnight, `None` when unknown.
    pub minute_of_day: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Go ahead without asking.
    Allow,
    /// A person must say yes; the reason `auto` didn't apply, when it was asked for.
    Ask(Option<String>),
    /// Don't, and why.
    Refuse(String),
}

/// What the policy says about `action`. `lock` is the lock file's content (`None`: none, or one
/// that didn't read), `pins` the pinned ids.
pub fn decide(policy: &Policy, lock: Option<&Lock>, pins: &Pins, ctx: Context, action: &Action) -> Decision {
    let class = action.class.name();
    if pins.contains(action.id) {
        return Decision::Refuse(format!("{} is pinned: `simee tooling pin --unpin` it first ({class} refused)", action.id));
    }
    match policy.mode(action.class) {
        Mode::Never => Decision::Refuse(format!("policy: {class} is `never`")),
        Mode::Ask => Decision::Ask(None),
        Mode::Auto => match auto_blocker(policy, lock, ctx, action) {
            None => Decision::Allow,
            Some(why) => Decision::Ask(Some(format!("{class} is `auto` but {why}, so it asks"))),
        },
    }
}

/// Why an `auto` class can't go ahead for `action`, `None` when it can.
fn auto_blocker(policy: &Policy, lock: Option<&Lock>, ctx: Context, action: &Action) -> Option<String> {
    let Some(lock) = lock else { return Some("there is no usable lock file".into()) };
    let locked = lock.get(action.id);
    match action.class {
        Class::Download | Class::Apply => {
            let Some(rev) = action.revision else { return Some("it names no revision".into()) };
            match locked {
                Some(l) if l.revision == rev => {}
                Some(l) => return Some(format!("the lock pins {} at {}, not {rev}", action.id, l.revision)),
                None => return Some(format!("the lock doesn't name {}", action.id)),
            }
            if action.class == Class::Apply {
                let in_window = matches!((policy.window(), ctx.minute_of_day), (Some(w), Some(m)) if w.contains(m));
                if action.in_use != Some(false) && !in_window {
                    return Some("a device may be using the target and it is outside the maintenance window".into());
                }
            }
            None
        }
        Class::Delete => {
            if locked.is_some() {
                return Some(format!("the lock names {}", action.id));
            }
            if action.in_use != Some(false) {
                return Some("it may be in use".into());
            }
            (!action.unreferenced).then(|| "something still references it".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMG: &str = "system-images;android-36;google_apis;arm64-v8a";

    fn lock(revs: &[(&str, &str)]) -> Lock {
        Lock { version: 1, packages: revs.iter().map(|(id, r)| Locked { id: (*id).into(), revision: (*r).into(), sha1: None }).collect() }
    }

    fn auto() -> Policy {
        Policy { download: Mode::Auto, apply: Mode::Auto, delete: Mode::Auto, window: None }
    }

    fn act(class: Class, rev: Option<&'static str>) -> Action<'static> {
        Action { class, id: IMG, revision: rev, in_use: Some(false), unreferenced: true }
    }

    fn decide_with(p: &Policy, l: Option<&Lock>, pins: &Pins, a: &Action) -> Decision {
        decide(p, l, pins, Context::default(), a)
    }

    #[test]
    fn everything_asks_by_default() {
        let p = Policy::default();
        assert!(!p.any_auto());
        for c in Class::ALL {
            let l = lock(&[(IMG, "5")]);
            assert_eq!(decide_with(&p, Some(&l), &Pins::default(), &act(c, Some("5"))), Decision::Ask(None));
        }
    }

    #[test]
    fn never_refuses_even_what_a_lock_names() {
        let p = Policy { download: Mode::Never, ..Policy::default() };
        let l = lock(&[(IMG, "5")]);
        let d = decide_with(&p, Some(&l), &Pins::default(), &act(Class::Download, Some("5")));
        assert!(matches!(d, Decision::Refuse(ref w) if w.contains("`never`")), "{d:?}");
    }

    #[test]
    fn auto_without_a_lock_asks() {
        let d = decide_with(&auto(), None, &Pins::default(), &act(Class::Download, Some("5")));
        assert!(matches!(d, Decision::Ask(Some(ref w)) if w.contains("no usable lock file")), "{d:?}");
    }

    #[test]
    fn auto_downloads_and_applies_only_the_locked_revision() {
        let l = lock(&[(IMG, "5")]);
        let none = Pins::default();
        assert_eq!(decide_with(&auto(), Some(&l), &none, &act(Class::Download, Some("5"))), Decision::Allow);
        let newer = decide_with(&auto(), Some(&l), &none, &act(Class::Download, Some("6")));
        assert!(matches!(newer, Decision::Ask(Some(ref w)) if w.contains("pins") && w.contains("not 6")), "{newer:?}");
        let other = Action { id: "platform-tools", ..act(Class::Download, Some("5")) };
        let d = decide_with(&auto(), Some(&l), &none, &other);
        assert!(matches!(d, Decision::Ask(Some(ref w)) if w.contains("doesn't name")), "{d:?}");
        let unnamed = decide_with(&auto(), Some(&l), &none, &act(Class::Download, None));
        assert!(matches!(unnamed, Decision::Ask(Some(_))));
    }

    #[test]
    fn auto_apply_needs_an_idle_target_or_the_window() {
        let l = lock(&[(IMG, "5")]);
        let none = Pins::default();
        let p = Policy { window: Some("02:00-04:00".into()), ..auto() };
        let busy = Action { in_use: Some(true), ..act(Class::Apply, Some("5")) };
        let unknown = Action { in_use: None, ..act(Class::Apply, Some("5")) };
        assert_eq!(decide_with(&p, Some(&l), &none, &act(Class::Apply, Some("5"))), Decision::Allow, "idle");
        assert!(matches!(decide_with(&p, Some(&l), &none, &busy), Decision::Ask(Some(_))), "busy, no clock");
        assert!(matches!(decide_with(&p, Some(&l), &none, &unknown), Decision::Ask(Some(_))), "not knowing isn't idle");
        let at = |m| decide(&p, Some(&l), &none, Context { minute_of_day: Some(m) }, &busy);
        assert_eq!(at(3 * 60), Decision::Allow, "busy, inside the window");
        assert!(matches!(at(5 * 60), Decision::Ask(Some(_))), "busy, outside it");
    }

    #[test]
    fn auto_delete_only_unreferenced_unused_and_unlocked() {
        let none = Pins::default();
        let l = lock(&[("platform-tools", "37")]);
        assert_eq!(decide_with(&auto(), Some(&l), &none, &act(Class::Delete, None)), Decision::Allow);
        let referenced = Action { unreferenced: false, ..act(Class::Delete, None) };
        assert!(matches!(decide_with(&auto(), Some(&l), &none, &referenced), Decision::Ask(Some(_))));
        let unknown = Action { in_use: None, ..act(Class::Delete, None) };
        assert!(matches!(decide_with(&auto(), Some(&l), &none, &unknown), Decision::Ask(Some(_))));
        let named = Action { id: "platform-tools", ..act(Class::Delete, None) };
        assert!(matches!(decide_with(&auto(), Some(&l), &none, &named), Decision::Ask(Some(ref w)) if w.contains("lock names")));
    }

    #[test]
    fn a_pin_refuses_in_every_mode() {
        let mut pins = Pins::default();
        assert!(pins.pin(IMG) && !pins.pin(IMG));
        let l = lock(&[(IMG, "5")]);
        for p in [Policy::default(), auto()] {
            for c in Class::ALL {
                let d = decide_with(&p, Some(&l), &pins, &act(c, Some("5")));
                assert!(matches!(d, Decision::Refuse(ref w) if w.contains("pinned")), "{c:?} {d:?}");
            }
        }
        assert!(pins.unpin(IMG) && !pins.unpin(IMG));
        assert_eq!(decide_with(&auto(), Some(&l), &pins, &act(Class::Download, Some("5"))), Decision::Allow);
    }

    #[test]
    fn windows_wrap_midnight_and_reject_nonsense() {
        let night = Window::parse("22:00-02:00").expect("wraps");
        assert!(night.contains(23 * 60) && night.contains(60) && !night.contains(2 * 60) && night.contains(22 * 60));
        let day = Window::parse("09:00-17:30").expect("day");
        assert!(day.contains(9 * 60) && day.contains(17 * 60 + 29) && !day.contains(17 * 60 + 30));
        for bad in ["", "9:00-10:00", "09:00", "24:00-01:00", "09:60-10:00", "10:00-10:00", "a-b"] {
            assert!(Window::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(Policy { window: Some("garbage".into()), ..auto() }.window(), None);
    }

    #[test]
    fn mode_names_round_trip() {
        for n in Mode::NAMES {
            assert_eq!(Mode::parse(n).expect("mode").name(), *n);
        }
        assert!(Mode::parse("always").expect_err("unknown").contains("ask, auto, never"));
        assert_eq!(serde_json::to_string(&Mode::Auto).expect("json"), "\"auto\"");
    }

    #[test]
    fn policy_json_defaults_and_rejects_misspellings() {
        assert_eq!(serde_json::from_str::<Policy>("{}").expect("empty"), Policy::default());
        assert!(serde_json::from_str::<Policy>(r#"{"cadence": "auto"}"#).is_err());
        assert!(serde_json::from_str::<Policy>(r#"{"apply": "sometimes"}"#).is_err());
    }

    #[test]
    fn lock_parse_checks_the_file() {
        let ok = format!(r#"{{"version":1,"packages":[{{"id":"{IMG}","revision":"5","sha1":"{}"}}]}}"#, "a".repeat(40));
        assert_eq!(Lock::parse(&ok).expect("ok").get(IMG).map(|l| l.revision.as_str()), Some("5"));
        let cases = [
            (r#"{"version":2,"packages":[{"id":"a","revision":"1"}]}"#, "version 2"),
            (r#"{"version":1,"packages":[]}"#, "no packages"),
            (r#"{"version":1,"packages":[{"id":"a","revision":"latest"}]}"#, "isn't exact"),
            (r#"{"version":1,"packages":[{"id":"a","revision":"^5"}]}"#, "isn't exact"),
            (r#"{"version":1,"packages":[{"id":"a","revision":""}]}"#, "isn't exact"),
            (r#"{"version":1,"packages":[{"id":"a","revision":"1"},{"id":"a","revision":"2"}]}"#, "twice"),
            (r#"{"version":1,"packages":[{"id":"a","revision":"1","sha1":"xyz"}]}"#, "40 hex"),
            (r#"{"version":1,"packages":[{"id":"a","revision":"1","extra":1}]}"#, "doesn't parse"),
            ("not json", "doesn't parse"),
        ];
        for (text, want) in cases {
            let e = Lock::parse(text).expect_err(text);
            assert!(e.contains(want), "{text}: {e}");
        }
    }

    #[test]
    fn drift_reports_missing_different_and_unknown_only() {
        let l = lock(&[("a", "1"), ("b", "2"), ("c", "3"), ("d", "4")]);
        let installed =
            vec![("a".into(), Some("1".into())), ("b".into(), Some("9".into())), ("c".into(), None), ("extra".into(), Some("1".into()))];
        let d = l.drift(&installed);
        let got: Vec<_> = d.iter().map(|d| (d.id.as_str(), d.kind, d.installed.as_deref())).collect();
        assert_eq!(got, [("b", DriftKind::Different, Some("9")), ("c", DriftKind::Unknown, None), ("d", DriftKind::Missing, None)]);
        assert!(
            l.drift(&[
                ("a".into(), Some("1".into())),
                ("b".into(), Some("2".into())),
                ("c".into(), Some("3".into())),
                ("d".into(), Some("4".into()))
            ])
            .is_empty()
        );
    }

    #[test]
    fn a_lock_from_installed_is_sorted_exact_and_nonempty() {
        let installed =
            vec![("b".into(), Some("2".into())), ("a".into(), Some("1".into())), ("c".into(), None), ("d".into(), Some("latest".into()))];
        let l = Lock::from_installed(&installed).expect("lock");
        assert_eq!(l.packages.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert!(Lock::from_installed(&[("c".into(), None)]).is_err());
        assert_eq!(Lock::parse(&serde_json::to_string(&l).expect("json")).expect("round trip"), l);
    }
}
