//! TEMPORARY (the seam's measurements, never to land): what the interpreter gets, and why.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use emu_x86dec::Form;

pub const WHY: [&str; 5] = ["no block begins with it", "left: interpret", "left: miss", "block not now", "no translation"];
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
pub fn print(when: &str) {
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
