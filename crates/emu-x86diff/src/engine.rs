//! What runs cases, and engines made from another by changing what it does.

use emu_x86dec::Insn;

use crate::case::Case;
use crate::outcome::{End, Outcome};

/// Something that runs cases: a real CPU, the interpreter, generated code.
pub trait Engine {
    fn name(&self) -> String;

    /// Runs each case from its own state. The answers are in the cases' order.
    fn run(&mut self, cases: &[Case]) -> Vec<Outcome>;

    /// Why no answer from here on means anything, once that is so. A run ends there.
    fn broken(&self) -> Option<String> {
        None
    }

    /// What the cases of the next runs are called: `numbers`, at `place` in a plan.
    fn begins(&mut self, _place: &str, _numbers: &[u64]) {}

    fn run_one(&mut self, case: &Case) -> Outcome {
        self.run(std::slice::from_ref(case)).pop().unwrap_or_else(|| Outcome::only(End::Unsupported("no answer".into())))
    }
}

/// An engine that runs a case one instruction at a time on another and changes what each one did:
/// a bug planted in it.
pub struct Planted<E, F> {
    pub inner: E,
    /// Given the instruction, the case it ran alone in, and how that ended.
    pub bug: F,
}

impl<E: Engine, F: FnMut(&Insn, &Case, &mut Outcome)> Planted<E, F> {
    fn run_steps(&mut self, case: &Case) -> Outcome {
        let insns = case.instructions();
        let mut now = case.clone();
        let mut writes: Vec<(u64, Vec<u8>)> = Vec::new();
        // How many instructions a case that comes back to one may run.
        for _ in 0..64 {
            let Some(insn) = insns.iter().find(|i| i.pc() == now.at) else { break };
            let start = (insn.pc() - case.at) as usize;
            // Bytes that end inside an instruction are finished by the `int3`s after them.
            let end = case.code.len().min(start + insn.len());
            let alone = Case { code: case.code[start..end].to_vec(), ..now.clone() };
            let mut outcome = self.inner.run_one(&alone);
            (self.bug)(insn, &alone, &mut outcome);
            for write in std::mem::take(&mut outcome.writes) {
                now.memory.push(write.clone());
                writes.push(write);
            }
            let ran = matches!(outcome.end, End::Vector { vector: 3, .. });
            let next = outcome.rip.wrapping_sub(1);
            if !ran || !insns.iter().any(|i| i.pc() == next) {
                outcome.writes = merged(case, &writes);
                return outcome;
            }
            now.at = next;
            now.gpr = outcome.gpr;
            // As pushed by `int3`; the next entry sets what it needs.
            now.rflags = outcome.rflags;
            (now.fs_base, now.gs_base) = (outcome.fs_base, outcome.gs_base);
            now.data = [outcome.selectors[3], outcome.selectors[0], outcome.selectors[4], outcome.selectors[5]];
            now.fpu = outcome.fpu;
        }
        Outcome::only(End::Unsupported("not one instruction after another".into()))
    }
}

/// The bytes that differ from `case`'s memory after `writes`, as an engine reports them.
fn merged(case: &Case, writes: &[(u64, Vec<u8>)]) -> Vec<(u64, Vec<u8>)> {
    let mut last = std::collections::BTreeMap::new();
    for (at, bytes) in writes {
        for (n, &byte) in bytes.iter().enumerate() {
            last.insert(at + n as u64, byte);
        }
    }
    let mut out: Vec<(u64, Vec<u8>)> = Vec::new();
    for (at, byte) in last.into_iter().filter(|&(at, byte)| case.byte(at) != Some(byte)) {
        match out.last_mut() {
            Some((start, run)) if *start + run.len() as u64 == at => run.push(byte),
            _ => out.push((at, vec![byte])),
        }
    }
    out
}

impl<E: Engine, F: FnMut(&Insn, &Case, &mut Outcome)> Engine for Planted<E, F> {
    fn name(&self) -> String {
        format!("{} with a change", self.inner.name())
    }

    fn run(&mut self, cases: &[Case]) -> Vec<Outcome> {
        cases.iter().map(|case| self.run_steps(case)).collect()
    }

    fn broken(&self) -> Option<String> {
        self.inner.broken()
    }
}
