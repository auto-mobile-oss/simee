//! A blocking Chrome DevTools Protocol client: one WebSocket, commands answered by id, the page's
//! console and crashes kept as a log for a failing test to print. Flattened sessions (`Target.attachToTarget` with `flatten: true`) let
//! one connection to the browser drive every page, so no HTTP request is needed to find them.
//!
//! Only the test thread talks to Chromium; a call holds the connection until its reply arrives.

use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::protocol::WebSocket;
use tungstenite::{Error as WsError, Message};

/// How long the TCP connect and the WebSocket handshake may take.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a command may wait for its reply.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// A DevTools protocol error, or a connection that failed.
#[derive(Debug)]
pub enum Error {
    /// The browser answered a command with an error (`code`, `message`).
    Protocol { method: String, code: i64, message: String },
    /// The page's script threw: the exception's own text.
    Script(String),
    /// The connection broke or timed out.
    Connection(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Protocol { method, code, message } => write!(f, "{method}: {message} ({code})"),
            Error::Script(m) => write!(f, "script: {m}"),
            Error::Connection(m) => write!(f, "DevTools connection: {m}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An event the browser sent, with the session it came from (`None` for the browser itself).
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub session: Option<String>,
    pub method: String,
    pub params: Value,
}

/// The connection to a browser's DevTools endpoint.
pub struct Cdp {
    socket: WebSocket<TcpStream>,
    next_id: u64,
    /// The console output, uncaught exceptions and crashes seen so far, one line each.
    log: Vec<String>,
}

/// The most log lines kept.
const LOG_LINES: usize = 400;

impl Cdp {
    /// Connects to `ws://127.0.0.1:<port>/devtools/browser/<id>` (what Chromium prints as
    /// `DevTools listening on`).
    pub fn connect(url: &str) -> Result<Cdp> {
        Self::connect_within(url, HANDSHAKE_TIMEOUT)
    }

    /// [`Cdp::connect`] with `timeout` for the TCP connect and again for the handshake.
    fn connect_within(url: &str, timeout: Duration) -> Result<Cdp> {
        let host = url
            .strip_prefix("ws://")
            .and_then(|r| r.split('/').next())
            .ok_or_else(|| Error::Connection(format!("not a ws:// URL: {url}")))?;
        let addr =
            host.to_socket_addrs().ok().and_then(|mut a| a.next()).ok_or_else(|| Error::Connection(format!("can't resolve {host}")))?;
        let stream = TcpStream::connect_timeout(&addr, timeout).map_err(|e| Error::Connection(format!("{host}: {e}")))?;
        stream.set_nodelay(true).ok();
        // The handshake reads before `call` ever sets a deadline: bound it here, so an endpoint
        // that accepts and never answers fails the test instead of hanging it.
        stream.set_read_timeout(Some(timeout)).map_err(|e| Error::Connection(e.to_string()))?;
        stream.set_write_timeout(Some(CALL_TIMEOUT)).map_err(|e| Error::Connection(e.to_string()))?;
        let (socket, _) = tungstenite::client(url, stream).map_err(|e| Error::Connection(format!("handshake with {url}: {e}")))?;
        let mut cdp = Cdp { socket, next_id: 1, log: Vec::new() };
        cdp.set_read_timeout(Some(CALL_TIMEOUT));
        Ok(cdp)
    }

    fn set_read_timeout(&mut self, timeout: Option<Duration>) {
        // Best effort: a socket that refuses is one the next read reports.
        let _ = self.socket.get_ref().set_read_timeout(timeout);
    }

    /// Sends a command and waits for its reply: the `result`, or the browser's error. Events that
    /// arrive meanwhile go to [`Cdp::log`]. `session` addresses an attached target
    /// (`None`: the browser).
    pub fn call(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        self.socket.send(Message::text(message.to_string())).map_err(|e| Error::Connection(format!("sending {method}: {e}")))?;
        let end = Instant::now() + CALL_TIMEOUT;
        loop {
            let Some(value) = self.read_message(end)? else {
                return Err(Error::Connection(format!("no reply to {method} within {}s", CALL_TIMEOUT.as_secs())));
            };
            match route(&value) {
                Routed::Reply { id: got, outcome } if got == id => {
                    return outcome.map_err(|(code, message)| Error::Protocol { method: method.into(), code, message });
                }
                Routed::Reply { .. } => {}
                Routed::Event(event) => self.note(&event),
                Routed::Other => {}
            }
        }
    }

    /// Reads whatever arrives within `wait`, so console output reaches the log.
    pub fn pump(&mut self, wait: Duration) -> Result<()> {
        let end = Instant::now() + wait;
        while let Some(value) = self.read_message(end)? {
            if let Routed::Event(event) = route(&value) {
                self.note(&event);
            }
        }
        Ok(())
    }

    /// What the pages logged and what crashed, oldest first (the last few hundred lines).
    pub fn log(&self) -> &[String] {
        &self.log
    }

    fn note(&mut self, event: &Event) {
        if let Some(line) = describe(event) {
            if self.log.len() == LOG_LINES {
                self.log.remove(0);
            }
            self.log.push(line);
        }
    }

    /// The next JSON message, or `None` when `end` passes first.
    fn read_message(&mut self, end: Instant) -> Result<Option<Value>> {
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.set_read_timeout(Some(left));
            match self.socket.read() {
                Ok(Message::Text(text)) => {
                    return serde_json::from_str(text.as_str()).map(Some).map_err(|e| Error::Connection(format!("malformed message: {e}")));
                }
                Ok(Message::Close(frame)) => return Err(Error::Connection(format!("closed by the browser: {frame:?}"))),
                // Pings are answered by the library on the next read or write.
                Ok(_) => {}
                Err(WsError::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    return Ok(None);
                }
                Err(e) => return Err(Error::Connection(e.to_string())),
            }
        }
    }
}

/// What one incoming message is.
#[derive(Debug, PartialEq)]
enum Routed {
    Reply { id: u64, outcome: std::result::Result<Value, (i64, String)> },
    Event(Event),
    Other,
}

fn route(value: &Value) -> Routed {
    if let Some(id) = value.get("id").and_then(Value::as_u64) {
        let outcome = match value.get("error") {
            Some(e) => Err((
                e.get("code").and_then(Value::as_i64).unwrap_or(0),
                e.get("message").and_then(Value::as_str).unwrap_or_default().to_owned(),
            )),
            None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
        };
        return Routed::Reply { id, outcome };
    }
    match value.get("method").and_then(Value::as_str) {
        Some(method) => Routed::Event(Event {
            session: value.get("sessionId").and_then(Value::as_str).map(str::to_owned),
            method: method.to_owned(),
            params: value.get("params").cloned().unwrap_or(Value::Null),
        }),
        None => Routed::Other,
    }
}

/// An event worth a line in the log: `console.*` calls, uncaught exceptions, a crashed target.
fn describe(event: &Event) -> Option<String> {
    let p = &event.params;
    match event.method.as_str() {
        "Runtime.consoleAPICalled" => {
            let args: Vec<String> = p
                .get("args")?
                .as_array()?
                .iter()
                .map(|a| {
                    a.get("value").map_or_else(
                        || a.get("description").and_then(Value::as_str).unwrap_or("?").to_owned(),
                        |v| v.as_str().map_or_else(|| v.to_string(), str::to_owned),
                    )
                })
                .collect();
            Some(format!("console.{}: {}", p.get("type").and_then(Value::as_str).unwrap_or("log"), args.join(" ")))
        }
        "Runtime.exceptionThrown" => {
            Some(format!("uncaught: {}", exception_text(&json!({"exceptionDetails": p.get("exceptionDetails")?}))?))
        }
        "Inspector.targetCrashed" | "Target.targetCrashed" => Some(format!("crashed: {p}")),
        _ => None,
    }
}

/// The text of an exception a `Runtime.evaluate` reply carries (`exceptionDetails`), if any.
pub fn exception_text(reply: &Value) -> Option<String> {
    let details = reply.get("exceptionDetails")?;
    let thrown = details.pointer("/exception/description").or_else(|| details.pointer("/exception/value")).and_then(Value::as_str);
    Some(thrown.or_else(|| details.get("text").and_then(Value::as_str)).unwrap_or("an exception").to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_events_and_errors_are_told_apart() {
        assert_eq!(route(&json!({"id": 3, "result": {"ok": true}})), Routed::Reply { id: 3, outcome: Ok(json!({"ok": true})) });
        assert_eq!(route(&json!({"id": 4})), Routed::Reply { id: 4, outcome: Ok(Value::Null) });
        assert_eq!(
            route(&json!({"id": 5, "error": {"code": -32601, "message": "'Nope' wasn't found"}})),
            Routed::Reply { id: 5, outcome: Err((-32601, "'Nope' wasn't found".into())) }
        );
        assert_eq!(
            route(&json!({"method": "Runtime.consoleAPICalled", "sessionId": "S1", "params": {"type": "log"}})),
            Routed::Event(Event { session: Some("S1".into()), method: "Runtime.consoleAPICalled".into(), params: json!({"type": "log"}) })
        );
        assert_eq!(
            route(&json!({"method": "Target.targetCreated"})),
            Routed::Event(Event { session: None, method: "Target.targetCreated".into(), params: Value::Null })
        );
        assert_eq!(route(&json!({"hello": 1})), Routed::Other);
    }

    #[test]
    fn an_endpoint_that_accepts_and_never_answers_fails_the_handshake_in_time() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("ws://{}/devtools/browser/x", listener.local_addr().expect("addr"));
        let started = Instant::now();
        let error = Cdp::connect_within(&url, Duration::from_millis(300)).err().expect("no answer is an error");
        assert!(matches!(error, Error::Connection(_)), "{error}");
        assert!(started.elapsed() < Duration::from_secs(5), "took {:?}", started.elapsed());
        assert!(Cdp::connect_within("http://127.0.0.1:1/", Duration::from_millis(300)).is_err(), "not a ws:// URL");
    }

    #[test]
    fn console_calls_exceptions_and_crashes_are_logged_and_other_events_are_not() {
        let event = |method: &str, params: Value| Event { session: None, method: method.into(), params };
        assert_eq!(
            describe(&event("Runtime.consoleAPICalled", json!({"type": "warning", "args": [{"type": "string", "value": "stalled"}, {"type": "number", "value": 3}, {"type": "object", "description": "Object"}]}))).as_deref(),
            Some("console.warning: stalled 3 Object")
        );
        assert_eq!(
            describe(&event(
                "Runtime.exceptionThrown",
                json!({"exceptionDetails": {"text": "Uncaught", "exception": {"description": "TypeError: x"}}})
            ))
            .as_deref(),
            Some("uncaught: TypeError: x")
        );
        assert!(describe(&event("Inspector.targetCrashed", json!({}))).is_some());
        assert_eq!(describe(&event("Page.frameNavigated", json!({}))), None);
    }

    #[test]
    fn a_thrown_exception_reads_as_its_description() {
        let thrown = json!({"result": {"type": "object"}, "exceptionDetails": {"text": "Uncaught", "exception": {"description": "Error: boom\n    at <anonymous>:1:7"}}});
        assert_eq!(exception_text(&thrown).as_deref(), Some("Error: boom\n    at <anonymous>:1:7"));
        assert_eq!(exception_text(&json!({"exceptionDetails": {"text": "Uncaught"}})).as_deref(), Some("Uncaught"));
        assert_eq!(exception_text(&json!({"result": {"value": 1}})), None);
    }
}
