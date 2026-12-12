//! `audio-tee`: the audio tee ring's seqlock (`crates/sim-core/src/audio_tee.rs`), a
//! `Writer` and a `Reader` over one `MemFile`, with the writer racing the reader.
//!
//! The ring is the contract between emu and the recorder: a record is read whole or counted lost,
//! never torn. A real thread race would replay only sometimes, so this model has no threads: it
//! schedules the interleaving itself. Both ends run on the model's thread over `Tap`s, a `MemFile`
//! that counts its positional calls (and serves a read in 64-byte pieces, as `pread` may) and, at
//! a call the action named, runs the other end first: a reader draining in the middle of a push,
//! or the writer pushing a burst in the middle of a read of one slot. The same token replays the
//! same interleaving every time.
//!
//! Every sample of a record is tagged with its seq and its stamp is derived from it, so a record
//! built from two writes shows. Actions: `Push { n, long, mid }` (a buffer of 1 to 64 frames, or
//! longer than a slot when `long`, with a reader draining after the `mid`th write call of the
//! push), `Gap`, `Read { r }` (the reader drains; `r` picks the read call after which the writer
//! pushes a burst of one slot or of the whole ring, or none), `Lap` (a burst of pushes past the slot count).
//!
//! `--plant-bug` (`no-second-seq-check`): the reader is a copy of `Reader::read_next` that never
//! reads the slot's seq again after its bytes, so a slot rewritten under the read is returned
//! with the old seq and the new writer's samples.
//!
//! Invariants: `never-torn`: every record read has all its samples tagged with its own seq, its
//! stamp and its rate; `accounting`: records read plus `lost()` never exceed the head, equal it
//! when the reader has caught up, and seqs only grow; `discontinuity-after-loss`: a record has
//! `discontinuity` exactly when a seq before it was skipped or the writer said `gap` before it.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_core::audio_tee::{
    At, CHANNELS, FLAG_DISCONTINUITY, FRAME_BYTES, HEAD_AT, HEADER_LEN, Layout, MemFile, Reader, Record, SLOT_HEADER_LEN, Writer,
};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "no-second-seq-check";
const SLOTS: u32 = 4;
const SLOT_FRAMES: usize = 64;
const RATE: u32 = 48_000;
/// A reader's read of a slot arrives in pieces this long, so the writer can step in between.
const PIECE: usize = 64;

const LAYOUT: Layout = Layout { slots: SLOTS, slot_len: (SLOT_HEADER_LEN + SLOT_FRAMES * FRAME_BYTES) as u32 };

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Push { n: u8, long: bool, mid: Option<u8> },
    Gap,
    Read { r: u8 },
    Lap,
}

/// The sample every channel of record `seq` carries.
fn tag(seq: u64) -> i16 {
    (seq % 0x7000) as i16 + 1
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Writer,
    Reader,
}

struct TapState {
    side: Side,
    calls: AtomicUsize,
    /// Call numbers (1-based, since the last reset) after which the other end runs.
    fire: Mutex<Vec<usize>>,
    core: OnceLock<Weak<Core>>,
}

/// A `MemFile` that counts its calls and runs the other end after the ones armed.
#[derive(Clone)]
struct Tap {
    file: MemFile,
    st: Arc<TapState>,
}

impl Tap {
    fn new(file: MemFile, side: Side) -> Tap {
        Tap { file, st: Arc::new(TapState { side, calls: AtomicUsize::new(0), fire: Mutex::new(Vec::new()), core: OnceLock::new() }) }
    }

    /// Counts from zero and runs the other end after call `after` (1-based), when there is one.
    fn arm(&self, after: Option<usize>) {
        self.st.calls.store(0, Ordering::SeqCst);
        *self.st.fire.lock().unwrap_or_else(|e| e.into_inner()) = after.into_iter().collect();
    }

    fn tick(&self) {
        let n = self.st.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let hit = {
            let mut f = self.st.fire.lock().unwrap_or_else(|e| e.into_inner());
            f.iter().position(|&i| i == n).map(|p| f.remove(p)).is_some()
        };
        if hit && let Some(core) = self.st.core.get().and_then(Weak::upgrade) {
            match self.st.side {
                Side::Writer => core.drain(),
                Side::Reader => core.burst(core.burst.load(Ordering::SeqCst)),
            }
        }
    }
}

impl At for Tap {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let len = buf.len().min(PIECE);
        let n = self.file.read_at(&mut buf[..len], offset)?;
        self.tick();
        Ok(n)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<usize> {
        let n = self.file.write_at(buf, offset)?;
        self.tick();
        Ok(n)
    }
}

/// `Reader::read_next` without the second look at the slot's seq (`--plant-bug`).
struct Planted {
    file: Tap,
    next: u64,
    lost: u64,
    gap: bool,
    slot: Vec<u8>,
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le64(b: &[u8], at: usize) -> u64 {
    let mut w = [0u8; 8];
    w.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(w)
}

fn read_up_to(f: &Tap, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    let mut done = 0;
    while done < buf.len() {
        match f.read_at(&mut buf[done..], offset + done as u64)? {
            0 => break,
            n => done += n,
        }
    }
    Ok(done)
}

impl Planted {
    fn head(&self) -> io::Result<u64> {
        let mut b = [0u8; 8];
        if read_up_to(&self.file, &mut b, HEAD_AT)? < 8 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(u64::from_le_bytes(b))
    }

    fn read_next(&mut self) -> io::Result<Option<Record>> {
        loop {
            let head = self.head()?;
            if self.next >= head {
                return Ok(None);
            }
            let slots = u64::from(SLOTS);
            if head - self.next > slots {
                self.lost += head - slots - self.next;
                self.next = head - slots;
                self.gap = true;
            }
            let seq = self.next;
            let at = HEADER_LEN + (seq % slots) * u64::from(LAYOUT.slot_len);
            self.next += 1;
            let got = read_up_to(&self.file, &mut self.slot, at)?;
            let frames = if got >= SLOT_HEADER_LEN { (le32(&self.slot, 20) as usize).min(SLOT_FRAMES) } else { 0 };
            if !(got >= SLOT_HEADER_LEN + frames * FRAME_BYTES && le64(&self.slot, 0) == seq) {
                self.lost += 1;
                self.gap = true;
                continue;
            }
            let pcm = self.slot[SLOT_HEADER_LEN..SLOT_HEADER_LEN + frames * FRAME_BYTES]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| i16::from_le_bytes(*b))
                .collect();
            let discontinuity = std::mem::take(&mut self.gap) || le32(&self.slot, 24) & FLAG_DISCONTINUITY != 0;
            return Ok(Some(Record { seq, t_mono_ns: le64(&self.slot, 8), rate: le32(&self.slot, 16), pcm, discontinuity }));
        }
    }
}

enum Rd {
    Real(Reader<Tap>),
    Planted(Planted),
}

impl Rd {
    fn read_next(&mut self) -> io::Result<Option<Record>> {
        match self {
            Rd::Real(r) => r.read_next(),
            Rd::Planted(p) => p.read_next(),
        }
    }

    fn lost(&self) -> u64 {
        match self {
            Rd::Real(r) => r.lost(),
            Rd::Planted(p) => p.lost,
        }
    }
}

/// What the writer wrote and the reader has seen.
#[derive(Default)]
struct Book {
    /// Each seq's stamp and frame count.
    recs: HashMap<u64, (u64, usize)>,
    /// Seqs the writer said don't continue the record before.
    flagged: HashSet<u64>,
    read: u64,
    prev: Option<u64>,
    /// The first invariant broken.
    breach: Option<(&'static str, String)>,
}

impl Book {
    fn breach(&mut self, name: &'static str, msg: String) {
        self.breach.get_or_insert((name, msg));
    }
}

pub struct Core {
    file: MemFile,
    writer: Mutex<Writer<Tap>>,
    reader: Mutex<Rd>,
    wtap: Tap,
    rtap: Tap,
    book: Mutex<Book>,
    /// Pushes the writer makes inside a read.
    burst: AtomicUsize,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Core {
    fn head_in_file(&self) -> u64 {
        let mut b = [0u8; 8];
        let _ = self.file.read_at(&mut b, HEAD_AT);
        u64::from_le_bytes(b)
    }

    /// A buffer of `frames` frames, tagged by the seq of the slot each frame lands in.
    fn push(&self, frames: usize) {
        let mut w = lock(&self.writer);
        let seq0 = w.head();
        let t0 = seq0 * 1_000_000_000;
        {
            let mut book = lock(&self.book);
            for j in 0..frames.div_ceil(SLOT_FRAMES) {
                let n = SLOT_FRAMES.min(frames - j * SLOT_FRAMES);
                let t = t0 + (j * SLOT_FRAMES) as u64 * 1_000_000_000 / u64::from(RATE);
                book.recs.insert(seq0 + j as u64, (t, n));
            }
        }
        let pcm: Vec<i16> = (0..frames * CHANNELS).map(|s| tag(seq0 + (s / CHANNELS / SLOT_FRAMES) as u64)).collect();
        if let Err(e) = w.push(t0, RATE, &pcm) {
            lock(&self.book).breach("accounting", format!("push failed: {e}"));
        }
    }

    fn burst(&self, n: usize) {
        for _ in 0..n {
            self.push(SLOT_FRAMES);
        }
    }

    fn gap(&self) {
        let mut w = lock(&self.writer);
        lock(&self.book).flagged.insert(w.head());
        w.gap();
    }

    /// The reader reads until it has caught up with the file's head, checking each record.
    fn drain(&self) {
        let mut r = lock(&self.reader);
        loop {
            let before = self.head_in_file();
            let got = r.read_next();
            let head = self.head_in_file();
            let mut book = lock(&self.book);
            let rec = match got {
                Ok(Some(rec)) => rec,
                // The writer pushed during the read: the reader answered for the head it saw.
                Ok(None) if head != before => continue,
                Ok(None) => {
                    if book.read + r.lost() != head {
                        let msg = format!("caught up at head {head} with {} read and {} lost", book.read, r.lost());
                        book.breach("accounting", msg);
                    }
                    return;
                }
                Err(e) => {
                    book.breach("accounting", format!("read failed: {e}"));
                    return;
                }
            };
            check(&mut book, &rec);
            if book.read + r.lost() > head {
                let msg = format!("{} read and {} lost exceed head {head}", book.read, r.lost());
                book.breach("accounting", msg);
            }
            if book.breach.is_some() {
                return;
            }
        }
    }
}

fn check(book: &mut Book, rec: &Record) {
    let Some(&(t, frames)) = book.recs.get(&rec.seq) else {
        book.breach("never-torn", format!("seq {} was never written", rec.seq));
        return;
    };
    if rec.rate != RATE || rec.t_mono_ns != t || rec.pcm.len() != frames * CHANNELS {
        let msg = format!(
            "seq {}: rate {}, stamp {} and {} samples; wrote {RATE}, {t} and {}",
            rec.seq,
            rec.rate,
            rec.t_mono_ns,
            rec.pcm.len(),
            frames * CHANNELS
        );
        book.breach("never-torn", msg);
        return;
    }
    if let Some((i, s)) = rec.pcm.iter().enumerate().find(|&(_, &s)| s != tag(rec.seq)) {
        let msg = format!("seq {} sample {i} is {s}, tagged {}: a record of another seq", rec.seq, tag(rec.seq));
        book.breach("never-torn", msg);
        return;
    }
    if book.prev.is_some_and(|p| rec.seq <= p) {
        let msg = format!("seq {} read after seq {}", rec.seq, book.prev.unwrap_or(0));
        book.breach("accounting", msg);
        return;
    }
    let expect = rec.seq != book.prev.map_or(0, |p| p + 1) || book.flagged.contains(&rec.seq);
    if rec.discontinuity != expect {
        let msg = format!("seq {} after {:?} has discontinuity {}, expected {expect}", rec.seq, book.prev, rec.discontinuity);
        book.breach("discontinuity-after-loss", msg);
        return;
    }
    book.read += 1;
    book.prev = Some(rec.seq);
}

pub struct TeeHost;

impl Host for TeeHost {
    type App = Arc<Core>;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Arc<Core>, Failure> {
        let file = MemFile::default();
        let (wtap, rtap) = (Tap::new(file.clone(), Side::Writer), Tap::new(file.clone(), Side::Reader));
        let io_err = |what: &str, e: String| Failure::assert("open", format!("{what}: {e}"));
        let writer = Writer::create(wtap.clone(), LAYOUT).map_err(|e| io_err("create", e.to_string()))?;
        let reader = if ctx.bug.as_deref() == Some(BUG) {
            Rd::Planted(Planted { file: rtap.clone(), next: 0, lost: 0, gap: false, slot: vec![0; LAYOUT.slot_len as usize] })
        } else {
            Rd::Real(Reader::open(rtap.clone()).map_err(|e| io_err("open", e))?)
        };
        let mut book = Book::default();
        // `create` says the first record doesn't continue anything.
        book.flagged.insert(0);
        let core = Arc::new(Core {
            file,
            writer: Mutex::new(writer),
            reader: Mutex::new(reader),
            wtap,
            rtap,
            book: Mutex::new(book),
            burst: AtomicUsize::new(0),
        });
        for t in [&core.wtap, &core.rtap] {
            let _ = t.st.core.set(Arc::downgrade(&core));
        }
        Ok(core)
    }

    fn act(&self, core: &mut Arc<Core>, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let reply = match action {
            Act::Push { n, long, mid } => {
                let frames = usize::from(n) % SLOT_FRAMES + 1 + if long { SLOT_FRAMES * (1 + usize::from(n >> 6)) } else { 0 };
                // Each slot takes four writes: the marker, the body, the seq, the head.
                core.wtap.arm(mid.map(|m| usize::from(m) % (4 * frames.div_ceil(SLOT_FRAMES)) + 1));
                core.push(frames);
                core.wtap.arm(None);
                json!({ "pushed": frames })
            }
            Act::Gap => {
                core.gap();
                json!({ "gap": true })
            }
            Act::Lap => {
                core.burst(usize::try_from(SLOTS).unwrap_or(4) + 1);
                json!({ "lap": true })
            }
            Act::Read { r } => {
                // The reader's calls in a record: the head, five pieces of the slot, the seq again.
                let k = usize::from(r) % 9;
                core.burst.store(if usize::from(r) / 9 % 2 == 0 { 1 } else { SLOTS as usize }, Ordering::SeqCst);
                core.rtap.arm((k < 8).then_some(k + 1));
                core.drain();
                core.rtap.arm(None);
                json!({ "read": true })
            }
        };
        if let Some((name, msg)) = lock(&core.book).breach.clone() {
            return Err(Failure::assert(name, msg));
        }
        Ok(reply)
    }

    fn observe(&self, core: &Arc<Core>, _ctx: &HostCtx) -> Option<Value> {
        let book = lock(&core.book);
        Some(json!({ "head": core.head_in_file(), "read": book.read, "lost": lock(&core.reader).lost() }))
    }
}

pub struct AudioTeeTest;

impl Test for AudioTeeTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "audio-tee".into(),
            description: Some("sim_core::audio_tee: a writer racing a reader over one ring; records are lost, never torn".into()),
            max_steps: Some(10),
            bug: Some(BUG.into()),
            hosts: vec!["tee".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("tee", TeeHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c =
            vec![Choice::exact(Act::Gap), Choice::exact(Act::Lap).weight(2), Choice::exact(Act::Push { n: 63, long: true, mid: None })];
        for mid in [None, Some(0), Some(1), Some(2), Some(3)] {
            c.push(Choice::exact(Act::Push { n: 10, long: false, mid }).weight(2));
        }
        // Every call of a read, with a burst of one push or of the whole ring; and a read nothing
        // interrupts.
        for r in 0..18u8 {
            c.push(Choice::exact(Act::Read { r }));
        }
        c.push(Choice::exact(Act::Read { r: 8 }).weight(4));
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("tee", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
