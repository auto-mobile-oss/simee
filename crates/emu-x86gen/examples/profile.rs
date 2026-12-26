//! profile FILE ROUNDS: translates every block of an ELF file's code, ROUNDS times, and prints the time and a hash of all output.
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Instant;

use emu_x86cpu::CodeMode;
use emu_x86dec::{Mode, Model, decode};
use simee_emu_x86gen::{HostCpu, Key, Unit, generate};

fn text(file: &[u8]) -> &[u8] {
    let word = |at: usize| u64::from_le_bytes(file[at..at + 8].try_into().expect("8 bytes")) as usize;
    let half = |at: usize| usize::from(u16::from_le_bytes([file[at], file[at + 1]]));
    let (headers, size, count) = (word(32), half(54), half(56));
    let load = (0..count).map(|n| headers + n * size).find(|&h| file[h] == 1 && file[h + 4] & 1 != 0).expect("code");
    &file[word(load + 8)..word(load + 8) + word(load + 32)]
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let file = std::fs::read(&args[1]).expect("the file");
    let rounds: usize = args[2].parse().expect("a number");
    let code = text(&file);
    let host = HostCpu { bmi2: true, tsc: true, ..HostCpu::default() };
    let mode = CodeMode(2 | 3 << 2 | CodeMode::FLAT | CodeMode::SSE);
    let key = |at: usize| Key { pc: 0x7f12_3456_7000 + (at as u64 & 4095), frame: 0x8000, mode };
    // The blocks first, and then in an order that no predictor learns: a boot doesn't translate a file from end to end.
    let mut at = 0;
    let (mut blocks, mut unit, mut hash) = (Vec::new(), Unit::default(), DefaultHasher::new());
    let (mut guest, mut bytes, mut points, mut exits) = (0usize, 0usize, 0usize, 0usize);
    while at < code.len() {
        let page = &code[at..code.len().min((at & !4095) + 4096)];
        if generate(host, &Model::ANDROID_ALL, &key(at), Some(7), page, &mut unit).is_ok() {
            unit.code.hash(&mut hash);
            unit.source_len.hash(&mut hash);
            format!("{:?}{:?}{:?}", unit.exits, unit.points, unit.outer).hash(&mut hash);
            (guest, bytes, points, exits) = (guest + usize::from(unit.source_len), bytes + unit.code.len(), points + unit.points.len(), exits + unit.exits.len());
            blocks.push(at);
            at += usize::from(unit.source_len);
        } else {
            at += decode(&Model::EVERY, Mode::Bits64, page, key(at).pc).map_or(1, |i| i.len());
        }
    }
    let mut seed = 1u64;
    for i in (1..blocks.len()).rev() {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        blocks.swap(i, (seed >> 33) as usize % (i + 1));
    }
    let n = blocks.len();
    let per = |x: usize| x as f64 / n as f64;
    println!("BLOCKS {n} guest bytes {:.1} host bytes {:.1} points {:.2} exits {:.2} hash {:016x}", per(guest), per(bytes), per(points), per(exits), hash.finish());
    let start = Instant::now();
    for _ in 0..rounds {
        for &at in &blocks {
            // At most what a vCPU reads first.
            let page = &code[at..code.len().min((at & !4095) + 4096).min(at + 256)];
            let _ = std::hint::black_box(generate(host, &Model::ANDROID_ALL, &key(at), Some(7), page, &mut unit));
            std::hint::black_box(&unit);
        }
    }
    println!("NS {:.1}", start.elapsed().as_nanos() as f64 / (n * rounds) as f64);
}
