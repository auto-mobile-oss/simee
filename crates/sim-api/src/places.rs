//! The place book, `<state dir>/broker/places` (#5918, #5922): the devices on their way, which
//! `farm_status` and admission don't count because they don't run yet. A `session_open` that makes or
//! boots a device, and a `boot` or `boot_many` while a ceiling or a cap is set, takes a place before it
//! reads what runs, and leaves room for those taken earlier. The kernel drops a dead process's place.
//!
//! A device counts once however many places name it, and never against its own boot: a session holds a
//! place for the device it then boots with `boot`, which takes its own.

use std::io;
use std::path::Path;

use serde_json::Value;
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;
use sim_host::farm::{Entry, Farm, Queued, Running, Ticket};

/// The place book of the state directory `state`.
pub(crate) fn book(state: &Path) -> Farm {
    Farm::at(state.join("broker").join("places"))
}

/// The method an open's place names.
pub(crate) const SESSION_OPEN: &str = "session_open";

/// The devices, by id or by the name one still being made will have, that sessions are making or
/// booting (#5960). A boot outside a session holds no device.
pub(crate) fn of_sessions(book: &Farm) -> io::Result<Vec<String>> {
    // Until it is admitted, a place may still be given back unused.
    let queue = book.queue()?.into_iter().filter(|q| q.method == SESSION_OPEN && q.booting_s.is_some());
    Ok(queue.flat_map(|q| q.devices).collect())
}

/// A device on its way: its id once it is known, and what it counts against the limits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Coming {
    pub device: Option<String>,
    pub kind: Running,
}

/// A caller's place, until it drops: its devices run then, or their boots failed.
#[derive(Debug)]
pub(crate) struct Place {
    ticket: Ticket,
    kinds: Vec<Running>,
}

impl Place {
    /// Takes a place for `devices`, each of the kind in `kinds` beside it; none are named for one still
    /// to be made.
    pub fn take(book: &Farm, method: &str, kinds: Vec<Running>, devices: Vec<String>) -> io::Result<Place> {
        let entry = Entry { pid: std::process::id(), method: method.to_owned(), subject: subject(&kinds), devices };
        Ok(Place { ticket: book.join(entry)?, kinds })
    }

    /// The devices on their way that count before this place's.
    pub fn before(&self) -> io::Result<Vec<Coming>> {
        Ok(coming(&self.ticket.ahead()?, &self.ticket.entry().devices))
    }

    /// Says that its devices are to boot: from now on it counts as theirs for whoever boots them.
    pub fn admitted(&mut self) {
        let _ = self.ticket.booting();
    }

    /// Says which device it is for, by its id or the name it will have: it counts as running once the
    /// host lists it.
    pub fn is_for(&mut self, device: &str) {
        // One that can't be rewritten is counted beside its device: too many, never too few.
        let _ = self.ticket.hold_for(&subject(&self.kinds), vec![device.to_owned()]);
    }

    /// Gives back the places of the devices `over` names. `None` when it was for no other.
    pub fn without(mut self, over: impl Fn(&str) -> bool) -> Option<Place> {
        let devices = &self.ticket.entry().devices;
        let left: Vec<(Running, String)> =
            self.kinds.iter().copied().zip(devices.iter().cloned()).filter(|(_, device)| !over(device)).collect();
        if left.is_empty() {
            return None;
        }
        if left.len() < devices.len() {
            let devices;
            (self.kinds, devices) = left.into_iter().unzip();
            // As in `is_for`: too many, never too few.
            let _ = self.ticket.hold_for(&subject(&self.kinds), devices);
        }
        Some(self)
    }
}

/// Every device on its way but `mine`, for a look that takes no place.
pub(crate) fn taken(book: &Farm, mine: &[String]) -> io::Result<Vec<Coming>> {
    Ok(coming(&book.queue()?, mine))
}

/// What a place says of its devices: "android phone 4 + ios watch", in their order.
fn subject(kinds: &[Running]) -> String {
    let one = |k: &Running| {
        let form_factor = k.form_factor.map(|f| format!(" {}", f.as_str())).unwrap_or_default();
        let vcpus = k.vcpus.map(|n| format!(" {n}")).unwrap_or_default();
        format!("{}{form_factor}{vcpus}", k.platform.as_str())
    };
    kinds.iter().map(one).collect::<Vec<_>>().join(" + ")
}

fn kinds(subject: &str) -> Vec<Running> {
    let one = |text: &str| {
        let words = || text.split_whitespace();
        Some(Running {
            platform: words().find_map(Platform::parse)?,
            form_factor: words().find_map(FormFactor::parse),
            vcpus: words().find_map(|w| w.parse().ok()),
        })
    };
    subject.split(" + ").filter_map(one).collect()
}

/// The devices of the places `taken` that count before a boot of `mine`. An earlier place that was
/// admitted for `mine` is its own (the session's that boots it): only what was taken before that one
/// counts, since the callers after it left room for it.
fn coming(taken: &[Queued], mine: &[String]) -> Vec<Coming> {
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    let since = |d: &String| {
        let its = |q: &&Queued| q.booting_s.is_some() && q.devices.iter().any(|x| same(x, d));
        taken.iter().filter(its).map(|q| q.seq).min().unwrap_or(u64::MAX)
    };
    let turn = mine.iter().map(since).max().unwrap_or(u64::MAX);
    let mut out: Vec<Coming> = Vec::new();
    for q in taken.iter().filter(|q| q.seq < turn) {
        let kinds = kinds(&q.subject);
        if q.devices.is_empty() {
            out.extend(kinds.into_iter().map(|kind| Coming { device: None, kind }));
            continue;
        }
        let Some(last) = kinds.last().copied() else { continue };
        for (i, d) in q.devices.iter().enumerate() {
            let named = |c: &Coming| c.device.as_deref().is_some_and(|c| same(c, d));
            if !mine.iter().any(|m| same(m, d)) && !out.iter().any(named) {
                out.push(Coming { device: Some(d.clone()), kind: kinds.get(i).copied().unwrap_or(last) });
            }
        }
    }
    out
}

/// Whether one of `rows` (the devices running) is the device: by its id, or by the name a place has for
/// one that isn't made yet.
pub(crate) fn runs(rows: &[Value], c: &Coming) -> bool {
    c.device.as_deref().is_some_and(|d| {
        rows.iter().any(|r| r["id"].as_str().is_some_and(|id| id.eq_ignore_ascii_case(d)) || r["name"].as_str() == Some(d))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONE: Running = Running { platform: Platform::Android, form_factor: Some(FormFactor::Phone), vcpus: None };
    const WATCH: Running = Running { platform: Platform::Ios, form_factor: Some(FormFactor::Watch), vcpus: None };

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn names(coming: &[Coming]) -> Vec<&str> {
        coming.iter().map(|c| c.device.as_deref().unwrap_or("?")).collect()
    }

    #[test]
    fn a_place_says_what_each_of_its_devices_counts() {
        let all = [Running { vcpus: Some(6), ..PHONE }, WATCH, Running { form_factor: None, ..PHONE }];
        assert_eq!(subject(&all), "android phone 6 + ios watch + android");
        assert_eq!(kinds(&subject(&all)), all);
        assert_eq!(kinds("something else"), []);
    }

    #[test]
    fn a_device_counts_once_and_never_against_its_own_boot() {
        let dir = sim_core::scratch::Scratch::short("sim-api-places");
        let book = book(&dir);
        let take = |kinds: &[Running], devices: &[&str]| Place::take(&book, "boot", kinds.to_vec(), ids(devices)).expect("a place");
        let mut session = take(&[PHONE], &[]);
        let mut other = take(&[PHONE, WATCH], &["b", "w"]);
        other.admitted();
        assert_eq!(names(&other.before().expect("reads")), ["?"], "one still to be made counts");
        session.is_for("a");
        // The session boots `a`: `other` came after the session's place, so it left room for it.
        let boot = take(&[PHONE], &["A"]);
        assert_eq!(names(&boot.before().expect("reads")), ["b", "w"], "a place that may still be refused lends nothing");
        session.admitted();
        assert_eq!(boot.before().expect("reads"), []);
        let last = take(&[PHONE], &["c"]);
        let before = last.before().expect("reads");
        assert_eq!((names(&before), before[2].kind), (vec!["a", "b", "w"], WATCH), "`a` has two places and counts once");
        assert_eq!(names(&taken(&book, &ids(&["b"])).expect("reads")), ["a"], "only what came before `b`'s place");
        // Its devices give their places back one by one.
        let other = other.without(|d| d == "b").expect("the watch is left");
        assert_eq!(names(&last.before().expect("reads")), ["a", "w"]);
        assert!(other.without(|_| true).is_none());
        assert_eq!(of_sessions(&book).expect("reads"), Vec::<String>::new(), "boots hold no device");
        let mut open = Place::take(&book, SESSION_OPEN, vec![PHONE], ids(&["d"])).expect("a place");
        assert_eq!(of_sessions(&book).expect("reads"), Vec::<String>::new(), "not admitted yet");
        open.admitted();
        assert_eq!(of_sessions(&book).expect("reads"), ["d"]);
        drop((session, boot, last, open));
        assert_eq!(taken(&book, &[]).expect("reads"), []);
    }

    #[test]
    fn a_running_device_is_found_by_its_id_or_its_name() {
        let rows = [serde_json::json!({"id": "UDID-1", "name": "clone-1"})];
        let of = |d: Option<&str>| Coming { device: d.map(str::to_owned), kind: WATCH };
        assert!(runs(&rows, &of(Some("udid-1"))) && runs(&rows, &of(Some("clone-1"))));
        assert!(!runs(&rows, &of(Some("other"))) && !runs(&rows, &of(None)));
    }
}
