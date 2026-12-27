//! ART's `.vdex` file, written so the runtime trusts a jar's dex files as they are (#4718).
//!
//! `dex2oat` leaves a vdex with what it found out about the classes of a jar. ART takes one with no compiled
//! code too, from a `<jar's name>.dm` beside the jar (a zip, [`IN_DM`] in it), and then skips two passes over every byte of the dex at each start: the
//! structure check and the Adler-32 sum. The vdex here says nothing about any class (each is marked not
//! verified), so ART verifies a class when it is first used, exactly as without the file. It takes no
//! `dex2oat`, which the macOS runtime doesn't have, and a few bytes per class.
//!
//! Only for dex this host just made: a damaged file would be read unchecked. The CRC-32 the zip has for
//! each dex is compared by ART, so a vdex left beside another jar is ignored.
//!
//! The format (`art/runtime/vdex_file.h`, version 027 in Android 15 and 16): a header, sections of kind,
//! offset and size, then the checksums and the verifier's data. A runtime of another version ignores the file.

/// One `classesN.dex` of a jar, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dex {
    /// The CRC-32 the zip's directory has for it.
    pub crc32: u32,
    /// `class_defs_size` of its header.
    pub classes: u32,
}

/// A dex names its types with 16 bits, so it can't define more classes.
const MAX_CLASSES: u32 = 1 << 16;
const HEADER: usize = 12;
const SECTION: usize = 12;
/// Checksums, dex files (none: they stay in the jar) and the verifier's data.
const SECTIONS: usize = 3;
const NOT_VERIFIED: u32 = u32::MAX;

/// The vdex's name in a `.dm` file. The other place ART looks, `oat/<isa>/<name>.vdex`, won't do: seeing one it
/// goes for the `odex` beside it first, and macOS's runtime aborts there, odex or not.
pub const IN_DM: &str = "primary.vdex";

/// How much of a dex file [`class_count`] reads.
pub const HEAD: u64 = 112;

/// The number of classes a dex file defines, from its first [`HEAD`] bytes; `None` for something else, and for
/// version 041 on, where one file can hold several dex files.
pub fn class_count(head: &[u8]) -> Option<u32> {
    if !head.starts_with(b"dex\n0") || head.get(4..7)? > b"040".as_slice() {
        return None;
    }
    let field = head.get(96..100)?;
    Some(u32::from_le_bytes(field.try_into().ok()?)).filter(|n| *n <= MAX_CLASSES)
}

/// The vdex of a jar holding `dexes`: every class to be verified when it is first used.
pub fn unverified(dexes: &[Dex]) -> Vec<u8> {
    let word = |out: &mut Vec<u8>, n: usize| out.extend(u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes());
    // Per dex: a marker per class, where the checks of the last one end, and a count of no strings.
    let size = |d: &Dex| 4 * (d.classes as usize + 2);
    let sums_at = HEADER + SECTIONS * SECTION;
    let deps_at = sums_at + 4 * dexes.len();
    let deps_size = 4 * dexes.len() + dexes.iter().map(size).sum::<usize>();

    let mut out = Vec::with_capacity(deps_at + deps_size);
    out.extend(b"vdex027\0");
    word(&mut out, SECTIONS);
    for (kind, at, size) in [(0, sums_at, 4 * dexes.len()), (1, 0, 0), (2, deps_at, deps_size)] {
        for n in [kind, at, size] {
            word(&mut out, n);
        }
    }
    for d in dexes {
        out.extend(d.crc32.to_le_bytes());
    }
    // Offsets from here on count from the start of the verifier's data.
    let mut at = 4 * dexes.len();
    for d in dexes {
        word(&mut out, at);
        at += size(d);
    }
    let mut at = 4 * dexes.len();
    for d in dexes {
        for _ in 0..d.classes {
            out.extend(NOT_VERIFIED.to_le_bytes());
        }
        word(&mut out, at + size(d) - 4);
        word(&mut out, 0);
        at += size(d);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(v: &[u8], offset: usize) -> usize {
        u32::from_le_bytes(v[offset..offset + 4].try_into().expect("a word")) as usize
    }

    /// Reads it back the way ART does (`VdexFile::ComputeClassStatus`).
    #[test]
    fn every_class_of_every_dex_is_there_and_not_verified() {
        let dexes = [Dex { crc32: 0x0e12_7d4a, classes: 3 }, Dex { crc32: 7, classes: 0 }, Dex { crc32: 9, classes: 2 }];
        let v = unverified(&dexes);
        assert_eq!(&v[..8], b"vdex027\0");
        assert_eq!(at(&v, 8), 3);
        let section = |i: usize| (at(&v, 12 + 12 * i), at(&v, 16 + 12 * i), at(&v, 20 + 12 * i));
        let (sums, dex, deps) = (section(0), section(1), section(2));
        assert_eq!((sums.0, sums.2), (0, 12));
        assert_eq!(dex, (1, 0, 0), "no dex inside: the jar's are used");
        assert_eq!((deps.0, deps.1 + deps.2), (2, v.len()), "the last section ends the file");
        for (i, d) in dexes.iter().enumerate() {
            assert_eq!(at(&v, sums.1 + 4 * i), d.crc32 as usize);
            let classes = deps.1 + at(&v, deps.1 + 4 * i);
            assert_eq!(classes % 4, 0);
            for c in 0..d.classes as usize {
                assert_eq!(at(&v, classes + 4 * c), NOT_VERIFIED as usize);
            }
            let end = at(&v, classes + 4 * d.classes as usize);
            assert_eq!(at(&v, deps.1 + end), 0, "no strings of its own");
            assert_eq!(deps.1 + end, classes + 4 * d.classes as usize + 4);
        }
    }

    #[test]
    fn a_dex_header_gives_its_classes_and_anything_else_none() {
        let mut head = b"dex\n039\0".to_vec();
        head.resize(112, 0);
        head[96..100].copy_from_slice(&513u32.to_le_bytes());
        assert_eq!(class_count(&head), Some(513));
        assert_eq!(class_count(&head[..99]), None, "cut short");
        head[..8].copy_from_slice(b"dex\n041\0");
        assert_eq!(class_count(&head), None, "a container");
        head[..8].copy_from_slice(b"dex\n040\0");
        head[96..100].copy_from_slice(&(MAX_CLASSES + 1).to_le_bytes());
        assert_eq!(class_count(&head), None, "more than a dex can define");
        assert_eq!(class_count(b"PK\x03\x04"), None);
    }
}
