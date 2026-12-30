//! An object file for LLVM to disassemble, and random words to put in one.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::Path;

use crate::compare::{KINDS, words};

/// `all.o` in `dir`: an arm64 ELF object whose `.text` is every distinct word there, ascending.
pub fn write(dir: &Path) -> Result<(), Box<dyn Error>> {
    let text: Vec<u8> = words(dir)?.keys().flat_map(|w| w.to_le_bytes()).collect();
    let names = b"\0.text\0.shstrtab\0";
    let mut out = vec![0u8; 64];
    let put = |out: &mut Vec<u8>, at: usize, bytes: &[u8]| out[at..at + bytes.len()].copy_from_slice(bytes);
    // Identification, ET_REL, EM_AARCH64, the header's and a section header's size, 3 sections.
    put(&mut out, 0, b"\x7fELF\x02\x01\x01");
    for (at, value) in [(16, 1u16), (18, 183), (20, 1), (52, 64), (58, 64), (60, 3), (62, 2)] {
        put(&mut out, at, &value.to_le_bytes());
    }
    let text_at = out.len();
    out.extend(&text);
    let names_at = out.len();
    out.extend(names);
    out.resize(out.len().next_multiple_of(8), 0);
    let headers = out.len() as u64;
    put(&mut out, 40, &headers.to_le_bytes());
    // (name, type, flags, offset, size)
    for (name, kind, flags, at, size) in [(0u32, 0u32, 0u64, 0, 0), (1, 1, 6, text_at, text.len()), (7, 3, 0, names_at, names.len())] {
        out.extend(name.to_le_bytes());
        out.extend(kind.to_le_bytes());
        for field in [flags, 0, at as u64, size as u64, 0, 4, 0] {
            out.extend(field.to_le_bytes());
        }
    }
    std::fs::write(dir.join("all.o"), out)?;
    Ok(())
}

/// Every word one bit away from a sample of the image's, about `count` of them: the neighbors of real
/// instructions, where a decoder accepts too much or too little. SVE's and SME's part is left out.
pub fn neighbors(image: &Path, dir: &Path, count: usize) -> Result<(), Box<dyn Error>> {
    let all = words(image)?;
    let step = (all.len() * 32 / count.max(1)).max(1);
    let found: BTreeSet<u32> =
        all.keys().step_by(step).flat_map(|w| (0..32).map(move |b| w ^ 1 << b)).filter(|w| !matches!((w >> 25) & 15, 0 | 2)).collect();
    synthetic(dir, &found)
}

/// The first `count` pseudorandom words from `seed` that we decode.
pub fn random(dir: &Path, count: usize, seed: u64) -> Result<(), Box<dyn Error>> {
    let mut state = seed | 1;
    let mut found = BTreeSet::new();
    while found.len() < count {
        // xorshift64*
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        let word = (state.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) as u32;
        if simee_emu_a64dec::decode(word).is_some() {
            found.insert(word);
        }
    }
    synthetic(dir, &found)
}

/// Writes `found` as if the image's libraries held each once, for `object` and `compare`.
fn synthetic(dir: &Path, found: &BTreeSet<u32>) -> Result<(), Box<dyn Error>> {
    std::fs::create_dir_all(dir)?;
    for kind in KINDS {
        let records: Vec<u8> = if kind == "native" {
            found.iter().flat_map(|w| w.to_le_bytes().into_iter().chain(1u64.to_le_bytes())).collect()
        } else {
            Vec::new()
        };
        std::fs::write(dir.join(format!("{kind}.words")), records)?;
    }
    Ok(())
}
