//! `sdk-channel`: the SDK channel's host end (#3323): `sim_api::sdk_host::SdkHost` over real Unix
//! sockets, and `sim_core::sdk_channel::conn`'s state machine driven directly with its stores held
//! back, which a socket can't do (the host stores each batch as soon as the machine asks).
//!
//! Over sockets, two fake SDK clients (slots) of two bundles act one at a time: `Connect` (its
//! `hello` carries the bundle's token, another bundle's, or a stale one), `Batch` (acked before
//! the next step; one is larger than the whole ring), `Resend` of an acked id, `Drop` (a
//! disconnect, mid-batch or not; the next `Connect` is a reconnect with the same token), `Rearm`,
//! `Read` (a reader's cursor against the ring's, which a small ring overflows), `Req`, `Late` (a
//! request misses its deadline, its `res` comes late, a second request must still get its own
//! answer) and `Flood` (nine requests; the ninth is `busy`).
//!
//! Direct on the state machine (`C*` actions, a manual clock): `CBatch` (an id and its urgency),
//! `CStored` (the owner finishes one held store), `CReq`, `CTick`, `CRes` and `CLate` (a `res`
//! for a live and for a timed-out request).
//!
//! Invariants, named where they fail: `stored-once` (a batch id is stored once however often it
//! is re-sent, and a batch bigger than the ring evicts nothing), `batch-whole` (a disconnect
//! mid-batch keeps all of the batch or none), `cursor-monotonic`, `dropped-counts-evicted` (a
//! read's `dropped` is what the ring evicted past the reader, and every cursor from the reader's
//! is either dropped or returned), `ring-capped`, `window-of-4` (no more than 4 stores held per
//! connection), `urgent-first` (a freed slot goes to the first waiting urgent batch), `max-requests`
//! (the ninth request of eight in flight is `busy`), `late-res-dropped` (a `res` after its
//! deadline answers nothing, a later request included), `token-binds-bundle` (another bundle's
//! token, or a stale one, never admits).
//!
//! `--plant-bug` (`store-resent-twice`): the owner of the direct machine stores a batch again when
//! the machine answers its re-send with an ack: it fails `stored-once`.

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_api::sdk_host::{Outcome, SdkHost};
use sim_core::net::UnixStream;
use sim_core::sdk_channel::conn::{Action, Armed, Conn};
use sim_core::sdk_channel::{AckResult, Known, RequestKind};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "store-resent-twice";
/// The ring's size in events: small, so a few batches overflow it.
const RING: usize = 8;
const BUNDLES: [&str; 2] = ["com.example.a", "com.example.b"];
const WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    Connect { slot: usize, bundle: usize, token: u8 },
    Batch { slot: usize, events: usize, urgent: bool },
    Resend { slot: usize },
    Drop { slot: usize, mid: bool },
    Rearm { bundle: usize },
    Read { bundle: usize },
    Req { slot: usize },
    Late { slot: usize },
    Flood { slot: usize },
    CBatch { id: u8, urgent: bool },
    CStored { pick: u8 },
    CReq { n: u8 },
    CTick { ms: u64 },
    CRes { pick: u8 },
    CLate { pick: u8 },
}

fn fail(name: &str, msg: impl Into<String>) -> Failure {
    Failure::assert(name, msg.into())
}

/// A fake SDK: one connection to the host and the bundle it says it is.
struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    bundle: usize,
    process: String,
    epoch: u64,
    seq: u64,
    /// The last batch the host acked `accepted`.
    accepted: Option<String>,
}

impl Client {
    fn send(&mut self, line: &Value) -> Result<(), Failure> {
        writeln!(self.writer, "{line}").map_err(|e| fail("socket", format!("write: {e}")))
    }

    fn recv(&mut self) -> Result<Value, Failure> {
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) => Err(fail("responds", "the host closed the connection")),
            Ok(_) => serde_json::from_str(&line).map_err(|e| fail("responds", format!("`{line}`: {e}"))),
            Err(e) => Err(fail("responds", format!("no line within {WAIT:?}: {e}"))),
        }
    }

    fn batch(&mut self, id: &str, events: usize, urgent: bool, n0: u64) -> Result<(), Failure> {
        let events: Vec<Value> = (0..events as u64).map(|i| json!({"type": "hang", "timestamp": 1, "n": n0 + i})).collect();
        self.send(&json!({"t": "batch", "id": id, "urgent": urgent, "events": events}))
    }

    /// The `ack` of `id`, skipping nothing: the clients run one step at a time.
    fn ack(&mut self, id: &str) -> Result<String, Failure> {
        let ack = self.recv()?;
        if ack["t"] != "ack" || ack["id"] != id {
            return Err(fail("responds", format!("expected the ack of {id}, got {ack}")));
        }
        Ok(ack["result"].as_str().unwrap_or_default().to_owned())
    }
}

/// The state machine, driven with its stores held back and a clock of its own.
struct Direct {
    conn: Conn,
    now: Duration,
    /// Ids the machine said to store and the owner hasn't finished.
    held: Vec<String>,
    /// Batches waiting for a slot, in arrival order: id and urgency.
    waiting: Vec<(String, bool)>,
    acked: HashSet<String>,
    /// Every store the owner did, by id.
    stored: BTreeMap<String, usize>,
    /// Requests in flight (id to deadline), and the ones that timed out.
    inflight: BTreeMap<u64, Duration>,
    late: Vec<u64>,
    next_req: u64,
    planted: bool,
}

#[derive(Default)]
struct Seen {
    stores: Vec<String>,
    acks: Vec<(String, AckResult)>,
    reqs: Vec<u64>,
    /// Responses: request id and the error code (`ok` for an answer).
    responses: Vec<(u64, String)>,
}

fn seen(actions: Vec<Action>) -> Result<Seen, Failure> {
    let mut s = Seen::default();
    for action in actions {
        match action {
            Action::Store { id, .. } => s.stores.push(id),
            Action::Send(Known::Ack { id, result }) => s.acks.push((id, result)),
            Action::Send(Known::Req { id, .. }) => s.reqs.push(id),
            Action::Send(_) => {}
            Action::Response { id, outcome } => s.responses.push((id, outcome.map_or_else(|e| e.code, |_| "ok".into()))),
            Action::Close(why) => return Err(fail("conn-open", format!("the machine closed: {why:?}"))),
            Action::Welcomed(_) | Action::Capabilities(_) => {}
        }
    }
    Ok(s)
}

impl Direct {
    fn new(planted: bool) -> Result<Self, Failure> {
        let token = "ab".repeat(32);
        let mut conn = Conn::new(Duration::ZERO, "emulator-5554", vec![Armed { bundle_id: BUNDLES[0].into(), token: token.clone() }]);
        let hello = json!({"t": "hello", "v": [1], "token": token, "bundle_id": BUNDLES[0], "pid": 1, "process": BUNDLES[0],
            "sdk": {"platform": "android", "version": "1.0.0"}, "capabilities": {"capabilities": []}, "pending": 0});
        conn.on_line(Duration::ZERO, hello.to_string().as_bytes());
        if !conn.is_ready() {
            return Err(fail("open", "the machine refused the hello"));
        }
        Ok(Self {
            conn,
            now: Duration::ZERO,
            held: Vec::new(),
            waiting: Vec::new(),
            acked: HashSet::new(),
            stored: BTreeMap::new(),
            inflight: BTreeMap::new(),
            late: Vec::new(),
            next_req: 1,
            planted,
        })
    }

    fn line(&mut self, v: Value) -> Result<Seen, Failure> {
        seen(self.conn.on_line(self.now, v.to_string().as_bytes()))
    }

    fn take(&mut self, stores: &[String]) -> Result<(), Failure> {
        for id in stores {
            self.held.push(id.clone());
            *self.stored.entry(id.clone()).or_default() += 1;
        }
        if self.held.len() > 4 {
            return Err(fail("window-of-4", format!("{} stores held at once: {:?}", self.held.len(), self.held)));
        }
        if let Some((id, n)) = self.stored.iter().find(|(_, n)| **n > 1) {
            return Err(fail("stored-once", format!("batch {id} was stored {n} times")));
        }
        Ok(())
    }

    fn batch(&mut self, id: u8, urgent: bool) -> Result<(), Failure> {
        let id = format!("b{id}");
        let got = self.line(json!({"t": "batch", "id": id, "urgent": urgent, "events": [{"type": "hang", "timestamp": 1}]}))?;
        if self.acked.contains(&id) {
            if got.acks != [(id.clone(), AckResult::Accepted)] || !got.stores.is_empty() {
                return Err(fail("stored-once", format!("a re-sent acked batch {id} answered {:?} and stores {:?}", got.acks, got.stores)));
            }
            if self.planted && !got.acks.is_empty() {
                // The planted owner: the ack of a re-send is taken for a new batch and stored again.
                *self.stored.entry(id.clone()).or_default() += 1;
            }
        } else if self.held.contains(&id) || self.waiting.iter().any(|(w, _)| *w == id) {
            if !got.stores.is_empty() || !got.acks.is_empty() {
                return Err(fail("stored-once", format!("a re-sent batch {id} in progress did {:?} {:?}", got.stores, got.acks)));
            }
        } else if self.held.len() < 4 {
            if got.stores != [id.clone()] {
                return Err(fail("window-of-4", format!("batch {id} with {} held stores: stores {:?}", self.held.len(), got.stores)));
            }
        } else {
            if !got.stores.is_empty() {
                return Err(fail("window-of-4", format!("batch {id} stored with 4 held: {:?}", got.stores)));
            }
            self.waiting.push((id.clone(), urgent));
        }
        self.take(&got.stores)
    }

    fn stored(&mut self, pick: u8) -> Result<(), Failure> {
        if self.held.is_empty() {
            return Ok(());
        }
        let id = self.held.remove(usize::from(pick) % self.held.len());
        let got = seen(self.conn.stored(&id, AckResult::Accepted))?;
        self.acked.insert(id.clone());
        if got.acks != [(id.clone(), AckResult::Accepted)] {
            return Err(fail("stored-once", format!("the store of {id} answered {:?}", got.acks)));
        }
        let next = self.waiting.iter().position(|(_, urgent)| *urgent).or(if self.waiting.is_empty() { None } else { Some(0) });
        let want: Vec<String> = next.map(|at| self.waiting.remove(at).0).into_iter().collect();
        if got.stores != want {
            return Err(fail(
                "urgent-first",
                format!("a slot freed with {:?} waiting: the next store is {:?}, not {want:?}", self.waiting, got.stores),
            ));
        }
        self.take(&got.stores)
    }

    fn req(&mut self, n: u8) -> Result<(), Failure> {
        for _ in 0..n {
            let id = self.next_req;
            self.next_req += 1;
            let kind = RequestKind::parse("screen_identity").map_err(|e| fail("open", e.to_string()))?;
            let got = self.conn.request(self.now, id, &kind, json!({}), 100).map_err(|e| fail("open", e.to_string()))?;
            let got = seen(got)?;
            if self.inflight.len() >= 8 {
                if got.responses != [(id, "busy".to_owned())] || !got.reqs.is_empty() {
                    return Err(fail(
                        "max-requests",
                        format!("request {id} with 8 in flight: sent {:?}, answered {:?}", got.reqs, got.responses),
                    ));
                }
            } else {
                if got.reqs != [id] || !got.responses.is_empty() {
                    return Err(fail(
                        "max-requests",
                        format!("request {id} with {} in flight: sent {:?}, answered {:?}", self.inflight.len(), got.reqs, got.responses),
                    ));
                }
                self.inflight.insert(id, self.now + Duration::from_millis(100));
            }
        }
        Ok(())
    }

    fn tick(&mut self, ms: u64) -> Result<(), Failure> {
        self.now += Duration::from_millis(ms);
        let got = seen(self.conn.on_tick(self.now))?;
        let mut want: Vec<u64> = self.inflight.iter().filter(|(_, d)| **d <= self.now).map(|(id, _)| *id).collect();
        let mut have: Vec<u64> = got.responses.iter().map(|(id, _)| *id).collect();
        want.sort_unstable();
        have.sort_unstable();
        if want != have || got.responses.iter().any(|(_, code)| code != "timeout") {
            return Err(fail(
                "late-res-dropped",
                format!("at {:?}: requests past their deadline {want:?}, timed out {:?}", self.now, got.responses),
            ));
        }
        for id in want {
            self.inflight.remove(&id);
            self.late.push(id);
        }
        Ok(())
    }

    fn res(&mut self, pick: u8, late: bool) -> Result<(), Failure> {
        let ids: Vec<u64> = if late { self.late.clone() } else { self.inflight.keys().copied().collect() };
        if ids.is_empty() {
            return Ok(());
        }
        let id = ids[usize::from(pick) % ids.len()];
        let got = self.line(json!({"t": "res", "id": id, "ok": true, "body": {}}))?;
        if late {
            if !got.responses.is_empty() {
                return Err(fail("late-res-dropped", format!("a res for the timed-out request {id} answered {:?}", got.responses)));
            }
        } else {
            if got.responses != [(id, "ok".to_owned())] {
                return Err(fail("late-res-dropped", format!("a res for the live request {id} answered {:?}", got.responses)));
            }
            self.inflight.remove(&id);
        }
        Ok(())
    }
}

pub struct Channel {
    host: SdkHost,
    tokens: [String; 2],
    stale: [Option<String>; 2],
    clients: [Option<Client>; 2],
    /// The newest cursor seen, by bundle.
    cursors: [u64; 2],
    /// Where each bundle's reader is.
    readers: [u64; 2],
    epochs: u64,
    events: u64,
    direct: Direct,
}

impl Channel {
    fn live(&self) -> usize {
        self.clients.iter().flatten().count()
    }

    /// Waits for the host to hold `n` connections: a closed one is forgotten on its own thread.
    fn wait_live(&self, n: usize) -> Result<(), Failure> {
        let end = Instant::now() + WAIT;
        while self.host.connected().len() != n {
            if Instant::now() >= end {
                return Err(fail("connections", format!("{} connections, expected {n}", self.host.connected().len())));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }

    fn cursor(&self, bundle: usize) -> u64 {
        self.host.cursor(BUNDLES[bundle]).unwrap_or(0)
    }

    fn kept(&self, bundle: usize) -> usize {
        self.host.events(BUNDLES[bundle], 0, 1000).map_or(0, |r| r.events.len())
    }

    fn close(&mut self, slot: usize) -> Result<(), Failure> {
        if self.clients[slot].take().is_some() {
            self.wait_live(self.live())?;
        }
        Ok(())
    }

    fn connect(&mut self, slot: usize, bundle: usize, token: u8) -> Result<Value, Failure> {
        self.close(slot)?;
        let (ours, theirs) = UnixStream::pair().map_err(|e| fail("socket", e.to_string()))?;
        self.host.serve(theirs).map_err(|e| fail("socket", e.to_string()))?;
        let reader = ours.try_clone().map_err(|e| fail("socket", e.to_string()))?;
        reader.set_read_timeout(Some(WAIT)).map_err(|e| fail("socket", e.to_string()))?;
        self.epochs += 1;
        let process = format!("p{slot}");
        let mut client =
            Client { reader: BufReader::new(reader), writer: ours, bundle, process, epoch: self.epochs, seq: 0, accepted: None };
        // 0: the bundle's own token; 1: the other bundle's; 2: the one a rearm replaced (or none).
        let kind = token;
        let (token, valid) = match token {
            0 => (self.tokens[bundle].clone(), true),
            1 => (self.tokens[1 - bundle].clone(), false),
            _ => (self.stale[bundle].clone().unwrap_or_else(|| "cd".repeat(32)), false),
        };
        client
            .send(&json!({"t": "hello", "v": [1], "token": token, "bundle_id": BUNDLES[bundle], "pid": 4242, "process": client.process,
            "sdk": {"platform": "android", "version": "1.0.0"}, "capabilities": {"capabilities": []}, "pending": 0}))?;
        let answer = client.recv()?;
        if valid {
            if answer["t"] != "welcome" {
                return Err(fail("token-binds-bundle", format!("the bundle's own current token was answered {answer}")));
            }
            self.clients[slot] = Some(client);
            self.wait_live(self.live())?;
        } else {
            if answer["t"] != "refused" || self.host.connected().len() != self.live() {
                let how = if kind == 1 { "another bundle's token" } else { "a stale token" };
                return Err(fail(
                    "token-binds-bundle",
                    format!("{} with {how}: answered {answer}, {} connections", BUNDLES[bundle], self.host.connected().len()),
                ));
            }
        }
        Ok(answer)
    }

    fn batch(&mut self, slot: usize, events: usize, urgent: bool) -> Result<Value, Failure> {
        let n0 = self.events;
        let Some(client) = self.clients[slot].as_mut() else { return Ok(json!("no-client")) };
        let bundle = client.bundle;
        client.seq += 1;
        let id = format!("e{}-{}", client.epoch, client.seq);
        let (before, kept) =
            (self.host.cursor(BUNDLES[bundle]).unwrap_or(0), self.host.events(BUNDLES[bundle], 0, 1000).map_or(0, |r| r.events.len()));
        let client = self.clients[slot].as_mut().ok_or_else(|| fail("open", "no client"))?;
        client.batch(&id, events, urgent, n0)?;
        let result = client.ack(&id)?;
        self.events += events as u64;
        let after = self.cursor(bundle);
        if events <= RING {
            let client = self.clients[slot].as_mut().ok_or_else(|| fail("open", "no client"))?;
            client.accepted = Some(id);
            if result != "accepted" || after != before + events as u64 {
                return Err(fail(
                    "stored-once",
                    format!("a batch of {events} events from cursor {before}: acked {result}, cursor now {after}"),
                ));
            }
        } else if result != "queue_full" || after != before || self.kept(bundle) != kept {
            return Err(fail(
                "stored-once",
                format!(
                    "a batch of {events} events over a ring of {RING}: acked {result}, cursor {before} to {after}, kept {kept} to {}",
                    self.kept(bundle)
                ),
            ));
        }
        Ok(json!({ "ack": result }))
    }

    fn resend(&mut self, slot: usize) -> Result<Value, Failure> {
        let Some(client) = self.clients[slot].as_mut() else { return Ok(json!("no-client")) };
        let Some(id) = client.accepted.clone() else { return Ok(json!("nothing-acked")) };
        let bundle = client.bundle;
        let before = self.host.cursor(BUNDLES[bundle]).unwrap_or(0);
        let client = self.clients[slot].as_mut().ok_or_else(|| fail("open", "no client"))?;
        client.batch(&id, 1, false, 0)?;
        let result = client.ack(&id)?;
        let after = self.cursor(bundle);
        if result != "accepted" || after != before {
            return Err(fail("stored-once", format!("a re-sent batch {id}: acked {result}, cursor {before} to {after}")));
        }
        Ok(json!({ "ack": result }))
    }

    fn drop_client(&mut self, slot: usize, mid: bool) -> Result<Value, Failure> {
        let n0 = self.events;
        let Some(client) = self.clients[slot].as_mut() else { return Ok(json!("no-client")) };
        let bundle = client.bundle;
        let before = self.host.cursor(BUNDLES[bundle]).unwrap_or(0);
        if mid {
            client.seq += 1;
            let id = format!("e{}-{}", client.epoch, client.seq);
            client.batch(&id, 3, false, n0)?;
            self.events += 3;
        }
        self.close(slot)?;
        let after = self.cursor(bundle);
        if after != before && !(mid && after == before + 3) {
            return Err(fail("batch-whole", format!("a disconnect after a batch of 3 at cursor {before}: cursor {after}")));
        }
        Ok(json!({ "cursor": after }))
    }

    fn read(&mut self, bundle: usize) -> Result<Value, Failure> {
        let (b, r) = (BUNDLES[bundle], self.readers[bundle]);
        let cursor = self.cursor(bundle);
        let all = self.host.events(b, 0, 1000).ok_or_else(|| fail("open", "no log"))?;
        if all.events.len() > RING {
            return Err(fail("ring-capped", format!("{} events kept by a ring of {RING}", all.events.len())));
        }
        let evicted = cursor - all.events.len() as u64;
        let read = self.host.events(b, r, 1000).ok_or_else(|| fail("open", "no log"))?;
        if read.dropped != evicted.saturating_sub(r) {
            return Err(fail("dropped-counts-evicted", format!("{evicted} events evicted, reader at {r}: dropped {}", read.dropped)));
        }
        if read.next != cursor || read.dropped + read.events.len() as u64 != read.next - r {
            return Err(fail(
                "dropped-counts-evicted",
                format!("reader at {r}, log at {cursor}: next {}, dropped {}, returned {}", read.next, read.dropped, read.events.len()),
            ));
        }
        if read.events.windows(2).any(|w| w[1].0 != w[0].0 + 1) || read.events.first().is_some_and(|(c, _)| *c != r + read.dropped) {
            return Err(fail("dropped-counts-evicted", "the returned events' cursors aren't consecutive from the reader's"));
        }
        self.readers[bundle] = read.next;
        Ok(json!({ "dropped": read.dropped, "returned": read.events.len() }))
    }

    fn rearm(&mut self, bundle: usize) -> Result<Value, Failure> {
        let before = self.host.connected().len();
        let token = self.host.arm(BUNDLES[bundle]).map_err(|e| fail("open", e.to_string()))?;
        self.stale[bundle] = Some(std::mem::replace(&mut self.tokens[bundle], token));
        if self.host.connected().len() != before {
            return Err(fail("token-binds-bundle", "arming again dropped a welcomed connection"));
        }
        Ok(json!({}))
    }

    /// A request to `slot`'s app: the receiver, and the id the app saw.
    fn ask(&mut self, slot: usize, deadline_ms: u64) -> Result<(Receiver<Outcome>, u64), Failure> {
        let client = self.clients[slot].as_mut().ok_or_else(|| fail("open", "no client"))?;
        let (bundle, process) = (client.bundle, client.process.clone());
        let rx = self
            .host
            .request(BUNDLES[bundle], Some(&process), "screen_identity", json!({}), deadline_ms)
            .map_err(|e| fail("request", e))?;
        let client = self.clients[slot].as_mut().ok_or_else(|| fail("open", "no client"))?;
        let req = client.recv()?;
        if req["t"] != "req" {
            return Err(fail("responds", format!("expected a req, got {req}")));
        }
        Ok((rx, req["id"].as_u64().unwrap_or(0)))
    }

    fn req(&mut self, slot: usize) -> Result<Value, Failure> {
        if self.clients[slot].is_none() {
            return Ok(json!("no-client"));
        }
        let (rx, id) = self.ask(slot, 5000)?;
        let client = self.clients[slot].as_mut().ok_or_else(|| fail("open", "no client"))?;
        client.send(&json!({"t": "res", "id": id, "ok": true, "body": {"id": id}}))?;
        match rx.recv_timeout(WAIT) {
            Ok(Ok(Some(body))) if body == json!({"id": id}) => Ok(json!({})),
            other => Err(fail("late-res-dropped", format!("request {id} was answered {other:?}"))),
        }
    }

    fn late(&mut self, slot: usize) -> Result<Value, Failure> {
        if self.clients[slot].is_none() {
            return Ok(json!("no-client"));
        }
        let (first, a) = self.ask(slot, 100)?;
        match first.recv_timeout(WAIT) {
            Ok(Err(e)) if e.code == "timeout" => {}
            other => return Err(fail("late-res-dropped", format!("a request nobody answered ended {other:?}, not timeout"))),
        }
        let (second, b) = self.ask(slot, 5000)?;
        let client = self.clients[slot].as_mut().ok_or_else(|| fail("open", "no client"))?;
        // The late answer to the first, then the second's own.
        client.send(&json!({"t": "res", "id": a, "ok": true, "body": {"for": "first"}}))?;
        client.send(&json!({"t": "res", "id": b, "ok": true, "body": {"for": "second"}}))?;
        match second.recv_timeout(WAIT) {
            Ok(Ok(Some(body))) if body == json!({"for": "second"}) => {}
            other => {
                return Err(fail(
                    "late-res-dropped",
                    format!("the second request was answered {other:?}: the late res answered it or it never came"),
                ));
            }
        }
        if !matches!(first.try_recv(), Err(TryRecvError::Empty | TryRecvError::Disconnected)) {
            return Err(fail("late-res-dropped", "the late res answered the timed-out request"));
        }
        Ok(json!({}))
    }

    fn flood(&mut self, slot: usize) -> Result<Value, Failure> {
        if self.clients[slot].is_none() {
            return Ok(json!("no-client"));
        }
        let mut asked = Vec::new();
        for _ in 0..9 {
            let client = self.clients[slot].as_ref().ok_or_else(|| fail("open", "no client"))?;
            let (bundle, process) = (client.bundle, client.process.clone());
            asked.push(
                self.host.request(BUNDLES[bundle], Some(&process), "screen_identity", json!({}), 5000).map_err(|e| fail("request", e))?,
            );
        }
        match asked[8].recv_timeout(WAIT) {
            Ok(Err(e)) if e.code == "busy" => {}
            other => return Err(fail("max-requests", format!("the ninth request with eight in flight was {other:?}"))),
        }
        let client = self.clients[slot].as_mut().ok_or_else(|| fail("open", "no client"))?;
        let mut ids = Vec::new();
        for _ in 0..8 {
            ids.push(client.recv()?["id"].as_u64().unwrap_or(0));
        }
        for id in &ids {
            client.send(&json!({"t": "res", "id": id, "ok": true, "body": {"id": id}}))?;
        }
        for (rx, id) in asked.iter().zip(&ids) {
            match rx.recv_timeout(WAIT) {
                Ok(Ok(Some(body))) if body == json!({"id": id}) => {}
                Err(RecvTimeoutError::Timeout) => return Err(fail("max-requests", format!("request {id} was never answered"))),
                other => return Err(fail("max-requests", format!("request {id} was answered {other:?}"))),
            }
        }
        Ok(json!({}))
    }
}

pub struct ChannelHost;

impl Host for ChannelHost {
    type App = Channel;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Channel, Failure> {
        let host = SdkHost::with_limits("emulator-5554", RING, 1 << 20);
        let a = host.arm(BUNDLES[0]).map_err(|e| fail("open", e.to_string()))?;
        let b = host.arm(BUNDLES[1]).map_err(|e| fail("open", e.to_string()))?;
        Ok(Channel {
            host,
            tokens: [a, b],
            stale: [None, None],
            clients: [None, None],
            cursors: [0; 2],
            readers: [0; 2],
            epochs: 0,
            events: 0,
            direct: Direct::new(ctx.bug.as_deref() == Some(BUG))?,
        })
    }

    fn act(&self, c: &mut Channel, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let reply = match action {
            Act::Connect { slot, bundle, token } => c.connect(slot, bundle, token)?,
            Act::Batch { slot, events, urgent } => c.batch(slot, events, urgent)?,
            Act::Resend { slot } => c.resend(slot)?,
            Act::Drop { slot, mid } => c.drop_client(slot, mid)?,
            Act::Rearm { bundle } => c.rearm(bundle)?,
            Act::Read { bundle } => c.read(bundle)?,
            Act::Req { slot } => c.req(slot)?,
            Act::Late { slot } => c.late(slot)?,
            Act::Flood { slot } => c.flood(slot)?,
            Act::CBatch { id, urgent } => {
                c.direct.batch(id, urgent)?;
                json!({})
            }
            Act::CStored { pick } => {
                c.direct.stored(pick)?;
                json!({})
            }
            Act::CReq { n } => {
                c.direct.req(n)?;
                json!({})
            }
            Act::CTick { ms } => {
                c.direct.tick(ms)?;
                json!({})
            }
            Act::CRes { pick } => {
                c.direct.res(pick, false)?;
                json!({})
            }
            Act::CLate { pick } => {
                c.direct.res(pick, true)?;
                json!({})
            }
        };
        for (bundle, name) in BUNDLES.iter().enumerate() {
            let now = c.cursor(bundle);
            if now < c.cursors[bundle] {
                return Err(fail("cursor-monotonic", format!("{name} went from {} back to {now}", c.cursors[bundle])));
            }
            c.cursors[bundle] = now;
        }
        Ok(reply)
    }
}

pub struct SdkChannelTest;

impl Test for SdkChannelTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "sdk-channel".into(),
            description: Some("the SDK channel's host end: acks, the store window, ring overflow, reconnects and requests".into()),
            max_steps: Some(14),
            bug: Some(BUG.into()),
            hosts: vec!["channel".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("channel", ChannelHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = Vec::new();
        for slot in 0..2 {
            for bundle in 0..2 {
                c.push(Choice::exact(Act::Connect { slot, bundle, token: 0 }).weight(3));
                c.push(Choice::exact(Act::Connect { slot, bundle, token: 1 }));
                c.push(Choice::exact(Act::Connect { slot, bundle, token: 2 }));
            }
            for events in [1, 3] {
                c.push(Choice::exact(Act::Batch { slot, events, urgent: events == 1 }).weight(3));
            }
            c.push(Choice::exact(Act::Batch { slot, events: RING + 1, urgent: false }));
            c.push(Choice::exact(Act::Resend { slot }).weight(2));
            c.push(Choice::exact(Act::Drop { slot, mid: false }));
            c.push(Choice::exact(Act::Drop { slot, mid: true }).weight(2));
            c.push(Choice::exact(Act::Req { slot }));
            c.push(Choice::exact(Act::Late { slot }));
            c.push(Choice::exact(Act::Flood { slot }));
        }
        for bundle in 0..2 {
            c.push(Choice::exact(Act::Rearm { bundle }));
            c.push(Choice::exact(Act::Read { bundle }).weight(2));
        }
        for id in 0..6 {
            c.push(Choice::exact(Act::CBatch { id, urgent: id % 3 == 2 }).weight(2));
        }
        for pick in 0..2 {
            c.push(Choice::exact(Act::CStored { pick }).weight(3));
            c.push(Choice::exact(Act::CRes { pick }));
            c.push(Choice::exact(Act::CLate { pick }));
        }
        c.push(Choice::exact(Act::CReq { n: 2 }));
        c.push(Choice::exact(Act::CReq { n: 9 }));
        c.push(Choice::exact(Act::CTick { ms: 50 }));
        c.push(Choice::exact(Act::CTick { ms: 150 }));
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("channel", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
