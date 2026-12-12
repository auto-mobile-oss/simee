//! The Android preferences backend: an app's SharedPreferences files
//! (`shared_prefs/<name>.xml`, `xml.rs`) and DataStore preferences
//! (`files/datastore/<name>.preferences_pb`, `datastore.rs`) in its data dir, over adb.
//!
//! - **Access** is `sim_android::files`': `run-as <package>` for a debuggable app, else root when
//!   the image has it (adbd root or `su 0`); `adb root` is never run for preferences. A release
//!   app on a production image is refused with the reason.
//! - **Reads** go through one [`DataShell`] per call: the files' checksums for `prefs_stores`, the
//!   bytes (base64 over the shell) for `prefs_read`, parsed on the host. A SharedPreferences
//!   store whose `<name>.xml.bak` exists reads as the backup, since that is what the app loads
//!   (Android renames the file to `.bak` while it writes it, and restores it after a crash).
//! - **Writes** are `stopped` mode: a running app keeps its preferences in memory and writes the
//!   whole copy back on its next `apply`/`commit` (or DataStore update), over a write made under
//!   it, and so does each of its other processes (`<package>:<name>`, a sync service). So a write
//!   that changes something, while any of them runs, stops the app first (`am force-stop`, every
//!   process of it; when its processes can't be listed, whatever runs), reads the store
//!   again (its last write may have landed), applies the ops, writes the file atomically through
//!   `files::write_file` (a temp file beside it, renamed over it, with the owner, mode and SELinux
//!   label the file had), removes a stale `.bak` that the app would otherwise restore, and, when
//!   the app's main process was running, launches it again ([`AndroidPrefs::relaunch`], on by default). A write
//!   that changes nothing touches neither the file nor the app.
//! - **The feed** keeps one shell open in the app's data dir and polls every [`POLL`]: the
//!   `cksum` of each store file (one round trip, no file read back), then the bytes of the ones
//!   whose checksum moved, diffed per key. Each check is one script (backups first), never a
//!   round trip per file. A file that doesn't parse, or that went between its checksum and its
//!   read (caught mid-write), is read again on the next poll; a store one poll doesn't find is
//!   reported removed only when the next poll doesn't find it either. When the shell ends (the device stopped) and can't be opened again,
//!   the feed ends.

mod datastore;
mod xml;

use std::collections::BTreeMap;
use std::time::Duration;

use sim_android::Android;
use sim_android::apps::{Adb, shell_quote};
use sim_android::files::{Allow, DataShell, MAX_READ, Sum};

use super::{AppState, Backend, Date, Entries, Op, Sink, Store, StoreKind, Visibility, WriteResult, changes};

/// How often a feed asks the device for the stores' checksums.
pub const POLL: Duration = Duration::from_millis(250);

/// Where each kind of store lives in an app's data dir, and its files' suffix.
const SHARED_PREFS: (&str, &str) = ("shared_prefs", ".xml");
const DATASTORE: (&str, &str) = ("files/datastore", ".preferences_pb");
/// What Android names a SharedPreferences file while it rewrites it.
const BACKUP: &str = ".bak";

/// Preferences never run `adb root` (it restarts adbd, dropping the device's forwards), and take
/// no `root` parameter, so a refusal doesn't offer one.
const ALLOW: Allow = Allow { adb_root: false, pm_clear: false, offer_adb_root: false };

/// The Android backend. The SDK and AVD home come from the environment on first use, as the
/// Android methods' own do.
pub struct AndroidPrefs {
    android: Option<Android>,
    relaunch: bool,
    poll: Duration,
}

impl Default for AndroidPrefs {
    fn default() -> Self {
        AndroidPrefs { android: None, relaunch: true, poll: POLL }
    }
}

impl AndroidPrefs {
    /// The backend over `android`'s devices.
    pub fn with(android: Android) -> Self {
        AndroidPrefs { android: Some(android), ..AndroidPrefs::default() }
    }

    /// Whether a write that stopped a running app launches it again afterwards (the default),
    /// or leaves it stopped.
    pub fn relaunch(mut self, on: bool) -> Self {
        self.relaunch = on;
        self
    }

    /// How often a feed polls.
    pub fn poll(mut self, every: Duration) -> Self {
        self.poll = every;
        self
    }

    fn adb(&mut self, device: &str) -> Result<Adb, String> {
        let android = self.android.get_or_insert_with(Android::from_env);
        android.device(device)?.adb(android)
    }
}

/// A store's file, relative to its app's data dir.
fn rel(store: &Store) -> String {
    let (dir, suffix) = match store.kind {
        StoreKind::DataStore => DATASTORE,
        _ => SHARED_PREFS,
    };
    format!("{dir}/{}{suffix}", store.name)
}

/// The store a file relative to `app`'s data dir is, if it is one.
fn store_of(app: &str, rel: &str) -> Option<Store> {
    let name = |(dir, suffix): (&str, &str)| {
        rel.strip_prefix(dir)?.strip_prefix('/')?.strip_suffix(suffix).filter(|n| !n.is_empty() && !n.contains('/')).map(str::to_owned)
    };
    if let Some(n) = name(SHARED_PREFS) {
        return Some(Store::new(StoreKind::SharedPreferences, app, &n));
    }
    name(DATASTORE).map(|n| Store::new(StoreKind::DataStore, app, &n))
}

fn decode(store: &Store, bytes: &[u8]) -> Result<Entries, String> {
    match store.kind {
        StoreKind::DataStore => datastore::parse(bytes),
        _ => xml::parse(bytes),
    }
    .map_err(|e| format!("{}: {e}", store.id()))
}

fn encode(store: &Store, entries: &Entries) -> Result<Vec<u8>, String> {
    match store.kind {
        StoreKind::DataStore => datastore::write(entries),
        _ => xml::write(entries),
    }
}

/// `store`'s keys as the app would load them (a SharedPreferences backup first), or `None` when
/// it has no file. One script looks for the backup, then the file, then reads the first it finds,
/// so a write that renames the file to its backup between two round trips can't hide both. It
/// looks again when it finds neither, for a rename that fell between its own two tests.
fn load(shell: &mut DataShell, store: &Store) -> Result<Option<Entries>, String> {
    let path = rel(store);
    let mut candidates = Vec::with_capacity(2);
    if store.kind == StoreKind::SharedPreferences {
        candidates.push(format!("{path}{BACKUP}"));
    }
    candidates.push(path);
    read_first(shell, &candidates)?.map(|bytes| decode(store, &bytes)).transpose()
}

/// The bytes of the first of `paths` (relative to the data dir) that is a regular file, in one
/// script, or `None` when none is. At most [`MAX_READ`].
fn read_first(shell: &mut DataShell, paths: &[String]) -> Result<Option<Vec<u8>>, String> {
    let list: Vec<String> = paths.iter().map(|p| shell_quote(p)).collect();
    let script = format!(
        "found=; for t in 1 2 3; do for p in {}; do if [ -z \"$found\" ] && [ -f \"$p\" ] && [ ! -L \"$p\" ]; then found=$p; fi; done; \
         [ -n \"$found\" ] && break; done; \
         if [ -n \"$found\" ]; then n=$(wc -c < \"$found\") || n=x; echo \"F $n\"; base64 < \"$found\"; else echo N; fi",
        list.join(" ")
    );
    let out = shell.run(&script)?;
    let what = paths.last().map_or("", String::as_str);
    let mut lines = out.lines();
    match lines.next().map(str::trim) {
        Some("N") => Ok(None),
        Some(head) if head.starts_with("F ") => {
            // `x`: the file went between the test and the read (a write finishing).
            let want: usize = head[2..].trim().parse().map_err(|_| format!("{what}: changed while it was read"))?;
            if want > MAX_READ {
                return Err(format!("{what}: {want} bytes, more than a read returns ({} MiB)", MAX_READ >> 20));
            }
            let text: String = lines.flat_map(|l| l.chars()).filter(|c| !c.is_ascii_whitespace()).collect();
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD.decode(text.as_bytes()).map_err(|e| format!("{what}: {e}"))?;
            if bytes.len() == want {
                Ok(Some(bytes))
            } else {
                Err(format!("{what}: read {} of its {want} bytes (did it change while it was read?)", bytes.len()))
            }
        }
        _ => Err(format!("{what}: unexpected answer `{}`", out.lines().last().unwrap_or(""))),
    }
}

/// The names of `package`'s running processes: the main one (`<package>`) and its others
/// (`<package>:<name>`). Run in the app's data shell, which sees at least the app's own uid's.
fn processes(shell: &mut DataShell, package: &str) -> Result<Vec<String>, String> {
    let out = shell.run("ps -A -o NAME")?;
    let ours = |name: &str| name == package || name.strip_prefix(package).is_some_and(|rest| rest.starts_with(':'));
    let mut names: Vec<String> = out.lines().map(str::trim).filter(|n| ours(n)).map(str::to_owned).collect();
    names.sort();
    names.dedup();
    Ok(names)
}

/// `entries` with `ops` applied in order.
fn apply(mut entries: Entries, ops: &[Op]) -> Entries {
    for op in ops {
        match op {
            Op::Set { key, value } => {
                entries.insert(key.clone(), value.clone());
            }
            Op::Delete { key } => {
                entries.remove(key);
            }
        }
    }
    entries
}

/// What a store's file is now: its checksum, and whether that is its backup's.
type Seen = (Sum, bool);

/// The checksum of each of `app`'s stores (only `only`, when given), by file. One script lists
/// the backups first, then the files and the DataStore stores, so a store is never caught between
/// two round trips; one a write is renaming can still be missed, which the feed confirms on its
/// next poll before it calls the store removed.
fn snapshot(shell: &mut DataShell, app: &str, only: Option<&Store>) -> Result<BTreeMap<String, (Store, Seen)>, String> {
    let (shared, suffix) = SHARED_PREFS;
    let globs = [
        format!("{}/*{}", shell_quote(shared), shell_quote(&format!("{suffix}{BACKUP}"))),
        format!("{}/*{}", shell_quote(shared), shell_quote(suffix)),
        format!("{}/*{}", shell_quote(DATASTORE.0), shell_quote(DATASTORE.1)),
    ];
    let script = format!("for f in {}; do if [ -f \"$f\" ] && [ ! -L \"$f\" ]; then cksum \"$f\"; fi; done; true", globs.join(" "));
    let mut files = BTreeMap::new();
    let mut backups = BTreeMap::new();
    for line in shell.run(&script)?.lines() {
        let mut fields = line.splitn(3, ' ');
        let (Some(Ok(crc)), Some(Ok(bytes)), Some(path)) =
            (fields.next().map(str::parse), fields.next().map(str::parse), fields.next().map(str::to_owned))
        else {
            continue;
        };
        let sum = Sum { crc, bytes };
        if path.ends_with(BACKUP) {
            backups.insert(path, sum);
        } else {
            files.insert(path, sum);
        }
    }
    let mut out = BTreeMap::new();
    for (path, sum) in files {
        if let Some(store) = store_of(app, &path) {
            out.insert(path, (store, (sum, false)));
        }
    }
    // A backup is what the app loads: while one is there the store is what it holds, even when
    // the file itself is missing (renamed away for a write in progress).
    for (path, sum) in backups {
        let Some(file) = path.strip_suffix(BACKUP) else { continue };
        if let Some(store) = store_of(app, file) {
            out.insert(file.to_owned(), (store, (sum, true)));
        }
    }
    out.retain(|_, (store, _)| only.is_none_or(|o| o == store));
    Ok(out)
}

impl Backend for AndroidPrefs {
    fn stores(&mut self, device: &str, app: &str) -> Result<Vec<Store>, String> {
        let mut shell = self.adb(device)?.data_shell(app, ALLOW)?;
        Ok(snapshot(&mut shell, app, None)?.into_values().map(|(store, _)| store).collect())
    }

    fn read(&mut self, device: &str, store: &Store) -> Result<Entries, String> {
        let mut shell = self.adb(device)?.data_shell(&store.app, ALLOW)?;
        load(&mut shell, store)?.ok_or_else(|| format!("{} has no store `{}` (prefs_stores lists its stores)", store.app, store.id()))
    }

    fn write_batch(&mut self, device: &str, store: &Store, ops: &[Op]) -> Result<WriteResult, String> {
        let adb = self.adb(device)?;
        let path = rel(store);
        let mut shell = adb.data_shell(&store.app, ALLOW)?;
        let before = load(&mut shell, store)?;
        let after = apply(before.clone().unwrap_or_default(), ops);
        // Nothing to change (a delete of a key that isn't there, a value it already has): the
        // app and the file are left alone.
        if before.as_ref().unwrap_or(&Entries::new()) == &after && (before.is_some() || after.is_empty()) {
            return Ok(WriteResult { visible: Visibility::Now, app: AppState::Untouched, note: None });
        }
        // Checked before anything is stopped: a value a read brought back that the file can't
        // take again fails here, with the app untouched.
        encode(store, &after)?;
        // Every process of the app holds the preferences it loaded, not only the main one: a
        // `<package>:sync` service writes them back as well.
        let running = adb.app_running(&store.app)?;
        // `None`: no process list, so the app is stopped whatever runs (the safe side).
        let others: Option<Vec<String>> =
            processes(&mut shell, &store.app).ok().map(|names| names.into_iter().filter(|n| n != &store.app).collect());
        drop(shell);
        let stopped = running || others.as_ref().is_none_or(|o| !o.is_empty());
        if stopped {
            adb.terminate(&store.app)?;
        }
        let file = format!("data/data/{}/{path}", store.app);
        let wrote = (|| -> Result<(), String> {
            // Stopped now: its last apply() may have landed since the first read.
            let current = if stopped {
                let mut shell = adb.data_shell(&store.app, ALLOW)?;
                load(&mut shell, store)?
            } else {
                before
            };
            let bytes = encode(store, &apply(current.unwrap_or_default(), ops))?;
            adb.write_file(&file, &bytes, ALLOW)?;
            if store.kind == StoreKind::SharedPreferences {
                // The app restores a backup over the file when it loads, so a stale one would undo
                // this write.
                match adb.remove(&format!("{file}{BACKUP}"), ALLOW) {
                    Err(e) if !e.ends_with("No such file or directory") => return Err(e),
                    _ => {}
                }
            }
            Ok(())
        })();
        // Only an app whose main process ran is launched again: a background process alone
        // (a sync service) starts again when the app or the system asks for it.
        let relaunched = (running && self.relaunch).then(|| adb.launch(&store.app, false));
        let why = match &others {
            _ if running => {
                "it was running, and a running app writes its in-memory copy back over the file, so it was stopped for the write".to_owned()
            }
            Some(others) => format!(
                "its background process ({}) was running, and a running process writes its in-memory copy back over the file, so the app was stopped for the write",
                others.join(", ")
            ),
            None => "its processes couldn't be listed, and a running process writes its in-memory copy back over the file, so the app was stopped for the write"
                .to_owned(),
        };
        match (wrote, relaunched) {
            (Err(e), Some(Ok(_))) => Err(format!("{e} ({} was stopped for the write and launched again)", store.app)),
            (Err(e), _) if stopped => Err(format!("{e} ({} was stopped for the write and stays stopped)", store.app)),
            (Err(e), _) => Err(e),
            (Ok(()), None) if !stopped => Ok(WriteResult { visible: Visibility::Now, app: AppState::Untouched, note: None }),
            (Ok(()), None) => Ok(WriteResult {
                visible: Visibility::Now,
                app: AppState::Stopped,
                note: Some(format!("{why}; it stays stopped and reads the new values when it starts")),
            }),
            (Ok(()), Some(Ok(_))) => {
                Ok(WriteResult { visible: Visibility::Now, app: AppState::Relaunched, note: Some(format!("{why}, then launched again")) })
            }
            (Ok(()), Some(Err(e))) => Ok(WriteResult {
                visible: Visibility::Now,
                app: AppState::Stopped,
                note: Some(format!("{why}; launching it again failed ({e}), so it reads the new values when it next starts")),
            }),
        }
    }

    fn watch(&mut self, device: &str, app: &str, store: Option<&Store>, sink: Sink) -> Result<(), String> {
        let feed = Feed::start(self.adb(device)?, app, store, self.poll)?;
        std::thread::Builder::new()
            .name("simee-prefs-android".into())
            .spawn(move || feed.run(&sink))
            .map(|_| ())
            .map_err(|e| format!("can't start a preferences feed: {e}"))
    }
}

/// One feed's state, owned by its thread.
struct Feed {
    adb: Adb,
    app: String,
    only: Option<Store>,
    shell: DataShell,
    seen: BTreeMap<String, (Store, Seen)>,
    values: BTreeMap<String, Entries>,
    /// Stores the last poll didn't find: removed only once the next one doesn't either, since a
    /// write in progress can hide a store from one poll.
    missing: std::collections::BTreeSet<String>,
    poll: Duration,
}

impl Feed {
    /// A feed of `app`'s stores (only `only`, when given), from their state now: a change made
    /// after this returns is in the feed.
    fn start(adb: Adb, app: &str, only: Option<&Store>, poll: Duration) -> Result<Feed, String> {
        let mut shell = adb.data_shell(app, ALLOW)?;
        let seen = snapshot(&mut shell, app, only)?;
        let mut values = BTreeMap::new();
        for (path, (store, _)) in &seen {
            // A store that doesn't parse now starts empty; its keys come as additions once it does.
            values.insert(path.clone(), load(&mut shell, store).ok().flatten().unwrap_or_default());
        }
        Ok(Feed { adb, app: app.to_owned(), only: only.cloned(), shell, seen, values, missing: Default::default(), poll })
    }

    /// Polls until the feed ends or the device's shell can't be opened again; returning drops the
    /// sink, which ends the feed.
    fn run(mut self, sink: &Sink) {
        let mut reopened = false;
        while sink.is_open() {
            std::thread::sleep(self.poll);
            if !sink.is_open() {
                return;
            }
            match self.tick(sink) {
                Ok(true) => reopened = false,
                Ok(false) => return,
                // One new shell (adbd restarted, the shell timed out); a second failure in a row
                // is a device that has gone.
                Err(_) if !reopened => match self.adb.data_shell(&self.app, ALLOW) {
                    Ok(shell) => {
                        self.shell = shell;
                        reopened = true;
                    }
                    Err(_) => return,
                },
                Err(_) => return,
            }
        }
    }

    /// One poll: the changes since the last, sent. `Ok(false)`: the feed ended.
    fn tick(&mut self, sink: &Sink) -> Result<bool, String> {
        let mut now = snapshot(&mut self.shell, &self.app, self.only.as_ref())?;
        // Back (or never gone): not a removal.
        self.missing.retain(|path| !now.contains_key(path));
        let paths: Vec<String> =
            self.seen.keys().chain(now.keys()).cloned().collect::<std::collections::BTreeSet<_>>().into_iter().collect();
        for path in paths {
            let (old, new) = (self.seen.get(&path).cloned(), now.get(&path).cloned());
            if old.as_ref().map(|(_, s)| s) == new.as_ref().map(|(_, s)| s) {
                continue;
            }
            let Some(store) = new.as_ref().or(old.as_ref()).map(|(store, _)| store.clone()) else { continue };
            let after = if new.is_some() {
                match load(&mut self.shell, &store) {
                    Ok(Some(entries)) => entries,
                    // Caught mid-write (it doesn't parse, or it went between the checksum and the
                    // read): try again next poll, as if it hadn't changed yet.
                    Ok(None) | Err(_) => {
                        match old {
                            Some(o) => now.insert(path.clone(), o),
                            None => now.remove(&path),
                        };
                        continue;
                    }
                }
            } else if self.missing.insert(path.clone()) {
                // Not found once: a write may be renaming it. Gone only if the next poll agrees.
                if let Some(o) = old {
                    now.insert(path.clone(), o);
                }
                continue;
            } else {
                self.missing.remove(&path);
                Entries::new()
            };
            let before = self.values.get(&path).cloned().unwrap_or_default();
            for change in changes(&store, &before, &after, Date::now()) {
                if !sink.send(change) {
                    return Ok(false);
                }
            }
            if new.is_some() {
                self.values.insert(path, after);
            } else {
                self.values.remove(&path);
            }
        }
        self.seen = now;
        Ok(true)
    }
}

#[cfg(all(test, unix))]
pub(super) mod tests;
