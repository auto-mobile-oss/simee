//! Jetpack DataStore preferences files (`files/datastore/<name>.preferences_pb`): one
//! `PreferenceMap` protobuf, read and written with no schema compiler.
//!
//! ```text
//! message PreferenceMap { map<string, Value> preferences = 1; }
//! message Value {
//!   oneof valueName {
//!     bool boolean = 1; float float = 2; int32 integer = 3; int64 long = 4;
//!     string string = 5; StringSet string_set = 6; double double = 7; bytes bytes = 8;
//!   }
//! }
//! message StringSet { repeated string strings = 1; }
//! ```
//!
//! A `Value` with none of them set reads as `unsupported` (`native: "unset"`) and is written back
//! as it was. Fields a newer DataStore adds are skipped on read; a write keeps only the map.

use std::collections::BTreeSet;

use crate::prefs::{Entries, PrefValue};

const VARINT: u8 = 0;
const FIXED64: u8 = 1;
const LEN: u8 = 2;
const FIXED32: u8 = 5;

/// A protobuf reader over one message's bytes.
struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Self {
        Reader { b, at: 0 }
    }

    fn done(&self) -> bool {
        self.at >= self.b.len()
    }

    fn varint(&mut self) -> Result<u64, String> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *self.b.get(self.at).ok_or("a varint runs past the end")?;
            self.at += 1;
            v |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err("a varint longer than 10 bytes".into())
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.at.checked_add(n).filter(|e| *e <= self.b.len()).ok_or("a field runs past the end")?;
        let out = &self.b[self.at..end];
        self.at = end;
        Ok(out)
    }

    /// The next field's number and wire type.
    fn tag(&mut self) -> Result<(u64, u8), String> {
        let tag = self.varint()?;
        Ok((tag >> 3, (tag & 7) as u8))
    }

    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let n = usize::try_from(self.varint()?).map_err(|_| "a length past this host's memory")?;
        self.take(n)
    }

    fn skip(&mut self, wire: u8) -> Result<(), String> {
        match wire {
            VARINT => self.varint().map(|_| ()),
            FIXED64 => self.take(8).map(|_| ()),
            LEN => self.bytes().map(|_| ()),
            FIXED32 => self.take(4).map(|_| ()),
            other => Err(format!("wire type {other}, which no DataStore field uses")),
        }
    }
}

fn string(b: &[u8], what: &str) -> Result<String, String> {
    String::from_utf8(b.to_vec()).map_err(|_| format!("{what} isn't UTF-8"))
}

/// Every key of a DataStore preferences file. An empty file is an empty map, as protobuf has it.
pub fn parse(bytes: &[u8]) -> Result<Entries, String> {
    let mut r = Reader::new(bytes);
    let mut entries = Entries::new();
    while !r.done() {
        let (field, wire) = r.tag()?;
        if field != 1 || wire != LEN {
            r.skip(wire)?;
            continue;
        }
        let mut entry = Reader::new(r.bytes()?);
        let (mut key, mut value) = (String::new(), None);
        while !entry.done() {
            match entry.tag()? {
                (1, LEN) => key = string(entry.bytes()?, "a key")?,
                (2, LEN) => value = Some(entry.bytes()?),
                (_, wire) => entry.skip(wire)?,
            }
        }
        // A map entry with no value has the default (an empty Value), as protobuf reads it.
        let value = read_value(value.unwrap_or_default()).map_err(|e| format!("`{key}`: {e}"))?;
        entries.insert(key, value);
    }
    Ok(entries)
}

/// One `Value`: the last of its oneof's fields wins, as protobuf has it.
fn read_value(b: &[u8]) -> Result<PrefValue, String> {
    let mut r = Reader::new(b);
    let mut out = PrefValue::Unsupported { native: "unset".into(), raw: String::new() };
    while !r.done() {
        let (field, wire) = r.tag()?;
        let want = |w: u8| if wire == w { Ok(()) } else { Err(format!("field {field} has wire type {wire}, not {w}")) };
        out = match field {
            1 => {
                want(VARINT)?;
                PrefValue::Bool(r.varint()? != 0)
            }
            2 => {
                want(FIXED32)?;
                PrefValue::Float(f32::from_le_bytes(r.take(4)?.try_into().map_err(|_| "a short float")?))
            }
            // int32 is sign-extended to 64 bits on the wire; the low 32 are the value.
            3 => {
                want(VARINT)?;
                PrefValue::Int(r.varint()? as u32 as i32)
            }
            4 => {
                want(VARINT)?;
                PrefValue::Long(r.varint()? as i64)
            }
            5 => {
                want(LEN)?;
                PrefValue::String(string(r.bytes()?, "a string")?)
            }
            6 => {
                want(LEN)?;
                let mut set = BTreeSet::new();
                let mut s = Reader::new(r.bytes()?);
                while !s.done() {
                    match s.tag()? {
                        (1, LEN) => {
                            set.insert(string(s.bytes()?, "a set's string")?);
                        }
                        (_, wire) => s.skip(wire)?,
                    }
                }
                PrefValue::StringSet(set)
            }
            7 => {
                want(FIXED64)?;
                PrefValue::Double(f64::from_le_bytes(r.take(8)?.try_into().map_err(|_| "a short double")?))
            }
            8 => {
                want(LEN)?;
                PrefValue::Data(r.bytes()?.to_vec())
            }
            _ => {
                r.skip(wire)?;
                continue;
            }
        };
    }
    Ok(out)
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_tag(out: &mut Vec<u8>, field: u64, wire: u8) {
    put_varint(out, (field << 3) | u64::from(wire));
}

fn put_bytes(out: &mut Vec<u8>, field: u64, b: &[u8]) {
    put_tag(out, field, LEN);
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

/// The file DataStore writes for `entries`, keys in order. Refuses a type DataStore can't hold.
pub fn write(entries: &Entries) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for (key, value) in entries {
        let mut v = Vec::new();
        match value {
            PrefValue::Bool(b) => {
                put_tag(&mut v, 1, VARINT);
                put_varint(&mut v, u64::from(*b));
            }
            PrefValue::Float(f) => {
                put_tag(&mut v, 2, FIXED32);
                v.extend_from_slice(&f.to_le_bytes());
            }
            PrefValue::Int(n) => {
                put_tag(&mut v, 3, VARINT);
                put_varint(&mut v, i64::from(*n) as u64);
            }
            PrefValue::Long(n) => {
                put_tag(&mut v, 4, VARINT);
                put_varint(&mut v, *n as u64);
            }
            PrefValue::String(s) => put_bytes(&mut v, 5, s.as_bytes()),
            PrefValue::StringSet(set) => {
                let mut inner = Vec::new();
                for s in set {
                    put_bytes(&mut inner, 1, s.as_bytes());
                }
                put_bytes(&mut v, 6, &inner);
            }
            PrefValue::Double(f) => {
                put_tag(&mut v, 7, FIXED64);
                v.extend_from_slice(&f.to_le_bytes());
            }
            PrefValue::Data(b) => put_bytes(&mut v, 8, b),
            PrefValue::Unsupported { native, .. } if native == "unset" => {}
            other => return Err(format!("`{key}`: a DataStore preferences file can't hold a `{}`", other.ty().as_str())),
        }
        let mut entry = Vec::new();
        put_bytes(&mut entry, 1, key.as_bytes());
        put_bytes(&mut entry, 2, &v);
        put_bytes(&mut out, 1, &entry);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `{"flag": true, "n": -1}` as protobuf's encoding has it (the int32 sign-extended to ten
    /// bytes, one map entry per key), then an empty entry: key "" and an unset value.
    const PROTOC: &[u8] = &[
        0x0a, 0x0a, 0x0a, 0x04, b'f', b'l', b'a', b'g', 0x12, 0x02, 0x08, 0x01, //
        0x0a, 0x10, 0x0a, 0x01, b'n', 0x12, 0x0b, 0x18, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01, 0x0a, 0x00,
    ];

    #[test]
    fn what_protobuf_wrote_reads_back_typed() {
        let e = parse(PROTOC).expect("parse");
        assert_eq!(e["flag"], PrefValue::Bool(true));
        assert_eq!(e["n"], PrefValue::Int(-1));
        assert_eq!(e[""], PrefValue::Unsupported { native: "unset".into(), raw: String::new() });
        let mut two = e.clone();
        two.remove("");
        assert_eq!(write(&two).expect("write"), PROTOC[..PROTOC.len() - 2], "byte for byte, keys in order");
        assert_eq!(parse(b""), Ok(Entries::new()));
    }

    #[test]
    fn every_type_round_trips() {
        let mut e = Entries::new();
        e.insert("b".into(), PrefValue::Bool(false));
        e.insert("f".into(), PrefValue::Float(0.1));
        e.insert("i".into(), PrefValue::Int(i32::MIN));
        e.insert("l".into(), PrefValue::Long(i64::MAX));
        e.insert("s".into(), PrefValue::String("héllo".into()));
        e.insert("set".into(), PrefValue::StringSet(["x".to_owned(), String::new()].into()));
        e.insert("empty set".into(), PrefValue::StringSet(BTreeSet::new()));
        e.insert("d".into(), PrefValue::Double(-2.5e300));
        e.insert("data".into(), PrefValue::Data(vec![0, 1, 255]));
        e.insert("unset".into(), PrefValue::Unsupported { native: "unset".into(), raw: String::new() });
        assert_eq!(parse(&write(&e).expect("write")), Ok(e));
    }

    #[test]
    fn unknown_fields_are_skipped_and_broken_files_refused() {
        // A field 9 (varint) in a Value and a field 2 (fixed64) at the top level.
        let mut b = Vec::new();
        put_tag(&mut b, 2, FIXED64);
        b.extend_from_slice(&[0; 8]);
        let mut v = Vec::new();
        put_tag(&mut v, 9, VARINT);
        put_varint(&mut v, 7);
        put_tag(&mut v, 4, VARINT);
        put_varint(&mut v, 42);
        let mut entry = Vec::new();
        put_bytes(&mut entry, 1, b"k");
        put_bytes(&mut entry, 2, &v);
        put_bytes(&mut b, 1, &entry);
        assert_eq!(parse(&b).expect("parse")["k"], PrefValue::Long(42));
        assert!(parse(&[0x0a, 0x05, 0x0a]).expect_err("short").contains("past the end"));
        assert!(parse(&[0x0a, 0x04, 0x12, 0x02, 0x10, 0x01]).expect_err("float as varint").contains("wire type 0, not 5"));
        assert!(parse(&[0x0b]).expect_err("group").contains("wire type 3"));
        let mut bad = Entries::new();
        bad.insert("x".into(), PrefValue::Unsupported { native: "integer".into(), raw: "1".into() });
        assert!(write(&bad).expect_err("unsupported").contains("can't hold a `unsupported`"));
    }
}
