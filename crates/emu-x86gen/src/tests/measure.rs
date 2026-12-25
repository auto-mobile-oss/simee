//! Figures over real code: the host's C library, in order, block after block. Every block counts once
//! here, not by how often it runs.

use std::time::Instant;

use emu_x86dec::{Mode, Model, decode};

use super::user;
use crate::*;

/// The bytes of a 64-bit ELF file's executable segment (System V ABI, "Program Header").
fn text(file: &[u8]) -> &[u8] {
    let word = |at: usize| u64::from_le_bytes(file[at..at + 8].try_into().expect("8 bytes")) as usize;
    let half = |at: usize| usize::from(u16::from_le_bytes([file[at], file[at + 1]]));
    let (headers, size, count) = (word(32), half(54), half(56));
    let load = (0..count).map(|n| headers + n * size).find(|&h| file[h] == 1 && file[h + 4] & 1 != 0).expect("code");
    &file[word(load + 8)..word(load + 8) + word(load + 32)]
}

/// Each block of `code`, as a key and the rest of its page.
fn blocks(code: &[u8], mut f: impl FnMut(&Key, &[u8]) -> usize) {
    let mut at = 0;
    while at < code.len() {
        let page = &code[at..code.len().min((at & !4095) + 4096)];
        at += f(&Key { pc: user().pc & !4095 | (at & 4095) as u64, ..user() }, page);
    }
}

/// What the code behind a call does with the flags it finds, over every call of some libraries, each counted once.
#[test]
#[ignore = "a measurement, on Linux"]
fn speed_flags_behind_calls() {
    for name in ["libc.so.6", "libstdc++.so.6", "libcrypto.so.3"] {
        let Ok(file) = std::fs::read(format!("/lib/x86_64-linux-gnu/{name}")) else { continue };
        let code = text(&file);
        let mut fates = std::collections::BTreeMap::new();
        let mut unit = Unit::default();
        blocks(code, |key, page| {
            if generate(HostCpu::default(), &Model::ANDROID, key, Some(7), page, &mut unit).is_err() {
                return decode(&Model::EVERY, Mode::Bits64, page, key.pc).map_or(1, |i| i.len());
            }
            let len = usize::from(unit.source_len);
            // Only a call has an exit of its own behind it.
            let next = key.pc + len as u64;
            if unit.exits.last().is_some_and(|e| e.kind == ExitKind::OtherPage && e.target == next) && len >= 5 && page[len - 5] == 0xe8 {
                let block = super::super::decode(HostCpu::default(), &Model::ANDROID, &Key { pc: next, ..*key }, &page[len..]).0;
                *fates.entry(crate::count::fate(&block).name()).or_insert(0u32) += 1;
            }
            len
        });
        let all: u32 = fates.values().sum();
        for (what, n) in fates {
            println!("BEHIND\t{name}\t{:.1}% of {all} calls\t{what}", 100.0 * f64::from(n) / f64::from(all));
        }
    }
}

#[test]
#[ignore = "a measurement, on Linux"]
fn speed_translate() {
    super::sweep::most_of_what_a_guest_executes_is_translated();
    let path = "/lib/x86_64-linux-gnu/libc.so.6";
    let Ok(file) = std::fs::read(path) else { return println!("no {path}") };
    let code = text(&file);
    let (mut unit, mut counts) = (Unit::default(), Counts::default());
    let (mut host, mut guest, mut exits, mut points, mut skipped) = (0, 0, 0, 0, 0);
    // What a block can't start with is passed over by its length, or by a byte.
    let past = |key: &Key, page: &[u8]| decode(&Model::EVERY, Mode::Bits64, page, key.pc).map_or(1, |i| i.len());
    blocks(code, |key, page| {
        if generate_counting(HostCpu::default(), &Model::ANDROID, key, Some(7), page, &mut unit, &mut counts).is_err() {
            skipped += 1;
            return past(key, page);
        }
        host += unit.code.len();
        exits += unit.exits.len();
        points += unit.points.len();
        guest += usize::from(unit.source_len);
        unit.source_len.into()
    });
    let n = counts.instructions as f64;
    println!("{} KiB of {path}: {counts:?}", code.len() >> 10);
    println!("{skipped} instructions left to the interpreter by a block that starts with them");
    println!(
        "a block: {:.1} instructions, {:.1} guest bytes, {:.0} host bytes, {:.1} exits, {:.1} points; {:.1} host bytes an instruction, {:.1} of them in line",
        n / counts.blocks as f64,
        guest as f64 / counts.blocks as f64,
        host as f64 / counts.blocks as f64,
        exits as f64 / counts.blocks as f64,
        points as f64 / counts.blocks as f64,
        host as f64 / n,
        counts.hot as f64 / n
    );
    let kept = (counts.saved + counts.recoverable) as f64;
    println!(
        "a check or poll finds the flags elsewhere {:.1}%, saves them {:.1}%",
        100.0 * counts.recoverable as f64 / kept,
        100.0 * counts.saved as f64 / kept
    );

    let mut best = [f64::MAX; 3];
    for _ in 0..9 {
        let start = Instant::now();
        let mut count = 0u64;
        blocks(code, |key, page| {
            let done = generate(HostCpu::default(), &Model::ANDROID, key, Some(7), page, &mut unit);
            count += 1;
            if done.is_ok() { unit.source_len.into() } else { past(key, page) }
        });
        std::hint::black_box(count);
        best[0] = best[0].min(start.elapsed().as_nanos() as f64);
        let start = Instant::now();
        let mut at = 0;
        while at + 15 < code.len() {
            at += decode(&Model::ANDROID, Mode::Bits64, &code[at..at + 15], at as u64).map_or(1, |i| std::hint::black_box(i).len());
        }
        best[1] = best[1].min(start.elapsed().as_nanos() as f64);
        // The first of generate's two steps.
        let start = Instant::now();
        blocks(code, |key, page| {
            let (block, _) = super::super::decode(HostCpu::default(), &Model::ANDROID, key, page);
            let len: usize = std::hint::black_box(&block).iter().map(|d| d.insn.len()).sum();
            if len == 0 { past(key, page) } else { len }
        });
        best[2] = best[2].min(start.elapsed().as_nanos() as f64);
    }
    println!(
        "generate's own look at a block {:.0} ns; an instruction there {} bytes",
        best[2] / counts.blocks as f64,
        size_of::<Decoded>()
    );
    println!(
        "{:.0} ns a block, {:.0} ns an instruction; decoding alone {:.0} ns",
        best[0] / counts.blocks as f64,
        best[0] / n,
        best[1] / n
    );

    // What the goal is about.
    let mut ten = Vec::new();
    blocks(code, |key, page| {
        let mut one = Counts::default();
        if generate_counting(HostCpu::default(), &Model::ANDROID, key, Some(7), page, &mut unit, &mut one).is_err() {
            return past(key, page);
        }
        if one.instructions == 10 {
            ten.push((*key, page.to_vec()));
        }
        unit.source_len.into()
    });
    let mut least = f64::MAX;
    for _ in 0..9 {
        let start = Instant::now();
        for (key, page) in &ten {
            std::hint::black_box(generate(HostCpu::default(), &Model::ANDROID, key, Some(7), page, &mut unit)).expect("a block");
        }
        least = least.min(start.elapsed().as_nanos() as f64);
    }
    println!("{:.0} ns for a block of 10 instructions, over {} of them", least / ten.len() as f64, ten.len());

    // What iced-x86's encoder alone would take for the same host code, for emit.rs to be worth having.
    let mut all = Vec::new();
    let mut translated = 0;
    blocks(code, |key, page| {
        if all.len() > 200_000 || generate(HostCpu::default(), &Model::ANDROID, key, Some(7), page, &mut unit).is_err() {
            return past(key, page);
        }
        translated += 1;
        all.extend(iced_x86::Decoder::with_ip(64, &unit.code, 0, iced_x86::DecoderOptions::NONE));
        unit.source_len.into()
    });
    let mut encoder = iced_x86::Encoder::new(64);
    let mut least = f64::MAX;
    for _ in 0..9 {
        let start = Instant::now();
        for i in &all {
            std::hint::black_box(encoder.encode(i, i.ip()).expect("an instruction"));
        }
        least = least.min(start.elapsed().as_nanos() as f64);
        std::hint::black_box(encoder.take_buffer());
    }
    println!(
        "iced-x86 encodes the {:.0} host instructions of a block in {:.0} ns",
        all.len() as f64 / f64::from(translated),
        least / f64::from(translated)
    );
}
