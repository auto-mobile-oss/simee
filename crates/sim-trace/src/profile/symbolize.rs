//! A sampled address as a function: in the guest kernel (kallsyms), in a native library mapped
//! into a process (its ELF symbols), in JIT code (ART's code cache, `[jit]`), or `[unknown]`.
//!
//! One [`Symbolizer`] describes one address space: the kernel's half, shared by every process,
//! and one process's mappings (what its `/proc/<pid>/maps` lists). A PC is symbolized as it is; a
//! return address at `ra - 4`, the call instruction itself, so a call that is a function's last
//! instruction (before a `noreturn` callee) names the caller rather than whatever follows it.

use std::sync::Arc;

use super::elf::ElfSymbols;
use super::kallsyms::Kallsyms;
use super::{Sample, is_kernel_address};

/// What kind of code a frame is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Kernel,
    Native,
    Jit,
    Unknown,
}

/// Where a kernel address is: perf's name for the kernel image.
pub const KERNEL_MAPPING: &str = "[kernel.kallsyms]";
pub const JIT: &str = "[jit]";
pub const UNKNOWN: &str = "[unknown]";

/// One symbolized frame.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Frame {
    /// The function, or `[jit]`, `[unknown]`, or `[libname.so]` for a library address no symbol
    /// covers.
    pub name: Arc<str>,
    pub kind: Kind,
    /// The mapping's path (`/system/lib64/libc.so`, [`KERNEL_MAPPING`], [`JIT`], [`UNKNOWN`]).
    pub mapping: Arc<str>,
    /// Where the mapping starts (0 for the kernel and unknown addresses, which are absolute).
    pub mapping_start: u64,
    pub mapping_end: u64,
    /// The address relative to the mapping's start.
    pub rel_pc: u64,
}

#[derive(Clone, Debug)]
struct Mapping {
    path: Arc<str>,
    /// `[libc.so]`: the frame name of an address no symbol covers.
    fallback: Arc<str>,
    start: u64,
    end: u64,
    /// The file offset mapped at `start`.
    offset: u64,
    /// `None` for JIT code.
    symbols: Option<Arc<ElfSymbols>>,
}

/// The address space samples are symbolized in.
#[derive(Clone, Debug, Default)]
pub struct Symbolizer {
    kernel: Option<Kallsyms>,
    /// Sorted by start, not overlapping (a later one replaces every earlier one it overlaps).
    mappings: Vec<Mapping>,
    kernel_name: Arc<str>,
    jit: Arc<str>,
    unknown: Arc<str>,
}

impl Symbolizer {
    pub fn new(kernel: Option<Kallsyms>) -> Symbolizer {
        Symbolizer { kernel, mappings: Vec::new(), kernel_name: KERNEL_MAPPING.into(), jit: JIT.into(), unknown: UNKNOWN.into() }
    }

    /// A native library mapped at `start..end` from file offset `offset` (a `/proc/<pid>/maps`
    /// line's fields).
    pub fn add_library(&mut self, path: &str, start: u64, end: u64, offset: u64, symbols: Arc<ElfSymbols>) {
        let base = path.rsplit('/').next().unwrap_or(path);
        self.add(Mapping { path: path.into(), fallback: format!("[{base}]").into(), start, end, offset, symbols: Some(symbols) });
    }

    /// JIT code at `start..end` (ART's `/memfd:jit-cache`, or anonymous executable memory).
    pub fn add_jit(&mut self, start: u64, end: u64) {
        self.add(Mapping { path: self.jit.clone(), fallback: self.jit.clone(), start, end, offset: 0, symbols: None });
    }

    fn add(&mut self, m: Mapping) {
        if m.start >= m.end {
            return;
        }
        self.mappings.retain(|o| o.end <= m.start || o.start >= m.end);
        let at = self.mappings.partition_point(|o| o.start < m.start);
        self.mappings.insert(at, m);
    }

    /// The frame `addr` is in. `caller`: `addr` is a return address, looked up at the call.
    pub fn frame(&self, addr: u64, caller: bool) -> Frame {
        let at = if caller { addr.wrapping_sub(4) } else { addr };
        if is_kernel_address(at) {
            let name = self.kernel.as_ref().and_then(|k| k.lookup(at)).map(|(n, _)| n.clone());
            let kind = if name.is_some() { Kind::Kernel } else { Kind::Unknown };
            let name = name.unwrap_or_else(|| self.unknown.clone());
            return Frame { name, kind, mapping: self.kernel_name.clone(), mapping_start: 0, mapping_end: u64::MAX, rel_pc: addr };
        }
        let i = self.mappings.partition_point(|m| m.start <= at);
        let Some(m) = i.checked_sub(1).map(|i| &self.mappings[i]).filter(|m| at < m.end) else {
            return Frame {
                name: self.unknown.clone(),
                kind: Kind::Unknown,
                mapping: self.unknown.clone(),
                mapping_start: 0,
                mapping_end: 0,
                rel_pc: addr,
            };
        };
        let (name, kind) = match &m.symbols {
            None => (self.jit.clone(), Kind::Jit),
            Some(symbols) => {
                let vaddr = symbols.vaddr_of_offset(at - m.start + m.offset);
                let name = vaddr.and_then(|v| symbols.lookup(v)).map(|(n, _)| n.clone());
                (name.unwrap_or_else(|| m.fallback.clone()), Kind::Native)
            }
        };
        Frame { name, kind, mapping: m.path.clone(), mapping_start: m.start, mapping_end: m.end, rel_pc: addr - m.start }
    }

    /// A sample's frames, leaf first.
    pub fn stack(&self, sample: &Sample) -> Vec<Frame> {
        sample.pcs.iter().enumerate().map(|(i, &pc)| self.frame(pc, i > 0)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::elf::testing::{FUNC, elf};
    use super::super::{Mode, Stop};
    use super::*;

    const KERNEL: &str = "ffffffc008010000 T el0_svc\nffffffc008010400 T do_idle\nffffffc008011000 T _etext\n";

    /// libwork.so: text at file offset 0x1000, linked at 0x11000, mapped at 0x7000_0000 from
    /// offset 0x1000.
    fn symbolizer() -> Symbolizer {
        let mut s = Symbolizer::new(Some(Kallsyms::parse(KERNEL).expect("kallsyms")));
        let lib = elf(&[("spin_hot", 0x11000, 0x100, FUNC), ("Java_App_work", 0x11100, 0x100, FUNC)], &[], &[(0x1000, 0x11000, 0x1000)]);
        s.add_library(
            "/data/app/x/lib/arm64/libwork.so",
            0x7000_0000,
            0x7000_1000,
            0x1000,
            Arc::new(ElfSymbols::parse(&lib).expect("elf")),
        );
        s.add_jit(0x6000_0000, 0x6100_0000);
        s
    }

    #[test]
    fn each_address_lands_in_its_kind_of_code() {
        let s = symbolizer();
        let f = s.frame(0xffffffc008010404, false);
        assert_eq!((&*f.name, f.kind, &*f.mapping), ("do_idle", Kind::Kernel, KERNEL_MAPPING));
        let f = s.frame(0x7000_0010, false);
        assert_eq!((&*f.name, f.kind, f.rel_pc), ("spin_hot", Kind::Native, 0x10));
        assert_eq!(&*f.mapping, "/data/app/x/lib/arm64/libwork.so");
        assert_eq!(&*s.frame(0x7000_0800, false).name, "[libwork.so]", "in the library, no symbol");
        assert_eq!((s.frame(0x6000_1234, false).kind, &*s.frame(0x6000_1234, false).name), (Kind::Jit, JIT));
        assert_eq!((s.frame(0x5000_0000, false).kind, &*s.frame(0x5000_0000, false).name), (Kind::Unknown, UNKNOWN));
        let f = s.frame(0xffffffc009000000, false);
        assert_eq!((f.kind, &*f.name, &*f.mapping), (Kind::Unknown, UNKNOWN, KERNEL_MAPPING));
    }

    #[test]
    fn a_return_address_names_the_call_not_what_follows_it() {
        let s = symbolizer();
        // spin_hot's last instruction calls a noreturn function: the return address is the next
        // function's first.
        assert_eq!(&*s.frame(0x7000_0100, false).name, "Java_App_work");
        assert_eq!(&*s.frame(0x7000_0100, true).name, "spin_hot");
        let sample = Sample { ts_ns: 0, vcpu: 0, mode: Mode::User, pcs: vec![0x7000_0010, 0x7000_0100], stop: Stop::End };
        let names: Vec<_> = s.stack(&sample).iter().map(|f| f.name.to_string()).collect();
        assert_eq!(names, ["spin_hot", "spin_hot"]);
    }

    #[test]
    fn a_new_mapping_replaces_what_it_overlaps() {
        let mut s = symbolizer();
        s.add_jit(0x7000_0000, 0x7000_1000);
        assert_eq!(s.frame(0x7000_0010, false).kind, Kind::Jit);
        s.add_jit(0x10, 0x10);
        assert_eq!(s.frame(0x10, false).kind, Kind::Unknown, "an empty range adds nothing");
    }
}
