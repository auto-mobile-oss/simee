//! Tracks a client adds to a recording (#6296): `record_track_append` while it records and
//! `recording_track_import` after it stopped. The rows and their rules are
//! [`sim_recording::recording::client`]'s; this is the files, the manifest and the retries.
//!
//! **Appending** runs in the device's recorder owner, one call at a time for a recording, and
//! under `manifest.lock`: there the recording is still `recording`, so rows never land in a file
//! that a stop has begun to close, on either path of `record_start`. A call's rows are written
//! whole before the lock goes. A write that fails is cut off again under the same lock, so whoever
//! looks at a listed track under the lock sees whole calls, and the length it sees only grows.
//!
//! **Counts.** The manifest is rewritten for a track's first rows, for a new label or color, and
//! at most every [`COUNT_EVERY`] for the count, and by an append only: after a burst the file is
//! behind until the next one. A reader of a running recording through the API gets the true count,
//! from the take's own ([`Live::counts`]) or the file ([`recount`]), which a stop and a recording
//! whose process died take theirs from too.
//!
//! **Retries.** The answers to the last batches outlive the take, for [`KEPT`] recordings of this
//! process: a client whose answer was lost may only ask again after the stop. No other process
//! knows them.
//!
//! **Importing** writes the track beside its place, under a hidden name, and moves it there under
//! the lock. [`sweep`] removes what a crash left of one: it is an hour old and nobody holds its lock.
//!
//! **A field twice.** Whoever parses a call keeps one of two `secret` lists before these methods see
//! it, so each place that parses one asks [`check_once`] of the text.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, BufRead as _, Read as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use sim_recording::recording::client::{self, Batch, Batches, Checked, Ledger, Place, Stamps, Timeline};
use sim_recording::recording::files::withdraw;
use sim_recording::recording::track::{TrackWriter, index_path};
use sim_recording::recording::{ClientTrack, Manifest, RecordingStore, State};

use super::{Recorders, need_id};
use crate::params::{need_str, opt_bool, str_param};

pub(super) const APPEND: &str = "record_track_append";
pub(super) const IMPORT: &str = "recording_track_import";

/// How far behind a running track's count in the manifest may be.
const COUNT_EVERY: Duration = Duration::from_secs(5);
/// How many ended recordings' batches are remembered.
pub(super) const KEPT: usize = 16;
/// A work file younger than this may be one whose import hasn't taken its lock yet.
const LEFT_AFTER: Duration = Duration::from_secs(3600);
/// The lock [`RecordingStore::update`] holds while it rewrites a manifest.
const LOCK: &str = "manifest.lock";

/// The two methods as the method table takes them: name, parameters, help.
pub const CLIENT_TRACK_METHODS: [(&str, &str, &str); 2] = [
    (
        APPEND,
        "id, track, rows, label?, color?, batch?",
        "Add rows of your own (an agent's transcript and tool calls, a test's steps, an app's log) to a running recording, as the track \
         `track` (1 to 32 lowercase letters, digits, `_` and `-`), made by its first rows; label (at most 80 characters) and color \
         (`#rrggbb`) are how a player shows it, and an empty one clears it. Each of `rows` is an object with a `kind`: point {title, \
         body?}; span {title, d_ns or open: true, id?, parent?, body?, ok?}; text {role, body, title?}; call {title, args?, result?, \
         error?, ok?, d_ns or open: true, id?, parent?, body?}; log {level: trace, debug, info, warn, error or fatal, body, source?}; \
         end {id, ok?, result?, error?}, which closes the span or call sent with `open: true` and that id. Any of them takes `data` (any \
         JSON), `t_ns` (nanoseconds from the recording's start; now without it) and `secret`, a list of JSON pointers into the row \
         (`/args/password`), in one list: the values there are never written, only the pointers are. What isn't marked is stored as sent. A \
         call that names a field twice in one object is refused, since one of two `secret` lists would be lost. Rows are \
         stored in time order: one up to 2 s older than the track's last is written at that one's time with its own in `at`, and an older \
         one is refused, so send a long span when it starts, with `open: true`. All rows are written or none. batch is an id of your \
         own for the call: sent again with the same rows, label and color (after a lost answer) it is answered as before with \
         `repeated: true` and nothing is written, and with others it is refused; each track remembers its last 64. After the recording stopped only the process that \
         recorded it still answers one, while it runs; any other says the recording isn't running. At most 16 tracks, 1000 rows and 1 MiB a call, 16 KiB \
         a row, 16 levels of nesting, 100000 rows and 64 MiB a track. The always-on ring takes no client tracks. Returns {id, track, \
         written, moved, redacted_fields, count, bytes, repeated, warning?}",
    ),
    (
        IMPORT,
        "id, track, rows? | path?, clock?(recording|unix_ms), label?, color?, replace?",
        "Add a whole track of your own rows to a finished recording `id`: `rows` as record_track_append takes them (at most 1000 and 1 MiB), or \
         `path`, a file on this host with one row a line as JSON (at most 64 MiB; not offered over MCP), one of the two. Every row needs its time: `t_ns` from the recording's \
         start, or with clock `unix_ms` the wall time `t_ms` (and a length `d_ms`), placed by the recording's own clock readings. Rows may \
         come in any order. One before the recording's start is refused, and then nothing is written. One up to 1 s after its end is \
         written at the end with its own time in `at` and counted in moved; a later one is left out and counted in skipped. When the \
         host's clock was set back during the recording, a wall time that happened twice is taken as the later one, and ambiguous \
         counts those rows; one the clock jumped over (the host slept, or its clock was set forward) is placed at the recording's next clock \
         reading, and jumped counts those. A track of that name \
         is refused unless replace is true, which overwrites its rows for good (over MCP a person confirms that), except the same rows again, which change nothing (`unchanged: true`). Limits, label, color and `secret` as in \
         record_track_append; the file at path is left as it is, secrets included. Returns {id, track, written, moved, skipped, ambiguous, \
         jumped, redacted_fields, count, bytes, replaced, unchanged}",
    ),
];

/// Refuses the text `json` of a call of `method`, before it is parsed, when an object in it names a
/// field twice ([`client::names_twice`]). It reads the text once more, for these two methods only.
pub fn check_once(method: &str, json: &[u8]) -> Result<(), String> {
    if (method == APPEND || method == IMPORT) && client::names_twice(json) {
        return Err("`rows` must be sent with each field of an object once: an object of this call has one twice (or nests too deep to \
                    tell), so one of two `secret` lists would be lost. Nothing was written"
            .into());
    }
    Ok(())
}

/// A track's label and color.
type Look = (Option<String>, Option<String>);

/// One client track of a running take.
#[derive(Default)]
struct Track {
    ledger: Ledger,
    /// Values taken out so far.
    redacted: u64,
    writer: Option<TrackWriter>,
    batches: Batches,
    /// The label and color the manifest has, once it names the track.
    listed: Option<Look>,
    /// When the manifest last got the count.
    counted: Option<Instant>,
    /// The file may hold more than the ledger says: a failed write that couldn't be cut off yet.
    torn: bool,
    /// Tests: the next write puts these bytes in the file and fails.
    #[cfg(test)]
    fail: Option<Vec<u8>>,
}

impl Track {
    /// Writes and flushes `batch` at the end of `file`, or leaves the file as it was.
    fn write(&mut self, file: &Path, batch: &Batch) -> Result<(), String> {
        if self.torn {
            self.cut_back(file);
        }
        if self.torn {
            return Err("the rows weren't written: what an earlier failed write left can't be removed yet".into());
        }
        let written = self.try_write(file, batch);
        written.map_err(|e| {
            self.cut_back(file);
            format!("the rows weren't written: {e}")
        })
    }

    fn try_write(&mut self, file: &Path, batch: &Batch) -> io::Result<()> {
        let writer = match &mut self.writer {
            Some(w) => w,
            none => none.insert(TrackWriter::open(file)?),
        };
        #[cfg(test)]
        if let Some(part) = self.fail.take() {
            io::Write::write_all(&mut fs::OpenOptions::new().append(true).open(file)?, &part)?;
            return Err(io::ErrorKind::StorageFull.into());
        }
        for (t, line) in &batch.lines {
            writer.append(*t, line)?;
        }
        writer.flush()
    }

    /// Takes the file back to what the ledger says; opening it again repairs the index.
    fn cut_back(&mut self, file: &Path) {
        // Its drop may still write what it had buffered, so it goes first.
        self.writer = None;
        let cut = if self.ledger.bytes == 0 {
            remove_track(file)
        } else {
            fs::OpenOptions::new().write(true).open(file).and_then(|f| f.set_len(self.ledger.bytes))
        };
        self.torn = cut.is_err();
    }
}

/// Removes a track file and its index, where they are.
fn remove_track(file: &Path) -> io::Result<()> {
    remove_file_if_there(&index_path(file)).and(remove_file_if_there(file))
}

type Tracks = Arc<Mutex<BTreeMap<String, Track>>>;

/// The client tracks of this process's takes, by recording id: the running ones, and the last
/// [`KEPT`] that ended, for their batches.
#[derive(Default)]
pub(super) struct Live {
    tracks: Mutex<BTreeMap<String, Tracks>>,
    /// The device of each recording rows were sent to, so that a call needn't look through all of them.
    homes: Mutex<HashMap<String, String>>,
}

impl Live {
    fn map(&self) -> MutexGuard<'_, BTreeMap<String, Tracks>> {
        self.tracks.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn of(&self, id: &str) -> Tracks {
        self.map().entry(id.to_owned()).or_default().clone()
    }

    /// Puts what this process has written to the running recording `id` in the client tracks of `m`;
    /// `false`, with `m` as it was, when it didn't write all of them.
    pub(super) fn counts(&self, id: &str, m: &mut Manifest) -> bool {
        let Some(tracks) = self.map().get(id).cloned() else { return false };
        let tracks = tracks.lock().unwrap_or_else(|p| p.into_inner());
        if !m.tracks.client.iter().all(|t| tracks.contains_key(&t.name)) {
            return false;
        }
        for t in &mut m.tracks.client {
            if let Some(own) = tracks.get(&t.name) {
                (t.count, t.redacted_fields) = (own.ledger.rows, own.redacted);
            }
        }
        true
    }

    /// Closes the files of the recordings `running` says no to, and forgets all but the last [`KEPT`] of them.
    pub(super) fn keep(&self, running: impl Fn(&str) -> bool) {
        let mut map = self.map();
        // Ids sort by the time their recordings began.
        let ended: Vec<String> = map.keys().filter(|id| !running(id)).cloned().collect();
        for id in &ended {
            // One that is held is being written: the next call closes it.
            if let Some(mut tracks) = map.get(id).and_then(|t| t.try_lock().ok()) {
                tracks.values_mut().for_each(|t| t.writer = None);
            }
        }
        for id in &ended[..ended.len().saturating_sub(KEPT)] {
            map.remove(id);
        }
    }

    /// The device whose recording `id` is.
    pub(super) fn device(&self, store: &RecordingStore, id: &str) -> Option<String> {
        let mut homes = self.homes.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(device) = homes.get(id)
            && store.dir(device, id).is_ok_and(|d| d.join(LOCK).is_file())
        {
            return Some(device.clone());
        }
        homes.remove(id);
        let device = store.locate(id).ok().flatten()?;
        if homes.len() >= 64 {
            homes.clear();
        }
        homes.insert(id.to_owned(), device.clone());
        Some(device)
    }

    /// Tests: the track's next write leaves `part` in its file and fails.
    #[cfg(test)]
    pub(super) fn fail_after(&self, id: &str, track: &str, part: &[u8]) {
        let tracks = self.of(id);
        let mut tracks = tracks.lock().unwrap_or_else(|p| p.into_inner());
        tracks.entry(track.to_owned()).or_default().fail = Some(part.to_vec());
    }

    /// Tests: an earlier write left `part` in the track's file and couldn't be cut off.
    #[cfg(test)]
    pub(super) fn tear(&self, id: &str, file: &Path, track: &str, part: &[u8]) {
        let tracks = self.of(id);
        let mut tracks = tracks.lock().unwrap_or_else(|p| p.into_inner());
        let left = fs::OpenOptions::new().append(true).open(file).and_then(|mut f| io::Write::write_all(&mut f, part));
        tracks.entry(track.to_owned()).or_default().torn = left.is_ok();
    }

    /// Tests: the recordings kept, and how many of their files are open.
    #[cfg(test)]
    pub(super) fn len(&self) -> (usize, usize) {
        let map = self.map();
        let open = |t: &Tracks| t.lock().unwrap_or_else(|p| p.into_inner()).values().filter(|t| t.writer.is_some()).count();
        (map.len(), map.values().map(open).sum())
    }
}

/// `manifest.lock`, held to look at a manifest that isn't rewritten.
struct Held(fs::File);

impl Held {
    /// A recording that was deleted is `NotFound`: the lock isn't made.
    fn of(recording: &Path) -> io::Result<Held> {
        let file = fs::OpenOptions::new().read(true).write(true).open(recording.join(LOCK))?;
        file.lock()?;
        Ok(Held(file))
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // Said, not left to the close: a child forked meanwhile holds a copy until it execs.
        let _ = self.0.unlock();
    }
}

/// Puts what the files of the client tracks hold in their entries of `m`, the manifest of the
/// recording at `dir`: rows, and values taken out. The time of the last row of all.
pub(super) fn recount(dir: &Path, m: &mut Manifest) -> u64 {
    #[derive(serde::Deserialize)]
    struct Row {
        t: u64,
        #[serde(default)]
        redacted: Vec<serde::de::IgnoredAny>,
    }
    let mut last = 0;
    for track in &mut m.tracks.client {
        let Ok((file, _)) = super::attach::open_plain(&dir.join(&track.file)) else { continue };
        let mut lines = io::BufReader::with_capacity(64 << 10, file.take(2 * client::MAX_TRACK_BYTES));
        let (mut line, mut rows, mut redacted) = (Vec::new(), 0, 0);
        // A torn last line is no row.
        while lines.read_until(b'\n', &mut line).is_ok() && line.ends_with(b"\n") {
            if let Ok(row) = serde_json::from_slice::<Row>(&line) {
                rows += 1;
                redacted += row.redacted.len() as u64;
                last = last.max(row.t);
            }
            line.clear();
        }
        (track.count, track.redacted_fields) = (rows, redacted);
    }
    last
}

/// Removes the work files that an import cut short by a crash left in the recording at `dir`. One
/// that still runs, however long (the host may have slept), holds its files' lock.
pub(super) fn sweep(dir: &Path) {
    let client = dir.join("client");
    if !fs::symlink_metadata(&client).is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(rd) = fs::read_dir(&client) else { return };
    for e in rd.filter_map(|e| e.ok()) {
        let path = e.path();
        let ours = e.file_name().to_str().is_some_and(|n| n.starts_with('.') && [".jsonl", ".idx", ".lock"].iter().any(|x| n.ends_with(x)));
        let old = |m: fs::Metadata| {
            m.is_file() && m.modified().is_ok_and(|at| SystemTime::now().duration_since(at).is_ok_and(|d| d >= LEFT_AFTER))
        };
        if ours && e.metadata().is_ok_and(old) && !is_held(&path.with_extension("lock")) {
            let _ = fs::remove_file(path);
        }
    }
}

/// Whether someone holds the lock at `path`.
fn is_held(path: &Path) -> bool {
    let Ok(lock) = fs::OpenOptions::new().read(true).write(true).open(path) else { return false };
    match lock.try_lock() {
        Ok(()) => {
            let _ = lock.unlock();
            false
        }
        Err(_) => true,
    }
}

/// What both methods say of the track itself.
pub(super) struct Named {
    name: String,
    /// `Some(None)` clears it.
    label: Option<Option<String>>,
    color: Option<Option<String>>,
}

impl Named {
    pub(super) fn parse(p: &Value) -> Result<Named, String> {
        let name = need_str(p, "track")?;
        client::check_name(name)?;
        Ok(Named {
            name: name.to_owned(),
            label: text(p, "label")?.map(client::check_label).transpose()?,
            color: text(p, "color")?.map(client::check_color).transpose()?,
        })
    }

    /// Whether the track looks as this call asks already.
    fn is(&self, (label, color): &Look) -> bool {
        self.label.as_ref().is_none_or(|l| l == label) && self.color.as_ref().is_none_or(|c| c == color)
    }

    /// The manifest's entry for the track, made when there is none, with the label and color given.
    fn entry<'m>(&self, m: &'m mut Manifest) -> Result<&'m mut ClientTrack, String> {
        let at = match m.tracks.client.iter().position(|t| t.name == self.name) {
            Some(i) => i,
            None if m.tracks.client.len() >= client::MAX_TRACKS => {
                return Err(format!("a recording has at most {} client tracks", client::MAX_TRACKS));
            }
            None => {
                m.tracks.client.push(ClientTrack { name: self.name.clone(), file: client::file(&self.name), ..ClientTrack::default() });
                m.tracks.client.len() - 1
            }
        };
        let entry = m.tracks.client.get_mut(at).ok_or("no entry for the track")?;
        if let Some(label) = &self.label {
            entry.label.clone_from(label);
        }
        if let Some(color) = &self.color {
            entry.color.clone_from(color);
        }
        Ok(entry)
    }
}

/// `key` when it is text; anything else but `null` is refused.
fn text<'a>(p: &'a Value, key: &str) -> Result<Option<&'a str>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(format!("`{key}` is text")),
    }
}

/// The parameter `rows` as given.
fn rows_param(p: &Value) -> Result<&[Value], String> {
    match p.get("rows") {
        None | Some(Value::Null) => Err("missing parameter `rows`: a list of rows, each an object with a `kind`".into()),
        Some(rows) => Ok(rows.as_array().ok_or("`rows` must be a list of rows, each an object with a `kind`")?),
    }
}

/// A call's rows checked, and their fingerprint.
fn check_rows(rows: &[Value], stamps: Stamps) -> Result<(Vec<Checked>, u64), String> {
    if rows.is_empty() || rows.len() > client::MAX_CALL_ROWS {
        return Err(format!("`rows` has 1 to {} rows a call, not {}", client::MAX_CALL_ROWS, rows.len()));
    }
    let (bytes, print) = client::measure(rows);
    if bytes > client::MAX_CALL_BYTES {
        return Err(format!("`rows` takes {bytes} bytes, and a call has at most {}", client::MAX_CALL_BYTES));
    }
    let checked = rows.iter().enumerate().map(|(i, r)| client::check(r, stamps, Place::Rows(i))).collect::<Result<_, _>>()?;
    Ok((checked, print))
}

/// Makes the `client/` of a recording that is there, and refuses one that leads elsewhere.
pub(super) fn client_dir(recording: &Path) -> Result<PathBuf, String> {
    let dir = recording.join("client");
    // Not its parents: a recording deleted meanwhile stays deleted.
    match fs::create_dir(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(format!("client: {e}")),
        _ => {}
    }
    if !fs::symlink_metadata(&dir).map_err(|e| format!("client: {e}"))?.is_dir() {
        return Err("the recording's `client` isn't a directory".into());
    }
    sim_core::perf::private_dir(&dir).map_err(|e| format!("client: {e}"))?;
    Ok(dir)
}

/// The recording clock's now, in nanoseconds from the take's start.
type Now = Box<dyn Fn() -> u64>;

impl Recorders {
    /// The device, directory and clock of a take of this process.
    fn running_take(&self, id: &str) -> Option<(String, PathBuf, Now)> {
        if let Some(take) = self.take(id) {
            return Some((take.device.clone(), take.dir.clone(), Box::new(move || take.now_ns())));
        }
        let take = self.stock_take(id)?;
        Some((take.device.clone(), take.dir.clone(), Box::new(move || take.now_ns())))
    }

    /// `record_track_append {id, track, rows, label?, color?, batch?}`.
    pub(super) fn track_append(&self, p: &Value) -> Result<Value, String> {
        let named = Named::parse(p)?;
        let rows = rows_param(p)?;
        let id = need_id(p)?;
        let batch = text(p, "batch")?;
        batch.map_or(Ok(()), client::check_batch)?;
        let (rows, print) = check_rows(rows, Stamps::Recording)?;
        // A batch is its rows, label and color.
        let print = client::measure(&[json!([print, format!("{:?}{:?}", named.label, named.color)])]).1;
        let running = self.running_take(id);
        if running.is_none() {
            // One that was deleted has no batches either.
            self.read(id)?;
        }
        let tracks = self.client_tracks.of(id);
        // Held to the end: two clients of one recording take turns, and a repeated batch waits for the first.
        let mut tracks = tracks.lock().unwrap_or_else(|p| p.into_inner());
        if let (Some(batch), Some(track)) = (batch, tracks.get(&named.name))
            && let Some(answer) = track.batches.seen(batch, print)?
        {
            let mut answer = answer.clone();
            answer["repeated"] = json!(true);
            return Ok(answer);
        }
        let (device, dir, now_ns) = running.ok_or_else(|| {
            format!("recording `{id}` isn't running (the always-on ring takes no client tracks): `{IMPORT}` adds rows to one that ended")
        })?;
        let mut track = tracks.remove(&named.name).unwrap_or_default();
        let to = Running { store: &self.store, device: &device, id, dir: &dir, now_ns };
        let answer = to.append(&mut track, &named, rows).map(|(placed, warning)| {
            let mut answer = json!({
                "id": id,
                "track": named.name,
                "written": placed.lines.len(),
                "moved": placed.moved,
                "redacted_fields": placed.redacted,
                "count": placed.after.rows,
                "bytes": placed.after.bytes,
                "repeated": false,
            });
            if let Some(w) = warning {
                answer["warning"] = json!(w);
            }
            track.redacted += placed.redacted;
            track.ledger = placed.after;
            if let Some(batch) = batch {
                track.batches.note(batch, print, answer.clone());
            }
            to.count(&mut track, &named.name);
            answer
        });
        // A track that never got a row isn't one, unless it left something behind.
        if track.ledger.rows > 0 || track.torn {
            tracks.insert(named.name, track);
        }
        answer
    }

    /// `recording_track_import {id, track, rows | path, clock?, label?, color?, replace?}`.
    pub(super) fn track_import(&self, p: &Value) -> Result<Value, String> {
        let named = Named::parse(p)?;
        let id = need_id(p)?;
        let stamps = Stamps::parse(text(p, "clock")?)?;
        let replace = opt_bool(p, "replace")?.unwrap_or(false);
        let given = |key: &str| p.get(key).is_some_and(|v| !v.is_null());
        if given("rows") == given("path") {
            return Err("give `rows` or `path` (a file on this host with one row a line), one of them".into());
        }
        let (device, manifest) = self.read(id)?;
        if manifest.state.is_live() {
            return Err(still_live(id));
        }
        let on = Timeline { map: manifest.clock.map(), origin_mono_ns: manifest.clock.origin_mono_ns, end_ns: end_of(&manifest) };
        let batch = if given("path") {
            let path = str_param(p, "path").ok_or("`path` is text")?;
            client::arrange(client::check_lines(&read_file(Path::new(path))?, stamps), stamps, &on)?
        } else {
            client::arrange(check_rows(rows_param(p)?, stamps)?.0.into_iter().map(Ok), stamps, &on)?
        };
        if batch.lines.is_empty() && batch.skipped > 0 {
            return Err(format!("all {} rows are after the recording's end ({} ns from its start)", batch.skipped, on.end_ns));
        }
        if batch.lines.is_empty() {
            return Err("there are no rows to import".into());
        }
        import(&self.store, &device, id, &named, &batch, replace)
    }
}

/// A running take's recording, for the rows of one call.
struct Running<'a> {
    store: &'a RecordingStore,
    device: &'a str,
    id: &'a str,
    dir: &'a Path,
    now_ns: Now,
}

impl Running<'_> {
    fn recording(&self, m: &Manifest) -> Result<(), String> {
        if m.state == State::Recording {
            return Ok(());
        }
        Err(format!("recording `{}` has stopped ({:?}): `{IMPORT}` adds rows to it", self.id, m.state))
    }

    /// Puts `rows` in order and in `track`'s file. The caller holds `manifest.lock`: the clock is
    /// read under it, so that it is never behind a row already written.
    fn write(&self, track: &mut Track, named: &Named, rows: Vec<Checked>) -> Result<Batch, String> {
        let file = client_dir(self.dir)?.join(format!("{}.jsonl", named.name));
        let placed = track.ledger.place(rows, i64::try_from((self.now_ns)()).unwrap_or(i64::MAX))?;
        if track.torn {
            // Rows that are about to be cut off may have been listed, and copied, meanwhile.
            withdraw(self.dir, &client::file(&named.name)).map_err(|e| format!("the rows weren't written: files.jsonl: {e}"))?;
        }
        track.write(&file, &placed)?;
        Ok(placed)
    }

    /// Writes one call's rows, and the manifest where it doesn't name the track as this call does;
    /// with a warning when only the manifest failed.
    fn append(&self, track: &mut Track, named: &Named, rows: Vec<Checked>) -> Result<(Batch, Option<String>), String> {
        let unwritten = |e: io::Error| format!("the rows weren't written: manifest: {e}");
        if track.listed.as_ref().is_some_and(|look| named.is(look)) {
            let _held = Held::of(self.dir).map_err(unwritten)?;
            self.recording(&self.store.open_held(self.device, self.id).map_err(unwritten)?.manifest)?;
            return Ok((self.write(track, named, rows)?, None));
        }
        let mut written = None;
        let updated = self.store.update(self.device, self.id, |m| -> Result<Look, String> {
            self.recording(m)?;
            let mut changed = m.clone();
            let entry = named.entry(&mut changed)?;
            let placed = self.write(track, named, rows)?;
            entry.count = placed.after.rows;
            entry.redacted_fields = track.redacted + placed.redacted;
            let look = (entry.label.clone(), entry.color.clone());
            *m = changed;
            written = Some(placed);
            Ok(look)
        });
        match (updated, written) {
            (Ok(Err(why)), _) => Err(why),
            (Ok(Ok(look)), Some(placed)) => {
                (track.listed, track.counted) = (Some(look), Some(Instant::now()));
                Ok((placed, None))
            }
            (Err(e), Some(placed)) if track.listed.is_some() => {
                Ok((placed, Some(format!("the rows were written, but not the track's label and color: {e}"))))
            }
            // Nothing names the new file: it goes, and the call can be made again.
            (Err(e), Some(_)) => {
                track.cut_back(&self.dir.join(client::file(&named.name)));
                Err(unwritten(e))
            }
            (Err(e), None) => Err(unwritten(e)),
            (Ok(Ok(_)), None) => Err("the rows weren't written".into()),
        }
    }

    /// Brings the manifest's count up to date now and then. A failure is made up for later: the file has the true one.
    fn count(&self, track: &mut Track, name: &str) {
        if track.counted.is_some_and(|at| at.elapsed() < COUNT_EVERY) {
            return;
        }
        track.counted = Some(Instant::now());
        let _ = self.store.update(self.device, self.id, |m| {
            let recording = m.state == State::Recording;
            if let Some(entry) = m.tracks.client.iter_mut().find(|t| recording && t.name == name) {
                (entry.count, entry.redacted_fields) = (track.ledger.rows, track.redacted);
            }
        });
    }
}

fn still_live(id: &str) -> String {
    format!("recording `{id}` is still running: add rows with `{APPEND}`, or stop it first")
}

/// Where a finished recording ends on its own clock: rows may come after the last frame, up to the
/// clock reading its stop took, or the last row a crash let through ([`Recorders::recover_one`]).
pub(super) fn end_of(m: &Manifest) -> u64 {
    let read = m.clock.snapshots.iter().map(|s| s.mono_ns.saturating_sub(m.clock.origin_mono_ns)).max();
    m.span.t1_ns.max(read.unwrap_or(0))
}

/// The bytes of a regular file, at most a track's worth.
fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    let shown = path.display();
    // Before the open, which a pipe would block.
    if !fs::symlink_metadata(path).map_err(|e| format!("{shown}: {e}"))?.is_file() {
        return Err(format!("{shown}: `path` is a regular file, not a directory, a link or a device"));
    }
    let (file, _) = super::attach::open_plain(path)?;
    let mut bytes = Vec::new();
    file.take(client::MAX_TRACK_BYTES + 1).read_to_end(&mut bytes).map_err(|e| format!("{shown}: {e}"))?;
    if bytes.len() as u64 > client::MAX_TRACK_BYTES {
        return Err(format!("{shown} is over the {} MiB a track holds", client::MAX_TRACK_BYTES >> 20));
    }
    Ok(bytes)
}

/// A track being built under a hidden name, removed unless it was moved into place. Its lock, a file
/// of its own beside it (Windows lets nobody write a locked file), keeps [`sweep`] away.
pub(super) struct Part {
    pub(super) file: PathBuf,
    lock: Option<fs::File>,
}

impl Part {
    pub(super) fn new(client: &Path) -> io::Result<Part> {
        let file = client.join(format!(".{}.jsonl", sim_core::entropy::hex(6)?));
        let lock = sim_core::perf::private_file().write(true).create_new(true).open(file.with_extension("lock"))?;
        let part = Part { file, lock: Some(lock) };
        part.lock.as_ref().map_or(Ok(()), fs::File::lock)?;
        Ok(part)
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        let _ = remove_track(&self.file);
        if let Some(lock) = self.lock.take() {
            let _ = lock.unlock();
        }
        let _ = fs::remove_file(self.file.with_extension("lock"));
    }
}

/// Puts `batch` in the recording as the track `named`: built outside the lock, moved under it.
pub(super) fn import(store: &RecordingStore, device: &str, id: &str, named: &Named, batch: &Batch, replace: bool) -> Result<Value, String> {
    let recording = store.dir(device, id).map_err(|e| e.to_string())?;
    let dir = client_dir(&recording)?;
    sweep(&recording);
    let part = Part::new(&dir).map_err(|e| format!("the rows weren't written: {e}"))?;
    (|| {
        let mut writer = TrackWriter::open(&part.file)?;
        batch.lines.iter().try_for_each(|(t, line)| writer.append(*t, line))?;
        writer.flush()
    })()
    .map_err(|e| format!("the rows weren't written: {e}"))?;
    let dest = dir.join(format!("{}.jsonl", named.name));
    // Whether a track of that name was there, once this one is in its place.
    let mut placed = None;
    // Whether the old rows lost their seal, also when they are still there.
    let mut withdrawn = false;
    let updated = store.update(device, id, |m| -> Result<(bool, bool), String> {
        if m.state.is_live() {
            return Err(still_live(id));
        }
        let old = m.tracks.client.iter().find(|t| t.name == named.name).cloned();
        if let Some(old) = old.as_ref().filter(|_| !replace) {
            // The same import again, whose answer was lost.
            if named.is(&(old.label.clone(), old.color.clone())) && same_bytes(&part.file, &dest).unwrap_or(false) {
                return Ok((false, true));
            }
            return Err(format!("this recording has a track `{}` already: `replace: true` puts these rows in its place", named.name));
        }
        let mut changed = m.clone();
        let entry = named.entry(&mut changed)?;
        entry.count = batch.after.rows;
        entry.redacted_fields = batch.redacted;
        if fs::symlink_metadata(&dest).is_ok() {
            // Whoever copied the old rows is told that these are others.
            withdraw(&recording, &client::file(&named.name)).map_err(|e| format!("files.jsonl: {e}"))?;
            withdrawn = true;
        }
        // The old index goes first: a reader does without one, but not with another track's.
        remove_file_if_there(&index_path(&dest))
            .and_then(|()| fs::rename(&part.file, &dest))
            .map_err(|e| format!("client/{}.jsonl: {e}", named.name))?;
        let _ = fs::rename(index_path(&part.file), index_path(&dest));
        *m = changed;
        placed = Some(old.is_some());
        Ok((old.is_some(), false))
    });
    if placed.is_some() || withdrawn {
        crate::files::settle_soon(store, device, id);
    }
    let (replaced, unchanged) = match updated {
        Ok(done) => done?,
        Err(e) => {
            if e.kind() == io::ErrorKind::NotFound {
                // Deleted while the rows were written, which may have made its folder again. Only empty ones go.
                drop(part);
                let _ = fs::remove_dir(&dir).and_then(|()| fs::remove_dir(&recording));
            }
            return Err(match placed {
                Some(true) => format!("the track's rows were replaced, but not its entry in the manifest ({e}): import them again"),
                Some(false) => {
                    let _ = remove_track(&dest);
                    format!("the rows weren't written: manifest: {e}")
                }
                None => format!("the rows weren't written: manifest: {e}"),
            });
        }
    };
    Ok(json!({
        "id": id,
        "track": named.name,
        "written": if unchanged { 0 } else { batch.lines.len() },
        "moved": batch.moved,
        "skipped": batch.skipped,
        "ambiguous": batch.ambiguous,
        "jumped": batch.jumped,
        "redacted_fields": batch.redacted,
        "count": batch.after.rows,
        "bytes": batch.after.bytes,
        "replaced": replaced,
        "unchanged": unchanged,
    }))
}

fn remove_file_if_there(path: &Path) -> io::Result<()> {
    fs::remove_file(path).or_else(|e| if e.kind() == io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
}

fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    if fs::metadata(a)?.len() != fs::symlink_metadata(b)?.len() {
        return Ok(false);
    }
    let (mut a, mut b) = (io::BufReader::new(fs::File::open(a)?), io::BufReader::new(fs::File::open(b)?));
    let (mut x, mut y) = (vec![0; 64 << 10], vec![0; 64 << 10]);
    loop {
        let n = a.read(&mut x)?;
        b.read_exact(&mut y[..n])?;
        if n == 0 || x[..n] != y[..n] {
            return Ok(n == 0);
        }
    }
}
