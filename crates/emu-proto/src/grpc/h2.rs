//! HTTP/2 frames (RFC 9113 §4, §6): the 9-byte header, the types and flags a gRPC server
//! handles, and builders for the frames it sends.

/// What a client sends first, before its SETTINGS.
pub const PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

pub const DATA: u8 = 0x0;
pub const HEADERS: u8 = 0x1;
pub const PRIORITY: u8 = 0x2;
pub const RST_STREAM: u8 = 0x3;
pub const SETTINGS: u8 = 0x4;
pub const PUSH_PROMISE: u8 = 0x5;
pub const PING: u8 = 0x6;
pub const GOAWAY: u8 = 0x7;
pub const WINDOW_UPDATE: u8 = 0x8;
pub const CONTINUATION: u8 = 0x9;

pub const END_STREAM: u8 = 0x1;
pub const ACK: u8 = 0x1;
pub const END_HEADERS: u8 = 0x4;
pub const PADDED: u8 = 0x8;
pub const PRIORITY_FLAG: u8 = 0x20;

pub const SETTINGS_HEADER_TABLE_SIZE: u16 = 0x1;
pub const SETTINGS_MAX_CONCURRENT_STREAMS: u16 = 0x3;
pub const SETTINGS_INITIAL_WINDOW_SIZE: u16 = 0x4;
pub const SETTINGS_MAX_FRAME_SIZE: u16 = 0x5;
pub const SETTINGS_MAX_HEADER_LIST_SIZE: u16 = 0x6;

/// Error codes (§7).
pub const NO_ERROR: u32 = 0x0;
pub const PROTOCOL_ERROR: u32 = 0x1;
pub const FLOW_CONTROL_ERROR: u32 = 0x3;
pub const FRAME_SIZE_ERROR: u32 = 0x6;
pub const REFUSED_STREAM: u32 = 0x7;
pub const CANCEL: u32 = 0x8;
pub const COMPRESSION_ERROR: u32 = 0x9;
/// The peer is doing something that may use too much of this server (a header block or list
/// past its limit).
pub const ENHANCE_YOUR_CALM: u32 = 0xb;

/// The frame size every peer must accept, and the window every stream starts with.
pub const DEFAULT_MAX_FRAME: usize = 16_384;
pub const DEFAULT_WINDOW: i64 = 65_535;
/// The largest a flow-control window may grow (2^31 - 1).
pub const MAX_WINDOW: i64 = (1 << 31) - 1;

/// A frame's 9-byte header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub len: usize,
    pub kind: u8,
    pub flags: u8,
    pub stream: u32,
}

impl Header {
    pub fn parse(b: &[u8; 9]) -> Header {
        Header {
            len: usize::from(b[0]) << 16 | usize::from(b[1]) << 8 | usize::from(b[2]),
            kind: b[3],
            flags: b[4],
            stream: u32::from_be_bytes([b[5], b[6], b[7], b[8]]) & 0x7fff_ffff,
        }
    }

    pub fn has(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }
}

/// A whole frame: its header then `payload`.
pub fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let len = payload.len();
    let mut out = Vec::with_capacity(9 + len);
    out.extend_from_slice(&[(len >> 16) as u8, (len >> 8) as u8, len as u8, kind, flags]);
    out.extend_from_slice(&(stream & 0x7fff_ffff).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// A SETTINGS frame carrying `settings`.
pub fn settings(settings: &[(u16, u32)]) -> Vec<u8> {
    let mut p = Vec::with_capacity(settings.len() * 6);
    for (id, v) in settings {
        p.extend_from_slice(&id.to_be_bytes());
        p.extend_from_slice(&v.to_be_bytes());
    }
    frame(SETTINGS, 0, 0, &p)
}

/// The settings in a SETTINGS payload; None when its length isn't a multiple of 6.
pub fn parse_settings(p: &[u8]) -> Option<Vec<(u16, u32)>> {
    p.len().is_multiple_of(6).then(|| {
        let (chunks, _) = p.as_chunks::<6>();
        chunks.iter().map(|c| (u16::from_be_bytes([c[0], c[1]]), u32::from_be_bytes([c[2], c[3], c[4], c[5]]))).collect()
    })
}

pub fn window_update(stream: u32, increment: u32) -> Vec<u8> {
    frame(WINDOW_UPDATE, 0, stream, &(increment & 0x7fff_ffff).to_be_bytes())
}

pub fn rst_stream(stream: u32, code: u32) -> Vec<u8> {
    frame(RST_STREAM, 0, stream, &code.to_be_bytes())
}

pub fn goaway(last_stream: u32, code: u32) -> Vec<u8> {
    let mut p = (last_stream & 0x7fff_ffff).to_be_bytes().to_vec();
    p.extend_from_slice(&code.to_be_bytes());
    frame(GOAWAY, 0, 0, &p)
}

/// A HEADERS frame (and CONTINUATIONs when `block` is larger than `max_frame`).
pub fn headers(stream: u32, block: &[u8], end_stream: bool, max_frame: usize) -> Vec<u8> {
    let max = max_frame.max(1);
    let mut chunks = block.chunks(max).peekable();
    let first = chunks.next().unwrap_or(&[]);
    let end_headers = chunks.peek().is_none();
    let flags = if end_stream { END_STREAM } else { 0 } | if end_headers { END_HEADERS } else { 0 };
    let mut out = frame(HEADERS, flags, stream, first);
    while let Some(c) = chunks.next() {
        let flags = if chunks.peek().is_none() { END_HEADERS } else { 0 };
        out.extend_from_slice(&frame(CONTINUATION, flags, stream, c));
    }
    out
}

/// A DATA or HEADERS payload without its padding (and, for HEADERS, its priority fields); None
/// when the padding is longer than the payload.
pub fn unpad(h: &Header, p: &[u8]) -> Option<std::ops::Range<usize>> {
    let (mut start, mut end) = (0, p.len());
    if h.has(PADDED) {
        let pad = usize::from(*p.first()?);
        start = 1;
        end = end.checked_sub(pad)?;
    }
    if h.kind == HEADERS && h.has(PRIORITY_FLAG) {
        start += 5;
    }
    (start <= end).then_some(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let f = frame(DATA, END_STREAM, 3, b"hello");
        let h = Header::parse(f[..9].try_into().expect("9"));
        assert_eq!(h, Header { len: 5, kind: DATA, flags: END_STREAM, stream: 3 });
        assert_eq!(&f[9..], b"hello");
        let s = settings(&[(SETTINGS_MAX_CONCURRENT_STREAMS, 100), (SETTINGS_INITIAL_WINDOW_SIZE, 1 << 20)]);
        assert_eq!(parse_settings(&s[9..]), Some(vec![(3, 100), (4, 1 << 20)]));
        assert_eq!(parse_settings(&[0; 5]), None);
        assert_eq!(&window_update(1, 10)[9..], [0, 0, 0, 10]);
        assert_eq!(goaway(5, PROTOCOL_ERROR)[9..], [0, 0, 0, 5, 0, 0, 0, 1]);
    }

    #[test]
    fn large_header_blocks_continue() {
        let block = vec![7u8; 25];
        let out = headers(1, &block, true, 10);
        let first = Header::parse(out[..9].try_into().expect("9"));
        assert_eq!((first.kind, first.len, first.has(END_STREAM), first.has(END_HEADERS)), (HEADERS, 10, true, false));
        let second = Header::parse(out[19..28].try_into().expect("9"));
        assert_eq!((second.kind, second.has(END_HEADERS)), (CONTINUATION, false));
        let third = Header::parse(out[38..47].try_into().expect("9"));
        assert_eq!((third.kind, third.len, third.has(END_HEADERS)), (CONTINUATION, 5, true));
        assert_eq!(out.len(), 3 * 9 + 25);
    }

    #[test]
    fn strips_padding_and_priority() {
        let h = Header { len: 0, kind: DATA, flags: PADDED, stream: 1 };
        assert_eq!(unpad(&h, &[2, b'a', b'b', 0, 0]), Some(1..3));
        assert_eq!(unpad(&h, &[9, b'a']), None, "padding past the end");
        let h = Header { len: 0, kind: HEADERS, flags: PRIORITY_FLAG | PADDED, stream: 1 };
        assert_eq!(unpad(&h, &[1, 0, 0, 0, 0, 16, b'x', 0]), Some(6..7));
    }
}
