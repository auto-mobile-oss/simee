//! The tap helper's stream mode (`simaudio tap --stream`, #1057): every buffer of a device's
//! audio with the host time of its first sample, for a recording.
//!
//! The helper prints one JSON line (`started`, `sample_rate`, `timebase_numer`/`timebase_denom`,
//! or `error`), then binary records: host ticks (u64 LE, the IO proc's input
//! `AudioTimeStamp.mHostTime`), frames (u32 LE), flags (u32 LE, [`FLAG_REBUILT`], [`FLAG_END`],
//! [`FLAG_REBUILDING`], [`FLAG_STATUS`]), the rate of the tap that made it (u32 LE: a tap rebuilt when the device's
//! clients change may run at another), then frames x 2 interleaved s16le samples. A
//! [`FLAG_REBUILDING`] record has no samples: it marks the host time the helper stopped the tap to
//! rebuild it (#3144), so a reader knows the time until the next buffer flagged [`FLAG_REBUILT`] is
//! unknown rather than quiet: the old tap runs until the new one starts (#4103), so buffers may
//! still come, without the new clients' audio. A [`FLAG_STATUS`] record has no samples either: it
//! says what went wrong ([`Status`]). After the end record it prints its stats line.
//! [`StreamReader`] reads that from any `BufRead` (the helper's stdout, a test's bytes) and turns
//! ticks into `CLOCK_UPTIME_RAW` nanoseconds with the timebase, the clock a recording is on
//! (`sim_hostclock::mono_ns`). [`StreamReader::next_item`] gives buffers and rebuild marks;
//! [`StreamReader::next_buffer`] gives buffers only. A recording reads `next_item` and passes over marks (`record::audio`), as `audio_wait` reads them.

use std::io::{BufRead, Read};

use serde_json::Value;
use sim_core::clock::Timebase;

/// The tap was rebuilt before this buffer (the device's audio clients changed), or buffers were
/// dropped: it never continues the buffer before it.
pub const FLAG_REBUILT: u32 = 1;
/// The last record: nothing follows but the stats line.
pub const FLAG_END: u32 = 2;
/// The device's audio is unknown or partial from the record's host time (a rebuild began, #3144, or
/// the reader fell behind): a mark with no samples, until a buffer carries [`FLAG_REBUILT`].
pub const FLAG_REBUILDING: u32 = 4;
/// What went wrong since the record's host time (#4103): no samples; the rate field is the kind
/// and the frames field its number ([`Status`]).
pub const FLAG_STATUS: u32 = 8;
/// Channels in a record.
pub const CHANNELS: usize = 2;
/// A record larger than this is a corrupt stream, not a buffer (the tap's are 512 frames).
const MAX_FRAMES: u32 = 1 << 20;

/// One buffer of a device's audio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Buffer {
    /// Its first sample's time, host monotonic nanoseconds (`CLOCK_UPTIME_RAW`).
    pub t_mono_ns: u64,
    pub sample_rate: u32,
    /// Interleaved stereo s16.
    pub pcm: Vec<i16>,
    /// The source's own count restarted before it ([`FLAG_REBUILT`]).
    pub discontinuity: bool,
}

/// One item of a stream: a buffer of audio, a mark that its audio is unknown from here, or what
/// went wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Buffer(Buffer),
    /// A rebuild began at this host time (`CLOCK_UPTIME_RAW` ns), or the reader fell behind there:
    /// the device's audio is unknown until the next [`Buffer::discontinuity`]. A buffer before that
    /// one is the old tap's, without the audio of the clients that need the rebuild.
    RebuildBegan {
        t_mono_ns: u64,
    },
    /// What went wrong since this host time.
    Status {
        t_mono_ns: u64,
        status: Status,
    },
}

/// What the helper says went wrong (#4103).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// The reader fell behind and the helper's queue was full: this many frames are missing.
    Dropped { frames: u32 },
    /// A rebuilt tap didn't start in this many tries: the helper stopped trying until the device's
    /// audio clients change again.
    Degraded { failures: u32 },
    /// The device has played this long and every sample was zero, as when System Audio Recording
    /// isn't allowed ([`crate::permission`]).
    SilentWhilePlaying { ms: u32 },
}

impl Status {
    /// The record's rate and frames fields.
    pub fn fields(self) -> (u32, u32) {
        match self {
            Status::Dropped { frames } => (1, frames),
            Status::Degraded { failures } => (2, failures),
            Status::SilentWhilePlaying { ms } => (3, ms),
        }
    }

    fn from_fields(kind: u32, value: u32) -> Option<Status> {
        Some(match kind {
            1 => Status::Dropped { frames: value },
            2 => Status::Degraded { failures: value },
            3 => Status::SilentWhilePlaying { ms: value },
            _ => return None,
        })
    }

    /// What it means to the caller; `app` is the app that needs the permission, when known.
    pub fn message(self, app: Option<&str>) -> String {
        match self {
            Status::Dropped { frames } => {
                format!("{frames} frames of audio were dropped: the reader fell behind for longer than the tap's queue holds")
            }
            Status::Degraded { failures } => crate::degraded_message(u64::from(failures)),
            Status::SilentWhilePlaying { ms } => crate::permission::likely_missing(u64::from(ms), app),
        }
    }
}

impl From<Buffer> for Item {
    fn from(b: Buffer) -> Item {
        Item::Buffer(b)
    }
}

/// What the started line says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub sample_rate: u32,
    pub timebase: Timebase,
}

/// Bytes before a record's samples.
const RECORD_HEAD: usize = 20;

/// One binary record, as the helper writes it (tests and fakes write streams with it).
pub fn encode_record(host_ticks: u64, flags: u32, rate: u32, pcm: &[i16]) -> Vec<u8> {
    let frames = u32::try_from(pcm.len() / CHANNELS).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(RECORD_HEAD + pcm.len() * 2);
    out.extend_from_slice(&host_ticks.to_le_bytes());
    out.extend_from_slice(&frames.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
    out
}

/// A status record.
pub fn encode_status(host_ticks: u64, status: Status) -> Vec<u8> {
    let (kind, value) = status.fields();
    let mut out = encode_record(host_ticks, FLAG_STATUS, kind, &[]);
    out[8..12].copy_from_slice(&value.to_le_bytes());
    out
}

/// The started line a stream begins with.
pub fn encode_header(header: Header) -> String {
    format!(
        "{{\"started\":true,\"stream\":true,\"channels\":2,\"sample_rate\":{},\"timebase_numer\":{},\"timebase_denom\":{}}}\n",
        header.sample_rate, header.timebase.numer, header.timebase.denom
    )
}

/// Reads a stream: the started line on the first [`StreamReader::next_buffer`], then a buffer a call.
pub struct StreamReader<R> {
    r: R,
    header: Option<Header>,
    ended: bool,
}

impl<R: BufRead> StreamReader<R> {
    pub fn new(r: R) -> StreamReader<R> {
        StreamReader { r, header: None, ended: false }
    }

    /// The started line, once read.
    pub fn header(&self) -> Option<Header> {
        self.header
    }

    /// The next buffer, passing over marks and statuses; `None` at the end record, or when the helper
    /// ended before it started (stopped while it waited for the device's first audio client).
    /// Blocks until one comes.
    pub fn next_buffer(&mut self) -> Result<Option<Buffer>, String> {
        loop {
            match self.next_item()? {
                Some(Item::Buffer(b)) => return Ok(Some(b)),
                Some(Item::RebuildBegan { .. } | Item::Status { .. }) => {}
                None => return Ok(None),
            }
        }
    }

    /// The next buffer, mark or status; `None` as for [`StreamReader::next_buffer`].
    pub fn next_item(&mut self) -> Result<Option<Item>, String> {
        if self.ended {
            return Ok(None);
        }
        let header = match self.header {
            Some(h) => h,
            None => match self.read_header()? {
                Some(h) => h,
                None => {
                    self.ended = true;
                    return Ok(None);
                }
            },
        };
        let mut head = [0u8; RECORD_HEAD];
        match read_exact_or_eof(&mut self.r, &mut head)? {
            0 => return Err("the audio helper's stream ended without its end record".into()),
            RECORD_HEAD => {}
            _ => return Err("the audio helper's stream ended in a record".into()),
        }
        let ticks = u64::from_le_bytes(head[0..8].try_into().unwrap_or_default());
        let frames = u32::from_le_bytes(head[8..12].try_into().unwrap_or_default());
        let flags = u32::from_le_bytes(head[12..16].try_into().unwrap_or_default());
        let rate = u32::from_le_bytes(head[16..20].try_into().unwrap_or_default());
        if flags & FLAG_END != 0 {
            self.ended = true;
            return Ok(None);
        }
        if flags & FLAG_REBUILDING != 0 {
            if frames != 0 {
                return Err(format!("the audio helper's stream is corrupt: a rebuild mark with {frames} frames"));
            }
            return Ok(Some(Item::RebuildBegan { t_mono_ns: ticks_to_ns(ticks, header.timebase) }));
        }
        if flags & FLAG_STATUS != 0 {
            let status = Status::from_fields(rate, frames)
                .ok_or_else(|| format!("the audio helper's stream is corrupt: a status of unknown kind {rate}"))?;
            return Ok(Some(Item::Status { t_mono_ns: ticks_to_ns(ticks, header.timebase), status }));
        }
        if frames > MAX_FRAMES {
            return Err(format!("the audio helper's stream is corrupt: a record of {frames} frames"));
        }
        let mut bytes = vec![0u8; frames as usize * CHANNELS * 2];
        if read_exact_or_eof(&mut self.r, &mut bytes)? != bytes.len() {
            return Err("the audio helper's stream ended in a record".into());
        }
        let pcm = bytes.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
        Ok(Some(Item::Buffer(Buffer {
            t_mono_ns: ticks_to_ns(ticks, header.timebase),
            // The record's own tap's rate; the started line's when it has none.
            sample_rate: if rate > 0 { rate } else { header.sample_rate },
            pcm,
            discontinuity: flags & FLAG_REBUILT != 0,
        })))
    }

    /// The stats line after the end record (frames, duration_ms, rms, peak, dbfs).
    pub fn stats(&mut self) -> Option<Value> {
        let mut line = String::new();
        self.r.read_line(&mut line).ok()?;
        serde_json::from_str(&line).ok()
    }

    fn read_header(&mut self) -> Result<Option<Header>, String> {
        let mut line = String::new();
        self.r.read_line(&mut line).map_err(|e| format!("audio helper: {e}"))?;
        if line.is_empty() {
            return Err("the audio helper ended before it started".into());
        }
        let v: Value = serde_json::from_str(&line).map_err(|_| format!("audio helper failed to start: {}", line.trim()))?;
        if let Some(e) = v.get("error").and_then(Value::as_str) {
            return Err(e.to_owned());
        }
        if v.get("started").and_then(Value::as_bool) != Some(true) {
            return Ok(None);
        }
        let num = |k: &str| v.get(k).and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok());
        let header = match (num("sample_rate"), num("timebase_numer"), num("timebase_denom")) {
            (Some(rate), Some(numer), Some(denom)) if rate > 0 && numer > 0 && denom > 0 => {
                Header { sample_rate: rate, timebase: Timebase { numer, denom } }
            }
            _ => return Err(format!("the audio helper's started line has no sample rate or timebase: {}", line.trim())),
        };
        self.header = Some(header);
        Ok(Some(header))
    }
}

/// Host ticks to nanoseconds (`mach_absolute_time` x numer / denom, as `CLOCK_UPTIME_RAW` is).
pub fn ticks_to_ns(ticks: u64, tb: Timebase) -> u64 {
    let ns = u128::from(ticks) * u128::from(tb.numer) / u128::from(tb.denom.max(1));
    u64::try_from(ns).unwrap_or(u64::MAX)
}

/// Fills `buf`, or as much as there is before the end: the bytes read.
fn read_exact_or_eof(r: &mut impl Read, buf: &mut [u8]) -> Result<usize, String> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("audio helper: {e}")),
        }
    }
    Ok(got)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const APPLE: Timebase = Timebase { numer: 125, denom: 3 };

    fn stream(records: &[Vec<u8>]) -> Vec<u8> {
        let mut out = encode_header(Header { sample_rate: 48_000, timebase: APPLE }).into_bytes();
        for r in records {
            out.extend_from_slice(r);
        }
        out
    }

    /// The cadence the host check saw (#1057): 512 frames a buffer, 256,000 ticks of a 24 MHz
    /// timebase apart, which is 10.667 ms.
    #[test]
    fn records_read_back_with_ticks_on_the_host_clock() {
        let pcm: Vec<i16> = (0..1024).map(|i| i as i16).collect();
        let mut bytes = stream(&[
            encode_record(24_000_000, 0, 48_000, &pcm),
            encode_record(24_256_000, FLAG_REBUILT, 44_100, &pcm),
            encode_record(0, FLAG_END, 0, &[]),
        ]);
        bytes.extend_from_slice(b"{\"frames\":1024,\"peak\":0.5}\n");
        let mut r = StreamReader::new(&bytes[..]);
        let a = r.next_buffer().unwrap().unwrap();
        assert_eq!(r.header(), Some(Header { sample_rate: 48_000, timebase: APPLE }));
        assert_eq!((a.t_mono_ns, a.sample_rate, a.discontinuity), (1_000_000_000, 48_000, false));
        assert_eq!(a.pcm, pcm);
        let b = r.next_buffer().unwrap().unwrap();
        assert_eq!(b.t_mono_ns - a.t_mono_ns, 10_666_666, "256,000 ticks");
        assert!(b.discontinuity);
        assert_eq!(b.sample_rate, 44_100, "a rebuilt tap's rate is the record's, not the started line's");
        assert_eq!(r.next_buffer().unwrap(), None);
        assert_eq!(r.next_buffer().unwrap(), None, "ended stays ended");
        assert_eq!(r.stats().unwrap()["frames"], 1024);
    }

    /// #3144: a rebuild mark is an item of its own on the host clock, never an empty buffer, and
    /// `next_buffer` (a recording's reader) passes over it.
    #[test]
    fn a_rebuild_mark_is_an_item_and_never_a_buffer() {
        let pcm: Vec<i16> = vec![5; 1024];
        let bytes = stream(&[
            encode_record(24_000_000, 0, 48_000, &pcm),
            encode_record(48_000_000, FLAG_REBUILDING, 0, &[]),
            encode_record(72_000_000, FLAG_REBUILT, 44_100, &pcm),
            encode_record(0, FLAG_END, 0, &[]),
        ]);
        let mut r = StreamReader::new(&bytes[..]);
        assert!(matches!(r.next_item().unwrap(), Some(Item::Buffer(b)) if !b.discontinuity));
        assert_eq!(r.next_item().unwrap(), Some(Item::RebuildBegan { t_mono_ns: 2_000_000_000 }));
        let after = r.next_item().unwrap();
        assert!(matches!(after, Some(Item::Buffer(ref b)) if b.discontinuity && b.t_mono_ns == 3_000_000_000), "{after:?}");
        assert_eq!(r.next_item().unwrap(), None);
        // A recording's reader: two buffers, both with samples, the mark passed over.
        let mut r = StreamReader::new(&bytes[..]);
        let a = r.next_buffer().unwrap().unwrap();
        let b = r.next_buffer().unwrap().unwrap();
        assert_eq!((a.pcm.len(), b.pcm.len(), b.discontinuity), (1024, 1024, true));
        assert_eq!(r.next_buffer().unwrap(), None);
        // A mark that claims samples is a corrupt stream, not a buffer.
        let bad = stream(&[encode_record(1, FLAG_REBUILDING, 0, &[1, 2])]);
        assert!(StreamReader::new(&bad[..]).next_item().unwrap_err().contains("rebuild mark"));
    }

    /// #4103: a status is an item of its own, with no samples behind it, and a buffer reader passes
    /// over it.
    #[test]
    fn a_status_reads_back_and_is_never_a_buffer() {
        let pcm: Vec<i16> = vec![5; 1024];
        let all = [Status::Dropped { frames: 4_000_000 }, Status::Degraded { failures: 6 }, Status::SilentWhilePlaying { ms: 1000 }];
        let mut records: Vec<Vec<u8>> = all.iter().map(|s| encode_status(24_000_000, *s)).collect();
        records.push(encode_record(48_000_000, FLAG_REBUILT, 48_000, &pcm));
        records.push(encode_record(0, FLAG_END, 0, &[]));
        let bytes = stream(&records);
        let mut r = StreamReader::new(&bytes[..]);
        for status in all {
            assert_eq!(r.next_item().unwrap(), Some(Item::Status { t_mono_ns: 1_000_000_000, status }));
        }
        assert!(matches!(r.next_item().unwrap(), Some(Item::Buffer(b)) if b.pcm == pcm));
        assert_eq!(StreamReader::new(&bytes[..]).next_buffer().unwrap().unwrap().pcm, pcm);
        let mut unknown = encode_status(1, Status::Degraded { failures: 1 });
        unknown[16] = 9;
        assert!(StreamReader::new(&stream(&[unknown])[..]).next_item().unwrap_err().contains("unknown kind 9"));
        assert!(all[0].message(None).contains("4000000 frames"));
        assert!(all[1].message(None).contains("6 tries"));
        assert!(all[2].message(Some("Terminal")).contains("Terminal"));
    }

    #[test]
    fn an_error_line_a_stop_before_start_and_a_torn_stream() {
        let mut r = StreamReader::new(&b"{\"error\":\"audio capture needs macOS 14.2 or later\"}\n"[..]);
        assert_eq!(r.next_buffer().unwrap_err(), "audio capture needs macOS 14.2 or later");
        // Stopped while waiting for a client: no buffers, not an error.
        let mut r = StreamReader::new(&b"{\"started\":false}\n"[..]);
        assert_eq!(r.next_buffer().unwrap(), None);
        let mut r = StreamReader::new(&b""[..]);
        assert!(r.next_buffer().unwrap_err().contains("before it started"));
        let mut bytes = stream(&[encode_record(1, 0, 48_000, &[1, 2, 3, 4])]);
        bytes.truncate(bytes.len() - 3);
        let mut r = StreamReader::new(&bytes[..]);
        assert!(r.next_buffer().unwrap_err().contains("ended in a record"));
        let empty = stream(&[]);
        let mut r = StreamReader::new(&empty[..]);
        assert!(r.next_buffer().unwrap_err().contains("without its end record"));
        let mut huge = stream(&[]);
        huge.extend_from_slice(&1u64.to_le_bytes());
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        huge.extend_from_slice(&0u32.to_le_bytes());
        huge.extend_from_slice(&0u32.to_le_bytes());
        assert!(StreamReader::new(&huge[..]).next_buffer().unwrap_err().contains("corrupt"));
        let mut r = StreamReader::new(&b"{\"started\":true,\"sample_rate\":48000}\n"[..]);
        assert!(r.next_buffer().unwrap_err().contains("timebase"));
    }
}
