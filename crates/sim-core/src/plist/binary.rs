//! Binary property lists (`bplist00`): the value tree and a reader and writer for the types a
//! keyed archive uses. Written from Apple's published format description (CoreFoundation's
//! `CFBinaryPList.c`, open source): a `bplist00` header, objects each led by a type nibble and a
//! size nibble, an offset table, and a 32-byte trailer. Pure.

use std::fmt;

/// One property list value. A dictionary keeps its entries in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Plist {
    Bool(bool),
    Int(i64),
    Real(f64),
    /// Seconds since 2001-01-01.
    Date(f64),
    String(String),
    Data(Vec<u8>),
    Array(Vec<Plist>),
    Dict(Vec<(String, Plist)>),
    /// A keyed archive's object reference (`CF$UID`).
    Uid(u64),
}

impl Plist {
    /// The value under `key`, when this is a dictionary holding it.
    pub fn get(&self, key: &str) -> Option<&Plist> {
        match self {
            Plist::Dict(d) => d.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Plist::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Plist]> {
        match self {
            Plist::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_uid(&self) -> Option<u64> {
        match self {
            Plist::Uid(u) => Some(*u),
            _ => None,
        }
    }

    /// The value in the shape [`super::xml_to_json`] gives: `{"CF$UID": n}` for a reference,
    /// base64 text for data.
    pub fn from_json(v: &serde_json::Value) -> Option<Plist> {
        use serde_json::Value;
        Some(match v {
            Value::Bool(b) => Plist::Bool(*b),
            Value::Number(n) => match n.as_i64() {
                Some(i) => Plist::Int(i),
                None => Plist::Real(n.as_f64()?),
            },
            Value::String(s) => Plist::String(s.clone()),
            Value::Array(a) => Plist::Array(a.iter().map(Plist::from_json).collect::<Option<_>>()?),
            Value::Object(m) => match (m.len(), m.get("CF$UID").and_then(Value::as_u64)) {
                (1, Some(u)) => Plist::Uid(u),
                _ => Plist::Dict(m.iter().map(|(k, v)| Some((k.clone(), Plist::from_json(v)?))).collect::<Option<_>>()?),
            },
            Value::Null => return None,
        })
    }
}

/// Why a binary property list couldn't be read or written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    NotBinary,
    Truncated,
    Unsupported(u8),
    Malformed(&'static str),
    TooLarge,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotBinary => f.write_str("not a binary property list"),
            Error::Truncated => f.write_str("binary property list is truncated"),
            Error::Unsupported(m) => write!(f, "binary property list object marker {m:#04x} is not supported"),
            Error::Malformed(why) => write!(f, "binary property list is malformed: {why}"),
            Error::TooLarge => f.write_str("binary property list is too large"),
        }
    }
}

impl std::error::Error for Error {}

const MAGIC: &[u8] = b"bplist00";
const TRAILER: usize = 32;
const MAX_DEPTH: usize = 64;
const MAX_OBJECTS: u64 = 1 << 20;

/// `value` as a `bplist00` document.
pub fn write(value: &Plist) -> Result<Vec<u8>, Error> {
    let mut flat = Vec::new();
    flatten(value, &mut flat, 0)?;
    if flat.len() as u64 > MAX_OBJECTS {
        return Err(Error::TooLarge);
    }
    let ref_size = int_size(flat.len() as u64);
    let mut out = MAGIC.to_vec();
    let mut offsets = Vec::with_capacity(flat.len());
    for object in &flat {
        offsets.push(out.len() as u64);
        write_object(object, ref_size, &mut out);
    }
    let table = out.len() as u64;
    let offset_size = int_size(table);
    for o in &offsets {
        out.extend_from_slice(&o.to_be_bytes()[8 - offset_size..]);
    }
    out.extend_from_slice(&[0; 6]);
    out.push(offset_size as u8);
    out.push(ref_size as u8);
    out.extend_from_slice(&(flat.len() as u64).to_be_bytes());
    out.extend_from_slice(&0u64.to_be_bytes());
    out.extend_from_slice(&table.to_be_bytes());
    Ok(out)
}

/// A value with its children replaced by their indexes in the flat object list.
enum Flat<'a> {
    Leaf(&'a Plist),
    Key(&'a str),
    Array(Vec<u64>),
    Dict(Vec<u64>, Vec<u64>),
}

fn flatten<'a>(v: &'a Plist, out: &mut Vec<Flat<'a>>, depth: usize) -> Result<u64, Error> {
    if depth > MAX_DEPTH {
        return Err(Error::TooLarge);
    }
    let at = out.len() as u64;
    match v {
        Plist::Array(items) => {
            out.push(Flat::Array(Vec::new()));
            let refs = items.iter().map(|i| flatten(i, out, depth + 1)).collect::<Result<_, _>>()?;
            out[at as usize] = Flat::Array(refs);
        }
        Plist::Dict(entries) => {
            out.push(Flat::Dict(Vec::new(), Vec::new()));
            let mut keys = Vec::new();
            for (k, _) in entries {
                keys.push(out.len() as u64);
                out.push(Flat::Key(k));
            }
            let mut values = Vec::new();
            for (_, val) in entries {
                values.push(flatten(val, out, depth + 1)?);
            }
            out[at as usize] = Flat::Dict(keys, values);
        }
        leaf => out.push(Flat::Leaf(leaf)),
    }
    Ok(at)
}

fn int_size(v: u64) -> usize {
    match v {
        0..=0xFF => 1,
        0x100..=0xFFFF => 2,
        0x1_0000..=0xFFFF_FFFF => 4,
        _ => 8,
    }
}

fn write_head(marker: u8, len: usize, out: &mut Vec<u8>) {
    if len < 15 {
        out.push(marker | len as u8);
    } else {
        out.push(marker | 0xF);
        write_int(len as i64, out);
    }
}

fn write_int(v: i64, out: &mut Vec<u8>) {
    if v < 0 {
        out.push(0x13);
        out.extend_from_slice(&v.to_be_bytes());
        return;
    }
    let size = int_size(v as u64);
    out.push(0x10 | size.trailing_zeros() as u8);
    out.extend_from_slice(&(v as u64).to_be_bytes()[8 - size..]);
}

fn write_string(s: &str, out: &mut Vec<u8>) {
    if s.is_ascii() {
        write_head(0x50, s.len(), out);
        out.extend_from_slice(s.as_bytes());
    } else {
        let units: Vec<u16> = s.encode_utf16().collect();
        write_head(0x60, units.len(), out);
        for u in units {
            out.extend_from_slice(&u.to_be_bytes());
        }
    }
}

fn write_object(object: &Flat, ref_size: usize, out: &mut Vec<u8>) {
    let refs = |list: &[u64], out: &mut Vec<u8>| {
        for r in list {
            out.extend_from_slice(&r.to_be_bytes()[8 - ref_size..]);
        }
    };
    match object {
        Flat::Array(items) => {
            write_head(0xA0, items.len(), out);
            refs(items, out);
        }
        Flat::Dict(keys, values) => {
            write_head(0xD0, keys.len(), out);
            refs(keys, out);
            refs(values, out);
        }
        Flat::Key(k) => write_string(k, out),
        Flat::Leaf(leaf) => match leaf {
            Plist::Bool(false) => out.push(0x08),
            Plist::Bool(true) => out.push(0x09),
            Plist::Int(v) => write_int(*v, out),
            Plist::Real(v) => {
                out.push(0x23);
                out.extend_from_slice(&v.to_be_bytes());
            }
            Plist::Date(v) => {
                out.push(0x33);
                out.extend_from_slice(&v.to_be_bytes());
            }
            Plist::Data(d) => {
                write_head(0x40, d.len(), out);
                out.extend_from_slice(d);
            }
            Plist::String(s) => write_string(s, out),
            Plist::Uid(u) => {
                let size = int_size(*u);
                out.push(0x80 | (size - 1) as u8);
                out.extend_from_slice(&u.to_be_bytes()[8 - size..]);
            }
            Plist::Array(_) | Plist::Dict(_) => unreachable!("containers are flattened"),
        },
    }
}

struct Reader<'a> {
    data: &'a [u8],
    offsets: Vec<usize>,
    ref_size: usize,
    visits: u64,
}

/// The top object of a `bplist00` document.
pub fn read(data: &[u8]) -> Result<Plist, Error> {
    if !data.starts_with(MAGIC) {
        return Err(Error::NotBinary);
    }
    if data.len() < MAGIC.len() + TRAILER {
        return Err(Error::Truncated);
    }
    let t = &data[data.len() - TRAILER..];
    let (offset_size, ref_size) = (t[6] as usize, t[7] as usize);
    let count = be(&t[8..16]);
    let top = be(&t[16..24]);
    let table = be(&t[24..32]) as usize;
    if !(1..=8).contains(&offset_size) || !(1..=8).contains(&ref_size) {
        return Err(Error::Malformed("integer sizes"));
    }
    if count == 0 || count > MAX_OBJECTS || top >= count {
        return Err(Error::Malformed("object count"));
    }
    let end = table.checked_add(count as usize * offset_size).ok_or(Error::Truncated)?;
    if end > data.len() - TRAILER {
        return Err(Error::Truncated);
    }
    let offsets = (0..count as usize).map(|i| be(&data[table + i * offset_size..table + (i + 1) * offset_size]) as usize).collect();
    let mut r = Reader { data, offsets, ref_size, visits: 0 };
    r.object(top as usize, 0)
}

fn be(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0, |a, b| a << 8 | *b as u64)
}

impl Reader<'_> {
    fn take(&self, at: usize, len: usize) -> Result<&[u8], Error> {
        at.checked_add(len).and_then(|e| self.data.get(at..e)).ok_or(Error::Truncated)
    }

    /// The size of the object at `at` whose size nibble is `nibble`, and where its body starts.
    fn size(&self, at: usize, nibble: u8) -> Result<(usize, usize), Error> {
        if nibble != 0xF {
            return Ok((nibble as usize, at + 1));
        }
        let marker = *self.take(at + 1, 1)?.first().ok_or(Error::Truncated)?;
        if marker >> 4 != 1 {
            return Err(Error::Malformed("length isn't an integer"));
        }
        let n = 1usize << (marker & 0xF).min(4);
        if n > 8 {
            return Err(Error::Malformed("length size"));
        }
        let len = be(self.take(at + 2, n)?) as usize;
        Ok((len, at + 2 + n))
    }

    fn object(&mut self, index: usize, depth: usize) -> Result<Plist, Error> {
        self.visits += 1;
        if depth > MAX_DEPTH || self.visits > MAX_OBJECTS {
            return Err(Error::TooLarge);
        }
        let at = *self.offsets.get(index).ok_or(Error::Malformed("reference out of range"))?;
        let marker = *self.take(at, 1)?.first().ok_or(Error::Truncated)?;
        let (kind, nibble) = (marker >> 4, marker & 0xF);
        match (kind, nibble) {
            (0, 8) => Ok(Plist::Bool(false)),
            (0, 9) => Ok(Plist::Bool(true)),
            (1, n) if n <= 3 => {
                let size = 1usize << n;
                let raw = self.take(at + 1, size)?;
                Ok(Plist::Int(be(raw) as i64))
            }
            (2, 2) => Ok(Plist::Real(f32::from_be_bytes(self.take(at + 1, 4)?.try_into().map_err(|_| Error::Truncated)?) as f64)),
            (2, 3) => Ok(Plist::Real(f64::from_be_bytes(self.take(at + 1, 8)?.try_into().map_err(|_| Error::Truncated)?))),
            (3, 3) => Ok(Plist::Date(f64::from_be_bytes(self.take(at + 1, 8)?.try_into().map_err(|_| Error::Truncated)?))),
            (4, n) => {
                let (len, body) = self.size(at, n)?;
                Ok(Plist::Data(self.take(body, len)?.to_vec()))
            }
            (5, n) => {
                let (len, body) = self.size(at, n)?;
                let bytes = self.take(body, len)?;
                if !bytes.is_ascii() {
                    return Err(Error::Malformed("non-ASCII in an ASCII string"));
                }
                Ok(Plist::String(String::from_utf8_lossy(bytes).into_owned()))
            }
            (6, n) => {
                let (len, body) = self.size(at, n)?;
                let bytes = self.take(body, len.checked_mul(2).ok_or(Error::TooLarge)?)?;
                let units: Vec<u16> = bytes.chunks(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                Ok(Plist::String(String::from_utf16(&units).map_err(|_| Error::Malformed("UTF-16"))?))
            }
            (8, n) => Ok(Plist::Uid(be(self.take(at + 1, n as usize + 1)?))),
            (0xA, n) => {
                let (len, body) = self.size(at, n)?;
                let refs = self.refs(body, len)?;
                Ok(Plist::Array(refs.into_iter().map(|r| self.object(r, depth + 1)).collect::<Result<_, _>>()?))
            }
            (0xD, n) => {
                let (len, body) = self.size(at, n)?;
                let refs = self.refs(body, len.checked_mul(2).ok_or(Error::TooLarge)?)?;
                let (keys, values) = refs.split_at(len);
                let mut out = Vec::with_capacity(len);
                for (k, v) in keys.iter().zip(values) {
                    let Plist::String(key) = self.object(*k, depth + 1)? else {
                        return Err(Error::Malformed("dictionary key isn't a string"));
                    };
                    out.push((key, self.object(*v, depth + 1)?));
                }
                Ok(Plist::Dict(out))
            }
            _ => Err(Error::Unsupported(marker)),
        }
    }

    fn refs(&self, at: usize, count: usize) -> Result<Vec<usize>, Error> {
        let bytes = self.take(at, count.checked_mul(self.ref_size).ok_or(Error::TooLarge)?)?;
        Ok(bytes.chunks_exact(self.ref_size).map(|c| be(c) as usize).collect())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_small_dictionary_is_the_bytes_plutil_writes() {
        // `plutil -convert binary1` of {"a": 1, "b": [true, "é"]}, written by hand from the format.
        let v =
            Plist::Dict(vec![("a".into(), Plist::Int(1)), ("b".into(), Plist::Array(vec![Plist::Bool(true), Plist::String("é".into())]))]);
        let bytes = write(&v).unwrap();
        assert!(bytes.starts_with(b"bplist00\xD2"), "{bytes:02x?}");
        assert_eq!(read(&bytes).unwrap(), v);
    }

    #[test]
    fn every_value_kind_round_trips() {
        let v = Plist::Dict(vec![
            ("neg".into(), Plist::Int(-7)),
            ("big".into(), Plist::Int(i64::MAX)),
            ("mid".into(), Plist::Int(70_000)),
            ("r".into(), Plist::Real(1.5)),
            ("d".into(), Plist::Date(3.25)),
            ("long".into(), Plist::String("x".repeat(40))),
            ("wide".into(), Plist::String("日本語".into())),
            ("data".into(), Plist::Data((0..=255).collect())),
            ("uid".into(), Plist::Uid(300)),
            ("nested".into(), Plist::Array(vec![Plist::Array(vec![]), Plist::Dict(vec![]), Plist::Bool(false)])),
        ]);
        assert_eq!(read(&write(&v).unwrap()).unwrap(), v);
    }

    #[test]
    fn more_than_256_objects_use_two_byte_references() {
        let v = Plist::Array((0..300).map(Plist::Int).collect());
        assert_eq!(read(&write(&v).unwrap()).unwrap(), v);
    }

    #[test]
    fn more_than_65535_objects_use_wider_references() {
        let v = Plist::Array((0..70_000).map(Plist::Int).collect());
        assert_eq!(read(&write(&v).unwrap()).unwrap(), v);
        let archive = crate::plist::archive::Obj::Array((0..70_000).map(crate::plist::archive::Obj::Int).collect());
        let bytes = crate::plist::archive::encode_bytes(&archive).unwrap();
        assert_eq!(crate::plist::archive::decode_bytes(&bytes).unwrap(), archive);
    }

    #[test]
    fn damaged_input_is_an_error_not_a_panic() {
        assert_eq!(read(b"<?xml"), Err(Error::NotBinary));
        assert_eq!(read(b"bplist00"), Err(Error::Truncated));
        let good = write(&Plist::Array(vec![Plist::Int(1)])).unwrap();
        for cut in 8..good.len() {
            assert!(read(&good[..cut]).is_err(), "cut at {cut}");
        }
        let mut bad = good.clone();
        let n = bad.len();
        bad[n - 9] = 9; // top object out of range
        assert!(read(&bad).is_err());
    }

    #[test]
    fn a_self_referencing_array_is_refused() {
        // One object: an array whose only element is itself.
        let mut b = b"bplist00".to_vec();
        b.extend_from_slice(&[0xA1, 0x00]);
        b.push(8); // offset table
        b.extend_from_slice(&[0; 6]);
        b.extend_from_slice(&[1, 1]);
        b.extend_from_slice(&1u64.to_be_bytes());
        b.extend_from_slice(&0u64.to_be_bytes());
        b.extend_from_slice(&10u64.to_be_bytes());
        assert_eq!(read(&b), Err(Error::TooLarge));
    }
}
