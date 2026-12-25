//! TEMPORARY (the seam's measurements, never to land): what the interpreter gets, and why.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use emu_x86dec::Form;

pub const WHY: [&str; 5] =
    ["no block begins with it", "left: interpret", "left: miss", "block not now", "held back: after sti, or a single step"];
pub static NOW: AtomicUsize = AtomicUsize::new(4);
static FORMS: [[AtomicU64; 6000]; 5] = [const { [const { AtomicU64::new(0) }; 6000] }; 5];
pub const COUNTS: [&str; 12] = [
    "left: interpret",
    "left: miss",
    "left: no block, linkable",
    "left: no block, not linkable",
    "left: request",
    "left: exception",
    "store: RAM without code",
    "store: page with code",
    "store: mapped host memory",
    "store: device",
    "blocks in mapped memory",
    "fills",
];
static COUNTED: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];

fn one(c: &AtomicU64) {
    c.store(c.load(Relaxed) + 1, Relaxed);
}
pub fn count(n: usize) {
    one(&COUNTED[n]);
}
pub fn ran(form: Form) {
    one(&FORMS[NOW.load(Relaxed)][form as usize]);
}
static PLACES: std::sync::Mutex<Option<std::collections::HashMap<(u64, u32), u32>>> = std::sync::Mutex::new(None);
/// A block was made for the code at physical address `at`.
pub fn made(at: u64, mode: u32) {
    *PLACES.lock().expect("places").get_or_insert_default().entry((at, mode)).or_default() += 1;
}
pub fn print(when: &str) {
    if let Some(places) = &*PLACES.lock().expect("places") {
        let blocks: u64 = places.values().map(|n| u64::from(*n)).sum();
        eprintln!(
            "seam {when}: {blocks} blocks made for {} places in RAM; the most for one {}",
            places.len(),
            places.values().max().unwrap_or(&0)
        );
    }
    let mut all = Vec::new();
    for (why, forms) in FORMS.iter().enumerate() {
        let sum: u64 = forms.iter().map(|c| c.load(Relaxed)).sum();
        eprintln!("seam {when}: {} {sum}", WHY[why]);
        all.extend(forms.iter().enumerate().map(|(f, c)| (c.load(Relaxed), why, f)).filter(|x| x.0 > 0));
    }
    all.sort_unstable();
    for (n, why, f) in all.iter().rev().take(40) {
        eprintln!("seam {when}:   {n:>10} {:?} ({})", Form::try_from(*f).expect("a form"), WHY[*why]);
    }
    for (n, c) in COUNTS.iter().zip(&COUNTED) {
        eprintln!("seam {when}: {n} {}", c.load(Relaxed));
    }
}
