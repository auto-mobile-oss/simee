//! The control channel (channel 0): the version exchange, the TLS handshake's carrier, the
//! authentication result, and what the phone asks of a head unit once the link is up: service
//! discovery, opening a channel, ping and shutdown. Message ids and fields follow the published
//! descriptions (docs/research/car-head-unit-protocol.md).

use crate::Error;
use crate::discovery::ServiceDiscovery;
use crate::frame::{CONTROL, ENCRYPTED, Message};
use crate::proto::{self, Reader, Value, Writer};

/// The control channel's id.
pub const CHANNEL: u8 = 0;

pub mod id {
    pub const VERSION_REQUEST: u16 = 0x0001;
    pub const VERSION_RESPONSE: u16 = 0x0002;
    pub const SSL_HANDSHAKE: u16 = 0x0003;
    pub const AUTH_COMPLETE: u16 = 0x0004;
    pub const SERVICE_DISCOVERY_REQUEST: u16 = 0x0005;
    pub const SERVICE_DISCOVERY_RESPONSE: u16 = 0x0006;
    pub const CHANNEL_OPEN_REQUEST: u16 = 0x0007;
    pub const CHANNEL_OPEN_RESPONSE: u16 = 0x0008;
    pub const PING_REQUEST: u16 = 0x000b;
    pub const PING_RESPONSE: u16 = 0x000c;
    pub const SHUTDOWN_REQUEST: u16 = 0x000f;
    pub const SHUTDOWN_RESPONSE: u16 = 0x0010;
}

/// The protocol version a head unit offers first: the one the published implementations send.
pub const VERSION: (u16, u16) = (1, 1);

/// The version response's status for a version the phone speaks.
pub const VERSION_MATCH: u16 = 0;

/// `Status` in the authentication and channel-open messages.
const STATUS_OK: u64 = 0;
const STATUS_FAIL: u64 = 1;

pub fn version_request(major: u16, minor: u16) -> Message {
    let mut body = [0u8; 4];
    body[..2].copy_from_slice(&major.to_be_bytes());
    body[2..].copy_from_slice(&minor.to_be_bytes());
    Message::new(CHANNEL, 0, id::VERSION_REQUEST, &body)
}

/// A version response's `(major, minor, status)`.
pub fn parse_version_response(m: &Message) -> Result<(u16, u16, u16), Error> {
    if m.channel != CHANNEL || m.id()? != id::VERSION_RESPONSE {
        return Err(crate::protocol(format!(
            "expected the version response, got message {:#x} on channel {}",
            m.id().unwrap_or(0),
            m.channel
        )));
    }
    match m.body() {
        [a, b, c, d, e, f, ..] => Ok((u16::from_be_bytes([*a, *b]), u16::from_be_bytes([*c, *d]), u16::from_be_bytes([*e, *f]))),
        _ => Err(crate::protocol("a version response shorter than six bytes")),
    }
}

/// TLS bytes to the phone (plain: the handshake is what sets up encryption).
pub fn ssl_handshake(tls: &[u8]) -> Message {
    Message::new(CHANNEL, 0, id::SSL_HANDSHAKE, tls)
}

/// The head unit's verdict on the handshake, plain.
pub fn auth_complete(ok: bool) -> Message {
    let mut w = Writer::new();
    w.uint(1, if ok { STATUS_OK } else { STATUS_FAIL });
    Message::new(CHANNEL, 0, id::AUTH_COMPLETE, &w.finish())
}

fn encrypted(channel: u8, flags: u8, id: u16, body: &Writer) -> Message {
    Message::new(channel, flags | ENCRYPTED, id, &body.clone().finish())
}

pub fn service_discovery_response(d: &ServiceDiscovery) -> Message {
    Message::new(CHANNEL, ENCRYPTED, id::SERVICE_DISCOVERY_RESPONSE, &d.encode())
}

pub fn channel_open_response(channel: u8, ok: bool) -> Message {
    let mut w = Writer::new();
    w.uint(1, if ok { STATUS_OK } else { STATUS_FAIL });
    encrypted(channel, CONTROL, id::CHANNEL_OPEN_RESPONSE, &w)
}

pub fn ping_response(timestamp: i64) -> Message {
    let mut w = Writer::new();
    w.int(1, timestamp);
    encrypted(CHANNEL, 0, id::PING_RESPONSE, &w)
}

pub fn shutdown_response() -> Message {
    encrypted(CHANNEL, 0, id::SHUTDOWN_RESPONSE, &Writer::new())
}

/// What the phone asked, on the control channel or as a channel's open request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    ServiceDiscovery,
    ChannelOpen {
        channel: u8,
    },
    Ping {
        timestamp: i64,
    },
    Shutdown,
    /// A message this slice doesn't answer (its id).
    Other(u16),
}

pub fn parse_request(m: &Message) -> Result<Request, Error> {
    let id = m.id()?;
    Ok(match id {
        id::SERVICE_DISCOVERY_REQUEST if m.channel == CHANNEL => Request::ServiceDiscovery,
        id::CHANNEL_OPEN_REQUEST => {
            // `priority = 1, channel_id = 2`: the channel is the one it arrived on, and it must agree.
            let named = proto::find_uint(m.body(), 2)?;
            if named.is_some_and(|c| c != u64::from(m.channel)) {
                return Err(crate::protocol(format!("channel {} asked to open channel {}", m.channel, named.unwrap_or(0))));
            }
            Request::ChannelOpen { channel: m.channel }
        }
        id::PING_REQUEST if m.channel == CHANNEL => {
            let timestamp = match Reader::new(m.body()).find_map(|f| match f {
                Ok((1, Value::Varint(v))) => Some(Ok(v)),
                Ok(_) => None,
                Err(e) => Some(Err(e)),
            }) {
                Some(v) => v? as i64,
                None => 0,
            };
            Request::Ping { timestamp }
        }
        id::SHUTDOWN_REQUEST if m.channel == CHANNEL => Request::Shutdown,
        other => Request::Other(other),
    })
}

/// What a request changed, for the caller to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Discovered,
    ChannelOpened(u8),
    ChannelRefused(u8),
    Shutdown,
}

/// The head unit's answers to the control channel's requests, from what it offers.
pub struct Control {
    discovery: ServiceDiscovery,
}

/// What to send back and what happened.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reply {
    pub messages: Vec<Message>,
    pub event: Option<Event>,
}

impl Control {
    pub fn new(discovery: ServiceDiscovery) -> Self {
        Self { discovery }
    }

    pub fn handle(&mut self, m: &Message) -> Result<Reply, Error> {
        Ok(match parse_request(m)? {
            Request::ServiceDiscovery => {
                Reply { messages: vec![service_discovery_response(&self.discovery)], event: Some(Event::Discovered) }
            }
            Request::ChannelOpen { channel } => {
                let offered = self.discovery.offers(channel);
                Reply {
                    messages: vec![channel_open_response(channel, offered)],
                    event: Some(if offered { Event::ChannelOpened(channel) } else { Event::ChannelRefused(channel) }),
                }
            }
            Request::Ping { timestamp } => Reply { messages: vec![ping_response(timestamp)], event: None },
            Request::Shutdown => Reply { messages: vec![shutdown_response()], event: Some(Event::Shutdown) },
            Request::Other(_) => Reply::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::Identity;

    fn control() -> Control {
        Control::new(ServiceDiscovery::standard(Identity::simee()))
    }

    #[test]
    fn version_messages_are_big_endian_pairs() {
        let m = version_request(1, 7);
        assert_eq!(m.payload, [0, 1, 0, 1, 0, 7]);
        let response = Message::new(CHANNEL, 0, id::VERSION_RESPONSE, &[0, 1, 0, 7, 0xff, 0xff]);
        assert_eq!(parse_version_response(&response).unwrap(), (1, 7, 0xffff));
        assert!(parse_version_response(&Message::new(CHANNEL, 0, id::VERSION_RESPONSE, &[0, 1])).is_err());
        assert!(parse_version_response(&Message::new(CHANNEL, 0, id::PING_RESPONSE, &[0; 6])).is_err());
    }

    #[test]
    fn auth_complete_carries_the_status_enum() {
        assert_eq!(auth_complete(true).body(), [0x08, 0]);
        assert_eq!(auth_complete(false).body(), [0x08, 1]);
        assert!(!auth_complete(true).encrypted(), "authentication is the last plain message");
    }

    #[test]
    fn answers_a_ping_with_its_timestamp() {
        let mut w = Writer::new();
        w.int(1, 1_234_567_890_123);
        let ping = Message::new(CHANNEL, ENCRYPTED, id::PING_REQUEST, &w.finish());
        let reply = control().handle(&ping).unwrap();
        assert_eq!(reply.event, None);
        let [pong] = reply.messages.as_slice() else { panic!("one answer") };
        assert_eq!(pong.id().unwrap(), id::PING_RESPONSE);
        assert!(pong.encrypted());
        assert_eq!(proto::find_uint(pong.body(), 1).unwrap(), Some(1_234_567_890_123));
        // A ping with no timestamp is answered with 0 rather than dropped.
        let bare = Message::new(CHANNEL, ENCRYPTED, id::PING_REQUEST, &[]);
        assert_eq!(proto::find_uint(control().handle(&bare).unwrap().messages[0].body(), 1).unwrap(), Some(0));
    }

    #[test]
    fn discovery_request_gets_the_response() {
        let req = Message::new(CHANNEL, ENCRYPTED, id::SERVICE_DISCOVERY_REQUEST, &[]);
        let reply = control().handle(&req).unwrap();
        assert_eq!(reply.event, Some(Event::Discovered));
        assert_eq!(reply.messages[0].id().unwrap(), id::SERVICE_DISCOVERY_RESPONSE);
        assert_eq!(reply.messages[0].channel, CHANNEL);
    }

    #[test]
    fn opens_only_the_channels_it_offers() {
        let open = |channel: u8, named: u64| {
            let mut w = Writer::new();
            w.uint(1, 0).uint(2, named);
            Message::new(channel, ENCRYPTED | CONTROL, id::CHANNEL_OPEN_REQUEST, &w.finish())
        };
        let mut c = control();
        let ok = c.handle(&open(3, 3)).unwrap();
        assert_eq!(ok.event, Some(Event::ChannelOpened(3)));
        assert_eq!(ok.messages[0].channel, 3);
        assert_eq!(ok.messages[0].body(), [0x08, 0]);
        assert!(ok.messages[0].flags & CONTROL != 0, "a channel's open response is a control message");
        let no = c.handle(&open(8, 8)).unwrap();
        assert_eq!(no.event, Some(Event::ChannelRefused(8)));
        assert_eq!(no.messages[0].body(), [0x08, 1]);
        assert!(c.handle(&open(3, 4)).is_err(), "a request naming another channel");
    }

    #[test]
    fn shutdown_is_answered_and_reported() {
        let reply = control().handle(&Message::new(CHANNEL, ENCRYPTED, id::SHUTDOWN_REQUEST, &[0x08, 1])).unwrap();
        assert_eq!(reply.event, Some(Event::Shutdown));
        assert_eq!(reply.messages[0].id().unwrap(), id::SHUTDOWN_RESPONSE);
    }

    #[test]
    fn what_it_does_not_know_is_left_alone() {
        let reply = control().handle(&Message::new(3, ENCRYPTED, 0x8000, &[1, 2])).unwrap();
        assert_eq!(reply, Reply::default());
        assert_eq!(parse_request(&Message::new(3, ENCRYPTED, 0x8000, &[])).unwrap(), Request::Other(0x8000));
    }
}
