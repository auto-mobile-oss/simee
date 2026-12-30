//! Our decoder beside LLVM's, over every distinct word of the image.

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::io::BufRead;
use std::path::Path;

use crate::text;

pub const KINDS: [&str; 5] = ["kernel", "modules", "native", "apk", "oat"];

/// Every distinct word with how often each source has it.
pub fn words(dir: &Path) -> std::io::Result<BTreeMap<u32, [u64; 5]>> {
    let mut all: BTreeMap<u32, [u64; 5]> = BTreeMap::new();
    for (k, kind) in KINDS.iter().enumerate() {
        for record in std::fs::read(dir.join(format!("{kind}.words")))?.as_chunks::<12>().0 {
            let [a, b, c, d, rest @ ..] = *record;
            all.entry(u32::from_le_bytes([a, b, c, d])).or_default()[k] = u64::from_le_bytes(rest);
        }
    }
    Ok(all)
}

/// The instructions of an `llvm-objdump` listing, comments and symbols dropped.
pub fn listing(path: &Path) -> std::io::Result<impl Iterator<Item = std::io::Result<String>>> {
    Ok(std::io::BufReader::new(std::fs::File::open(path)?).lines().filter_map(|line| {
        line.map(|l| {
            let (address, text) = l.trim_start().split_once(':')?;
            u64::from_str_radix(address, 16).ok()?;
            let text = text.trim().replace('\t', " ");
            Some(text.split(" <").next().unwrap_or("").split(" //").next().unwrap_or("").trim().to_string())
        })
        .transpose()
    }))
}

/// `llvm` is `llvm-objdump -d --no-show-raw-insn --mattr=+all -M no-aliases` of an object holding
/// the distinct words in ascending order, and `aliased` the same without `-M no-aliases`.
pub fn run(dir: &Path, llvm: &Path, aliased: &Path) -> Result<(), Box<dyn Error>> {
    let all = words(dir)?;
    let (mut plain, mut aliases) = (listing(llvm)?, listing(aliased)?);
    // By class of disagreement and operation: distinct words, occurrences, one example.
    let mut report: HashMap<(&str, String), (u64, u64, String)> = HashMap::new();
    let mut totals: BTreeMap<&str, [u64; 5]> = BTreeMap::new();
    for (i, (&word, counts)) in all.iter().enumerate() {
        let theirs = plain.next().ok_or("LLVM's listing is short")??;
        let other = aliases.next().ok_or("LLVM's aliased listing is short")??;
        let llvm_name = theirs.split(' ').next().unwrap_or("");
        let pc = 4 * i as u64;
        let ours = simee_emu_a64dec::decode(word);
        let class = match &ours {
            None if llvm_name == "<unknown>" => "neither",
            None if (word >> 25) & 15 == 2 || (word >> 25) & 15 == 0 => "llvm-only-sve",
            None => "llvm-only",
            Some(_) if llvm_name == "<unknown>" => "ours-only",
            Some(insn) if text::same(insn, pc, [&theirs, &other]) => "same",
            Some(insn) if text::name(insn) == llvm_name => "operands",
            Some(_) => "name",
        };
        let total = totals.entry(class).or_default();
        for (t, c) in total.iter_mut().zip(counts) {
            *t += c;
        }
        if class != "same" && class != "neither" {
            let key = match &ours {
                None => llvm_name.to_string(),
                Some(insn) => text::name(insn),
            };
            let entry = report.entry((class, key)).or_insert_with(|| {
                let ours = ours.as_ref().map_or("-".into(), |insn| text::text(insn, pc));
                (0, 0, format!("{word:08x}\tllvm: {theirs}\tours: {ours}"))
            });
            entry.0 += 1;
            entry.1 += counts.iter().sum::<u64>();
        }
    }
    println!("distinct\t{}", all.len());
    for (class, total) in &totals {
        println!("class\t{class}\t{}\t{total:?}", total.iter().sum::<u64>());
    }
    let mut report: Vec<_> = report.into_iter().collect();
    report.sort_by_key(|((class, _), (_, n, _))| (*class, std::cmp::Reverse(*n)));
    for ((class, key), (distinct, n, example)) in report {
        println!("{class}\t{key}\t{distinct}\t{n}\t{example}");
    }
    Ok(())
}
