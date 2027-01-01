//! One SDK connection's protocol, as a state machine (#3323, docs/design/sdk-channel.md).
//!
//! Pure: no sockets, no clock. The owner of the socket feeds it lines ([`Conn::on_line`]), time
//! ([`Conn::on_tick`], with `now` the time since any fixed start) and its own results
//! ([`Conn::stored`], [`Conn::request`]), and does what the returned [`Action`]s say. The checks:
//! `hello` within 2 s, the token (in constant time), the version, `welcome` or `refused`; at most
//! `window` batches awaiting their ack, urgent ones first; an ack per batch `id`, again on a
//! repeat; `ping` after 15 s idle and a close after three unanswered; at most `max_requests`
//! requests in flight, each with its deadline, and a `res` after the deadline dropped.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::time::Duration;

use serde_json::Value;

use super::{AckResult, Event, Hello, Known, LineError, Message, RequestError, RequestKind, ResError, VERSION, Welcome};

/// How long a connection may stay silent before `hello`.
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
/// The idle time before a `ping`, and between pings.
pub const PING_INTERVAL: Duration = Duration::from_secs(15);
/// Unanswered pings that close the connection.
pub const MISSED_PONGS: u32 = 3;
/// The `window` and `max_requests` every `welcome` offers (the wire defaults).
const DEFAULT_WINDOW: u32 = 4;
const DEFAULT_MAX_REQUESTS: u32 = 8;
/// Batches waiting for a window slot beyond which the next is answered `queue_full`.
const MAX_WAITING: usize = 64;
/// Acked ids kept to answer a repeat.
const REMEMBERED_ACKS: usize = 1024;

/// An app simee armed: the token its `hello` must carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Armed {
    pub bundle_id: String,
    pub token: String,
}

/// What the owner of the socket does next.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Write this line.
    Send(Known),
    /// `hello` passed: the app, its process and its capability document.
    Welcomed(Box<Hello>),
    /// The app registered or changed capabilities.
    Capabilities(Value),
    /// Put the batch in the bundle's event log, then call [`Conn::stored`] with the result.
    Store { id: String, urgent: bool, events: Vec<Event> },
    /// A request finished: the app's `body`, or why not.
    Response { id: u64, outcome: Result<Option<Value>, ResError> },
    /// Close the connection after writing what came before.
    Close(Close),
}

/// Why a connection ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Close {
    HelloTimeout,
    Refused,
    PingTimeout,
    LineTooLong,
    Malformed,
    Bye,
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    AwaitHello,
    Ready,
    Closed,
}

struct Waiting {
    id: String,
    urgent: bool,
    events: Vec<Event>,
}

/// One connection.
pub struct Conn {
    device: String,
    armed: Vec<Armed>,
    state: State,
    opened: Duration,
    window: u32,
    max_requests: u32,
    /// Handed to the owner and not yet stored.
    storing: HashSet<String>,
    waiting: VecDeque<Waiting>,
    acked: HashSet<String>,
    acked_order: VecDeque<String>,
    /// Request id to its deadline.
    requests: BTreeMap<u64, Duration>,
    last_rx: Duration,
    last_ping: Duration,
    unanswered: u32,
    ping_n: u64,
}

impl Conn {
    /// A connection accepted at `now`; `armed` are the apps whose `hello` is welcome.
    pub fn new(now: Duration, device: &str, armed: Vec<Armed>) -> Self {
        Self {
            device: device.to_owned(),
            armed,
            state: State::AwaitHello,
            opened: now,
            window: DEFAULT_WINDOW,
            max_requests: DEFAULT_MAX_REQUESTS,
            storing: HashSet::new(),
            waiting: VecDeque::new(),
            acked: HashSet::new(),
            acked_order: VecDeque::new(),
            requests: BTreeMap::new(),
            last_rx: now,
            last_ping: now,
            unanswered: 0,
            ping_n: 0,
        }
    }

    /// Whether `hello` has been accepted and the connection is still open.
    pub fn is_ready(&self) -> bool {
        self.state == State::Ready
    }

    /// Requests sent and not yet answered.
    pub fn in_flight(&self) -> usize {
        self.requests.len()
    }

    fn close(&mut self, why: Close, bye: Option<&str>) -> Vec<Action> {
        self.state = State::Closed;
        let mut out = Vec::new();
        if let Some(reason) = bye {
            out.push(Action::Send(Known::Bye { reason: reason.into() }));
        }
        // Every request still waiting for the app ends here.
        for (id, _) in std::mem::take(&mut self.requests) {
            let error = ResError { code: "failed".into(), message: "the connection closed".into() };
            out.push(Action::Response { id, outcome: Err(error) });
        }
        out.push(Action::Close(why));
        out
    }

    /// One line the app sent (without its newline).
    pub fn on_line(&mut self, now: Duration, line: &[u8]) -> Vec<Action> {
        if self.state == State::Closed {
            return Vec::new();
        }
        self.last_rx = now;
        self.unanswered = 0;
        let message = match Message::decode(line) {
            Ok(m) => m,
            Err(e @ LineError::TooLong { .. }) => {
                let bye = e.bye().map(|_| "line_too_long");
                return self.close(Close::LineTooLong, bye);
            }
            Err(LineError::Malformed(_)) if self.state == State::AwaitHello => return self.close(Close::Malformed, Some("malformed")),
            Err(LineError::Malformed(_)) => return Vec::new(),
        };
        let Message::Known(known) = message else {
            return Vec::new();
        };
        match (&self.state, known) {
            (State::AwaitHello, Known::Hello(hello)) => self.hello(hello),
            (State::AwaitHello, _) => self.close(Close::Malformed, Some("hello_first")),
            (_, Known::Bye { .. }) => self.close(Close::Bye, None),
            (_, Known::Ping { n }) => vec![Action::Send(Known::Pong { n })],
            (_, Known::Batch { id, urgent, events }) => self.batch(id, urgent, events),
            (_, Known::Capabilities { capabilities }) => vec![Action::Capabilities(capabilities)],
            (_, Known::Res { id, ok, body, error }) => self.res(id, ok, body, error),
            // A `pong` only resets the counter, done above; the rest aren't the app's to send.
            _ => Vec::new(),
        }
    }

    fn refuse(&mut self, reason: &str) -> Vec<Action> {
        let mut out = vec![Action::Send(Known::Refused { reason: reason.into() })];
        self.state = State::Closed;
        out.push(Action::Close(Close::Refused));
        out
    }

    fn hello(&mut self, hello: Hello) -> Vec<Action> {
        let Some(armed) = self.armed.iter().find(|a| a.bundle_id == hello.bundle_id) else {
            return self.refuse("unknown_bundle");
        };
        if !sim_core::token::same_token(&armed.token, &hello.token) {
            return self.refuse("bad_token");
        }
        if !hello.v.contains(&VERSION) {
            return self.refuse("version");
        }
        self.state = State::Ready;
        let welcome = Welcome { v: VERSION, device: self.device.clone(), window: self.window, max_requests: self.max_requests };
        // `Welcomed` first: the owner registers the app before the app can see it welcomed.
        vec![Action::Welcomed(Box::new(hello)), Action::Send(Known::Welcome(welcome))]
    }

    fn ack(id: &str, result: AckResult) -> Action {
        Action::Send(Known::Ack { id: id.to_owned(), result })
    }

    fn batch(&mut self, id: String, urgent: bool, events: Vec<Event>) -> Vec<Action> {
        if self.acked.contains(&id) {
            return vec![Self::ack(&id, AckResult::Accepted)];
        }
        if self.storing.contains(&id) || self.waiting.iter().any(|w| w.id == id) {
            // Its ack comes when it is stored.
            return Vec::new();
        }
        if self.storing.len() < self.window as usize {
            self.storing.insert(id.clone());
            return vec![Action::Store { id, urgent, events }];
        }
        if self.waiting.len() >= MAX_WAITING {
            return vec![Self::ack(&id, AckResult::QueueFull)];
        }
        let at = if urgent { self.waiting.iter().take_while(|w| w.urgent).count() } else { self.waiting.len() };
        self.waiting.insert(at, Waiting { id, urgent, events });
        Vec::new()
    }

    /// The owner stored (or refused) a batch it was told to [`Action::Store`]: ack it and start the
    /// next waiting one.
    pub fn stored(&mut self, id: &str, result: AckResult) -> Vec<Action> {
        if !self.storing.remove(id) {
            return Vec::new();
        }
        if result == AckResult::Accepted {
            self.acked.insert(id.to_owned());
            self.acked_order.push_back(id.to_owned());
            if self.acked_order.len() > REMEMBERED_ACKS
                && let Some(old) = self.acked_order.pop_front()
            {
                self.acked.remove(&old);
            }
        }
        let mut out = vec![Self::ack(id, result)];
        if self.state == State::Ready
            && let Some(next) = self.waiting.pop_front()
        {
            self.storing.insert(next.id.clone());
            out.push(Action::Store { id: next.id, urgent: next.urgent, events: next.events });
        }
        out
    }

    fn res(&mut self, id: u64, ok: bool, body: Option<Value>, error: Option<ResError>) -> Vec<Action> {
        // A `res` for a request that timed out, or was never made, is dropped.
        if self.requests.remove(&id).is_none() {
            return Vec::new();
        }
        let outcome = if ok {
            Ok(body)
        } else {
            Err(error.unwrap_or(ResError { code: "failed".into(), message: "the app failed the request".into() }))
        };
        vec![Action::Response { id, outcome }]
    }

    /// Ask the app something. The request is checked first; at `max_requests` in flight the answer
    /// is `busy` without sending. A `deadline_ms` of 0 is the default, and the cap is 30 s.
    pub fn request(
        &mut self,
        now: Duration,
        id: u64,
        kind: &RequestKind,
        payload: Value,
        deadline_ms: u64,
    ) -> Result<Vec<Action>, RequestError> {
        let req = Known::request(id, kind, payload, deadline_ms)?;
        let fail = |code: &str, message: &str| {
            vec![Action::Response { id, outcome: Err(ResError { code: code.into(), message: message.into() }) }]
        };
        if self.state != State::Ready {
            return Ok(fail("failed", "the app is not connected"));
        }
        if self.requests.contains_key(&id) {
            return Ok(fail("failed", "that request id is in flight"));
        }
        if self.requests.len() >= self.max_requests as usize {
            return Ok(fail("busy", "too many requests in flight"));
        }
        let Known::Req { deadline_ms, .. } = &req else { unreachable!("Known::request builds a req") };
        self.requests.insert(id, now + Duration::from_millis(*deadline_ms));
        Ok(vec![Action::Send(req)])
    }

    /// Time passed: hello's deadline, requests' deadlines and the ping.
    pub fn on_tick(&mut self, now: Duration) -> Vec<Action> {
        match self.state {
            State::Closed => Vec::new(),
            State::AwaitHello => {
                if now.saturating_sub(self.opened) >= HELLO_TIMEOUT {
                    self.close(Close::HelloTimeout, Some("hello_timeout"))
                } else {
                    Vec::new()
                }
            }
            State::Ready => {
                let mut out = Vec::new();
                let late: Vec<u64> = self.requests.iter().filter(|(_, d)| **d <= now).map(|(id, _)| *id).collect();
                for id in late {
                    self.requests.remove(&id);
                    let error = ResError { code: "timeout".into(), message: "the app didn't answer in time".into() };
                    out.push(Action::Response { id, outcome: Err(error) });
                }
                let idle_since = self.last_rx.max(self.last_ping);
                if now.saturating_sub(idle_since) >= PING_INTERVAL {
                    if self.unanswered >= MISSED_PONGS {
                        out.extend(self.close(Close::PingTimeout, Some("ping_timeout")));
                    } else {
                        self.unanswered += 1;
                        self.ping_n += 1;
                        self.last_ping = now;
                        out.push(Action::Send(Known::Ping { n: self.ping_n }));
                    }
                }
                out
            }
        }
    }
}

#[cfg(test)]
mod tests;
