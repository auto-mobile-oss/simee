//! DTX, the message protocol of the developer services (`testmanagerd`, instruments): what a
//! client of `com.apple.testmanagerd` speaks over its socket (#3350, the wire layer of #3320).
//! Written from the published format descriptions (the open-source `idb` notes on
//! `FBDTXMessage`, MIT, and `go-ios`' DTX package, MIT); no GPL source was read. All integers
//! are little-endian. Pure, no I/O.
//!
//! A message travels as one or more fragments. Each starts with a 32-byte header: magic
//! `0x1F3D5B79`, header length (32), fragment index and count (`u16` each), length, identifier,
//! conversation index, channel (`i32`) and expects-reply. A message in one fragment carries its
//! `length` bytes of data right after the header. A message in several is announced by fragment 0,
//! a header alone whose `length` is the whole message, then fragments 1 to count-1 each carry
//! data; they arrive in order, and the data adds up to the announced length.
//!
//! The reassembled data is a 16-byte payload header (flags, whose low byte is the message type;
//! the auxiliary section's length; the total length of auxiliary and body), the auxiliary
//! section, and the body. The auxiliary section is a 16-byte header (`0x1F0`, then the length of
//! what follows) and entries: `0x0A`, a type, then the value: type 2 an archived object (`u32`
//! length and an `NSKeyedArchiver` blob), type 3 a `u32`, type 4 a `u64`. The body is an
//! archived object too: the selector of an invocation, or a reply's value.

use std::collections::HashMap;
use std::fmt;

use sim_core::plist::archive::{self, Obj};

pub const MAGIC: u32 = 0x1F3D_5B79;
pub const HEADER_LEN: usize = 32;
/// The most one message may total; a larger announcement is refused before anything is buffered.
pub const MAX_MESSAGE: usize = 64 << 20;
const AUX_MAGIC: u64 = 0x1F0;
const AUX_MARKER: u32 = 0x0A;

/// Message types, the low byte of the payload header's flags.
pub mod kind {
    pub const ACK: u32 = 0;
    pub const DATA: u32 = 1;
    pub const INVOKE: u32 = 2;
    pub const RESPONSE: u32 = 3;
    pub const ERROR: u32 = 4;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    BadMagic(u32),
    BadHeaderLength(u32),
    BadFragmentCount {
        index: u16,
        count: u16,
    },
    TooLarge(u64),
    /// A fragment arrived that isn't the next of its message.
    OutOfOrder {
        identifier: u32,
        expected: u16,
        got: u16,
    },
    /// A fragment disagrees with the first about the message's shape.
    Inconsistent(u32),
    /// The fragments' data doesn't add up to the announced length.
    LengthMismatch {
        identifier: u32,
        announced: u64,
        received: u64,
    },
    Truncated(&'static str),
    BadAuxiliary(&'static str),
    Archive(archive::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::BadMagic(m) => write!(f, "DTX: bad magic {m:#010x}"),
            Error::BadHeaderLength(n) => write!(f, "DTX: header length {n}, expected {HEADER_LEN}"),
            Error::BadFragmentCount { index, count } => write!(f, "DTX: fragment {index} of {count}"),
            Error::TooLarge(n) => write!(f, "DTX: a message of {n} bytes is over the {MAX_MESSAGE} limit"),
            Error::OutOfOrder { identifier, expected, got } => {
                write!(f, "DTX: message {identifier}: fragment {got} arrived where {expected} was next")
            }
            Error::Inconsistent(id) => write!(f, "DTX: message {id}: fragments disagree about the message"),
            Error::LengthMismatch { identifier, announced, received } => {
                write!(f, "DTX: message {identifier}: announced {announced} bytes, received {received}")
            }
            Error::Truncated(what) => write!(f, "DTX: truncated {what}"),
            Error::BadAuxiliary(why) => write!(f, "DTX: bad auxiliary section: {why}"),
            Error::Archive(e) => write!(f, "DTX: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<archive::Error> for Error {
    fn from(e: archive::Error) -> Error {
        Error::Archive(e)
    }
}

/// A fragment's header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub fragment_index: u16,
    pub fragment_count: u16,
    /// This fragment's data, or for the header-only first fragment of a split message, the whole
    /// message's.
    pub length: u32,
    pub identifier: u32,
    pub conversation_index: u32,
    pub channel: i32,
    pub expects_reply: bool,
}

impl Header {
    /// Whether this fragment is followed by `length` bytes of data.
    fn has_data(&self) -> bool {
        !(self.fragment_count > 1 && self.fragment_index == 0)
    }
}

/// One fragment: a header and its data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fragment {
    pub header: Header,
    pub data: Vec<u8>,
}

fn u32le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

impl Fragment {
    /// The fragment at the start of `buf` and how many bytes it took; `None` when `buf` doesn't
    /// hold all of it yet (read more and call again).
    pub fn parse(buf: &[u8]) -> Result<Option<(Fragment, usize)>, Error> {
        if buf.len() < 4 {
            return Ok(None);
        }
        let magic = u32le(buf, 0);
        if magic != MAGIC {
            return Err(Error::BadMagic(magic));
        }
        if buf.len() < HEADER_LEN {
            return Ok(None);
        }
        let header_len = u32le(buf, 4);
        if header_len as usize != HEADER_LEN {
            return Err(Error::BadHeaderLength(header_len));
        }
        let header = Header {
            fragment_index: u16::from_le_bytes([buf[8], buf[9]]),
            fragment_count: u16::from_le_bytes([buf[10], buf[11]]),
            length: u32le(buf, 12),
            identifier: u32le(buf, 16),
            conversation_index: u32le(buf, 20),
            channel: u32le(buf, 24) as i32,
            expects_reply: u32le(buf, 28) != 0,
        };
        if header.fragment_count == 0 || header.fragment_index >= header.fragment_count {
            return Err(Error::BadFragmentCount { index: header.fragment_index, count: header.fragment_count });
        }
        if header.length as usize > MAX_MESSAGE {
            return Err(Error::TooLarge(header.length as u64));
        }
        if !header.has_data() {
            return Ok(Some((Fragment { header, data: Vec::new() }, HEADER_LEN)));
        }
        let end = HEADER_LEN + header.length as usize;
        if buf.len() < end {
            return Ok(None);
        }
        Ok(Some((Fragment { header, data: buf[HEADER_LEN..end].to_vec() }, end)))
    }

    /// The fragment's wire bytes, appended to `out`.
    pub fn write(&self, out: &mut Vec<u8>) {
        let h = &self.header;
        out.extend_from_slice(&MAGIC.to_le_bytes());
        out.extend_from_slice(&(HEADER_LEN as u32).to_le_bytes());
        out.extend_from_slice(&h.fragment_index.to_le_bytes());
        out.extend_from_slice(&h.fragment_count.to_le_bytes());
        out.extend_from_slice(&h.length.to_le_bytes());
        out.extend_from_slice(&h.identifier.to_le_bytes());
        out.extend_from_slice(&h.conversation_index.to_le_bytes());
        out.extend_from_slice(&h.channel.to_le_bytes());
        out.extend_from_slice(&u32::from(h.expects_reply).to_le_bytes());
        out.extend_from_slice(&self.data);
    }
}

/// A message's data, whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assembled {
    pub identifier: u32,
    pub conversation_index: u32,
    pub channel: i32,
    pub expects_reply: bool,
    pub payload: Vec<u8>,
}

struct Pending {
    first: Header,
    next: u16,
    buf: Vec<u8>,
}

/// Puts fragments back into messages. Fragments of one message arrive in order (others may
/// interleave between them); one out of order is refused and its message dropped.
#[derive(Default)]
pub struct Reassembler {
    pending: HashMap<u32, Pending>,
}

impl Reassembler {
    pub fn new() -> Reassembler {
        Reassembler::default()
    }

    /// Takes one fragment; the message when it was the last of one.
    pub fn push(&mut self, f: Fragment) -> Result<Option<Assembled>, Error> {
        let h = f.header;
        let done = |first: &Header, payload| Assembled {
            identifier: first.identifier,
            conversation_index: first.conversation_index,
            channel: first.channel,
            expects_reply: first.expects_reply,
            payload,
        };
        if h.fragment_count == 1 {
            return Ok(Some(done(&h, f.data)));
        }
        if h.fragment_index == 0 {
            if self.pending.contains_key(&h.identifier) {
                self.pending.remove(&h.identifier);
                return Err(Error::OutOfOrder { identifier: h.identifier, expected: 1, got: 0 });
            }
            self.pending.insert(h.identifier, Pending { first: h, next: 1, buf: Vec::new() });
            return Ok(None);
        }
        let Some(p) = self.pending.get_mut(&h.identifier) else {
            return Err(Error::OutOfOrder { identifier: h.identifier, expected: 0, got: h.fragment_index });
        };
        let fail = |this: &mut Reassembler, e| {
            this.pending.remove(&h.identifier);
            Err(e)
        };
        if h.fragment_index != p.next {
            let e = Error::OutOfOrder { identifier: h.identifier, expected: p.next, got: h.fragment_index };
            return fail(self, e);
        }
        if h.fragment_count != p.first.fragment_count || h.channel != p.first.channel || h.conversation_index != p.first.conversation_index
        {
            return fail(self, Error::Inconsistent(h.identifier));
        }
        p.buf.extend_from_slice(&f.data);
        p.next += 1;
        let announced = p.first.length as u64;
        if p.buf.len() as u64 > announced {
            let e = Error::LengthMismatch { identifier: h.identifier, announced, received: p.buf.len() as u64 };
            return fail(self, e);
        }
        if p.next < p.first.fragment_count {
            return Ok(None);
        }
        let p = self.pending.remove(&h.identifier).expect("pending");
        if p.buf.len() as u64 != announced {
            return Err(Error::LengthMismatch { identifier: h.identifier, announced, received: p.buf.len() as u64 });
        }
        Ok(Some(done(&p.first, p.buf)))
    }
}

/// One auxiliary argument.
#[derive(Clone, Debug, PartialEq)]
pub enum Aux {
    /// An archived object (type 2).
    Object(Obj),
    U32(u32),
    U64(u64),
}

/// A DTX message: its routing, its flags, auxiliary arguments and body.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub identifier: u32,
    pub conversation_index: u32,
    pub channel: i32,
    pub expects_reply: bool,
    /// The payload header's flags; the low byte is the type ([`kind`]).
    pub flags: u32,
    pub aux: Vec<Aux>,
    /// The archived body: an invocation's selector (an `NSString`), or a reply's value.
    pub body: Option<Obj>,
}

impl Message {
    /// An invocation of `selector` with `args`, on `channel`.
    pub fn invoke(identifier: u32, channel: i32, selector: &str, args: Vec<Aux>, expects_reply: bool) -> Message {
        Message {
            identifier,
            conversation_index: 0,
            channel,
            expects_reply,
            flags: kind::INVOKE,
            aux: args,
            body: Some(Obj::string(selector)),
        }
    }

    pub fn kind(&self) -> u32 {
        self.flags & 0xFF
    }

    /// The selector, when this invokes one.
    pub fn selector(&self) -> Option<&str> {
        self.body.as_ref().and_then(Obj::as_str)
    }

    fn payload(&self) -> Result<Vec<u8>, Error> {
        let aux = encode_aux(&self.aux)?;
        let body = match &self.body {
            Some(b) => archive::encode_bytes(b)?,
            None => Vec::new(),
        };
        if aux.is_empty() && body.is_empty() && self.flags == kind::ACK {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(16 + aux.len() + body.len());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&(aux.len() as u32).to_le_bytes());
        out.extend_from_slice(&((aux.len() + body.len()) as u64).to_le_bytes());
        out.extend_from_slice(&aux);
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// The message as wire bytes, its data split into fragments of at most `max_fragment` bytes
    /// (one fragment when it fits).
    pub fn encode(&self, max_fragment: usize) -> Result<Vec<u8>, Error> {
        let payload = self.payload()?;
        if payload.len() > MAX_MESSAGE {
            return Err(Error::TooLarge(payload.len() as u64));
        }
        let max = max_fragment.max(1);
        let header = |index: u16, count: u16, length: usize| Header {
            fragment_index: index,
            fragment_count: count,
            length: length as u32,
            identifier: self.identifier,
            conversation_index: self.conversation_index,
            channel: self.channel,
            expects_reply: self.expects_reply,
        };
        let mut out = Vec::new();
        if payload.len() <= max {
            Fragment { header: header(0, 1, payload.len()), data: payload }.write(&mut out);
            return Ok(out);
        }
        let chunks: Vec<&[u8]> = payload.chunks(max).collect();
        let count = u16::try_from(chunks.len() + 1).map_err(|_| Error::TooLarge(payload.len() as u64))?;
        Fragment { header: header(0, count, payload.len()), data: Vec::new() }.write(&mut out);
        for (i, c) in chunks.iter().enumerate() {
            Fragment { header: header(i as u16 + 1, count, c.len()), data: c.to_vec() }.write(&mut out);
        }
        Ok(out)
    }

    /// The message in `a`'s data.
    pub fn decode(a: &Assembled) -> Result<Message, Error> {
        let mut m = Message {
            identifier: a.identifier,
            conversation_index: a.conversation_index,
            channel: a.channel,
            expects_reply: a.expects_reply,
            flags: kind::ACK,
            aux: Vec::new(),
            body: None,
        };
        let p = &a.payload;
        if p.is_empty() {
            return Ok(m);
        }
        if p.len() < 16 {
            return Err(Error::Truncated("payload header"));
        }
        m.flags = u32le(p, 0);
        let aux_len = u32le(p, 4) as usize;
        let total = u64::from_le_bytes(p[8..16].try_into().expect("8 bytes"));
        if total != (p.len() - 16) as u64 || aux_len as u64 > total {
            return Err(Error::Truncated("payload"));
        }
        let (aux, body) = p[16..].split_at(aux_len);
        m.aux = decode_aux(aux)?;
        if !body.is_empty() {
            m.body = Some(archive::decode_bytes(body)?);
        }
        Ok(m)
    }
}

fn encode_aux(args: &[Aux]) -> Result<Vec<u8>, Error> {
    if args.is_empty() {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    for a in args {
        entries.extend_from_slice(&AUX_MARKER.to_le_bytes());
        match a {
            Aux::Object(o) => {
                let blob = archive::encode_bytes(o)?;
                entries.extend_from_slice(&2u32.to_le_bytes());
                entries.extend_from_slice(&(blob.len() as u32).to_le_bytes());
                entries.extend_from_slice(&blob);
            }
            Aux::U32(v) => {
                entries.extend_from_slice(&3u32.to_le_bytes());
                entries.extend_from_slice(&v.to_le_bytes());
            }
            Aux::U64(v) => {
                entries.extend_from_slice(&4u32.to_le_bytes());
                entries.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    let mut out = Vec::with_capacity(16 + entries.len());
    out.extend_from_slice(&AUX_MAGIC.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    out.extend_from_slice(&entries);
    Ok(out)
}

fn decode_aux(b: &[u8]) -> Result<Vec<Aux>, Error> {
    if b.is_empty() {
        return Ok(Vec::new());
    }
    if b.len() < 16 {
        return Err(Error::BadAuxiliary("header"));
    }
    if u64::from_le_bytes(b[0..8].try_into().expect("8 bytes")) != AUX_MAGIC {
        return Err(Error::BadAuxiliary("magic"));
    }
    if u64::from_le_bytes(b[8..16].try_into().expect("8 bytes")) != (b.len() - 16) as u64 {
        return Err(Error::BadAuxiliary("length"));
    }
    let mut rest = &b[16..];
    let mut out = Vec::new();
    let take = |rest: &mut &[u8], n: usize| -> Result<Vec<u8>, Error> {
        if rest.len() < n {
            return Err(Error::BadAuxiliary("entry"));
        }
        let (head, tail) = rest.split_at(n);
        *rest = tail;
        Ok(head.to_vec())
    };
    while !rest.is_empty() {
        if u32le(&take(&mut rest, 4)?, 0) != AUX_MARKER {
            return Err(Error::BadAuxiliary("entry marker"));
        }
        let ty = u32le(&take(&mut rest, 4)?, 0);
        out.push(match ty {
            2 => {
                let len = u32le(&take(&mut rest, 4)?, 0) as usize;
                Aux::Object(archive::decode_bytes(&take(&mut rest, len)?)?)
            }
            3 => Aux::U32(u32le(&take(&mut rest, 4)?, 0)),
            4 => Aux::U64(u64::from_le_bytes(take(&mut rest, 8)?.try_into().expect("8 bytes"))),
            _ => return Err(Error::BadAuxiliary("entry type")),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const SELECTOR: &str = "_IDE_initiateSessionWithIdentifier:forClient:atPath:protocolVersion:";

    fn session_message() -> Message {
        Message::invoke(
            7,
            -1,
            SELECTOR,
            vec![
                Aux::Object(Obj::Uuid([0x11; 16])),
                Aux::Object(Obj::string("simee-client")),
                Aux::Object(Obj::string("/usr/libexec/xctest")),
                Aux::Object(Obj::Int(36)),
            ],
            true,
        )
    }

    fn parse_all(mut bytes: &[u8]) -> Vec<Fragment> {
        let mut out = Vec::new();
        while !bytes.is_empty() {
            let (f, n) = Fragment::parse(bytes).unwrap().expect("a whole fragment");
            out.push(f);
            bytes = &bytes[n..];
        }
        out
    }

    fn reassemble(frags: Vec<Fragment>) -> Result<Option<Assembled>, Error> {
        let mut r = Reassembler::new();
        let mut last = None;
        for f in frags {
            last = r.push(f)?;
        }
        Ok(last)
    }

    #[test]
    fn the_header_is_32_little_endian_bytes() {
        let f = Fragment {
            header: Header {
                fragment_index: 0,
                fragment_count: 1,
                length: 3,
                identifier: 5,
                conversation_index: 1,
                channel: -2,
                expects_reply: true,
            },
            data: vec![9, 8, 7],
        };
        let mut b = Vec::new();
        f.write(&mut b);
        assert_eq!(
            b,
            [
                0x79, 0x5B, 0x3D, 0x1F, 32, 0, 0, 0, 0, 0, 1, 0, 3, 0, 0, 0, 5, 0, 0, 0, 1, 0, 0, 0, 0xFE, 0xFF, 0xFF, 0xFF, 1, 0, 0, 0, 9,
                8, 7
            ]
        );
        assert_eq!(Fragment::parse(&b).unwrap(), Some((f, b.len())));
    }

    #[test]
    fn a_session_message_encodes_then_decodes_to_the_same_values() {
        let m = session_message();
        let wire = m.encode(usize::MAX).unwrap();
        let frags = parse_all(&wire);
        assert_eq!(frags.len(), 1);
        let a = reassemble(frags).unwrap().expect("whole");
        let back = Message::decode(&a).unwrap();
        assert_eq!(back, m);
        assert_eq!(back.selector(), Some(SELECTOR));
        assert_eq!(back.aux.len(), 4);
        assert_eq!(back.kind(), kind::INVOKE);
        assert!(back.expects_reply);
    }

    #[test]
    fn integer_auxiliary_values_and_an_empty_ack_round_trip() {
        let mut m = session_message();
        m.aux = vec![Aux::U32(1), Aux::U64(u64::MAX), Aux::Object(Obj::Null)];
        let a = reassemble(parse_all(&m.encode(1 << 16).unwrap())).unwrap().unwrap();
        assert_eq!(Message::decode(&a).unwrap(), m);
        let ack =
            Message { identifier: 7, conversation_index: 1, channel: 0, expects_reply: false, flags: kind::ACK, aux: vec![], body: None };
        let wire = ack.encode(1 << 16).unwrap();
        assert_eq!(wire.len(), HEADER_LEN, "an ack has no data");
        assert_eq!(Message::decode(&reassemble(parse_all(&wire)).unwrap().unwrap()).unwrap(), ack);
    }

    #[test]
    fn a_three_fragment_message_reassembles() {
        let m = session_message();
        let payload_len = m.payload().unwrap().len();
        // Fragment 0 is a header; data fragments of this size make it 3 in all.
        let wire = m.encode(payload_len.div_ceil(2)).unwrap();
        let frags = parse_all(&wire);
        assert_eq!(frags.len(), 3);
        assert!(frags[0].data.is_empty() && frags[0].header.length as usize == payload_len);
        assert!(frags.iter().all(|f| f.header.fragment_count == 3));
        let a = reassemble(frags).unwrap().expect("whole");
        assert_eq!(Message::decode(&a).unwrap(), m);
    }

    #[test]
    fn fragments_out_of_order_are_refused() {
        let m = session_message();
        let wire = m.encode(m.payload().unwrap().len().div_ceil(2)).unwrap();
        let mut frags = parse_all(&wire);
        frags.swap(1, 2);
        assert!(matches!(reassemble(frags), Err(Error::OutOfOrder { expected: 1, got: 2, .. })));
        let mut frags = parse_all(&wire);
        frags.remove(0);
        assert!(matches!(reassemble(frags), Err(Error::OutOfOrder { expected: 0, .. })));
        let mut frags = parse_all(&wire);
        frags.remove(1);
        assert!(matches!(reassemble(frags), Err(Error::OutOfOrder { expected: 1, got: 2, .. })), "a missing middle fragment");
    }

    #[test]
    fn messages_may_interleave_and_a_wrong_total_is_refused() {
        let a = session_message();
        let mut b = session_message();
        b.identifier = 8;
        let half = a.payload().unwrap().len().div_ceil(2);
        let (fa, fb) = (parse_all(&a.encode(half).unwrap()), parse_all(&b.encode(half).unwrap()));
        let mut r = Reassembler::new();
        let mut done = Vec::new();
        for (x, y) in fa.into_iter().zip(fb) {
            done.extend(r.push(x).unwrap());
            done.extend(r.push(y).unwrap());
        }
        assert_eq!(done.iter().map(|d| d.identifier).collect::<Vec<_>>(), [7, 8]);
        let mut frags = parse_all(&a.encode(half).unwrap());
        frags[0].header.length += 1;
        assert!(matches!(reassemble(frags), Err(Error::LengthMismatch { .. })));
    }

    #[test]
    fn a_wrong_magic_or_header_is_refused() {
        let mut wire = session_message().encode(1 << 16).unwrap();
        wire[0] ^= 0xFF;
        assert!(matches!(Fragment::parse(&wire), Err(Error::BadMagic(_))));
        let mut wire = session_message().encode(1 << 16).unwrap();
        wire[4] = 48;
        assert_eq!(Fragment::parse(&wire), Err(Error::BadHeaderLength(48)));
        let mut wire = session_message().encode(1 << 16).unwrap();
        wire[10] = 0;
        assert!(matches!(Fragment::parse(&wire), Err(Error::BadFragmentCount { .. })));
        let mut wire = session_message().encode(1 << 16).unwrap();
        wire[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(Fragment::parse(&wire), Err(Error::TooLarge(_))));
    }

    #[test]
    fn a_partial_fragment_asks_for_more() {
        let wire = session_message().encode(1 << 16).unwrap();
        for cut in 0..wire.len() {
            assert_eq!(Fragment::parse(&wire[..cut]).unwrap(), None, "cut at {cut}");
        }
    }

    #[test]
    fn a_damaged_payload_is_an_error() {
        let a = reassemble(parse_all(&session_message().encode(1 << 16).unwrap())).unwrap().unwrap();
        for cut in [1, 15, 20, a.payload.len() - 1] {
            let short = Assembled { payload: a.payload[..cut].to_vec(), ..a.clone() };
            assert!(Message::decode(&short).is_err(), "cut at {cut}");
        }
        let mut bad = a.clone();
        bad.payload[16] ^= 0xFF; // the auxiliary magic
        assert_eq!(Message::decode(&bad), Err(Error::BadAuxiliary("magic")));
    }
}
