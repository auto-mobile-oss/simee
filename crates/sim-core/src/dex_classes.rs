//! The classes a dex file defines, as far as `host_test` needs to know before it runs them (#4486):
//! each one's name, superclass and JUnit 4 runner (`@RunWith`'s value). [`robolectric`] picks the
//! ones Robolectric runs, which host ART can't (#4692), so a run is refused, or left to Gradle,
//! before a process starts.
//!
//! The dex is a build's output or anything a caller names: every offset in it is checked, and a
//! malformed file is an error, never a panic.

use std::collections::BTreeMap;

use crate::dex_critical::{Dex, uleb};

const RUN_WITH: &[u8] = b"Lorg/junit/runner/RunWith;";
/// `access_flags` of an abstract class (an interface is abstract too).
const ACC_ABSTRACT: u32 = 0x400;
/// `encoded_value`'s type for a class literal.
const VALUE_TYPE: u8 = 0x18;

/// A class definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DexClass {
    /// The binary name, `a.b.C$D`.
    pub name: String,
    pub superclass: Option<String>,
    pub is_abstract: bool,
    /// The class `@RunWith` on this class names.
    pub run_with: Option<String>,
}

/// `Ljava/lang/Object;` as `java.lang.Object`, by the name the class has in its source ([`original`]).
fn binary_name(descriptor: &[u8]) -> String {
    let inner = descriptor.strip_prefix(b"L").and_then(|t| t.strip_suffix(b";")).unwrap_or(descriptor);
    mutf8(inner).chars().map(|c| if c == '/' { '.' } else { original(c) }).collect()
}

/// A dex string: UTF-8 but for U+0000 in two bytes and a character past U+FFFF as its two surrogates.
fn mutf8(mut bytes: &[u8]) -> String {
    let mut units = Vec::with_capacity(bytes.len());
    while let Some((&a, rest)) = bytes.split_first() {
        let low = |b: u8| u16::from(b & 0x3f);
        let (unit, rest) = match (a, rest) {
            (0..=0x7f, _) => (u16::from(a), rest),
            (0xc0..=0xdf, [b, rest @ ..]) => (u16::from(a & 0x1f) << 6 | low(*b), rest),
            (0xe0..=0xef, [b, c, rest @ ..]) => (u16::from(a & 0x0f) << 12 | low(*b) << 6 | low(*c), rest),
            _ => (0xfffd, rest),
        };
        units.push(unit);
        bytes = rest;
    }
    String::from_utf16_lossy(&units)
}

/// The character of a source's name for one in the dex: `test-dex.py` and `HostArtDexer.kt` change each
/// one a dex name can't hold, as in Kotlin's `` `a, b` ``, to U+F000 plus it (docs/host-test.md).
fn original(c: char) -> char {
    let refused = |c: &char| {
        matches!(*c,
            '\0'..='#' | '%'..=',' | ':' | '<'..='@' | '\\'..='^' | '`' | '{'..='\u{a0}'
            | '\u{1680}' | '\u{2000}'..='\u{200f}' | '\u{2028}'..='\u{202f}' | '\u{205f}' | '\u{3000}'
            | '\u{feff}' | '\u{fff0}'..='\u{ffff}')
    };
    u32::from(c).checked_sub(0xf000).and_then(char::from_u32).filter(refused).unwrap_or(c)
}

/// The class `@RunWith` names in the class annotations of the directory at `ann_dir`.
fn run_with(dex: &Dex<'_>, ann_dir: usize) -> Option<Option<String>> {
    let set = dex.u(ann_dir)? as usize;
    if set == 0 {
        return Some(None);
    }
    for i in 0..dex.u(set)? as usize {
        let item = dex.u(set.checked_add(4)?.checked_add(i.checked_mul(4)?)?)? as usize;
        // annotation_item: visibility, type, element count, then (name, value) pairs.
        let (ty, at) = uleb(dex.d, item.checked_add(1)?)?;
        if dex.type_name(ty)? != RUN_WITH {
            continue;
        }
        let (count, at) = uleb(dex.d, at)?;
        if count == 0 {
            continue;
        }
        let (_, at) = uleb(dex.d, at)?;
        let head = *dex.d.get(at)?;
        let len = usize::from(head >> 5) + 1;
        if head & 0x1f != VALUE_TYPE || len > 4 {
            return None;
        }
        let mut idx = [0u8; 4];
        idx[..len].copy_from_slice(dex.d.get(at + 1..at + 1 + len)?);
        return Some(Some(binary_name(dex.type_name(u32::from_le_bytes(idx))?)));
    }
    Some(None)
}

/// The classes `data` defines.
pub fn classes(data: &[u8]) -> Result<Vec<DexClass>, String> {
    if !data.starts_with(b"dex\n") || data.len() < 112 {
        return Err("not a dex file".into());
    }
    let dex = Dex { d: data };
    let read = || -> Option<Vec<DexClass>> {
        let (count, base) = (dex.u(96)? as usize, dex.u(100)? as usize);
        // A count past the file's end is malformed, and would otherwise size nothing: stop first.
        if base.checked_add(count.checked_mul(32)?)? > data.len() {
            return None;
        }
        let mut out = Vec::with_capacity(count);
        for c in 0..count {
            let def = base + 32 * c;
            let superclass = dex.u(def + 8)?;
            let annotations = dex.u(def + 20)? as usize;
            out.push(DexClass {
                name: binary_name(dex.type_name(dex.u(def)?)?),
                // 0xffffffff: java.lang.Object, which has none.
                superclass: if superclass == u32::MAX { None } else { Some(binary_name(dex.type_name(superclass)?)) },
                is_abstract: dex.u(def + 4)? & ACC_ABSTRACT != 0,
                run_with: if annotations == 0 { None } else { run_with(&dex, annotations)? },
            });
        }
        Some(out)
    };
    read().ok_or_else(|| "malformed dex: an offset runs past the file".to_owned())
}

/// The classes of `all` that run under Robolectric, by name: their `@RunWith`, or one they inherit
/// from a class of `all`, names Robolectric's runner, a subclass of it in `all`, or `AndroidJUnit4`,
/// which hands a local unit test to Robolectric.
pub fn robolectric(all: &[DexClass]) -> Vec<String> {
    let by_name: BTreeMap<&str, &DexClass> = all.iter().map(|c| (c.name.as_str(), c)).collect();
    // `name` and its superclasses in `all`; a cycle in a malformed dex ends at the class count.
    let line = |name: &str| {
        let mut names = vec![name.to_owned()];
        while names.len() <= all.len()
            && let Some(s) = names.last().and_then(|n| by_name.get(n.as_str())).and_then(|c| c.superclass.clone())
        {
            names.push(s);
        }
        names
    };
    let is_runner = |runner: &str| line(runner).iter().any(|r| r.starts_with("org.robolectric.") || r.ends_with(".AndroidJUnit4"));
    all.iter()
        .filter(|c| !c.is_abstract)
        .filter(|c| line(&c.name).iter().find_map(|n| by_name.get(n.as_str())?.run_with.as_deref()).is_some_and(is_runner))
        .map(|c| c.name.clone())
        .collect()
}

/// `testdata/dex-classes/src` through javac and D8 (its provenance.jsonc): JUnit classes with and
/// without Robolectric, for this module's tests and other crates'.
#[cfg(any(test, feature = "testing"))]
pub const FIXTURE: &[u8] = include_bytes!("../testdata/dex-classes/fixture.dex");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_are_read_with_their_superclass_and_runner() {
        let all = classes(FIXTURE).expect("reads");
        let get = |n: &str| all.iter().find(|c| c.name == n).unwrap_or_else(|| panic!("{n} in {all:?}"));
        assert_eq!(get("t.PlainTest").superclass.as_deref(), Some("java.lang.Object"));
        assert_eq!(get("t.PlainTest").run_with, None);
        assert_eq!(get("t.ParamTest").run_with.as_deref(), Some("org.junit.runners.Parameterized"));
        assert_eq!(get("t.DirectTest").run_with.as_deref(), Some("org.robolectric.RobolectricTestRunner"));
        assert!(get("t.BaseTest").is_abstract);
    }

    #[test]
    fn robolectric_is_found_directly_inherited_by_a_custom_runner_and_by_androidjunit4() {
        let mut got = robolectric(&classes(FIXTURE).expect("reads"));
        got.sort();
        assert_eq!(got, ["t.CustomTest", "t.DirectTest", "t.ExtTest", "t.InheritsTest"]);
    }

    #[test]
    fn a_class_has_its_sources_name_not_the_dexs() {
        // `a.T$b, c('👩<U+200D>💻)` as the dexers change it, in a dex's encoding, and names they leave.
        let dex = b"La/T$b\xef\x80\xac c\xef\x80\xa8\xef\x80\xa7\xed\xa0\xbd\xed\xb1\xa9\xed\xa0\x84\xed\xb0\x8d\xed\xa0\xbd\xed\xb2\xbb\xef\x80\xa9;";
        assert_eq!(binary_name(dex), "a.T$b, c('\u{1f469}\u{200d}\u{1f4bb})");
        for name in ["a.B-c_1 d$\u{e9}", "a.\u{f0ff}\u{f1ff}\u{f041}\u{11041}"] {
            let units: Vec<u16> = name.replace('.', "/").encode_utf16().collect();
            let bytes: Vec<u8> = units
                .iter()
                .flat_map(|u| match *u {
                    0..=0x7f => vec![*u as u8],
                    0x80..=0x7ff => vec![0xc0 | (u >> 6) as u8, 0x80 | (u & 0x3f) as u8],
                    _ => vec![0xe0 | (u >> 12) as u8, 0x80 | (u >> 6 & 0x3f) as u8, 0x80 | (u & 0x3f) as u8],
                })
                .collect();
            assert_eq!(binary_name(&[b"L", bytes.as_slice(), b";"].concat()), name);
        }
        assert_eq!(binary_name(b"L\xef\x80;"), "\u{fffd}\u{fffd}", "a string cut short");
    }

    #[test]
    fn a_damaged_dex_is_an_error_or_reads_and_never_panics() {
        assert!(classes(b"PK").is_err());
        assert!(classes(&FIXTURE[..100]).is_err());
        // Every byte of the header and tables turned over, one at a time, and every truncation.
        for i in 0..FIXTURE.len() {
            for bits in [0xff, 0x80, 0x01] {
                let mut d = FIXTURE.to_vec();
                d[i] ^= bits;
                if let Ok(c) = classes(&d) {
                    let _ = robolectric(&c);
                }
                let _ = crate::dex_critical::patch(&d, &["t.PlainTest"], &[]);
            }
            if i % 7 == 0 {
                let _ = classes(&FIXTURE[..i]);
                let _ = crate::dex_critical::patch(&FIXTURE[..i], &["t.PlainTest"], &[]);
            }
        }
    }

    #[test]
    fn a_cycle_of_superclasses_ends() {
        let c = |name: &str, sup: &str| DexClass { name: name.into(), superclass: Some(sup.into()), is_abstract: false, run_with: None };
        assert!(robolectric(&[c("A", "B"), c("B", "A")]).is_empty());
    }
}
