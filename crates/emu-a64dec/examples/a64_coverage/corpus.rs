//! The test's corpus (`tests/llvm.tsv`): one word of every form, with LLVM's two readings of it.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;

use crate::compare::{listing, words};
use crate::forms::form;

/// `dir` holds synthetic words (`random`), never the image's.
pub fn write(dir: &Path, llvm: &Path, aliased: &Path, out: &Path) -> Result<(), Box<dyn Error>> {
    let (mut plain, mut aliases) = (listing(llvm)?, listing(aliased)?);
    // By form, the word with the smallest hash: any one would do, and this one's registers vary.
    let mut chosen: BTreeMap<String, (u32, u32, String, String)> = BTreeMap::new();
    for (i, word) in words(dir)?.into_keys().enumerate() {
        let a = plain.next().ok_or("LLVM's listing is short")??;
        let b = aliases.next().ok_or("LLVM's aliased listing is short")??;
        let Some(insn) = simee_emu_a64dec::decode(word) else { continue };
        let hash = word.wrapping_mul(0x9e37_79b9).rotate_left(15);
        // Words LLVM reads otherwise (the research document lists them) are left out, as are PC-relative
        // ones' addresses: the test places each at its line's.
        let pc = 4 * i as u64;
        if !crate::text::same(&insn, pc, [&a, &b]) {
            continue;
        }
        let key = form(&insn);
        if chosen.get(&key).is_none_or(|c| hash < c.0) {
            chosen.insert(key, (hash, word, format!("{pc:x}\t{a}"), b));
        }
    }
    let mut text = String::from(
        "# Synthetic words, one of each form, and llvm-objdump's reading of them (Apple LLVM 21, --mattr=+all, with and\n\
         # without -M no-aliases), written by `a64_coverage corpus` (docs/research/arm64-coverage.md).\n\
         # word\taddress\tno-aliases\taliases\n",
    );
    for (_, word, a, b) in chosen.values() {
        text.push_str(&format!("{word:08x}\t{a}\t{b}\n"));
    }
    std::fs::write(out, text)?;
    println!("{} forms", chosen.len());
    Ok(())
}
