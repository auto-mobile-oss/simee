//! `NSKeyedArchiver` archives: an encoder and a decoder for the classes `testmanagerd` and
//! `swcd` use. An archive is a property list with `$archiver` `NSKeyedArchiver`, `$version`
//! 100000, a flat `$objects` array whose first entry is `"$null"`, and `$top` naming the root by
//! reference (`CF$UID`). Strings and numbers are stored as themselves; every other object is a
//! dictionary with a `$class` reference to a `{$classname, $classes}` entry. Written from the
//! format is publicly documented (Apple's open-source Foundation, swift-corelibs-foundation's
//! `NSKeyedArchiver.swift`, and the community's MIT-licensed notes on `testmanagerd` traffic); no
//! GPL source was read. Pure.
//!
//! Covered: `NSString`, `NSNumber`, `NSArray`, `NSDictionary`, `NSNull`, `NSUUID`, `NSURL`,
//! `NSData`, and any other class as [`Obj::Object`] (its keys in order), which is how
//! `XCTestConfiguration` and `XCTCapabilities` are written ([`xct_capabilities`]).

use std::collections::HashMap;
use std::fmt;

use super::binary::{self, Plist};

/// A decoded or to-be-encoded object.
#[derive(Clone, Debug, PartialEq)]
pub enum Obj {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    String(String),
    Data(Vec<u8>),
    Array(Vec<Obj>),
    /// Insertion-ordered; keys are usually strings.
    Dict(Vec<(Obj, Obj)>),
    Uuid([u8; 16]),
    Url {
        base: Option<Box<Obj>>,
        relative: String,
    },
    /// Any other class: its name and its keyed values in archive order.
    Object {
        class: String,
        fields: Vec<(String, Obj)>,
    },
}

impl Obj {
    pub fn string(s: &str) -> Obj {
        Obj::String(s.to_owned())
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Obj::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Obj::Int(i) => Some(*i),
            _ => None,
        }
    }

    /// The value for a string key of a dictionary.
    pub fn get(&self, key: &str) -> Option<&Obj> {
        match self {
            Obj::Dict(d) => d.iter().find(|(k, _)| k.as_str() == Some(key)).map(|(_, v)| v),
            Obj::Object { fields, .. } => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

/// Why an archive couldn't be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Plist(binary::Error),
    NotAnArchive(&'static str),
    BadReference(u64),
    TooDeep,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Plist(e) => e.fmt(f),
            Error::NotAnArchive(why) => write!(f, "not a keyed archive: {why}"),
            Error::BadReference(n) => write!(f, "keyed archive: reference {n} is out of range"),
            Error::TooDeep => f.write_str("keyed archive nests too deeply"),
        }
    }
}

impl std::error::Error for Error {}

impl From<binary::Error> for Error {
    fn from(e: binary::Error) -> Error {
        Error::Plist(e)
    }
}

const MAX_DEPTH: usize = 64;

/// The object `{"CF$UID": n}` refers to in an archive read as JSON ([`decode_json`]'s input);
/// anything else is itself.
pub fn json_deref<'a>(objects: &'a [serde_json::Value], v: &'a serde_json::Value) -> &'a serde_json::Value {
    match json_uid(v) {
        Some(n) => objects.get(n).unwrap_or(&serde_json::Value::Null),
        None => v,
    }
}

/// The index in `{"CF$UID": n}`.
pub fn json_uid(v: &serde_json::Value) -> Option<usize> {
    v.get("CF$UID").and_then(serde_json::Value::as_u64).map(|n| n as usize)
}

/// The root object of the binary keyed archive `bytes`.
pub fn decode_bytes(bytes: &[u8]) -> Result<Obj, Error> {
    decode(&binary::read(bytes)?)
}

/// The root object of `archive`, a keyed archive as a property list.
pub fn decode(archive: &Plist) -> Result<Obj, Error> {
    if archive.get("$archiver").and_then(Plist::as_str) != Some("NSKeyedArchiver") {
        return Err(Error::NotAnArchive("`$archiver` isn't NSKeyedArchiver"));
    }
    let objects = archive.get("$objects").and_then(Plist::as_array).ok_or(Error::NotAnArchive("no `$objects`"))?;
    let root = archive.get("$top").and_then(|t| t.get("root")).and_then(Plist::as_uid).ok_or(Error::NotAnArchive("`$top` has no root"))?;
    Decoder { objects }.object(root, 0)
}

/// The root of a keyed archive read as JSON (`plutil -convert xml1`, [`super::xml_to_json`]).
pub fn decode_json(archive: &serde_json::Value) -> Result<Obj, Error> {
    decode(&Plist::from_json(archive).ok_or(Error::NotAnArchive("not a property list"))?)
}

struct Decoder<'a> {
    objects: &'a [Plist],
}

impl Decoder<'_> {
    fn object(&self, uid: u64, depth: usize) -> Result<Obj, Error> {
        if depth > MAX_DEPTH {
            return Err(Error::TooDeep);
        }
        let raw = self.objects.get(uid as usize).ok_or(Error::BadReference(uid))?;
        Ok(match raw {
            Plist::String(s) if s == "$null" => Obj::Null,
            Plist::String(s) => Obj::String(s.clone()),
            Plist::Bool(b) => Obj::Bool(*b),
            Plist::Int(i) => Obj::Int(*i),
            Plist::Real(r) | Plist::Date(r) => Obj::Real(*r),
            Plist::Data(d) => Obj::Data(d.clone()),
            Plist::Dict(entries) => self.instance(entries, depth)?,
            Plist::Array(_) | Plist::Uid(_) => return Err(Error::NotAnArchive("an object that isn't archived")),
        })
    }

    /// The object behind the reference `v` (or `v` itself decoded as `Null` for no reference).
    fn child(&self, v: &Plist, depth: usize) -> Result<Obj, Error> {
        match v.as_uid() {
            Some(u) => self.object(u, depth + 1),
            None => Err(Error::NotAnArchive("a member isn't a reference")),
        }
    }

    fn list(&self, v: Option<&Plist>, depth: usize) -> Result<Vec<Obj>, Error> {
        let items = v.and_then(Plist::as_array).ok_or(Error::NotAnArchive("a collection has no members"))?;
        items.iter().map(|i| self.child(i, depth)).collect()
    }

    fn instance(&self, entries: &[(String, Plist)], depth: usize) -> Result<Obj, Error> {
        let get = |k: &str| entries.iter().find(|(n, _)| n == k).map(|(_, v)| v);
        let class = get("$class").and_then(Plist::as_uid).ok_or(Error::NotAnArchive("an object has no `$class`"))?;
        let class =
            self.objects.get(class as usize).and_then(|c| c.get("$classname")).and_then(Plist::as_str).ok_or(Error::BadReference(class))?;
        Ok(match class {
            "NSArray" | "NSMutableArray" | "NSSet" | "NSMutableSet" | "NSOrderedSet" => match get("NS.objects") {
                Some(_) => Obj::Array(self.list(get("NS.objects"), depth)?),
                // The older form: one `NS.object.<n>` key per member.
                None => {
                    let mut keyed: Vec<(usize, &Plist)> =
                        entries.iter().filter_map(|(k, v)| Some((k.strip_prefix("NS.object.")?.parse().ok()?, v))).collect();
                    keyed.sort_by_key(|(n, _)| *n);
                    Obj::Array(keyed.into_iter().map(|(_, v)| self.child(v, depth)).collect::<Result<_, _>>()?)
                }
            },
            "NSDictionary" | "NSMutableDictionary" => {
                let keys = self.list(get("NS.keys"), depth)?;
                let values = self.list(get("NS.objects"), depth)?;
                if keys.len() != values.len() {
                    return Err(Error::NotAnArchive("a dictionary's keys and objects differ in number"));
                }
                Obj::Dict(keys.into_iter().zip(values).collect())
            }
            "NSNull" => Obj::Null,
            "NSData" | "NSMutableData" => match get("NS.data") {
                Some(Plist::Data(d)) => Obj::Data(d.clone()),
                _ => return Err(Error::NotAnArchive("NSData has no bytes")),
            },
            "NSUUID" => match get("NS.uuidbytes") {
                Some(Plist::Data(d)) => Obj::Uuid(d.as_slice().try_into().map_err(|_| Error::NotAnArchive("NSUUID isn't 16 bytes"))?),
                _ => return Err(Error::NotAnArchive("NSUUID has no bytes")),
            },
            "NSURL" => {
                let relative = match get("NS.relative").map(|r| self.child(r, depth)).transpose()? {
                    Some(Obj::String(s)) => s,
                    _ => return Err(Error::NotAnArchive("NSURL has no string")),
                };
                let base = match get("NS.base").map(|b| self.child(b, depth)).transpose()? {
                    None | Some(Obj::Null) => None,
                    Some(b) => Some(Box::new(b)),
                };
                Obj::Url { base, relative }
            }
            other => {
                let mut fields = Vec::new();
                for (k, v) in entries.iter().filter(|(k, _)| k != "$class") {
                    let value = match v {
                        Plist::Uid(u) => self.object(*u, depth + 1)?,
                        Plist::Bool(b) => Obj::Bool(*b),
                        Plist::Int(i) => Obj::Int(*i),
                        Plist::Real(r) => Obj::Real(*r),
                        Plist::Data(d) => Obj::Data(d.clone()),
                        _ => return Err(Error::NotAnArchive("a member has an unsupported shape")),
                    };
                    fields.push((k.clone(), value));
                }
                Obj::Object { class: other.to_owned(), fields }
            }
        })
    }
}

/// `root` as a binary keyed archive, the form `testmanagerd` reads.
pub fn encode_bytes(root: &Obj) -> Result<Vec<u8>, Error> {
    Ok(binary::write(&encode(root))?)
}

/// `root` as a keyed archive property list.
pub fn encode(root: &Obj) -> Plist {
    let mut b = Encoder { objects: vec![Plist::String("$null".into())], classes: HashMap::new() };
    let top = b.add(root);
    Plist::Dict(vec![
        ("$archiver".into(), Plist::String("NSKeyedArchiver".into())),
        ("$objects".into(), Plist::Array(b.objects)),
        ("$top".into(), Plist::Dict(vec![("root".into(), Plist::Uid(top))])),
        ("$version".into(), Plist::Int(100_000)),
    ])
}

struct Encoder {
    objects: Vec<Plist>,
    classes: HashMap<String, u64>,
}

impl Encoder {
    fn push(&mut self, p: Plist) -> u64 {
        self.objects.push(p);
        self.objects.len() as u64 - 1
    }

    fn class(&mut self, name: &str) -> u64 {
        if let Some(c) = self.classes.get(name) {
            return *c;
        }
        let c = self.push(Plist::Dict(vec![
            ("$classes".into(), Plist::Array(vec![Plist::String(name.into()), Plist::String("NSObject".into())])),
            ("$classname".into(), Plist::String(name.into())),
        ]));
        self.classes.insert(name.to_owned(), c);
        c
    }

    fn uids(list: &[u64]) -> Plist {
        Plist::Array(list.iter().map(|u| Plist::Uid(*u)).collect())
    }

    fn add(&mut self, o: &Obj) -> u64 {
        match o {
            Obj::Null => 0,
            Obj::Bool(b) => self.push(Plist::Bool(*b)),
            Obj::Int(i) => self.push(Plist::Int(*i)),
            Obj::Real(r) => self.push(Plist::Real(*r)),
            Obj::String(s) => self.push(Plist::String(s.clone())),
            Obj::Data(d) => {
                let class = self.class("NSData");
                self.push(Plist::Dict(vec![("NS.data".into(), Plist::Data(d.clone())), ("$class".into(), Plist::Uid(class))]))
            }
            Obj::Uuid(u) => {
                let class = self.class("NSUUID");
                self.push(Plist::Dict(vec![("NS.uuidbytes".into(), Plist::Data(u.to_vec())), ("$class".into(), Plist::Uid(class))]))
            }
            Obj::Array(items) => {
                let at = self.push(Plist::Bool(false));
                let class = self.class("NSArray");
                let refs: Vec<u64> = items.iter().map(|i| self.add(i)).collect();
                self.objects[at as usize] =
                    Plist::Dict(vec![("NS.objects".into(), Self::uids(&refs)), ("$class".into(), Plist::Uid(class))]);
                at
            }
            Obj::Dict(entries) => {
                let at = self.push(Plist::Bool(false));
                let class = self.class("NSDictionary");
                let keys: Vec<u64> = entries.iter().map(|(k, _)| self.add(k)).collect();
                let values: Vec<u64> = entries.iter().map(|(_, v)| self.add(v)).collect();
                self.objects[at as usize] = Plist::Dict(vec![
                    ("NS.keys".into(), Self::uids(&keys)),
                    ("NS.objects".into(), Self::uids(&values)),
                    ("$class".into(), Plist::Uid(class)),
                ]);
                at
            }
            Obj::Url { base, relative } => {
                let at = self.push(Plist::Bool(false));
                let class = self.class("NSURL");
                let base = base.as_ref().map_or(0, |b| self.add(b));
                let relative = self.add(&Obj::String(relative.clone()));
                self.objects[at as usize] = Plist::Dict(vec![
                    ("NS.base".into(), Plist::Uid(base)),
                    ("NS.relative".into(), Plist::Uid(relative)),
                    ("$class".into(), Plist::Uid(class)),
                ]);
                at
            }
            Obj::Object { class, fields } => {
                let at = self.push(Plist::Bool(false));
                let class = self.class(class);
                let mut entries: Vec<(String, Plist)> = fields.iter().map(|(k, v)| (k.clone(), Plist::Uid(self.add(v)))).collect();
                entries.push(("$class".into(), Plist::Uid(class)));
                self.objects[at as usize] = Plist::Dict(entries);
                at
            }
        }
    }
}

/// An `XCTCapabilities` object: the `capabilities-dictionary` key holds the name-to-value map
/// `testmanagerd` exchanges in `_notifyOfCapabilities`-style handshakes.
pub fn xct_capabilities(capabilities: Vec<(&str, Obj)>) -> Obj {
    let dict = Obj::Dict(capabilities.into_iter().map(|(k, v)| (Obj::string(k), v)).collect());
    Obj::Object { class: "XCTCapabilities".into(), fields: vec![("capabilities-dictionary".into(), dict)] }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn round(o: &Obj) -> Obj {
        decode_bytes(&encode_bytes(o).unwrap()).unwrap()
    }

    #[test]
    fn a_nested_dictionary_with_arrays_and_uuids_round_trips() {
        let id = [0xA1u8; 16];
        let o = Obj::Dict(vec![
            (Obj::string("sessionIdentifier"), Obj::Uuid(id)),
            (Obj::string("paths"), Obj::Array(vec![Obj::string("/a"), Obj::Int(-3), Obj::Array(vec![Obj::Uuid([7; 16]), Obj::Null])])),
            (Obj::string("flag"), Obj::Bool(true)),
            (Obj::string("ratio"), Obj::Real(0.25)),
            (Obj::string("blob"), Obj::Data(vec![1, 2, 3])),
            (Obj::string("url"), Obj::Url { base: None, relative: "file:///tmp/x.xctest".into() }),
        ]);
        assert_eq!(round(&o), o);
    }

    #[test]
    fn the_archive_has_the_documented_layout() {
        let a = encode(&Obj::string("hi"));
        assert_eq!(a.get("$archiver").and_then(Plist::as_str), Some("NSKeyedArchiver"));
        assert_eq!(a.get("$version"), Some(&Plist::Int(100_000)));
        assert_eq!(a.get("$top").and_then(|t| t.get("root")), Some(&Plist::Uid(1)));
        assert_eq!(a.get("$objects"), Some(&Plist::Array(vec![Plist::String("$null".into()), Plist::String("hi".into())])));
    }

    #[test]
    fn a_class_object_is_written_once_and_named_with_its_chain() {
        let a = encode(&Obj::Array(vec![Obj::Uuid([1; 16]), Obj::Uuid([2; 16])]));
        let objects = a.get("$objects").and_then(Plist::as_array).unwrap();
        let uuid_classes = objects.iter().filter(|o| o.get("$classname").and_then(Plist::as_str) == Some("NSUUID")).count();
        assert_eq!(uuid_classes, 1);
        let class = objects.iter().find(|o| o.get("$classname").and_then(Plist::as_str) == Some("NSArray")).unwrap();
        assert_eq!(class.get("$classes"), Some(&Plist::Array(vec![Plist::String("NSArray".into()), Plist::String("NSObject".into())])));
    }

    #[test]
    fn capabilities_and_a_configuration_round_trip_as_classes() {
        let caps = xct_capabilities(vec![("XCTIssue capability", Obj::Int(1)), ("skipped test capability", Obj::Int(1))]);
        assert_eq!(round(&caps), caps);
        assert_eq!(caps.get("capabilities-dictionary").and_then(|d| d.get("XCTIssue capability")), Some(&Obj::Int(1)));
        let config = Obj::Object {
            class: "XCTestConfiguration".into(),
            fields: vec![
                ("sessionIdentifier".into(), Obj::Uuid([9; 16])),
                ("testBundleURL".into(), Obj::Url { base: None, relative: "file:///a.xctest".into() }),
                ("productModuleName".into(), Obj::string("App")),
                ("testsToRun".into(), Obj::Null),
                ("formatVersion".into(), Obj::Int(2)),
                ("capabilities".into(), caps),
            ],
        };
        assert_eq!(round(&config), config);
    }

    #[test]
    fn a_damaged_archive_is_an_error() {
        let plain = binary::write(&Plist::Dict(vec![("a".into(), Plist::Int(1))])).unwrap();
        assert!(matches!(decode_bytes(&plain), Err(Error::NotAnArchive(_))));
        let mut a = encode(&Obj::Array(vec![Obj::Int(1)]));
        if let Plist::Dict(d) = &mut a {
            d[2].1 = Plist::Dict(vec![("root".into(), Plist::Uid(99))]);
        }
        assert_eq!(decode(&a), Err(Error::BadReference(99)));
        assert!(decode_bytes(b"junk").is_err());
    }

    #[test]
    fn a_reference_cycle_is_refused() {
        let mut a = encode(&Obj::Array(vec![Obj::Int(1)]));
        // Point the array's member back at the array.
        if let Plist::Dict(d) = &mut a
            && let Plist::Array(objects) = &mut d[1].1
        {
            objects[1] = Plist::Dict(vec![("NS.objects".into(), Plist::Array(vec![Plist::Uid(1)])), ("$class".into(), Plist::Uid(2))]);
        }
        assert_eq!(decode(&a), Err(Error::TooDeep));
    }
}
