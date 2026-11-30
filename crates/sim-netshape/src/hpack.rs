//! An HPACK decoder (RFC 7541) for watching an HTTP/2 connection the proxy relays: one per
//! direction, fed every header block that direction carries, so its dynamic table stays the
//! peer's. It only decodes; nothing it does changes what is relayed. Malformed input is an error,
//! never a panic.
//!
//! [`encode`] is the other way, for a connection mock rules answer or rewrite (#708): every field
//! a literal without indexing, so a block it makes never touches the receiver's dynamic table and
//! can go out in any order among the peer's own.

use std::collections::VecDeque;
use std::sync::OnceLock;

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

/// The Huffman code's length for each byte value (RFC 7541 Appendix B); EOS (256) is 30 bits.
/// The code is canonical (codes ordered by length, then symbol), so the lengths are all of it.
const HUFFMAN_LENGTHS: [u8; 256] = [
    13, 23, 28, 28, 28, 28, 28, 28, 28, 24, 30, 28, 28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 30, 28, 28, 28, 28, 28, 28, 28, 28, 28, 6, 10,
    10, 12, 13, 6, 8, 11, 10, 10, 8, 11, 8, 6, 6, 6, 5, 5, 5, 6, 6, 6, 6, 6, 6, 6, 7, 8, 15, 6, 12, 10, 13, 6, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 8, 7, 8, 13, 19, 13, 14, 6, 15, 5, 6, 5, 6, 5, 6, 6, 6, 5, 7, 7, 6, 6, 6, 5, 6, 7, 6, 5, 5, 6,
    7, 7, 7, 7, 7, 15, 11, 14, 13, 28, 20, 22, 20, 20, 22, 22, 22, 23, 22, 23, 23, 23, 23, 23, 24, 23, 24, 24, 22, 23, 24, 23, 23, 23, 23,
    21, 22, 23, 22, 23, 23, 24, 22, 21, 20, 22, 22, 23, 23, 21, 23, 22, 22, 24, 21, 22, 23, 23, 21, 21, 22, 21, 23, 22, 23, 23, 20, 22, 22,
    22, 23, 22, 22, 23, 26, 26, 20, 19, 22, 23, 22, 25, 26, 26, 26, 27, 27, 26, 24, 25, 19, 21, 26, 27, 27, 26, 27, 24, 21, 21, 26, 26, 28,
    27, 27, 27, 20, 24, 20, 21, 22, 21, 21, 23, 22, 22, 25, 25, 24, 24, 26, 23, 26, 27, 26, 26, 27, 27, 27, 27, 27, 28, 27, 27, 27, 27, 27,
    26,
];

const EOS: u16 = 256;
const MAX_CODE_LEN: usize = 30;

/// The canonical code's decoding tables: how many codes each length has, and the symbols in code
/// order.
struct Canonical {
    counts: [u16; MAX_CODE_LEN + 1],
    symbols: Vec<u16>,
}

fn canonical() -> &'static Canonical {
    static TABLE: OnceLock<Canonical> = OnceLock::new();
    TABLE.get_or_init(|| {
        let len = |s: u16| if s == EOS { MAX_CODE_LEN as u8 } else { HUFFMAN_LENGTHS[usize::from(s)] };
        let mut symbols: Vec<u16> = (0..=EOS).collect();
        symbols.sort_by_key(|&s| (len(s), s));
        let mut counts = [0u16; MAX_CODE_LEN + 1];
        for &s in &symbols {
            counts[usize::from(len(s))] += 1;
        }
        Canonical { counts, symbols }
    })
}

/// Decoding failed: the block is malformed or out of step with the table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "hpack: {}", self.0)
    }
}

/// Decodes a Huffman-coded string (RFC 7541 5.2).
pub fn huffman_decode(input: &[u8]) -> Result<Vec<u8>, Error> {
    let table = canonical();
    let mut out = Vec::with_capacity(input.len() * 8 / 5);
    let (mut code, mut first, mut index, mut len) = (0u32, 0u32, 0u32, 0usize);
    // Bits since the last whole symbol, all ones so far: what padding may be.
    let mut pad_bits = 0usize;
    let mut pad_ones = true;
    for &byte in input {
        for bit in (0..8).rev() {
            let b = u32::from((byte >> bit) & 1);
            code |= b;
            len += 1;
            pad_bits += 1;
            pad_ones &= b == 1;
            let count = u32::from(table.counts[len]);
            if code.wrapping_sub(first) < count {
                let sym = table.symbols[(index + code - first) as usize];
                if sym == EOS {
                    return Err(Error("EOS in a string"));
                }
                out.push(sym as u8);
                (code, first, index, len, pad_bits, pad_ones) = (0, 0, 0, 0, 0, true);
                continue;
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
            if len >= MAX_CODE_LEN {
                return Err(Error("bad Huffman code"));
            }
        }
    }
    // Padding: fewer than 8 bits, the most significant bits of EOS (all ones).
    if pad_bits > 7 || !pad_ones {
        return Err(Error("bad Huffman padding"));
    }
    Ok(out)
}

/// One header field, as decoded.
pub type Field = (String, String);

/// One direction's decoder: its dynamic table.
#[derive(Debug)]
pub struct Decoder {
    table: VecDeque<(String, String)>,
    size: usize,
    max_size: usize,
}

impl Default for Decoder {
    fn default() -> Self {
        Decoder { table: VecDeque::new(), size: 0, max_size: 4096 }
    }
}

/// The most a table size update may set: far above what real peers use (4 KiB is the default),
/// and what bounds the memory a watched connection's tables can take.
const MAX_TABLE: usize = 64 << 10;

/// The most a decoded header block may hold, counted as HTTP/2 does for
/// `SETTINGS_MAX_HEADER_LIST_SIZE` (RFC 9113 6.5.2): each field's name and value lengths plus 32.
/// A block past it is refused, so a few indexed bytes can't expand into gigabytes.
pub const MAX_LIST: usize = 256 << 10;

/// A header list's size by `SETTINGS_MAX_HEADER_LIST_SIZE`'s count.
pub fn list_size(fields: &[Field]) -> usize {
    fields.iter().map(|(n, v)| n.len() + v.len() + 32).sum()
}

impl Decoder {
    /// Decodes one complete header block (a HEADERS or PUSH_PROMISE fragment and its
    /// CONTINUATIONs), updating the dynamic table as the peer does.
    pub fn decode(&mut self, mut block: &[u8]) -> Result<Vec<Field>, Error> {
        let mut fields = Vec::new();
        let mut total = 0usize;
        while let Some(&first) = block.first() {
            if first & 0x80 != 0 {
                // Indexed field. Its size is checked before it's cloned.
                let (i, rest) = integer(block, 7)?;
                block = rest;
                total += self.size_of(i)?;
                if total > MAX_LIST {
                    return Err(Error("header list too large"));
                }
                fields.push(self.get(i)?);
            } else if first & 0x40 != 0 {
                // Literal with incremental indexing.
                let (field, rest) = self.literal(block, 6)?;
                block = rest;
                total += field.0.len() + field.1.len() + 32;
                if total > MAX_LIST {
                    return Err(Error("header list too large"));
                }
                self.insert(field.clone());
                fields.push(field);
            } else if first & 0x20 != 0 {
                // Dynamic table size update.
                let (n, rest) = integer(block, 5)?;
                block = rest;
                if n > MAX_TABLE {
                    return Err(Error("table size too large"));
                }
                self.max_size = n;
                self.evict(0);
            } else {
                // Literal without indexing, or never indexed: 4-bit prefix.
                let (field, rest) = self.literal(block, 4)?;
                block = rest;
                total += field.0.len() + field.1.len() + 32;
                if total > MAX_LIST {
                    return Err(Error("header list too large"));
                }
                fields.push(field);
            }
        }
        Ok(fields)
    }

    /// The size of entry `i` by the header list's count, without cloning it.
    fn size_of(&self, i: usize) -> Result<usize, Error> {
        match i {
            0 => Err(Error("index 0")),
            1..=61 => Ok(STATIC[i - 1].0.len() + STATIC[i - 1].1.len() + 32),
            _ => self.table.get(i - 62).map(|(n, v)| n.len() + v.len() + 32).ok_or(Error("index past the table")),
        }
    }

    fn get(&self, i: usize) -> Result<Field, Error> {
        match i {
            0 => Err(Error("index 0")),
            1..=61 => {
                let (n, v) = STATIC[i - 1];
                Ok((n.to_owned(), v.to_owned()))
            }
            _ => self.table.get(i - 62).cloned().ok_or(Error("index past the table")),
        }
    }

    fn literal<'a>(&self, block: &'a [u8], prefix: u8) -> Result<(Field, &'a [u8]), Error> {
        let (i, rest) = integer(block, prefix)?;
        let (name, rest) = if i == 0 {
            let (n, rest) = string(rest)?;
            (n, rest)
        } else {
            (self.get(i)?.0, rest)
        };
        let (value, rest) = string(rest)?;
        Ok(((name, value), rest))
    }

    fn insert(&mut self, field: Field) {
        let size = field.0.len() + field.1.len() + 32;
        if size > self.max_size {
            self.table.clear();
            self.size = 0;
            return;
        }
        self.evict(size);
        self.size += size;
        self.table.push_front(field);
    }

    /// Evicts the oldest entries until `room` more bytes fit.
    fn evict(&mut self, room: usize) {
        while self.size + room > self.max_size {
            let Some((n, v)) = self.table.pop_back() else { break };
            self.size -= n.len() + v.len() + 32;
        }
    }
}

/// A prefixed integer (RFC 7541 5.1).
fn integer(block: &[u8], prefix: u8) -> Result<(usize, &[u8]), Error> {
    let (&first, mut rest) = block.split_first().ok_or(Error("truncated integer"))?;
    let max = (1usize << prefix) - 1;
    let mut n = usize::from(first) & max;
    if n < max {
        return Ok((n, rest));
    }
    let mut shift = 0u32;
    loop {
        let (&b, tail) = rest.split_first().ok_or(Error("truncated integer"))?;
        rest = tail;
        if shift > 28 {
            return Err(Error("integer too large"));
        }
        n += usize::from(b & 0x7f) << shift;
        shift += 7;
        if b & 0x80 == 0 {
            return Ok((n, rest));
        }
    }
}

/// Encodes `fields` as one header block of literals without indexing (new names, no Huffman):
/// the receiver's dynamic table is left as it was.
pub fn encode(fields: &[Field]) -> Vec<u8> {
    let mut out = Vec::with_capacity(list_size(fields));
    for (name, value) in fields {
        out.push(0x00);
        put_integer(&mut out, 0, 7, name.len());
        out.extend_from_slice(name.as_bytes());
        put_integer(&mut out, 0, 7, value.len());
        out.extend_from_slice(value.as_bytes());
    }
    out
}

/// Writes `n` as a prefixed integer (RFC 7541 5.1) whose first byte carries `flags` above the
/// `prefix` bits.
fn put_integer(out: &mut Vec<u8>, flags: u8, prefix: u8, mut n: usize) {
    let max = (1usize << prefix) - 1;
    if n < max {
        out.push(flags | n as u8);
        return;
    }
    out.push(flags | max as u8);
    n -= max;
    while n >= 0x80 {
        out.push((n as u8 & 0x7f) | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

/// A string literal (RFC 7541 5.2), Huffman-coded or not.
fn string(block: &[u8]) -> Result<(String, &[u8]), Error> {
    let huffman = block.first().is_some_and(|b| b & 0x80 != 0);
    let (len, rest) = integer(block, 7)?;
    if rest.len() < len {
        return Err(Error("truncated string"));
    }
    let (raw, rest) = rest.split_at(len);
    let bytes = if huffman { huffman_decode(raw)? } else { raw.to_vec() };
    Ok((String::from_utf8_lossy(&bytes).into_owned(), rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex")).collect()
    }

    /// A prefixed integer's bytes.
    fn int(prefix_bits: u8, flags: u8, mut n: usize) -> Vec<u8> {
        let max = (1usize << prefix_bits) - 1;
        if n < max {
            return vec![flags | n as u8];
        }
        let mut out = vec![flags | max as u8];
        n -= max;
        while n >= 128 {
            out.push((n % 128) as u8 | 0x80);
            n /= 128;
        }
        out.push(n as u8);
        out
    }

    #[test]
    fn a_hostile_header_block_is_refused_before_it_grows() {
        // A table update past the clamp is refused.
        let mut d = Decoder::default();
        assert!(d.decode(&int(5, 0x20, MAX_TABLE + 1)).is_err());
        // The table at its largest, one big entry, then a block of nothing but its index: about
        // 1M bytes would clone ~60 KiB each (tens of GB) without a cap.
        let mut d = Decoder::default();
        let mut hostile = int(5, 0x20, MAX_TABLE);
        let value = vec![b'a'; MAX_TABLE - 100];
        hostile.extend(int(6, 0x40, 0));
        hostile.extend(int(7, 0, 1)); // name "x"
        hostile.push(b'x');
        hostile.extend(int(7, 0, value.len()));
        hostile.extend(&value);
        assert_eq!(d.decode(&hostile).expect("the setup block").len(), 1);
        let block = vec![0xbe_u8; 1 << 20];
        let err = d.decode(&block).expect_err("refused");
        assert_eq!(err.0, "header list too large");
        // Literals past the limit are refused too, and a list at the limit's edge passes.
        let mut d = Decoder::default();
        let mut many = Vec::new();
        for _ in 0..8 {
            many.extend([0x00, 1, b'h']);
            many.extend(int(7, 0, 40_000));
            many.extend(vec![b'v'; 40_000]);
        }
        assert!(d.decode(&many).is_err());
        assert_eq!(d.decode(&many[..many.len() / 8 * 6]).expect("under the limit").len(), 6);
    }

    fn pairs(fields: &[Field]) -> Vec<(&str, &str)> {
        fields.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect()
    }

    #[test]
    fn huffman_strings_from_the_rfc() {
        assert_eq!(huffman_decode(&hex("f1e3 c2e5 f23a 6ba0 ab90 f4ff")).expect("decode"), b"www.example.com");
        assert_eq!(huffman_decode(&hex("a8eb 1064 9cbf")).expect("decode"), b"no-cache");
        assert_eq!(huffman_decode(&hex("6402")).expect("decode"), b"302");
        // Padding longer than 7 bits, or not all ones, is an error.
        assert!(huffman_decode(&hex("f1e3 c2e5 f23a 6ba0 ab90 f4ff ff")).is_err());
        assert!(huffman_decode(&hex("00")).is_err());
    }

    #[test]
    fn encoded_blocks_decode_and_leave_the_table_alone() {
        let long = "v".repeat(300);
        let fields: Vec<Field> =
            vec![(":status".into(), "200".into()), ("content-type".into(), "application/json".into()), ("x-long".into(), long)];
        let block = encode(&fields);
        let mut d = Decoder::default();
        assert_eq!(d.decode(&block).expect("decode"), fields);
        assert!(d.table.is_empty(), "nothing indexed");
        let mut out = Vec::new();
        put_integer(&mut out, 0, 5, 1337);
        assert_eq!(out, [0x1f, 0x9a, 0x0a], "RFC 7541 C.1.2");
        assert_eq!(integer(&out, 5).expect("int").0, 1337);
    }

    #[test]
    fn integers_from_the_rfc() {
        assert_eq!(integer(&[0b0000_1010], 5).expect("10"), (10, &[][..]));
        assert_eq!(integer(&[0b0001_1111, 0b1001_1010, 0b0000_1010], 5).expect("1337"), (1337, &[][..]));
        assert!(integer(&[0x1f, 0x80], 5).is_err());
        assert!(integer(&[0x1f, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01], 5).is_err());
    }

    /// RFC 7541 C.4: three requests with Huffman coding, sharing one dynamic table.
    #[test]
    fn request_examples_with_huffman() {
        let mut d = Decoder::default();
        let one = d.decode(&hex("8286 8441 8cf1 e3c2 e5f2 3a6b a0ab 90f4 ff")).expect("first");
        assert_eq!(pairs(&one), [(":method", "GET"), (":scheme", "http"), (":path", "/"), (":authority", "www.example.com")]);
        let two = d.decode(&hex("8286 84be 5886 a8eb 1064 9cbf")).expect("second");
        assert_eq!(
            pairs(&two),
            [(":method", "GET"), (":scheme", "http"), (":path", "/"), (":authority", "www.example.com"), ("cache-control", "no-cache")]
        );
        let three = d.decode(&hex("8287 85bf 4088 25a8 49e9 5ba9 7d7f 8925 a849 e95b b8e8 b4bf")).expect("third");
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
        assert_eq!(d.size, 164);
    }

    /// RFC 7541 C.5: responses with a 256-byte table, so entries are evicted.
    #[test]
    fn response_examples_evict() {
        let mut d = Decoder { max_size: 256, ..Decoder::default() };
        let one = d
            .decode(&hex(
                "4803 3330 3258 0770 7269 7661 7465 611d 4d6f 6e2c 2032 3120 4f63 7420 3230 3133 2032 303a 3133 3a32 3120 474d 546e 1768 \
                 7474 7073 3a2f 2f77 7777 2e65 7861 6d70 6c65 2e63 6f6d",
            ))
            .expect("first");
        assert_eq!(one[0], (":status".into(), "302".into()));
        assert_eq!(d.size, 222);
        let two = d.decode(&hex("4803 3330 37c1 c0bf")).expect("second");
        assert_eq!(two[0], (":status".into(), "307".into()));
        assert_eq!(two[3], ("location".into(), "https://www.example.com".into()));
        assert_eq!(d.size, 222);
    }

    #[test]
    fn malformed_blocks_are_errors() {
        let mut d = Decoder::default();
        assert!(d.decode(&[0x80]).is_err()); // index 0
        assert!(d.decode(&[0xbe]).is_err()); // index 62, empty table
        assert!(d.decode(&[0x40, 0x05, b'a']).is_err()); // truncated name
        assert!(d.decode(&[0x3f, 0xff, 0xff, 0xff, 0x7f]).is_err()); // table too large
    }
}
