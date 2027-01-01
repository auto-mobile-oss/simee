//! The device view's live video (#1175): `GET /stream.avcc?t=<ticket>` on `simee mcp --http`, a
//! device's H.264 as `sim_recording::avcc_stream` envelopes that the view decodes with WebCodecs. Over
//! stdio there is no stream, and the view polls `screenshot`.
//!
//! The view runs in the host's sandboxed frame, which holds no bearer token and whose origin is
//! the host's, not a loopback one. So `device_view` hands it a ticket instead: random, naming one
//! device, made by a call that passed the client's policy and carrying that client's guarded
//! backend, so every stream it opens is checked against the same policy as a `screenshot` of that
//! device. A ticket nobody has used for [`TICKET_IDLE`](crate::tickets::TICKET_IDLE) is forgotten, and at most [`MAX_TICKETS`](crate::tickets::MAX_TICKETS)
//! are kept (the oldest go first). It only watches: input still goes through the tools.
//!
//! Backpressure: the encoder's queue for a viewer is short (`sim_api::video::VIEWER_QUEUE`); a
//! viewer that falls behind loses units there and picks the stream up at the next IDR. A write
//! that blocks past [`STALL`] (a viewer that stopped reading) ends its stream, and so does a unit that
//! takes longer than [`UNIT_STALLS`] of them (one that reads a little now and then). At most
//! [`MAX_VIEWERS`] streams run at once.

use std::cell::Cell;
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use sim_api::video::Next;
use sim_recording::avcc_stream::{self, Framed, Framer};

use crate::backend::{Backend, Video};
use crate::recording_files::write_within;
use crate::tickets::{Claimed, Tickets};

/// The stream's path.
pub const PATH: &str = "/stream.avcc";
/// How often an open stream looks at whether its credential still holds.
pub const RECHECK: Duration = Duration::from_secs(1);
/// Streams served at once.
pub const MAX_VIEWERS: usize = 8;
/// The longest one write to a viewer may block before the viewer is dropped (the default of
/// `http::Limits::stall`).
pub const STALL: Duration = Duration::from_secs(2);
/// The longest one unit may take to send, in stalls (10 s). A viewer that is behind for a moment waits out one stall at
/// most and then takes what is left at once, and an IDR of a megabyte passes at 1 Mbit/s; one that needs longer for a
/// single picture isn't watching a live device.
pub const UNIT_STALLS: u32 = 5;
/// How often a stream with nothing to send looks at whether to stop.
const POLL: Duration = Duration::from_millis(250);

/// The HTTP transport's streams: where they are served, and the tickets that open them.
pub struct Viewer {
    origin: String,
    tickets: Tickets<String>,
    active: AtomicUsize,
}

impl Viewer {
    /// Streams served at `origin` (`http://127.0.0.1:8377`).
    pub fn new(origin: impl Into<String>) -> Viewer {
        Viewer { origin: origin.into(), tickets: Tickets::new("/stream.avcc?t="), active: AtomicUsize::new(0) }
    }

    /// The same viewer for a server that authenticates its clients.
    pub fn authenticated(mut self) -> Viewer {
        self.tickets = self.tickets.authenticated();
        self
    }

    /// Where the streams are served: what the view's CSP lets it connect to.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// A ticket to stream `device` through `backend` (the calling client's guarded backend), as
    /// the URL that opens it.
    pub fn issue(&self, device: &str, backend: Arc<dyn Backend>, now: Instant) -> io::Result<String> {
        Ok(format!("{}{PATH}?t={}", self.origin, self.tickets.issue(device.to_owned(), backend, now)?))
    }

    /// [`Tickets::bind`].
    pub fn bind(&self, text: &str, credential: &str) {
        self.tickets.bind(text, credential);
    }

    /// [`Tickets::claim`]: the device is what it opens.
    pub fn claim(&self, ticket: &str, now: Instant, valid: &dyn Fn(&str) -> bool) -> Option<Claimed<String>> {
        self.tickets.claim(ticket, now, valid)
    }

    /// A place among the running streams, if one is free; held until dropped.
    pub fn admit(self: &Arc<Viewer>) -> Option<Admitted> {
        let taken = self.active.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < MAX_VIEWERS).then_some(n + 1));
        taken.ok().map(|_| Admitted(self.clone()))
    }

    /// Streams running now.
    pub fn active(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }
}

/// One running stream's place.
pub struct Admitted(Arc<Viewer>);

impl Drop for Admitted {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The ticket in a request's query (`t=`), or in a URL's.
pub fn ticket_of(query: &str) -> Option<&str> {
    let query = query.split_once('?').map_or(query, |(_, q)| q);
    query.split('&').find_map(|pair| pair.strip_prefix("t=")).filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// How a stream ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    /// The encoder stopped; the viewer was told why.
    Source(String),
    /// The server is stopping, or the viewer's credential no longer holds; the viewer was told, unless it was in the
    /// middle of a unit.
    Stopping(&'static str),
    /// A write failed or blocked past [`STALL`], or a unit took too long: the viewer is gone or too slow.
    Viewer(io::ErrorKind),
    /// The viewer closed its side.
    Closed,
}

/// Sends `video` to `out` as envelopes until the source ends, `stopping` says so, `closed` says
/// the viewer left, a write fails (`out` is expected to time out writes at [`STALL`]) or one unit takes longer than
/// `within`. `stopping` is asked between a unit's writes too; the connection must close after this.
pub fn pump(
    video: &mut dyn Video,
    out: &mut dyn Write,
    within: Duration,
    stopping: &dyn Fn() -> Option<&'static str>,
    closed: &mut dyn FnMut() -> bool,
) -> Ended {
    let mut framer = Framer::new();
    let mut buf = Vec::new();
    let send = |out: &mut dyn Write, bytes: &[u8]| {
        // The loop has just asked: a unit's first write is always made, so a stop is seen between units, where the viewer
        // can be told, or once part of one is out.
        let (begun, why) = (Cell::new(false), Cell::new(None));
        let stop = || {
            if begun.replace(true) {
                why.set(stopping());
            }
            why.get().is_some()
        };
        let sent = write_within(bytes, out, within, &stop).and_then(|()| out.flush());
        sent.map_err(|e| why.get().map_or(Ended::Viewer(e.kind()), Ended::Stopping))
    };
    let end = |out: &mut dyn Write, why: &str| {
        let _ = write_within(&avcc_stream::end(why), out, within, &|| false).and_then(|()| out.flush());
    };
    loop {
        if let Some(why) = stopping() {
            end(out, why);
            return Ended::Stopping(why);
        }
        match video.next(POLL) {
            Next::Unit(unit) => {
                if video.lost() {
                    framer.lost();
                }
                buf.clear();
                let pts_us = u64::try_from(unit.pts.as_micros()).unwrap_or(u64::MAX);
                match framer.push(&unit.data, pts_us, unit.keyframe, &mut buf) {
                    Ok(Framed::Sent { .. }) => {
                        if let Err(e) = send(out, &buf) {
                            return e;
                        }
                    }
                    Ok(Framed::Skipped) => {}
                    // A unit the page couldn't decode: wait for the next IDR, and ask for it.
                    Err(_) => video.request_keyframe(),
                }
            }
            Next::Idle => {
                if closed() {
                    return Ended::Closed;
                }
            }
            Next::Ended(why) => {
                end(out, &why);
                return Ended::Source(why);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use serde_json::Value;
    use sim_api::video::AccessUnit;
    use sim_recording::avcc_stream::{Envelope, Reader};

    use super::*;
    use crate::tickets::{MAX_TICKETS, TICKET_IDLE, TICKET_MAX};

    /// A limit no test reaches.
    const LONG: Duration = Duration::from_secs(60);
    const SPS: &[u8] = &[0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1f, 0xab];
    const PPS: &[u8] = &[0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80];

    fn unit(n: u8, keyframe: bool) -> Next {
        let mut data = Vec::new();
        if keyframe {
            data.extend_from_slice(SPS);
            data.extend_from_slice(PPS);
        }
        data.extend_from_slice(&[0, 0, 0, 1, if keyframe { 0x65 } else { 0x41 }, n]);
        Next::Unit(Arc::new(AccessUnit {
            data,
            pts: Duration::from_millis(u64::from(n) * 33),
            keyframe,
            heartbeat: false,
            encode_time: Duration::ZERO,
        }))
    }

    /// What a test feeds: units in order, `lost` marks before some.
    #[derive(Default)]
    struct Script {
        steps: VecDeque<(bool, Next)>,
        keyframes_asked: std::cell::Cell<usize>,
        lost_now: bool,
    }

    impl Video for Script {
        fn next(&mut self, _: Duration) -> Next {
            match self.steps.pop_front() {
                Some((lost, next)) => {
                    self.lost_now = lost;
                    next
                }
                None => Next::Ended("script over".into()),
            }
        }

        fn lost(&mut self) -> bool {
            std::mem::take(&mut self.lost_now)
        }

        fn request_keyframe(&self) {
            self.keyframes_asked.set(self.keyframes_asked.get() + 1);
        }
    }

    fn envelopes(bytes: &[u8]) -> Vec<Envelope> {
        let mut r = Reader::new();
        r.feed(bytes);
        std::iter::from_fn(|| r.envelope().expect("envelope")).collect()
    }

    fn frames(env: &[Envelope]) -> Vec<(u8, bool)> {
        env.iter()
            .filter_map(|e| match e {
                Envelope::Frame { key, sample, .. } => Some((*sample.last().expect("byte"), *key)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_viewer_gets_the_config_and_an_idr_first_then_units_in_order_then_why_it_ended() {
        let mut video = Script::default();
        // A delta before any IDR (a hub that hadn't held it back) is never sent.
        for (n, key) in [(0, false), (1, true), (2, false), (3, false)] {
            video.steps.push_back((false, unit(n, key)));
        }
        let mut out = Vec::new();
        let ended = pump(&mut video, &mut out, LONG, &|| None, &mut || false);
        assert_eq!(ended, Ended::Source("script over".into()));
        let env = envelopes(&out);
        assert!(matches!(env[0], Envelope::Config(_)), "{env:?}");
        assert_eq!(frames(&env), vec![(1, true), (2, false), (3, false)]);
        assert_eq!(env.last(), Some(&Envelope::End("script over".into())));
    }

    #[test]
    fn after_units_were_lost_the_viewer_resumes_at_the_next_idr() {
        let mut video = Script::default();
        video.steps.extend([
            (false, unit(1, true)),
            (false, unit(2, false)),
            (true, unit(5, false)),
            (false, unit(6, false)),
            (false, unit(7, true)),
        ]);
        let mut out = Vec::new();
        pump(&mut video, &mut out, LONG, &|| None, &mut || false);
        assert_eq!(frames(&envelopes(&out)), vec![(1, true), (2, false), (7, true)]);
    }

    #[test]
    fn a_unit_the_page_could_not_decode_is_dropped_and_an_idr_asked_for() {
        let mut video = Script::default();
        let bare = Next::Unit(Arc::new(AccessUnit {
            data: vec![0, 0, 0, 1, 0x65, 9],
            pts: Duration::ZERO,
            keyframe: true,
            heartbeat: false,
            encode_time: Duration::ZERO,
        }));
        video.steps.extend([(false, bare), (false, unit(2, false)), (false, unit(3, true))]);
        let mut out = Vec::new();
        pump(&mut video, &mut out, LONG, &|| None, &mut || false);
        assert_eq!(video.keyframes_asked.get(), 1);
        assert_eq!(frames(&envelopes(&out)), vec![(3, true)]);
    }

    /// A viewer that stopped reading: every write blocks until the socket's timeout.
    struct Stalled;

    impl Write for Stalled {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::WouldBlock.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_slow_viewer_is_dropped_at_its_first_stalled_write() {
        let mut video = Script::default();
        video.steps.extend([(false, unit(1, true)), (false, unit(2, false))]);
        assert_eq!(pump(&mut video, &mut Stalled, LONG, &|| None, &mut || false), Ended::Viewer(io::ErrorKind::WouldBlock));
        assert_eq!(video.steps.len(), 1, "it stopped at the first write");
    }

    /// A viewer that takes `most` bytes a write, each after `wait`, and calls `each` with what it has.
    struct Taking<'a> {
        got: Vec<u8>,
        most: usize,
        wait: Duration,
        each: &'a dyn Fn(usize),
    }

    impl Write for Taking<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            std::thread::sleep(self.wait);
            let n = bytes.len().min(self.most);
            self.got.extend_from_slice(&bytes[..n]);
            (self.each)(self.got.len());
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A key frame of 200 KB, which takes many writes.
    fn big_unit() -> Next {
        let Next::Unit(small) = unit(1, true) else { unreachable!() };
        let mut data = small.data.clone();
        data.extend(std::iter::repeat_n(7, 200_000));
        Next::Unit(Arc::new(AccessUnit { data, pts: Duration::ZERO, keyframe: true, heartbeat: false, encode_time: Duration::ZERO }))
    }

    #[test]
    fn a_viewer_that_takes_a_little_now_and_then_ends() {
        let mut video = Script::default();
        video.steps.extend([(false, big_unit()), (false, unit(2, false))]);
        let mut slow = Taking { got: Vec::new(), most: 10, wait: Duration::from_millis(5), each: &|_| {} };
        let ended = pump(&mut video, &mut slow, Duration::from_millis(60), &|| None, &mut || false);
        assert_eq!(ended, Ended::Viewer(io::ErrorKind::TimedOut));
        assert!(slow.got.len() < 200_000 && video.steps.len() == 1, "{} bytes", slow.got.len());
    }

    /// The limit is a unit's, not the stream's.
    #[test]
    fn a_viewer_that_is_behind_for_a_moment_gets_every_unit() {
        let mut video = Script::default();
        video.steps.push_back((false, unit(1, true)));
        video.steps.extend((2..42).map(|n| (false, unit(n, false))));
        let mut out = Taking { got: Vec::new(), most: usize::MAX, wait: Duration::from_millis(50), each: &|_| {} };
        let ended = pump(&mut video, &mut out, Duration::from_secs(1), &|| None, &mut || false);
        assert_eq!((ended, frames(&envelopes(&out.got)).len()), (Ended::Source("script over".into()), 41));
    }

    #[test]
    fn a_stop_is_seen_within_a_unit_and_told_only_between_units() {
        let stop = Cell::new(false);
        let stopping = || stop.get().then_some("the ticket's lifetime ended");
        let mut video = Script::default();
        video.steps.extend([(false, big_unit()), (false, unit(2, false))]);
        let mut out = Taking { got: Vec::new(), most: usize::MAX, wait: Duration::ZERO, each: &|len| stop.set(len > 10_000) };
        assert_eq!(pump(&mut video, &mut out, LONG, &stopping, &mut || false), Ended::Stopping("the ticket's lifetime ended"));
        assert!(out.got.len() < 50_000, "{} bytes", out.got.len());
        assert!(!envelopes(&out.got).iter().any(|e| matches!(e, Envelope::End(_))), "nothing follows half a unit");
        // During the last write of a unit: it is whole, and the viewer is told.
        stop.set(false);
        let mut video = Script::default();
        video.steps.extend([(false, unit(1, true)), (false, unit(2, false))]);
        let mut out = Taking { got: Vec::new(), most: usize::MAX, wait: Duration::ZERO, each: &|_| stop.set(true) };
        assert_eq!(pump(&mut video, &mut out, LONG, &stopping, &mut || false), Ended::Stopping("the ticket's lifetime ended"));
        let env = envelopes(&out.got);
        assert_eq!((frames(&env).len(), env.last()), (1, Some(&Envelope::End("the ticket's lifetime ended".into()))));
    }

    #[test]
    fn a_stream_ends_when_the_server_stops_or_the_viewer_leaves() {
        let mut video = Script::default();
        video.steps.push_back((false, Next::Idle));
        let mut out = Vec::new();
        assert_eq!(
            pump(&mut video, &mut out, LONG, &|| Some("the server is stopping"), &mut || false),
            Ended::Stopping("the server is stopping")
        );
        assert_eq!(envelopes(&out), vec![Envelope::End("the server is stopping".into())]);
        assert_eq!(pump(&mut video, &mut Vec::new(), LONG, &|| None, &mut || true), Ended::Closed);
    }

    struct Nothing;

    impl Backend for Nothing {
        fn call(&self, _: &str, _: &Value) -> Result<Value, String> {
            Err("none".into())
        }
    }

    #[test]
    fn tickets_name_one_device_last_while_used_and_are_bounded() {
        let viewer = Arc::new(Viewer::new("http://127.0.0.1:8377"));
        let t0 = Instant::now();
        let url = viewer.issue("phone", Arc::new(Nothing), t0).expect("ticket");
        assert!(url.starts_with("http://127.0.0.1:8377/stream.avcc?t="), "{url}");
        let ticket = ticket_of(&url).expect("ticket in the url");
        assert_eq!(ticket.len(), 64);
        let Claimed { what: device, .. } = viewer.claim(ticket, t0 + TICKET_IDLE / 2, &|_| true).expect("live");
        assert_eq!(device, "phone");
        // Using it kept it live past its first deadline; idle past it, it's gone.
        assert!(viewer.claim(ticket, t0 + TICKET_IDLE, &|_| true).is_some());
        assert!(viewer.claim(ticket, t0 + TICKET_IDLE * 3, &|_| true).is_none());
        assert!(viewer.claim(ticket, t0, &|_| true).is_none(), "forgotten");
        assert!(viewer.claim("00", t0, &|_| true).is_none());

        let first = viewer.issue("a", Arc::new(Nothing), t0).expect("first");
        for n in 0..MAX_TICKETS {
            viewer.issue("b", Arc::new(Nothing), t0 + Duration::from_millis(n as u64 + 1)).expect("more");
        }
        assert!(viewer.claim(ticket_of(&first).expect("t"), t0 + Duration::from_secs(1), &|_| true).is_none(), "the oldest went first");

        assert_eq!(ticket_of("/stream.avcc?x=1&t=abc"), Some("abc"));
        assert_eq!(ticket_of("/stream.avcc?t=zz"), None);
        assert_eq!(ticket_of("/stream.avcc"), None);
        assert_eq!(ticket_of("t=ab12"), Some("ab12"));
    }

    #[test]
    fn an_authenticated_ticket_opens_only_bound_and_only_while_its_credential_holds() {
        let viewer = Arc::new(Viewer::new("http://127.0.0.1:1").authenticated());
        let t0 = Instant::now();
        let url = viewer.issue("phone", Arc::new(Nothing), t0).expect("ticket");
        let id = ticket_of(&url).expect("id");
        assert!(viewer.claim(id, t0, &|_| true).is_none(), "unbound: refused, and forgotten");
        let url = viewer.issue("phone", Arc::new(Nothing), t0).expect("ticket");
        let id = ticket_of(&url).expect("id");
        viewer.bind(&format!("{{\"stream\":{{\"url\":\"{url}\"}}}}"), "Bearer one");
        viewer.bind(&url, "Bearer two");
        let claimed = viewer.claim(id, t0, &|c| c == "Bearer one").expect("bound to the first credential");
        assert_eq!(claimed.credential.as_deref(), Some("Bearer one"));
        assert!(viewer.claim(id, t0, &|_| false).is_none(), "the credential was revoked");
        assert!(viewer.claim(id, t0, &|_| true).is_none(), "and the ticket went with it");
    }

    #[test]
    fn a_ticket_ends_at_its_absolute_lifetime_however_often_it_is_used() {
        let viewer = Arc::new(Viewer::new("http://127.0.0.1:1"));
        let t0 = Instant::now();
        let url = viewer.issue("phone", Arc::new(Nothing), t0).expect("ticket");
        let id = ticket_of(&url).expect("id");
        let mut now = t0;
        while now + TICKET_IDLE / 2 < t0 + TICKET_MAX {
            now += TICKET_IDLE / 2;
            let claimed = viewer.claim(id, now, &|_| true).expect("in use, within its lifetime");
            assert_eq!(claimed.expires, t0 + TICKET_MAX);
        }
        assert!(viewer.claim(id, t0 + TICKET_MAX, &|_| true).is_none());
    }

    #[test]
    fn at_most_max_viewers_stream_at_once() {
        let viewer = Arc::new(Viewer::new("http://127.0.0.1:1"));
        let held: Vec<Admitted> = (0..MAX_VIEWERS).map(|_| viewer.admit().expect("room")).collect();
        assert!(viewer.admit().is_none());
        drop(held);
        assert_eq!(viewer.active(), 0);
        assert!(viewer.admit().is_some());
    }
}
