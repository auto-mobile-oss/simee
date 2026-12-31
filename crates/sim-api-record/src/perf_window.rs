//! A recording's perf window (#1045, design: docs/design/record-playback.md, sections 1 and 3):
//! `perf/samples.jsonl`, the frame monitor's samples at 1 Hz on the recording clock while a take
//! runs, and at its end the gaps filled from the perf store (`cpu.pct` and `mem.footprint` where
//! the store has them, or the frame metrics where the sampler missed a second).
//!
//! The samples come from a thread of this process that, while a take is running, reads each
//! recorded device's frame rollup once a second ([`Host::frame_sampler`]) and hands the
//! recording's metrics ([`PERF_METRICS`]) to the takes through [`Sink`]. It is not the perf
//! store's sampler (`SIMEE_PERF_SAMPLE`): the store gets nothing from it, and a recording needs no
//! store. The copy is a copy: the store keeps its own retention and is only read.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Weak;
use std::time::Duration;

use serde_json::json;
use sim_core::clock::ClockMap;
use sim_core::perf::store::{Store, Window};
use sim_recording::recording::PerfTrack;
use sim_recording::recording::attach::{PERF_METRICS, fill_gaps, metrics_of, unix_ms_to_t};
use sim_recording::recording::events::{Line, Sample, encode};
use sim_recording::recording::track::{TrackWriter, index_path};
use sim_trace::frames::SeriesSink;

use super::{Host, Recorders};

/// The samples file, in a recording's directory.
pub(super) const FILE: &str = "perf/samples.jsonl";

/// How often the sampler reads the devices it records: the 1 Hz the design names.
const EVERY: Duration = Duration::from_secs(1);

/// The frame passes' sink for recordings: each sample of a recorded metric goes to the takes of
/// the device, stamped with the host's monotonic clock as the pass ends.
pub(super) struct Sink {
    pub(super) recorders: Weak<Recorders>,
}

impl SeriesSink for Sink {
    fn append(&self, device: &str, _unix_ms: u64, samples: &[(&'static str, f64)]) {
        let Some(rec) = self.recorders.upgrade() else { return };
        let mono_ns = (rec.mono)();
        for (metric, v) in samples.iter().filter(|(m, v)| PERF_METRICS.contains(m) && v.is_finite()) {
            let _ = rec.feed_local(device, "perf", mono_ns, &json!({"m": metric, "v": v}), 0);
        }
    }
}

/// Starts the sampler thread: it idles while no take of `recorders` runs.
pub(super) fn spawn(host: &'static dyn Host, recorders: Weak<Recorders>) {
    let _ = std::thread::Builder::new().name("simee-record-perf".into()).spawn(move || {
        let mut sample = host.frame_sampler();
        let sink = Sink { recorders: recorders.clone() };
        loop {
            std::thread::sleep(EVERY);
            let Some(rec) = recorders.upgrade() else { return };
            let devices = rec.recording_devices();
            drop(rec);
            if !devices.is_empty() {
                let unix_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
                for (set, devices) in devices {
                    sample(unix_ms, EVERY.as_secs_f64(), &devices, set.as_deref(), &sink);
                }
            }
        }
    });
}

impl Recorders {
    /// The devices this process's takes record, each once, by the iOS device set they are in (`None`: the
    /// default one, and every Android device): a simulator is found only in its own (#6350).
    pub(super) fn recording_devices(&self) -> BTreeMap<Option<String>, Vec<String>> {
        let mut devices: BTreeMap<Option<String>, BTreeSet<String>> = BTreeMap::new();
        for t in self.takes().values() {
            devices.entry(t.set.clone()).or_default().insert(t.device.clone());
        }
        devices.into_iter().map(|(set, devices)| (set, devices.into_iter().collect())).collect()
    }
}

/// The rows of a samples file (a torn or unreadable line is skipped).
fn read_rows(path: &Path) -> Vec<Sample> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
}

/// The perf store's points for the recording's metrics over `[from_ms, to_ms]` (Unix ms), as rows
/// on the recording clock. A metric the store can't answer is left out.
fn store_rows(store: &Store, device: &str, map: &ClockMap, origin_mono_ns: u64, (from, to): (i64, i64)) -> Vec<Sample> {
    let mut rows = Vec::new();
    for metric in PERF_METRICS {
        let Ok(series) = store.query(device, metric, Window { from, to, step_ms: 1000 }, store.now(), &[]) else { continue };
        for p in series.points.iter().filter(|p| p.count > 0 && p.mean.is_finite()) {
            if let Some(t) = unix_ms_to_t(map, origin_mono_ns, p.t) {
                rows.push(Sample { t: i64::try_from(t).unwrap_or(i64::MAX), m: metric.to_owned(), v: p.mean });
            }
        }
    }
    rows
}

/// Writes `rows` as the track file at `path` with its index, replacing what is there: both are
/// written beside it first, then the data is renamed over and the index after it, so a reader
/// never sees half (see below for the index).
pub(super) fn rewrite(path: &Path, rows: &[Sample]) -> std::io::Result<()> {
    let dir = path.parent().ok_or_else(|| std::io::Error::other("no directory"))?;
    let tmp = dir.join(".fill");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let name = path.file_name().ok_or_else(|| std::io::Error::other("no file name"))?;
    let staged = tmp.join(name);
    {
        let mut w = TrackWriter::open(&staged)?;
        for row in rows {
            w.append(row.t_ns(), &encode(row).map_err(std::io::Error::other)?)?;
        }
        w.flush()?;
    }
    // The index is dropped before the data is replaced, and the new one put back after it: a
    // reader that finds none scans the data for its own, and never meets offsets that belong to
    // other data. (The readers open the fixed names, so a generation in the name would change them all.)
    let _ = std::fs::remove_file(index_path(path));
    std::fs::rename(&staged, path)?;
    std::fs::rename(index_path(&staged), index_path(path))?;
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(())
}

/// Closes the perf window of the recording in `dir` at its stop: reads the perf store over
/// `[from_ms, to_ms]` (Unix ms) for what the live sampler missed and merges it in. The manifest's
/// track entry, or `None` when the recording has no sample at all. A failure is the file's:
/// the live rows stay as they were.
pub(super) fn close(
    dir: &Path,
    device: &str,
    store: &Store,
    map: &ClockMap,
    origin_mono_ns: u64,
    window_ms: (i64, i64),
) -> Result<Option<PerfTrack>, String> {
    let path = dir.join(FILE);
    let live = read_rows(&path);
    let extra = store_rows(store, device, map, origin_mono_ns, window_ms);
    let merged = fill_gaps(live.clone(), extra);
    if merged.is_empty() {
        return Ok(None);
    }
    if merged.len() != live.len() {
        rewrite(&path, &merged).map_err(|e| format!("{FILE}: {e}"))?;
    }
    Ok(Some(PerfTrack { file: FILE.into(), metrics: metrics_of(&merged), ..Default::default() }))
}
