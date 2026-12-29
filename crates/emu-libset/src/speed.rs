//! What the lookups cost, and what a linear search would. Prints; asserts only that the answers agree.
//! `cargo test --release -p simee-emu-libset speed -- --ignored --nocapture`

#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::hint::black_box;
use std::time::Instant;

use super::*;

const T: ThreadId = ThreadId(1);
const APP: LoaderId = LoaderId(1);

/// Nanoseconds for one of `n`: the median of 5 runs.
fn time(n: usize, mut f: impl FnMut(usize)) -> f64 {
    let mut runs: Vec<f64> = (0..5)
        .map(|_| {
            let t = Instant::now();
            (0..n).for_each(&mut f);
            t.elapsed().as_secs_f64() * 1e9 / n as f64
        })
        .collect();
    runs.sort_by(f64::total_cmp);
    runs[2]
}

/// Opens library `i`, which needs up to 8 of those before it.
fn load(libs: &mut Libraries, i: u64) {
    let path = format!("/data/app/lib/arm64/lib{i}.so");
    assert_eq!(libs.request(T, &path, APP), Answer::Open);
    let mut step = libs.open(T, &path, APP).unwrap();
    let lib = loop {
        step = match step {
            Step::Read { .. } => libs.read(
                T,
                Some(Facts {
                    file: FileId { dev: 1, ino: i + 1, offset: 0 },
                    soname: Some(format!("lib{i}.so")),
                    needed: (0..i.min(8)).map(|n| format!("lib{}.so", (i * 7 + n * 13) % i)).collect(),
                    global: false,
                    symbolic: false,
                }),
            ),
            Step::Map(_) => {
                libs.mapped(T, Some(Placed { segments: (0..4).map(|s| ((i * 4 + s) << 16, ((i * 4 + s) << 16) + 0xf000)).collect() }))
            }
            Step::Link(_) => libs.linked(T, true),
            Step::Init(_) => libs.initialized(T),
            Step::Open(l) => break l,
        }
        .unwrap();
    };
    assert_eq!(libs.opened(T, &path, APP, lib), OnLoad::Run);
    libs.finished(T, &path, None).unwrap();
}

#[test]
#[ignore = "a measurement"]
fn speed() {
    println!("libraries | load all, us each | request, ns | owner, ns | owner linear, ns | handle_scope, us");
    for n in [10u64, 100, 500, 2000] {
        let mut libs = Libraries::new();
        let t = Instant::now();
        (0..n).for_each(|i| load(&mut libs, i));
        let each = t.elapsed().as_secs_f64() * 1e6 / n as f64;
        let paths: Vec<String> = (0..n).map(|i| format!("/data/app/lib/arm64/lib{i}.so")).collect();
        let at = |i: usize| ((i as u64).wrapping_mul(0x9e37_79b9) % (n * 4)) << 16 | 0x123;
        let request = time(20_000, |i| {
            black_box(libs.request(T, &paths[i.wrapping_mul(0x9e37_79b9) % paths.len()], APP));
        });
        let owner = time(20_000, |i| {
            black_box(libs.linker().owner(black_box(at(i))));
        });
        let linear = |a: u64| libs.linker().each().find(|l| l.2.segments.iter().any(|s| (s.0..s.1).contains(&a))).map(|l| l.0);
        (0..1000).for_each(|i| assert_eq!(linear(at(i)), libs.linker().owner(at(i))));
        let walk = time(20_000, |i| {
            black_box(linear(black_box(at(i))));
        });
        let last = LibId(n as u32 - 1);
        let scope = time(50, |_| {
            black_box(libs.linker().handle_scope(last));
        }) / 1e3;
        println!("{n:9} | {each:17.1} | {request:11.0} | {owner:9.0} | {walk:16.0} | {scope:16.1}");
    }

    // A scope of libraries that define 2,000 symbols each. The import is defined by the last of them, or by the
    // first: names like C++'s, that differ at their end.
    println!("scope | symbols | compare every name, us | a table for each library, ns | first library, table, ns");
    for n in [1usize, 10, 50, 200] {
        let names: Vec<Vec<String>> =
            (0..n).map(|l| (0..2000).map(|s| format!("_ZN7example6module9component{l:03}9operation{s:04}Ev")).collect()).collect();
        let tables: Vec<HashMap<&str, usize>> =
            names.iter().map(|l| l.iter().enumerate().map(|(i, s)| (s.as_str(), i)).collect()).collect();
        let want = |i: usize, l: usize| names[l][i.wrapping_mul(0x9e37_79b9) % 2000].as_str();
        let compare = time(20, |i| {
            let w = want(i, n - 1);
            black_box(names.iter().find_map(|l| l.iter().position(|s| s == w)));
        }) / 1e3;
        let table = time(5000, |i| {
            let w = want(i, n - 1);
            black_box(tables.iter().find_map(|l| l.get(w)));
        });
        let first = time(5000, |i| {
            let w = want(i, 0);
            black_box(tables.iter().find_map(|l| l.get(w)));
        });
        println!("{n:5} | {:7} | {compare:22.1} | {table:28.0} | {first:24.0}", n * 2000);
    }
}
