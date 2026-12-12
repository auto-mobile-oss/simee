//! What a gRPC server speaks, as plain logic: HTTP/2 frames ([`h2`]), header compression
//! ([`hpack`]), gRPC's length-prefixed messages and status trailers (here), and the stock
//! emulator's audio messages ([`audio`]) and the `EmulatorController` messages and dispatch AndroidEnv uses
//! ([`controller`]). emu's server (`apps/emu`'s `grpc.rs`) is the I/O around
//! them.
pub mod audio;
pub mod controller;
pub mod h2;
pub mod hpack;

/// gRPC status codes (`grpc/status.h`).
pub mod status {
    pub const OK: u32 = 0;
    pub const CANCELLED: u32 = 1;
    pub const INVALID_ARGUMENT: u32 = 3;
    pub const FAILED_PRECONDITION: u32 = 9;
    pub const UNIMPLEMENTED: u32 = 12;
    pub const INTERNAL: u32 = 13;
    pub const UNAVAILABLE: u32 = 14;
    pub const UNAUTHENTICATED: u32 = 16;
}

/// The largest message a server takes: 4 MiB, gRPC's default receive limit.
pub const MAX_MESSAGE: usize = 4 << 20;

/// One message as gRPC frames it: uncompressed flag, 4-byte big-endian length, the bytes.
pub fn frame_message(message: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + message.len());
    out.push(0);
    out.extend_from_slice(&(message.len() as u32).to_be_bytes());
    out.extend_from_slice(message);
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeframeError {
    /// The compressed flag: this server negotiates no compression.
    Compressed,
    TooLarge(usize),
}

/// Reassembles length-prefixed messages from a stream's DATA payloads, which split and join them
/// anywhere.
#[derive(Debug)]
pub struct Deframer {
    buf: Vec<u8>,
    max: usize,
}

impl Default for Deframer {
    fn default() -> Self {
        Deframer::with_max(MAX_MESSAGE)
    }
}

impl Deframer {
    /// A deframer that refuses a message longer than `max` bytes as soon as its prefix arrives.
    pub fn with_max(max: usize) -> Deframer {
        Deframer { buf: Vec::new(), max: max.min(MAX_MESSAGE) }
    }

    /// Appends `data`; returns the messages it completes.
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<Vec<u8>>, DeframeError> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        loop {
            if self.buf.len() < 5 {
                return Ok(out);
            }
            if self.buf[0] != 0 {
                return Err(DeframeError::Compressed);
            }
            let len = u32::from_be_bytes([self.buf[1], self.buf[2], self.buf[3], self.buf[4]]) as usize;
            if len > self.max {
                return Err(DeframeError::TooLarge(len));
            }
            if self.buf.len() < 5 + len {
                return Ok(out);
            }
            out.push(self.buf[5..5 + len].to_vec());
            self.buf.drain(..5 + len);
        }
    }

    /// Bytes of a message not yet complete (the stream ending here is an error).
    pub fn pending(&self) -> usize {
        self.buf.len()
    }
}

/// Whether `a` and `b` are equal, in a time that depends on their lengths only (not on where they
/// first differ): for comparing a secret, such as a bearer token, with what a client sent.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    ct_eq_by(a, b, |x, y| x ^ y)
}

/// [`ct_eq`] with the byte comparison passed in, so a test can count that it runs for every byte
/// (an early exit on the first difference would skip some). Timing itself can't be asserted in a
/// unit test: it is noise on a shared host.
fn ct_eq_by(a: &[u8], b: &[u8], differ: impl Fn(u8, u8) -> u8) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let diff = a.iter().zip(b).fold(0u8, |acc, (&x, &y)| acc | differ(x, y));
    std::hint::black_box(diff) == 0
}

/// A `grpc-message` value: percent-encoded outside printable ASCII (and `%` itself).
pub fn percent_encode(message: &str) -> String {
    let mut out = String::with_capacity(message.len());
    for b in message.bytes() {
        if (0x20..0x7f).contains(&b) && b != b'%' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The response headers a call starts with.
pub fn response_headers() -> Vec<u8> {
    hpack::encode(&[(":status", "200"), ("content-type", "application/grpc")])
}

/// The trailers that end a call with `code` (and `message`, when not empty). With `headers` they
/// are a trailers-only response: the call's only header block.
pub fn trailers(code: u32, message: &str, headers: bool) -> Vec<u8> {
    let code = code.to_string();
    let message = percent_encode(message);
    let mut fields: Vec<(&str, &str)> = Vec::new();
    if headers {
        fields.extend([(":status", "200"), ("content-type", "application/grpc")]);
    }
    fields.push(("grpc-status", &code));
    if !message.is_empty() {
        fields.push(("grpc-message", &message));
    }
    hpack::encode(&fields)
}

/// A minimal protobuf wire reader and writer: varints and length-delimited fields, what the
/// emulator's audio messages use.
pub mod proto {
    pub fn put_varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    pub fn put_varint_field(out: &mut Vec<u8>, field: u32, v: u64) {
        put_varint(out, u64::from(field) << 3);
        put_varint(out, v);
    }

    pub fn put_bytes_field(out: &mut Vec<u8>, field: u32, b: &[u8]) {
        put_varint(out, u64::from(field) << 3 | 2);
        put_varint(out, b.len() as u64);
        out.extend_from_slice(b);
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Value<'a> {
        Varint(u64),
        Bytes(&'a [u8]),
        /// A fixed 32- or 64-bit field, skipped by these messages.
        Fixed,
    }

    fn varint(b: &[u8], at: &mut usize) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *b.get(*at)?;
            *at += 1;
            v |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }

    /// The fields of a message in order; None when it is malformed or uses groups.
    pub fn fields(b: &[u8]) -> Option<Vec<(u32, Value<'_>)>> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < b.len() {
            let key = varint(b, &mut at)?;
            let field = u32::try_from(key >> 3).ok()?;
            let value = match key & 7 {
                0 => Value::Varint(varint(b, &mut at)?),
                1 | 5 => {
                    at = at.checked_add(if key & 7 == 1 { 8 } else { 4 }).filter(|&e| e <= b.len())?;
                    Value::Fixed
                }
                2 => {
                    let len = usize::try_from(varint(b, &mut at)?).ok()?;
                    let end = at.checked_add(len).filter(|&e| e <= b.len())?;
                    let v = &b[at..end];
                    at = end;
                    Value::Bytes(v)
                }
                _ => return None,
            };
            out.push((field, value));
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deframes_split_and_joined_messages() {
        let mut d = Deframer::default();
        let mut wire = frame_message(b"abc");
        wire.extend(frame_message(b""));
        wire.extend(frame_message(b"defgh"));
        assert_eq!(d.push(&wire[..2]).expect("part"), Vec::<Vec<u8>>::new());
        assert_eq!(d.push(&wire[2..15]).expect("two"), vec![b"abc".to_vec(), Vec::new()]);
        assert_eq!(d.pending(), 2);
        assert_eq!(d.push(&wire[15..]).expect("last"), vec![b"defgh".to_vec()]);
        assert_eq!(d.pending(), 0);
        assert_eq!(Deframer::default().push(&[1, 0, 0, 0, 0]), Err(DeframeError::Compressed));
        assert_eq!(Deframer::default().push(&[0, 0xff, 0, 0, 0]), Err(DeframeError::TooLarge(0xff00_0000)));
        // A smaller limit refuses at the prefix, before the body is buffered.
        let mut small = Deframer::with_max(4);
        assert_eq!(small.push(&frame_message(b"abcd")).expect("at the limit"), vec![b"abcd".to_vec()]);
        assert_eq!(small.push(&[0, 0, 0, 0, 5]), Err(DeframeError::TooLarge(5)));
    }

    #[test]
    fn tokens_compare_whole() {
        assert!(ct_eq(b"Bearer abc", b"Bearer abc"));
        assert!(!ct_eq(b"Bearer abc", b"Bearer abx"));
        assert!(!ct_eq(b"Bearer abc", b"Bearer ab"));
        assert!(!ct_eq(b"", b"x"));
        assert!(ct_eq(b"", b""));
    }

    #[test]
    fn tokens_compare_every_byte_whatever_differs() {
        let seen = std::cell::Cell::new(0);
        let count = |x: u8, y: u8| {
            seen.set(seen.get() + 1);
            x ^ y
        };
        // A difference in the first byte, in the last, and none: each compares all eight.
        for (a, b) in [(b"xearer a", b"Bearer a"), (b"Bearer x", b"Bearer a"), (b"Bearer a", b"Bearer a")] {
            seen.set(0);
            ct_eq_by(a, b, count);
            assert_eq!(seen.get(), 8, "{a:?} against {b:?}");
        }
        // A length mismatch is public: it ends at once.
        seen.set(0);
        assert!(!ct_eq_by(b"Bearer", b"Bearer a", count));
        assert_eq!(seen.get(), 0);
    }

    #[test]
    fn trailers_carry_status_and_an_encoded_message() {
        let mut d = hpack::Decoder::default();
        let only = d.decode(&trailers(status::FAILED_PRECONDITION, "busy: 100% ✓", true)).expect("decode");
        let got: Vec<_> = only.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        assert_eq!(
            got,
            [(":status", "200"), ("content-type", "application/grpc"), ("grpc-status", "9"), ("grpc-message", "busy: 100%25 %E2%9C%93")]
        );
        let ok = d.decode(&trailers(status::OK, "", false)).expect("decode");
        assert_eq!(ok, [("grpc-status".to_owned(), "0".to_owned())]);
    }

    #[test]
    fn protobuf_fields_round_trip() {
        let mut b = Vec::new();
        proto::put_varint_field(&mut b, 1, 48_000);
        proto::put_bytes_field(&mut b, 3, b"pcm");
        proto::put_varint_field(&mut b, 2, u64::MAX);
        b.extend_from_slice(&[0x25, 1, 2, 3, 4]); // field 4, fixed32
        let f = proto::fields(&b).expect("fields");
        assert_eq!(
            f,
            [
                (1, proto::Value::Varint(48_000)),
                (3, proto::Value::Bytes(b"pcm")),
                (2, proto::Value::Varint(u64::MAX)),
                (4, proto::Value::Fixed)
            ]
        );
        assert_eq!(proto::fields(&[0x1a, 5, 1]), None, "length past the end");
        assert_eq!(proto::fields(&[0x0b]), None, "groups");
    }
}
