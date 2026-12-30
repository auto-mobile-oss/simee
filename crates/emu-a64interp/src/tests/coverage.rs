//! Every form the decoder knows runs: `emu-a64dec`'s corpus of one word per form.

use emu_a64dec::{Args, Feature, Op, decode};

use super::Machine;
use crate::Step;

#[test]
fn every_form_of_an_offered_feature_runs() {
    let corpus = include_str!("../../../emu-a64dec/tests/llvm.tsv");
    let mut ran = 0;
    for line in corpus.lines().filter(|l| !l.starts_with('#')) {
        let field = line.split('\t').next().unwrap_or_default();
        let word = u32::from_str_radix(field, 16).expect("a word in hex");
        let insn = decode(word).expect("the corpus decodes");
        if matches!(insn.feature(), Feature::PAuth | Feature::Lor | Feature::FlagM | Feature::FlagM2) {
            continue;
        }
        let mut m = Machine::new(&[word]);
        m.cpu.sys.cpacr = 3 << 20;
        // Every base register points into memory, aligned for a pair of doublewords.
        m.cpu.x = [0x9000; 31];
        let step = m.step();
        // Where the words' random registers, offsets and numbers lead is not what this asks: only
        // that the instruction is one the CPU knows.
        let raises = matches!(insn.op, Op::Udf | Op::Hlt | Op::Dcps1 | Op::Dcps2 | Op::Dcps3 | Op::Drps);
        let numbered = matches!(insn.op, Op::Mrs | Op::Msr | Op::MsrImm | Op::Sys | Op::Sysl);
        // A vector LDP that names one register twice is undefined here.
        if insn.op == Op::Ldp && matches!(insn.args, Args::Pair { vector: true, rt, rt2, .. } if rt == rt2) {
            continue;
        }
        if let Step::Exception(e) = step {
            assert!(raises || numbered || e.syndrome >> 26 != 0, "{line}: undefined");
        }
        ran += 1;
    }
    assert!(ran > 2800, "{ran}");
}
