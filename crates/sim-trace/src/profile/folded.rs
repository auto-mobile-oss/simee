//! Samples as folded stacks, the input of a flame graph (`flamegraph.pl`, inferno, speedscope):
//! one line per distinct stack, root first, frames joined by `;`, then a space and the count.
//!
//! Frames follow `stackcollapse-perf.pl`'s annotations: a kernel function ends `_[k]` and JIT
//! code is `[jit]_[j]`, so a flame graph colors them apart. An idle vCPU's sample is one `[idle]`
//! frame, and a walk that stopped early (a bad or unmapped frame record, the depth limit) starts
//! at a `[truncated]` frame rather than passing its outermost frame off as a root.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::symbolize::{Kind, Symbolizer};
use super::{Mode, Sample, Stop};

pub const IDLE: &str = "[idle]";
pub const TRUNCATED: &str = "[truncated]";

/// The folded stacks of `samples`, sorted, one per line.
pub fn folded(samples: &[Sample], symbolizer: &Symbolizer) -> String {
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut line = String::new();
    for sample in samples {
        line.clear();
        if sample.mode == Mode::Idle {
            line.push_str(IDLE);
        } else {
            if matches!(sample.stop, Stop::Depth | Stop::Unmapped | Stop::BadFrame) {
                line.push_str(TRUNCATED);
            }
            for frame in symbolizer.stack(sample).iter().rev() {
                if !line.is_empty() {
                    line.push(';');
                }
                // `;` separates frames and a line ends at its newline: neither may be in a name.
                line.extend(frame.name.chars().map(|c| if c == ';' || c == '\n' { ':' } else { c }));
                match frame.kind {
                    Kind::Kernel => line.push_str("_[k]"),
                    Kind::Jit => line.push_str("_[j]"),
                    Kind::Native | Kind::Unknown => {}
                }
            }
        }
        *counts.entry(line.clone()).or_default() += 1;
    }
    let mut out = String::new();
    for (stack, count) in counts {
        let _ = writeln!(out, "{stack} {count}");
    }
    out
}

/// Where the vCPUs' time went, by sample count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shares {
    pub kernel: u64,
    pub user: u64,
    pub idle: u64,
}

impl Shares {
    pub fn of(samples: &[Sample]) -> Shares {
        let mut s = Shares::default();
        for sample in samples {
            *match sample.mode {
                Mode::Kernel => &mut s.kernel,
                Mode::User => &mut s.user,
                Mode::Idle => &mut s.idle,
            } += 1;
        }
        s
    }

    pub fn total(&self) -> u64 {
        self.kernel + self.user + self.idle
    }

    /// The kernel's share of the busy (not idle) samples, 0 when there were none.
    pub fn kernel_of_busy(&self) -> f64 {
        let busy = self.kernel + self.user;
        if busy == 0 { 0.0 } else { self.kernel as f64 / busy as f64 }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::elf::ElfSymbols;
    use super::super::elf::testing::{FUNC, elf};
    use super::super::kallsyms::Kallsyms;
    use super::*;

    fn symbolizer() -> Symbolizer {
        let kernel = "ffffffc008010000 T el0_svc\nffffffc008010400 T invoke_syscall\nffffffc008011000 T _etext\n";
        let mut s = Symbolizer::new(Some(Kallsyms::parse(kernel).expect("kallsyms")));
        let lib = elf(&[("main", 0x1000, 0x100, FUNC), ("spin;hot", 0x1100, 0x100, FUNC)], &[], &[(0, 0, 0x2000)]);
        s.add_library("/lib/libwork.so", 0x4000_0000, 0x4000_2000, 0, Arc::new(ElfSymbols::parse(&lib).expect("elf")));
        s.add_jit(0x5000_0000, 0x5000_1000);
        s
    }

    fn sample(mode: Mode, pcs: &[u64], stop: Stop) -> Sample {
        Sample { ts_ns: 0, vcpu: 0, mode, pcs: pcs.to_vec(), stop }
    }

    #[test]
    fn stacks_fold_root_first_with_counts_and_annotations() {
        let s = symbolizer();
        let hot = sample(Mode::User, &[0x4000_1110, 0x5000_0010, 0x4000_1010], Stop::End);
        let samples = [
            hot.clone(),
            hot,
            sample(Mode::Kernel, &[0xffffffc008010410, 0xffffffc008010010], Stop::End),
            sample(Mode::Idle, &[], Stop::NotWalked),
            sample(Mode::User, &[0x4000_1010, 0x9999], Stop::BadFrame),
        ];
        assert_eq!(
            folded(&samples, &s),
            "[idle] 1\n\
             [truncated];[unknown];main 1\n\
             el0_svc_[k];invoke_syscall_[k] 1\n\
             main;[jit]_[j];spin:hot 2\n"
        );
    }

    #[test]
    fn shares_count_modes_and_the_kernels_part_of_busy_time() {
        let samples = [
            sample(Mode::Kernel, &[], Stop::End),
            sample(Mode::User, &[], Stop::End),
            sample(Mode::User, &[], Stop::End),
            sample(Mode::User, &[], Stop::End),
            sample(Mode::Idle, &[], Stop::NotWalked),
        ];
        let s = Shares::of(&samples);
        assert_eq!((s.kernel, s.user, s.idle, s.total()), (1, 3, 1, 5));
        assert!((s.kernel_of_busy() - 0.25).abs() < 1e-9);
        assert_eq!(Shares::default().kernel_of_busy(), 0.0);
    }
}
