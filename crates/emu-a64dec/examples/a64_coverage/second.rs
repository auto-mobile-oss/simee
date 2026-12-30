//! `yaxpeax-arm`, the permissively licensed decoder we did not take, over the same words, and both
//! decoders over every word there is.

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::path::Path;

use yaxpeax_arch::{Decoder, U8Reader};
use yaxpeax_arm::armv8::a64::InstDecoder;

use crate::compare::{listing, words};
use crate::text;

fn theirs(decoder: &InstDecoder, word: u32) -> Option<String> {
    decoder.decode(&mut U8Reader::new(&word.to_le_bytes())).ok().map(|i| i.to_string())
}

/// What `yaxpeax-arm` refuses, accepts or names otherwise than LLVM, over the image's words. Words of
/// SVE's and SME's part are counted apart. Operands are not compared: its syntax is its own.
pub fn compare(dir: &Path, llvm: &Path, aliased: &Path) -> Result<(), Box<dyn Error>> {
    let decoder = InstDecoder::default();
    let (mut plain, mut aliases) = (listing(llvm)?, listing(aliased)?);
    // (class, LLVM's name or theirs): distinct words, occurrences, one example.
    let mut report: HashMap<(&str, String), (u64, u64, String)> = HashMap::new();
    let mut totals: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    for (word, counts) in words(dir)? {
        let a = plain.next().ok_or("LLVM's listing is short")??;
        let b = aliases.next().ok_or("LLVM's aliased listing is short")??;
        let name = |line: &str| line.split(' ').next().unwrap_or("").to_string();
        let (a_name, b_name) = (name(&a), name(&b));
        let sve = matches!((word >> 25) & 15, 0 | 2);
        let known = a_name != "<unknown>";
        let found = theirs(&decoder, word);
        let (class, key) = match &found {
            None if !known => ("neither", String::new()),
            None if sve => ("refuses, SVE or SME", a_name.clone()),
            None => ("refuses", a_name.clone()),
            Some(t) if !known => ("accepts what LLVM doesn't", name(t)),
            Some(t) => {
                let t = name(t);
                let ours = simee_emu_a64dec::decode(word).map(|i| text::name(&i));
                if t == a_name || t == b_name || ours.as_deref() == Some(t.as_str()) {
                    ("same name", String::new())
                } else {
                    ("names otherwise", format!("{t} for {b_name}"))
                }
            }
        };
        let n: u64 = counts.iter().sum();
        let total = totals.entry(class).or_default();
        total.0 += 1;
        total.1 += n;
        if !key.is_empty() {
            let example = format!("{word:08x}\t{b}\t{}", found.unwrap_or_default());
            let entry = report.entry((class, key)).or_insert((0, 0, example));
            entry.0 += 1;
            entry.1 += n;
        }
    }
    for (class, (distinct, n)) in &totals {
        println!("class\t{class}\t{distinct}\t{n}");
    }
    let mut report: Vec<_> = report.into_iter().collect();
    report.sort_by_key(|((class, _), (_, n, _))| (*class, std::cmp::Reverse(*n)));
    for ((class, key), (distinct, n, example)) in report {
        println!("{class}\t{key}\t{distinct}\t{n}\t{example}");
    }
    Ok(())
}

/// Decodes all 2^32 words with both, on `threads` threads: how many each takes, and that neither panics.
pub fn sweep(threads: u64) {
    std::panic::set_hook(Box::new(|_| {}));
    let each = (1u64 << 32).div_ceil(threads);
    let totals = std::thread::scope(|scope| {
        let running: Vec<_> = (0..threads)
            .map(|t| {
                scope.spawn(move || {
                    let decoder = InstDecoder::default();
                    let mut counts = [0u64; 4];
                    for word in t * each..((t + 1) * each).min(1 << 32) {
                        let word = word as u32;
                        let ours = std::panic::catch_unwind(|| simee_emu_a64dec::decode(word).is_some());
                        let theirs = std::panic::catch_unwind(|| decoder.decode(&mut U8Reader::new(&word.to_le_bytes())).is_ok());
                        counts[0] += u64::from(ours.as_ref().is_ok_and(|&d| d));
                        counts[1] += u64::from(ours.is_err());
                        counts[2] += u64::from(theirs.as_ref().is_ok_and(|&d| d));
                        counts[3] += u64::from(theirs.is_err());
                    }
                    counts
                })
            })
            .collect();
        running.into_iter().filter_map(|t| t.join().ok()).fold([0; 4], |a, b| std::array::from_fn(|i| a[i] + b[i]))
    });
    let [ours, our_panics, theirs, their_panics] = totals;
    println!("emu-a64dec\t{ours} words\t{our_panics} panics");
    println!("yaxpeax-arm\t{theirs} words\t{their_panics} panics");
}
