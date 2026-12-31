//! A sampling profiler of what the interpreter runs, off unless `EMU_ARM_SAMPLE` names a file
//! (docs/research/arm64-boot-profile.md), and with `EMU_ARM_TRANSLATE`, which runs blocks. About one instruction in `EMU_ARM_SAMPLE_EVERY` (16384),
//! at random distances so that no loop of the guest's keeps step with it, is recorded with its
//! exception level, its word, the kernel's frame-pointer chain and the host time its `step` took.
//! Samples are summed by stack and written every 30 s, so a boot's phases can be told apart.
//! `scripts/soft-arm-profile.py` reads the files with the guest's `/proc/kallsyms`. Each vCPU has
//! its own: vCPU 0 writes the file named, vCPU n the same name with `.n` after it.
//!
//! The file's lines: `# <key> <value>` for the run; `S <count> <ns> <el> <burst> <class> <word>
//! <pc> <lr> <caller>...`, addresses in hex; `B <seconds> <instructions>` after each 30 s of them.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write as _};

use emu_a64cpu::CpuState;
use emu_a64interp::{Env, Mmu, class_of, peek};

const FILE_VAR: &str = "EMU_ARM_SAMPLE";
const EVERY_VAR: &str = "EMU_ARM_SAMPLE_EVERY";
const EVERY: u64 = 16384;
const FLUSH_NS: u64 = 30_000_000_000;
/// Callers walked above the sampled function.
const DEPTH: usize = 24;

pub(super) struct Sampler {
    out: BufWriter<File>,
    every: u64,
    random: u64,
    /// Count and host ns by stack. A key is the word, EL and burst, then the PC, LR and callers.
    sums: HashMap<Vec<u64>, (u64, u64)>,
    key: Vec<u64>,
    started: u64,
    flushed: u64,
}

impl Sampler {
    /// vCPU `idx`'s. `None` when the variable isn't set, or its file can't be made.
    pub(super) fn from_env(idx: usize) -> Option<Sampler> {
        let mut path = std::env::var_os(FILE_VAR)?;
        if idx > 0 {
            path.push(format!(".{idx}"));
        }
        let every = std::env::var(EVERY_VAR).ok().and_then(|v| v.parse().ok()).filter(|&n| n > 0).unwrap_or(EVERY);
        let file = match File::create(&path) {
            Ok(file) => file,
            Err(e) => {
                eprintln!("emu: software CPU: {FILE_VAR}: {e}");
                return None;
            }
        };
        let started = sim_hostclock::mono_ns();
        let mut sampler = Sampler {
            out: BufWriter::new(file),
            every,
            random: started | 1,
            sums: HashMap::new(),
            key: Vec::new(),
            started,
            flushed: started,
        };
        // What two looks at the clock cost, which every sample's time holds.
        let mut empty: Vec<u64> = (0..1001).map(|_| sim_hostclock::mono_ns()).map(|t| sim_hostclock::mono_ns() - t).collect();
        empty.sort_unstable();
        let mean = empty.iter().take(900).sum::<u64>() as f64 / 900.0;
        sampler.line(format_args!("# every {every}"));
        sampler.line(format_args!("# clock_ns {mean:.1}"));
        eprintln!("emu: software CPU: sampling one instruction in {every} to {}", path.to_string_lossy());
        Some(sampler)
    }

    /// The instructions from one sample to the next: 1 to twice `every`.
    pub(super) fn interval(&mut self) -> u64 {
        // xorshift64.
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        1 + self.random % (2 * self.every)
    }

    /// Notes the instruction at the PC, which is about to run, and returns the time.
    pub(super) fn before<E: Env>(&mut self, cpu: &mut CpuState, mmu: &mut Mmu, env: &mut E, burst: bool) -> u64 {
        let mut word = [0; 4];
        let word = if peek(cpu, mmu, env, cpu.pc, &mut word) { u32::from_le_bytes(word) } else { 0 };
        self.key.clear();
        self.key.push(u64::from(word) << 32 | u64::from(burst) << 8 | u64::from(cpu.pstate.el));
        self.key.push(cpu.pc);
        self.key.push(cpu.x[30]);
        if cpu.pstate.el == 1 {
            let mut frame = cpu.x[29];
            for _ in 0..DEPTH {
                let mut record = [0; 16];
                if frame == 0 || frame & 15 != 0 || !peek(cpu, mmu, env, frame, &mut record) {
                    break;
                }
                let (next, lr) = record.split_at(8);
                let (next, lr) =
                    (u64::from_le_bytes(next.try_into().unwrap_or_default()), u64::from_le_bytes(lr.try_into().unwrap_or_default()));
                if lr == 0 || next == frame {
                    break;
                }
                self.key.push(lr);
                frame = next;
            }
        }
        sim_hostclock::mono_ns()
    }

    /// The instruction noted has run.
    pub(super) fn after(&mut self, before: u64, instructions: u64) {
        let now = sim_hostclock::mono_ns();
        match self.sums.get_mut(&self.key) {
            Some((count, ns)) => {
                *count += 1;
                *ns += now - before;
            }
            None => {
                self.sums.insert(self.key.clone(), (1, now - before));
            }
        }
        if now - self.flushed >= FLUSH_NS {
            self.flushed = now;
            self.flush(instructions);
        }
    }

    pub(super) fn flush(&mut self, instructions: u64) {
        for (key, (count, ns)) in std::mem::take(&mut self.sums) {
            let Some((&head, addresses)) = key.split_first() else { continue };
            let word = (head >> 32) as u32;
            let _ = write!(self.out, "S {count} {ns} {} {} {} {word:08x}", head & 0xff, (head >> 8) & 1, class_of(word));
            for address in addresses {
                let _ = write!(self.out, " {address:x}");
            }
            let _ = writeln!(self.out);
        }
        let seconds = (sim_hostclock::mono_ns() - self.started) as f64 / 1e9;
        self.line(format_args!("B {seconds:.1} {instructions}"));
        if let Err(e) = self.out.flush() {
            eprintln!("emu: software CPU: {FILE_VAR}: {e}");
        }
    }

    fn line(&mut self, line: std::fmt::Arguments<'_>) {
        // A full disk shows at the flush.
        let _ = writeln!(self.out, "{line}");
    }
}
