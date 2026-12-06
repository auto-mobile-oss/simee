//! The audio tee's ring file (#1058): what an Android guest plays, as emu's sound card paces it,
//! with the host time of each buffer's first sample, for a recorder in another process.
//!
//! emu writes it in `<avd>/simee/audio-<pid>-tee.ring` while a console `audio tee` hold is on; a
//! recorder reads it (`sim-android`) into a take's `audio/` (`recording::audio::Writer`). The
//! file is the user's own (0600 in the private state directory), so any of the user's processes
//! reads it whichever started emu, and the guest's own audio path is untouched: emu's writer is a
//! tap listener on a thread of its own, so a slow disk drops buffers, never stalls the card.
//!
//! The layout, all little-endian:
//!
//! - a [`HEADER_LEN`]-byte header: [`MAGIC`], the version, the slot count and slot length, the
//!   clock id ([`CLOCK_HOST_MONO`]: `sim_hostclock::mono_ns`), and at [`HEAD_AT`] the head: how
//!   many records have been written whole.
//! - `slots` fixed slots after it. Record `seq` is in slot `seq % slots`: its seq, the host time
//!   of its first frame, the rate, the frame count, flags ([`FLAG_DISCONTINUITY`]), then
//!   interleaved stereo s16 frames.
//!
//! The writer marks a slot's seq [`WRITING`] before it rewrites the slot, sets the seq last, then
//! advances the head. A reader takes a slot only when its seq reads the expected value both before
//! and after the slot's bytes (a seqlock over positional I/O): a slot the writer lapped is counted
//! as lost and the next record read says [`Record::discontinuity`], so the recording starts a new
//! segment there instead of joining audio across the hole. A buffer longer than a slot is split
//! over consecutive slots, each stamped at its own first frame.

use std::io;

/// The file's first bytes.
pub const MAGIC: [u8; 8] = *b"SIMEEAUD";
/// The layout's version: a reader refuses another.
pub const VERSION: u32 = 1;
/// The header's length; the slots follow it.
pub const HEADER_LEN: u64 = 64;
/// Where the head (records written whole, u64) is in the header.
pub const HEAD_AT: u64 = 32;
/// The clock of every stamp: the host's monotonic clock as `sim_hostclock::mono_ns` reads it.
pub const CLOCK_HOST_MONO: u32 = 1;
/// A slot's header: seq, stamp, rate, frames, flags, reserved.
pub const SLOT_HEADER_LEN: usize = 32;
/// The seq of a slot being rewritten.
pub const WRITING: u64 = u64::MAX;
/// The record doesn't continue the one before it (the tee restarted, or buffers were dropped
/// before the file).
pub const FLAG_DISCONTINUITY: u32 = 1;
/// Channels of every record (the card's stereo mixdown, as `recording::audio` keeps it).
pub const CHANNELS: usize = 2;
/// Bytes of one frame.
pub const FRAME_BYTES: usize = CHANNELS * 2;
/// The default slot: 4 KiB, about 10 ms of 48 kHz stereo s16 (one guest period) each.
pub const DEFAULT_SLOT_LEN: u32 = 4096;
/// The default slot count: 1024 slots, 4 MiB, about 10 s of one-period buffers.
pub const DEFAULT_SLOTS: u32 = 1024;

/// The ring's file name in `<avd>/simee/` for emu process `pid`: `audio-<pid>-tee.ring`, named
/// like the display's rings so a crashed emu's is found and removed by its pid.
pub fn file_name(pid: u32) -> String {
    format!("audio-{pid}-tee.ring")
}

/// The emu pid of a ring's file name.
pub fn pid_of(file_name: &str) -> Option<u32> {
    file_name.strip_prefix("audio-")?.strip_suffix("-tee.ring")?.parse().ok()
}

/// Positional reads and writes, so one handle serves the writer and its readers without a
/// cursor (`pread`/`pwrite`; a byte buffer in tests).
pub trait At {
    /// Reads at most `buf.len()` bytes at `offset`; fewer at the end of the file.
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize>;
    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<usize>;
}

#[cfg(any(unix, windows))]
impl At for std::fs::File {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        crate::hostfs::FileExt::read_at(self, buf, offset)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<usize> {
        crate::hostfs::FileExt::write_at(self, buf, offset)
    }
}

/// A file held in memory (tests, and a reader and writer in one process).
#[derive(Clone, Default)]
pub struct MemFile(pub std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl At for MemFile {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        let v = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(v.len());
        let n = buf.len().min(v.len() - start);
        buf[..n].copy_from_slice(&v[start..start + n]);
        Ok(n)
    }

    fn write_at(&self, buf: &[u8], offset: u64) -> io::Result<usize> {
        let mut v = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let start = usize::try_from(offset).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        if v.len() < start + buf.len() {
            v.resize(start + buf.len(), 0);
        }
        v[start..start + buf.len()].copy_from_slice(buf);
        Ok(buf.len())
    }
}

fn read_exact_at(f: &impl At, buf: &mut [u8], offset: u64) -> io::Result<()> {
    let mut done = 0;
    while done < buf.len() {
        match f.read_at(&mut buf[done..], offset + done as u64) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => done += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Reads at `offset` until `buf` is full or the file ends; how much it read.
fn read_up_to(f: &impl At, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    let mut done = 0;
    while done < buf.len() {
        match f.read_at(&mut buf[done..], offset + done as u64) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(done)
}

fn write_all_at(f: &impl At, buf: &[u8], offset: u64) -> io::Result<()> {
    let mut done = 0;
    while done < buf.len() {
        match f.write_at(&buf[done..], offset + done as u64) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => done += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le64(b: &[u8], at: usize) -> u64 {
    let mut w = [0u8; 8];
    w.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(w)
}

/// The header's fixed fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub slots: u32,
    pub slot_len: u32,
}

impl Layout {
    /// Frames one slot holds.
    pub fn slot_frames(&self) -> usize {
        (self.slot_len as usize).saturating_sub(SLOT_HEADER_LEN) / FRAME_BYTES
    }

    fn slot_at(&self, seq: u64) -> u64 {
        HEADER_LEN + (seq % u64::from(self.slots)) * u64::from(self.slot_len)
    }

    /// The header with a head of 0.
    pub fn encode(&self) -> [u8; HEADER_LEN as usize] {
        let mut h = [0u8; HEADER_LEN as usize];
        h[..8].copy_from_slice(&MAGIC);
        h[8..12].copy_from_slice(&VERSION.to_le_bytes());
        h[12..16].copy_from_slice(&self.slots.to_le_bytes());
        h[16..20].copy_from_slice(&self.slot_len.to_le_bytes());
        h[20..24].copy_from_slice(&CLOCK_HOST_MONO.to_le_bytes());
        h
    }

    /// The header's layout, or why it isn't a tee ring this reader knows.
    pub fn decode(h: &[u8]) -> Result<Layout, String> {
        if h.len() < HEADER_LEN as usize || h[..8] != MAGIC {
            return Err("not an audio tee ring".into());
        }
        let (version, clock) = (le32(h, 8), le32(h, 20));
        if version != VERSION {
            return Err(format!("audio tee ring version {version}; this reader knows {VERSION}"));
        }
        if clock != CLOCK_HOST_MONO {
            return Err(format!("audio tee ring clock {clock} is unknown"));
        }
        let layout = Layout { slots: le32(h, 12), slot_len: le32(h, 16) };
        if layout.slots == 0 || layout.slot_frames() == 0 {
            return Err(format!("audio tee ring with {} slots of {} bytes holds nothing", layout.slots, layout.slot_len));
        }
        Ok(layout)
    }
}

/// The time of the frame `frames` after one at `t_mono_ns`, at `rate`.
fn after(t_mono_ns: u64, frames: usize, rate: u32) -> u64 {
    t_mono_ns + (frames as u64 * 1_000_000_000) / u64::from(rate.max(1))
}

/// emu's end: appends records to a ring it has just made.
pub struct Writer<F> {
    file: F,
    layout: Layout,
    head: u64,
    /// The next record says it doesn't continue the last (set by [`Writer::create`] and
    /// [`Writer::gap`]).
    gap: bool,
    slot: Vec<u8>,
}

impl<F: At> Writer<F> {
    /// Writes the header (head 0) at the start of `file`, which must be empty or the tee's own.
    pub fn create(file: F, layout: Layout) -> io::Result<Writer<F>> {
        Layout::decode(&layout.encode()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        write_all_at(&file, &layout.encode(), 0)?;
        Ok(Writer { file, layout, head: 0, gap: true, slot: Vec::with_capacity(layout.slot_len as usize) })
    }

    /// Records written whole.
    pub fn head(&self) -> u64 {
        self.head
    }

    /// Buffers were lost before the file (a full queue): the next record doesn't continue the last.
    pub fn gap(&mut self) {
        self.gap = true;
    }

    /// Appends interleaved stereo s16 `pcm` at `rate` whose first frame plays at `t_mono_ns`,
    /// over as many slots as it needs. A trailing partial frame is dropped.
    pub fn push(&mut self, t_mono_ns: u64, rate: u32, pcm: &[i16]) -> io::Result<()> {
        let per = self.layout.slot_frames();
        let frames = pcm.len() / CHANNELS;
        let mut done = 0;
        while done < frames {
            let n = per.min(frames - done);
            let seq = self.head;
            let at = self.layout.slot_at(seq);
            write_all_at(&self.file, &WRITING.to_le_bytes(), at)?;
            self.slot.clear();
            self.slot.extend_from_slice(&WRITING.to_le_bytes());
            self.slot.extend_from_slice(&after(t_mono_ns, done, rate).to_le_bytes());
            self.slot.extend_from_slice(&rate.to_le_bytes());
            self.slot.extend_from_slice(&(n as u32).to_le_bytes());
            self.slot.extend_from_slice(&(if self.gap { FLAG_DISCONTINUITY } else { 0 }).to_le_bytes());
            self.slot.extend_from_slice(&[0; 4]);
            for s in &pcm[done * CHANNELS..(done + n) * CHANNELS] {
                self.slot.extend_from_slice(&s.to_le_bytes());
            }
            write_all_at(&self.file, &self.slot[8..], at + 8)?;
            write_all_at(&self.file, &seq.to_le_bytes(), at)?;
            self.head = seq + 1;
            write_all_at(&self.file, &self.head.to_le_bytes(), HEAD_AT)?;
            self.gap = false;
            done += n;
        }
        Ok(())
    }
}

/// One record read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub seq: u64,
    /// The host time of its first frame (`sim_hostclock::mono_ns`).
    pub t_mono_ns: u64,
    pub rate: u32,
    /// Interleaved stereo s16.
    pub pcm: Vec<i16>,
    /// It doesn't continue the record before it: the writer said so, or records between were lost.
    pub discontinuity: bool,
}

/// A recorder's end: the records written after it opened, in order.
pub struct Reader<F> {
    file: F,
    layout: Layout,
    next: u64,
    lost: u64,
    gap: bool,
    slot: Vec<u8>,
}

impl<F: At> Reader<F> {
    /// Opens a ring at its head: what the guest plays from now on.
    pub fn open(file: F) -> Result<Reader<F>, String> {
        let mut h = [0u8; HEADER_LEN as usize];
        read_exact_at(&file, &mut h, 0).map_err(|e| format!("audio tee ring header: {e}"))?;
        let layout = Layout::decode(&h)?;
        let next = le64(&h, HEAD_AT as usize);
        Ok(Reader { file, layout, next, lost: 0, gap: false, slot: vec![0; layout.slot_len as usize] })
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// Records the writer lapped before they were read.
    pub fn lost(&self) -> u64 {
        self.lost
    }

    fn head(&self) -> io::Result<u64> {
        let mut b = [0u8; 8];
        read_exact_at(&self.file, &mut b, HEAD_AT)?;
        Ok(u64::from_le_bytes(b))
    }

    /// The next record, or `None` when the reader has caught up with the writer.
    pub fn read_next(&mut self) -> io::Result<Option<Record>> {
        loop {
            let head = self.head()?;
            if self.next >= head {
                return Ok(None);
            }
            let slots = u64::from(self.layout.slots);
            if head - self.next > slots {
                // Lapped: the oldest still whole is `head - slots`.
                self.lost += head - slots - self.next;
                self.next = head - slots;
                self.gap = true;
            }
            let seq = self.next;
            let at = self.layout.slot_at(seq);
            self.next += 1;
            // The file ends where the last record written does, so a slot may read short.
            let got = read_up_to(&self.file, &mut self.slot, at)?;
            let frames = if got >= SLOT_HEADER_LEN { (le32(&self.slot, 20) as usize).min(self.layout.slot_frames()) } else { 0 };
            let whole = got >= SLOT_HEADER_LEN + frames * FRAME_BYTES && le64(&self.slot, 0) == seq;
            let mut again = [0u8; 8];
            if !whole || read_exact_at(&self.file, &mut again, at).is_err() || u64::from_le_bytes(again) != seq {
                // Rewritten under the read: lost, and what follows doesn't continue what came before.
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

#[cfg(test)]
mod tests;
