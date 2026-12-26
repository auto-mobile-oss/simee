//! A capture of a guest's network traffic in libpcap's file format, which `tcpdump -r` and
//! Wireshark read: emu's `-tcpdump <file>` and the console's `network capture start|stop` (#3596).
//! The NAT hands each Ethernet frame to a [`SharedCapture`]; with none running that costs one
//! atomic load.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The first four bytes of a capture with microsecond times, as this writes it (little-endian).
const MAGIC: [u8; 4] = [0xd4, 0xc3, 0xb2, 0xa1];
/// The longest frame a capture holds whole, libpcap's own default (`tcpdump -s 0`).
const SNAPLEN: u32 = 262_144;
/// `LINKTYPE_ETHERNET`.
const ETHERNET: u32 = 1;

/// The file's header: the format's version 2.4, times in UTC, Ethernet frames.
pub fn file_header() -> [u8; 24] {
    let mut h = [0; 24];
    h[..4].copy_from_slice(&MAGIC);
    h[4..6].copy_from_slice(&2u16.to_le_bytes());
    h[6..8].copy_from_slice(&4u16.to_le_bytes());
    h[16..20].copy_from_slice(&SNAPLEN.to_le_bytes());
    h[20..].copy_from_slice(&ETHERNET.to_le_bytes());
    h
}

/// `frame`'s record, `at` after the Unix epoch, appended to `out`. A longer frame than the format
/// holds is cut, its real length kept.
pub fn record(out: &mut Vec<u8>, at: Duration, frame: &[u8]) {
    let kept = &frame[..frame.len().min(SNAPLEN as usize)];
    // Seconds are 32 bits in the format, unsigned (until 2106).
    for word in [at.as_secs() as u32, at.subsec_micros(), kept.len() as u32, frame.len() as u32] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    out.extend_from_slice(kept);
}

/// Opens `path` for a capture: made for the owner only, or emptied when it is an earlier capture
/// or already empty. Anything else that is there is refused, so a mistyped path never costs a disk
/// image (stock overwrites it).
#[cfg(any(unix, windows))]
pub fn create(path: &std::path::Path) -> io::Result<std::fs::File> {
    use std::io::Read as _;

    use crate::hostfs::OpenOptionsExt as _;
    match std::fs::File::open(path) {
        Ok(f) => {
            let mut head = Vec::new();
            if f.metadata()?.is_file() {
                f.take(4).read_to_end(&mut head)?;
                if !head.is_empty() && head != MAGIC {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the file exists and is not a capture"));
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)
}

/// The capture both of a device's NATs write to and its console starts and stops.
#[derive(Clone, Default)]
pub struct SharedCapture(Arc<Tap>);

#[derive(Default)]
struct Tap {
    on: AtomicBool,
    out: Mutex<Option<Box<dyn Write + Send>>>,
}

impl SharedCapture {
    fn out(&self) -> MutexGuard<'_, Option<Box<dyn Write + Send>>> {
        self.0.out.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Captures to `out` from the next frame, ending a capture already running (as stock's
    /// `network capture start` does).
    pub fn start(&self, mut out: Box<dyn Write + Send>) -> io::Result<()> {
        out.write_all(&file_header())?;
        *self.out() = Some(out);
        self.0.on.store(true, Ordering::Release);
        Ok(())
    }

    /// Ends the capture; whether one ran.
    pub fn stop(&self) -> bool {
        let mut out = self.out();
        self.0.on.store(false, Ordering::Release);
        out.take().is_some()
    }

    /// Records a frame the guest sent or was given, whole in one write, so the file is readable
    /// however emu ends. A write that fails (a full disk) ends the capture and says so.
    pub fn frame(&self, frame: &[u8]) {
        if !self.0.on.load(Ordering::Acquire) {
            return;
        }
        let mut out = self.out();
        let Some(w) = out.as_mut() else { return };
        let mut buf = Vec::with_capacity(16 + frame.len());
        // Read under the lock: two NATs' frames are in the file in the order of their times.
        record(&mut buf, SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default(), frame);
        if let Err(e) = w.write_all(&buf) {
            eprintln!("emu: net: the packet capture ended: {e}");
            self.0.on.store(false, Ordering::Release);
            *out = None;
        }
    }
}

impl std::fmt::Debug for SharedCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("SharedCapture").field(&self.0.on).finish()
    }
}

/// Two are equal when they are the same capture.
impl PartialEq for SharedCapture {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for SharedCapture {}

#[cfg(test)]
mod tests {
    use super::*;

    /// A writer the test reads back, failing once it holds `room` bytes.
    #[derive(Clone)]
    struct Sink(Arc<Mutex<Vec<u8>>>, usize);

    impl Sink {
        fn new(room: usize) -> Sink {
            Sink(Arc::default(), room)
        }
        fn bytes(&self) -> Vec<u8> {
            self.0.lock().expect("sink").clone()
        }
    }

    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut b = self.0.lock().expect("sink");
            if b.len() + buf.len() > self.1 {
                return Err(io::Error::other("full"));
            }
            b.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn the_header_and_records_are_libpcaps() {
        // The header `tcpdump -w` writes for an Ethernet interface on a little-endian host.
        let expect = [0xd4, 0xc3, 0xb2, 0xa1, 2, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0, 1, 0, 0, 0];
        assert_eq!(file_header(), expect);
        let mut out = Vec::new();
        record(&mut out, Duration::new(0x0102_0304, 5_000_999), b"abc");
        // 5,000 whole microseconds.
        assert_eq!(out, [4, 3, 2, 1, 0x88, 0x13, 0, 0, 3, 0, 0, 0, 3, 0, 0, 0, b'a', b'b', b'c']);
    }

    #[test]
    fn a_frame_past_the_snap_length_is_cut_and_keeps_its_length() {
        let mut out = Vec::new();
        let long = vec![7; SNAPLEN as usize + 5];
        record(&mut out, Duration::ZERO, &long);
        assert_eq!(out.len(), 16 + SNAPLEN as usize);
        assert_eq!(out[8..12], SNAPLEN.to_le_bytes());
        assert_eq!(out[12..16], (SNAPLEN + 5).to_le_bytes());
    }

    #[test]
    fn frames_are_recorded_only_between_start_and_stop() {
        let c = SharedCapture::default();
        assert!(!c.stop(), "none ran");
        c.frame(b"before");
        let (first, second) = (Sink::new(1000), Sink::new(1000));
        c.start(Box::new(first.clone())).expect("start");
        c.clone().frame(b"one");
        // A second start ends the first capture.
        c.start(Box::new(second.clone())).expect("start");
        c.frame(b"two");
        assert!(c.stop());
        c.frame(b"after");
        assert_eq!(first.bytes().len(), 24 + 16 + 3);
        assert!(first.bytes().ends_with(b"one"));
        assert_eq!(second.bytes().len(), 24 + 16 + 3);
        assert!(second.bytes().ends_with(b"two"));
    }

    #[test]
    fn a_failed_write_ends_the_capture_after_whole_records() {
        let c = SharedCapture::default();
        assert!(c.start(Box::new(Sink::new(3))).is_err(), "not even the header fits");
        assert!(!c.stop());
        let s = Sink::new(24 + 16 + 4);
        c.start(Box::new(s.clone())).expect("start");
        c.frame(b"four");
        c.frame(b"more");
        assert!(!c.stop(), "ended already");
        assert_eq!(s.bytes().len(), 24 + 16 + 4);
    }

    #[test]
    fn create_replaces_a_capture_and_leaves_any_other_file_alone() {
        let dir = std::env::temp_dir().join(format!("simee-pcap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("out.pcap");
        create(&path).expect("new").write_all(&file_header()).expect("write");
        drop(create(&path).expect("an earlier capture"));
        assert_eq!(std::fs::metadata(&path).expect("stat").len(), 0);
        drop(create(&path).expect("an empty file"));
        std::fs::write(&path, b"disk image").expect("write");
        assert_eq!(create(&path).expect_err("refused").kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).expect("read"), b"disk image");
        assert!(create(&dir).is_err(), "a directory");
        std::fs::remove_dir_all(&dir).expect("clean");
    }
}
