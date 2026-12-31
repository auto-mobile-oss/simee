//! A recording's files for a player in a browser (#6293): `GET` and `HEAD`
//! `/recording/<ticket>/<path>` on `simee mcp --http`.
//!
//! The first answer of `recording_files` (a call without `since`) carries `url`, which ends in the ticket
//! and a `/`, so a page resolves the manifest's relative paths against it. The page holds no bearer
//! token: the ticket ([`crate::tickets`], as the device view's stream has) names one recording and
//! carries the calling client's guarded backend.
//!
//! - **Which files.** A path is only ever compared with what the recording's listing names now
//!   ([`sim_recording::recording::RecordingStore::open_listed`]). While it records, only sealed files.
//! - **Secrets.** A recording's rows are redacted wherever a tool shows them unless `reveal: true`, which
//!   is confirmed. So a ticket opens only what holds none ([`sim_api::is_plain_file`]), and the manifest as a
//!   redacted bundle has it; one that `recording_files {reveal: true}` gave opens every file as it is.
//! - **Nothing runs here.** No file is served as a type that a browser would run on this server's origin.
//! - **Bounds.** A file goes out in pieces of 64 KiB, at most [`MAX_TRANSFERS`] at once, and a write that
//!   blocks past `http::Limits::stall`, or a piece that takes [`PIECE_STALLS`] times that, ends its transfer.

use std::io::{self, SeekFrom, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::backend::Backend;
use crate::tickets::{Claimed, Tickets};

/// What the path of every file starts with; the ticket follows.
pub const PREFIX: &str = "/recording/";
/// Files sent at once.
pub const MAX_TRANSFERS: usize = 16;
/// What is read of a file, and written, at a time.
const PIECE: usize = 64 << 10;
/// The most given to one write. The system may wait several times within one, for its limit each time.
const ONE_WRITE: usize = 8 << 10;
/// How many times `http::Limits::stall` a piece may take: 20 s, which is 3 KiB/s.
pub const PIECE_STALLS: u32 = 10;

/// What a ticket opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opens {
    /// The recording's id.
    pub id: String,
    /// Whether the call that made the ticket was confirmed to show what was typed and sent.
    pub reveal: bool,
}

/// The HTTP transport's recordings: where they are served, and the tickets that open them.
pub struct RecordingFiles {
    origin: String,
    tickets: Tickets<Opens>,
    active: AtomicUsize,
}

impl RecordingFiles {
    /// Files served at `origin` (`http://127.0.0.1:8377`), by a server that authenticates its clients or not.
    pub fn new(origin: impl Into<String>, authenticated: bool) -> RecordingFiles {
        let tickets = Tickets::new(PREFIX);
        let tickets = if authenticated { tickets.authenticated().keeping_unbound() } else { tickets };
        RecordingFiles { origin: origin.into(), tickets, active: AtomicUsize::new(0) }
    }

    /// The URL that the paths of a recording's files go after, with a new ticket in it.
    pub fn issue(&self, opens: Opens, backend: Arc<dyn Backend>, now: Instant) -> io::Result<String> {
        Ok(format!("{}{PREFIX}{}/", self.origin, self.tickets.issue(opens, backend, now)?))
    }

    /// [`Tickets::bind`].
    pub fn bind(&self, text: &str, credential: &str) {
        self.tickets.bind(text, credential);
    }

    /// [`Tickets::claim`].
    pub fn claim(&self, ticket: &str, now: Instant, valid: &dyn Fn(&str) -> bool) -> Option<Claimed<Opens>> {
        self.tickets.claim(ticket, now, valid)
    }

    /// [`Tickets::touch`].
    pub fn touch(&self, ticket: &str, now: Instant) {
        self.tickets.touch(ticket, now);
    }

    /// A place among the running transfers, if one is free; held until dropped.
    pub fn admit(self: &Arc<RecordingFiles>) -> Option<Admitted> {
        let taken = self.active.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < MAX_TRANSFERS).then_some(n + 1));
        taken.ok().map(|_| Admitted(self.clone()))
    }

    /// Transfers running now.
    pub fn active(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }
}

/// One running transfer's place.
pub struct Admitted(Arc<RecordingFiles>);

impl Drop for Admitted {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The ticket and the rest of a request's path under [`PREFIX`], the rest as it was sent.
pub fn split(path: &str) -> Option<(&str, &str)> {
    let (ticket, rest) = path.strip_prefix(PREFIX)?.split_once('/')?;
    (!ticket.is_empty() && ticket.bytes().all(|b| b.is_ascii_hexdigit())).then_some((ticket, rest))
}

/// The recording's path that `sent` names, percent-decoded a part at a time: `None` when a part hides a
/// separator (`%2F`) or the path isn't one a recording could have (`..`, an empty part).
pub fn decode(sent: &str) -> Option<String> {
    let mut path = Vec::with_capacity(sent.len());
    let mut bytes = sent.bytes();
    while let Some(b) = bytes.next() {
        path.push(if b == b'%' {
            let mut digit = || char::from(bytes.next()?).to_digit(16);
            let decoded = u8::try_from(digit()? * 16 + digit()?).ok()?;
            if decoded == b'/' {
                return None;
            }
            decoded
        } else {
            b
        });
    }
    String::from_utf8(path).ok().filter(|p| sim_recording::recording::valid_relative_path(p))
}

/// The `Content-Type` of the file at `path`: never one that a browser runs or shows as a page.
pub fn content_type(path: &str) -> &'static str {
    match path.rsplit('/').next().and_then(|name| name.rsplit_once('.')).map(|(_, ext)| ext) {
        Some("json") => "application/json",
        Some("jsonl") => "application/x-ndjson",
        Some("webm") => "video/webm",
        Some("mp4" | "m4s") => "video/mp4",
        _ => "application/octet-stream",
    }
}

/// What a `Range` header asks for of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// All of it: no range, or one that isn't understood (several, another unit), which HTTP says to ignore.
    Whole,
    /// `len` bytes from `start`, at least one.
    Range { start: u64, len: u64 },
    /// Nothing the file has.
    Unsatisfiable,
}

/// The part of a file of `size` bytes that `header`, a `Range`, asks for.
pub fn part(header: Option<&str>, size: u64) -> Part {
    // Past `u64` is past the end of any file.
    let number = |s: &str| (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().unwrap_or(u64::MAX));
    let Some((unit, spec)) = header.and_then(|h| h.split_once('=')) else { return Part::Whole };
    let Some((first, last)) = spec.trim().split_once('-').filter(|_| unit.trim().eq_ignore_ascii_case("bytes")) else {
        return Part::Whole;
    };
    let (start, end) = match (number(first), number(last)) {
        (Some(start), None) if last.is_empty() => (start, size),
        (Some(start), Some(last)) if start <= last => (start, last.saturating_add(1).min(size)),
        (None, Some(suffix)) if first.is_empty() => (if suffix == 0 { size } else { size.saturating_sub(suffix) }, size),
        _ => return Part::Whole,
    };
    if start < end { Part::Range { start, len: end - start } } else { Part::Unsatisfiable }
}

/// Whether `header`, an `If-Match`, names `etag`.
pub fn matches(header: &str, etag: &str) -> bool {
    header.trim() == "*" || header.split(',').any(|t| t.trim() == etag)
}

/// Sends `len` bytes of `body` from `start` to `out` a piece at a time, until `stopping`, a write fails, or a piece takes
/// longer than `within`: a client that takes a little now and then would hold its place for hours. An error leaves the body
/// short of its `Content-Length`: the connection must then close.
pub fn send(
    body: &mut dyn sim_api::Body,
    start: u64,
    len: u64,
    out: &mut dyn Write,
    within: Duration,
    stopping: &dyn Fn() -> bool,
) -> io::Result<()> {
    body.seek(SeekFrom::Start(start))?;
    let mut buf = vec![0; usize::try_from(len).unwrap_or(PIECE).min(PIECE)];
    let mut left = len;
    while left > 0 {
        let want = usize::try_from(left).unwrap_or(PIECE).min(buf.len());
        body.read_exact(&mut buf[..want])?;
        write_within(&buf[..want], out, within, stopping)?;
        left -= want as u64;
    }
    out.flush()
}

/// Writes all of `bytes`, looking at `stopping` and the time before each write.
pub fn write_within(mut bytes: &[u8], out: &mut dyn Write, within: Duration, stopping: &dyn Fn() -> bool) -> io::Result<()> {
    let begun = Instant::now();
    while !bytes.is_empty() {
        if stopping() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if begun.elapsed() >= within {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match out.write(&bytes[..bytes.len().min(ONE_WRITE)]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => bytes = &bytes[n..],
            // The system's, not `stopping`.
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_a_part_of_the_file_or_ignored_or_unsatisfiable() {
        let range = |start, len| Part::Range { start, len };
        for (header, want) in [
            ("bytes=0-0", range(0, 1)),
            ("bytes=2-5", range(2, 4)),
            ("Bytes=2-99", range(2, 8)),
            ("bytes=9-", range(9, 1)),
            ("bytes=-3", range(7, 3)),
            ("bytes=-99", range(0, 10)),
            ("bytes=3-99999999999999999999999", range(3, 7)),
            ("bytes=10-", Part::Unsatisfiable),
            ("bytes=10-12", Part::Unsatisfiable),
            ("bytes=99999999999999999999999-", Part::Unsatisfiable),
            ("bytes=-0", Part::Unsatisfiable),
            // Not one range of bytes: the whole file.
            ("bytes=0-1,4-5", Part::Whole),
            ("bytes=5-2", Part::Whole),
            ("bytes=-", Part::Whole),
            ("bytes=+1-2", Part::Whole),
            ("bytes", Part::Whole),
            ("rows=0-1", Part::Whole),
        ] {
            assert_eq!(part(Some(header), 10), want, "{header}");
        }
        assert_eq!(part(None, 10), Part::Whole);
        assert_eq!(part(Some("bytes=0-"), 0), Part::Unsatisfiable);
    }

    #[test]
    fn a_sent_path_is_decoded_once_and_hides_no_separator() {
        assert_eq!(decode("video/seg-000000.m4s").as_deref(), Some("video/seg-000000.m4s"));
        assert_eq!(decode("attachments/a%20b%25.txt").as_deref(), Some("attachments/a b%.txt"));
        for bad in [
            "",
            "/",
            "/etc/passwd",
            "../x",
            "video/../../x",
            "video/%2e%2e/x",
            "%2E%2E/x",
            "video%2Fx",
            "video%2fx",
            "video%5Cx",
            "video//x",
            "./x",
            "C:/x",
            "a%00",
            "a%0a",
            "a%",
            "a%2",
            "a%zz",
            "a%+1",
            "%ff",
        ] {
            assert_eq!(decode(bad), None, "{bad}");
        }
        assert_eq!(decode("%252e%252e/x").as_deref(), Some("%2e%2e/x"), "a name, not a parent");
        assert_eq!(split("/recording/ab12/video/x"), Some(("ab12", "video/x")));
        for bad in ["/recording/ab12", "/recording//x", "/recording/zz/x", "/recordings/ab/x"] {
            assert_eq!(split(bad), None, "{bad}");
        }
    }

    #[test]
    fn no_file_is_served_as_a_page() {
        assert_eq!(content_type("attachments/a.html"), "application/octet-stream");
        assert_eq!(content_type("video/seg-000000.m4s"), "video/mp4");
    }

    /// Takes a byte at a time, as a socket whose client hardly reads.
    struct Trickle(usize, Duration);

    impl Write for Trickle {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            std::thread::sleep(self.1);
            self.0 += 1;
            Ok(1)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Each write gets somewhere, so no write's own limit ends it.
    #[test]
    fn a_client_that_takes_a_byte_at_a_time_ends_its_transfer() {
        let mut body = io::Cursor::new(vec![0; 4 * PIECE]);
        let mut out = Trickle(0, Duration::from_millis(1));
        let e = send(&mut body, 0, PIECE as u64, &mut out, Duration::from_millis(50), &|| false).expect_err("too slow");
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert!(out.0 <= 50, "{} writes", out.0);
        // What ends a transfer is looked at after each byte it took.
        let (mut out, looks) = (Trickle(0, Duration::ZERO), std::cell::Cell::new(0));
        let stop = || {
            looks.set(looks.get() + 1);
            looks.get() > 5
        };
        let e = send(&mut body, 0, 4 * PIECE as u64, &mut out, Duration::from_secs(60), &stop).expect_err("stopped");
        assert_eq!((e.kind(), out.0), (io::ErrorKind::Interrupted, 5));
        // One that keeps up gets the bytes asked for.
        let (mut body, mut out) = (io::Cursor::new((0..=255).cycle().take(3 * PIECE).collect::<Vec<u8>>()), Vec::new());
        send(&mut body, 5, 2 * PIECE as u64, &mut out, Duration::from_secs(60), &|| false).expect("sent");
        assert!(out == body.get_ref()[5..5 + 2 * PIECE]);
    }

    #[test]
    fn at_most_max_transfers_run_at_once() {
        let files = Arc::new(RecordingFiles::new("http://127.0.0.1:1", false));
        let held: Vec<Admitted> = (0..MAX_TRANSFERS).map(|_| files.admit().expect("room")).collect();
        assert!(files.admit().is_none());
        drop(held);
        assert_eq!(files.active(), 0);
    }
}
