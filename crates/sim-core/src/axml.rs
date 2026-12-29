//! Android's binary XML (what `aapt2` compiles `AndroidManifest.xml` to), read element by element:
//! each start element's name and its attributes, typed. `install_identity` reads a package name with
//! it and `apk_check` what a manifest declares.
//!
//! The document comes from an APK, so nothing in it is trusted: every offset and length is checked,
//! a string longer than 64 KB isn't read, and an element has only the attributes that fit in
//! its chunk. Damage is an `Err` or `None`, never a panic.

pub(crate) const RES_XML: u16 = 0x0003;
pub(crate) const RES_STRING_POOL: u16 = 0x0001;
pub(crate) const RES_XML_START_ELEMENT: u16 = 0x0102;
pub(crate) const UTF8_FLAG: u32 = 1 << 8;
/// `Res_value`'s string type.
pub(crate) const TYPE_STRING: u8 = 0x03;
/// A reference and an attribute, and each looked up by a shared library's own package id.
const TYPE_REFERENCES: [u8; 4] = [0x01, 0x02, 0x07, 0x08];
/// `Res_value`'s decimal, hexadecimal and boolean integers.
const TYPE_INT_DEC: u8 = 0x10;
const TYPE_INT_HEX: u8 = 0x11;
const TYPE_INT_BOOLEAN: u8 = 0x12;

/// The longest attribute value read, in bytes or UTF-16 units.
const MAX_TEXT: usize = 64 << 10;
/// The longest element or attribute name compared.
const MAX_NAME: usize = 128;

pub(crate) fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

pub(crate) fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// The start elements of the binary XML document `xml`, in document order; `None` when it isn't one.
pub fn elements(xml: &[u8]) -> Option<Elements<'_>> {
    (u16_at(xml, 0)? == RES_XML).then_some(())?;
    Some(Elements { xml, at: usize::from(u16_at(xml, 2)?), pool: &[] })
}

/// [`elements`]' iterator. A chunk that isn't whole is one `Err`, and the last item.
#[derive(Clone, Debug)]
pub struct Elements<'a> {
    xml: &'a [u8],
    at: usize,
    pool: &'a [u8],
}

impl<'a> Elements<'a> {
    /// The chunk at `at` (its type, header length and bytes), stepping past it.
    fn chunk(&mut self) -> Option<(u16, usize, &'a [u8])> {
        let kind = u16_at(self.xml, self.at)?;
        let header = usize::from(u16_at(self.xml, self.at + 2)?);
        let size = usize::try_from(u32_at(self.xml, self.at + 4)?).ok()?;
        let end = self.at.checked_add(size)?;
        let chunk = self.xml.get(self.at..end)?;
        if size < 8 || header > size {
            return None;
        }
        self.at = end;
        Some((kind, header, chunk))
    }
}

impl<'a> Iterator for Elements<'a> {
    type Item = Result<Element<'a>, String>;

    fn next(&mut self) -> Option<Self::Item> {
        while self.at < self.xml.len() {
            let from = self.at;
            let read = match self.chunk() {
                Some((RES_XML_START_ELEMENT, header, chunk)) => Element::read(self.pool, header, chunk),
                Some((kind, _, chunk)) => {
                    if kind == RES_STRING_POOL {
                        self.pool = chunk;
                    }
                    continue;
                }
                None => None,
            };
            return Some(read.ok_or_else(|| {
                self.at = self.xml.len();
                format!("damaged binary XML at byte {from}")
            }));
        }
        None
    }
}

/// One start element.
#[derive(Clone, Copy, Debug)]
pub struct Element<'a> {
    pool: &'a [u8],
    chunk: &'a [u8],
    name: u32,
    attrs: usize,
    attr_size: usize,
    count: usize,
}

impl<'a> Element<'a> {
    fn read(pool: &'a [u8], header: usize, chunk: &'a [u8]) -> Option<Self> {
        let attrs = header + usize::from(u16_at(chunk, 24)?);
        let attr_size = usize::from(u16_at(chunk, 26)?);
        let count = usize::from(u16_at(chunk, 28)?);
        if count > 0 && (attr_size < 20 || chunk.len().checked_sub(attrs)? / attr_size < count) {
            return None;
        }
        Some(Self { pool, chunk, name: u32_at(chunk, 20)?, attrs, attr_size, count })
    }

    pub fn is(&self, name: &str) -> bool {
        string(self.pool, self.name, MAX_NAME).is_some_and(|n| n == name)
    }

    /// The attribute of local name `name`, in a namespace (`android:`) or in none.
    pub fn attr(&self, namespaced: bool, name: &str) -> Option<Attr<'a>> {
        (0..self.count).find_map(|i| {
            let at = self.attrs + i * self.attr_size;
            let (ns, key, raw) = (u32_at(self.chunk, at)?, u32_at(self.chunk, at + 4)?, u32_at(self.chunk, at + 8)?);
            if (ns != u32::MAX) != namespaced || string(self.pool, key, MAX_NAME)? != name {
                return None;
            }
            Some(Attr { pool: self.pool, raw, kind: *self.chunk.get(at + 15)?, data: u32_at(self.chunk, at + 16)? })
        })
    }
}

/// An attribute's value.
#[derive(Clone, Copy, Debug)]
pub struct Attr<'a> {
    pool: &'a [u8],
    raw: u32,
    kind: u8,
    data: u32,
}

impl Attr<'_> {
    /// Its text: the source's own where it is kept, else a string value.
    pub fn text(&self) -> Option<String> {
        let index = if self.raw != u32::MAX { self.raw } else { (self.kind == TYPE_STRING).then_some(self.data)? };
        string(self.pool, index, MAX_TEXT)
    }

    pub fn int(&self) -> Option<u32> {
        matches!(self.kind, TYPE_INT_DEC | TYPE_INT_HEX).then_some(self.data)
    }

    /// Whether it names a resource or a theme attribute (`@string/x`, `?x`), whose value isn't in this
    /// document. [`Attr::text`] may still give the name as it was written.
    pub fn is_reference(&self) -> bool {
        TYPE_REFERENCES.contains(&self.kind)
    }

    pub fn boolean(&self) -> Option<bool> {
        (self.kind == TYPE_INT_BOOLEAN).then_some(self.data != 0)
    }
}

/// String `index` of the string pool chunk `pool`, UTF-8 or UTF-16; `None` over `max` bytes or units.
pub(crate) fn string(pool: &[u8], index: u32, max: usize) -> Option<String> {
    let count = u32_at(pool, 8)?;
    if index >= count {
        return None;
    }
    let flags = u32_at(pool, 16)?;
    let strings = usize::try_from(u32_at(pool, 20)?).ok()?;
    let header = usize::from(u16_at(pool, 2)?);
    let offset = usize::try_from(u32_at(pool, header.checked_add(usize::try_from(index).ok()?.checked_mul(4)?)?)?).ok()?;
    let mut at = strings.checked_add(offset)?;
    if flags & UTF8_FLAG != 0 {
        // Its length in UTF-16 units, then in bytes, each one byte or two with the high bit set.
        fn len8(pool: &[u8], at: &mut usize) -> Option<usize> {
            let first = usize::from(*pool.get(*at)?);
            *at += 1;
            if first & 0x80 == 0 {
                return Some(first);
            }
            let second = usize::from(*pool.get(*at)?);
            *at += 1;
            Some(((first & 0x7f) << 8) | second)
        }
        len8(pool, &mut at)?;
        let bytes = len8(pool, &mut at).filter(|n| *n <= max)?;
        return String::from_utf8(pool.get(at..at.checked_add(bytes)?)?.to_vec()).ok();
    }
    let first = usize::from(u16_at(pool, at)?);
    at += 2;
    let units = if first & 0x8000 == 0 {
        first
    } else {
        let second = usize::from(u16_at(pool, at)?);
        at += 2;
        ((first & 0x7fff) << 16) | second
    };
    let raw = pool.get(at..at.checked_add((units <= max).then_some(units)?.checked_mul(2)?)?)?;
    String::from_utf16(&raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>()).ok()
}

/// A builder of binary XML documents for tests, here and in the crates that check an APK.
pub mod testing {
    use super::*;

    /// An attribute's value as `aapt2` writes it.
    #[derive(Clone, Copy, Debug)]
    pub enum Value<'a> {
        Text(&'a str),
        Int(u32),
        Bool(bool),
        /// A resource (`@bool/x`), which a manifest alone can't resolve.
        Resource(u32),
    }

    /// An element: its name, and each attribute's name (`android:x`, or `x` with no namespace) and value.
    pub type Element<'a> = (&'a str, &'a [(&'a str, Value<'a>)]);

    /// A document of `elements`' start elements, one after another.
    pub fn document(elements: &[Element<'_>]) -> Vec<u8> {
        let mut strings: Vec<String> = Vec::new();
        let mut index = |s: &str| {
            let at = strings.iter().position(|x| x == s).unwrap_or_else(|| {
                strings.push(s.to_owned());
                strings.len() - 1
            });
            at as u32
        };
        let mut body = Vec::new();
        for (name, attrs) in elements {
            body.extend(RES_XML_START_ELEMENT.to_le_bytes());
            body.extend(16u16.to_le_bytes());
            body.extend((36 + 20 * attrs.len() as u32).to_le_bytes());
            for w in [1, u32::MAX, u32::MAX, index(name)] {
                body.extend(w.to_le_bytes());
            }
            for h in [20, 20, attrs.len() as u16, 0, 0, 0] {
                body.extend(h.to_le_bytes());
            }
            for (key, value) in *attrs {
                let (ns, key) = match key.strip_prefix("android:") {
                    Some(key) => (index("http://schemas.android.com/apk/res/android"), index(key)),
                    None => (u32::MAX, index(key)),
                };
                let (raw, kind, data) = match value {
                    Value::Text(s) => (index(s), TYPE_STRING, index(s)),
                    Value::Int(n) => (u32::MAX, TYPE_INT_DEC, *n),
                    Value::Bool(b) => (u32::MAX, TYPE_INT_BOOLEAN, if *b { u32::MAX } else { 0 }),
                    Value::Resource(id) => (u32::MAX, 0x01, *id),
                };
                for w in [ns, key, raw] {
                    body.extend(w.to_le_bytes());
                }
                body.extend([8, 0, 0, kind]);
                body.extend(data.to_le_bytes());
            }
        }
        let (mut data, mut offsets) = (Vec::new(), Vec::new());
        for s in &strings {
            offsets.extend((data.len() as u32).to_le_bytes());
            data.extend((s.len() as u16).to_le_bytes());
            s.encode_utf16().for_each(|u| data.extend(u.to_le_bytes()));
            data.extend([0, 0]);
        }
        data.resize(data.len().next_multiple_of(4), 0);
        let start = (28 + offsets.len()) as u32;
        let mut out = [RES_XML.to_le_bytes(), 8u16.to_le_bytes()].concat();
        out.extend((8 + start + (data.len() + body.len()) as u32).to_le_bytes());
        out.extend(RES_STRING_POOL.to_le_bytes());
        out.extend(28u16.to_le_bytes());
        for w in [start + data.len() as u32, strings.len() as u32, 0, 0, start, 0] {
            out.extend(w.to_le_bytes());
        }
        [out, offsets, data, body].concat()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{Value, document};
    use super::*;

    fn sample() -> Vec<u8> {
        document(&[
            ("manifest", &[("package", Value::Text("com.example.app")), ("android:versionCode", Value::Int(7))]),
            ("application", &[("android:extractNativeLibs", Value::Bool(false)), ("android:label", Value::Resource(0x7f01_0001))]),
        ])
    }

    #[test]
    fn every_element_with_its_typed_attributes() {
        let xml = sample();
        let all: Vec<Element<'_>> = elements(&xml).expect("xml").collect::<Result<_, _>>().expect("whole");
        assert_eq!(all.len(), 2);
        assert!(all[0].is("manifest") && all[1].is("application") && !all[1].is("manifest"));
        assert_eq!(all[0].attr(false, "package").and_then(|a| a.text()).as_deref(), Some("com.example.app"));
        assert!(all[0].attr(true, "package").is_none(), "`package` has no namespace");
        assert_eq!(all[0].attr(true, "versionCode").and_then(|a| a.int()), Some(7));
        let extract = all[1].attr(true, "extractNativeLibs").expect("there");
        assert_eq!((extract.boolean(), extract.int(), extract.text()), (Some(false), None, None));
        let label = all[1].attr(true, "label").expect("there");
        assert_eq!((label.boolean(), label.int(), label.text()), (None, None, None), "a resource is none of them");
    }

    #[test]
    fn damage_is_an_error_and_never_a_panic() {
        let whole = sample();
        assert!(elements(b"<manifest/>").is_none());
        for cut in 0..whole.len() {
            let read = elements(&whole[..cut]).map(|e| e.collect::<Result<Vec<_>, _>>());
            assert!(!matches!(read, Some(Ok(all)) if all.len() == 2), "cut at {cut}");
        }
        // Every byte set to its extremes: whatever is read, nothing panics and the walk ends.
        for at in 0..whole.len() {
            for v in [0, 0x7f, 0xff] {
                let mut bytes = whole.clone();
                bytes[at] = v;
                for e in elements(&bytes).into_iter().flatten().flatten() {
                    let _ = (e.is("manifest"), e.attr(true, "versionCode").map(|a| (a.int(), a.text())));
                }
            }
        }
    }
}
