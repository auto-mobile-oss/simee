//! Who has acted on a device (#6419): the last things each client of simee did to it, in a file that every
//! simee process of the user reads and writes, so that a caller can be told what others did since its last call.
//!
//! [`Activity`] is the pure record: a numbered list of the last [`KEPT`] deeds. A caller's place in it is one
//! number ([`Activity::next`] as of its last call), and [`Activity::since`] is what others did after that. A
//! caller that names an `owner` may be a new process each time (the CLI), so its place is kept in the record
//! too ([`Activity::told`]); any other caller keeps its own.
//!
//! [`Store`] keeps one file a device: a write holds a file lock, and a read is a read of one small file that
//! is replaced whole, so it needs none. Nothing here is a promise to anybody: a file that can't be read or
//! written is a caller that isn't told.

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// How many deeds a device's record holds. More than these since a caller's last call are `more`.
pub const KEPT: usize = 128;
/// How long a deed is kept: a caller that comes back later is told nothing of it.
pub const KEPT_MS: u64 = 3_600_000;
/// The most `owner`s whose place is kept.
const OWNERS: usize = 64;

/// Who acts: the client's identity on this host, and the `owner` it names, if it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Actor<'a> {
    /// Tells one client from another: a process, or one connection of it.
    pub id: &'a str,
    pub owner: Option<&'a str>,
    /// What to call it when it names no owner (`simee-desktop`, `mcp`).
    pub name: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Deed {
    id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    name: String,
    what: String,
    at: u64,
}

impl Deed {
    fn is_by(&self, a: Actor<'_>) -> bool {
        self.id == a.id || (a.owner.is_some() && self.owner.as_deref() == a.owner)
    }

    fn who(&self) -> &str {
        self.owner.as_deref().unwrap_or(&self.name)
    }
}

/// What one other client did since a caller's last call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Other {
    /// Its `owner`, or what it is called.
    pub who: String,
    pub actions: usize,
    /// The last of them: a method's name.
    pub last: String,
    pub ago_ms: u64,
}

/// What others did since a caller's last call, the latest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct News {
    pub others: Vec<Other>,
    /// Some of it is no longer in the record, so `actions` are the fewest there were.
    pub more: bool,
}

/// One device's record.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    /// The number of the next deed.
    next: u64,
    deeds: VecDeque<Deed>,
    /// Each owner's place, and when it was there.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    owners: BTreeMap<String, (u64, u64)>,
}

impl Activity {
    /// The place of a caller that knows of everything so far.
    pub fn next(&self) -> u64 {
        self.next
    }

    /// `by` did `what` to the device.
    pub fn note(&mut self, by: Actor<'_>, what: &str, now: u64) {
        self.deeds.push_back(Deed {
            id: by.id.to_owned(),
            owner: by.owner.map(str::to_owned),
            name: by.name.to_owned(),
            what: what.to_owned(),
            at: now,
        });
        self.next += 1;
        while self.deeds.len() > KEPT || self.deeds.front().is_some_and(|d| d.at.saturating_add(KEPT_MS) < now) {
            self.deeds.pop_front();
        }
    }

    /// What others than `me` did since `place`. A place past the end is of a record that is gone: all of this
    /// one came after it.
    pub fn since(&self, me: Actor<'_>, place: u64, now: u64) -> News {
        let place = if place > self.next { 0 } else { place };
        let first = self.next - self.deeds.len() as u64;
        let skip = usize::try_from(place.saturating_sub(first)).unwrap_or(usize::MAX);
        let mut others: Vec<Other> = Vec::new();
        for d in self.deeds.iter().skip(skip).rev().filter(|d| !d.is_by(me)) {
            match others.iter_mut().find(|o| o.who == d.who()) {
                Some(o) => o.actions += 1,
                None => others.push(Other { who: d.who().to_owned(), actions: 1, last: d.what.clone(), ago_ms: now.saturating_sub(d.at) }),
            }
        }
        News { more: !others.is_empty() && place < first, others }
    }

    /// When someone else than `me` last acted.
    pub fn last_by_others(&self, me: Actor<'_>) -> Option<u64> {
        self.deeds.iter().rev().find(|d| !d.is_by(me)).map(|d| d.at)
    }

    /// The place `owner` was at, as [`Activity::told`] left it.
    pub fn place_of(&self, owner: &str) -> Option<u64> {
        self.owners.get(owner).map(|(place, _)| *place)
    }

    /// `owner` knows of everything so far.
    pub fn told(&mut self, owner: &str, now: u64) {
        self.owners.insert(owner.to_owned(), (self.next, now));
        while self.owners.len() > OWNERS {
            let oldest = self.owners.iter().min_by_key(|(_, (_, at))| *at).map(|(o, _)| o.clone());
            oldest.map(|o| self.owners.remove(&o));
        }
    }
}

/// The records of every device, in a directory.
pub struct Store {
    dir: PathBuf,
}

const LOCK: &str = "activity.lock";

/// A device's file: its id, with what a file name can't hold on some host written as `%xx`.
fn file_name(device: &str) -> String {
    let mut out = String::new();
    for b in device.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02x}"));
        }
    }
    out + ".json"
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Store {
        Store { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `device`'s record; an empty one where there is none, or none this version can read.
    pub fn read(&self, device: &str) -> Activity {
        fs::read(self.dir.join(file_name(device))).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Runs `f` on `device`'s record with the lock held, and writes it back when it changed.
    pub fn update<T>(&self, device: &str, f: impl FnOnce(&mut Activity) -> T) -> io::Result<T> {
        fs::create_dir_all(&self.dir)?;
        let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(self.dir.join(LOCK))?;
        lock.lock()?;
        let out = self.update_locked(device, f);
        // An explicit unlock: a child spawned meanwhile holds a copy of the open file description.
        let _ = lock.unlock();
        out
    }

    fn update_locked<T>(&self, device: &str, f: impl FnOnce(&mut Activity) -> T) -> io::Result<T> {
        let mut record = self.read(device);
        let before = record.clone();
        let out = f(&mut record);
        if record != before {
            // Under the lock, so one name is enough. Not synced: a record a power cut takes is of no device that runs.
            let (tmp, path) = (self.dir.join("activity.tmp"), self.dir.join(file_name(device)));
            let mut file = File::create(&tmp)?;
            file.write_all(&serde_json::to_vec(&record).map_err(io::Error::other)?)?;
            drop(file);
            fs::rename(&tmp, path)?;
        }
        Ok(out)
    }

    /// Forgets `device`: it was deleted.
    pub fn forget(&self, device: &str) {
        let _ = fs::remove_file(self.dir.join(file_name(device)));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::scratch::Scratch;

    const DESKTOP: Actor<'static> = Actor { id: "1", owner: None, name: "simee-desktop" };
    const AGENT: Actor<'static> = Actor { id: "2", owner: None, name: "mcp" };

    fn named<'a>(id: &'a str, owner: &'a str) -> Actor<'a> {
        Actor { id, owner: Some(owner), name: "cli" }
    }

    fn other(who: &str, actions: usize, last: &str, ago_ms: u64) -> Other {
        Other { who: who.into(), actions, last: last.into(), ago_ms }
    }

    #[test]
    fn a_caller_hears_of_others_since_its_place_and_never_of_itself() {
        let mut a = Activity::default();
        a.note(DESKTOP, "tap", 1_000);
        let place = a.next();
        assert_eq!(a.since(AGENT, place, 1_500), News::default(), "before its place");
        a.note(AGENT, "tap", 2_000);
        assert_eq!(a.since(AGENT, place, 2_500), News::default(), "its own");
        a.note(DESKTOP, "tap", 3_000);
        a.note(named("7", "lane-a"), "launch", 3_500);
        a.note(DESKTOP, "swipe", 4_000);
        let news = a.since(AGENT, place, 5_000);
        assert_eq!(news.others, [other("simee-desktop", 2, "swipe", 1_000), other("lane-a", 1, "launch", 1_500)]);
        assert!(!news.more);
        assert_eq!(a.last_by_others(AGENT), Some(4_000));
        assert_eq!(a.last_by_others(DESKTOP), Some(3_500));
        assert_eq!(Activity::default().last_by_others(DESKTOP), None);
    }

    #[test]
    fn an_owner_is_one_caller_in_any_process() {
        let mut a = Activity::default();
        a.told("lane-a", 0);
        a.note(named("7", "lane-a"), "tap", 1_000);
        a.note(named("8", "lane-b"), "tap", 2_000);
        let place = a.place_of("lane-a").unwrap();
        assert_eq!(a.since(named("9", "lane-a"), place, 2_000).others, [other("lane-b", 1, "tap", 0)]);
        // Nor is it news to the process itself, whatever name it gives next.
        assert_eq!(a.since(Actor { id: "8", owner: None, name: "cli" }, 0, 2_000).others, [other("lane-a", 1, "tap", 1_000)]);
        a.told("lane-a", 3_000);
        assert_eq!(a.since(named("9", "lane-a"), a.place_of("lane-a").unwrap(), 3_000), News::default());
        assert_eq!(a.place_of("lane-c"), None);
    }

    #[test]
    fn the_record_is_bounded_and_says_when_it_doesnt_reach_back() {
        let mut a = Activity::default();
        for t in 0..KEPT as u64 + 10 {
            a.note(DESKTOP, "tap", t);
        }
        let news = a.since(AGENT, 5, 1_000);
        assert_eq!((news.others[0].actions, news.more), (KEPT, true));
        assert!(!a.since(AGENT, 10, 1_000).more, "the first one kept");
        a.note(DESKTOP, "tap", KEPT_MS * 2);
        assert_eq!(a.since(AGENT, 0, KEPT_MS * 2).others[0].actions, 1, "an hour is as long as one is kept");
        // A record that was removed began again.
        let mut new = Activity::default();
        new.note(DESKTOP, "tap", 0);
        assert_eq!(new.since(AGENT, a.next(), 0).others, [other("simee-desktop", 1, "tap", 0)]);
        for n in 0..OWNERS as u64 + 5 {
            new.told(&format!("o{n}"), n);
        }
        assert_eq!((new.owners.len(), new.place_of("o4"), new.place_of("o5")), (OWNERS, None, Some(1)));
    }

    #[test]
    fn processes_share_a_devices_record() {
        let dir = Scratch::new("device-activity");
        let (one, two) = (Store::new(dir.path().join("activity")), Store::new(dir.path().join("activity")));
        assert_eq!(one.read("X"), Activity::default());
        std::thread::scope(|s| {
            for (store, by) in [(&one, DESKTOP), (&two, AGENT)] {
                s.spawn(move || (0..20).for_each(|t| store.update("10.0.0.2:5555", |a| a.note(by, "tap", t)).unwrap()));
            }
        });
        let a = one.read("10.0.0.2:5555");
        assert_eq!((a.next(), a.since(AGENT, 0, 20).others[0].actions), (40, 20), "no write is lost");
        assert_eq!(one.read("10.0.0.2_5555"), Activity::default(), "another device");
        fs::write(one.dir().join(file_name("bad")), "{").unwrap();
        assert_eq!(one.read("bad"), Activity::default());
        two.forget("10.0.0.2:5555");
        assert_eq!(one.read("10.0.0.2:5555"), Activity::default());
    }
}
