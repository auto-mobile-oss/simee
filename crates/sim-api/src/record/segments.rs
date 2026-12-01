//! Cuts a take's access units into `video/`: `init.mp4`, `seg-<n>.m4s` (about two GOPs, cut at an
//! IDR) and `index.jsonl`, one line per sealed segment, written after its segment, so a reader that
//! trusts the index never sees a half-written segment (docs/design/record-playback.md "Segments").
//!
//! Times are nanoseconds on the recording clock (from the take's origin); the muxer's `tfdt` is
//! the segment's first sample on that clock, so `Video::tfdt_base_ns` is 0.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use sim_core::fmp4::{self, Fmp4Muxer, Sample};
use sim_core::perf::{private_dir, private_file};
use sim_core::recording::SEGMENT_NS;
use sim_encode::annexb::{self, NAL_PPS, NAL_SPS};
use sim_encode::stream::AccessUnit;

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

pub(super) struct Segmenter {
    dir: PathBuf,
    muxer: Fmp4Muxer,
    index: File,
    pending: Vec<Pending>,
    next_seq: u32,
    /// What has been written: segment bytes, and the end of the last sealed one.
    pub bytes: u64,
    pub sealed: u32,
    pub end_ns: u64,
}

impl Segmenter {
    /// Makes `<take>/video/` with its `init.mp4` for the first IDR's parameter sets.
    pub fn create(take_dir: &Path, unit: &AccessUnit) -> Result<(Segmenter, (u32, u32)), String> {
        let ParameterSets { sps, pps, size: (w, h) } = parameter_sets(unit)
            .ok_or_else(|| "the encoder's first access unit has no readable SPS and PPS, so there is no init segment".to_owned())?;
        let dir = take_dir.join("video");
        let io = |what: &'static str| move |e: io::Error| format!("{what}: {e}");
        private_dir(&dir).map_err(io("video directory"))?;
        let mut muxer = Fmp4Muxer::new(
            u16::try_from(w).map_err(|_| format!("a {w} px wide picture"))?,
            u16::try_from(h).map_err(|_| format!("a {h} px tall picture"))?,
            fmp4::TIMESCALE,
        );
        let init = muxer.init(&sps, &pps).map_err(|e| e.to_string())?;
        write_new(&dir.join("init.mp4"), &init).map_err(io("init.mp4"))?;
        let index = private_file().append(true).create(true).open(dir.join("index.jsonl")).map_err(io("index.jsonl"))?;
        let segmenter = Segmenter { dir, muxer, index, pending: Vec::new(), next_seq: 0, bytes: init.len() as u64, sealed: 0, end_ns: 0 };
        Ok((segmenter, (w, h)))
    }

    /// Takes the next unit (at `t_ns`, never before the last one's). A keyframe that arrives once
    /// the segment holds enough seals it first; the sealed segment's index line is returned.
    pub fn push(&mut self, unit: Arc<AccessUnit>, t_ns: u64) -> Result<Vec<IndexLine>, String> {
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
    pub fn seal(&mut self, end_ns: u64) -> Result<Vec<IndexLine>, String> {
        let samples = std::mem::take(&mut self.pending);
        let mut out = Vec::new();
        self.seal_run(samples, end_ns, &mut out)?;
        Ok(out)
    }

    /// The end of a final segment whose last sample is at `last_t_ns`: one more frame gap.
    pub fn final_end(&self, last_t_ns: u64) -> u64 {
        let gap = match self.pending.as_slice() {
            [.., a, b] => b.t_ns.saturating_sub(a.t_ns),
            _ => 0,
        };
        last_t_ns + gap
    }

    #[cfg(all(test, unix))]
    pub fn held(&self) -> usize {
        self.pending.len()
    }

    pub fn last_t_ns(&self) -> Option<u64> {
        self.pending.last().map(|p| p.t_ns)
    }

    fn seal_run(&mut self, samples: Vec<Pending>, end_ns: u64, out: &mut Vec<IndexLine>) -> Result<(), String> {
        if samples.is_empty() {
            return Ok(());
        }
        let run: Vec<Sample<'_>> =
            samples.iter().map(|p| Sample { annexb: &p.unit.data, pts_ns: p.t_ns, keyframe: p.unit.keyframe }).collect();
        let seq = self.next_seq;
        let made = match self.muxer.segment(&run, seq + 1) {
            Ok(made) => made,
            // The encoder changed its parameter sets at an IDR inside this run: cut there.
            Err(fmp4::Error::ParameterSetsChangedMidSegment { index }) if index > 0 => {
                drop(run);
                let mut head = samples;
                let tail = head.split_off(index);
                let split = tail[0].t_ns;
                self.seal_run(head, split, out)?;
                return self.seal_run(tail, end_ns, out);
            }
            Err(e) => return Err(format!("segment {seq}: {e}")),
        };
        let mut init = None;
        if let Some(bytes) = &made.new_init {
            let name = format!("init-{seq:06}.mp4");
            write_new(&self.dir.join(&name), bytes).map_err(|e| format!("{name}: {e}"))?;
            self.bytes += bytes.len() as u64;
            init = Some(name);
        }
        let name = format!("seg-{seq:06}.m4s");
        write_new(&self.dir.join(&name), &made.media).map_err(|e| format!("{name}: {e}"))?;
        let line = IndexLine {
            seq,
            t_ns: samples[0].t_ns,
            end_ns: end_ns.max(samples.last().map_or(0, |p| p.t_ns)),
            bytes: made.media.len() as u64,
            idr_t_ns: samples.iter().filter(|p| p.unit.keyframe).map(|p| p.t_ns).collect(),
            samples: samples.len() as u32,
            init,
        };
        let mut text = serde_json::to_vec(&line).map_err(|e| e.to_string())?;
        text.push(b'\n');
        self.index.write_all(&text).map_err(|e| format!("index.jsonl: {e}"))?;
        self.next_seq += 1;
        self.sealed += 1;
        self.bytes += line.bytes;
        self.end_ns = line.end_ns;
        out.push(line);
        Ok(())
    }
}

fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut f = private_file().write(true).create_new(true).open(path)?;
    f.write_all(bytes)?;
    f.flush()
}
