//! The series' bytes: Gorilla-style blocks (delta-of-delta timestamps, XOR'd floats) and the
//! frames they sit in on disk.
//!
//! A block holds up to [`BLOCK_SAMPLES`] samples of one metric. Each sample is a timestamp (Unix
//! ms) and `columns` values: one for a raw sample, five for a rollup (min, max, mean, p95, count).
//! Timestamps are delta-of-delta coded (a steady 1 s series costs one bit per sample); each column
//! is XOR'd with its previous value, storing only the meaningful bits (an unchanged value costs
//! one bit), as Facebook's Gorilla paper describes.
//!
//! A frame is `MAGIC`, the payload's length (u32 LE), its CRC-32 (u32 LE) and the payload. A file
//! is frames back to back and nothing else, so a torn write leaves a tail that fails one of those
//! checks: [`scan`] stops there, and a writer truncates the file to the frames before it.

/// The most samples in one block.
pub const BLOCK_SAMPLES: usize = 120;

/// What starts every frame.
pub const MAGIC: [u8; 4] = *b"SPB1";

/// Bytes of a frame before its payload.
pub const FRAME_HEADER: usize = 12;

/// The longest metric name a block carries.
pub const MAX_METRIC: usize = 64;

/// One decoded block.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub metric: String,
    /// The values per sample.
    pub columns: usize,
    /// Unix ms, strictly increasing.
    pub times: Vec<i64>,
    /// `times.len() * columns` values, sample by sample.
    pub values: Vec<f64>,
}

impl Block {
    /// The samples as (time, that sample's values).
    pub fn samples(&self) -> impl Iterator<Item = (i64, &[f64])> {
        self.times.iter().copied().zip(self.values.chunks(self.columns.max(1)))
    }
}

/// Why a block wasn't encoded or decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CodecError {
    /// Nothing to encode, too many samples, or values that don't fill the columns.
    Shape(String),
    /// The bytes end before the block does, or say something impossible.
    Corrupt(&'static str),
}

impl std::fmt::Display for CodecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CodecError::Shape(s) => write!(f, "{s}"),
            CodecError::Corrupt(s) => write!(f, "corrupt block: {s}"),
        }
    }
}

impl std::error::Error for CodecError {}

/// Bits, most significant first.
#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    /// Bits used in the last byte (0 = it's full, or there is none).
    used: u8,
}

impl BitWriter {
    fn bit(&mut self, b: bool) {
        if self.used == 0 {
            self.bytes.push(0);
        }
        if b {
            let last = self.bytes.len() - 1;
            self.bytes[last] |= 0x80 >> self.used;
        }
        self.used = (self.used + 1) % 8;
    }

    /// The low `n` bits of `v` (n <= 64).
    fn bits(&mut self, v: u64, n: u32) {
        for i in (0..n).rev() {
            self.bit((v >> i) & 1 == 1);
        }
    }
}

struct BitReader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl BitReader<'_> {
    fn bit(&mut self) -> Result<bool, CodecError> {
        let byte = self.bytes.get(self.at / 8).ok_or(CodecError::Corrupt("ends early"))?;
        let b = byte & (0x80 >> (self.at % 8)) != 0;
        self.at += 1;
        Ok(b)
    }

    fn bits(&mut self, n: u32) -> Result<u64, CodecError> {
        let mut v = 0u64;
        for _ in 0..n {
            v = (v << 1) | u64::from(self.bit()?);
        }
        Ok(v)
    }
}

/// Sign-extends the low `n` bits of `v`.
fn signed(v: u64, n: u32) -> i64 {
    let shift = 64 - n;
    ((v << shift) as i64) >> shift
}

/// Delta-of-delta buckets: (prefix, prefix bits, value bits). The last takes any i64.
const DOD: [(u64, u32, u32); 4] = [(0b10, 2, 7), (0b110, 3, 9), (0b1110, 4, 12), (0b1111, 4, 64)];

fn put_dod(w: &mut BitWriter, dod: i64) {
    if dod == 0 {
        w.bit(false);
        return;
    }
    for (prefix, plen, n) in DOD {
        let fits = n == 64 || (-(1i64 << (n - 1))..(1i64 << (n - 1))).contains(&dod);
        if fits {
            w.bits(prefix, plen);
            w.bits(dod as u64 & if n == 64 { u64::MAX } else { (1u64 << n) - 1 }, n);
            return;
        }
    }
}

fn get_dod(r: &mut BitReader<'_>) -> Result<i64, CodecError> {
    if !r.bit()? {
        return Ok(0);
    }
    let n = if !r.bit()? {
        7
    } else if !r.bit()? {
        9
    } else if !r.bit()? {
        12
    } else {
        64
    };
    Ok(signed(r.bits(n)?, n))
}

/// XOR-codes one column's values.
fn put_floats(w: &mut BitWriter, values: impl Iterator<Item = f64>) {
    let mut prev: Option<u64> = None;
    // The window of meaningful bits the last stored value used: (leading zeros, length).
    let mut window: Option<(u32, u32)> = None;
    for v in values {
        let bits = v.to_bits();
        let Some(p) = prev else {
            w.bits(bits, 64);
            prev = Some(bits);
            continue;
        };
        prev = Some(bits);
        let x = bits ^ p;
        if x == 0 {
            w.bit(false);
            continue;
        }
        w.bit(true);
        let lead = x.leading_zeros().min(31);
        let trail = x.trailing_zeros();
        if let Some((wl, wn)) = window
            && lead >= wl
            && trail >= 64 - wl - wn
        {
            w.bit(false);
            w.bits(x >> (64 - wl - wn), wn);
            continue;
        }
        let n = 64 - lead - trail;
        w.bit(true);
        w.bits(u64::from(lead), 5);
        // 64 meaningful bits is stored as 0: 6 bits hold 0..63.
        w.bits(u64::from(n % 64), 6);
        w.bits(x >> trail, n);
        window = Some((lead, n));
    }
}

fn get_floats(r: &mut BitReader<'_>, count: usize, out: &mut [f64], stride: usize, column: usize) -> Result<(), CodecError> {
    let mut prev = 0u64;
    let mut window = (0u32, 0u32);
    for i in 0..count {
        let bits = if i == 0 {
            r.bits(64)?
        } else if !r.bit()? {
            prev
        } else {
            if r.bit()? {
                let lead = r.bits(5)? as u32;
                let n = match r.bits(6)? as u32 {
                    0 => 64,
                    n => n,
                };
                if lead + n > 64 {
                    return Err(CodecError::Corrupt("window past 64 bits"));
                }
                window = (lead, n);
            } else if window.1 == 0 {
                return Err(CodecError::Corrupt("reuses a window before one was set"));
            }
            let (lead, n) = window;
            prev ^ (r.bits(n)? << (64 - lead - n))
        };
        prev = bits;
        out[i * stride + column] = f64::from_bits(bits);
    }
    Ok(())
}

/// Encodes one block's payload. `values` has `columns` values per timestamp; timestamps must
/// strictly increase.
pub fn encode(metric: &str, columns: usize, times: &[i64], values: &[f64]) -> Result<Vec<u8>, CodecError> {
    let n = times.len();
    if n == 0 || n > BLOCK_SAMPLES {
        return Err(CodecError::Shape(format!("a block holds 1 to {BLOCK_SAMPLES} samples, not {n}")));
    }
    if columns == 0 || columns > 8 || values.len() != n * columns {
        return Err(CodecError::Shape(format!("{} values don't fill {n} samples of {columns} columns", values.len())));
    }
    if metric.is_empty() || metric.len() > MAX_METRIC {
        return Err(CodecError::Shape(format!("a metric name is 1 to {MAX_METRIC} bytes")));
    }
    if times.windows(2).any(|w| w[1] <= w[0]) {
        return Err(CodecError::Shape("timestamps must strictly increase".into()));
    }
    let mut out = Vec::with_capacity(16 + metric.len() + n * columns);
    out.push(metric.len() as u8);
    out.extend_from_slice(metric.as_bytes());
    out.push(columns as u8);
    out.extend_from_slice(&(n as u16).to_le_bytes());
    let mut w = BitWriter::default();
    w.bits(times[0] as u64, 64);
    let mut delta = 0i64;
    for pair in times.windows(2) {
        let d = pair[1] - pair[0];
        put_dod(&mut w, d - delta);
        delta = d;
    }
    for c in 0..columns {
        put_floats(&mut w, values.iter().skip(c).step_by(columns).copied());
    }
    out.extend_from_slice(&w.bytes);
    Ok(out)
}

/// The metric a payload is for, read without decoding its samples.
pub fn metric_of(payload: &[u8]) -> Option<&str> {
    let len = usize::from(*payload.first()?);
    std::str::from_utf8(payload.get(1..1 + len)?).ok()
}

/// A payload's metric, sample count and first timestamp, read without decoding the rest.
pub fn header(payload: &[u8]) -> Option<(&str, usize, i64)> {
    let metric = metric_of(payload)?;
    let rest = payload.get(1 + metric.len()..)?;
    let n = usize::from(u16::from_le_bytes(rest.get(1..3)?.try_into().ok()?));
    // The bit stream starts with the first timestamp, 64 bits, most significant first.
    let first = i64::from_be_bytes(rest.get(3..11)?.try_into().ok()?);
    Some((metric, n, first))
}

/// Decodes a payload [`encode`] wrote.
pub fn decode(payload: &[u8]) -> Result<Block, CodecError> {
    let short = CodecError::Corrupt("header ends early");
    let mlen = usize::from(*payload.first().ok_or(short.clone())?);
    let metric = payload.get(1..1 + mlen).ok_or(short.clone())?;
    let metric = std::str::from_utf8(metric).map_err(|_| CodecError::Corrupt("metric isn't UTF-8"))?.to_owned();
    let rest = payload.get(1 + mlen..).ok_or(short.clone())?;
    let (&columns, rest) = rest.split_first().ok_or(short.clone())?;
    let n = u16::from_le_bytes(rest.get(..2).ok_or(short)?.try_into().map_err(|_| CodecError::Corrupt("count"))?) as usize;
    let columns = usize::from(columns);
    if n == 0 || n > BLOCK_SAMPLES || columns == 0 || columns > 8 {
        return Err(CodecError::Corrupt("impossible sample or column count"));
    }
    let mut r = BitReader { bytes: &rest[2..], at: 0 };
    let mut times = Vec::with_capacity(n);
    times.push(r.bits(64)? as i64);
    let mut delta = 0i64;
    for i in 1..n {
        delta = delta.wrapping_add(get_dod(&mut r)?);
        times.push(times[i - 1].wrapping_add(delta));
    }
    let mut values = vec![0.0; n * columns];
    for c in 0..columns {
        get_floats(&mut r, n, &mut values, columns, c)?;
    }
    Ok(Block { metric, columns, times, values })
}

const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

/// CRC-32 (IEEE, as zlib's).
pub fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |c, &b| CRC_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8))
}

/// `payload` framed for a file.
pub fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAME_HEADER + payload.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc32(payload).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// The payloads of every whole, intact frame at the start of `bytes`, and how many bytes they
/// span: whatever follows (a torn write, a writer's frame half on disk) is not a frame.
pub fn scan(bytes: &[u8]) -> (Vec<&[u8]>, usize) {
    let mut at = 0;
    let mut payloads = Vec::new();
    while let Some(header) = bytes.get(at..at + FRAME_HEADER) {
        if header[..4] != MAGIC {
            break;
        }
        let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
        let crc = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
        let Some(payload) = bytes.get(at + FRAME_HEADER..at + FRAME_HEADER + len) else { break };
        if crc32(payload) != crc {
            break;
        }
        payloads.push(payload);
        at += FRAME_HEADER + len;
    }
    (payloads, at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(columns: usize, times: &[i64], values: &[f64]) -> usize {
        let bytes = encode("cpu.pct", columns, times, values).expect("encode");
        assert_eq!(metric_of(&bytes), Some("cpu.pct"));
        let b = decode(&bytes).expect("decode");
        assert_eq!((b.metric.as_str(), b.columns, b.times.as_slice()), ("cpu.pct", columns, times));
        let same = b.values.iter().zip(values).all(|(a, e)| a.to_bits() == e.to_bits());
        assert!(same, "{:?} != {values:?}", b.values);
        bytes.len()
    }

    #[test]
    fn steady_series_cost_about_a_bit_a_sample() {
        let t0 = 1_764_000_000_000;
        let times: Vec<i64> = (0..120).map(|i| t0 + i * 1000).collect();
        let size = round_trip(1, &times, &[60.0; 120]);
        // 13 header bytes, 16 for the first time and value, then 2 bits a sample.
        assert!(size <= 13 + 16 + 30 + 2, "{size}");
    }

    #[test]
    fn every_bucket_and_odd_value_round_trips() {
        let t0 = 1_764_000_000_000;
        let deltas = [1000, 1000, 1003, 997, 1100, 900, 1500, 4000, 60_000, 1, 1_000_000_000_000, 1000];
        let mut times = vec![t0];
        for d in deltas {
            times.push(times.last().copied().unwrap_or(0) + d);
        }
        let mut values = vec![0.0, -0.0, 1.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, f64::MIN_POSITIVE, f64::MAX, 3.25, 3.25];
        values.extend([1e-300, 42.0, 41.999]);
        round_trip(1, &times, &values);
        // Five columns, as a rollup: each its own stream.
        let rolled: Vec<f64> = (0..times.len()).flat_map(|i| [i as f64, 2.0 * i as f64, 0.5, 100.0 - i as f64, 10.0]).collect();
        round_trip(5, &times, &rolled);
        // A random walk exercises the window reuse and reset.
        let mut x = 0x1234_5678_u64;
        let walk: Vec<f64> = (0..120)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x % 10_000) as f64 / 7.0
            })
            .collect();
        round_trip(1, &(0..120).map(|i| t0 + i * 1000).collect::<Vec<_>>(), &walk);
    }

    #[test]
    fn bad_shapes_are_refused() {
        assert!(matches!(encode("m", 1, &[], &[]), Err(CodecError::Shape(_))));
        assert!(matches!(encode("m", 1, &[1, 1], &[1.0, 2.0]), Err(CodecError::Shape(_))));
        assert!(matches!(encode("m", 2, &[1], &[1.0]), Err(CodecError::Shape(_))));
        assert!(matches!(encode("", 1, &[1], &[1.0]), Err(CodecError::Shape(_))));
        let times: Vec<i64> = (0..121).collect();
        assert!(matches!(encode("m", 1, &times, &[0.0; 121]), Err(CodecError::Shape(_))));
        let ok = encode("m", 1, &[1, 2, 3], &[1.0, 2.0, 3.0]).expect("encode");
        assert!(decode(&ok[..ok.len() - 1]).is_err(), "truncated");
        assert!(decode(&[]).is_err());
    }

    #[test]
    fn the_header_reads_without_decoding() {
        let t0 = 1_764_000_000_123;
        let times: Vec<i64> = (0..50).map(|i| t0 + i * 1000).collect();
        let payload = encode("cpu.pct", 1, &times, &vec![1.5; 50]).expect("encode");
        assert_eq!(header(&payload), Some(("cpu.pct", 50, t0)));
        assert_eq!(header(&payload[..5]), None);
        assert_eq!(header(&[]), None);
    }

    #[test]
    fn crc_matches_zlib() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn scan_stops_at_a_torn_tail() {
        let a = frame(b"first");
        let b = frame(b"second");
        let mut file = [a.clone(), b.clone()].concat();
        let (p, len) = scan(&file);
        assert_eq!((p, len), (vec![&b"first"[..], b"second"], file.len()));
        // A frame half written: its header, part of its payload.
        let c = frame(b"third, torn");
        file.extend_from_slice(&c[..c.len() - 3]);
        let (p, len) = scan(&file);
        assert_eq!((p.len(), len), (2, a.len() + b.len()));
        // A whole frame with a flipped byte, then garbage.
        let mut bad = [a.clone(), b.clone()].concat();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        assert_eq!(scan(&bad).1, a.len());
        assert_eq!(scan(b"garbage that is long enough").1, 0);
    }
}
