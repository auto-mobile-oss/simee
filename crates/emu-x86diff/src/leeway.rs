//! What the manuals leave to each CPU beyond an instruction's own undefined results ([`crate::undefined`]):
//! differences here are neither engine's mistake. Each rule names its case narrowly, so that nothing else
//! hides behind it, and the report counts how often each was used.

use emu_x86cpu::vector::{AC, BR, GP, NP, PF, SS, TS};
use emu_x86dec::{Mode, Op};

use crate::case::{Case, NAMES};
use crate::compare::Difference;
use crate::outcome::{End, Outcome};

/// Why these differences between two correct CPUs are possible, if they are.
pub fn leeway(case: &Case, first: &Outcome, second: &Outcome, differences: &[Difference]) -> Option<String> {
    let (End::Vector { vector: a, address: at_a, .. }, End::Vector { vector: b, address: at_b, .. }) = (&first.end, &second.end) else {
        return None;
    };
    if first.rip != second.rip {
        return None;
    }
    let insns = case.instructions();
    let op = insns.iter().find(|i| i.pc() == first.rip)?.op();
    let only = |names: &[&str]| differences.iter().all(|d| names.contains(&d.what.as_str()));
    if !only(&["end"]) {
        // Neither manual says what is left behind by a fault halfway: the instruction starts over from the
        // registers it doesn't change until the end, RSP and RBP for ENTER and RSP for POPA.
        return match op {
            Op::Enter | Op::Pusha | Op::Pushad if a == b && *a != 3 && only(&["memory"]) => {
                Some("what a push of many left below the stack before it faulted".into())
            }
            Op::Popa | Op::Popad
                if a == b && *a != 3 && differences.iter().all(|d| d.what != "rsp" && NAMES.contains(&d.what.as_str())) =>
            {
                Some("the registers a popa loaded before it faulted".into())
            }
            _ => None,
        };
    }
    // "When the effective limit is FFFFFFFFH (4 GBytes), these accesses may or may not cause the indicated
    // exceptions. Behavior is implementation-specific" (SDM 3A 6.3).
    let wraps = |at: &Option<u64>| at.is_some_and(|at| at >= 0xffff_fff0 || at < 0x10);
    let limit = |v: &u8| [SS, GP].contains(v);
    if case.mode != Mode::Bits64 && (*a == PF && wraps(at_a) && limit(b) || *b == PF && wraps(at_b) && limit(a)) {
        return Some("an access that wraps around a 4 GiB segment".into());
    }
    // "Exceptions within each class are implementation-dependent and may vary from processor to processor"
    // (SDM 3A table 7-2, the faults on executing an instruction).
    let one_class = [BR, TS, NP, SS, GP, PF, AC];
    if !one_class.contains(a) || !one_class.contains(b) {
        return None;
    }
    if (*a == AC) != (*b == AC) {
        return Some("whether the alignment check or another fault of the same access comes first".into());
    }
    let two_reads = matches!(op, Op::Cmpsb | Op::Cmpsw | Op::Cmpsd | Op::Cmpsq | Op::Bound);
    two_reads.then(|| "which of an instruction's two reads faults first".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::compare;

    fn why(case: &str, a: End, b: End, change: impl Fn(&mut Outcome)) -> Option<String> {
        let case: Case = case.parse().expect("a case");
        let first = Outcome { rip: case.at, ..Outcome::only(a) };
        let mut second = Outcome { rip: case.at, ..Outcome::only(b) };
        change(&mut second);
        leeway(&case, &first, &second, &compare(&case, &first, &second))
    }

    fn fault(vector: u8, address: u64) -> End {
        End::Vector { vector, code: Some(0), address: (vector == PF).then_some(address) }
    }

    #[test]
    fn only_what_the_manual_names_is_let_through() {
        let same = |_: &mut Outcome| {};
        // mov eax, [ffffffff]: only outside 64-bit mode, and only at the end of the 4 GiB.
        assert!(why("32 user code=a1ffffffff", fault(PF, 0xffff_ffff), fault(GP, 0), same).is_some());
        assert!(why("32 user code=a100000100", fault(PF, 0x10000), fault(GP, 0), same).is_none());
        assert!(why("64 user code=8b00", fault(PF, 0), fault(GP, 0), same).is_none());
        // cmpsd reads two operands; mov eax, [rax] one, whose fault has one address.
        assert!(why("64 user code=a7", fault(PF, 0), fault(PF, 1), same).is_some());
        assert!(why("64 user code=8b00", fault(PF, 0), fault(PF, 1), same).is_none());
        assert!(why("64 user code=8b00", fault(AC, 0), fault(PF, 1), same).is_some());
        // Not a fault against none.
        let ran = End::Vector { vector: 3, code: None, address: None };
        assert!(why("64 user code=a7", ran.clone(), fault(PF, 1), same).is_none());
        // enter; popa
        let wrote = |o: &mut Outcome| o.writes = vec![(0x47f0, vec![1])];
        assert!(why("64 user code=c8000001", fault(PF, 0), fault(PF, 0), wrote).is_some());
        assert!(why("64 user code=8900", fault(PF, 0), fault(PF, 0), wrote).is_none());
        assert!(why("32 user code=61", fault(PF, 0), fault(PF, 0), |o| o.gpr[7] = 1).is_some());
        assert!(why("32 user code=61", fault(PF, 0), fault(PF, 0), |o| o.gpr[4] = 1).is_none());
        assert!(why("32 user code=61", ran.clone(), ran, |o| o.gpr[7] = 1).is_none());
    }
}
