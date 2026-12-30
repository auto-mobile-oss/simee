//! Every integer and system form the decoder knows runs: `emu-a64dec`'s corpus of one word per form.

use emu_a64dec::{Feature, Op, decode};

use super::Machine;
use crate::Step;

#[test]
fn every_integer_form_runs_and_every_vector_form_is_reported() {
    let corpus = include_str!("../../../emu-a64dec/tests/llvm.tsv");
    let (mut ran, mut reported) = (0, 0);
    for line in corpus.lines().filter(|l| !l.starts_with('#')) {
        let field = line.split('\t').next().unwrap_or_default();
        let word = u32::from_str_radix(field, 16).expect("a word in hex");
        let insn = decode(word).expect("the corpus decodes");
        let mut m = Machine::new(&[word]);
        // Every base register points into memory, aligned for a pair of doublewords.
        m.cpu.x = [0x9000; 31];
        let step = m.step();
        match insn.feature() {
            Feature::PAuth | Feature::Lor | Feature::FlagM | Feature::FlagM2 => continue,
            Feature::Base | Feature::Crc32 | Feature::Lse | Feature::Lrcpc | Feature::Lrcpc2 | Feature::Sb => {}
            _ => {
                assert_eq!(step, Step::Unimplemented(word), "{line}");
                reported += 1;
                continue;
            }
        }
        // Where the words' random registers, offsets and numbers lead is not what this asks: only
        // that the instruction is one the CPU knows.
        let raises = matches!(insn.op, Op::Udf | Op::Hlt | Op::Dcps1 | Op::Dcps2 | Op::Dcps3 | Op::Drps);
        let numbered = matches!(insn.op, Op::Mrs | Op::Msr | Op::MsrImm | Op::Sys | Op::Sysl);
        if let Step::Exception(e) = step {
            assert!(raises || numbered || e.syndrome >> 26 != 0, "{line}: undefined");
        }
        assert!(!matches!(step, Step::Unimplemented(_)), "{line}");
        ran += 1;
    }
    assert!(ran > 300 && reported > 1000, "{ran} {reported}");
}
