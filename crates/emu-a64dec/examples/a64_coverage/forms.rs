//! How many forms the image holds, and how few make up most of it.

use std::collections::HashMap;
use std::error::Error;
use std::path::Path;

use simee_emu_a64dec::{Args, Insn, decode};

use crate::compare::{KINDS, words};

/// An operation with the shape and sizes of its operands, but not their values.
pub fn form(insn: &Insn) -> String {
    let flags = |list: &[(&str, bool)]| list.iter().filter(|f| f.1).map(|f| format!(" {}", f.0)).collect::<String>();
    let gpr = |sf: bool| if sf { "x" } else { "w" };
    let addr = |a: &simee_emu_a64dec::Addr| format!("{a:?}").split(' ').next().unwrap_or("").to_string();
    let shape = match insn.args {
        Args::None | Args::Imm { .. } | Args::Adr { .. } | Args::Branch { .. } | Args::CondBranch { .. } => String::new(),
        Args::Imm2 { sf, .. } => format!("{} imm", gpr(sf)),
        Args::MovWide { sf, .. } | Args::Bitfield { sf, .. } | Args::Extr { sf, .. } | Args::Regs { sf, .. } => gpr(sf).into(),
        Args::Shifted { sf, .. } => format!("{} shifted", gpr(sf)),
        Args::Extended { sf, .. } => format!("{} extended", gpr(sf)),
        Args::CondSelect { sf, .. } | Args::CondCompare { sf, .. } | Args::CompareBranch { sf, .. } => gpr(sf).into(),
        Args::CondCompareImm { sf, .. } => format!("{} imm", gpr(sf)),
        Args::FlagInsert { .. } | Args::TestBranch { .. } | Args::BranchReg { .. } => String::new(),
        Args::SysReg { .. } | Args::Sys { .. } | Args::PState { .. } => String::new(),
        Args::Mem { size, sf, vector, addr: a, .. } | Args::Pair { size, sf, vector, addr: a, .. } => {
            format!("{size:?}{} {}", flags(&[("x", sf && !vector), ("vector", vector)]), addr(&a))
        }
        Args::Prefetch { addr: a, .. } => addr(&a),
        Args::Exclusive { size, .. } => format!("{size:?}"),
        Args::Atomic { size, acquire, release, .. } => format!("{size:?}{}", flags(&[("acquire", acquire), ("release", release)])),
        Args::Structure { size, q, count, lane, addr: a, .. } => {
            format!("{size:?}x{count}{} {}", flags(&[("q", q && lane.is_none()), ("lane", lane.is_some())]), addr(&a))
        }
        Args::Fp { size, .. } | Args::FpCondCompare { size, .. } | Args::FpSelect { size, .. } | Args::FpImm { size, .. } => {
            format!("{size:?}")
        }
        Args::FpCompare { size, zero, .. } => format!("{size:?}{}", flags(&[("zero", zero)])),
        Args::FpConvert { from, to, .. } => format!("{from:?} to {to:?}"),
        Args::FpInt { sf, size, fbits, top, .. } => format!("{size:?} {}{}", gpr(sf), flags(&[("fixed", fbits != 0), ("top", top)])),
        Args::Lane { size, q, sf, .. } => format!("{size:?}{}", flags(&[("q", q), ("x", sf)])),
        Args::Vec { size, q, scalar, .. } => format!("{size:?}{}", flags(&[("q", q), ("scalar", scalar)])),
        Args::VecImm { size, q, scalar, .. } => format!("{size:?} imm{}", flags(&[("q", q), ("scalar", scalar)])),
        Args::VecElem { size, q, scalar, .. } => format!("{size:?} element{}", flags(&[("q", q), ("scalar", scalar)])),
    };
    format!("{} {shape}", insn.op.name()).trim_end().to_string()
}

/// Writes `forms.tsv` to `out` (a row per form: its feature, and its count in each source) and prints
/// the totals.
pub fn run(dir: &Path, out: &Path) -> Result<(), Box<dyn Error>> {
    let mut forms: HashMap<String, (String, [u64; 5])> = HashMap::new();
    let mut undecoded = [0u64; 5];
    let mut total = [0u64; 5];
    for (word, counts) in words(dir)? {
        for (t, c) in total.iter_mut().zip(counts) {
            *t += c;
        }
        match decode(word) {
            Some(insn) => {
                let row = forms.entry(form(&insn)).or_insert_with(|| (format!("{:?}", insn.feature()), [0; 5]));
                for (r, c) in row.1.iter_mut().zip(counts) {
                    *r += c;
                }
            }
            None => {
                for (u, c) in undecoded.iter_mut().zip(counts) {
                    *u += c;
                }
            }
        }
    }
    let mut forms: Vec<_> = forms.into_iter().collect();
    let sum = |c: &[u64; 5]| c.iter().sum::<u64>();
    forms.sort_by(|a, b| sum(&b.1.1).cmp(&sum(&a.1.1)).then_with(|| a.0.cmp(&b.0)));
    let mut table = format!("form\tfeature\t{}\n", KINDS.join("\t"));
    for (name, (feature, counts)) in &forms {
        let counts: Vec<String> = counts.iter().map(u64::to_string).collect();
        table.push_str(&format!("{name}\t{feature}\t{}\n", counts.join("\t")));
    }
    std::fs::write(out, table)?;
    println!("source\twords\tundecoded\tforms\t90%\t99%\t99.9%\t99.99%");
    let columns = (0..KINDS.len()).map(|k| (KINDS[k], vec![k])).chain([("all", (0..KINDS.len()).collect())]);
    for (name, kinds) in columns {
        let of = |c: &[u64; 5]| kinds.iter().map(|&k| c[k]).sum::<u64>();
        let mut counts: Vec<u64> = forms.iter().map(|f| of(&f.1.1)).filter(|&n| n > 0).collect();
        counts.sort_by(|a, b| b.cmp(a));
        let decoded: u64 = counts.iter().sum();
        let head = |share: f64| {
            let mut seen = 0;
            counts
                .iter()
                .take_while(|&&n| {
                    let before = seen;
                    seen += n;
                    (before as f64) < share * decoded as f64
                })
                .count()
        };
        println!(
            "{name}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            of(&total),
            of(&undecoded),
            counts.len(),
            head(0.9),
            head(0.99),
            head(0.999),
            head(0.9999)
        );
    }
    let mut features: HashMap<&str, (u64, u64)> = HashMap::new();
    for (_, (feature, counts)) in &forms {
        let f = features.entry(feature.as_str()).or_default();
        f.0 += 1;
        f.1 += sum(counts);
    }
    let mut features: Vec<_> = features.into_iter().collect();
    features.sort_by_key(|f| std::cmp::Reverse(f.1.1));
    for (feature, (forms, n)) in features {
        println!("feature\t{feature}\t{forms}\t{n}");
    }
    Ok(())
}
