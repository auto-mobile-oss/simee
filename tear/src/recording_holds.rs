//! `recording-holds`: who may take a recording's files away while a client copies them (#6298), against the real
//! `sim_recording::recording::{RecordingStore, files, hold}`: one recording at a time in a scratch folder, the process
//! that records it, a second one that transcodes and prunes, and two clients that hold and copy it.
//!
//! Every step that another process could come between is an action of its own: the stop and the take's last
//! write (`Stop`, `Late`), a transcode's start, rename, commit and removal (`Worker`), a scan for what may go and the
//! removal (`Scan`, `Scanned`), a client's listing and its copying (`List`, `Copy`). A process that dies does so between
//! two of them (`Die`, `Kill`) or inside one, whose half done files are then put on disk (`Stop`, `Import`, `Cut`).
//!
//! **Mirrored glue** (`sim-api-record` keeps it private; no logic of the store's is repeated): `take.rs` `finish` and
//! `settle_files`, `transcode.rs` `run_job` and `retry_audio` with a few bytes for ffmpeg's, `client_tracks.rs` `import`,
//! `attach.rs`, `lib.rs` `recover_one` and `delete`, `files.rs` `page`, and the copy loop of docs/recording-format.md.
//! There is no `recording_file_sealed` event yet: a client follows `recording_files`' cursor, as that page says.
//!
//! **Time.** The store reads the wall clock, so the clock stays and the disk moves: when time passes, the times in
//! `hold.json` and the manifest's mtime go back by as much. Steps are minutes, a run takes far less than one.
//!
//! Invariants, checked after every action:
//! - `held-stays`: a file that was there under a live hold is there (replaced, maybe), whoever prunes, deletes,
//!   reclaims, sweeps or transcodes.
//! - `never-blocked`: without a live hold a delete and a prune succeed, and what the WebM replaced goes with the next
//!   sweep; no released or ended hold counts.
//! - `expiry-logged`: a hold that ran out is in the log once and among the ended ones, a released one isn't. On a full
//!   disk the line waits for the next look that can write, and `hold.json` with it.
//! - `own-release`: a release with anything but a live hold's id answers false and changes no hold.
//! - `sealed-bytes`: a file has the bytes it was listed as sealed with until it is gone or the listing has another
//!   `version` of it (for the manifest, another `seq`).
//! - `copy-whole`: a client that stops at `final` has the recording's files byte for byte, nothing but a user's edit
//!   changes them later, and (`Finish`) every client gets there.
//!
//! **Not modeled:** two processes inside one call of the store. The look at the holds and the rename are under one
//! `manifest.lock`, which Tear can't schedule into without a seam in `hold.rs`; `Race` puts real threads there, on a copy
//! of the recording, but their order is the OS's and in no token. Nor a crash inside a delete, a damaged `hold.json`,
//! a second recording, `record_ring`, and real encodes.
//!
//! `--plant-bug` (`remove-after-look`) is the transcode before #6298's locked removal: it looks at the holds, and
//! removes `video/` and `audio/` a step later. `--bug-name` takes the others of [`BUGS`], one or more for each invariant.
//! All are on the model's side, as the real code is right.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Permissions};
use std::io::{self, Write as _};
use std::os::unix::fs::{FileExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Barrier, OnceLock};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::hostfs::Unlocking;
use sim_core::serve_log::{self, Settings, Sink};
use sim_recording::recording::files::{AttachmentSeals, JOURNAL, Listed, Listing, Promise, Sealed, Superseded, withdraw};
use sim_recording::recording::hold::HOLDS;
use sim_recording::recording::{
    Attachment, Audio, Candidate, ClientTrack, Clock, Device, Manifest, Origin, OriginKind, RecordingStore, State, Video, VideoState, queue,
};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const DEV: &str = "pixel";
const WEBM: &str = "video.webm";
const PERF: &str = "perf/samples.jsonl";
const NOTES: &str = "client/notes.jsonl";
const MANIFEST: &str = "manifest.json";
const KEPT: &str = "audio_kept:";
const MINUTE: i64 = 60_000;
const CLIENTS: usize = 2;
/// The seals one answer has at most (1000 in `sim-api-record`'s `files.rs`), so that a listing takes several.
const PAGE: usize = 3;

const BUG: &str = "remove-after-look";

/// Every planted bug, and the invariant it breaks.
const BUGS: [(&str, &str); 8] = [
    // The transcode looks at the holds and removes a step later, without the lock.
    (BUG, "held-stays"),
    // A prune deletes what its scan found without another look.
    ("stale-scan", "held-stays"),
    // A hold's time doesn't pass.
    ("hold-for-good", "never-blocked"),
    // An ended hold is dropped without a word.
    ("quiet-expiry", "expiry-logged"),
    // On a full disk the last release removes `hold.json` with a hold that ran out and isn't logged.
    ("full-disk-expiry-lost", "expiry-logged"),
    // Whatever id a release has, a hold goes.
    ("any-id", "own-release"),
    // An import replaces a track without taking its seal back.
    ("no-withdraw", "sealed-bytes"),
    // A take doesn't hold `seal.lock` until its last write.
    ("early-seal", "copy-whole"),
];

/// How a transcode ends, for the step where that shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum End {
    /// The sound is in the WebM.
    Muxed,
    /// It couldn't be read: `audio/` stays, for a retry.
    Kept,
    /// No WebM: the segments are the video.
    Failed,
}

/// What a client that hasn't the id sends to a release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Wrong {
    Label,
    /// The id without its last letter.
    Short,
    /// The id as a release on a full disk leaves it in the file.
    Marked,
    Empty,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    /// A take starts, when there is no recording.
    Make,
    /// A sound segment closes; `sealed` is false when its line couldn't be written.
    Sound {
        sealed: bool,
    },
    /// A few rows of events and samples.
    Rows,
    Segment,
    Attach,
    Label,
    /// A client's track is imported, over the last one. `crash`: before the manifest is written.
    Import {
        crash: bool,
    },
    /// The take ends, but for its last write. `crash`: after the manifest, before the holds begin.
    Stop {
        crash: bool,
    },
    Late,
    /// The recording process dies; `torn`: in the middle of a line of the journal and of the events.
    Die {
        torn: bool,
    },
    Recover,
    /// The transcode worker's next step.
    Worker {
        end: End,
    },
    /// The worker dies.
    Kill,
    /// The worker's removal, which dies after the rename.
    Cut,
    Settle,
    Sweep,
    Prune,
    /// Finds what a prune and a reclaim would remove.
    Scan,
    /// Removes what the scan found, as the prune or the reclaim does.
    Scanned {
        reclaim: bool,
    },
    Delete {
        force: bool,
    },
    Hold {
        c: usize,
        min: u32,
    },
    Renew {
        c: usize,
        min: u32,
    },
    /// Client `c` releases the hold it took last, live or not. `full`: no file can be written meanwhile.
    Release {
        c: usize,
        full: bool,
    },
    WrongRelease {
        c: usize,
        with: Wrong,
    },
    /// Time passes, or the clock is set back.
    Pass {
        min: i64,
    },
    /// Client `c` asks what there is to copy, and copies what it was told.
    List {
        c: usize,
    },
    Copy {
        c: usize,
    },
    /// Everybody does what is left to do, and both clients copy to the end.
    Finish,
    /// A hold and two removals at once, on a copy of the recording.
    Race,
}

fn fail(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

fn io<T>(r: io::Result<T>, what: &str) -> Result<T, Failure> {
    r.map_err(|e| fail("io", format!("{what}: {e}")))
}

/// A scratch directory, removed when it drops.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Scratch, Failure> {
        static N: AtomicU32 = AtomicU32::new(0);
        // Most of a run is `fsync`, which costs nothing in memory. macOS has no such folder.
        let shm = Path::new("/dev/shm");
        let root = if cfg!(target_os = "linux") && shm.is_dir() { shm.to_owned() } else { std::env::temp_dir() };
        let dir = root.join(format!("simee-tear-holds-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        io(fs::create_dir_all(&dir), "scratch")?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// This process's log: the real logger writes to it, and each trial reads on from where it was.
fn log() -> &'static File {
    static LOG: OnceLock<File> = OnceLock::new();
    LOG.get_or_init(|| {
        let path = std::env::temp_dir().join(format!("simee-tear-holds-{}.log", std::process::id()));
        let settings = Settings { sink: Sink::Both, ..Settings::default() };
        serve_log::init(settings, Some(&path)).expect("the log");
        let file = File::open(&path).expect("the log");
        // Both ends stay open.
        let _ = fs::remove_file(&path);
        file
    })
}

/// When a hold's time began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Start {
    /// The recording is being made.
    Waits,
    /// It has ended, and a crash came before `hold.json` said so: the time runs from the manifest's last change.
    Unwritten,
    At(i64),
}

struct HoldM {
    id: String,
    label: String,
    ttl: i64,
    start: Start,
    released: bool,
    /// It ran out and somebody saw it: it never counts again.
    over: bool,
    /// Its place in `ended` went with a `hold.json` that a full disk let nobody write.
    forgotten: bool,
    /// It ran out while nothing could be written: the next look that can write logs it.
    unlogged: bool,
    /// Lines of the log that say it ended.
    logged: usize,
    /// Files that were there while it was live.
    covers: BTreeSet<String>,
}

/// The transcode worker, by what it does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Job {
    Idle,
    Encoding,
    /// The WebM is there and the manifest doesn't say so.
    Renamed,
    /// The WebM with the sound took the other's place, and the manifest doesn't say so.
    Retried,
    Committed,
    /// `remove-after-look`: whether a hold was seen.
    Looked(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Writer {
    Live,
    /// The take has ended and has one more write to do.
    Late,
    Gone,
}

type Tree = BTreeMap<String, Vec<u8>>;

/// One answer of `recording_files`.
struct Page {
    files: Vec<Listed>,
    superseded: Vec<Superseded>,
    cursor: u64,
    /// The whole recording as the answer that said `final` found it, and the edits until then.
    last: Option<(Tree, u32)>,
}

/// A client's copy, made as docs/recording-format.md says.
#[derive(Default)]
struct Copied {
    to: PathBuf,
    cursor: u64,
    versions: BTreeMap<String, u64>,
    page: Option<Page>,
    done: Option<(Tree, u32)>,
}

struct Rec {
    id: String,
    dir: PathBuf,
    writer: Writer,
    seals: Option<Unlocking>,
    job: Job,
    /// Changes a user or a retry made: what a finished copy needn't have.
    edits: u32,
    /// The manifest's time on disk, and when that was.
    manifest: (Option<SystemTime>, i64),
    holds: Vec<HoldM>,
    /// Each client's last hold.
    mine: [Option<usize>; CLIENTS],
    copies: [Copied; CLIENTS],
    /// What a prune would remove, and whether a reclaim would.
    scan: Option<(Vec<Candidate>, bool)>,
    /// The checksum each file was sealed with, by path and version, or the manifest's `seq`.
    sealed: BTreeMap<(String, u64), String>,
}

pub struct Holds {
    scratch: Scratch,
    /// The recording process's store, and the one of the process that transcodes and prunes.
    store: [RecordingStore; 2],
    rec: Option<Rec>,
    /// The time, in ms from the start.
    now: i64,
    /// Numbers for contents and labels.
    n: u32,
    log_at: u64,
    bug: Option<String>,
}

/// The files of the recording at `dir`, without simee's own.
fn tree(dir: &Path) -> io::Result<Tree> {
    fn add(dir: &Path, prefix: &str, out: &mut Tree) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = format!("{prefix}{}", entry.file_name().to_string_lossy());
            let own = path.starts_with('.') || path.contains("/.") || path.ends_with(".lock") || path.ends_with(".part");
            if own || path == JOURNAL || path == HOLDS {
                continue;
            }
            if entry.file_type()?.is_dir() {
                add(&entry.path(), &format!("{path}/"), out)?;
            } else {
                out.insert(path, fs::read(entry.path())?);
            }
        }
        Ok(())
    }
    let mut out = Tree::new();
    add(dir, "", &mut out)?;
    Ok(out)
}

fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let to = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

fn append(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::OpenOptions::new().create(true).append(true).open(path)?.write_all(bytes)
}

fn sha(bytes: &[u8]) -> String {
    Sealed::of_bytes("", bytes).sha256
}

fn is_webm(m: &Manifest) -> bool {
    m.video.as_ref().is_some_and(|v| v.state == VideoState::Webm)
}

fn sound_is_kept(m: &Manifest) -> bool {
    m.warnings.iter().any(|w| w.starts_with(KEPT))
}

/// `is_audio_pending` of `sim-api-record`'s `transcode.rs`, whose retries here never fail.
fn wants_retry(m: &Manifest) -> bool {
    !m.state.is_live() && is_webm(m) && m.audio.as_ref().is_some_and(|a| a.state == VideoState::Segments) && sound_is_kept(m)
}

/// Whether [`RecordingStore::prune`] may take it, but for its holds.
fn prunable(m: &Manifest) -> bool {
    !m.keep && !m.state.is_live() && m.video.as_ref().is_none_or(|v| v.state != VideoState::Transcoding)
}

/// `page` of `sim-api-record`'s `files.rs`: what was sealed or taken back after `since`, oldest first, and once that
/// is all of it the files that aren't sealed. Also whether it says `final`.
fn page(listing: &Listing, since: u64) -> (Vec<Listed>, Vec<Superseded>, u64, bool) {
    let seq = |f: &Listed| match f.promise {
        Promise::Sealed { seq, .. } => Some(seq),
        _ => None,
    };
    let since = if since > listing.cursor { 0 } else { since };
    let mut seqs: Vec<u64> = listing.files.iter().filter_map(seq).chain(listing.superseded.iter().map(|s| s.seq)).collect();
    seqs.retain(|s| *s > since);
    seqs.sort_unstable();
    let more = seqs.len() > PAGE;
    let cursor = if more { seqs[PAGE - 1] } else { listing.cursor };
    let told = |s: u64| s > since && s <= cursor;
    let mut files: Vec<Listed> = listing.files.iter().filter(|f| seq(f).is_some_and(told)).cloned().collect();
    files.sort_by_key(|f| seq(f));
    if !more {
        files.extend(listing.files.iter().filter(|f| seq(f).is_none()).cloned());
    }
    let superseded = listing.superseded.iter().filter(|s| told(s.seq)).cloned().collect();
    (files, superseded, cursor, listing.complete && !more)
}

impl Rec {
    /// Whether the hold's time has run out at `now`, whoever looked.
    fn is_over(&self, h: &HoldM, now: i64) -> bool {
        h.over
            || match h.start {
                Start::Waits => false,
                Start::Unwritten => now - self.manifest.1.min(now) >= h.ttl,
                Start::At(at) => now - at >= h.ttl,
            }
    }

    fn is_live(&self, h: &HoldM, now: i64) -> bool {
        !h.released && !self.is_over(h, now)
    }

    fn held(&self, now: i64) -> bool {
        self.holds.iter().any(|h| self.is_live(h, now))
    }

    /// The model's side of a look at the holds under the lock. `full`: `hold.json` can only be marked in place.
    fn look(&mut self, now: i64, full: bool) {
        for i in 0..self.holds.len() {
            let h = &self.holds[i];
            let start = match h.start {
                Start::Waits => Start::Waits,
                Start::Unwritten => Start::At(self.manifest.1.min(now)),
                Start::At(at) => Start::At(at.min(now)),
            };
            let ends = !h.over && !h.released && self.is_over(h, now);
            let h = &mut self.holds[i];
            h.over |= ends;
            h.unlogged = full && (h.unlogged || ends);
            if !full {
                h.start = start;
            }
        }
    }
}

impl Holds {
    fn planted(&self, name: &str) -> bool {
        self.bug.as_deref() == Some(name)
    }

    fn next(&mut self) -> u32 {
        self.n += 1;
        self.n
    }

    /// The recording. An action that needs one isn't offered without, but a shrunk trace can have it.
    fn rec(&mut self) -> Result<&mut Rec, Failure> {
        self.rec.as_mut().ok_or_else(|| fail("io", "no recording"))
    }

    fn read(&self) -> Result<Manifest, Failure> {
        let rec = self.rec.as_ref().ok_or_else(|| fail("io", "no recording"))?;
        Ok(io(self.store[1].open(DEV, &rec.id), "open")?.manifest)
    }

    fn update<R>(&mut self, proc: usize, change: impl FnOnce(&mut Manifest, &Path) -> R) -> Result<R, Failure> {
        let (id, dir) = {
            let rec = self.rec()?;
            (rec.id.clone(), rec.dir.clone())
        };
        let out = io(self.store[proc].update(DEV, &id, |m| change(m, &dir)), "update")?;
        self.note_manifest()?;
        Ok(out)
    }

    /// Notes when the manifest last changed, which is where the time of an `Unwritten` hold begins.
    fn note_manifest(&mut self) -> Result<(), Failure> {
        let now = self.now;
        let rec = self.rec()?;
        let at = io(fs::metadata(rec.dir.join(MANIFEST)).and_then(|m| m.modified()), "the manifest")?;
        if rec.manifest.0 != Some(at) {
            rec.manifest = (Some(at), now);
        }
        Ok(())
    }

    fn look(&mut self) {
        let now = self.now;
        if let Some(rec) = &mut self.rec {
            rec.look(now, false);
        }
    }

    fn held(&self) -> bool {
        self.rec.as_ref().is_some_and(|r| r.held(self.now))
    }

    /// The recording is gone from disk, as it should be.
    fn gone(&mut self) -> Result<(), Failure> {
        // What the removal logged.
        self.check_log()?;
        if let Some(rec) = self.rec.take()
            && rec.dir.exists()
        {
            return Err(fail("never-blocked", "a delete said it was done, and the recording is there"));
        }
        Ok(())
    }

    fn make(&mut self) -> Result<(), Failure> {
        let n = self.next();
        let device = Device { id: DEV.into(), name: DEV.into(), ..Device::default() };
        let clock = Clock::start("CLOCK_MONOTONIC", 0, 1_795_000_000_000_000_000);
        let made = io(self.store[0].create(device, Origin { kind: OriginKind::Manual, ..Origin::default() }, clock), "create")?;
        let copies = [0, 1].map(|c| Copied { to: self.scratch.0.join(format!("copy-{n}-{c}")), ..Copied::default() });
        for c in &copies {
            io(fs::create_dir_all(&c.to), "copy")?;
        }
        io(append(&made.dir.join("video/init.mp4"), b"init"), "init")?;
        self.rec = Some(Rec {
            id: made.manifest.id,
            dir: made.dir,
            writer: Writer::Live,
            seals: None,
            job: Job::Idle,
            edits: 0,
            manifest: (None, self.now),
            holds: Vec::new(),
            mine: [None; CLIENTS],
            copies,
            scan: None,
            sealed: BTreeMap::new(),
        });
        self.update(0, |m, _| {
            m.keep = false;
            m.video = Some(Video { state: VideoState::Segments, codec: "h264".into(), ..Video::default() });
        })
    }

    fn sound(&mut self, sealed: bool) -> Result<(), Failure> {
        let n = self.next();
        let (id, dir) = (self.rec()?.id.clone(), self.rec()?.dir.clone());
        let (path, bytes) = (format!("audio/seg-{n:06}.pcm"), format!("sound {n}"));
        io(append(&dir.join(&path), bytes.as_bytes()), "sound")?;
        if self.read()?.audio.is_none() {
            let audio = Audio { state: VideoState::Segments, codec: "pcm".into(), ..Audio::default() };
            self.update(0, |m, _| m.audio = Some(audio))?;
        }
        if sealed {
            io(self.store[0].seal(DEV, &id, vec![Sealed::of_bytes(&path, bytes.as_bytes())]), "seal")?;
        }
        Ok(())
    }

    fn rows(&mut self) -> Result<(), Failure> {
        let n = self.next();
        let dir = self.rec()?.dir.clone();
        for file in ["events.jsonl", PERF] {
            io(append(&dir.join(file), format!("{{\"t\":{n}}}\n{{\"t\":{n},\"v\":1}}\n").as_bytes()), file)?;
        }
        Ok(())
    }

    fn segment(&mut self) -> Result<(), Failure> {
        let n = self.next();
        let dir = self.rec()?.dir.clone();
        io(append(&dir.join(format!("video/seg-{n:06}.m4s")), format!("picture {n}").as_bytes()), "segment")?;
        self.update(0, |m, _| m.span.t1_ns = u64::from(n))
    }

    /// `attach` of `attach.rs`: the copy under a hidden name, its seal, and both in place under the lock.
    fn attach(&mut self) -> Result<(), Failure> {
        let n = self.next();
        let rec = self.rec()?;
        rec.edits += 1;
        let (id, dir) = (rec.id.clone(), rec.dir.join("attachments"));
        let (name, part) = (format!("trace-{n}"), format!(".{n}.part"));
        io(append(&dir.join(&part), format!("trace {n}").as_bytes()), "attach")?;
        let seals = io(AttachmentSeals::read(&dir, &part), "attach")?;
        let placed = self.store[0].update_sealing(DEV, &id, |m| {
            let placed = fs::rename(dir.join(&part), dir.join(&name));
            m.attachments.push(Attachment { name: name.clone(), path: format!("attachments/{name}"), ..Attachment::default() });
            (placed, Some(seals.named(&name)))
        });
        io(io(placed, "attach")?, "attach")?;
        self.note_manifest()
    }

    /// `import` of `client_tracks.rs`. Each track is as long as the last, so that only the bytes tell them apart.
    fn import(&mut self, crash: bool) -> Result<(), Failure> {
        let n = self.next();
        let withdraws = !self.planted("no-withdraw");
        let rec = self.rec()?;
        rec.edits += 1;
        let (id, dir) = (rec.id.clone(), rec.dir.clone());
        let (part, dest) = (dir.join("client/.new.jsonl"), dir.join(NOTES));
        io(append(&part, format!("{{\"t\":1,\"kind\":\"point\",\"title\":\"{n:06}\"}}\n").as_bytes()), "import")?;
        let manifest = dir.join(MANIFEST);
        let was = io(fs::read(&manifest), "import")?;
        let was_at = io(fs::metadata(&manifest).and_then(|m| m.modified()), "import")?;
        let mut journal = None;
        let placed = self.store[0].update(DEV, &id, |m| {
            if dest.exists() && withdraws {
                withdraw(&dir, NOTES)?;
            }
            fs::rename(&part, &dest)?;
            if m.tracks.client.is_empty() {
                m.tracks.client.push(ClientTrack { name: "notes".into(), file: NOTES.into(), ..ClientTrack::default() });
            }
            journal = fs::read(dir.join(JOURNAL)).ok();
            Ok(())
        });
        io(io(placed, "import")?, "import")?;
        if crash {
            // The manifest wasn't written, and nothing after it.
            io(fs::write(&manifest, was), "import")?;
            io(File::options().write(true).open(&manifest).and_then(|f| f.set_modified(was_at)), "import")?;
            match journal {
                Some(bytes) => io(fs::write(dir.join(JOURNAL), bytes), "import")?,
                None => drop(fs::remove_file(dir.join(JOURNAL))),
            }
        }
        self.note_manifest()
    }

    /// The end of a take (`Take::finish`): `seal.lock` first, the samples with their gaps filled, then the manifest.
    fn stop(&mut self, crash: bool) -> Result<(), Failure> {
        let early = self.planted("early-seal");
        self.update(0, |m, _| m.state = State::Finalizing)?;
        let (id, dir) = (self.rec()?.id.clone(), self.rec()?.dir.clone());
        let seals = io(self.store[0].hold_seals(DEV, &id), "seal.lock")?;
        if seals.is_none() {
            return Err(fail("io", "somebody has the seal.lock of a running take"));
        }
        let filled = dir.join("perf/.fill/samples.jsonl");
        if let Ok(rows) = fs::read(dir.join(PERF)) {
            io(append(&filled, &[b"{\"t\":0,\"filled\":1}\n", rows.as_slice()].concat()), "perf")?;
            io(fs::rename(&filled, dir.join(PERF)), "perf")?;
            io(fs::remove_dir(dir.join("perf/.fill")), "perf")?;
        }
        let holds = fs::read(dir.join(HOLDS)).ok();
        self.update(0, |m, _| m.state = State::Complete)?;
        let rec = self.rec()?;
        for h in &mut rec.holds {
            h.start = Start::Unwritten;
        }
        if crash {
            if let Some(holds) = holds {
                io(fs::write(dir.join(HOLDS), holds), "hold.json")?;
            }
            rec.writer = Writer::Gone;
        } else {
            rec.writer = Writer::Late;
            rec.seals = if early { None } else { seals };
            self.look();
        }
        Ok(())
    }

    fn late(&mut self) -> Result<(), Failure> {
        let n = self.next();
        self.update(0, |m, _| m.warnings.push(format!("late {n}")))?;
        let rec = self.rec()?;
        (rec.writer, rec.seals) = (Writer::Gone, None);
        Ok(())
    }

    fn die(&mut self, torn: bool) -> Result<(), Failure> {
        let rec = self.rec()?;
        // A take that has ended has closed its tracks.
        let files: &[&str] = if rec.writer == Writer::Live { &[JOURNAL, "events.jsonl"] } else { &[JOURNAL] };
        (rec.writer, rec.seals) = (Writer::Gone, None);
        for file in files.iter().filter(|_| torn) {
            io(append(&rec.dir.join(file), b"{\"seq\":9"), "a torn line")?;
        }
        Ok(())
    }

    /// A recording that says it is live and has no owner is marked so by whoever reads it (`recover_one`).
    fn mark_dead(&mut self) -> Result<(), Failure> {
        if self.rec()?.writer != Writer::Gone || !self.read()?.state.is_live() {
            return Ok(());
        }
        self.update(1, |m, _| m.state = State::Partial)?;
        self.ended()
    }

    /// The manifest just said that the recording has ended, and the holds were told.
    fn ended(&mut self) -> Result<(), Failure> {
        self.note_manifest()?;
        for h in &mut self.rec()?.holds {
            h.start = if h.start == Start::Waits { Start::Unwritten } else { h.start };
        }
        self.look();
        Ok(())
    }

    fn recover(&mut self) -> Result<(), Failure> {
        let id = self.rec()?.id.clone();
        if io(self.store[1].recover(DEV), "recover")?.partial == [id] { self.ended() } else { Ok(()) }
    }

    /// `retry_audio` and `run_job` of `transcode.rs`, a step at a time.
    fn work(&mut self, end: End) -> Result<(), Failure> {
        let n = self.next();
        let (id, dir) = (self.rec()?.id.clone(), self.rec()?.dir.clone());
        let part = dir.join("video.webm.part");
        // Some are as long as the one before.
        let encode = || fs::write(&part, format!("webm {n:06}{}", ".".repeat(n as usize % 2)));
        let job = self.rec()?.job;
        let next = match job {
            Job::Idle => {
                self.sweep()?;
                let m = self.read()?;
                if queue::is_pending(&m) {
                    self.update(1, |m, _| set_state(m, VideoState::Transcoding))?;
                    Job::Encoding
                } else if wants_retry(&m) {
                    io(encode(), "encode")?;
                    self.rec()?.edits += 1;
                    let placed = self.update(1, |_, dir| withdraw(dir, WEBM).and_then(|()| fs::rename(&part, dir.join(WEBM))))?;
                    io(placed, "retry")?;
                    Job::Retried
                } else {
                    Job::Idle
                }
            }
            Job::Encoding if end == End::Failed => {
                self.update(1, |m, _| {
                    set_state(m, VideoState::Failed);
                    m.warnings.push("transcode_failed:model".into());
                })?;
                self.settle()?;
                Job::Idle
            }
            Job::Encoding => {
                io(encode().and_then(|()| fs::rename(&part, dir.join(WEBM))), "encode")?;
                Job::Renamed
            }
            Job::Renamed => {
                self.update(1, |m, dir| {
                    set_state(m, VideoState::Webm);
                    measure(m, dir);
                    if end == End::Kept && m.audio.is_some() {
                        m.warnings.push(format!("{KEPT}model"));
                    } else if m.audio.is_some() {
                        m.audio = Some(Audio::in_webm(m.audio.as_ref()));
                    }
                })?;
                Job::Committed
            }
            Job::Retried => {
                self.rec()?.edits += 1;
                self.update(1, |m, dir| {
                    measure(m, dir);
                    m.audio = Some(Audio::in_webm(m.audio.as_ref()));
                    m.warnings.retain(|w| !w.starts_with(KEPT));
                })?;
                Job::Committed
            }
            Job::Committed if self.planted(BUG) => Job::Looked(self.held()),
            Job::Looked(held) => {
                for name in ["video", "audio"].into_iter().filter(|_| !held) {
                    let _ = fs::remove_dir_all(dir.join(name));
                }
                Job::Idle
            }
            Job::Committed => {
                io(self.store[1].clear_superseded(DEV, &id), "clear")?;
                self.look();
                self.check_cleared("the transcode's removal")?;
                self.settle()?;
                Job::Idle
            }
        };
        self.rec()?.job = next;
        Ok(())
    }

    /// The transcode's removal by a process that dies once it has renamed what goes: a file in there that can't be
    /// deleted stands for that.
    fn cut(&mut self) -> Result<(), Failure> {
        let (id, dir) = (self.rec()?.id.clone(), self.rec()?.dir.clone());
        let stuck = dir.join("video/stuck");
        let made = dir.join("video").is_dir();
        if made {
            io(append(&stuck.join("x"), b"x"), "stuck")?;
            io(fs::set_permissions(&stuck, Permissions::from_mode(0o500)), "stuck")?;
        }
        let cleared = self.store[1].clear_superseded(DEV, &id);
        for entry in io(fs::read_dir(&dir), "stuck")?.flatten().map(|e| e.path().join("stuck")).filter(|p| p.is_dir()) {
            io(fs::set_permissions(&entry, Permissions::from_mode(0o700)), "stuck")?;
        }
        if stuck.is_dir() {
            io(fs::remove_dir_all(&stuck), "stuck")?;
        }
        io(cleared, "clear")?;
        self.look();
        self.rec()?.job = Job::Idle;
        Ok(())
    }

    fn settle(&mut self) -> Result<(), Failure> {
        let id = self.rec()?.id.clone();
        io(self.store[1].settle(DEV, &id), "settle").map(drop)
    }

    fn sweep(&mut self) -> Result<(), Failure> {
        io(self.store[1].sweep(), "sweep")?;
        self.look();
        self.check_cleared("a sweep")
    }

    /// Without a hold, nothing of what the WebM replaced is left after `what`.
    fn check_cleared(&mut self, what: &str) -> Result<(), Failure> {
        let (m, held) = (self.read()?, self.held());
        let rec = self.rec()?;
        let left = |name: &str| rec.dir.join(name).exists();
        if !held && !m.state.is_live() && is_webm(&m) && (left("video") || (left("audio") && !sound_is_kept(&m))) {
            return Err(fail("never-blocked", format!("{what} left the segments, and nobody holds the recording")));
        }
        let hidden = io(fs::read_dir(&rec.dir), "the recording")?.flatten().any(|e| e.file_name().to_string_lossy().starts_with(".gone-"));
        if hidden {
            return Err(fail("never-blocked", format!("{what} left what an earlier removal had renamed")));
        }
        Ok(())
    }

    /// After something that removes the recording unless it is held or `may` says no: whether it did as it should.
    fn removed(&mut self, may: bool, done: bool, what: &str) -> Result<(), Failure> {
        match (self.held(), done) {
            (true, true) => Err(fail("held-stays", format!("{what} removed a recording that is held"))),
            (false, false) if may => Err(fail("never-blocked", format!("{what} left a recording that nobody holds"))),
            (false, true) if !may => Err(fail("held-stays", format!("{what} removed a recording that is in use"))),
            (_, true) => self.gone(),
            (_, false) => Ok(()),
        }
    }

    fn prune(&mut self) -> Result<(), Failure> {
        let may = prunable(&self.read()?);
        let done = !io(self.store[1].prune(0), "prune")?.is_empty();
        self.look();
        self.removed(may, done, "a prune")
    }

    fn scan(&mut self) -> Result<(), Failure> {
        let found = io(self.store[1].prune_candidates(0), "scan")?;
        let free = io(self.store[1].usage(None), "usage")?.iter().all(|u| u.holds.is_empty() && u.state.is_some_and(|s| !s.is_live()));
        self.rec()?.scan = Some((found, free));
        Ok(())
    }

    fn scanned(&mut self, reclaim: bool) -> Result<(), Failure> {
        let Some((found, free)) = self.rec()?.scan.take() else { return Ok(()) };
        if reclaim {
            // `storage.rs` goes by `recording_delete`.
            return if free { self.delete(false) } else { Ok(()) };
        }
        let may = !found.is_empty() && prunable(&self.read()?);
        if self.planted("stale-scan") && may {
            let id = self.rec()?.id.clone();
            io(self.store[1].delete_held(DEV, &id), "prune")?;
            self.look();
            return self.removed(true, true, "a prune's second step");
        }
        let done = !io(self.store[1].prune_these(found), "prune")?.is_empty();
        if may {
            self.look();
        }
        self.removed(may, done, "a prune's second step")
    }

    /// `recording_delete`, which refuses one that is being made before it asks the store.
    fn delete(&mut self, force: bool) -> Result<(), Failure> {
        self.mark_dead()?;
        if self.read()?.state.is_live() {
            return Ok(());
        }
        let id = self.rec()?.id.clone();
        if force {
            io(self.store[1].delete_held(DEV, &id), "a forced delete")?;
            self.look();
            return self.gone();
        }
        let deleted = self.store[1].delete(DEV, &id);
        self.look();
        match deleted {
            Ok(()) => self.removed(true, true, "a delete"),
            Err(e) if e.kind() == io::ErrorKind::ResourceBusy => self.removed(true, false, "a delete"),
            Err(e) => Err(fail("io", format!("delete: {e}"))),
        }
    }

    fn hold(&mut self, c: usize, min: u32) -> Result<(), Failure> {
        let (n, live, now) = (self.next(), self.read()?.state.is_live(), self.now);
        let (id, label) = (self.rec()?.id.clone(), format!("c{c}-{n}"));
        let made = io(self.store[c].hold(DEV, &id, Some(u64::from(min) * 60), Some(&label)), "hold")?;
        self.look();
        let rec = self.rec()?;
        rec.mine[c] = Some(rec.holds.len());
        rec.holds.push(HoldM {
            id: made.id,
            label,
            ttl: i64::from(min) * MINUTE,
            start: if live { Start::Waits } else { Start::At(now) },
            released: false,
            over: false,
            forgotten: false,
            unlogged: false,
            logged: 0,
            covers: BTreeSet::new(),
        });
        Ok(())
    }

    fn renew(&mut self, c: usize, min: u32) -> Result<(), Failure> {
        let (live, now) = (self.read()?.state.is_live(), self.now);
        let rec = self.rec()?;
        let Some(i) = rec.mine[c] else { return Ok(()) };
        let (id, hold) = (rec.id.clone(), rec.holds[i].id.clone());
        let renewed = self.store[c].renew_hold(DEV, &id, &hold, Some(u64::from(min) * 60), None);
        self.look();
        let rec = self.rec()?;
        match (rec.is_live(&rec.holds[i], now), renewed) {
            (true, Ok(_)) => {
                rec.holds[i].ttl = i64::from(min) * MINUTE;
                rec.holds[i].start = if live { Start::Waits } else { Start::At(now) };
                Ok(())
            }
            (false, Err(e)) if e.kind() == io::ErrorKind::InvalidInput => Ok(()),
            (true, Err(e)) => Err(fail("held-stays", format!("a live hold can't be renewed: {e}"))),
            (false, Ok(_)) => Err(fail("never-blocked", "a hold that is over was renewed")),
            (false, Err(e)) => Err(fail("io", format!("renew: {e}"))),
        }
    }

    fn release(&mut self, c: usize, full: bool) -> Result<(), Failure> {
        let (now, lost) = (self.now, self.planted("full-disk-expiry-lost"));
        let rec = self.rec()?;
        let Some(i) = rec.mine[c] else { return Ok(()) };
        let (id, hold) = (rec.id.clone(), rec.holds[i].id.clone());
        // `replace_file` can't open its work file.
        let blocker = rec.dir.join(format!(".{HOLDS}.tmp"));
        if full {
            io(fs::create_dir(&blocker), "a full disk")?;
        }
        let released = self.store[c].release(DEV, &id, &hold);
        if full {
            io(fs::remove_dir(&blocker), "a full disk")?;
        }
        let rec = self.rec()?;
        let was = rec.is_live(&rec.holds[i], now);
        rec.look(now, full);
        rec.holds[i].released |= was;
        // With the last one gone, `hold.json` goes where it can't be written, and what it said of others with it: but
        // not while one of them isn't logged.
        if full && was && !rec.held(now) {
            if !rec.holds.iter().any(|h| h.unlogged) {
                rec.holds.iter_mut().for_each(|h| h.forgotten = true);
            } else if lost {
                io(fs::remove_file(rec.dir.join(HOLDS)), HOLDS)?;
            }
        }
        if io(released, "release")? != was {
            return Err(fail(
                "own-release",
                format!("the release of a hold that was {} said otherwise", if was { "live" } else { "over" }),
            ));
        }
        if full { Ok(()) } else { self.check_cleared("a release") }
    }

    fn wrong_release(&mut self, c: usize, with: Wrong) -> Result<(), Failure> {
        let (any, now) = (self.planted("any-id"), self.now);
        let rec = self.rec()?;
        let Some(h) = rec.mine[c].map(|i| &rec.holds[i]) else { return Ok(()) };
        let mut said = match with {
            Wrong::Label => h.label.clone(),
            Wrong::Short => h.id[..h.id.len() - 1].to_owned(),
            Wrong::Marked => format!("-{}", &h.id[1..]),
            Wrong::Empty => String::new(),
        };
        if any && let Some(other) = rec.holds.iter().find(|h| rec.is_live(h, now)) {
            said = other.id.clone();
        }
        let id = rec.id.clone();
        let released = io(self.store[1 - c].release(DEV, &id, &said), "release")?;
        self.look();
        if released {
            return Err(fail("own-release", format!("a release with {with:?} for an id let go of a hold")));
        }
        self.check_cleared("a release")
    }

    /// Moves the clock by `ms`: what is on disk is that much older, or newer.
    fn pass(&mut self, ms: i64) -> Result<(), Failure> {
        self.now += ms;
        let (still, quiet) = (self.planted("hold-for-good"), self.planted("quiet-expiry"));
        let Some(rec) = &mut self.rec else { return Ok(()) };
        let shift = Duration::from_millis(ms.unsigned_abs());
        let holds = rec.dir.join(HOLDS);
        let manifest = rec.dir.join(MANIFEST);
        let times: Vec<(PathBuf, SystemTime)> =
            [&holds, &manifest].into_iter().filter_map(|p| Some((p.clone(), fs::metadata(p).ok()?.modified().ok()?))).collect();
        if let Ok(bytes) = fs::read(&holds) {
            let mut said: Value = serde_json::from_slice(&bytes).map_err(|e| fail("io", format!("{HOLDS}: {e}")))?;
            let move_back = |list: &mut Value, field: &str| {
                for h in list.as_array_mut().into_iter().flatten() {
                    if let Some(at) = h[field].as_i64() {
                        h[field] = json!(at - ms);
                    }
                }
            };
            if !still {
                move_back(&mut said["active"], "start_unix_ms");
            }
            if said.get("ended").is_some() {
                move_back(&mut said["ended"], "ended_unix_ms");
            }
            if quiet && let Some(active) = said["active"].as_array_mut() {
                let over = |id: &Value| rec.holds.iter().any(|h| *id == h.id && rec.is_over(h, self.now));
                active.retain(|h| !over(&h["id"]));
            }
            io(fs::write(&holds, said.to_string()), HOLDS)?;
        }
        for (path, at) in times {
            let at = if ms >= 0 { at - shift } else { at + shift };
            io(File::options().write(true).open(&path).and_then(|f| f.set_modified(at)), "the clock")?;
        }
        let at = io(fs::metadata(&manifest).and_then(|m| m.modified()), "the clock")?;
        rec.manifest.0 = Some(at);
        Ok(())
    }

    /// `recording_files`: what isn't sealed yet is, and what the client is told.
    fn list(&mut self, c: usize) -> Result<(), Failure> {
        self.mark_dead()?;
        self.settle()?;
        let rec = self.rec.as_mut().ok_or_else(|| fail("io", "no recording"))?;
        let listing = io(self.store[c].files(DEV, &rec.id), "files")?;
        let copy = &mut rec.copies[c];
        if copy.done.as_ref().is_some_and(|(_, edits)| *edits == rec.edits) {
            return Ok(());
        }
        copy.done = None;
        let (files, superseded, cursor, last) = page(&listing, copy.cursor);
        let last = if last { Some((whole(&rec.dir, &listing)?, rec.edits)) } else { None };
        copy.page = Some(Page { files, superseded, cursor, last });
        Ok(())
    }

    /// One turn of the copy loop in docs/recording-format.md.
    fn copy(&mut self, c: usize) -> Result<(), Failure> {
        let rec = self.rec()?;
        let Some(page) = rec.copies[c].page.take() else { return Ok(()) };
        let copy = &mut rec.copies[c];
        for gone in &page.superseded {
            let path = copy.to.join(&gone.path);
            let _ = if path.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) };
        }
        let mut all = true;
        for f in &page.files {
            let path = copy.to.join(&f.path);
            io(fs::create_dir_all(path.parent().unwrap_or(&copy.to)), "copy")?;
            if copy.versions.insert(f.path.clone(), f.version).is_some_and(|had| had != f.version) {
                let _ = fs::remove_file(&path);
            }
            let mut mine = if f.promise == Promise::Growing { fs::read(&path).unwrap_or_default() } else { Vec::new() };
            let Ok(now) = fs::read(rec.dir.join(&f.path)) else {
                all = false;
                continue;
            };
            let to = now.len().min(f.bytes as usize);
            mine.extend_from_slice(now.get(mine.len()..to).unwrap_or_default());
            io(fs::write(&path, &mine), "copy")?;
            if let Promise::Sealed { sha256, .. } = &f.promise {
                all &= sha(&mine) == *sha256;
            }
        }
        copy.cursor = if all { page.cursor } else { 0 };
        if let Some((was, edits)) = page.last.filter(|_| all) {
            let mine = io(tree(&copy.to), "copy")?;
            if mine != was {
                return Err(fail("copy-whole", format!("client {c} was told that it has it all: {}", differ(&mine, &was))));
            }
            copy.done = Some((was, edits));
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), Failure> {
        if self.rec()?.writer == Writer::Live {
            self.stop(false)?;
        }
        if self.rec()?.writer == Writer::Late {
            self.late()?;
        }
        self.mark_dead()?;
        for _ in 0..12 {
            self.work(End::Muxed)?;
        }
        for c in 0..CLIENTS {
            for _ in 0..60 {
                self.list(c)?;
                self.copy(c)?;
                let rec = self.rec()?;
                if rec.copies[c].done.is_some() {
                    break;
                }
            }
            if self.rec()?.copies[c].done.is_none() {
                return Err(fail("copy-whole", format!("client {c} asked 60 times, and was never told that it has it all")));
            }
        }
        Ok(())
    }

    /// A hold against two removals on threads, on a copy: what is there once it is granted stays. The order is the OS's.
    fn race(&mut self) -> Result<(), Failure> {
        let (n, m) = (self.next(), self.read()?);
        let rec = self.rec()?;
        if !is_webm(&m) || !rec.dir.join("video").is_dir() {
            return Ok(());
        }
        let (id, from) = (rec.id.clone(), rec.dir.clone());
        let root = self.scratch.0.join(format!("race-{n}"));
        let dir = root.join(DEV).join(&id);
        io(copy_dir(&from, &dir), "race")?;
        let _ = fs::remove_file(dir.join(HOLDS));
        let start = Barrier::new(3);
        let segments = dir.join("video/init.mp4");
        let (held, there) = std::thread::scope(|s| {
            for sweeps in [false, true] {
                let (start, root, id) = (&start, &root, &id);
                s.spawn(move || {
                    let store = RecordingStore::new(root);
                    start.wait();
                    let _ = if sweeps { store.sweep() } else { store.clear_superseded(DEV, id).map(drop) };
                });
            }
            start.wait();
            let held = RecordingStore::new(&root).hold(DEV, &id, None, None);
            (held, segments.exists())
        });
        let kept = !there || segments.exists();
        io(held, "race")?;
        io(fs::remove_dir_all(&root), "race")?;
        if kept { Ok(()) } else { Err(fail("held-stays", "a hold was granted while the segments were going (threads: a replay may pass)")) }
    }

    /// `expiry-logged`, for what the log has got since the last look.
    fn check_log(&mut self) -> Result<(), Failure> {
        let mut text = Vec::new();
        let mut buf = [0; 4096];
        while let n @ 1.. = io(log().read_at(&mut buf, self.log_at), "the log")? {
            text.extend_from_slice(&buf[..n]);
            self.log_at += n as u64;
        }
        let Some(rec) = &mut self.rec else { return Ok(()) };
        let dir = rec.dir.display().to_string();
        let text = String::from_utf8_lossy(&text);
        for line in text.lines().filter(|l| l.contains(&dir) && l.contains("ended without a release")) {
            for h in rec.holds.iter_mut().filter(|h| line.contains(&format!("`{}`", h.label))) {
                h.logged += 1;
            }
        }
        for h in &rec.holds {
            if h.logged != usize::from(h.over && !h.unlogged) {
                let what = if h.over { "ran out" } else { "didn't run out" };
                return Err(fail("expiry-logged", format!("the hold {} {what}, and the log says so {} times", h.label, h.logged)));
            }
        }
        Ok(())
    }

    /// The holds the store counts are the model's.
    fn check_holds(&self) -> Result<(), Failure> {
        let Some(rec) = &self.rec else { return Ok(()) };
        let said = io(self.store[1].holds(DEV, &rec.id), "holds")?;
        for h in &rec.holds {
            let counts = said.active.iter().any(|a| a.id == h.id);
            let over = rec.is_over(h, self.now);
            // Until somebody with the lock looks, one whose start no file has counts as live.
            let unsaid = h.start == Start::Unwritten;
            if counts && (h.released || (over && !unsaid)) {
                return Err(fail("never-blocked", format!("the hold {} is over, and still counts", h.label)));
            }
            if !counts && rec.is_live(h, self.now) {
                return Err(fail("own-release", format!("the hold {} is gone, and nobody released it", h.label)));
            }
            if over && !h.released && !unsaid && !h.forgotten && !said.ended.iter().any(|e| e.id == h.id) {
                return Err(fail("expiry-logged", format!("the hold {} ran out, and nothing says so", h.label)));
            }
        }
        Ok(())
    }

    /// `held-stays`, file by file.
    fn check_covers(&mut self, files: &Tree) -> Result<(), Failure> {
        let now = self.now;
        let Some(rec) = &mut self.rec else { return Ok(()) };
        for i in 0..rec.holds.len() {
            if !rec.is_live(&rec.holds[i], now) {
                continue;
            }
            let h = &mut rec.holds[i];
            if let Some(gone) = h.covers.iter().find(|p| !files.contains_key(*p)) {
                return Err(fail("held-stays", format!("{gone} went while the hold {} was live", h.label)));
            }
            h.covers.extend(files.keys().cloned());
        }
        Ok(())
    }

    /// `sealed-bytes`, and that what a client has finished copying is still the recording.
    fn check_seals(&mut self, files: &Tree) -> Result<(), Failure> {
        let Some(rec) = &mut self.rec else { return Ok(()) };
        let listing = io(self.store[1].files(DEV, &rec.id), "files")?;
        for f in &listing.files {
            let Promise::Sealed { sha256, seq } = &f.promise else { continue };
            let version = if f.path == MANIFEST { *seq } else { f.version };
            let was = rec.sealed.entry((f.path.clone(), version)).or_insert_with(|| sha256.clone());
            if was != sha256 {
                return Err(fail("sealed-bytes", format!("{} is listed with two checksums as version {version}", f.path)));
            }
        }
        for ((path, version), was) in &rec.sealed {
            let Some(bytes) = files.get(path).filter(|b| sha(b) != *was) else { continue };
            let listed = listing.files.iter().find(|f| f.path == *path);
            let same = listed.is_some_and(|f| match f.promise {
                Promise::Sealed { seq, .. } if path == MANIFEST => seq == *version,
                _ => path != MANIFEST && f.version == *version,
            });
            if same {
                let now = String::from_utf8_lossy(bytes);
                return Err(fail(
                    "sealed-bytes",
                    format!("{path} was sealed as version {version} and is now {now:?}, by the same version"),
                ));
            }
        }
        for (c, copy) in rec.copies.iter().enumerate() {
            let Some((was, _)) = copy.done.as_ref().filter(|(_, edits)| *edits == rec.edits) else { continue };
            if !listing.complete {
                return Err(fail("copy-whole", format!("client {c} was told that it has it all, and the recording isn't final any more")));
            }
            let now = whole(&rec.dir, &listing)?;
            if now != *was {
                return Err(fail("copy-whole", format!("client {c} has it all, and then nobody edited it: {}", differ(was, &now))));
            }
        }
        Ok(())
    }

    fn run(&mut self, action: &Act) -> Result<(), Failure> {
        if self.rec.is_none() && !matches!(action, Act::Make | Act::Pass { .. }) {
            return Ok(());
        }
        let writer = self.rec.as_ref().map(|r| r.writer);
        let live = writer == Some(Writer::Live);
        // Only a finished recording is edited, but for an attachment.
        let ended = self.rec.is_some() && !self.read()?.state.is_live();
        match *action {
            Act::Make if self.rec.is_none() => self.make(),
            Act::Sound { sealed } if live => self.sound(sealed),
            Act::Rows if live => self.rows(),
            Act::Segment if live => self.segment(),
            Act::Attach => self.attach(),
            Act::Label if ended => {
                let n = self.next();
                self.rec()?.edits += 1;
                self.update(0, |m, _| m.label = Some(format!("label {n}")))
            }
            Act::Import { crash } if ended => self.import(crash),
            Act::Stop { crash } if live => self.stop(crash),
            Act::Late if writer == Some(Writer::Late) => self.late(),
            Act::Die { torn } if writer != Some(Writer::Gone) => self.die(torn),
            Act::Recover if !live => self.recover(),
            Act::Worker { end } if !live => self.work(end),
            Act::Kill => {
                self.rec()?.job = Job::Idle;
                Ok(())
            }
            Act::Cut if self.rec()?.job == Job::Committed => self.cut(),
            Act::Settle => self.settle(),
            Act::Sweep => self.sweep(),
            Act::Prune => self.prune(),
            Act::Scan => self.scan(),
            Act::Scanned { reclaim } => self.scanned(reclaim),
            Act::Delete { force } if !live => self.delete(force),
            Act::Hold { c, min } => self.hold(c, min),
            Act::Renew { c, min } => self.renew(c, min),
            Act::Release { c, full } => self.release(c, full),
            Act::WrongRelease { c, with } => self.wrong_release(c, with),
            Act::Pass { min } => self.pass(min * MINUTE),
            Act::List { c } => self.list(c),
            Act::Copy { c } => self.copy(c),
            Act::Finish => self.finish(),
            Act::Race => self.race(),
            _ => Ok(()),
        }
    }

    fn check(&mut self) -> Result<(), Failure> {
        let Some(rec) = &self.rec else { return Ok(()) };
        let files = io(tree(&rec.dir), "the recording")?;
        self.check_log()?;
        self.check_holds()?;
        self.check_covers(&files)?;
        self.check_seals(&files)
    }
}

fn set_state(m: &mut Manifest, state: VideoState) {
    if let Some(v) = &mut m.video {
        v.state = state;
    }
}

/// `measure_webm` of `transcode.rs`.
fn measure(m: &mut Manifest, dir: &Path) {
    if let (Some(v), Ok(file)) = (&mut m.video, fs::metadata(dir.join(WEBM))) {
        (v.bytes, v.file) = (file.len(), Some(WEBM.into()));
    }
}

/// The bytes of every file `listing` has.
fn whole(dir: &Path, listing: &Listing) -> Result<Tree, Failure> {
    listing.files.iter().map(|f| Ok((f.path.clone(), io(fs::read(dir.join(&f.path)), &f.path)?))).collect()
}

/// The paths at which two trees aren't the same.
fn differ(copy: &Tree, there: &Tree) -> String {
    let paths: BTreeSet<&String> = copy.keys().chain(there.keys()).filter(|p| copy.get(*p) != there.get(*p)).collect();
    format!("{paths:?} differ")
}

pub struct HoldsHost;

impl Host for HoldsHost {
    type App = Holds;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Holds, Failure> {
        if let Some(bug) = ctx.bug.as_ref().filter(|b| BUGS.iter().all(|(name, _)| name != b)) {
            return Err(fail("open", format!("no planted bug {bug:?}: {BUGS:?}")));
        }
        let scratch = Scratch::new()?;
        let root = scratch.0.join("recordings");
        let log_at = io(log().metadata(), "the log")?.len();
        let store = [RecordingStore::new(&root), RecordingStore::new(&root)];
        let mut holds = Holds { scratch, store, rec: None, now: 0, n: 0, log_at, bug: ctx.bug.clone() };
        holds.make()?;
        Ok(holds)
    }

    fn act(&self, h: &mut Holds, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        h.run(&action)?;
        h.check()?;
        Ok(json!({ "held": h.held(), "there": h.rec.is_some() }))
    }

    fn observe(&self, h: &Holds, _ctx: &HostCtx) -> Option<Value> {
        let rec = h.rec.as_ref()?;
        let files: Vec<String> = tree(&rec.dir).ok()?.into_keys().collect();
        let holds: Vec<&String> = rec.holds.iter().filter(|x| rec.is_live(x, h.now)).map(|x| &x.label).collect();
        Some(json!({ "min": h.now / MINUTE, "files": files, "holds": holds, "worker": format!("{:?}", rec.job) }))
    }
}

pub struct RecordingHoldsTest;

impl Test for RecordingHoldsTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "recording-holds".into(),
            description: Some(
                "a recording's holds against prunes, deletes, the transcode's removal, crashes and two copying clients".into(),
            ),
            max_steps: Some(20),
            bug: Some(BUG.into()),
            hosts: vec!["holds".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("holds", HoldsHost)
    }

    fn state(&self) {}

    /// Only what does something now: a sequence is short, and a recording's life long.
    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let app = w.app::<Holds>("holds");
        let mut c = Vec::new();
        let mut add = |weight: u32, act: Act| c.push(Choice::exact(act).weight(weight));
        for min in [5, 30, 90, -45] {
            add(1, Act::Pass { min });
        }
        let Some(rec) = &app.rec else {
            add(8, Act::Make);
            return c;
        };
        if rec.writer == Writer::Live {
            add(2, Act::Sound { sealed: true });
            add(1, Act::Sound { sealed: false });
            add(1, Act::Rows);
            add(1, Act::Segment);
            add(6, Act::Stop { crash: false });
            add(1, Act::Stop { crash: true });
        } else {
            for (weight, end) in [(8, End::Muxed), (3, End::Kept), (1, End::Failed)] {
                add(weight, Act::Worker { end });
            }
            add(1, Act::Recover);
            add(1, Act::Label);
            add(3, Act::Import { crash: false });
            add(1, Act::Import { crash: true });
            add(1, Act::Settle);
            add(1, Act::Prune);
            add(1, Act::Scan);
            add(1, Act::Delete { force: false });
            add(1, Act::Delete { force: true });
            add(1, Act::Finish);
        }
        if rec.writer == Writer::Late {
            add(4, Act::Late);
        }
        if rec.writer != Writer::Gone {
            add(1, Act::Die { torn: false });
            add(1, Act::Die { torn: true });
        }
        if rec.job != Job::Idle {
            add(1, Act::Kill);
        }
        if rec.job == Job::Committed {
            add(3, Act::Cut);
            add(1, Act::Race);
        }
        if rec.scan.is_some() {
            add(3, Act::Scanned { reclaim: false });
            add(3, Act::Scanned { reclaim: true });
        }
        add(1, Act::Attach);
        add(1, Act::Sweep);
        for (i, copy) in rec.copies.iter().enumerate() {
            add(1, Act::Hold { c: i, min: 60 });
            add(1, Act::Hold { c: i, min: 10 });
            if let Some(mine) = rec.mine[i].map(|m| &rec.holds[m]) {
                add(1, Act::Renew { c: i, min: 60 });
                add(2, Act::Release { c: i, full: false });
                // Most telling where another hold has run out and nobody has seen it.
                let unseen = rec.holds.iter().any(|h| !h.over && !h.released && rec.is_over(h, app.now));
                add(if unseen && rec.is_live(mine, app.now) { 12 } else { 1 }, Act::Release { c: i, full: true });
                for with in [Wrong::Label, Wrong::Short, Wrong::Marked, Wrong::Empty] {
                    add(1, Act::WrongRelease { c: i, with });
                }
            }
            if copy.page.is_some() { add(4, Act::Copy { c: i }) } else { add(2, Act::List { c: i }) }
        }
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("holds", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plays `acts` on a fresh recording: the name of the invariant that broke, and how.
    fn play(bug: Option<&str>, acts: &[Act]) -> Option<(String, String)> {
        let ctx = HostCtx { bug: bug.map(String::from), ..HostCtx::default() };
        let mut holds = HoldsHost.open(&ctx).expect("open");
        acts.iter().find_map(|a| HoldsHost.act(&mut holds, a.clone(), &ctx).err()).map(|f| (f.name.unwrap_or_default(), f.message))
    }

    /// The shortest way to each planted bug.
    fn trace(bug: &str) -> Vec<Act> {
        const STOP: [Act; 2] = [Act::Stop { crash: false }, Act::Late];
        const WORK: Act = Act::Worker { end: End::Muxed };
        const HOLD: Act = Act::Hold { c: 0, min: 10 };
        let after = |acts: &[Act]| [&STOP, acts].concat();
        match bug {
            "remove-after-look" => after(&[WORK, WORK, WORK, WORK, HOLD, WORK]),
            "stale-scan" => after(&[Act::Scan, HOLD, Act::Scanned { reclaim: false }]),
            "hold-for-good" | "quiet-expiry" => after(&[HOLD, Act::Pass { min: 30 }]),
            "full-disk-expiry-lost" => {
                let other = Act::Hold { c: 1, min: 60 };
                after(&[HOLD, other, Act::Pass { min: 30 }, Act::Release { c: 1, full: true }, Act::Sweep])
            }
            "any-id" => vec![HOLD, Act::WrongRelease { c: 0, with: Wrong::Label }],
            "no-withdraw" => after(&[Act::Import { crash: false }, Act::Settle, Act::Import { crash: false }]),
            "early-seal" => {
                let copied = [Act::List { c: 0 }, Act::Copy { c: 0 }];
                let failed = [Act::Stop { crash: false }, WORK, Act::Worker { end: End::Failed }];
                [&failed[..], &copied, &copied, &copied, &[Act::Late]].concat()
            }
            other => panic!("no trace for {other}"),
        }
    }

    /// Each invariant can break, by the bug that is planted for it, and holds on the same trace without.
    #[test]
    fn every_planted_bug_breaks_its_invariant() {
        for (bug, invariant) in BUGS {
            let broke = play(Some(bug), &trace(bug));
            assert_eq!(broke.as_ref().map(|(name, _)| name.as_str()), Some(invariant), "{bug}: {broke:?}");
            assert_eq!(play(None, &trace(bug)), None, "{bug}");
        }
        let broken: BTreeSet<&str> = BUGS.iter().map(|(_, invariant)| *invariant).collect();
        assert_eq!(broken.len(), 6, "an invariant without a bug");
    }
}
