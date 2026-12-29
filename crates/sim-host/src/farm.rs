//! The farm's shared state (#207): the queue of boots waiting for admission and the device
//! ceiling, kept in one directory under the user's state dir that every simee process of that
//! user reads (another user on the host has a queue and ceiling of their own).
//!
//! A boot that waits for admission (`boot` and `boot_many` with `admission: "wait"`) takes a
//! [`Ticket`]: a file in the directory, named by a sequence number that orders the queue first
//! come, first served, saying who is queued, and beside it a `.lock` file held under an exclusive
//! OS file lock (flock on unix, `LockFileEx` on Windows) for as long as the boot waits and runs.
//! The text and the lock are separate files because a Windows lock is mandatory: nobody else could
//! read a locked file. The kernel drops the lock when its holder exits, however it exits, so a
//! ticket whose lock anyone can take belongs to nobody: every read of the queue deletes those, and
//! a crashed caller never blocks the ones behind it. Only the head of the queue may start; the
//! ones behind it wait ([`hold_for_queue`]).
//!
//! The ceiling is a number in a file beside the queue: at most that many devices run on the host
//! ([`apply_ceiling`]). With no file there is no ceiling, and admission is what it was.
//!
//! A platform's boots cap ([`Caps::boots`]) limits the boots in progress, not the devices running.
//! While one is set, every boot of that platform, queued or not, holds a file of its own beside the
//! tickets with how many devices it boots at once ([`Farm::start`]): the same text and lock, never
//! part of the queue. Those files are what the cap counts.
//!
//! Every read and write of the directory happens under `queue.lock`, held exclusively for the few
//! file operations it takes: a ticket is created and locked before anyone else can see it, and
//! its contents never change while another process reads them.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use sim_core::form_factor::FormFactor;
use sim_core::platform::Platform;

use crate::admission::{Admission, Item, subject};
use crate::verdict::Verdict;

/// The largest ceiling `farm_ceiling` takes.
pub const MAX_CEILING: usize = 1000;
/// The vCPUs counted for an Android device whose own count isn't known: what `create` gives an AVD.
pub const DEFAULT_ANDROID_VCPUS: u32 = 4;

const LOCK: &str = "queue.lock";
const CEILING: &str = "ceiling";
/// The per-platform and per-form-factor caps, one `scope=limit` line each (#4244).
const CAPS: &str = "caps";
const PREFIX: &str = "ticket-";
/// The suffix of a ticket's lock file.
const LOCK_SUFFIX: &str = ".lock";

/// The farm's directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Farm {
    dir: PathBuf,
}

/// Who is queued: what a ticket says about its boot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub pid: u32,
    /// `boot` or `boot_many`.
    pub method: String,
    /// "2 more Android phone devices".
    pub subject: String,
    /// The devices it boots (UDIDs or AVD names).
    pub devices: Vec<String>,
}

/// One queued boot, in order.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Queued {
    /// 1 is the head: the one boot that may start.
    pub position: usize,
    #[serde(skip)]
    pub seq: u64,
    pub pid: u32,
    pub method: String,
    pub subject: String,
    pub devices: Vec<String>,
    /// `waiting` for its turn or the host, or `booting`.
    pub state: &'static str,
    /// It waits for one of `devices`, which others hold, or for nothing: it holds back no boot.
    #[serde(skip)]
    pub for_devices: bool,
    /// When its last look at the host's room began ([`Ticket::looked`]).
    #[serde(skip)]
    pub looked_ms: Option<u64>,
    /// Seconds since it joined the queue.
    pub waited_s: f64,
    /// Seconds since it started booting, while it boots.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub booting_s: Option<f64>,
}

/// A place in the queue, held until it drops: its file is deleted and its lock released.
#[derive(Debug)]
pub struct Ticket {
    farm: Farm,
    seq: u64,
    /// The ticket's text: who is queued. Never locked, so any process can read it.
    path: PathBuf,
    lock_path: PathBuf,
    /// The open lock file, whose lock says the ticket is alive.
    lock: File,
    entry: Entry,
    enqueued_ms: u64,
    booting_ms: Option<u64>,
    /// The boots in progress this is for ([`Farm::start`]); `None` for a place in the queue.
    boots: Option<(Platform, usize)>,
    for_devices: bool,
    looked_ms: Option<u64>,
    /// Since when this caller sees room for its boot; 0 while there is none.
    room_ms: AtomicU64,
    /// Already removed (a failed `join`): `Drop` must not take `queue.lock`, which is held.
    cleaned: bool,
}

/// `queue.lock`, held exclusively until it drops.
pub(crate) struct Locked(File);

impl Drop for Locked {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Milliseconds since the Unix epoch: the one clock every process on the host shares.
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl Farm {
    /// The farm kept in `dir` (created when first written).
    pub fn at(dir: impl Into<PathBuf>) -> Farm {
        Farm { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn lock(&self) -> io::Result<Locked> {
        fs::create_dir_all(&self.dir)?;
        let f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(self.dir.join(LOCK))?;
        f.lock()?;
        Ok(Locked(f))
    }

    /// The ceiling: at most this many devices run on the host. `None` when none is set.
    pub fn ceiling(&self) -> io::Result<Option<usize>> {
        if !self.dir.join(CEILING).exists() {
            return Ok(None);
        }
        let _held = self.lock()?;
        read_ceiling(&self.dir.join(CEILING))
    }

    /// Sets the ceiling (`None` clears it), for every process on the host.
    pub fn set_ceiling(&self, ceiling: Option<usize>) -> io::Result<()> {
        let _held = self.lock()?;
        let path = self.dir.join(CEILING);
        match ceiling {
            None => match fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
            Some(n) => {
                let tmp = self.dir.join(format!("{CEILING}.{}", std::process::id()));
                fs::write(&tmp, format!("{n}\n"))?;
                fs::rename(&tmp, &path)
            }
        }
    }

    /// The caps beside the host ceiling: per platform and per form factor. Empty when none is set.
    pub fn caps(&self) -> io::Result<Caps> {
        if !self.dir.join(CAPS).exists() {
            return Ok(Caps::default());
        }
        let _held = self.lock()?;
        match fs::read_to_string(self.dir.join(CAPS)) {
            Ok(s) => Ok(Caps::parse(&s)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Caps::default()),
            Err(e) => Err(e),
        }
    }

    /// Replaces the caps (an empty set removes the file), for every process on the host.
    pub fn set_caps(&self, caps: &Caps) -> io::Result<()> {
        let _held = self.lock()?;
        let path = self.dir.join(CAPS);
        if caps.is_empty() {
            return match fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let tmp = self.dir.join(format!("{CAPS}.{}", std::process::id()));
        fs::write(&tmp, caps.render())?;
        fs::rename(&tmp, &path)
    }

    /// Joins the queue at its end.
    pub fn join(&self, entry: Entry) -> io::Result<Ticket> {
        let _held = self.lock()?;
        let (_, last) = self.scan_all()?;
        self.add(entry, None, last)
    }

    /// Counts boots of `platform` as in progress until the ticket drops: `want` of them at once, or
    /// as many as `cap` leaves room for ([`Ticket::boots`]). `None` when there is no room, unless
    /// `over`, which takes one place past the cap. Counted and taken under one lock, so no two
    /// callers take the same place.
    pub fn start(&self, entry: Entry, platform: Platform, want: usize, cap: usize, over: bool) -> io::Result<Option<Ticket>> {
        self.start_beside(entry, platform, want, cap, over, &[])
    }

    /// [`Farm::start`] that leaves room for the `pending` boots too.
    pub fn start_beside(
        &self,
        entry: Entry,
        platform: Platform,
        want: usize,
        cap: usize,
        over: bool,
        pending: &[Pending],
    ) -> io::Result<Option<Ticket>> {
        let _held = self.lock()?;
        let (live, last) = self.scan_all()?;
        let room = cap.saturating_sub(Booting::of(&live, pending).get(platform)).max(usize::from(over));
        match want.min(room) {
            0 => Ok(None),
            n => self.add(entry, Some((platform, n)), last).map(Some),
        }
    }

    /// The boots in progress, of the platforms that had a cap on them when they started.
    pub fn booting(&self) -> io::Result<Booting> {
        self.booting_beside(&[])
    }

    /// [`Farm::booting`] with the `pending` boots, each counted once.
    pub fn booting_beside(&self, pending: &[Pending]) -> io::Result<Booting> {
        if !self.dir.exists() {
            return Ok(Booting::of(&[], pending));
        }
        let _held = self.lock()?;
        Ok(Booting::of(&self.scan_all()?.0, pending))
    }

    /// The devices of the boots [`Farm::booting`] counts.
    pub fn booting_devices(&self) -> io::Result<Vec<String>> {
        if !self.dir.exists() {
            return Ok(Vec::new());
        }
        let _held = self.lock()?;
        Ok(self.scan_all()?.0.into_iter().filter(|(_, t)| t.boots.is_some()).flat_map(|(_, t)| t.entry.devices).collect())
    }

    /// A ticket numbered after `last`. Called under `queue.lock`.
    fn add(&self, entry: Entry, boots: Option<(Platform, usize)>, last: u64) -> io::Result<Ticket> {
        // After every ticket there is: the queue stays in order. Numbers restart at 1 once the
        // queue empties, which is fine, since only the tickets present are ever compared.
        let seq = last + 1;
        let path = self.dir.join(format!("{PREFIX}{seq:012}"));
        let lock_path = self.dir.join(format!("{PREFIX}{seq:012}{LOCK_SUFFIX}"));
        let lock = OpenOptions::new().read(true).write(true).create_new(true).open(&lock_path)?;
        // Nobody else can see the ticket before this: every reader holds `queue.lock` too, and the
        // lock is taken before the text exists.
        lock.lock()?;
        let mut t = Ticket {
            farm: self.clone(),
            seq,
            path,
            lock_path,
            lock,
            entry,
            enqueued_ms: now_ms(),
            booting_ms: None,
            boots,
            for_devices: false,
            looked_ms: None,
            room_ms: AtomicU64::new(0),
            cleaned: false,
        };
        if let Err(e) = t.write() {
            // `queue.lock` is held here, and `Drop` takes it again: clean up directly instead.
            t.cleaned = true;
            let _ = fs::remove_file(&t.path);
            let _ = fs::remove_file(&t.lock_path);
            let _ = t.lock.unlock();
            return Err(e);
        }
        Ok(t)
    }

    /// The boots queued now, in order.
    pub fn queue(&self) -> io::Result<Vec<Queued>> {
        if !self.dir.exists() {
            return Ok(Vec::new());
        }
        let _held = self.lock()?;
        let now = now_ms();
        Ok(self.scan()?.into_iter().enumerate().map(|(i, (seq, t))| t.queued(i + 1, seq, now)).collect())
    }

    /// The live places in the queue in order, deleting those nobody holds. Called under `queue.lock`.
    fn scan(&self) -> io::Result<Vec<(u64, TicketText)>> {
        let mut live = self.scan_all()?.0;
        live.retain(|(_, t)| t.boots.is_none());
        Ok(live)
    }

    /// Every live ticket, boots in progress included, and the highest ticket number seen (0 for none), lock files included.
    fn scan_all(&self) -> io::Result<(Vec<(u64, TicketText)>, u64)> {
        let mut texts: Vec<u64> = Vec::new();
        let mut locks: Vec<u64> = Vec::new();
        for e in fs::read_dir(&self.dir)? {
            let e = e?;
            // Only files are tickets: a directory with a ticket's name is not one.
            if e.file_type()?.is_dir() {
                continue;
            }
            let name = e.file_name();
            let Some(rest) = name.to_str().and_then(|n| n.strip_prefix(PREFIX)) else { continue };
            match rest.strip_suffix(LOCK_SUFFIX) {
                Some(n) => locks.extend(n.parse::<u64>().ok()),
                None => texts.extend(rest.parse::<u64>().ok()),
            }
        }
        texts.sort_unstable();
        let last = texts.iter().chain(&locks).copied().max().unwrap_or(0);
        let mut live = Vec::new();
        for &seq in &texts {
            let text_path = self.dir.join(format!("{PREFIX}{seq:012}"));
            let lock_path = self.dir.join(format!("{PREFIX}{seq:012}{LOCK_SUFFIX}"));
            #[cfg(feature = "tear")]
            if let Some(alive) = tear::by_age(&text_path) {
                if alive {
                    live.extend(fs::read_to_string(&text_path).ok().map(|t| (seq, TicketText::parse(&t))));
                } else {
                    let _ = fs::remove_file(&text_path);
                    let _ = fs::remove_file(&lock_path);
                }
                continue;
            }
            let f = match OpenOptions::new().read(true).open(&lock_path) {
                Ok(f) => f,
                // Text with no lock file: nobody can hold it.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    let _ = fs::remove_file(&text_path);
                    continue;
                }
                // A lock file being deleted (Windows keeps the name until the last handle closes).
                Err(_) => continue,
            };
            match f.try_lock() {
                // Its holder exited without deleting it: the kernel released the lock.
                Ok(()) => {
                    let _ = fs::remove_file(&text_path);
                    let _ = fs::remove_file(&lock_path);
                    let _ = f.unlock();
                }
                Err(fs::TryLockError::WouldBlock) => match fs::read_to_string(&text_path) {
                    Ok(text) => live.push((seq, TicketText::parse(&text))),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                },
                Err(fs::TryLockError::Error(e)) => return Err(e),
            }
        }
        // A lock file with no text: a holder that died between the two, or one being dropped.
        for &seq in locks.iter().filter(|s| texts.binary_search(s).is_err()) {
            let lock_path = self.dir.join(format!("{PREFIX}{seq:012}{LOCK_SUFFIX}"));
            let Ok(f) = OpenOptions::new().read(true).open(&lock_path) else { continue };
            if f.try_lock().is_ok() {
                let _ = fs::remove_file(&lock_path);
                let _ = f.unlock();
            }
        }
        Ok((live, last))
    }
}

fn read_ceiling(path: &Path) -> io::Result<Option<usize>> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(s.trim().parse::<usize>().ok().filter(|n| *n > 0)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

impl Ticket {
    /// The live boots queued before this one, in order: empty when it is the head.
    pub fn ahead(&self) -> io::Result<Vec<Queued>> {
        let _held = self.farm.lock()?;
        let now = now_ms();
        Ok(self
            .farm
            .scan()?
            .into_iter()
            .enumerate()
            .take_while(|(_, (seq, _))| *seq < self.seq)
            .map(|(i, (seq, t))| t.queued(i + 1, seq, now))
            .collect())
    }

    /// Says the boot has started: `farm_status` shows it booting.
    pub fn booting(&mut self) -> io::Result<()> {
        if self.booting_ms.is_some() {
            return Ok(());
        }
        let _held = self.farm.lock()?;
        self.booting_ms = Some(now_ms());
        self.write()
    }

    /// Says the boot waits again: a `boot_many` between two chunks under a boots cap, which gives
    /// it the next free place before the boots queued behind it.
    pub fn waiting(&mut self) -> io::Result<()> {
        let _held = self.farm.lock()?;
        self.booting_ms = None;
        self.write()
    }

    /// Says that this waits for one of `devices`, which others hold: the boots queued behind it
    /// needn't wait for it.
    pub fn wait_for_devices(&mut self, devices: Vec<String>) -> io::Result<()> {
        self.wait_for(devices, true)
    }

    /// Says that this waits for the host's room, to boot one of `devices`: as a new ticket does.
    pub fn wait_for_host(&mut self, devices: Vec<String>) -> io::Result<()> {
        self.wait_for(devices, false)
    }

    /// Says that beside its devices this waits for the host's room, and when its last look for it began;
    /// `None`: it would take none. The boots behind let it look before they take room (#5922).
    pub fn looked(&mut self, at_ms: Option<u64>) -> io::Result<()> {
        if self.looked_ms == at_ms {
            return Ok(());
        }
        let _held = self.farm.lock()?;
        self.looked_ms = at_ms;
        self.write()
    }

    /// Holds `a`, this ticket's boot judged by the host, while one `ahead` that would take the room too
    /// hasn't looked since this one first saw it: for one look of theirs, [`LOOK_FIRST_MS`] at most. One
    /// that can't use the room so holds back no boot for longer.
    pub fn let_look(&self, a: &mut Admission, ahead: &[Queued], now_ms: u64) {
        if a.predicted.devices == 0 {
            return;
        }
        if a.predicted.admissible == 0 {
            self.room_ms.store(0, Ordering::Relaxed);
            return;
        }
        let since = match self.room_ms.load(Ordering::Relaxed) {
            // None yet, or the clock was set back.
            seen if seen == 0 || seen > now_ms => now_ms,
            seen => seen,
        };
        self.room_ms.store(since, Ordering::Relaxed);
        let to_look = |q: &&Queued| q.for_devices && q.looked_ms.is_some_and(|at| at < since);
        if now_ms - since < LOOK_FIRST_MS
            && let Some(q) = ahead.iter().find(to_look)
        {
            hold(a, format!("queue: pid {}'s {} ahead of this one looks first whether it takes the room", q.pid, q.method), 0);
        }
    }

    /// Changes what the ticket says it is for.
    pub fn is_for(&mut self, subject: &str) -> io::Result<()> {
        if self.entry.subject == subject {
            return Ok(());
        }
        let _held = self.farm.lock()?;
        self.entry.subject = subject.to_owned();
        self.write()
    }

    /// Changes what the ticket says it is for and the devices it names, together.
    pub fn hold_for(&mut self, subject: &str, devices: Vec<String>) -> io::Result<()> {
        let _held = self.farm.lock()?;
        self.entry.subject = subject.to_owned();
        self.entry.devices = devices;
        self.write()
    }

    fn wait_for(&mut self, devices: Vec<String>, for_devices: bool) -> io::Result<()> {
        if self.entry.devices == devices && self.for_devices == for_devices && self.booting_ms.is_none() {
            return Ok(());
        }
        let _held = self.farm.lock()?;
        self.entry.devices = devices;
        self.for_devices = for_devices;
        self.booting_ms = None;
        self.write()
    }

    /// How many devices it may boot at once ([`Farm::start`]); 0 for a place in the queue.
    pub fn boots(&self) -> usize {
        self.boots.map_or(0, |(_, n)| n)
    }

    /// The queue's directory.
    pub fn farm_dir(&self) -> &Path {
        self.farm.dir()
    }

    pub fn entry(&self) -> &Entry {
        &self.entry
    }

    /// Writes the ticket's contents. Called under `queue.lock`.
    fn write(&mut self) -> io::Result<()> {
        let mut text = format!(
            "pid={}\nmethod={}\nsubject={}\nenqueued_ms={}\n",
            self.entry.pid,
            one_line(&self.entry.method),
            one_line(&self.entry.subject),
            self.enqueued_ms
        );
        if let Some(b) = self.booting_ms {
            text.push_str(&format!("booting_ms={b}\n"));
        }
        if let Some((platform, n)) = self.boots {
            text.push_str(&format!("{}_boots={n}\n", platform.as_str()));
        }
        if self.for_devices {
            text.push_str("for_devices=1\n");
        }
        if let Some(at) = self.looked_ms {
            text.push_str(&format!("looked_ms={at}\n"));
        }
        for d in &self.entry.devices {
            text.push_str(&format!("device={}\n", one_line(d)));
        }
        // Under `queue.lock`, so no reader sees it half written.
        fs::write(&self.path, text)
    }
}

#[cfg(feature = "tear")]
impl Ticket {
    /// The holder's process dies: the kernel drops its lock and nothing else changes, so the
    /// ticket's text (with `keep_text`) and lock file stay on disk. A seam for the Tear model.
    pub fn crash(mut self, keep_text: bool) {
        self.cleaned = true;
        if !keep_text {
            let _ = fs::remove_file(&self.path);
        }
        let _ = self.lock.unlock();
    }
}

/// What the Tear models turn on: the planted bugs, a sweep by a ticket's age and a ceiling nobody applies.
#[cfg(feature = "tear")]
pub mod tear {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Sweep a ticket by its file's age, not by its lock (the planted bug).
    pub static SWEEP_BY_AGE: AtomicBool = AtomicBool::new(false);
    /// Admit past the ceiling (the planted bug of the `farm-ceiling` model).
    pub static IGNORE_CEILING: AtomicBool = AtomicBool::new(false);
    /// How old a ticket's text may grow before the planted sweep takes it for dead.
    pub const STALE_MS: u128 = 20;

    /// `Some(alive)` under the planted bug: a ticket is alive while its text is young.
    pub(super) fn by_age(text: &Path) -> Option<bool> {
        if !SWEEP_BY_AGE.load(Ordering::Relaxed) {
            return None;
        }
        let age = std::fs::metadata(text).and_then(|m| m.modified()).ok()?.elapsed().ok()?;
        Some(age.as_millis() < STALE_MS)
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        let held = self.farm.lock();
        // The text first: a reader never finds text whose lock file is gone while it is held.
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_file(&self.lock_path);
        drop(held);
        // Unlock before the descriptor closes: a child forked meanwhile holds a copy of it until it
        // execs, and closing alone releases the lock only once every copy is closed (#749).
        let _ = self.lock.unlock();
    }
}

fn one_line(s: &str) -> String {
    s.replace(['\n', '\r'], " ")
}

/// A ticket's contents, as read back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct TicketText {
    entry: Entry,
    enqueued_ms: u64,
    booting_ms: Option<u64>,
    boots: Option<(Platform, usize)>,
    for_devices: bool,
    looked_ms: Option<u64>,
}

impl TicketText {
    fn parse(text: &str) -> TicketText {
        let mut t = TicketText::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "pid" => t.entry.pid = v.parse().unwrap_or(0),
                "method" => t.entry.method = v.to_owned(),
                "subject" => t.entry.subject = v.to_owned(),
                "enqueued_ms" => t.enqueued_ms = v.parse().unwrap_or(0),
                "booting_ms" => t.booting_ms = v.parse().ok(),
                ANDROID_BOOTS => t.boots = v.parse().ok().map(|n| (Platform::Android, n)),
                IOS_BOOTS => t.boots = v.parse().ok().map(|n| (Platform::Ios, n)),
                "for_devices" => t.for_devices = v == "1",
                "looked_ms" => t.looked_ms = v.parse().ok(),
                "device" => t.entry.devices.push(v.to_owned()),
                _ => {}
            }
        }
        t
    }

    fn queued(self, position: usize, seq: u64, now_ms: u64) -> Queued {
        let secs = |since: u64| (now_ms.saturating_sub(since) as f64 / 100.0).round() / 10.0;
        Queued {
            position,
            seq,
            pid: self.entry.pid,
            method: self.entry.method,
            subject: self.entry.subject,
            devices: self.entry.devices,
            state: if self.booting_ms.is_some() { "booting" } else { "waiting" },
            for_devices: self.for_devices,
            looked_ms: self.looked_ms,
            waited_s: secs(self.enqueued_ms),
            booting_s: self.booting_ms.map(secs),
        }
    }
}

/// Limits on devices running on the host beside the host ceiling (#4244): at most `android`
/// Android devices, `ios` iOS ones, and `by_form_factor` of each form factor, across platforms.
/// `android_vcpus` counts vCPUs, not devices: those the running AVDs asked for, together (AutoMobile's
/// `AUTOMOBILE_ANDROID_BOOT_BUDGET_VCPUS`). `android_boots` and `ios_boots` count boots in progress,
/// not devices running (its `AUTOMOBILE_IOS_SIM_BOOT_CONCURRENCY`; [`apply_boot_caps`]). Every one is optional; each judges independently of the others.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Caps {
    pub android: Option<usize>,
    pub ios: Option<usize>,
    pub android_vcpus: Option<usize>,
    pub android_boots: Option<usize>,
    pub ios_boots: Option<usize>,
    pub by_form_factor: BTreeMap<FormFactor, usize>,
}

/// One running device, as a cap counts it. A form factor or vCPU count that isn't known is `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Running {
    pub platform: Platform,
    pub form_factor: Option<FormFactor>,
    pub vcpus: Option<u32>,
}

impl From<&Item> for Running {
    fn from(i: &Item) -> Running {
        Running { platform: i.platform, form_factor: i.form_factor, vcpus: i.vcpus }
    }
}

/// A boot on its way that may not have started: its platform, and its device once that is known. One
/// whose device a boot in progress names is that boot.
pub type Pending = (Platform, Option<String>);

/// Devices booting now, per platform ([`Farm::booting`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Booting {
    pub android: usize,
    pub ios: usize,
}

impl Booting {
    fn of(live: &[(u64, TicketText)], pending: &[Pending]) -> Booting {
        let mut b = Booting::default();
        let started = |id: &str| live.iter().any(|(_, t)| t.boots.is_some() && t.entry.devices.iter().any(|d| d.eq_ignore_ascii_case(id)));
        let pending = pending.iter().filter(|(_, id)| !id.as_deref().is_some_and(started)).map(|(platform, _)| (*platform, 1));
        for (platform, n) in live.iter().filter_map(|(_, t)| t.boots).chain(pending) {
            match platform {
                Platform::Android => b.android += n,
                Platform::Ios => b.ios += n,
            }
        }
        b
    }

    pub fn get(&self, platform: Platform) -> usize {
        match platform {
            Platform::Android => self.android,
            Platform::Ios => self.ios,
        }
    }
}

const VCPUS: &str = "android_vcpus";
const ANDROID_BOOTS: &str = "android_boots";
const IOS_BOOTS: &str = "ios_boots";

/// One cap's use: what it limits, how much counts against it (devices, vCPUs or boots in progress) and the limit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CapUse {
    /// `android`, `ios`, `android_vcpus`, `android_boots`, `ios_boots` or `form_factor:<name>`.
    pub scope: String,
    pub used: usize,
    pub limit: usize,
    pub remaining: usize,
}

impl Caps {
    pub fn is_empty(&self) -> bool {
        self.scopes().is_empty()
    }

    fn parse(text: &str) -> Caps {
        let mut caps = Caps::default();
        for line in text.lines() {
            let Some((scope, n)) = line.split_once('=') else { continue };
            let Some(n) = n.trim().parse::<usize>().ok().filter(|n| *n > 0) else { continue };
            match scope.trim() {
                "android" => caps.android = Some(n),
                "ios" => caps.ios = Some(n),
                VCPUS => caps.android_vcpus = Some(n),
                ANDROID_BOOTS => caps.android_boots = Some(n),
                IOS_BOOTS => caps.ios_boots = Some(n),
                other => {
                    if let Some(ff) =
                        other.strip_prefix("form_factor:").and_then(|f| FormFactor::ALL.into_iter().find(|ff| ff.as_str() == f))
                    {
                        caps.by_form_factor.insert(ff, n);
                    }
                }
            }
        }
        caps
    }

    fn render(&self) -> String {
        let mut out = String::new();
        for (scope, n) in self.scopes() {
            out.push_str(&format!("{scope}={n}\n"));
        }
        out
    }

    /// Every cap set, as `(scope, limit)`.
    fn scopes(&self) -> Vec<(String, usize)> {
        let mut v = Vec::new();
        if let Some(n) = self.android {
            v.push(("android".to_owned(), n));
        }
        if let Some(n) = self.ios {
            v.push(("ios".to_owned(), n));
        }
        if let Some(n) = self.android_vcpus {
            v.push((VCPUS.to_owned(), n));
        }
        if let Some(n) = self.android_boots {
            v.push((ANDROID_BOOTS.to_owned(), n));
        }
        if let Some(n) = self.ios_boots {
            v.push((IOS_BOOTS.to_owned(), n));
        }
        v.extend(self.by_form_factor.iter().map(|(f, n)| (format!("form_factor:{}", f.as_str()), *n)));
        v
    }

    /// How many boots of `platform` may be in progress at once, when that is capped.
    pub fn boots(&self, platform: Platform) -> Option<usize> {
        match platform {
            Platform::Android => self.android_boots,
            Platform::Ios => self.ios_boots,
        }
    }

    /// What `d` counts against the cap `scope`: one device or its vCPUs, 0 when the cap isn't about it
    /// (a boots cap never is: a device running isn't a boot).
    pub fn weight(scope: &str, d: &Running) -> usize {
        match scope {
            "android" => usize::from(d.platform == Platform::Android),
            "ios" => usize::from(d.platform == Platform::Ios),
            VCPUS if d.platform == Platform::Android => d.vcpus.unwrap_or(DEFAULT_ANDROID_VCPUS) as usize,
            s => usize::from(s.strip_prefix("form_factor:").is_some_and(|f| d.form_factor.is_some_and(|ff| ff.as_str() == f))),
        }
    }

    /// Each cap set with what counts against it: the devices of `running`, or the boots of `booting`.
    pub fn usage(&self, running: &[Running], booting: Booting) -> Vec<CapUse> {
        self.scopes()
            .into_iter()
            .map(|(scope, limit)| {
                let used = match scope.as_str() {
                    ANDROID_BOOTS => booting.android,
                    IOS_BOOTS => booting.ios,
                    _ => running.iter().map(|d| Self::weight(&scope, d)).sum(),
                };
                CapUse { scope, used, limit, remaining: limit.saturating_sub(used) }
            })
            .collect()
    }
}

/// The caps' verdict on `a`, which asks for `items`: each cap judges on its own, counting what of
/// `running` is in its scope and what `items` would add to it. A call over any cap is held with that
/// cap's reason first. Boots start in order, so `admissible` is how many of `items`, from the first,
/// stay within every cap. No change when every cap has room.
pub fn apply_caps(a: &mut Admission, items: &[Item], running: &[Running], caps: &Caps) {
    #[cfg(feature = "tear")]
    if tear::IGNORE_CEILING.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    // Reasons are inserted at the front, so go through the caps in reverse to read in cap order.
    for u in caps.usage(running, Booting::default()).into_iter().rev() {
        let each: Vec<usize> = items.iter().map(|i| Caps::weight(&u.scope, &i.into())).collect();
        let new: usize = each.iter().sum();
        if new == 0 || u.used + new <= u.limit {
            continue;
        }
        let vcpus = u.scope == VCPUS;
        let reason = if u.remaining == 0 {
            let (what, limit) = if vcpus { ("vCPUs are in use", "budget") } else { ("devices run", "cap") };
            format!("cap {}: {} {what} and the farm's {limit} is {} (farm_ceiling)", u.scope, u.used, u.limit)
        } else {
            let (more, makes, limit) = if vcpus { ("more vCPUs", "in use", "budget") } else { ("more", "running", "cap") };
            format!(
                "cap {}: {new} {more} would make {} {makes}, over the farm's {limit} of {} (farm_ceiling); {} fit",
                u.scope,
                u.used + new,
                u.limit,
                u.remaining
            )
        };
        let mut left = u.remaining;
        let fit = each.iter().take_while(|w| left.checked_sub(**w).inspect(|l| left = *l).is_some()).count();
        hold(a, reason, fit);
    }
}

/// The boots caps' verdict on `a`, which boots `items`: held while as many boots of a platform in
/// `items` are in progress (`booting`) as its cap allows. With a place free nothing is held: the
/// call boots no more devices at once than are free ([`Farm::start`]).
pub fn apply_boot_caps(a: &mut Admission, items: &[Item], booting: Booting, caps: &Caps) {
    for (platform, scope, name) in [(Platform::Ios, IOS_BOOTS, "iOS"), (Platform::Android, ANDROID_BOOTS, "Android")] {
        let (Some(limit), used) = (caps.boots(platform), booting.get(platform)) else { continue };
        if used < limit || !items.iter().any(|i| i.platform == platform) {
            continue;
        }
        let fit = items.iter().take_while(|i| i.platform != platform).count();
        hold(a, format!("cap {scope}: {used} {name} boots are in progress and the farm's cap is {limit} (farm_ceiling)"), fit);
    }
}

/// Holds `a`, which asks for more devices than `admissible`: an admit becomes a hold (a backoff
/// stays one), `reason` goes first and the prediction's own reasons stay after it.
fn hold(a: &mut Admission, reason: String, admissible: usize) {
    if a.verdict == Verdict::Admit {
        a.verdict = Verdict::Hold;
    }
    a.predicted.admissible = a.predicted.admissible.min(admissible);
    a.reasons.insert(0, reason);
}

/// The ceiling's verdict on `a`: with `running` devices on the host, no more than `ceiling - running`
/// of its devices are admissible, and a call that asks for more is held. No change when the new
/// devices fit (or there are none).
pub fn apply_ceiling(a: &mut Admission, running: usize, ceiling: usize) {
    #[cfg(feature = "tear")]
    if tear::IGNORE_CEILING.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let new = a.predicted.devices;
    if new == 0 || running + new <= ceiling {
        return;
    }
    let room = ceiling.saturating_sub(running);
    let reason = if room == 0 {
        format!("ceiling: {running} devices run and the farm's ceiling is {ceiling} (farm_ceiling)")
    } else {
        format!(
            "ceiling: {} would make {} running devices, over the farm's ceiling of {ceiling} (farm_ceiling); {room} fit",
            a.predicted.subject,
            running + new
        )
    };
    hold(a, reason, room);
}

/// How long a boot lets the callers ahead look first ([`Ticket::let_look`]): several looks of a waiting session.
const LOOK_FIRST_MS: u64 = 10_000;

/// Holds `a` while other boots are queued before it (`ahead`, in order): only the head may start.
/// A caller that waits for a device another holds isn't a boot, and holds nothing back.
pub fn hold_for_queue(a: &mut Admission, ahead: &[Queued]) {
    let ahead: Vec<&Queued> = ahead.iter().filter(|q| !q.for_devices).collect();
    let Some(first) = ahead.first() else { return };
    let n = ahead.len();
    let boots = if n == 1 { "1 boot".to_owned() } else { format!("{n} boots") };
    let devices = if first.devices.is_empty() { String::new() } else { format!(" of {}", first.devices.join(", ")) };
    let doing = match first.booting_s {
        Some(s) => format!("booting for {s} s"),
        None => format!("waiting for {} s", first.waited_s),
    };
    let reason = format!("queue: {boots} ahead of this one (first: pid {}'s {}{devices}, {doing})", first.pid, first.method);
    if a.predicted.devices == 0 {
        return;
    }
    hold(a, reason, 0);
}

/// Holds `a` when the queue can't be read (`e`): its place is unknown, so it waits rather than
/// risk booting beside the head.
pub fn hold_for_unread_queue(a: &mut Admission, dir: &Path, e: &io::Error) {
    if a.predicted.devices == 0 {
        return;
    }
    hold(
        a,
        format!(
            "queue: can't read the boot queue ({e}) in {}; waiting until it can be read (check the directory's permissions and free space)",
            dir.display()
        ),
        0,
    );
}

/// What the queue entry for booting `items` says.
pub fn entry(method: &str, items: &[Item], devices: Vec<String>) -> Entry {
    Entry { pid: std::process::id(), method: method.to_owned(), subject: subject(items), devices }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admission::tests::FakeClock;
    use crate::admission::{HostState, Limits, Wait, admit, pace, seed};
    use crate::verdict::Decision;
    use sim_core::form_factor::FormFactor;
    use sim_core::platform::Platform;
    use std::io::{Read, Write};

    /// A fresh directory for one test.
    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("simee-farm-{name}-{}-{}", std::process::id(), now_ms()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn who(method: &str, device: &str) -> Entry {
        Entry {
            pid: std::process::id(),
            method: method.into(),
            subject: "1 more Android phone device".into(),
            devices: vec![device.into()],
        }
    }

    fn calm() -> HostState {
        HostState {
            cpus: 16,
            load1: Some(crate::Steady::new(1.0)),
            idle_pct: None,
            memory_total_bytes: Some(64 << 30),
            memory_available_bytes: None,
            memory_free_pct: Some(80.0),
            now: Decision { verdict: Verdict::Admit, reason: String::new(), reasons: Vec::new(), load_limit: 24.0 },
            basis: None,
        }
    }

    fn admission(n: usize) -> Admission {
        judged(&vec![item(Platform::Android, FormFactor::Phone); n])
    }

    #[test]
    fn the_queue_is_first_come_first_served_and_a_dropped_ticket_leaves_it() {
        let farm = Farm::at(dir("fifo"));
        assert_eq!(farm.queue().expect("empty"), Vec::new(), "no directory yet: nothing queued");
        // Two handles on the directory, as two processes have: each opens its own files.
        let other = Farm::at(farm.dir());
        let a = farm.join(who("boot", "a")).expect("a");
        let b = other.join(who("boot_many", "b")).expect("b");
        let c = farm.join(who("boot", "c")).expect("c");
        assert!(a.ahead().expect("a").is_empty(), "the first is the head");
        let ahead: Vec<String> = c.ahead().expect("c").iter().map(|q| q.devices.join(",")).collect();
        assert_eq!(ahead, ["a", "b"]);
        let q = other.queue().expect("queue");
        assert_eq!(
            q.iter().map(|q| (q.position, q.method.as_str(), q.state)).collect::<Vec<_>>(),
            [(1, "boot", "waiting"), (2, "boot_many", "waiting"), (3, "boot", "waiting")]
        );
        assert_eq!(q[0].pid, std::process::id());
        drop(a);
        assert!(b.ahead().expect("b").is_empty(), "the next in line is the head once the first leaves");
        // A ticket joining now goes behind the ones there, never before them.
        let d = other.join(who("boot", "d")).expect("d");
        assert_eq!(d.ahead().expect("d").len(), 2);
        drop((b, c, d));
        assert!(farm.queue().expect("empty").is_empty());
        let names: Vec<_> = fs::read_dir(farm.dir()).expect("dir").map(|e| e.expect("e").file_name()).collect();
        assert_eq!(names, [LOCK], "no ticket file is left behind");
        fs::remove_dir_all(farm.dir()).ok();
    }

    #[test]
    fn a_failed_write_in_join_neither_deadlocks_nor_leaves_a_ticket() {
        let farm = Farm::at(dir("failwrite"));
        fs::create_dir_all(farm.dir()).expect("dir");
        // A directory where the next ticket's text goes: the write fails.
        let blocked = farm.dir().join(format!("{PREFIX}{:012}", 1));
        fs::create_dir(&blocked).expect("blocker");
        let (tx, rx) = std::sync::mpsc::channel();
        let f = farm.clone();
        std::thread::spawn(move || {
            let r = f.join(who("boot", "a")).map(|_| ());
            tx.send(r).ok();
        });
        let r = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("join must return, not deadlock");
        assert!(r.is_err(), "the write fails");
        fs::remove_dir(&blocked).expect("blocker still there");
        let names: Vec<_> = fs::read_dir(farm.dir())
            .expect("dir")
            .map(|e| e.expect("e").file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(PREFIX) && n.ends_with(LOCK_SUFFIX))
            .collect();
        assert!(names.is_empty(), "no lock file is left: {names:?}");
        let b = farm.join(who("boot", "b")).expect("a second join succeeds");
        drop(b);
        fs::remove_dir_all(farm.dir()).ok();
    }

    #[test]
    fn a_ticket_says_when_its_boot_started() {
        let farm = Farm::at(dir("booting"));
        let mut a = farm.join(who("boot", "pixel")).expect("a");
        a.booting().expect("booting");
        a.booting().expect("twice changes nothing");
        let q = farm.queue().expect("queue");
        assert_eq!((q[0].state, q[0].devices.as_slice(), q[0].booting_s.is_some()), ("booting", ["pixel".to_owned()].as_slice(), true));
        drop(a);
        fs::remove_dir_all(farm.dir()).ok();
    }

    #[test]
    fn a_ticket_nobody_holds_is_deleted_and_skipped() {
        let farm = Farm::at(dir("stale"));
        let a = farm.join(who("boot", "a")).expect("a");
        // What a holder that died leaves: the file, its lock released by the kernel.
        a.lock.unlock().expect("unlock");
        let (path, lock_path) = (a.path.clone(), a.lock_path.clone());
        std::mem::forget(a);
        let b = farm.join(who("boot", "b")).expect("b");
        assert!(b.ahead().expect("b").is_empty(), "a dead holder blocks nobody");
        assert!(!path.exists() && !lock_path.exists(), "and its ticket is gone");
        drop(b);
        fs::remove_dir_all(farm.dir()).ok();
    }

    #[test]
    fn a_live_ticket_is_read_without_its_lock_and_a_lock_left_alone_is_cleared() {
        let farm = Farm::at(dir("split"));
        let a = farm.join(who("boot", "a")).expect("a");
        // The text is readable through any handle while the lock is held (Windows locks are
        // mandatory, so the lock lives in a file of its own).
        let text = fs::read_to_string(&a.path).expect("read the live ticket");
        assert!(text.contains("device=a"), "{text}");
        assert!(a.lock_path.exists(), "its lock file sits beside it");
        // What a holder that died between creating its lock and writing its text leaves.
        let orphan = farm.dir().join(format!("{PREFIX}{:012}{LOCK_SUFFIX}", a.seq + 1));
        fs::write(&orphan, "").expect("orphan");
        let b = farm.join(who("boot", "b")).expect("b joins past the orphan's number");
        assert!(!orphan.exists(), "an unheld lock with no ticket is deleted");
        assert_eq!(b.ahead().expect("ahead").iter().map(|q| q.devices.join(",")).collect::<Vec<_>>(), ["a"]);
        drop((a, b));
        fs::remove_dir_all(farm.dir()).ok();
    }

    /// The process-level check: a child process holds a ticket and is killed; the kernel drops its
    /// lock, and the parent's ticket becomes the head. The test binary runs itself as the child.
    #[test]
    fn a_killed_process_leaves_the_queue() {
        if let Some(dir) = std::env::var_os("SIMEE_FARM_TEST_CHILD") {
            let t = Farm::at(PathBuf::from(dir)).join(who("boot", "child")).expect("child joins");
            println!("joined");
            io::stdout().flush().ok();
            std::thread::sleep(std::time::Duration::from_secs(60));
            drop(t);
            return;
        }
        let farm = Farm::at(dir("killed"));
        fs::create_dir_all(farm.dir()).expect("dir");
        let mut child = std::process::Command::new(std::env::current_exe().expect("exe"))
            .args(["--exact", "farm::tests::a_killed_process_leaves_the_queue", "--nocapture", "--test-threads=1"])
            .env("SIMEE_FARM_TEST_CHILD", farm.dir())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("child");
        let mut out = child.stdout.take().expect("stdout");
        let mut seen = String::new();
        let mut buf = [0u8; 256];
        while !seen.contains("joined") {
            let n = out.read(&mut buf).expect("read");
            assert!(n > 0, "the child exited before joining: {seen}");
            seen.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        let mine = farm.join(who("boot", "parent")).expect("parent joins");
        let ahead = mine.ahead().expect("ahead");
        assert_eq!(ahead.iter().map(|q| q.devices.join(",")).collect::<Vec<_>>(), ["child"]);
        assert_ne!(ahead[0].pid, std::process::id(), "the child's own pid");
        let mut a = admission(1);
        hold_for_queue(&mut a, &ahead);
        assert_eq!((a.verdict, a.predicted.admissible), (Verdict::Hold, 0));
        child.kill().expect("kill");
        child.wait().expect("wait");
        // Windows releases a terminated process's LockFileEx locks after an unspecified delay.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !mine.ahead().expect("ahead").is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(mine.ahead().expect("ahead").is_empty(), "the killed child's ticket left the queue");
        drop(mine);
        fs::remove_dir_all(farm.dir()).ok();
    }

    #[test]
    fn the_ceiling_is_shared_and_off_until_set() {
        let farm = Farm::at(dir("ceiling"));
        assert_eq!(farm.ceiling().expect("unset"), None);
        farm.set_ceiling(Some(6)).expect("set");
        assert_eq!(Farm::at(farm.dir()).ceiling().expect("read"), Some(6), "another handle reads it");
        farm.set_ceiling(None).expect("clear");
        assert_eq!(farm.ceiling().expect("cleared"), None);
        farm.set_ceiling(None).expect("clearing twice is fine");
        fs::write(farm.dir().join(CEILING), "nonsense").expect("write");
        assert_eq!(farm.ceiling().expect("unreadable"), None, "a file that isn't a number is no ceiling");
        fs::remove_dir_all(farm.dir()).ok();
    }

    #[test]
    fn the_ceiling_caps_what_is_admissible() {
        // Room for all: unchanged.
        let mut a = admission(2);
        let before = a.clone();
        apply_ceiling(&mut a, 2, 4);
        assert_eq!(a, before);
        // Room for one of three: held, one admissible, the ceiling's reason first.
        let mut a = admission(3);
        apply_ceiling(&mut a, 3, 4);
        assert_eq!((a.verdict, a.predicted.admissible), (Verdict::Hold, 1));
        assert_eq!(
            a.reasons[0],
            "ceiling: 3 more Android phone devices would make 6 running devices, over the farm's ceiling of 4 (farm_ceiling); 1 fit"
        );
        assert!(a.reasons[1].starts_with("3 more Android phone devices would take"), "{:?}", a.reasons);
        // Full: nothing admissible.
        let mut a = admission(1);
        apply_ceiling(&mut a, 5, 4);
        assert_eq!((a.verdict, a.predicted.admissible), (Verdict::Hold, 0));
        assert_eq!(a.reasons[0], "ceiling: 5 devices run and the farm's ceiling is 4 (farm_ceiling)");
        // A host that backs off still backs off; nothing new: nothing to hold.
        let mut a = admission(1);
        a.verdict = Verdict::Backoff;
        apply_ceiling(&mut a, 4, 4);
        assert_eq!(a.verdict, Verdict::Backoff);
        let mut none = admission(0);
        let before = none.clone();
        apply_ceiling(&mut none, 9, 4);
        assert_eq!(none, before);
    }

    fn item(platform: Platform, f: FormFactor) -> Item {
        Item { platform, form_factor: Some(f), profile: crate::admission::Profile::Default, vcpus: None }
    }

    fn cores(n: u32) -> Item {
        Item { vcpus: Some(n), ..item(Platform::Android, FormFactor::Phone) }
    }

    fn judged(items: &[Item]) -> Admission {
        admit(&calm(), items, 1, seed, &Limits::default())
    }

    /// The verdict on `items` with `running` on the host, under `caps`.
    fn capped(items: &[Item], running: &[Running], caps: &Caps) -> Admission {
        let mut a = judged(items);
        apply_caps(&mut a, items, running, caps);
        a
    }

    #[test]
    fn caps_round_trip_and_tolerate_junk() {
        let farm = Farm::at(dir("caps"));
        assert!(farm.caps().expect("unset").is_empty());
        let caps = Caps {
            android: Some(3),
            ios: None,
            android_vcpus: Some(12),
            android_boots: None,
            ios_boots: Some(2),
            by_form_factor: BTreeMap::from([(FormFactor::Tablet, 1)]),
        };
        farm.set_caps(&caps).expect("set");
        assert_eq!(Farm::at(farm.dir()).caps().expect("read"), caps, "another handle reads it");
        fs::write(farm.dir().join(CAPS), "android=0\nios=x\nform_factor:toaster=2\nnoise\nios=4\n").expect("write");
        assert_eq!(farm.caps().expect("junk"), Caps { ios: Some(4), ..Caps::default() });
        farm.set_caps(&Caps::default()).expect("clear");
        assert!(!farm.dir().join(CAPS).exists());
        fs::remove_dir_all(farm.dir()).ok();
    }

    #[test]
    fn each_cap_refuses_on_its_own() {
        use FormFactor::{Phone, Tablet};
        use Platform::{Android, Ios};
        let none = Caps::default();
        let android = Caps { android: Some(2), ..none.clone() };
        let ios = Caps { ios: Some(1), ..none.clone() };
        let tablets = Caps { by_form_factor: BTreeMap::from([(Tablet, 1)]), ..none.clone() };
        let (phone, iphone) = (item(Android, Phone), item(Ios, Phone));
        let running = [Running::from(&phone), Running::from(&iphone)];

        // No cap: unchanged. A cap with room: unchanged.
        assert_eq!(capped(&[phone], &running, &none), judged(&[phone]));
        assert_eq!(capped(&[phone], &running, &android), judged(&[phone]));

        // The Android cap holds two Androids over one running, and leaves the iOS ones alone.
        let a = capped(&[iphone, phone, phone], &running, &android);
        assert_eq!((a.verdict, a.predicted.admissible), (Verdict::Hold, 2), "the first two: 1 iOS + 1 Android");
        assert_eq!(a.reasons[0], "cap android: 2 more would make 3 running, over the farm's cap of 2 (farm_ceiling); 1 fit");
        let a = capped(&[phone, phone, iphone], &running, &android);
        assert_eq!(a.predicted.admissible, 1, "boots start in order: two would be two Androids");
        assert_eq!(capped(&[iphone], &running, &android).verdict, Verdict::Admit, "the Android cap says nothing of an iOS boot");

        // The iOS cap is full: iOS is held with none admissible, Android is not.
        let a = capped(&[iphone], &running, &ios);
        assert_eq!((a.verdict, a.predicted.admissible), (Verdict::Hold, 0));
        assert_eq!(a.reasons[0], "cap ios: 1 devices run and the farm's cap is 1 (farm_ceiling)");
        assert_eq!(capped(&[phone], &running, &ios).verdict, Verdict::Admit);

        // A form factor's cap counts across platforms.
        let running_tablet = [Running::from(&item(Android, Tablet))];
        let a = capped(&[iphone, item(Ios, Tablet)], &running_tablet, &tablets);
        assert_eq!((a.verdict, a.predicted.admissible), (Verdict::Hold, 1));
        assert!(a.reasons[0].starts_with("cap form_factor:tablet:"), "{:?}", a.reasons);
        assert_eq!(capped(&[iphone], &running_tablet, &tablets).verdict, Verdict::Admit);

        // Two caps over: both reasons, in cap order, and the tighter admissible wins.
        let both = Caps { android: Some(1), ios: Some(1), ..none };
        let a = capped(&[phone, iphone], &running, &both);
        assert_eq!((a.verdict, a.predicted.admissible), (Verdict::Hold, 0));
        assert!(a.reasons[0].starts_with("cap android:") && a.reasons[1].starts_with("cap ios:"), "{:?}", a.reasons);
    }

    #[test]
    fn the_vcpu_budget_counts_cores_not_devices() {
        let budget = Caps { android_vcpus: Some(8), ..Caps::default() };
        let running = [Running::from(&cores(4)), Running::from(&item(Platform::Ios, FormFactor::Phone))];
        assert_eq!(capped(&[cores(2), cores(2)], &running, &budget).verdict, Verdict::Admit, "4 + 2 + 2 is the budget");
        let a = capped(&[cores(2), cores(4), cores(1)], &running, &budget);
        assert_eq!((a.verdict, a.predicted.admissible), (Verdict::Hold, 1), "the second doesn't fit, so the third waits behind it");
        assert_eq!(a.reasons[0], "cap android_vcpus: 7 more vCPUs would make 11 in use, over the farm's budget of 8 (farm_ceiling); 4 fit");
        let full = [Running::from(&cores(8))];
        let a = capped(&[cores(1)], &full, &budget);
        assert_eq!((a.verdict, a.predicted.admissible), (Verdict::Hold, 0));
        assert_eq!(a.reasons[0], "cap android_vcpus: 8 vCPUs are in use and the farm's budget is 8 (farm_ceiling)");
        assert_eq!(capped(&[item(Platform::Ios, FormFactor::Phone)], &full, &budget).verdict, Verdict::Admit, "iOS has no vCPUs");
        // A device whose count isn't known, running or new, counts as the default.
        let phone = item(Platform::Android, FormFactor::Phone);
        let u = budget.usage(&[Running::from(&phone)], Booting::default());
        assert_eq!((u[0].scope.as_str(), u[0].used, u[0].remaining), ("android_vcpus", DEFAULT_ANDROID_VCPUS as usize, 4));
        assert_eq!(capped(&[phone, phone], &[], &budget).verdict, Verdict::Admit);
        assert_eq!(capped(&[phone, phone, phone], &[], &budget).predicted.admissible, 2);
        assert_eq!(judged(&[cores(2), cores(4)]).predicted.subject, "2 more Android phone devices", "cores don't split the subject");
    }

    /// On the simulated admission clock: a full limit makes a boot it covers wait until a device
    /// leaves (at 10 s here), refuses it when there is no time to wait, and never holds one it
    /// doesn't cover.
    #[test]
    fn each_limit_queues_and_refuses_only_the_boots_it_covers() {
        type Case = (&'static str, Option<usize>, Caps, Item, Item, Option<Item>);
        use FormFactor::{Phone, Tablet};
        use Platform::{Android, Ios};
        use std::cell::Cell;
        use std::time::Duration;
        let none = Caps::default();
        let (phone, iphone, tablet, ipad) = (item(Android, Phone), item(Ios, Phone), item(Android, Tablet), item(Ios, Tablet));
        // The limit, what runs until 10 s, a boot it covers and one it doesn't (the host ceiling covers all).
        let cases: [Case; 5] = [
            ("ceiling:", Some(1), none.clone(), iphone, phone, None),
            ("cap android:", None, Caps { android: Some(1), ..none.clone() }, phone, tablet, Some(iphone)),
            ("cap ios:", None, Caps { ios: Some(1), ..none.clone() }, iphone, ipad, Some(phone)),
            ("cap android_vcpus:", None, Caps { android_vcpus: Some(6), ..none.clone() }, cores(4), cores(4), Some(iphone)),
            (
                "cap form_factor:tablet:",
                None,
                Caps { by_form_factor: BTreeMap::from([(Tablet, 1)]), ..none.clone() },
                tablet,
                ipad,
                Some(phone),
            ),
        ];
        for (reason, ceiling, caps, runs, covered, other) in cases {
            let boot = |new: Item, timeout: u64| {
                let clock = FakeClock(Cell::new(Duration::ZERO));
                let wait = Wait { timeout: Duration::from_secs(timeout), poll: Duration::from_secs(5) };
                let check = |rest: &[Item]| {
                    let running = if clock.0.get() < Duration::from_secs(10) { vec![Running::from(&runs)] } else { Vec::new() };
                    let mut a = capped(rest, &running, &caps);
                    if let Some(c) = ceiling {
                        apply_ceiling(&mut a, running.len(), c);
                    }
                    a
                };
                pace(&[new], |_| true, &clock, wait, || false, check, |c: &[Item]| c.len(), |_| {})
            };
            let queued = boot(covered, 60);
            assert_eq!((queued.waited_s, queued.not_started), (10.0, 0), "{reason} waits for the device to leave");
            assert!(queued.steps[0].reason.starts_with(reason), "{reason} {:?}", queued.steps);
            let refused = boot(covered, 0);
            assert!(refused.timed_out && refused.not_started == 1, "{reason} refuses with no time to wait");
            assert_eq!(refused.last.map(|a| a.verdict), Some(Verdict::Hold), "{reason}");
            if let Some(other) = other {
                let free = boot(other, 0);
                assert_eq!((free.waited_s, free.not_started), (0.0, 0), "{reason} says nothing of a device it doesn't cover");
            }
        }
    }

    /// A boots cap counts every caller's boots in progress through its own handle on the farm: it
    /// queues a boot until one ends (at 10 s here), refuses it with no time to wait, and says
    /// nothing of the other platform's boots or of the devices already running.
    #[test]
    fn a_boots_cap_queues_and_refuses_by_the_boots_in_progress() {
        use Platform::{Android, Ios};
        use std::cell::{Cell, RefCell};
        use std::time::Duration;
        let farm = Farm::at(dir("boots"));
        for (platform, other, scope) in [(Ios, Android, "ios_boots"), (Android, Ios, "android_boots")] {
            let caps = Caps { android_boots: Some(2), ios_boots: Some(2), ..Caps::default() };
            let start = |p, want, over| Farm::at(farm.dir()).start(who("boot", "x"), p, want, 2, over).expect("start");
            let held = RefCell::new(Some((start(platform, 1, false), start(platform, 1, false))));
            assert!(start(platform, 1, false).is_none(), "{scope}: no third place");
            assert_eq!(start(platform, 4, true).map(|t| t.boots()), Some(1), "over the cap takes one, freed when it drops");
            assert_eq!(start(other, 4, false).map(|t| t.boots()), Some(2), "the other platform's places, no more than its cap");
            assert!(farm.queue().expect("queue").is_empty(), "a boot in progress is not in the queue");
            let boot = |p: Platform, timeout: u64| {
                let clock = FakeClock(Cell::new(Duration::ZERO));
                let wait = Wait { timeout: Duration::from_secs(timeout), poll: Duration::from_secs(5) };
                let check = |rest: &[Item]| {
                    if clock.0.get() >= Duration::from_secs(10) {
                        held.borrow_mut().take();
                    }
                    let mut a = capped(rest, &[Running::from(&rest[0]); 5], &caps);
                    apply_boot_caps(&mut a, rest, farm.booting().expect("booting"), &caps);
                    a
                };
                pace(&[item(p, FormFactor::Phone)], |_| true, &clock, wait, || false, check, |c: &[Item]| c.len(), |_| {})
            };
            assert_eq!((boot(other, 0).waited_s, boot(other, 0).not_started), (0.0, 0), "{scope} says nothing of the other platform");
            let refused = boot(platform, 0);
            assert!(refused.timed_out && refused.not_started == 1, "{scope} refuses");
            let last = refused.last.expect("judged");
            assert_eq!(last.verdict, Verdict::Hold);
            assert!(last.reasons[0].starts_with(&format!("cap {scope}: 2 ")), "{:?}", last.reasons);
            let queued = boot(platform, 60);
            assert_eq!((queued.waited_s, queued.not_started), (10.0, 0), "{scope} waits for a boot to end");
            assert_eq!(farm.booting().expect("booting"), Booting::default());
        }
        fs::remove_dir_all(farm.dir()).ok();
    }

    #[test]
    fn usage_lists_used_and_limit_per_cap() {
        use FormFactor::{Phone, Tablet};
        use Platform::{Android, Ios};
        let caps = Caps {
            android: Some(3),
            ios: Some(1),
            android_vcpus: Some(7),
            android_boots: Some(3),
            ios_boots: Some(1),
            by_form_factor: BTreeMap::from([(Tablet, 2)]),
        };
        let running = [
            Running::from(&cores(2)),
            Running::from(&item(Android, Tablet)),
            Running::from(&item(Ios, Tablet)),
            Running { form_factor: None, ..Running::from(&item(Ios, Phone)) },
        ];
        let u: Vec<_> =
            caps.usage(&running, Booting { android: 1, ios: 2 }).into_iter().map(|c| (c.scope, c.used, c.limit, c.remaining)).collect();
        assert_eq!(
            u,
            [
                ("android".to_owned(), 2, 3, 1),
                ("ios".to_owned(), 2, 1, 0),
                ("android_vcpus".to_owned(), 6, 7, 1),
                ("android_boots".to_owned(), 1, 3, 2),
                ("ios_boots".to_owned(), 2, 1, 0),
                ("form_factor:tablet".to_owned(), 2, 2, 0)
            ]
        );
    }

    #[test]
    fn a_boot_with_room_lets_a_session_ahead_look_once() {
        let dir = sim_core::scratch::Scratch::short("sim-host-look");
        let farm = Farm::at(dir.join("farm"));
        let mut session = farm.join(Entry { method: "session_open".into(), ..Default::default() }).expect("joins");
        session.wait_for_devices(vec!["a".into()]).expect("waits");
        let boot = farm.join(Entry { method: "boot".into(), ..Default::default() }).expect("joins");
        let held = |room: usize, now: u64| {
            let mut a = admission(1);
            a.predicted.admissible = room;
            boot.let_look(&mut a, &boot.ahead().expect("reads"), now);
            a.reasons.iter().any(|r| r.contains("looks first"))
        };
        assert!(!held(1, 1_000), "it takes no room: a held device is all it waits for");
        session.looked(Some(900)).expect("looks");
        assert_eq!([held(0, 1_500), held(1, 2_000), held(1, 3_900)], [false, true, true]);
        session.looked(Some(1_999)).expect("looks");
        assert!(held(1, 4_000), "that look began before the room was there");
        session.looked(Some(4_000)).expect("looks");
        assert!(!held(1, 4_100), "it had its look and left the room");
        // Room that is gone and comes back is new room.
        assert_eq!([held(0, 5_000), held(1, 6_000)], [false, true]);
        // One that looks no more holds back nothing for long.
        assert_eq!([held(1, 15_999), held(1, 16_000)], [true, false]);
        assert!(held(1, 5_000), "a clock set back starts the wait again");
        session.wait_for_host(vec![]).expect("waits");
        assert!(!held(1, 5_100), "as a boot ahead it holds this one through `hold_for_queue`");
    }

    #[test]
    fn a_boot_behind_others_is_held_with_who_is_first() {
        let q = |pos, booting_s| Queued {
            position: pos,
            seq: pos as u64,
            pid: 42,
            method: "boot_many".into(),
            subject: String::new(),
            devices: vec!["a".into(), "b".into()],
            state: "booting",
            for_devices: false,
            looked_ms: None,
            waited_s: 12.0,
            booting_s,
        };
        let mut a = admission(1);
        let before = a.clone();
        hold_for_queue(&mut a, &[]);
        assert_eq!(a, before, "the head is judged by the host alone");
        hold_for_queue(&mut a, &[Queued { for_devices: true, ..q(1, None) }]);
        assert_eq!(a, before, "one that waits for a held device holds back no boot");
        hold_for_queue(&mut a, &[q(1, Some(3.5)), q(2, None)]);
        assert_eq!((a.verdict, a.predicted.admissible), (Verdict::Hold, 0));
        assert_eq!(a.reasons[0], "queue: 2 boots ahead of this one (first: pid 42's boot_many of a, b, booting for 3.5 s)");
        let mut a = admission(1);
        hold_for_queue(&mut a, &[q(1, None)]);
        assert_eq!(a.reasons[0], "queue: 1 boot ahead of this one (first: pid 42's boot_many of a, b, waiting for 12 s)");
    }

    #[test]
    fn a_ticket_says_what_it_waits_for() {
        let farm = Farm::at(dir("waits-for"));
        let mut t = farm.join(who("session_open", "a")).expect("joins");
        let said = |farm: &Farm| {
            let q = farm.queue().expect("queue").remove(0);
            (q.devices, q.for_devices, q.state)
        };
        assert_eq!(said(&farm), (vec!["a".to_owned()], false, "waiting"));
        t.wait_for_devices(vec!["b".into(), "c".into()]).expect("devices");
        assert_eq!(said(&farm), (vec!["b".to_owned(), "c".to_owned()], true, "waiting"));
        t.wait_for_host(vec!["b".into()]).expect("host");
        t.booting().expect("booting");
        assert_eq!(said(&farm), (vec!["b".to_owned()], false, "booting"));
        // Its device didn't boot: it waits again.
        t.wait_for_host(vec!["b".into()]).expect("host");
        assert_eq!(said(&farm).2, "waiting");
        drop(t);
        fs::remove_dir_all(farm.dir()).ok();
    }

    #[test]
    fn ticket_text_round_trips_and_tolerates_junk() {
        let t = TicketText::parse("pid=7\nmethod=boot\nsubject=x\nenqueued_ms=1000\nbooting_ms=2500\ndevice=a\ndevice=b\nnoise\nother=1\n");
        let q = t.queued(1, 3, 4000);
        assert_eq!((q.pid, q.method.as_str(), q.devices.len(), q.waited_s, q.booting_s), (7, "boot", 2, 3.0, Some(1.5)));
        assert_eq!(TicketText::parse("").queued(1, 1, 0).state, "waiting");
        assert_eq!(one_line("a\nb\rc"), "a b c");
    }
}
