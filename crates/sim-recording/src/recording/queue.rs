//! The host's recordings as a queue and a budget (design: docs/design/record-playback.md, "One
//! transcode queue per host" and "Retention and quota", #1064).
//!
//! The transcode queue is the directories: a recording whose `video.state` is `segments` or
//! `transcoding`, that no owner still writes and that isn't `transcode_off`, is pending
//! ([`pending`]). [`try_transcode_lock`] is the one lock a worker holds while it drains them, so
//! one job runs at a time per host, whichever process started it.
//!
//! The budget is [`Limits`]: a byte quota over everything under `recordings/`
//! (`SIMEE_RECORDINGS_QUOTA`, default 10 GiB) and a ceiling on the segments waiting for a
//! transcode (4 GiB). [`admit`] says whether a new take or save may start, with the message a
//! refusal carries; pruning what may go is [`super::RecordingStore::prune`].

use std::fs::{self, File};
use std::io;

use super::manifest::{Manifest, VideoState};
use super::store::{RecordingStore, Usage};
use sim_core::perf::{private_dir, private_file};

/// The environment variable that sets [`Limits::quota`].
pub const QUOTA_VAR: &str = "SIMEE_RECORDINGS_QUOTA";
/// The default per-host quota.
pub const DEFAULT_QUOTA: u64 = 10 << 30;
/// The default ceiling on segments waiting for a transcode.
pub const DEFAULT_BACKLOG: u64 = 4 << 30;
const TRANSCODE_LOCK: &str = "transcode.lock";

/// What the host's recordings may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Bytes under `recordings/`, all devices.
    pub quota: u64,
    /// Bytes of finished recordings still waiting for the transcode.
    pub backlog: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { quota: DEFAULT_QUOTA, backlog: DEFAULT_BACKLOG }
    }
}

impl Limits {
    /// The limits `SIMEE_RECORDINGS_QUOTA` (`value`) asks for; unset is the default.
    pub fn from_var(value: Option<&str>) -> Result<Limits, String> {
        match value.map(str::trim).filter(|v| !v.is_empty()) {
            None => Ok(Limits::default()),
            Some(v) => parse_size(v).map(|quota| Limits { quota, ..Limits::default() }).map_err(|e| format!("{QUOTA_VAR}: {e}")),
        }
    }
}

/// `1048576`, `512K`, `64MiB`, `10G`, `1.5GiB`: bytes, or a number with a binary unit.
pub fn parse_size(text: &str) -> Result<u64, String> {
    let text = text.trim();
    let split = text.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let n: f64 = number.parse().map_err(|_| format!("`{text}` isn't a size (bytes, or a number with K, M, G or T: `10G`)"))?;
    let shift = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 0,
        "k" | "kb" | "kib" => 10,
        "m" | "mb" | "mib" => 20,
        "g" | "gb" | "gib" => 30,
        "t" | "tb" | "tib" => 40,
        other => return Err(format!("`{other}` isn't a size unit (B, K, M, G, T)")),
    };
    if !n.is_finite() || n < 0.0 {
        return Err(format!("`{text}` isn't a size"));
    }
    Ok((n * (1u64 << shift) as f64) as u64)
}

/// `4.0 GiB`, `300.0 KiB`, `12 B`: a size as a refusal names it.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// What is waiting for the transcode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Backlog {
    pub recordings: usize,
    pub bytes: u64,
}

/// Whether a recording's manifest puts it in the transcode queue.
pub fn is_pending(m: &Manifest) -> bool {
    !m.transcode_off
        && !m.state.is_live()
        && m.video.as_ref().is_some_and(|v| matches!(v.state, VideoState::Segments | VideoState::Transcoding))
}

/// The warning of audio kept after an I/O failure; the audio retry's marker.
pub const AUDIO_KEPT: &str = "audio_kept:";
/// The warning of one failed audio retry (`audio_retry_failed:<reason>`); their count is the attempts made.
pub const AUDIO_RETRY_FAILED: &str = "audio_retry_failed:";
/// How many times a worker re-muxes a kept take's audio before it leaves it, with the reasons recorded.
pub const MAX_AUDIO_RETRIES: usize = 3;

/// Whether the recording's audio waits for a retry: its WebM is committed, `audio/` was kept after
/// an I/O failure (`audio_kept:`), and fewer than [`MAX_AUDIO_RETRIES`] retries have failed.
pub fn is_audio_pending(m: &Manifest) -> bool {
    !m.state.is_live()
        && m.video.as_ref().is_some_and(|v| v.state == VideoState::Webm)
        && m.audio.as_ref().is_some_and(|a| a.state == VideoState::Segments)
        && m.warnings.iter().any(|w| w.starts_with(AUDIO_KEPT))
        && m.warnings.iter().filter(|w| w.starts_with(AUDIO_RETRY_FAILED)).count() < MAX_AUDIO_RETRIES
}

fn usage_pending(u: &Usage) -> bool {
    !u.transcode_off && u.state.is_some_and(|s| !s.is_live()) && matches!(u.video, Some(VideoState::Segments | VideoState::Transcoding))
}

/// What waits for the transcode in `usage`.
pub fn backlog(usage: &[Usage]) -> Backlog {
    usage
        .iter()
        .filter(|u| usage_pending(u))
        .fold(Backlog::default(), |b, u| Backlog { recordings: b.recordings + 1, bytes: b.bytes + u.bytes })
}

/// Total bytes of `usage`.
pub fn used(usage: &[Usage]) -> u64 {
    usage.iter().map(|u| u.bytes).sum()
}

/// Whether a new take or save may start with `usage` on disk (after pruning what may go): the
/// refusal says the numbers and what to do.
pub fn admit(usage: &[Usage], limits: &Limits) -> Result<(), String> {
    let total = used(usage);
    if total >= limits.quota {
        return Err(format!("quota: {} of {}; delete a recording or raise {QUOTA_VAR}", format_size(total), format_size(limits.quota)));
    }
    let waiting = backlog(usage);
    if waiting.recordings > 0 && waiting.bytes >= limits.backlog {
        return Err(format!(
            "transcode backlog: {} recordings ({}) waiting; the worker runs at background priority",
            waiting.recordings,
            format_size(waiting.bytes)
        ));
    }
    Ok(())
}

/// One recording waiting for the transcode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub device: String,
    pub id: String,
}

/// The recordings waiting for the transcode, oldest first. A `transcoding` one is listed too: it
/// is a crash when the caller holds [`try_transcode_lock`] (nobody else is transcoding).
pub fn pending(store: &RecordingStore) -> io::Result<Vec<Pending>> {
    let mut all: Vec<Pending> =
        store.list(None)?.iter().filter(|m| is_pending(m)).map(|m| Pending { device: m.device.id.clone(), id: m.id.clone() }).collect();
    all.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.device.cmp(&b.device)));
    Ok(all)
}

/// The host's transcode lock, held while a worker's queue is non-empty; released on drop, or by
/// the OS when its holder dies.
#[derive(Debug)]
pub struct TranscodeLock(File);

impl Drop for TranscodeLock {
    fn drop(&mut self) {
        // The lock belongs to the open file, not to this descriptor: a child that another thread
        // forked holds a copy until it execs, so closing ours alone would leave the lock taken for
        // that long, and a worker looking right after would go away (#1596). Unlocking releases it
        // for every copy.
        let _ = self.0.unlock();
    }
}

/// Takes `recordings/transcode.lock` if no process holds it.
pub fn try_transcode_lock(store: &RecordingStore) -> io::Result<Option<TranscodeLock>> {
    private_dir(store.root())?;
    let file = private_file().write(true).create(true).truncate(false).open(store.root().join(TRANSCODE_LOCK))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(TranscodeLock(file))),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::recording::State;

    fn usage(id: &str, bytes: u64, state: State, video: Option<VideoState>) -> Usage {
        Usage { device: "d".into(), id: id.into(), bytes, state: Some(state), keep: true, video, transcode_off: false, empty: false }
    }

    struct Tmp(std::path::PathBuf);

    impl Tmp {
        fn new() -> Tmp {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("simee-queue-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            Tmp(dir)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A recording of `device` in `state` whose video is `video`.
    fn make(store: &RecordingStore, state: State, video: VideoState, off: bool, unix_s: u64) -> String {
        use crate::recording::{Clock, Device, Origin, OriginKind, Video};
        let device = Device { id: "dev".into(), name: "dev".into(), ..Device::default() };
        let clock = Clock::start("CLOCK_MONOTONIC", 1_000, unix_s * 1_000_000_000);
        let r = store.create(device, Origin { kind: OriginKind::Manual, reason: None, ..Default::default() }, clock).unwrap();
        let id = r.manifest.id;
        store
            .update("dev", &id, |m| {
                m.state = state;
                m.transcode_off = off;
                m.video = Some(Video { state: video, codec: "h264".into(), ..Video::default() });
            })
            .unwrap();
        id
    }

    #[test]
    fn the_startup_scan_finds_segments_and_transcoding_not_transcode_off_or_live_ones() {
        let tmp = Tmp::new();
        let store = RecordingStore::new(&tmp.0);
        let segments = make(&store, State::Complete, VideoState::Segments, false, 1_795_000_000);
        let crashed = make(&store, State::Partial, VideoState::Transcoding, false, 1_795_000_010);
        let _done = make(&store, State::Complete, VideoState::Webm, false, 1_795_000_020);
        let _failed = make(&store, State::Complete, VideoState::Failed, false, 1_795_000_030);
        let _off = make(&store, State::Complete, VideoState::Segments, true, 1_795_000_040);
        let _live = make(&store, State::Recording, VideoState::Segments, false, 1_795_000_050);
        let found: Vec<String> = pending(&store).unwrap().into_iter().map(|p| p.id).collect();
        assert_eq!(found, [segments, crashed], "oldest first; webm, failed, transcode_off and a take still being written aren't queued");
    }

    /// #1596: dropping the lock frees it even while a copy of its descriptor lives on, as one
    /// does in a child another thread forked, until that child execs.
    #[test]
    fn dropping_the_lock_frees_it_while_a_forked_copy_of_its_descriptor_lives() {
        let tmp = Tmp::new();
        let store = RecordingStore::new(&tmp.0);
        let lock = try_transcode_lock(&store).unwrap().expect("free");
        let forked = lock.0.try_clone().unwrap();
        assert!(try_transcode_lock(&store).unwrap().is_none(), "held");
        drop(lock);
        assert!(try_transcode_lock(&store).unwrap().is_some(), "still taken through the forked copy");
        drop(forked);
    }

    #[test]
    fn two_workers_racing_for_the_transcode_lock_one_runs() {
        let tmp = Tmp::new();
        let store = RecordingStore::new(&tmp.0);
        let gate = std::sync::Barrier::new(8);
        let held: Vec<Option<TranscodeLock>> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        gate.wait();
                        try_transcode_lock(&store).unwrap()
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert_eq!(held.iter().filter(|l| l.is_some()).count(), 1, "exactly one worker takes the host's lock");
        drop(held);
        assert!(try_transcode_lock(&store).unwrap().is_some(), "released with its holder");
    }

    #[test]
    fn sizes_parse_and_print() {
        assert_eq!(parse_size("1048576"), Ok(1 << 20));
        assert_eq!(parse_size("64MiB"), Ok(64 << 20));
        assert_eq!(parse_size("10G"), Ok(10 << 30));
        assert_eq!(parse_size("1.5g"), Ok(3 << 29));
        assert!(parse_size("ten").is_err() && parse_size("5 parsecs").is_err() && parse_size("").is_err());
        assert_eq!(Limits::from_var(None), Ok(Limits::default()));
        assert_eq!(Limits::from_var(Some(" ")), Ok(Limits::default()));
        assert_eq!(Limits::from_var(Some("2M")).unwrap().quota, 2 << 20);
        assert!(Limits::from_var(Some("x")).unwrap_err().starts_with(QUOTA_VAR));
        assert_eq!((format_size(12), format_size(300 << 10), format_size(4 << 30)), ("12 B".into(), "300.0 KiB".into(), "4.0 GiB".into()));
    }

    #[test]
    fn a_take_over_quota_is_refused_with_the_numbers() {
        let limits = Limits { quota: 10 << 20, backlog: 4 << 30 };
        let under = [usage("a", 9 << 20, State::Complete, Some(VideoState::Webm))];
        assert_eq!(admit(&under, &limits), Ok(()));
        let over = [usage("a", 11 << 20, State::Complete, Some(VideoState::Webm))];
        let e = admit(&over, &limits).unwrap_err();
        assert_eq!(e, "quota: 11.0 MiB of 10.0 MiB; delete a recording or raise SIMEE_RECORDINGS_QUOTA");
    }

    #[test]
    fn the_backlog_counts_finished_segments_not_live_ones_or_transcode_off() {
        let limits = Limits { quota: u64::MAX, backlog: 3 << 20 };
        let mut off = usage("c", 5 << 20, State::Complete, Some(VideoState::Segments));
        off.transcode_off = true;
        let rows = [
            usage("a", 2 << 20, State::Complete, Some(VideoState::Segments)),
            usage("b", 5 << 20, State::Recording, Some(VideoState::Segments)),
            off,
            usage("d", 5 << 20, State::Complete, Some(VideoState::Webm)),
        ];
        assert_eq!(backlog(&rows), Backlog { recordings: 1, bytes: 2 << 20 });
        assert_eq!(admit(&rows, &limits), Ok(()));
        let more = [rows[0].clone(), usage("e", 2 << 20, State::Partial, Some(VideoState::Transcoding))];
        assert_eq!(
            admit(&more, &limits).unwrap_err(),
            "transcode backlog: 2 recordings (4.0 MiB) waiting; the worker runs at background priority"
        );
    }
}
