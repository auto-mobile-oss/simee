//! Samples as a Perfetto trace: one `PerfSample` packet per busy sample, the way `traced_perf`
//! writes them, so ui.perfetto.dev and `trace_processor` show them as CPU samples with a flame
//! graph, and the trace merges with an on-device one (#167) on the same clock.
//!
//! Each sample's packet carries its timestamp on the default (boot) clock, `cpu` (the vCPU),
//! `cpu_mode` (kernel or user) and a `callstack_iid`. Function names, mappings, frames and
//! callstacks are interned on the packet sequence (`InternedData`) the first time a packet uses
//! them; the first packet clears the sequence's state. Idle samples have no stack and are left
//! out (the folded output counts them). Field numbers are from Perfetto's
//! `protos/perfetto/trace/{trace_packet,profiling/profile_packet,profiling/profile_common,
//! interned_data/interned_data}.proto` (Apache-2.0).

use std::collections::HashMap;
use std::sync::Arc;

use super::symbolize::Symbolizer;
use super::{Mode, Sample, Stop};

// TracePacket
const PACKET: u32 = 1;
const PACKET_TIMESTAMP: u32 = 8;
const PACKET_SEQUENCE_ID: u32 = 10;
const PACKET_INTERNED_DATA: u32 = 12;
const PACKET_SEQUENCE_FLAGS: u32 = 13;
const PACKET_PERF_SAMPLE: u32 = 66;
const SEQ_INCREMENTAL_STATE_CLEARED: u64 = 1;
const SEQ_NEEDS_INCREMENTAL_STATE: u64 = 2;

// InternedData
const INTERNED_FUNCTION_NAMES: u32 = 5;
const INTERNED_FRAMES: u32 = 6;
const INTERNED_CALLSTACKS: u32 = 7;
const INTERNED_MAPPING_PATHS: u32 = 17;
const INTERNED_MAPPINGS: u32 = 19;

// PerfSample
const SAMPLE_CPU: u32 = 1;
const SAMPLE_PID: u32 = 2;
const SAMPLE_TID: u32 = 3;
const SAMPLE_CALLSTACK: u32 = 4;
const SAMPLE_CPU_MODE: u32 = 5;
const SAMPLE_UNWIND_ERROR: u32 = 16;
/// `Profiling.CpuMode`: the guest's EL1 and EL0, as the guest itself would report them.
pub const MODE_KERNEL: u64 = 1;
pub const MODE_USER: u64 = 2;
/// `Profiling.StackUnwindError`.
pub const UNWIND_MEMORY_INVALID: u64 = 2;
pub const UNWIND_MAX_FRAMES: u64 = 6;
pub const UNWIND_INFO: u64 = 3;

/// The sequence every packet is written on.
pub const SEQUENCE_ID: u64 = 1;

fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn int(out: &mut Vec<u8>, field: u32, v: u64) {
    varint(out, u64::from(field) << 3);
    varint(out, v);
}

fn bytes(out: &mut Vec<u8>, field: u32, body: &[u8]) {
    varint(out, u64::from(field) << 3 | 2);
    varint(out, body.len() as u64);
    out.extend_from_slice(body);
}

/// Interning keys start at 1 (0 is "not set").
struct Interner<K> {
    ids: HashMap<K, u64>,
}

impl<K: std::hash::Hash + Eq> Interner<K> {
    fn new() -> Self {
        Interner { ids: HashMap::new() }
    }

    /// The key's id, and whether it is new.
    fn id(&mut self, key: K) -> (u64, bool) {
        let next = self.ids.len() as u64 + 1;
        match self.ids.entry(key) {
            std::collections::hash_map::Entry::Occupied(e) => (*e.get(), false),
            std::collections::hash_map::Entry::Vacant(e) => (*e.insert(next), true),
        }
    }
}

/// What the trace says about whose samples these are: the guest process and thread when the
/// caller knows them (`current` on the vCPU), 0 otherwise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Owner {
    pub pid: u32,
    pub tid: u32,
}

/// The trace of `samples`, symbolized by `symbolizer`. `owner` says each sample's process and
/// thread.
pub fn write(samples: &[Sample], symbolizer: &Symbolizer, owner: impl Fn(&Sample) -> Owner) -> Vec<u8> {
    let mut names: Interner<Arc<str>> = Interner::new();
    let mut paths: Interner<Arc<str>> = Interner::new();
    let mut mappings: Interner<(Arc<str>, u64)> = Interner::new();
    let mut frames: Interner<(u64, u64, u64)> = Interner::new();
    let mut stacks: Interner<Vec<u64>> = Interner::new();
    let mut out = Vec::new();
    let mut first = true;
    for sample in samples {
        let mode = match sample.mode {
            Mode::Kernel => MODE_KERNEL,
            Mode::User => MODE_USER,
            Mode::Idle => continue,
        };
        // The new interned entries this packet introduces, by InternedData field.
        let mut interned: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut frame_ids = Vec::with_capacity(sample.pcs.len());
        // Root first: a callstack lists its frames from the bottom of the stack.
        for frame in symbolizer.stack(sample).iter().rev() {
            let (name_id, new) = names.id(frame.name.clone());
            if new {
                let mut e = Vec::new();
                int(&mut e, 1, name_id);
                bytes(&mut e, 2, frame.name.as_bytes());
                interned.push((INTERNED_FUNCTION_NAMES, e));
            }
            let (mapping_id, new) = mappings.id((frame.mapping.clone(), frame.mapping_start));
            if new {
                let mut e = Vec::new();
                int(&mut e, 1, mapping_id);
                int(&mut e, 4, frame.mapping_start);
                int(&mut e, 5, frame.mapping_end);
                // A path is its components (`system`, `lib64`, `libc.so`), as traced_perf writes it.
                for part in frame.mapping.split('/').filter(|p| !p.is_empty()) {
                    let part: Arc<str> = Arc::from(part);
                    let (path_id, new_path) = paths.id(part.clone());
                    if new_path {
                        let mut p = Vec::new();
                        int(&mut p, 1, path_id);
                        bytes(&mut p, 2, part.as_bytes());
                        interned.push((INTERNED_MAPPING_PATHS, p));
                    }
                    int(&mut e, 7, path_id);
                }
                interned.push((INTERNED_MAPPINGS, e));
            }
            let (frame_id, new) = frames.id((name_id, mapping_id, frame.rel_pc));
            if new {
                let mut e = Vec::new();
                int(&mut e, 1, frame_id);
                int(&mut e, 2, name_id);
                int(&mut e, 3, mapping_id);
                int(&mut e, 4, frame.rel_pc);
                interned.push((INTERNED_FRAMES, e));
            }
            frame_ids.push(frame_id);
        }
        let (stack_id, new) = stacks.id(frame_ids.clone());
        if new {
            let mut e = Vec::new();
            int(&mut e, 1, stack_id);
            for id in frame_ids {
                int(&mut e, 2, id);
            }
            interned.push((INTERNED_CALLSTACKS, e));
        }

        let who = owner(sample);
        let mut perf = Vec::new();
        int(&mut perf, SAMPLE_CPU, u64::from(sample.vcpu));
        int(&mut perf, SAMPLE_PID, u64::from(who.pid));
        int(&mut perf, SAMPLE_TID, u64::from(who.tid));
        int(&mut perf, SAMPLE_CALLSTACK, stack_id);
        int(&mut perf, SAMPLE_CPU_MODE, mode);
        match sample.stop {
            Stop::Unmapped => int(&mut perf, SAMPLE_UNWIND_ERROR, UNWIND_MEMORY_INVALID),
            Stop::Depth => int(&mut perf, SAMPLE_UNWIND_ERROR, UNWIND_MAX_FRAMES),
            Stop::BadFrame => int(&mut perf, SAMPLE_UNWIND_ERROR, UNWIND_INFO),
            Stop::End | Stop::NotWalked => {}
        }

        let mut packet = Vec::new();
        int(&mut packet, PACKET_TIMESTAMP, sample.ts_ns);
        int(&mut packet, PACKET_SEQUENCE_ID, SEQUENCE_ID);
        let flags = if first { SEQ_INCREMENTAL_STATE_CLEARED | SEQ_NEEDS_INCREMENTAL_STATE } else { SEQ_NEEDS_INCREMENTAL_STATE };
        int(&mut packet, PACKET_SEQUENCE_FLAGS, flags);
        first = false;
        if !interned.is_empty() {
            let mut data = Vec::new();
            for (field, e) in interned {
                bytes(&mut data, field, &e);
            }
            bytes(&mut packet, PACKET_INTERNED_DATA, &data);
        }
        bytes(&mut packet, PACKET_PERF_SAMPLE, &perf);
        bytes(&mut out, PACKET, &packet);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::elf::ElfSymbols;
    use super::super::elf::testing::{FUNC, elf};
    use super::super::kallsyms::Kallsyms;
    use super::*;
    use crate::perfetto::{CpuMode, read};

    fn symbolizer() -> Symbolizer {
        let kernel = "ffffffc008010000 T el0_svc\nffffffc008010400 T invoke_syscall\nffffffc008011000 T _etext\n";
        let mut s = Symbolizer::new(Some(Kallsyms::parse(kernel).expect("kallsyms")));
        let lib = elf(&[("main", 0x1000, 0x100, FUNC), ("spin_hot", 0x1100, 0x100, FUNC)], &[], &[(0, 0, 0x2000)]);
        s.add_library("/lib/libwork.so", 0x4000_0000, 0x4000_2000, 0, Arc::new(ElfSymbols::parse(&lib).expect("elf")));
        s
    }

    fn sample(ts_ns: u64, vcpu: u32, mode: Mode, pcs: &[u64], stop: Stop) -> Sample {
        Sample { ts_ns, vcpu, mode, pcs: pcs.to_vec(), stop }
    }

    #[test]
    fn samples_read_back_with_their_stacks_modes_and_owners() {
        let samples = [
            sample(1_000, 0, Mode::User, &[0x4000_1110, 0x4000_1010], Stop::End),
            sample(1_500, 1, Mode::Idle, &[], Stop::NotWalked),
            sample(2_000, 1, Mode::Kernel, &[0xffffffc008010410, 0xffffffc008010010], Stop::End),
            sample(3_000, 0, Mode::User, &[0x4000_1110, 0x4000_1010], Stop::Unmapped),
        ];
        let bytes = write(&samples, &symbolizer(), |s| Owner { pid: 100 + s.vcpu, tid: 200 + s.vcpu });
        let t = read(&bytes).expect("trace");
        assert_eq!(t.perf_samples.len(), 3, "idle samples are left out");
        let [a, b, c] = &t.perf_samples[..] else { unreachable!() };
        let strs = |v: &[Arc<str>]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!((a.ts, a.cpu, a.pid, a.tid, a.mode), (1_000, 0, 100, 200, CpuMode::User));
        assert_eq!(strs(&a.frames), ["main", "spin_hot"], "root first");
        assert_eq!(strs(&a.mappings), ["/lib/libwork.so", "/lib/libwork.so"]);
        assert_eq!((b.ts, b.cpu, b.mode), (2_000, 1, CpuMode::Kernel));
        assert_eq!(strs(&b.frames), ["el0_svc", "invoke_syscall"]);
        assert_eq!(&*b.mappings[0], "/[kernel.kallsyms]", "trace_processor puts a `/` before each component");
        assert_eq!(c.frames, a.frames, "a repeated stack reuses its interned callstack");
        assert_eq!((a.unwind_error, c.unwind_error), (None, Some(UNWIND_MEMORY_INVALID)));
    }

    #[test]
    fn each_interned_entry_is_written_once() {
        let s = symbolizer();
        let one = write(&[sample(1, 0, Mode::User, &[0x4000_1110, 0x4000_1010], Stop::End)], &s, |_| Owner::default());
        let many: Vec<_> = (0..100).map(|i| sample(i, 0, Mode::User, &[0x4000_1110, 0x4000_1010], Stop::End)).collect();
        let hundred = write(&many, &s, |_| Owner::default());
        // A later packet repeats only its timestamp, flags and the sample: under 30 bytes.
        assert!(hundred.len() < one.len() + 99 * 30, "{} vs {}", hundred.len(), one.len());
        assert!(write(&[sample(1, 0, Mode::Idle, &[], Stop::NotWalked)], &s, |_| Owner::default()).is_empty());
    }
}
