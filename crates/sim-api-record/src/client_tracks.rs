//! Tracks a client adds to a recording (#6296): `record_track_append` while it records and
//! `recording_track_import` after it stopped. The rows and their rules are
//! [`sim_recording::recording::client`]'s; this is the files, the manifest and the retries.
//!
//! **Appending** runs in the device's recorder owner, one call at a time for a recording, and
//! inside [`RecordingStore::update`]: under `manifest.lock` the recording is still `recording`, so
//! rows never land in a file that a stop has begun to close, on either path of `record_start`. A
//! call's rows are flushed whole before the lock goes. A write that fails is cut off again under
//! the same lock, so whoever looks at a listed track under the lock sees whole calls, and the
//! length it sees only grows.
//!
//! **Importing** writes the track beside its place, under a hidden name, and moves it there under
//! the lock.
//!
//! Neither method is in the method table yet; [`CLIENT_TRACK_METHODS`] is their part of it.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};
use sim_recording::recording::client::{self, Batch, Batches, Checked, Ledger, Place, Stamps, Timeline};
use sim_recording::recording::track::{TrackWriter, index_path};
use sim_recording::recording::{ClientTrack, Manifest, RecordingStore, State};

use super::{Recorders, need_id};
use crate::params::{need_str, opt_bool, str_param};

pub(super) const APPEND: &str = "record_track_append";
pub(super) const IMPORT: &str = "recording_track_import";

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
         (`/args/password`): the values there are never written, only the pointers are. What isn't marked is stored as sent. Rows are \
         stored in time order: one up to 2 s older than the track's last is written at that one's time with its own in `at`, and an older \
         one is refused, so send a long span when it starts, with `open: true`. All rows are written or none. batch is an id of your \
         own for the call: sent again with the same rows (after a lost answer) it is answered as before with `repeated: true` and \
         nothing is written; each track remembers its last 64 while it records. At most 16 tracks, 1000 rows and 1 MiB a call, 16 KiB \
         a row, 16 levels of nesting, 100000 rows and 64 MiB a track. The always-on ring takes no client tracks. Returns {id, track, \
         written, moved, redacted_fields, count, bytes, repeated}",
    ),
    (
        IMPORT,
        "id, track, rows | path, clock?, label?, color?, replace?",
        "Add a whole track of your own rows to a finished recording: `rows` as record_track_append takes them (at most 1000 and 1 MiB), or \
         `path`, a file on this host with one row a line as JSON (at most 64 MiB). Every row needs its time: `t_ns` from the recording's \
         start, or with clock `unix_ms` the wall time `t_ms` (and a length `d_ms`), placed by the recording's own clock readings. Rows may \
         come in any order; one before the recording's start or after its end is refused, and then nothing is written. A track of that name \
         is refused unless replace is true, except the same rows again, which change nothing (`unchanged: true`). Limits, label, color and `secret` as in \
         record_track_append; the file at path is left as it is, secrets included. Returns {id, track, written, redacted_fields, count, \
         bytes, replaced, unchanged}",
    ),
];

/// One client track of a running take.
#[derive(Default)]
struct Track {
    ledger: Ledger,
    /// Values taken out so far.
    redacted: u64,
    writer: Option<TrackWriter>,
    batches: Batches,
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

/// The client tracks of this process's running takes, by recording id.
#[derive(Default)]
pub(super) struct Live(Mutex<HashMap<String, Tracks>>);

impl Live {
    fn map(&self) -> MutexGuard<'_, HashMap<String, Tracks>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn of(&self, id: &str) -> Tracks {
        self.map().entry(id.to_owned()).or_default().clone()
    }

    /// Lets go of the recordings `running` says no to, and of their files.
    pub(super) fn keep(&self, running: impl Fn(&str) -> bool) {
        self.map().retain(|id, _| running(id));
    }

    /// Tests: the track's next write leaves `part` in its file and fails.
    #[cfg(test)]
    pub(super) fn fail_after(&self, id: &str, track: &str, part: &[u8]) {
        let tracks = self.of(id);
        let mut tracks = tracks.lock().unwrap_or_else(|p| p.into_inner());
        tracks.entry(track.to_owned()).or_default().fail = Some(part.to_vec());
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.map().len()
    }
}

/// What both methods say of the track itself.
struct Named {
    name: String,
    /// `Some(None)` clears it.
    label: Option<Option<String>>,
    color: Option<Option<String>>,
}

impl Named {
    fn parse(p: &Value) -> Result<Named, String> {
        let name = need_str(p, "track")?;
        client::check_name(name)?;
        Ok(Named {
            name: name.to_owned(),
            label: text(p, "label")?.map(client::check_label).transpose()?,
            color: text(p, "color")?.map(client::check_color).transpose()?,
        })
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

/// The parameter `rows` checked, and its fingerprint.
fn rows_param(p: &Value, stamps: Stamps) -> Result<(Vec<Checked>, u64), String> {
    let rows = p.get("rows").and_then(Value::as_array).ok_or("`rows` is a list of rows, each an object with a `kind`")?;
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

/// Makes the recording's `client/` and refuses one that leads elsewhere.
fn client_dir(recording: &Path) -> Result<PathBuf, String> {
    let dir = recording.join("client");
    match fs::symlink_metadata(&dir) {
        Ok(m) if !m.is_dir() => return Err("the recording's `client` isn't a directory".into()),
        _ => sim_core::perf::private_dir(&dir).map_err(|e| format!("client: {e}"))?,
    }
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
        let id = need_id(p)?;
        let named = Named::parse(p)?;
        let batch = text(p, "batch")?;
        batch.map_or(Ok(()), client::check_batch)?;
        let (rows, print) = rows_param(p, Stamps::Recording)?;
        let (device, dir, now_ns) = self.running_take(id).ok_or_else(|| {
            format!("recording `{id}` isn't running (the always-on ring takes no client tracks): `{IMPORT}` adds rows to one that ended")
        })?;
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
        let file = client_dir(&dir)?.join(format!("{}.jsonl", named.name));
        let mut track = tracks.remove(&named.name).unwrap_or_default();
        let mut written = None;
        let updated = self.store.update(&device, id, |m| -> Result<(), String> {
            if m.state != State::Recording {
                return Err(format!("recording `{id}` has stopped ({:?}): `{IMPORT}` adds rows to it", m.state));
            }
            let mut changed = m.clone();
            let listed = m.tracks.client.iter().any(|t| t.name == named.name);
            let entry = named.entry(&mut changed)?;
            // The clock is read under the lock, so that it is never behind a row already written.
            let placed = track.ledger.place(rows, i64::try_from(now_ns()).unwrap_or(i64::MAX))?;
            track.write(&file, &placed)?;
            entry.count = placed.after.rows;
            entry.redacted_fields = track.redacted + placed.redacted;
            *m = changed;
            written = Some((listed, placed));
            Ok(())
        });
        let result = match (updated, written) {
            (Ok(Err(why)), _) => Err(why),
            (Ok(Ok(())), Some((_, placed))) => Ok((placed, None)),
            // The rows are in a track the manifest names: only its count is behind, until the next call.
            (Err(e), Some((true, placed))) => Ok((placed, Some(format!("the manifest's count of this track is behind: {e}")))),
            // Nothing names the new file: it goes, and the call can be made again.
            (Err(e), Some((false, _))) => {
                track.cut_back(&file);
                Err(format!("the rows weren't written: manifest: {e}"))
            }
            (Err(e), None) => Err(format!("the rows weren't written: manifest: {e}")),
            (Ok(Ok(())), None) => Err("the rows weren't written".into()),
        };
        let answer = result.map(|(placed, warning)| {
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
        let id = need_id(p)?;
        let named = Named::parse(p)?;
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
            client::arrange(rows_param(p, stamps)?.0.into_iter().map(Ok), stamps, &on)?
        };
        if batch.lines.is_empty() {
            return Err("there are no rows to import".into());
        }
        let dir = self.store.dir(&device, id).map_err(|e| e.to_string())?;
        import(&self.store, &device, id, &client_dir(&dir)?, &named, &batch, replace)
    }
}

fn still_live(id: &str) -> String {
    format!("recording `{id}` is still running: add rows with `{APPEND}`, or stop it first")
}

/// Where a finished recording ends on its own clock: rows may come after the last frame, up to the
/// clock reading its stop took.
fn end_of(m: &Manifest) -> u64 {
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

/// A track being built under a hidden name, removed unless it was moved into place.
struct Part(PathBuf);

impl Drop for Part {
    fn drop(&mut self) {
        let _ = remove_track(&self.0);
    }
}

/// Puts `batch` in the recording as the track `named`: built outside the lock, moved under it.
fn import(
    store: &RecordingStore,
    device: &str,
    id: &str,
    dir: &Path,
    named: &Named,
    batch: &Batch,
    replace: bool,
) -> Result<Value, String> {
    let part = Part(dir.join(format!(".{}.jsonl", sim_core::entropy::hex(6).map_err(|e| e.to_string())?)));
    (|| {
        let mut writer = TrackWriter::open(&part.0)?;
        batch.lines.iter().try_for_each(|(t, line)| writer.append(*t, line))?;
        writer.flush()
    })()
    .map_err(|e| format!("the rows weren't written: {e}"))?;
    let dest = dir.join(format!("{}.jsonl", named.name));
    // Whether a track of that name was there, once this one is in its place.
    let mut placed = None;
    let updated = store.update(device, id, |m| -> Result<(bool, bool), String> {
        if m.state.is_live() {
            return Err(still_live(id));
        }
        let old = m.tracks.client.iter().find(|t| t.name == named.name).cloned();
        if let Some(old) = old.as_ref().filter(|_| !replace) {
            // The same import again, whose answer was lost.
            let same_look = named.label.as_ref().is_none_or(|l| *l == old.label) && named.color.as_ref().is_none_or(|c| *c == old.color);
            if same_look && same_bytes(&part.0, &dest).unwrap_or(false) {
                return Ok((false, true));
            }
            return Err(format!("this recording has a track `{}` already: `replace: true` puts these rows in its place", named.name));
        }
        let mut changed = m.clone();
        let entry = named.entry(&mut changed)?;
        entry.count = batch.after.rows;
        entry.redacted_fields = batch.redacted;
        // The old index goes first: a reader does without one, but not with another track's.
        remove_file_if_there(&index_path(&dest))
            .and_then(|()| fs::rename(&part.0, &dest))
            .map_err(|e| format!("client/{}.jsonl: {e}", named.name))?;
        let _ = fs::rename(index_path(&part.0), index_path(&dest));
        *m = changed;
        placed = Some(old.is_some());
        Ok((old.is_some(), false))
    });
    let (replaced, unchanged) = match updated {
        Ok(done) => done?,
        Err(e) => {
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
