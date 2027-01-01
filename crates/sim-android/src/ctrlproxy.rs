//! A blocking client for CtrlProxy's WebSocket protocol (#2457): one connection to the service's
//! `/ws` endpoint over an `adb forward`ed port, requests answered by `requestId`, push events kept
//! for the caller. The message types and framing are `sim_guest::ctrlproxy`.
//!
//! A call holds the connection until its reply arrives or its deadline passes; one thread drives a
//! client. A dead connection is reported, never retried behind the caller's back (a replayed tap
//! would tap twice): [`Client::reconnect`] opens a fresh one.

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use sim_core::error_detail::prefix;
use sim_guest::ctrlproxy::{DEFAULT_PORT, Incoming, PATH, ProtocolError, Request};
use tungstenite::protocol::WebSocket;
use tungstenite::{Error as WsError, Message};

use crate::apps::Adb;

pub mod setup;

/// How many unclaimed push events are kept; older ones are dropped first.
const EVENT_BACKLOG: usize = 256;

/// The deadlines of a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeouts {
    /// The TCP connect, and again the WebSocket handshake and the service's `connected` greeting.
    pub connect: Duration,
    /// A reply to one request.
    pub call: Duration,
}

impl Default for Timeouts {
    fn default() -> Timeouts {
        Timeouts { connect: Duration::from_secs(5), call: Duration::from_secs(30) }
    }
}

/// Why a call failed.
#[derive(Debug)]
pub enum Error {
    /// The request was refused before it was sent.
    Protocol(ProtocolError),
    /// CtrlProxy answered with an error (`error` message or `success: false`).
    Remote { request_id: Option<String>, message: String },
    /// No reply within the deadline. The request may still run on the device.
    Timeout { kind: String, after: Duration },
    /// The service closed the socket.
    Closed(String),
    /// The connection failed or broke.
    Io(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Protocol(e) => e.fmt(f),
            Error::Remote { message, .. } => write!(f, "CtrlProxy: {message}"),
            Error::Timeout { kind, after } => write!(f, "CtrlProxy: no reply to {kind} within {}s", after.as_secs_f32()),
            Error::Closed(why) => write!(f, "control_connection_lost: CtrlProxy closed the connection: {why}"),
            Error::Io(e) => {
                // adb's own answer (`device_lost`) is nearer the cause.
                let code = prefix(e).map_or("control_connection_lost", |(code, _)| code.code);
                write!(f, "{code}: CtrlProxy connection: {e}")
            }
        }
    }
}

impl std::error::Error for Error {}

impl From<ProtocolError> for Error {
    fn from(e: ProtocolError) -> Error {
        Error::Protocol(e)
    }
}

/// What an answered request returned: its type and the fields besides `type` and `requestId`.
#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    pub kind: String,
    pub body: Map<String, Value>,
}

impl Reply {
    /// Why the device refused the request (`success: false`); `None` when it did what was asked.
    pub fn refusal(&self) -> Option<String> {
        Incoming::Message { kind: self.kind.clone(), request_id: None, body: self.body.clone() }.failure()
    }
}

/// A connection to one device's CtrlProxy.
pub struct Client {
    socket: WebSocket<TcpStream>,
    port: u16,
    timeouts: Timeouts,
    next_id: u64,
    supported: Vec<String>,
    events: VecDeque<Incoming>,
    skipped: u64,
}

impl Client {
    /// Connects to `127.0.0.1:<port>`, a host port forwarded to CtrlProxy, and reads its greeting.
    pub fn connect(port: u16, timeouts: Timeouts) -> Result<Client, Error> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let stream = TcpStream::connect_timeout(&addr, timeouts.connect).map_err(|e| Error::Io(format!("{addr}: {e}")))?;
        stream.set_nodelay(true).ok();
        // The handshake reads before any call sets a deadline: bound it, so a forward whose far end
        // accepts and never answers (the service isn't up yet) fails instead of hanging.
        stream.set_read_timeout(Some(timeouts.connect)).map_err(|e| Error::Io(e.to_string()))?;
        stream.set_write_timeout(Some(timeouts.call)).map_err(|e| Error::Io(e.to_string()))?;
        let url = format!("ws://{addr}{PATH}");
        let (socket, _) = tungstenite::client(url.as_str(), stream).map_err(|e| Error::Io(format!("handshake with {url}: {e}")))?;
        let mut client = Client { socket, port, timeouts, next_id: 1, supported: Vec::new(), events: VecDeque::new(), skipped: 0 };
        match client.read(Instant::now() + timeouts.connect)? {
            Some(Incoming::Connected { supported_commands, .. }) => client.supported = supported_commands,
            Some(other) => client.keep(other),
            None => return Err(Error::Timeout { kind: "connected".into(), after: timeouts.connect }),
        }
        Ok(client)
    }

    /// `adb forward tcp:<host_port> tcp:<device_port>` on `adb`'s device (CtrlProxy's
    /// [`DEFAULT_PORT`] when `device_port` is `None`), then [`Client::connect`].
    pub fn connect_forwarded(adb: &Adb, host_port: u16, device_port: Option<u16>, timeouts: Timeouts) -> Result<Client, Error> {
        adb.bind_forward(host_port, device_port.unwrap_or(DEFAULT_PORT), true).map_err(Error::Io)?;
        Client::connect(host_port, timeouts)
    }

    /// Drops this connection and opens a new one to the same port.
    pub fn reconnect(&mut self) -> Result<(), Error> {
        let fresh = Client::connect(self.port, self.timeouts)?;
        *self = Client { next_id: self.next_id, ..fresh };
        Ok(())
    }

    /// The request types the service said it decodes (empty from an APK that doesn't say).
    pub fn supported_commands(&self) -> &[String] {
        &self.supported
    }

    /// Push events that arrived while a call waited, oldest first.
    pub fn take_events(&mut self) -> Vec<Incoming> {
        self.events.drain(..).collect()
    }

    /// The next push event: one kept while a call waited, else the next frame that answers no
    /// request, waiting up to `timeout` for it. `None` when none came. A reply that arrives after
    /// its call gave up is skipped.
    pub fn next_event(&mut self, timeout: Duration) -> Result<Option<Incoming>, Error> {
        if let Some(event) = self.events.iter().position(|m| m.request_id().is_none()).and_then(|at| self.events.remove(at)) {
            return Ok(Some(event));
        }
        let end = Instant::now() + timeout;
        while let Some(message) = self.read(end)? {
            if message.request_id().is_none() {
                return Ok(Some(message));
            }
        }
        Ok(None)
    }

    /// Sends `frame` as it is and waits for nothing: an answer to something the device asked.
    pub fn push(&mut self, frame: &str) -> Result<(), Error> {
        self.socket.send(Message::text(frame)).map_err(|e| io_error("sending", e))
    }

    /// How many text frames were dropped because they weren't a JSON object with a `type`. A call
    /// waiting on its reply goes on past one; it never fails the call.
    pub fn skipped_frames(&self) -> u64 {
        self.skipped
    }

    /// Sends `request` (given an id if it has none) and waits for the reply that echoes it. A reply
    /// that says the request failed is an error.
    pub fn call(&mut self, request: Request) -> Result<Reply, Error> {
        let request = self.identified(request);
        let request_id = request.request_id.clone();
        let reply = self.answer(request)?;
        match reply.refusal() {
            Some(message) => Err(Error::Remote { request_id, message }),
            None => Ok(reply),
        }
    }

    /// [`Client::call`] that returns a refusal's reply too ([`Reply::refusal`]), for what it says
    /// beside the reason.
    pub fn answer(&mut self, request: Request) -> Result<Reply, Error> {
        let request = self.identified(request);
        let id = request.request_id.clone().unwrap_or_default();
        self.socket.send(Message::text(request.encode())).map_err(|e| io_error(&format!("sending {}", request.kind), e))?;
        let end = Instant::now() + self.timeouts.call;
        loop {
            let Some(message) = self.read(end)? else {
                return Err(Error::Timeout { kind: request.kind.into(), after: self.timeouts.call });
            };
            if message.request_id() != Some(id.as_str()) {
                self.keep(message);
                continue;
            }
            return match message {
                Incoming::Message { kind, body, .. } => Ok(Reply { kind, body }),
                Incoming::Error { error, .. } => Err(Error::Remote { request_id: Some(id), message: error }),
                other => Err(Error::Io(format!("unexpected answer: {other:?}"))),
            };
        }
    }

    /// `request` with an id of its own when it has none.
    fn identified(&mut self, request: Request) -> Request {
        if request.request_id.is_some() {
            return request;
        }
        self.next_id += 1;
        request.with_id(format!("simee-{}", self.next_id - 1))
    }

    fn keep(&mut self, message: Incoming) {
        if self.events.len() == EVENT_BACKLOG {
            self.events.pop_front();
        }
        self.events.push_back(message);
    }

    /// The next message, or `None` when `end` passes first.
    fn read(&mut self, end: Instant) -> Result<Option<Incoming>, Error> {
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            // A zero read timeout is an error on some platforms, and `left` is not zero here.
            self.socket.get_ref().set_read_timeout(Some(left)).map_err(|e| Error::Io(e.to_string()))?;
            match self.socket.read() {
                Ok(Message::Text(text)) => match Incoming::parse(text.as_str()) {
                    Ok(message) => return Ok(Some(message)),
                    // Not a reply to anything we can match: keep waiting for the awaited one.
                    Err(_) => self.skipped += 1,
                },
                Ok(Message::Close(frame)) => {
                    return Err(Error::Closed(
                        frame.map(|f| f.reason.to_string()).filter(|r| !r.is_empty()).unwrap_or_else(|| "no reason given".into()),
                    ));
                }
                // Pings are answered by the library on the next read or write.
                Ok(_) => {}
                Err(WsError::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    return Ok(None);
                }
                Err(e) => return Err(io_error("reading", e)),
            }
        }
    }
}

fn io_error(what: &str, e: WsError) -> Error {
    match e {
        WsError::ConnectionClosed | WsError::AlreadyClosed => Error::Closed(what.into()),
        e => Error::Io(format!("{what}: {e}")),
    }
}

#[cfg(all(test, unix))]
mod tests;
