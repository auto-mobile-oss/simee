//! Every opcode, with many operands: what the generator takes, and that the rules hold for all of it.

use std::collections::BTreeMap;

use emu_x86dec::{Mode, Model, decode};

use super::{block, block_on, kernel, user};
use crate::alu::{Effect, Raw, Shape, effect_by_tables, known_effect};
use crate::{CodeMode, HostCpu, Key, Unit, generate};

/// `shl rdx, 3`: flags that are nowhere but in the host's.
const HOST_ONLY: &[u8] = &[0x48, 0xc1, 0xe2, 3];
/// `cmp rax, rcx`: put off until they are read.
const PUT_OFF: &[u8] = &[0x48, 0x39, 0xc8];
/// `sub rcx, rsi`: flags a point has no name for.
const NAMELESS: &[u8] = &[0x48, 0x29, 0xf1];
/// The same with RBX and RBP, which a `rep movs` leaves alone, and `mov rdx, [rdx]`, whose check loses the host's.
const LOST: &[u8] = &[0x48, 0x29, 0xeb, 0x48, 0x8b, 0x12];
/// `sub rcx, rsi` and `mov rdx, [rbx]`, whose check takes the host's: they are to be had from the registers only, and a point
/// still has no name for them.
const RECOMPUTED: &[u8] = &[0x48, 0x29, 0xf1, 0x48, 0x8b, 0x13];
/// `adc ebx, ebx` and a `hlt`, which reads them and ends the block.
const READS: &[u8] = &[0x11, 0xdb, 0xf4];

/// Instructions by brute force: prefixes, REX, opcode, ModRM and what may follow.
pub(super) fn every(mut f: impl FnMut(&[u8])) {
    let prefixes: [&[u8]; 9] = [&[], &[0x66], &[0xf3], &[0xf2], &[0xf0], &[0x64], &[0x65], &[0x67], &[0xf0, 0x66]];
    for prefix in prefixes {
        for rex in [0, 0x40, 0x48, 0x4f, 0x45] {
            for map in 0..4 {
                for opcode in 0..=255u8 {
                    let special = matches!(opcode, 0x0f | 0x26 | 0x2e | 0x36 | 0x3e | 0x40..=0x4f | 0x64..=0x67 | 0xf0 | 0xf2 | 0xf3);
                    if map == 0 && special {
                        continue;
                    }
                    let all = prefix.is_empty() && (rex == 0 || rex == 0x4f);
                    for modrm in (0..=255u8).filter(|m| all || m % 15 == 0 || matches!(m, 4 | 5 | 0xc4 | 0xe0)) {
                        // SIB with an index and a base, and with RSP or R12 alone: a stack access goes through the kept entry.
                        let sibs: &[u8] = if modrm < 0xc0 && modrm & 7 == 4 { &[0x8c, 0x24] } else { &[0x8c] };
                        for sib in sibs {
                            let mut bytes = prefix.to_vec();
                            if rex != 0 {
                                bytes.push(rex);
                            }
                            bytes.extend_from_slice([&[][..], &[0x0f], &[0x0f, 0x38], &[0x0f, 0x3a]][map]);
                            // Then a displacement or a constant.
                            bytes.extend([opcode, modrm, *sib, 0x10, 2, 3, 4, 5, 6, 7, 8]);
                            bytes.truncate(15);
                            f(&bytes);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn every_block_keeps_the_rules() {
    let mut blocks = 0;
    every(|bytes| {
        let key = user();
        let Ok(insn) = decode(&Model::ANDROID_SHA_AES, Mode::Bits64, bytes, key.pc) else { return };
        let own = &bytes[..insn.len()];
        let raw = Raw::new(&insn);
        if let Some(shape) = Shape::new(&insn, &raw) {
            assert!(!insn.may_keep_flags() || shape.flags == Effect::Part, "{own:02x?} may leave the flags as they were");
            if let Some(known) = known_effect(&insn, &raw, &shape) {
                assert_eq!(known, effect_by_tables(&insn, &raw, &shape), "{own:02x?}");
            }
        }
        for before in [HOST_ONLY, PUT_OFF, NAMELESS, LOST, RECOMPUTED] {
            let source = [before, own, READS].concat();
            // Each start with either, in turns.
            let key = if blocks % 3 == 0 { user() } else { kernel() };
            let (unit, _) = block(&key, &source).expect("the first instruction is known");
            assert!(usize::from(unit.source_len) >= before.len(), "{own:02x?}");
            blocks += 1;
        }
    });
    assert!(blocks > 50_000, "{blocks} blocks");
}

/// docs/research/x86-coverage/executed.tsv has every form an Android 36 guest executed and how often.
#[test]
pub(super) fn most_of_what_a_guest_executes_is_translated() {
    let table = include_str!("../../../../docs/research/x86-coverage/executed.tsv");
    let mut taken: BTreeMap<String, bool> = BTreeMap::new();
    every(|bytes| {
        // Named as the table does, which has instructions the model lacks by their own names.
        let Ok(insn) = decode(&Model::EVERY, Mode::Bits64, bytes, user().pc) else { return };
        let prefix = if insn.lock() { "lock " } else { "" };
        let known = taken.entry(format!("{prefix}{:?}", insn.form())).or_default();
        *known = *known || block(&user(), &bytes[..insn.len()]).is_some();
    });
    let (mut all, mut yes) = (0u64, 0u64);
    let mut left = Vec::new();
    for row in table.lines().skip(1) {
        let cells: Vec<&str> = row.split('\t').collect();
        let count: u64 = cells[3].parse::<u64>().expect("a count") + cells[4].parse::<u64>().expect("a count");
        all += count;
        if taken.get(cells[0]).copied().unwrap_or(false) {
            yes += count;
        } else {
            left.push((count, cells[0], cells[1]));
        }
    }
    left.sort_unstable_by(|a, b| b.cmp(a));
    let share = |n: u64| 100.0 * n as f64 / all as f64;
    let vector: u64 = left.iter().filter(|l| l.2.contains("SSE") || l.2 == "FPU").map(|l| l.0).sum();
    println!("translated: {:.3}% of executions; vector and x87: {:.3}%", share(yes), share(vector));
    for (count, form, _) in left.iter().filter(|l| !l.2.contains("SSE")).take(60) {
        println!("{:9.4}% {form}", share(*count));
    }
    assert!(share(yes) > 90.0, "{:.3}%", share(yes));
}

/// The interpreter knows a TSC that isn't the host's, and faults where CR4.TSD says so.
#[test]
fn a_counter_is_read_only_where_it_is_the_hosts() {
    let made = |host, mode| {
        let key = Key { mode, ..super::user() };
        generate(host, &Model::ANDROID, &key, None, &[0x0f, 0x31], &mut Unit::default()).is_ok()
    };
    let own = HostCpu { tsc: true, ..HostCpu::default() };
    assert!(made(own, super::USER));
    assert!(!made(HostCpu::default(), super::USER));
    assert!(!made(own, CodeMode(super::USER.0 | CodeMode::NO_TSC)));
}

/// Where the host's CPUs are apart, and only for a read that comes after something: every other block stays as it is.
#[test]
fn an_ordered_read_of_the_counter_waits() {
    let own = HostCpu { tsc: true, ..HostCpu::default() };
    let made = |host, source: &[&[u8]]| block_on(host, &kernel(), &[&source.concat()[..], &[0xf4]].concat()).expect("a block").0.code;
    let changes = |source: &[&[u8]]| made(own, source) != made(HostCpu { waits: true, ..own }, source);
    let (lfence, mfence, rdtsc, rdtscp): (&[u8], &[u8], &[u8], &[u8]) =
        (&[0x0f, 0xae, 0xe8], &[0x0f, 0xae, 0xf0], &[0x0f, 0x31], &[0x0f, 0x01, 0xf9]);
    let load: &[u8] = &[0x48, 0x8b, 0x1f];
    assert!(changes(&[load, rdtscp]));
    assert!(changes(&[lfence, rdtsc]) && changes(&[load, lfence, load, rdtsc]) && changes(&[mfence, rdtsc]));
    assert!(changes(&[rdtsc]), "what came before the block may have been a fence");
    assert!(!changes(&[load, rdtsc]) && !changes(&[load, rdtsc, lfence]) && !changes(&[load, lfence]));
}

/// A bit's address changes the host's flags on the way out too, so flags that a point has no name for are saved before it.
#[test]
fn flags_without_a_name_are_saved_before_a_bits_address() {
    // sub eax, 2bh; mov rdx, [rdi]; btr [r15], rax; and with mov [r15], rax in its place, whose way out can work them out.
    let made = |last: &[u8]| {
        let source = [&[0x83, 0xe8, 0x2b, 0x48, 0x8b, 0x17], last, READS].concat();
        block(&user(), &source).expect("the generator knows all of it").1.saved
    };
    assert_eq!((made(&[0x49, 0x0f, 0xb3, 0x07]), made(&[0x49, 0x89, 0x07])), (1, 0));
}

/// `pop` to memory that rsp points near counts 8 more, and those have to fit too.
#[test]
fn a_pop_whose_displacement_wraps_is_the_interpreters() {
    let known = |form: &[u8], d: u32| block(&kernel(), &[form, &d.to_le_bytes(), &[0xf4]].concat()).is_some();
    // pop [rsp + d]; pop [rsp + rax + d]
    for form in [&[0x8f, 0x84, 0x24][..], &[0x8f, 0x84, 0x04]] {
        assert_eq!([0x7fff_fff7, 0x7fff_fff8, 0x7fff_ffff, 0x8000_0000].map(|d| known(form, d)), [true, false, false, true]);
    }
    // A 32-bit address wraps by itself: pop [esp + d]. One without rsp in it counts nothing more: pop [rcx + d].
    assert!(known(&[0x67, 0x8f, 0x84, 0x24], 0x7fff_ffff) && known(&[0x8f, 0x81], 0x7fff_ffff));
}

/// Flags that nobody reads may be nowhere by the time the counter is read, which changes the host's.
#[test]
fn the_counter_after_flags_nobody_wants() {
    let waits = HostCpu { tsc: true, waits: true, ..HostCpu::default() };
    // cmp rax, 1; mov eax, 5; rdtsc or rdtscp; add ebx, ecx; hlt
    for counter in [&[0x0f, 0x31][..], &[0x0f, 0x01, 0xf9]] {
        let code = [&[0x48, 0x83, 0xf8, 1, 0xb8, 5, 0, 0, 0], counter, &[0x01, 0xcb, 0xf4]].concat();
        assert!(block(&kernel(), &code).is_some());
        assert!(block_on(waits, &kernel(), &code).is_some());
        // The same where somebody does: setb bl instead of the add.
        let code = [&[0x48, 0x83, 0xf8, 1, 0xb8, 5, 0, 0, 0], counter, &[0x0f, 0x92, 0xc3, 0xf4]].concat();
        assert!(block(&kernel(), &code).is_some());
        assert!(block_on(waits, &kernel(), &code).is_some());
    }
}
