//! Cuts a take's access units into `video/`: `init.mp4`, `seg-<n>.m4s` (about two GOPs, cut at an
//! IDR) and `index.jsonl`, one line per sealed segment, written after its segment, so a reader that
//! trusts the index never sees a half-written segment (docs/design/record-playback.md "Segments").
//!
//! Times are nanoseconds on the recording clock (from the take's origin); the muxer's `tfdt` is
//! the segment's first sample on that clock, so `Video::tfdt_base_ns` is 0. [`Cutter`] is the
//! cutting in memory, shared with the ring (#1049), whose saves [`write_saved`] writes: their
//! `tfdt` stay on the ring's clock and `tfdt_base_ns` is the saved origin on it.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use sim_core::hostfs::FileExt;
use sim_core::perf::{private_dir, private_file};
use sim_encode::annexb::{self, NAL_PPS, NAL_SPS};
use sim_encode::stream::AccessUnit;
use sim_recording::fmp4::{self, Fmp4Muxer, Sample};
use sim_recording::playback::segment_pictures;
use sim_recording::recording::files::Sealed;
use sim_recording::recording::{Manifest, SEGMENT_NS, ring};

/// A segment is cut at the first IDR once it holds this much: two 1 s GOPs, less what jitter in
/// their timestamps can take off.
const CUT_AFTER_NS: u64 = SEGMENT_NS - SEGMENT_NS / 4;

/// One line of `video/index.jsonl`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct IndexLine {
    pub seq: u32,
    /// The first sample's time.
    pub t_ns: u64,
    /// Where the segment ends: the next segment's first sample, or the last sample's own span.
    pub end_ns: u64,
    pub bytes: u64,
    /// Every IDR in the segment (the first is `t_ns`).
    pub idr_t_ns: Vec<u64>,
    /// Samples in the segment.
    pub samples: u32,
    /// The init segment this one needs, when it isn't `init.mp4` (the SPS or PPS changed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub init: Option<String>,
}

#[derive(Clone)]
struct Pending {
    unit: Arc<AccessUnit>,
    t_ns: u64,
}

/// The SPS and PPS of an IDR, and the picture size the SPS says.
pub(super) struct ParameterSets {
    sps: Vec<u8>,
    pps: Vec<u8>,
    size: (u32, u32),
}

pub(super) fn parameter_sets(unit: &AccessUnit) -> Option<ParameterSets> {
    let (mut sps, mut pps) = (None, None);
    for nal in annexb::annex_b_units(&unit.data) {
        match annexb::nal_type(nal) {
            NAL_SPS => sps = Some(nal.to_vec()),
            NAL_PPS => pps = Some(nal.to_vec()),
            _ => {}
        }
    }
    let (sps, pps) = (sps?, pps?);
    let size = fmp4::sps_size(&sps)?;
    Some(ParameterSets { sps, pps, size })
}

/// Where a run of samples is muxed: the muxer, the next segment's number and the init segment in
/// force. Cloned to mux the open segment of a ring without disturbing it.
#[derive(Clone)]
struct Muxing {
    muxer: Fmp4Muxer,
    next_seq: u32,
    init: Arc<[u8]>,
}

/// One segment cut from the stream, still in memory.
pub(super) struct Cut {
    pub seq: u32,
    pub t_ns: u64,
    pub end_ns: u64,
    pub idr_t_ns: Vec<u64>,
    pub samples: u32,
    pub media: Vec<u8>,
    /// The init segment this one needs.
    pub init: Arc<[u8]>,
}

impl Cut {
    pub fn into_ring(self) -> ring::Segment {
        ring::Segment {
            t_ns: self.t_ns,
            end_ns: self.end_ns,
            idr_t_ns: self.idr_t_ns,
            samples: self.samples,
            media: Arc::from(self.media),
            init: self.init,
        }
    }
}

/// Cuts access units into segments (about two GOPs, cut at an IDR) in memory: what a take writes
/// to `video/` and a ring keeps.
pub(super) struct Cutter {
    mux: Muxing,
    pending: Vec<Pending>,
}

/// A copy of a cutter's open segment, muxed apart from it ([`Cutter::open_run`]).
pub(super) struct OpenRun {
    mux: Muxing,
    pending: Vec<Pending>,
}

impl OpenRun {
    /// The open segment as cut segments, ending one frame gap after its last sample.
    pub fn seal(mut self) -> Result<Vec<Cut>, String> {
        let Some(last) = self.pending.last().map(|p| p.t_ns) else { return Ok(Vec::new()) };
        let end = last + gap(&self.pending);
        let mut out = Vec::new();
        mux_run(&mut self.mux, std::mem::take(&mut self.pending), end, &mut out)?;
        Ok(out)
    }
}

fn gap(pending: &[Pending]) -> u64 {
    match pending {
        [.., a, b] => b.t_ns.saturating_sub(a.t_ns),
        _ => 0,
    }
}

impl Cutter {
    /// A cutter for a stream whose first unit is `unit` (an IDR with its SPS and PPS), and the
    /// picture's size.
    pub fn new(unit: &AccessUnit) -> Result<(Cutter, (u32, u32)), String> {
        let ParameterSets { sps, pps, size: (w, h) } = parameter_sets(unit)
            .ok_or_else(|| "the encoder's first access unit has no readable SPS and PPS, so there is no init segment".to_owned())?;
        let mut muxer = Fmp4Muxer::new(
            u16::try_from(w).map_err(|_| format!("a {w} px wide picture"))?,
            u16::try_from(h).map_err(|_| format!("a {h} px tall picture"))?,
            fmp4::TIMESCALE,
        );
        let init = muxer.init(&sps, &pps).map_err(|e| e.to_string())?;
        Ok((Cutter { mux: Muxing { muxer, next_seq: 0, init: Arc::from(init) }, pending: Vec::new() }, (w, h)))
    }

    /// The first init segment (before any segment changed it).
    pub fn first_init(&self) -> Arc<[u8]> {
        self.mux.init.clone()
    }

    /// Takes the next unit (at `t_ns`, never before the last one's). A keyframe that arrives once
    /// the segment holds enough seals it first.
    pub fn push(&mut self, unit: Arc<AccessUnit>, t_ns: u64) -> Result<Vec<Cut>, String> {
        let mut sealed = Vec::new();
        if unit.keyframe && self.pending.first().is_some_and(|first| t_ns.saturating_sub(first.t_ns) >= CUT_AFTER_NS) {
            sealed = self.seal(t_ns)?;
        }
        if self.pending.is_empty() && !unit.keyframe {
            // Before the first IDR of a segment: nothing to hang it on (the hub starts at one).
            return Ok(sealed);
        }
        self.pending.push(Pending { unit, t_ns });
        Ok(sealed)
    }

    /// Seals what is held, ending at `end_ns` (the stop, or the next segment's start).
    pub fn seal(&mut self, end_ns: u64) -> Result<Vec<Cut>, String> {
        let samples = std::mem::take(&mut self.pending);
        let mut out = Vec::new();
        mux_run(&mut self.mux, samples, end_ns, &mut out)?;
        Ok(out)
    }

    /// The end of a final segment whose last sample is at `last_t_ns`: one more frame gap.
    pub fn final_end(&self, last_t_ns: u64) -> u64 {
        last_t_ns + gap(&self.pending)
    }

    #[cfg(test)]
    pub fn held(&self) -> usize {
        self.pending.len()
    }

    pub fn last_t_ns(&self) -> Option<u64> {
        self.pending.last().map(|p| p.t_ns)
    }

    /// A copy of the open segment (the units are shared, not copied), to mux apart.
    pub fn open_run(&self) -> OpenRun {
        OpenRun { mux: self.mux.clone(), pending: self.pending.clone() }
    }
}

/// Muxes `samples` as the next segment (two, when the encoder changed its parameter sets at an
/// IDR inside them).
fn mux_run(mux: &mut Muxing, samples: Vec<Pending>, end_ns: u64, out: &mut Vec<Cut>) -> Result<(), String> {
    if samples.is_empty() {
        return Ok(());
    }
    let run: Vec<Sample<'_>> = samples.iter().map(|p| Sample { annexb: &p.unit.data, pts_ns: p.t_ns, keyframe: p.unit.keyframe }).collect();
    let seq = mux.next_seq;
    let made = match mux.muxer.segment(&run, seq + 1) {
        Ok(made) => made,
        // The encoder changed its parameter sets at an IDR inside this run: cut there.
        Err(fmp4::Error::ParameterSetsChangedMidSegment { index }) if index > 0 => {
            drop(run);
            let mut head = samples;
            let tail = head.split_off(index);
            let split = tail[0].t_ns;
            mux_run(mux, head, split, out)?;
            return mux_run(mux, tail, end_ns, out);
        }
        Err(e) => return Err(format!("segment {seq}: {e}")),
    };
    if let Some(bytes) = made.new_init {
        mux.init = Arc::from(bytes);
    }
    mux.next_seq += 1;
    out.push(Cut {
        seq,
        t_ns: samples[0].t_ns,
        end_ns: end_ns.max(samples.last().map_or(0, |p| p.t_ns)),
        idr_t_ns: samples.iter().filter(|p| p.unit.keyframe).map(|p| p.t_ns).collect(),
        samples: samples.len() as u32,
        media: made.media,
        init: mux.init.clone(),
    });
    Ok(())
}

/// A take's `video/`: the cutter's segments written as they seal.
pub(super) struct Segmenter {
    dir: PathBuf,
    cutter: Cutter,
    index: Index,
    /// The init segment that the index has in force: a segment that needs another one brings it.
    init: Arc<[u8]>,
    /// The lines of segments that were written in a call that failed, until they are returned.
    untold: Vec<IndexLine>,
    /// What has been written: segment bytes, and the end of the last sealed one.
    pub bytes: u64,
    pub sealed: u32,
    pub end_ns: u64,
    /// The files written since [`Segmenter::take_closed`], with their checksums; `None` when nobody asked.
    closed: Option<Vec<Sealed>>,
}

impl Segmenter {
    /// Makes `<take>/video/` with its `init.mp4` for the first IDR's parameter sets.
    pub fn create(take_dir: &Path, unit: &AccessUnit) -> Result<(Segmenter, (u32, u32)), String> {
        let (cutter, size) = Cutter::new(unit)?;
        let dir = take_dir.join("video");
        let io = |what: &'static str| move |e: io::Error| format!("{what}: {e}");
        private_dir(&dir).map_err(io("video directory"))?;
        let init = cutter.first_init();
        write_new(&dir.join("init.mp4"), &init).map_err(io("init.mp4"))?;
        let index = Index::open(&dir).map_err(io("index.jsonl"))?;
        let bytes = init.len() as u64;
        Ok((Segmenter { dir, cutter, index, init, untold: Vec::new(), bytes, sealed: 0, end_ns: 0, closed: None }, size))
    }

    /// Keeps the checksum of each file it writes from here on, and of `init.mp4`, for [`Segmenter::take_closed`].
    pub fn sealing(mut self) -> Segmenter {
        self.closed = Some(vec![Sealed::of_bytes("video/init.mp4", &self.cutter.first_init())]);
        self
    }

    /// The files that were written whole since the last call, by their paths in the recording.
    pub fn take_closed(&mut self) -> Vec<Sealed> {
        self.closed.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// The lines of the segments that were written all the same by a call that failed.
    pub fn take_untold(&mut self) -> Vec<IndexLine> {
        std::mem::take(&mut self.untold)
    }

    /// Takes the next unit (at `t_ns`, never before the last one's). A keyframe that arrives once
    /// the segment holds enough seals it first; the sealed segment's index line is returned.
    pub fn push(&mut self, unit: Arc<AccessUnit>, t_ns: u64) -> Result<Vec<IndexLine>, String> {
        let cuts = self.cutter.push(unit, t_ns)?;
        self.write(cuts)
    }

    /// Seals what is held, ending at `end_ns` (the stop, or the next segment's start).
    pub fn seal(&mut self, end_ns: u64) -> Result<Vec<IndexLine>, String> {
        let cuts = self.cutter.seal(end_ns)?;
        self.write(cuts)
    }

    /// The end of a final segment whose last sample is at `last_t_ns`: one more frame gap.
    pub fn final_end(&self, last_t_ns: u64) -> u64 {
        self.cutter.final_end(last_t_ns)
    }

    #[cfg(test)]
    pub fn held(&self) -> usize {
        self.cutter.held()
    }

    pub fn last_t_ns(&self) -> Option<u64> {
        self.cutter.last_t_ns()
    }

    /// Writes each of `cuts`, also after one that couldn't be: a segment is a gap, and the next one that
    /// needs its init segment brings it.
    fn write(&mut self, cuts: Vec<Cut>) -> Result<Vec<IndexLine>, String> {
        let mut failed = None;
        for cut in cuts {
            let line = cut.line(0, cut.init != self.init);
            let bytes = match write_cut(&self.dir, &mut self.index, &line, &cut.media, &cut.init) {
                Ok(bytes) => bytes,
                Err(e) => {
                    failed.get_or_insert(e);
                    continue;
                }
            };
            if let Some(closed) = self.closed.as_mut() {
                let init = line.init.as_ref().map(|name| Sealed::of_bytes(&format!("video/{name}"), &cut.init));
                closed.extend(init);
                closed.push(Sealed::of_bytes(&format!("video/{}", segment_file(line.seq)), &cut.media));
            }
            self.sealed += 1;
            self.bytes += bytes;
            self.end_ns = line.end_ns;
            self.init = cut.init;
            self.untold.push(line);
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(self.take_untold()),
        }
    }
}

impl Cut {
    /// Its index line, with times `base_ns` earlier than its own.
    fn line(&self, base_ns: u64, new_init: bool) -> IndexLine {
        IndexLine {
            seq: self.seq,
            t_ns: self.t_ns - base_ns,
            end_ns: self.end_ns - base_ns,
            bytes: self.media.len() as u64,
            idr_t_ns: self.idr_t_ns.iter().map(|t| t - base_ns).collect(),
            samples: self.samples,
            init: new_init.then(|| format!("init-{:06}.mp4", self.seq)),
        }
    }
}

fn segment_file(seq: u32) -> String {
    format!("seg-{seq:06}.m4s")
}

/// `video/index.jsonl` while it is written.
struct Index {
    file: File,
    /// Where its whole lines end.
    end: u64,
}

impl Index {
    fn open(video: &Path) -> io::Result<Index> {
        let file = private_file().write(true).create(true).truncate(false).open(video.join("index.jsonl"))?;
        let end = file.metadata()?.len();
        Ok(Index { file, end })
    }

    /// Adds `line`, or leaves the index as it was: behind a torn line the next one couldn't be read.
    fn add(&mut self, line: &IndexLine) -> io::Result<()> {
        let mut text = serde_json::to_vec(line)?;
        text.push(b'\n');
        // Also what a write that failed left when it couldn't be cut off then.
        self.file.set_len(self.end)?;
        put(&text, |bytes| self.file.write_all_at(bytes, self.end)).inspect_err(|_| {
            let _ = self.file.set_len(self.end);
        })?;
        self.end += text.len() as u64;
        Ok(())
    }
}

/// Writes one segment's `media` (and `init`, when its line names a new one) into `video/`, then
/// its index line; the bytes written. On an error nothing of the segment stays.
fn write_cut(dir: &Path, index: &mut Index, line: &IndexLine, media: &[u8], init: &[u8]) -> Result<u64, String> {
    let segment = segment_file(line.seq);
    let files = line.init.as_deref().map(|name| (name, init)).into_iter().chain([(segment.as_str(), media)]);
    let mut written = Vec::new();
    let write = || {
        for (name, bytes) in files {
            write_new(&dir.join(name), bytes).map_err(|e| format!("{name}: {e}"))?;
            written.push((dir.join(name), bytes.len() as u64));
        }
        index.add(line).map_err(|e| format!("index.jsonl: {e}"))
    };
    let result = write();
    if result.is_err() {
        for (path, _) in &written {
            let _ = fs::remove_file(path);
        }
    }
    result.map(|()| written.iter().map(|w| w.1).sum())
}

/// What [`write_saved`] wrote.
pub(super) struct Saved {
    /// Bytes of video (init segments included), and the last segment's end on the saved clock.
    pub bytes: u64,
    pub end_ns: u64,
}

/// Writes a ring's `segments` as `<dir>/video/`, renumbered from 0, with the index's times
/// `base_ns` earlier than the ring's (the segments' own `tfdt` stay on the ring's clock: the
/// manifest's `tfdt_base_ns` says how far). An init segment is written where one changes.
pub(super) fn write_saved(take_dir: &Path, segments: &[ring::Segment], base_ns: u64) -> Result<Saved, String> {
    let first = segments.first().ok_or("the ring holds no video yet")?;
    let dir = take_dir.join("video");
    let io = |what: &'static str| move |e: io::Error| format!("{what}: {e}");
    private_dir(&dir).map_err(io("video directory"))?;
    write_new(&dir.join("init.mp4"), &first.init).map_err(io("init.mp4"))?;
    let mut index = Index::open(&dir).map_err(io("index.jsonl"))?;
    let mut saved = Saved { bytes: first.init.len() as u64, end_ns: 0 };
    let mut init = first.init.clone();
    for (seq, s) in segments.iter().enumerate() {
        let new_init = !Arc::ptr_eq(&init, &s.init) && *init != *s.init;
        init = s.init.clone();
        let seq = u32::try_from(seq).map_err(|_| "too many segments")?;
        // As a reader maps a sample: its `tfdt` read back, less the base.
        let at = |t: u64| fmp4::tick_floor_ns(t, fmp4::TIMESCALE).saturating_sub(base_ns);
        let line = IndexLine {
            seq,
            t_ns: at(s.t_ns),
            end_ns: at(s.end_ns),
            bytes: s.media.len() as u64,
            idr_t_ns: s.idr_t_ns.iter().map(|&t| at(t)).collect(),
            samples: s.samples,
            init: new_init.then(|| format!("init-{seq:06}.mp4")),
        };
        saved.bytes += write_cut(&dir, &mut index, &line, &s.media, &s.init)?;
        saved.end_ns = line.end_ns;
    }
    Ok(saved)
}

/// Says in the manifest of a recording that ended which screen and size each part of its `video/` has
/// (#6295), from its segments and its device-state track. Left out when they can't be read: every reader of
/// the segments, the transcode too, works it out again.
pub(super) fn name_pictures(take_dir: &Path, m: &mut Manifest) {
    if !rename_pictures(take_dir, m)
        && let Some(v) = m.video.as_mut()
    {
        v.pictures.clear();
    }
}

/// [`name_pictures`], but pictures that can't be read stay as they were: whether they were read.
pub(super) fn rename_pictures(take_dir: &Path, m: &mut Manifest) -> bool {
    let Ok(pictures) = segment_pictures(take_dir, m) else { return false };
    if let Some(v) = m.video.as_mut() {
        v.pictures = pictures;
    }
    true
}

/// [`rename_pictures`] of a recording that still runs. Only by the shapes of the device's screens: what its
/// device-state track has said so far may not hold to the end.
pub(super) fn name_pictures_so_far(take_dir: &Path, m: &mut Manifest) -> bool {
    let track = m.tracks.device_state.take();
    let read = rename_pictures(take_dir, m);
    m.tracks.device_state = track;
    read
}

/// Writes a file that isn't there yet, whole or not at all: a part would pass for a segment.
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut f = private_file().write(true).create_new(true).open(path)?;
    let wrote = put(bytes, |bytes| f.write_all(bytes)).and_then(|()| f.flush());
    drop(f);
    wrote.inspect_err(|_| {
        let _ = fs::remove_file(path);
    })
}

/// Has `write` write `bytes`; a test can have the disk fill up half way (`fill_disk_after`).
fn put(bytes: &[u8], write: impl FnOnce(&[u8]) -> io::Result<()>) -> io::Result<()> {
    #[cfg(test)]
    if FULL_AFTER.with(|n| n.replace(n.get().and_then(|n| n.checked_sub(1)))) == Some(0) {
        write(&bytes[..bytes.len() / 2])?;
        return Err(io::ErrorKind::StorageFull.into());
    }
    write(bytes)
}

#[cfg(test)]
thread_local! {
    static FULL_AFTER: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// On this thread, `writes` more writes to `video/` succeed and the one after them is cut short.
#[cfg(test)]
pub(super) fn fill_disk_after(writes: u32) {
    FULL_AFTER.with(|n| n.set(Some(writes)));
}
