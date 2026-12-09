//! HPACK (RFC 7541), as far as a gRPC server needs it: a decoder for the header blocks clients
//! send (indexed fields, literals, the dynamic table, Huffman strings) and an encoder that writes
//! literal fields without indexing, so the server keeps no encoder state.

/// The static table (RFC 7541 Appendix A), index 1 first.
const STATIC: [(&str, &str); 61] = [
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
];

/// The Huffman code's length in bits for each symbol, 0–255 and EOS (256), from RFC 7541
/// Appendix B. The code is canonical (codes ascend with length, then symbol), so the lengths
/// alone define it.
const HUFFMAN_LENGTHS: [u8; 257] = [
    13, 23, 28, 28, 28, 28, 28, 28, 28, 24, 30, 28, 28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 28, 6, 10,
    10, 12, 13, 6, 8, 11, 10, 10, 8, 11, 8, 6, 6, 6, 5, 5, 5, 6, 6, 6, 6, 6, 6, 6, 7, 8, 15, 6, 12, 10, 13, 6, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 8, 7, 8, 13, 19, 13, 14, 6, 15, 5, 6, 5, 6, 5, 6, 6, 6, 5, 7, 7, 6, 6, 6, 5, 6, 7, 6, 5, 5, 6,
    7, 7, 7, 7, 7, 15, 11, 14, 13, 28, 20, 22, 20, 20, 22, 22, 22, 23, 22, 23, 23, 23, 23, 23, 24, 23, 24, 24, 22, 23, 24, 23, 23, 23, 23,
    21, 22, 23, 22, 23, 23, 24, 22, 21, 20, 22, 22, 23, 23, 21, 23, 22, 22, 24, 21, 22, 23, 23, 21, 21, 22, 21, 23, 22, 23, 23, 20, 22, 22,
    22, 23, 22, 22, 23, 26, 26, 20, 19, 22, 23, 22, 25, 26, 26, 26, 27, 27, 26, 24, 25, 19, 21, 26, 27, 27, 26, 27, 24, 21, 21, 26, 26, 28,
    27, 27, 27, 20, 24, 20, 21, 22, 21, 21, 23, 22, 22, 25, 25, 24, 24, 26, 23, 26, 27, 26, 26, 27, 27, 27, 27, 27, 28, 27, 27, 27, 27, 27,
    26, 30,
];

const EOS: u16 = 256;
const MAX_CODE_BITS: usize = 30;

/// The canonical code's decoding tables: per length, the first code and where its symbols start
/// in `symbols` (sorted by length, then symbol).
struct Canonical {
    first: [u32; MAX_CODE_BITS + 1],
    count: [u32; MAX_CODE_BITS + 1],
    offset: [u32; MAX_CODE_BITS + 1],
    symbols: [u16; 257],
}

fn canonical() -> &'static Canonical {
    static TABLE: std::sync::OnceLock<Canonical> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut c = Canonical { first: [0; 31], count: [0; 31], offset: [0; 31], symbols: [0; 257] };
        for &len in &HUFFMAN_LENGTHS {
            c.count[usize::from(len)] += 1;
        }
        let (mut code, mut at) = (0u32, 0u32);
        for len in 1..=MAX_CODE_BITS {
            code = (code + c.count[len - 1]) << 1;
            c.first[len] = code;
            c.offset[len] = at;
            at += c.count[len];
        }
        let mut next = c.offset;
        for (sym, &len) in HUFFMAN_LENGTHS.iter().enumerate() {
            let l = usize::from(len);
            c.symbols[next[l] as usize] = sym as u16;
            next[l] += 1;
        }
        c
    })
}

/// Decodes a Huffman-coded string. Padding must be at most 7 one bits (the EOS prefix); an EOS
/// symbol inside the string is an error.
pub fn huffman_decode(input: &[u8]) -> Result<Vec<u8>, Error> {
    let c = canonical();
    let mut out = Vec::with_capacity(input.len() * 8 / 5);
    let (mut code, mut len, mut ones) = (0u32, 0usize, true);
    for byte in input {
        for bit in (0..8).rev() {
            let b = u32::from(byte >> bit & 1);
            code = code << 1 | b;
            len += 1;
            ones &= b == 1;
            if len > MAX_CODE_BITS {
                return Err(Error::Huffman);
            }
            let index = code.wrapping_sub(c.first[len]);
            if code >= c.first[len] && index < c.count[len] {
                let sym = c.symbols[(c.offset[len] + index) as usize];
                if sym == EOS {
                    return Err(Error::Huffman);
                }
                out.push(sym as u8);
                (code, len, ones) = (0, 0, true);
            }
        }
    }
    if len > 7 || !ones {
        return Err(Error::Huffman);
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The block ended inside a field.
    Truncated,
    /// An integer too large to be an index or a length.
    Overflow,
    /// An index past the static and dynamic tables.
    Index(usize),
    Huffman,
    /// A table size update above the limit the server announced.
    TableSize(usize),
    /// A name or value that isn't UTF-8.
    Utf8,
    /// The decoded header list grew past the decoder's limit (RFC 9113 §6.5.2's size: each
    /// field's name and value plus 32). Decoding stops there, before the field is copied.
    ListTooLarge(usize),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Truncated => write!(f, "header block truncated"),
            Error::Overflow => write!(f, "header integer overflows"),
            Error::Index(i) => write!(f, "header index {i} out of range"),
            Error::Huffman => write!(f, "invalid Huffman string"),
            Error::TableSize(n) => write!(f, "dynamic table size {n} above the limit"),
            Error::Utf8 => write!(f, "header field is not UTF-8"),
            Error::ListTooLarge(max) => write!(f, "header list larger than {max} bytes"),
        }
    }
}

impl std::error::Error for Error {}

/// The largest decoded header list a [`Decoder`] takes by default: 16 KiB, counted as
/// SETTINGS_MAX_HEADER_LIST_SIZE counts (name + value + 32 per field). A gRPC call's headers are
/// a few hundred bytes; the limit stops a small block of indexed fields from decoding into many
/// copies of a large table entry.
pub const DEFAULT_MAX_LIST: usize = 16 << 10;

/// The decoder's state for one connection: its dynamic table.
#[derive(Debug)]
pub struct Decoder {
    /// The most one block may decode to (see [`DEFAULT_MAX_LIST`]).
    max_list: usize,
    /// Newest first.
    table: std::collections::VecDeque<(String, String)>,
    size: usize,
    max: usize,
    /// The most the peer may set `max` to: the server's SETTINGS_HEADER_TABLE_SIZE.
    limit: usize,
}

impl Default for Decoder {
    fn default() -> Self {
        Decoder::new(4096)
    }
}

/// An entry's size in the table: its bytes plus 32 (RFC 7541 §4.1).
fn entry_size(name: &str, value: &str) -> usize {
    name.len() + value.len() + 32
}

/// Decodes an HPACK integer with an `n`-bit prefix from `b[*at..]`.
fn integer(b: &[u8], at: &mut usize, n: u8) -> Result<usize, Error> {
    let mask = (1u16 << n) as usize - 1;
    let first = *b.get(*at).ok_or(Error::Truncated)?;
    *at += 1;
    let mut v = usize::from(first) & mask;
    if v < mask {
        return Ok(v);
    }
    let mut shift = 0u32;
    loop {
        let byte = *b.get(*at).ok_or(Error::Truncated)?;
        *at += 1;
        if shift > 28 {
            return Err(Error::Overflow);
        }
        v = v.checked_add(usize::from(byte & 0x7f) << shift).ok_or(Error::Overflow)?;
        shift += 7;
        if byte & 0x80 == 0 {
            return Ok(v);
        }
    }
}

fn string(b: &[u8], at: &mut usize) -> Result<String, Error> {
    let huffman = b.get(*at).ok_or(Error::Truncated)? & 0x80 != 0;
    let len = integer(b, at, 7)?;
    let end = at.checked_add(len).filter(|&e| e <= b.len()).ok_or(Error::Truncated)?;
    let raw = &b[*at..end];
    *at = end;
    let bytes = if huffman { huffman_decode(raw)? } else { raw.to_vec() };
    String::from_utf8(bytes).map_err(|_| Error::Utf8)
}

impl Decoder {
    /// A decoder whose peer may grow the dynamic table to `limit` bytes.
    pub fn new(limit: usize) -> Decoder {
        Decoder { max_list: DEFAULT_MAX_LIST, table: Default::default(), size: 0, max: limit, limit }
    }

    /// This decoder with a header-list limit of `max` bytes instead of [`DEFAULT_MAX_LIST`].
    pub fn with_max_list(mut self, max: usize) -> Decoder {
        self.max_list = max;
        self
    }

    fn get(&self, index: usize) -> Result<(&str, &str), Error> {
        match index {
            0 => Err(Error::Index(0)),
            i if i <= STATIC.len() => Ok(STATIC[i - 1]),
            i => self.table.get(i - STATIC.len() - 1).map(|(n, v)| (n.as_str(), v.as_str())).ok_or(Error::Index(i)),
        }
    }

    fn evict(&mut self) {
        while self.size > self.max {
            let Some((n, v)) = self.table.pop_back() else { break };
            self.size -= entry_size(&n, &v);
        }
    }

    fn insert(&mut self, name: &str, value: &str) {
        let size = entry_size(name, value);
        self.size += size;
        self.table.push_front((name.to_owned(), value.to_owned()));
        self.evict();
    }

    /// The fields of one complete header block (HEADERS plus any CONTINUATION payloads).
    /// The list is counted as it decodes: past the limit it fails with [`Error::ListTooLarge`]
    /// before copying the field that crossed it.
    pub fn decode(&mut self, b: &[u8]) -> Result<Vec<(String, String)>, Error> {
        let mut out = Vec::new();
        let mut at = 0;
        let mut list = 0usize;
        let max_list = self.max_list;
        let mut count = |name: &str, value: &str| {
            list = list.saturating_add(entry_size(name, value));
            if list > max_list { Err(Error::ListTooLarge(max_list)) } else { Ok(()) }
        };
        while at < b.len() {
            let first = b[at];
            if first & 0x80 != 0 {
                // Indexed field.
                let index = integer(b, &mut at, 7)?;
                let (name, value) = self.get(index)?;
                count(name, value)?;
                out.push((name.to_owned(), value.to_owned()));
            } else if first & 0xc0 == 0x40 {
                // Literal with incremental indexing.
                let index = integer(b, &mut at, 6)?;
                let name = if index == 0 { string(b, &mut at)? } else { self.get(index)?.0.to_owned() };
                let value = string(b, &mut at)?;
                count(&name, &value)?;
                self.insert(&name, &value);
                out.push((name, value));
            } else if first & 0xe0 == 0x20 {
                // Dynamic table size update.
                let max = integer(b, &mut at, 5)?;
                if max > self.limit {
                    return Err(Error::TableSize(max));
                }
                self.max = max;
                self.evict();
            } else {
                // Literal without indexing (0000) or never indexed (0001).
                let index = integer(b, &mut at, 4)?;
                let name = if index == 0 { string(b, &mut at)? } else { self.get(index)?.0.to_owned() };
                let value = string(b, &mut at)?;
                count(&name, &value)?;
                out.push((name, value));
            }
        }
        Ok(out)
    }
}

fn put_integer(out: &mut Vec<u8>, flags: u8, n: u8, mut v: usize) {
    let mask = (1usize << n) - 1;
    if v < mask {
        out.push(flags | v as u8);
        return;
    }
    out.push(flags | mask as u8);
    v -= mask;
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_string(out: &mut Vec<u8>, s: &str) {
    put_integer(out, 0, 7, s.len());
    out.extend_from_slice(s.as_bytes());
}

/// Encodes `fields` as literals without indexing (plain strings, a static-table name where one
/// matches), which a decoder takes without changing its table.
pub fn encode(fields: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in fields {
        // `:status: 200` is fully in the static table.
        if let Some(i) = STATIC.iter().position(|(n, v)| n == name && v == value) {
            put_integer(&mut out, 0x80, 7, i + 1);
            continue;
        }
        match STATIC.iter().position(|(n, _)| n == name) {
            Some(i) => put_integer(&mut out, 0, 4, i + 1),
            None => {
                out.push(0);
                put_string(&mut out, name);
            }
        }
        put_string(&mut out, value);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex")).collect()
    }

    fn pairs(v: &[(String, String)]) -> Vec<(&str, &str)> {
        v.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect()
    }

    #[test]
    fn decodes_rfc_7541_c4_huffman_requests() {
        // RFC 7541 C.4.1-C.4.3: three requests on one connection, Huffman strings, the dynamic
        // table carrying `:authority` and `cache-control` between them.
        let mut d = Decoder::default();
        let one = d.decode(&hex("828684418cf1e3c2e5f23a6ba0ab90f4ff")).expect("C.4.1");
        assert_eq!(pairs(&one), [(":method", "GET"), (":scheme", "http"), (":path", "/"), (":authority", "www.example.com")]);
        let two = d.decode(&hex("828684be5886a8eb10649cbf")).expect("C.4.2");
        assert_eq!(two.last().map(|(n, v)| (n.as_str(), v.as_str())), Some(("cache-control", "no-cache")));
        assert_eq!(two[3].1, "www.example.com", "from the dynamic table");
        let three = d.decode(&hex("828785bf408825a849e95ba97d7f8925a849e95bb8e8b4bf")).expect("C.4.3");
        assert_eq!(
            pairs(&three),
            [
                (":method", "GET"),
                (":scheme", "https"),
                (":path", "/index.html"),
                (":authority", "www.example.com"),
                ("custom-key", "custom-value")
            ]
        );
        assert_eq!(d.size, 164, "the table's size after C.4.3");
    }

    #[test]
    fn decodes_a_grpc_call_as_a_client_encodes_it() {
        // Python hpack's encoding of a gRPC request, twice on one connection: the second block is
        // all dynamic-table indexes.
        let mut d = Decoder::default();
        let block = "838644a860754961cd22e5a6da06931ea5c87a9361e85f0536d0349ecbc7a9361e8a0b63084d851d30db218f418aa0e41d139d09b8f36db55f8b1d75d0620d263d4c4d65644082497f864d833505b11f578bba51d85b140044c8e3249f";
        let want = [
            (":method", "POST"),
            (":scheme", "http"),
            (":path", "/android.emulation.control.EmulatorController/streamAudio"),
            (":authority", "localhost:8554"),
            ("content-type", "application/grpc"),
            ("te", "trailers"),
            ("authorization", "Bearer 0123abcd"),
        ];
        assert_eq!(pairs(&d.decode(&hex(block)).expect("first")), want);
        assert_eq!(pairs(&d.decode(&hex("8386c2c1c0bfbe")).expect("second")), want);
    }

    #[test]
    fn rejects_bad_blocks() {
        let mut d = Decoder::default();
        assert_eq!(d.decode(&[0xbe]), Err(Error::Index(62)), "an empty dynamic table");
        assert_eq!(d.decode(&[0x80]), Err(Error::Index(0)));
        assert_eq!(d.decode(&[0x41, 0x05, b'a']), Err(Error::Truncated));
        // 31 + 98 + (31 << 7) = 4097.
        assert_eq!(d.decode(&[0x3f, 0xe2, 0x1f]), Err(Error::TableSize(4097)));
        assert_eq!(d.decode(&[0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]), Err(Error::Overflow));
        // Padding longer than 7 bits, and padding that isn't all ones.
        assert_eq!(huffman_decode(&[0xff, 0xff]), Err(Error::Huffman));
        assert_eq!(huffman_decode(&[0x00]).ok(), None, "'0' (00000) then 000 padding");
        assert_eq!(huffman_decode(&[0x07]).expect("'0' then 111"), b"0");
    }

    #[test]
    fn the_decoded_list_is_bounded() {
        // One 4000-byte entry in the table, then a 400-byte block of indexes to it: 400 copies,
        // 1.6 MB decoded, unless the list is counted as it decodes.
        let mut d = Decoder::default();
        let mut insert = vec![0x40, 0x01, b'x'];
        put_integer(&mut insert, 0, 7, 4000);
        insert.extend(std::iter::repeat_n(b'v', 4000));
        assert_eq!(d.decode(&insert).expect("insert").len(), 1);
        let bomb = vec![0xbe; 400];
        assert_eq!(d.decode(&bomb), Err(Error::ListTooLarge(DEFAULT_MAX_LIST)));
        // Four copies (4 × 4033 bytes) fit; five don't.
        assert_eq!(d.decode(&[0xbe; 4]).expect("four").len(), 4);
        assert_eq!(d.decode(&[0xbe; 5]), Err(Error::ListTooLarge(DEFAULT_MAX_LIST)));
        // Literals count too.
        let mut small = Decoder::default().with_max_list(40);
        assert_eq!(small.decode(&encode(&[("a", "b")])).expect("34 bytes").len(), 1);
        assert_eq!(small.decode(&encode(&[("a", "b"), ("c", "d")])), Err(Error::ListTooLarge(40)));
    }

    #[test]
    fn a_size_update_evicts() {
        let mut d = Decoder::default();
        d.decode(&[0x40, 0x01, b'a', 0x01, b'b']).expect("insert");
        assert_eq!(d.size, 34);
        d.decode(&[0x20]).expect("size 0");
        assert_eq!((d.size, d.table.len()), (0, 0));
    }

    #[test]
    fn encodes_what_the_decoder_reads_back() {
        let fields = [
            (":status", "200"),
            ("content-type", "application/grpc"),
            ("grpc-status", "0"),
            ("grpc-message", "a long message that needs a multi-byte length prefix to be written out in full, ok"),
        ];
        let block = encode(&fields);
        assert_eq!(block[0], 0x88, ":status 200 is static index 8");
        let mut d = Decoder::default();
        assert_eq!(pairs(&d.decode(&block).expect("decode")), fields);
        assert_eq!(d.size, 0, "nothing indexed");
    }
}
