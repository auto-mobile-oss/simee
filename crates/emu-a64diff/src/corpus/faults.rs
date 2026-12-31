//! Loads and stores where memory says no: pages that aren't mapped, pages that may only be read,
//! accesses that cross from one into the next, misaligned accesses, and an SP base. Whatever the
//! executors do, both have to refuse the same accesses with the same address, direction and kind,
//! leave the registers as they were, and leave memory the same but for the bytes an access that
//! faulted midway may have written.
//!
//! The memory is [`layout`]: blocks of 16 KiB, read and write but for some that are nothing and one that
//! may only be read. Each case places its address by one of the boundaries, within 80 bytes.
//!
//! Left out, because the CPUs differ: a misaligned ordered or atomic access that stays inside 16
//! bytes (FEAT_LSE2 allows it, the CPU offered doesn't have it); `DC ZVA` and cache maintenance by
//! address on such pages.

use emu_a64dec::{Addr, Args, Extend, Feature, Insn, Op, Reg, decode};

use super::{Report, fp, general};
use crate::exec::{Allowed, Executor, Image, State, compare};
use crate::guest::{Access, DATA, MEMORY, PAGES};
use crate::rng::Random;

/// The memory is in blocks of this many bytes that each have one permission: the host's page
/// (Apple's CPUs have 16 KiB pages, which `mprotect` goes by).
pub const BLOCK: usize = 0x4000;

/// The blocks where [`layout`]'s permissions change, so where a case puts an access.
pub const BOUNDARIES: [usize; 6] = [6, 7, 8, 9, 10, 11];

/// What EL0 may do with each page of the memory: read and write but for block 6 (nothing), 8 (read
/// only) and 10 (nothing). The reach of an access from a boundary, 64 KiB at most, stays in it.
pub fn layout() -> Vec<Access> {
    let mut access = vec![Access::ReadWrite; PAGES];
    let mut set = |block: usize, to| access[block * BLOCK / 0x1000..(block + 1) * BLOCK / 0x1000].fill(to);
    set(6, Access::Nothing);
    set(8, Access::ReadOnly);
    set(10, Access::Nothing);
    access
}

/// Random memory with [`layout`]'s permissions. The whole memory is compared.
pub fn image(random: &mut Random) -> Image {
    let mut bytes = vec![0u8; MEMORY];
    bytes.fill_with(|| random.next() as u8);
    let mut image = Image::new(bytes);
    image.access = layout();
    image.window = 0..MEMORY;
    image
}

fn address_of(insn: &Insn) -> Option<Addr> {
    match insn.args {
        Args::Mem { addr, .. } | Args::Pair { addr, .. } | Args::Structure { addr, .. } | Args::Prefetch { addr, .. } => Some(addr),
        _ => None,
    }
}

/// Whether the access is one of the ordered kinds, whose misalignment is judged by 16-byte
/// granules on a CPU with FEAT_LSE2 and by its size on one without.
fn ordered(insn: &Insn) -> bool {
    matches!(insn.args, Args::Atomic { .. } | Args::Exclusive { .. }) || matches!(insn.op, Op::Ldapur | Op::Ldapurs | Op::Stlur)
}

/// What is added to X1, as the instruction names it, when X2 holds `index`.
fn added(addr: Addr, index: u64) -> i64 {
    match addr {
        Addr::Offset { imm, .. } | Addr::Pre { imm, .. } => imm,
        Addr::Index { extend, amount, .. } => {
            let extended = match extend {
                Extend::Uxtw | Extend::Sxtw => index as u32 as u64,
                _ => index,
            };
            (extended << amount) as i64
        }
        Addr::Post { .. } | Addr::PostReg { .. } | Addr::Literal { .. } => 0,
    }
}

/// The word with its base register SP, if it is still the same kind of instruction.
fn on_stack(word: u32, same: &dyn Fn(u32) -> bool) -> Option<u32> {
    let out = word | (31 << 5);
    same(out).then_some(out)
}

/// Where a case puts its address: X1 and X2 (or SP) and what the access starts at.
struct Place {
    x1: u64,
    x2: u64,
    sp: Option<u64>,
    /// Where the instruction's access starts, which a fault names.
    at: u64,
}

fn place(random: &mut Random, insn: &Insn, use_sp: bool) -> Place {
    let boundary = DATA + (BLOCK * BOUNDARIES[random.below(BOUNDARIES.len() as u64) as usize]) as u64;
    let addr = address_of(insn);
    let x2 = random.below(32);
    let (size, _) = general::access(insn);
    let size = size.max(1);
    let at = if ordered(insn) {
        match random.below(4) {
            // Aligned, on either side of the boundary.
            0 | 1 => boundary.wrapping_add_signed((size as i64) * (random.below(5) as i64 - 2)),
            // Across a 16-byte granule, so misaligned for any CPU. Not by a stack pointer, and not
            // `LDAPUR` and `STLUR`, which a CPU with FEAT_LSE2 lets cross it.
            _ if size > 1 && !use_sp && !matches!(insn.op, Op::Ldapur | Op::Ldapurs | Op::Stlur) => {
                (boundary + 16 * random.below(4)).wrapping_sub(1 + random.below(size - 1))
            }
            _ => boundary.wrapping_add_signed((size as i64) * (random.below(5) as i64 - 2)),
        }
    } else {
        boundary.wrapping_add_signed(random.below(161) as i64 - 80)
    };
    if use_sp {
        // The stack pointer is aligned to 16, and the access starts where an offset takes it.
        let sp = boundary.wrapping_add_signed(16 * (random.below(7) as i64 - 3));
        let offset = addr.map_or(0, |a| added(a, x2));
        return Place { x1: 0, x2, sp: Some(sp), at: sp.wrapping_add_signed(offset) };
    }
    let offset = addr.map_or(0, |a| added(a, x2));
    Place { x1: at.wrapping_sub(offset as u64), x2, sp: None, at }
}

/// Whether the instruction's base register is SP.
fn base_is_sp(insn: &Insn) -> bool {
    match insn.args {
        Args::Atomic { rn, .. } | Args::Exclusive { rn, .. } => rn == Reg::SP,
        _ => address_of(insn).is_some_and(|addr| match addr {
            Addr::Offset { rn, .. } | Addr::Pre { rn, .. } | Addr::Post { rn, .. } | Addr::PostReg { rn, .. } | Addr::Index { rn, .. } => {
                rn == Reg::SP
            }
            Addr::Literal { .. } => false,
        }),
    }
}

/// Runs every load and store of the corpus, `rounds` cases each, on both executors from the same
/// state and the same [`image`], and reports where they differ.
pub fn compare_all(
    reference: &mut dyn Executor,
    other: &mut dyn Executor,
    seed: u64,
    rounds: u64,
    offered: &dyn Fn(Feature) -> bool,
) -> Report {
    let mut report = Report::default();
    let mut random = Random(seed);
    let image = image(&mut random);
    let mut general_groups = general::groups();
    general_groups.retain(|_, &mut word| decode(word).is_some_and(|insn| general::is_memory(&insn)));
    let mut fp_groups = fp::groups(&mut Random(0x6230));
    fp_groups.retain(|_, &mut word| decode(word).is_some_and(|insn| fp::memory(&insn)));
    report.groups = general_groups.len() + fp_groups.len();

    for (name, &word) in &general_groups {
        let insn = decode(word).expect("grouped words decode");
        if !offered(insn.feature()) {
            continue;
        }
        let mut random = Random::of(seed, &format!("faults {name}"));
        for _ in 0..rounds {
            let mut word = general::vary(&mut random, word, name);
            // Not `LDAPUR` and `STLUR`: their offset isn't a multiple of their size, and an ordered
            // access at an address that isn't one is the CPU's to refuse or not (FEAT_LSE2).
            if random.below(4) == 0 && !matches!(insn.op, Op::Ldapur | Op::Ldapurs | Op::Stlur) {
                let same = |b: u32| decode(b).is_some_and(|b| general::group(&b).as_deref() == Some(name.as_str()));
                word = on_stack(word, &same).unwrap_or(word);
            }
            let insn = decode(word).expect("varied words decode");
            let place = place(&mut random, &insn, base_is_sp(&insn));
            let mut state = general::operands(&mut random, &insn, &image.bytes);
            general::compare_with_memory(&mut random, &insn, &mut state, &image.bytes, place.at);
            apply(&mut state, &place);
            if !run_one(&mut report, reference, other, name, word, &state, &image, &place) {
                break;
            }
        }
    }
    for (name, &word) in &fp_groups {
        let insn = decode(word).expect("grouped words decode");
        if !offered(insn.feature()) {
            continue;
        }
        let mut random = Random::of(seed, &format!("faults {name}"));
        for _ in 0..rounds.div_ceil(2) {
            let mut word = fp::vary(&mut random, word, name);
            if random.below(4) == 0 {
                let same = |b: u32| decode(b).is_some_and(|b| fp::group(&b) == *name);
                word = on_stack(word, &same).unwrap_or(word);
            }
            let insn = decode(word).expect("varied words decode");
            let place = place(&mut random, &insn, base_is_sp(&insn));
            let mut state = fp::Values::registers(&mut random, fp::element_bits(&insn));
            apply(&mut state, &place);
            if !run_one(&mut report, reference, other, name, word, &state, &image, &place) {
                break;
            }
        }
    }
    report
}

fn apply(state: &mut State, place: &Place) {
    state.x[1] = place.x1;
    state.x[2] = place.x2;
    if let Some(sp) = place.sp {
        state.sp = sp;
    }
}

/// Runs one case; whether the executors agreed.
#[allow(clippy::too_many_arguments)]
fn run_one(
    report: &mut Report,
    reference: &mut dyn Executor,
    other: &mut dyn Executor,
    name: &str,
    word: u32,
    state: &State,
    image: &Image,
    place: &Place,
) -> bool {
    // An access can start in one page and end in the next, where a CPU says which it names.
    let atomic = matches!(decode(word).map(|insn| insn.args), Some(Args::Atomic { .. }));
    let allowed = Allowed {
        fault_page_only: (place.at & 0xfff) > 0x1000 - 64,
        fault_spill: 64,
        // A read-modify-write that is misaligned: the CPU's syndrome says read or write as it likes.
        alignment_direction: atomic,
        // Several loads and one of them faults: those before it may or may not have written their registers.
        partial_loads: matches!(decode(word).map(|insn| insn.args), Some(Args::Pair { .. } | Args::Structure { .. })),
        ..Allowed::default()
    };
    report.compared += 1;
    match compare(reference, other, &[word], state, image, &allowed) {
        Some(difference) => {
            report.failures.push(format!("{name}: access at {:#x}: {difference}\n", place.at));
            false
        }
        None => true,
    }
}
