//! `@CriticalNative` methods called as `@FastNative` ones (#4486, docs/research/host-art.md
//! section 9), in the dex files of a jar's bytes.
//!
//! layoutlib's host `libandroid_runtime` builds its graphics natives for HotSpot, which ignores
//! `@CriticalNative`, so they take `(JNIEnv*, jclass, ...)`. ART calls a `@CriticalNative` method
//! without those two arguments, so they arrive shifted and the native crashes. Its core natives
//! (`Parcel`, ...) are real `@CriticalNative` and stay so. For each method of a class named by a
//! prefix whose annotation set is exactly `{@CriticalNative}`, [`patch`] points the method at an
//! existing `{@FastNative}` set of the same dex: the same arguments as plain JNI, so the native
//! gets what it expects. The dex checksum and SHA-1 signature are recomputed.
//!
//! A prefix is a binary class name (`android.graphics.Paint`); it covers nested classes too.

use sha1_smol::Sha1;

const CRITICAL: &[u8] = b"Ldalvik/annotation/optimization/CriticalNative;";
const FAST: &[u8] = b"Ldalvik/annotation/optimization/FastNative;";

/// What [`patch`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patched {
    /// The new dex bytes; `None` when nothing needed to change (or nothing could).
    pub dex: Option<Vec<u8>>,
    /// Methods pointed at the `@FastNative` set.
    pub changed: usize,
    /// Methods that should have been and weren't: the dex has no `@FastNative` set to point at.
    pub left: usize,
}

pub(crate) struct Dex<'a> {
    pub(crate) d: &'a [u8],
}

pub(crate) fn uleb(data: &[u8], mut off: usize) -> Option<(u32, usize)> {
    let (mut result, mut shift) = (0u32, 0);
    loop {
        let b = *data.get(off)?;
        off += 1;
        result |= u32::from(b & 0x7f).checked_shl(shift)?;
        shift += 7;
        if b & 0x80 == 0 {
            return Some((result, off));
        }
        if shift > 35 {
            return None;
        }
    }
}

impl Dex<'_> {
    pub(crate) fn u(&self, off: usize) -> Option<u32> {
        self.d.get(off..off + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn string(&self, idx: u32) -> Option<&[u8]> {
        let off = self.u(self.u(60)? as usize + 4 * idx as usize)? as usize;
        let (_, start) = uleb(self.d, off)?;
        let len = self.d.get(start..)?.iter().position(|b| *b == 0)?;
        self.d.get(start..start + len)
    }

    pub(crate) fn type_name(&self, idx: u32) -> Option<&[u8]> {
        self.string(self.u(self.u(68)? as usize + 4 * idx as usize)?)
    }

    fn method_name(&self, idx: u32) -> Option<&[u8]> {
        self.string(self.u(self.u(92)? as usize + 8 * idx as usize + 4)?)
    }

    /// The (visibility, type descriptor) of each annotation of the set at `set_off`.
    fn set_types(&self, set_off: u32) -> Option<Vec<(u8, &[u8])>> {
        let set_off = set_off as usize;
        let n = self.u(set_off)? as usize;
        let mut out = Vec::with_capacity(n.min(8));
        for i in 0..n {
            let item = self.u(set_off + 4 + 4 * i)? as usize;
            let (t, _) = uleb(self.d, item + 1)?;
            out.push((*self.d.get(item)?, self.type_name(t)?));
        }
        Some(out)
    }
}

/// Adler-32, the dex header's checksum.
fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for byte in chunk {
            a += u32::from(*byte);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

/// Points the `@CriticalNative` methods of the classes `prefixes` name at the dex's own
/// `@FastNative` annotation set, less the (class, method) pairs in `real`, whose natives take no
/// `JNIEnv*` anywhere. A buffer that isn't a dex file, or has no such method, comes
/// back with `dex: None`; a malformed one is refused.
pub fn patch(data: &[u8], prefixes: &[&str], real: &[(&str, &str)]) -> Result<Patched, String> {
    let nothing = Patched { dex: None, changed: 0, left: 0 };
    if !data.starts_with(b"dex\n") {
        return Ok(nothing);
    }
    let bad = || "malformed dex: an offset runs past the file".to_owned();
    if data.len() < 112 {
        return Err(bad());
    }
    let dex = Dex { d: data };
    let class_defs_size = dex.u(96).ok_or_else(bad)? as usize;
    let class_defs_off = dex.u(100).ok_or_else(bad)? as usize;
    let mut fast_set: Option<u32> = None;
    let mut targets: Vec<usize> = Vec::new();
    for c in 0..class_defs_size {
        let cdef = class_defs_off + 32 * c;
        let ann_dir = dex.u(cdef + 20).ok_or_else(bad)? as usize;
        if ann_dir == 0 {
            continue;
        }
        let ty = dex.type_name(dex.u(cdef).ok_or_else(bad)?).ok_or_else(bad)?;
        let name: String =
            String::from_utf8_lossy(ty.strip_prefix(b"L").and_then(|t| t.strip_suffix(b";")).unwrap_or(ty)).replace('/', ".");
        let wanted = prefixes.iter().any(|p| name == *p || name.strip_prefix(p).is_some_and(|rest| rest.starts_with('$')));
        let fields = dex.u(ann_dir + 4).ok_or_else(bad)? as usize;
        let methods = dex.u(ann_dir + 8).ok_or_else(bad)? as usize;
        let base = ann_dir + 16 + 8 * fields;
        for m in 0..methods {
            let entry = base + 8 * m;
            let set_off = dex.u(entry + 4).ok_or_else(bad)?;
            let types = dex.set_types(set_off).ok_or_else(bad)?;
            if types.len() == 1 && types[0] == (0, FAST) && fast_set.is_none() {
                fast_set = Some(set_off);
            }
            if wanted && types.len() == 1 && types[0] == (0, CRITICAL) {
                let method = dex.method_name(dex.u(entry).ok_or_else(bad)?).ok_or_else(bad)?;
                if !real.iter().any(|(c, m)| *c == name && m.as_bytes() == method) {
                    targets.push(entry + 4);
                }
            }
        }
    }
    if targets.is_empty() {
        return Ok(nothing);
    }
    let Some(fast) = fast_set else {
        return Ok(Patched { dex: None, changed: 0, left: targets.len() });
    };
    let mut out = data.to_vec();
    for t in &targets {
        out[*t..*t + 4].copy_from_slice(&fast.to_le_bytes());
    }
    let sig = Sha1::from(&out[32..]).digest().bytes();
    out[12..32].copy_from_slice(&sig);
    let sum = adler32(&out[12..]);
    out[8..12].copy_from_slice(&sum.to_le_bytes());
    Ok(Patched { dex: Some(out), changed: targets.len(), left: 0 })
}

/// Whether `data`'s Adler-32 checksum and SHA-1 signature are right: what [`patch`] restores.
pub fn header_ok(data: &[u8]) -> bool {
    data.len() >= 32 && data[8..12] == adler32(&data[12..]).to_le_bytes() && data[12..32] == Sha1::from(&data[32..]).digest().bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &[u8] = include_bytes!("../testdata/dex-critical/fixture.dex");

    /// The annotation set each `class.method` of the dex points at, as the visible types.
    fn sets(data: &[u8]) -> Vec<(String, Vec<String>)> {
        let dex = Dex { d: data };
        let mut out = Vec::new();
        let n = dex.u(96).expect("n") as usize;
        let off = dex.u(100).expect("off") as usize;
        for c in 0..n {
            let cdef = off + 32 * c;
            let ann = dex.u(cdef + 20).expect("ann") as usize;
            if ann == 0 {
                continue;
            }
            let name = String::from_utf8_lossy(dex.type_name(dex.u(cdef).expect("t")).expect("name")).into_owned();
            let fields = dex.u(ann + 4).expect("f") as usize;
            let methods = dex.u(ann + 8).expect("m") as usize;
            for m in 0..methods {
                let entry = ann + 16 + 8 * fields + 8 * m;
                let set = dex.u(entry + 4).expect("set");
                let types = dex
                    .set_types(set)
                    .expect("types")
                    .iter()
                    .map(|(_, t)| String::from_utf8_lossy(t).rsplit('/').next().unwrap_or("").to_owned())
                    .collect();
                out.push((format!("{name}#{}", dex.u(entry).expect("method idx")), types));
            }
        }
        out
    }

    fn count(data: &[u8], class_prefix: &str, annotation: &str) -> usize {
        sets(data).iter().filter(|(c, t)| c.starts_with(class_prefix) && t.len() == 1 && t[0] == annotation).count()
    }

    #[test]
    fn the_fixture_is_what_the_test_expects() {
        assert!(header_ok(FIXTURE));
        assert_eq!(count(FIXTURE, "Landroid/graphics/Fixture;", "CriticalNative;"), 2);
        assert_eq!(count(FIXTURE, "Landroid/graphics/Fixture;", "FastNative;"), 1);
        assert_eq!(count(FIXTURE, "Landroid/graphics/Fixture$Inner;", "CriticalNative;"), 1);
        assert_eq!(count(FIXTURE, "Lother/Thing;", "CriticalNative;"), 1);
    }

    #[test]
    fn a_named_class_and_its_nested_classes_are_repointed_and_the_header_is_right_again() {
        let p = patch(FIXTURE, &["android.graphics.Fixture"], &[]).expect("patches");
        assert_eq!((p.changed, p.left), (3, 0), "two in the class and one in its nested class");
        let out = p.dex.expect("changed");
        assert_eq!(out.len(), FIXTURE.len());
        assert!(header_ok(&out), "checksum and signature recomputed");
        assert!(!header_ok(&{
            let mut broken = out.clone();
            broken[40] ^= 1;
            broken
        }));
        assert_eq!(count(&out, "Landroid/graphics/Fixture;", "CriticalNative;"), 0);
        assert_eq!(count(&out, "Landroid/graphics/Fixture;", "FastNative;"), 3, "the two now point at the one that was there");
        assert_eq!(count(&out, "Landroid/graphics/Fixture$Inner;", "FastNative;"), 1);
        assert_eq!(count(&out, "Lother/Thing;", "CriticalNative;"), 1, "a class that isn't named stays critical");
    }

    #[test]
    fn a_method_whose_native_is_critical_everywhere_stays_so() {
        let real = &[("android.graphics.Fixture", "crit1"), ("android.graphics.Fixture", "innerCrit"), ("other.Thing", "crit2")];
        let p = patch(FIXTURE, &["android.graphics.Fixture"], real).expect("patches");
        assert_eq!((p.changed, p.left), (2, 0), "crit2 and the nested class's, named by neither pair");
        let out = p.dex.expect("changed");
        assert_eq!(count(&out, "Landroid/graphics/Fixture;", "CriticalNative;"), 1);
        assert!(header_ok(&out));
    }

    #[test]
    fn a_prefix_is_a_class_not_a_string_prefix() {
        // `android.graphics.Fix` is not `android.graphics.Fixture`.
        let p = patch(FIXTURE, &["android.graphics.Fix"], &[]).expect("patches");
        assert_eq!((p.changed, p.dex), (0, None));
        let p = patch(FIXTURE, &["other.Thing"], &[]).expect("patches");
        assert_eq!(p.changed, 1);
    }

    #[test]
    fn with_no_fast_native_set_to_point_at_the_methods_are_counted_as_left() {
        // Point the dex's only @FastNative method at its @CriticalNative neighbor's set first: no
        // set is left that holds exactly {@FastNative}.
        let dex = Dex { d: FIXTURE };
        let mut data = FIXTURE.to_vec();
        let n = dex.u(96).expect("n") as usize;
        let off = dex.u(100).expect("off") as usize;
        let mut crit_set = None;
        let mut fast_entry = None;
        for c in 0..n {
            let cdef = off + 32 * c;
            let ann = dex.u(cdef + 20).expect("ann") as usize;
            if ann == 0 {
                continue;
            }
            let fields = dex.u(ann + 4).expect("f") as usize;
            for m in 0..dex.u(ann + 8).expect("m") as usize {
                let entry = ann + 16 + 8 * fields + 8 * m + 4;
                let set = dex.u(entry).expect("set");
                let t = dex.set_types(set).expect("types");
                if t == [(0, CRITICAL)] {
                    crit_set = Some(set);
                }
                if t == [(0, FAST)] {
                    fast_entry = Some(entry);
                }
            }
        }
        data[fast_entry.expect("fast")..fast_entry.expect("fast") + 4].copy_from_slice(&crit_set.expect("crit").to_le_bytes());
        let p = patch(&data, &["android.graphics.Fixture"], &[]).expect("patches");
        assert_eq!(
            (p.dex, p.changed, p.left),
            (None, 0, 4),
            "the three of the class (the former @FastNative one now critical too) and the nested class's"
        );
    }

    #[test]
    fn what_is_not_a_dex_is_left_alone_and_a_truncated_one_is_refused() {
        assert_eq!(patch(b"PK\x03\x04", &["a"], &[]).expect("not dex"), Patched { dex: None, changed: 0, left: 0 });
        assert!(patch(&FIXTURE[..60], &["android.graphics.Fixture"], &[]).is_err());
        let mut lie = FIXTURE.to_vec();
        lie[96..100].copy_from_slice(&1_000_000u32.to_le_bytes());
        assert!(patch(&lie, &["x"], &[]).is_err(), "a class_defs_size past the file is refused, not panicked on");
    }

    #[test]
    fn adler32_matches_the_reference_vectors() {
        assert_eq!(adler32(b""), 1);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }
}
