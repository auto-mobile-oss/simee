//! Our decoder against a second one, over every opcode with every prefix and addressing form.

mod second;

use std::collections::{BTreeMap, HashSet};

use second::{Verdict, compare};
use simee_emu_x86dec::{Mode, Model, decode};

#[test]
fn agrees_with_a_second_decoder() {
    let mut differ: BTreeMap<String, (usize, Vec<u8>, String)> = BTreeMap::new();
    let mut n = 0u64;
    let mut seen = HashSet::new();
    for mode in [Mode::Bits64, Mode::Bits32] {
        encodings(mode, |bytes| {
            n += 1;
            if let Ok(i) = decode(&Model::ANDROID, mode, bytes, 0x1000) {
                seen.insert(i.form());
            }
            if let Verdict::Differ(why) = compare(&Model::ANDROID, mode, bytes, 0x1000) {
                let key = why.split(" [").next().unwrap_or(&why).to_string();
                let e = differ.entry(format!("{mode:?} {key}")).or_insert((0, bytes.to_vec(), why.clone()));
                e.0 += 1;
            }
        });
    }
    eprintln!("{n} encodings, {} forms", seen.len());
    for (n, b, k) in differ.values() {
        eprintln!("{n:6} {k}  {b:02x?}");
    }
    assert!(differ.is_empty());
}

/// Every opcode of the four maps under each prefix set, with every addressing form.
fn encodings(mode: Mode, mut check: impl FnMut(&[u8])) {
    let legacy: &[&[u8]] =
        &[&[], &[0x66], &[0xf2], &[0xf3], &[0xf0], &[0x67], &[0x64], &[0x2e], &[0x66, 0xf3], &[0x66, 0xf2], &[0xf0, 0x66]];
    let rex: &[&[u8]] = if mode == Mode::Bits64 { &[&[], &[0x40], &[0x48], &[0x41], &[0x4f]] } else { &[&[]] };
    let maps: &[&[u8]] = &[&[], &[0x0f], &[0x0f, 0x38], &[0x0f, 0x3a]];
    let mut modrm: Vec<[u8; 2]> = Vec::new();
    for reg in 0..8u8 {
        for (rm, sib) in
            [(0x00, 0x11), (0x04, 0x25), (0x04, 0x8b), (0x04, 0xcd), (0x05, 0x11), (0x43, 0xf0), (0x44, 0x24), (0x86, 0x10), (0x84, 0x7e)]
        {
            modrm.push([rm | reg << 3, sib]);
        }
        for rm in 0..8u8 {
            modrm.push([0xc0 | reg << 3 | rm, 0x11]);
        }
    }
    let mut bytes = Vec::with_capacity(32);
    for (l, r, m) in legacy.iter().flat_map(|l| rex.iter().flat_map(move |r| maps.iter().map(move |m| (l, r, m)))) {
        for op in 0..=255u8 {
            // A prefix, not an opcode: with REX before it, that REX means nothing.
            let prefix = matches!(op, 0x26 | 0x2e | 0x36 | 0x3e | 0x64..=0x67 | 0xf0 | 0xf2 | 0xf3)
                || mode == Mode::Bits64 && matches!(op, 0x40..=0x4f);
            if m.is_empty() && prefix {
                continue;
            }
            for tail in &modrm {
                bytes.clear();
                for part in [*l, *r, *m, &[op], tail, &[0x92, 0x33, 0x44, 0xd5, 0x66, 0x77, 0x08, 0x19, 0x2a]] {
                    bytes.extend_from_slice(part);
                }
                check(&bytes);
            }
        }
    }
}
