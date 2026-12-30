//! Every operand of one word of every form, held to what LLVM reads in it (`llvm.tsv`).

mod text;

use simee_emu_a64dec::decode;

#[test]
fn every_form_reads_as_llvm_reads_it() {
    let corpus = include_str!("llvm.tsv");
    let mut rows = 0;
    for line in corpus.lines().filter(|l| !l.starts_with('#')) {
        let fields: Vec<&str> = line.split('\t').collect();
        let [word, pc, plain, aliased] = fields[..] else { panic!("{line}") };
        let word = u32::from_str_radix(word, 16).expect("a word");
        let pc = u64::from_str_radix(pc, 16).expect("an address");
        let insn = decode(word).unwrap_or_else(|| panic!("{word:08x} is undefined: {plain}"));
        assert!(text::same(&insn, pc, [plain, aliased]), "{word:08x}: {plain} or {aliased}, not {}", text::text(&insn, pc));
        rows += 1;
    }
    assert!(rows > 1500, "{rows} rows");
}
