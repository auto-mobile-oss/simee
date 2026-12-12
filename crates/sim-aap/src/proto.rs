//! The protobuf subset the projection messages use: varints and length-delimited fields, written
//! and read by hand (the messages are a few fields each; no code generator or runtime needed).

use crate::{Error, protocol};

/// Builds one message's bytes, field by field.
#[derive(Default, Debug, Clone)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.buf.push((v as u8 & 0x7f) | 0x80);
            v >>= 7;
        }
        self.buf.push(v as u8);
    }

    fn tag(&mut self, field: u32, wire: u8) {
        self.varint(u64::from(field) << 3 | u64::from(wire));
    }

    /// A varint field (`uint32`, `int32` non-negative, enums).
    pub fn uint(&mut self, field: u32, v: u64) -> &mut Self {
        self.tag(field, 0);
        self.varint(v);
        self
    }

    /// An `int64` field: negative values take ten bytes, as protobuf writes them.
    pub fn int(&mut self, field: u32, v: i64) -> &mut Self {
        self.uint(field, v as u64)
    }

    pub fn boolean(&mut self, field: u32, v: bool) -> &mut Self {
        self.uint(field, u64::from(v))
    }

    pub fn bytes(&mut self, field: u32, v: &[u8]) -> &mut Self {
        self.tag(field, 2);
        self.varint(v.len() as u64);
        self.buf.extend_from_slice(v);
        self
    }

    pub fn string(&mut self, field: u32, v: &str) -> &mut Self {
        self.bytes(field, v.as_bytes())
    }

    /// A nested message.
    pub fn message(&mut self, field: u32, v: &Writer) -> &mut Self {
        self.bytes(field, &v.buf)
    }

    pub fn finish(self) -> Vec<u8> {
        self.buf
    }
}

/// A field's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

/// Reads a message's fields in order. Fixed-width fields are skipped: no message here uses them.
pub struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { rest: bytes }
    }

    fn varint(&mut self) -> Result<u64, Error> {
        let mut v = 0u64;
        for shift in (0..70).step_by(7) {
            let (&b, tail) = self.rest.split_first().ok_or_else(|| protocol("a varint ends the message"))?;
            self.rest = tail;
            if shift < 64 {
                v |= u64::from(b & 0x7f) << shift;
            }
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(protocol("a varint longer than ten bytes"))
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        if n > self.rest.len() {
            return Err(protocol("a field runs past the message"));
        }
        let (head, tail) = self.rest.split_at(n);
        self.rest = tail;
        Ok(head)
    }
}

impl<'a> Iterator for Reader<'a> {
    type Item = Result<(u32, Value<'a>), Error>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.rest.is_empty() {
                return None;
            }
            let item = (|| {
                let tag = self.varint()?;
                let field = u32::try_from(tag >> 3).map_err(|_| protocol("a field number out of range"))?;
                match tag & 7 {
                    0 => Ok(Some((field, Value::Varint(self.varint()?)))),
                    1 => self.take(8).map(|_| None),
                    2 => {
                        let n = usize::try_from(self.varint()?).map_err(|_| protocol("a length out of range"))?;
                        Ok(Some((field, Value::Bytes(self.take(n)?))))
                    }
                    5 => self.take(4).map(|_| None),
                    w => Err(protocol(format!("wire type {w} isn't used by this protocol"))),
                }
            })();
            match item {
                Ok(Some(v)) => return Some(Ok(v)),
                Ok(None) => continue,
                Err(e) => {
                    self.rest = &[];
                    return Some(Err(e));
                }
            }
        }
    }
}

/// The first varint value of `field` in `bytes`.
pub fn find_uint(bytes: &[u8], field: u32) -> Result<Option<u64>, Error> {
    for item in Reader::new(bytes) {
        if let (f, Value::Varint(v)) = item?
            && f == field
        {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_the_documented_example() {
        // The protobuf encoding guide's example: field 1 varint 150 is `08 96 01`.
        let mut w = Writer::new();
        w.uint(1, 150);
        assert_eq!(w.finish(), [0x08, 0x96, 0x01]);
        // Field 2 string "testing" is `12 07 74 65 73 74 69 6e 67`.
        let mut w = Writer::new();
        w.string(2, "testing");
        assert_eq!(w.finish(), [0x12, 7, b't', b'e', b's', b't', b'i', b'n', b'g']);
    }

    #[test]
    fn reads_what_it_writes() {
        let mut inner = Writer::new();
        inner.uint(1, 7);
        let mut w = Writer::new();
        w.uint(1, 300).boolean(2, true).string(3, "hi").message(4, &inner).int(5, -1);
        let bytes = w.finish();
        let got: Vec<_> = Reader::new(&bytes).collect::<Result<_, _>>().unwrap();
        assert_eq!(
            got,
            [
                (1, Value::Varint(300)),
                (2, Value::Varint(1)),
                (3, Value::Bytes(b"hi")),
                (4, Value::Bytes(&[0x08, 7])),
                (5, Value::Varint(u64::MAX)),
            ]
        );
        assert_eq!(find_uint(&bytes, 1).unwrap(), Some(300));
        assert_eq!(find_uint(&bytes, 9).unwrap(), None);
    }

    #[test]
    fn skips_fixed_width_fields_and_refuses_truncation() {
        let bytes = [0x0d, 1, 2, 3, 4, 0x10, 5];
        assert_eq!(find_uint(&bytes, 2).unwrap(), Some(5));
        assert!(find_uint(&[0x0a, 5, 1], 1).is_err(), "a length past the end");
        assert!(find_uint(&[0x08], 1).is_err(), "a tag without a value");
        assert!(find_uint(&[0x08, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01], 1).is_err(), "eleven-byte varint");
        assert!(find_uint(&[0x0b], 1).is_err(), "a group");
    }
}
