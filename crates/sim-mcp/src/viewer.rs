//! The device view's live video (#1175): `GET /stream.avcc?t=<ticket>` on `simee mcp --http`, a
//! device's H.264 as `sim_recording::avcc_stream` envelopes that the view decodes with WebCodecs. Over
//! stdio there is no stream, and the view polls `screenshot`.
//!
//! The view runs in the host's sandboxed frame, which holds no bearer token and whose origin is
//! the host's, not a loopback one. So `device_view` hands it a ticket instead: random, naming one
//! device, made by a call that passed the client's policy and carrying that client's guarded
//! backend, so every stream it opens is checked against the same policy as a `screenshot` of that
//! device. A ticket nobody has used for [`TICKET_IDLE`] is forgotten, and at most [`MAX_TICKETS`]
//! are kept (the oldest go first). It only watches: input still goes through the tools.
//!
//! Backpressure: the encoder's queue for a viewer is short (`sim_api::video::VIEWER_QUEUE`); a
//! viewer that falls behind loses units there and picks the stream up at the next IDR. A write
//! that blocks past [`STALL`] (a viewer that stopped reading) ends its stream, and at most
//! [`MAX_VIEWERS`] streams run at once.

use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sim_api::video::Next;
use sim_recording::avcc_stream::{self, Framed, Framer};

use crate::backend::{Backend, Video};

/// The stream's path.
pub const PATH: &str = "/stream.avcc";
/// How long a ticket lasts unused.
pub const TICKET_IDLE: Duration = Duration::from_secs(600);
/// The longest a ticket lasts, used or not: a stream is never held open past it either.
pub const TICKET_MAX: Duration = Duration::from_secs(3600);
/// How often an open stream looks at whether its credential still holds.
pub const RECHECK: Duration = Duration::from_secs(1);
/// Tickets kept at once.
pub const MAX_TICKETS: usize = 64;
/// Streams served at once.
pub const MAX_VIEWERS: usize = 8;
/// The longest one write to a viewer may block before the viewer is dropped.
#[cfg(not(test))]
pub const STALL: Duration = Duration::from_secs(2);
/// A quarter of that in tests: a loopback viewer that stopped reading fills its buffers at once.
#[cfg(test)]
pub const STALL: Duration = Duration::from_millis(500);
/// How often a stream with nothing to send looks at whether to stop.
const POLL: Duration = Duration::from_millis(250);

struct Ticket {
    device: String,
    backend: Arc<dyn Backend>,
    used: Instant,
    born: Instant,
    /// The `Authorization` header of the request that got the ticket, once the transport said it.
    credential: Option<String>,
}

/// A live ticket's claim: what it opens, and until when.
pub struct Claimed {
    pub device: String,
    pub backend: Arc<dyn Backend>,
    /// The credential the ticket was minted under, to check again while the stream runs.
    pub credential: Option<String>,
    /// When the ticket's absolute lifetime ends.
    pub expires: Instant,
}

/// The HTTP transport's streams: where they are served, and the tickets that open them.
pub struct Viewer {
    origin: String,
    tickets: Mutex<HashMap<String, Ticket>>,
    active: AtomicUsize,
    /// Whether the server authenticates: a ticket then opens only once bound to the credential it
    /// was minted under, and only while that credential still checks out.
    authenticated: bool,
}

impl Viewer {
    /// Streams served at `origin` (`http://127.0.0.1:8377`).
    pub fn new(origin: impl Into<String>) -> Viewer {
        Viewer { origin: origin.into(), tickets: Mutex::default(), active: AtomicUsize::new(0), authenticated: false }
    }

    /// The same viewer for a server that authenticates its clients.
    pub fn authenticated(mut self) -> Viewer {
        self.authenticated = true;
        self
    }

    /// Where the streams are served: what the view's CSP lets it connect to.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// A ticket to stream `device` through `backend` (the calling client's guarded backend), as
    /// the URL that opens it.
    pub fn issue(&self, device: &str, backend: Arc<dyn Backend>, now: Instant) -> io::Result<String> {
        let ticket = sim_core::entropy::hex(32)?;
        let mut tickets = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        tickets.retain(|_, t| live(t, now));
        while tickets.len() >= MAX_TICKETS {
            let Some(oldest) = tickets.iter().min_by_key(|(_, t)| t.used).map(|(k, _)| k.clone()) else { break };
            tickets.remove(&oldest);
        }
        tickets.insert(ticket.clone(), Ticket { device: device.to_owned(), backend, used: now, born: now, credential: None });
        Ok(format!("{}{PATH}?t={ticket}", self.origin))
    }

    /// Binds the tickets whose URLs `text` (a response to the client) carries to `credential`, the
    /// `Authorization` header that request passed. A ticket already bound keeps its first.
    pub fn bind(&self, text: &str, credential: &str) {
        let mut tickets = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        for (at, _) in text.match_indices("/stream.avcc?t=") {
            let after = &text[at + "/stream.avcc?t=".len()..];
            let id = &after[..after.bytes().take_while(u8::is_ascii_hexdigit).count()];
            if let Some(t) = tickets.get_mut(id)
                && t.credential.is_none()
            {
                t.credential = Some(credential.to_owned());
            }
        }
    }

    /// What `ticket` opens, if it is live and its credential still `valid`; using it keeps it
    /// idle-live, never past [`TICKET_MAX`]. A ticket whose credential fails is forgotten.
    pub fn claim(&self, ticket: &str, now: Instant, valid: &dyn Fn(&str) -> bool) -> Option<Claimed> {
        let mut tickets = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        let t = tickets.get_mut(ticket)?;
        let credential_ok = match &t.credential {
            Some(c) => valid(c),
            None => !self.authenticated,
        };
        if !live(t, now) || !credential_ok {
            tickets.remove(ticket);
            return None;
        }
        t.used = now;
        Some(Claimed {
            device: t.device.clone(),
            backend: t.backend.clone(),
            credential: t.credential.clone(),
            expires: t.born + TICKET_MAX,
        })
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

fn live(t: &Ticket, now: Instant) -> bool {
    now.saturating_duration_since(t.used) < TICKET_IDLE && now.saturating_duration_since(t.born) < TICKET_MAX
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
    /// The server is stopping, or the viewer's credential no longer holds; the viewer was told.
    Stopping(&'static str),
    /// A write failed or blocked past [`STALL`]: the viewer is gone or too slow.
    Viewer(io::ErrorKind),
    /// The viewer closed its side.
    Closed,
}

/// Sends `video` to `out` as envelopes until the source ends, `stopping` says so, `closed` says
/// the viewer left, or a write fails (`out` is expected to time out writes at [`STALL`]).
pub fn pump(
    video: &mut dyn Video,
    out: &mut dyn Write,
    stopping: &dyn Fn() -> Option<&'static str>,
    closed: &mut dyn FnMut() -> bool,
) -> Ended {
    let mut framer = Framer::new();
    let mut buf = Vec::new();
    let send = |out: &mut dyn Write, bytes: &[u8]| out.write_all(bytes).and_then(|()| out.flush()).map_err(|e| Ended::Viewer(e.kind()));
    loop {
        if let Some(why) = stopping() {
            let _ = send(out, &avcc_stream::end(why));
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
                let _ = send(out, &avcc_stream::end(&why));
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
        let ended = pump(&mut video, &mut out, &|| None, &mut || false);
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
        pump(&mut video, &mut out, &|| None, &mut || false);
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
        pump(&mut video, &mut out, &|| None, &mut || false);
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
        assert_eq!(pump(&mut video, &mut Stalled, &|| None, &mut || false), Ended::Viewer(io::ErrorKind::WouldBlock));
        assert_eq!(video.steps.len(), 1, "it stopped at the first write");
    }

    #[test]
    fn a_stream_ends_when_the_server_stops_or_the_viewer_leaves() {
        let mut video = Script::default();
        video.steps.push_back((false, Next::Idle));
        let mut out = Vec::new();
        assert_eq!(
            pump(&mut video, &mut out, &|| Some("the server is stopping"), &mut || false),
            Ended::Stopping("the server is stopping")
        );
        assert_eq!(envelopes(&out), vec![Envelope::End("the server is stopping".into())]);
        assert_eq!(pump(&mut video, &mut Vec::new(), &|| None, &mut || true), Ended::Closed);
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
        let Claimed { device, .. } = viewer.claim(ticket, t0 + TICKET_IDLE / 2, &|_| true).expect("live");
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
