//! The harness of whole machines on any host: the interpreter against itself and against
//! executors that are wrong in one way each.

use simee_emu_a64diff::Random;
use simee_emu_a64diff::system::run::{Interpreters, run};
use simee_emu_a64diff::system::scenario::{Group, compare, generate};

#[test]
fn scenarios_run_and_reach_what_they_are_for() {
    let mut reference = Interpreters::new();
    let mut second = Interpreters::new();
    for group in Group::ALL {
        let mut random = Random::of(1, group.name());
        let (mut parked, mut code_written, mut tables_written, mut switched, mut tcr_changed) = (0, 0, 0, 0, 0);
        let mut total = 0;
        for _ in 0..60 {
            let s = generate(&mut random, group);
            assert_eq!(compare(&mut reference, &mut second, &s), None);
            let ended = run(&mut reference, &s);
            total += ended.instructions[0];
            let changed = |from: usize, to: usize| s.ram[from..to] != ended.ram[from..to];
            code_written += changed(0x2_0000, 0x4_0000) as u32;
            tables_written += changed(0x3000, 0x4000) as u32 + changed(0x4000, 0x6000) as u32;
            switched += (ended.cpus[0].sys.ttbr0 != s.cpus[0].sys.ttbr0 || ended.cpus[0].sys.ttbr1 != s.cpus[0].sys.ttbr1) as u32;
            tcr_changed += (ended.cpus[0].sys.tcr != s.cpus[0].sys.tcr) as u32;
            if ended.cpus[0].pc >= 0x1_0000 && ended.cpus[0].pc < 0x1_1000 && ended.cpus[0].pstate.el == 1 {
                parked += 1;
            }
        }
        println!(
            "{}: {:?} interrupts {} parked {parked}/60 code written {code_written} tables written {tables_written} space switched {switched} tcr {tcr_changed} instructions {total}",
            group.name(),
            reference.reached.exceptions,
            reference.reached.interrupts
        );
        reference.reached = Default::default();
    }
}

/// A machine that is wrong in one way is found by the group that is about that way, its scenario
/// shrunk to something a person reads, and the same machine left alone differs from nothing.
#[test]
fn a_planted_fault_is_found_and_shrunk_in_its_group() {
    use simee_emu_a64diff::system::run::Plant;
    use simee_emu_a64diff::system::scenario::shrink;
    let cases = [
        (Plant::FarIsPage, Group::Faults),
        (Plant::TlbiIgnored, Group::Tables),
        (Plant::InterruptsIgnored, Group::Privilege),
        (Plant::BroadcastsIgnored, Group::Cores),
    ];
    for (plant, group) in cases {
        let mut reference = Interpreters::new();
        let mut planted = Interpreters::new();
        planted.plant = Some(plant);
        let mut random = Random::of(7, group.name());
        let mut found = None;
        for round in 0..300 {
            let s = generate(&mut random, group);
            if compare(&mut reference, &mut planted, &s).is_some() {
                found = Some((round, s));
                break;
            }
        }
        let (round, s) = found.unwrap_or_else(|| panic!("{plant:?} wasn't found by {} in 300 scenarios", group.name()));
        let small = shrink(&mut reference, &mut planted, &s);
        let words: usize = small
            .programs
            .iter()
            .map(|p| {
                (0..p.words)
                    .filter(|&i| small.ram[p.frames[i / 1024] as usize + 4 * (i % 1024)..][..4] != 0xd503_201fu32.to_le_bytes())
                    .count()
            })
            .sum();
        println!(
            "{plant:?}: found in scenario {round} ({} instructions), shrunk to {} instructions, {words} words of programs\n{}",
            s.budget,
            small.budget,
            small.describe()
        );
        assert!(compare(&mut reference, &mut planted, &small).is_some());
        assert!(small.budget <= s.budget);
    }
}

/// No branch, `ADR` target or rewrite goes to the inside of a sequence that rewrites a word: one
/// that skipped the cache maintenance would be allowed to run the old word.
#[test]
fn no_branch_lands_inside_a_sequence_that_rewrites_a_word() {
    let mut random = Random::of(3, "units");
    let mut units_seen = 0;
    for _ in 0..200 {
        let s = generate(&mut random, Group::Rewrites);
        let p = &s.programs[0];
        let word = |i: usize| u32::from_le_bytes(s.ram[p.frames[i / 1024] as usize + 4 * (i % 1024)..][..4].try_into().unwrap());
        let units = p.units.all();
        units_seen += units.len();
        let inside = |slot: i64| units.iter().any(|&(start, len)| slot > start as i64 && slot < (start + len) as i64);
        for i in 0..p.words {
            if units.iter().any(|&(start, len)| i >= start && i < start + len) {
                continue;
            }
            let w = word(i);
            let signed = |bits: u32, shift: u32| (((w >> shift) << (32 - bits)) as i32 >> (32 - bits)) as i64;
            let target = match w {
                _ if w & 0x7c00_0000 == 0x1400_0000 => Some(i as i64 + signed(26, 0)),
                _ if w & 0x7e00_0000 == 0x3400_0000 || w & 0xff00_0010 == 0x5400_0000 => Some(i as i64 + signed(19, 5)),
                _ if w & 0x7e00_0000 == 0x3600_0000 => Some(i as i64 + signed(14, 5)),
                _ if w & 0x9f00_001f == 0x1000_0005 => {
                    let bytes = (((w >> 5) & 0x7ffff) << 2 | ((w >> 29) & 3)) as i64;
                    let bytes = if bytes & 0x10_0000 != 0 { bytes - 0x20_0000 } else { bytes };
                    Some(i as i64 + bytes / 4)
                }
                _ => None,
            };
            if let Some(t) = target {
                assert!(!inside(t), "word {i} ({w:08x}) goes to slot {t}, inside a sequence of {units:?}");
            }
        }
    }
    assert!(units_seen > 100, "{units_seen} sequences in 200 scenarios");
}
