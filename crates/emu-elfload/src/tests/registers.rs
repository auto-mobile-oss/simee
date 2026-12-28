//! What the code written at run time does to the registers: compiled code keeps values in all of them over a read of
//! the thread pointer, and a native method's arguments are in most of them.

use std::arch::naked_asm;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::java::{Case, env, first_registered, guest, register_from};
use super::made::Made;
use crate::jni::{Env, Method, Vm};
use crate::library::Library;
use crate::{sys, thread};

#[repr(C, align(16))]
#[derive(Clone, Debug, PartialEq)]
struct Registers {
    x: [u64; 31],
    flags: u64,
    q: [u128; 32],
}

type Probe = extern "C" fn(&Registers, &mut Registers);

/// Loads every register from the first argument, does one instruction, and stores every register to the second. x18 is
/// Apple's own and left alone. Only its words are used: the `nop` becomes a read of the thread pointer.
#[unsafe(naked)]
extern "C" fn probe() {
    naked_asm!(
        "sub sp, sp, #192",
        "stp x19, x20, [sp, #0]",
        "stp x21, x22, [sp, #16]",
        "stp x23, x24, [sp, #32]",
        "stp x25, x26, [sp, #48]",
        "stp x27, x28, [sp, #64]",
        "stp x29, x30, [sp, #80]",
        "stp d8, d9, [sp, #96]",
        "stp d10, d11, [sp, #112]",
        "stp d12, d13, [sp, #128]",
        "stp d14, d15, [sp, #144]",
        "str x1, [sp, #160]",
        "ldp q0, q1, [x0, #256]",
        "ldp q2, q3, [x0, #288]",
        "ldp q4, q5, [x0, #320]",
        "ldp q6, q7, [x0, #352]",
        "ldp q8, q9, [x0, #384]",
        "ldp q10, q11, [x0, #416]",
        "ldp q12, q13, [x0, #448]",
        "ldp q14, q15, [x0, #480]",
        "ldp q16, q17, [x0, #512]",
        "ldp q18, q19, [x0, #544]",
        "ldp q20, q21, [x0, #576]",
        "ldp q22, q23, [x0, #608]",
        "ldp q24, q25, [x0, #640]",
        "ldp q26, q27, [x0, #672]",
        "ldp q28, q29, [x0, #704]",
        "ldp q30, q31, [x0, #736]",
        "ldr x1, [x0, #248]",
        "msr nzcv, x1",
        "ldr x19, [x0, #152]",
        "ldr x30, [x0, #240]",
        "ldp x2, x3, [x0, #16]",
        "ldp x4, x5, [x0, #32]",
        "ldp x6, x7, [x0, #48]",
        "ldp x8, x9, [x0, #64]",
        "ldp x10, x11, [x0, #80]",
        "ldp x12, x13, [x0, #96]",
        "ldp x14, x15, [x0, #112]",
        "ldp x16, x17, [x0, #128]",
        "ldp x20, x21, [x0, #160]",
        "ldp x22, x23, [x0, #176]",
        "ldp x24, x25, [x0, #192]",
        "ldp x26, x27, [x0, #208]",
        "ldp x28, x29, [x0, #224]",
        "ldp x0, x1, [x0]",
        "nop",
        "str x0, [sp, #168]",
        "ldr x0, [sp, #160]",
        "stp x2, x3, [x0, #16]",
        "stp x4, x5, [x0, #32]",
        "stp x6, x7, [x0, #48]",
        "stp x8, x9, [x0, #64]",
        "stp x10, x11, [x0, #80]",
        "stp x12, x13, [x0, #96]",
        "stp x14, x15, [x0, #112]",
        "stp x16, x17, [x0, #128]",
        "stp x20, x21, [x0, #160]",
        "stp x22, x23, [x0, #176]",
        "stp x24, x25, [x0, #192]",
        "stp x26, x27, [x0, #208]",
        "stp x28, x29, [x0, #224]",
        "str x1, [x0, #8]",
        "str x19, [x0, #152]",
        "str x30, [x0, #240]",
        "ldr x1, [sp, #168]",
        "str x1, [x0]",
        "mrs x1, nzcv",
        "str x1, [x0, #248]",
        "stp q0, q1, [x0, #256]",
        "stp q2, q3, [x0, #288]",
        "stp q4, q5, [x0, #320]",
        "stp q6, q7, [x0, #352]",
        "stp q8, q9, [x0, #384]",
        "stp q10, q11, [x0, #416]",
        "stp q12, q13, [x0, #448]",
        "stp q14, q15, [x0, #480]",
        "stp q16, q17, [x0, #512]",
        "stp q18, q19, [x0, #544]",
        "stp q20, q21, [x0, #576]",
        "stp q22, q23, [x0, #608]",
        "stp q24, q25, [x0, #640]",
        "stp q26, q27, [x0, #672]",
        "stp q28, q29, [x0, #704]",
        "stp q30, q31, [x0, #736]",
        "ldp x19, x20, [sp, #0]",
        "ldp x21, x22, [sp, #16]",
        "ldp x23, x24, [sp, #32]",
        "ldp x25, x26, [sp, #48]",
        "ldp x27, x28, [sp, #64]",
        "ldp x29, x30, [sp, #80]",
        "ldp d8, d9, [sp, #96]",
        "ldp d10, d11, [sp, #112]",
        "ldp d12, d13, [sp, #128]",
        "ldp d14, d15, [sp, #144]",
        "add sp, sp, #192",
        "ret",
    )
}

const NOP: u32 = 0xd503_201f;
const RET: u32 = 0xd65f_03c0;

/// A library whose JNI_OnLoad is the probe with `mrs xN, TPIDR_EL0` in it, which the loader replaces.
fn library(n: usize) -> (Library, Probe) {
    let at = probe as *const () as *const u32;
    // SAFETY: the words of `probe`, which ends in its only `ret`.
    let mut words: Vec<u32> = (0..).map(|i| unsafe { at.add(i).read() }).take_while(|&w| w != RET).collect();
    words.push(RET);
    *words.iter_mut().find(|w| **w == NOP).unwrap() = 0xd53b_d040 | n as u32;
    let mut m = Made::new();
    m.code(&words);
    let l = super::mac::alone(&m.bytes).unwrap();
    assert_eq!(l.reads, 1);
    // SAFETY: the probe's code, which has these arguments.
    let f = unsafe { std::mem::transmute::<usize, Probe>(l.on_load.unwrap().address()) };
    (l, f)
}

fn check(n: usize, f: Probe, when: &str) {
    let mut before = Registers { x: [0; 31], flags: 0, q: [0; 32] };
    // SAFETY: plain numbers, all of which may be anything.
    unsafe { sys::arc4random_buf((&raw mut before).cast(), size_of::<Registers>()) };
    // The four flags are all that register has.
    before.flags = (before.flags & 0xf) << 28;
    let mut after = before.clone();
    f(&before, &mut after);
    // SAFETY: the thread's block, which the read has made.
    let own = unsafe { sys::pthread_getspecific(thread::key()) }.cast::<u64>();
    assert_eq!(after.x[n], own as u64, "x{n}, {when}: the thread pointer");
    // SAFETY: a block has 64 words on each side of the pointer, and the fifth is the stack guard.
    assert_eq!(unsafe { own.add(5).read() }, thread::guard(), "x{n}, {when}: the stack guard");
    after.x[n] = before.x[n];
    after.x[18] = before.x[18];
    assert_eq!(after, before, "x{n}, {when}: another register changed");
}

#[test]
fn a_read_of_the_thread_pointer_changes_one_register() {
    for n in (0..31).filter(|&n| n != 18) {
        let (_library, f) = library(n);
        for _ in 0..5 {
            let one = std::thread::spawn(move || {
                check(n, f, "a thread's first read");
                check(n, f, "its second");
            });
            one.join().unwrap();
        }
    }
}

/// A library's own destructors may run after the thread's block was given back.
#[test]
fn a_read_after_the_block_is_gone() {
    static READS: AtomicUsize = AtomicUsize::new(0);
    static PROBE: AtomicUsize = AtomicUsize::new(0);
    fn read(when: &str) {
        // SAFETY: the probe that the test put there first.
        check(3, unsafe { std::mem::transmute::<usize, Probe>(PROBE.load(Ordering::Acquire)) }, when);
    }
    unsafe extern "C" fn late(_: *mut c_void) {
        read("in a destructor");
        READS.fetch_add(1, Ordering::Relaxed);
    }
    let (_library, f) = library(3);
    PROBE.store(f as usize, Ordering::Release);
    let mut key = 0;
    // SAFETY: a place for one key, whose values `late` doesn't look at.
    assert_eq!(unsafe { sys::pthread_key_create(&mut key, Some(late)) }, 0);
    for _ in 0..200 {
        let one = std::thread::spawn(move || {
            read("first");
            // SAFETY: the key made above; any value but null has the destructor called.
            unsafe { sys::pthread_setspecific(key, std::ptr::dangling()) };
        });
        one.join().unwrap();
    }
    // A thread's destructors have run when it is joined.
    assert_eq!(READS.load(Ordering::Relaxed), 200);
}

type Seen = ([usize; 8], [f64; 8], [i64; 2]);
static SEEN: Mutex<Option<(usize, Seen)>> = Mutex::new(None);

#[rustfmt::skip]
type Native = extern "C" fn(Env, usize, usize, usize, usize, usize, usize, usize, f64, f64, f64, f64, f64, f64, f64, f64, i64, i64) -> i64;

#[rustfmt::skip]
#[allow(clippy::too_many_arguments)]
extern "C" fn native(
    g: usize, b: usize, c: usize, d: usize, e: usize, f: usize, h: usize, i: usize,
    p: f64, q: f64, r: f64, s: f64, t: f64, u: f64, v: f64, w: f64, y: i64, z: i64,
) -> i64 {
    let mut seen = SEEN.lock().unwrap();
    let made_for = seen.take().map_or(0, |s| s.0);
    *seen = Some((made_for, ([g, b, c, d, e, f, h, i], [p, q, r, s, t, u, v, w], [y, z])));
    0x5a
}

/// Two more arguments than its signature has are on the stack, to see that the entry leaves that as it was.
#[test]
fn a_native_methods_entry_changes_only_the_environment() {
    extern "C" fn registers(vm: &Vm, _: *const c_void) -> i32 {
        *SEEN.lock().unwrap() = Some((guest(vm).0 as usize, Default::default()));
        let m = Method { name: c"dump".as_ptr(), signature: c"(IIIIIIFFFFFFFF)J".as_ptr(), function: native as *const c_void };
        assert_eq!(register_from(vm, &[m]), 0);
        0x1_0006
    }
    let case = Case::new();
    assert_eq!(case.on_load(registers), None);
    // SAFETY: the entry of `native`, which ART would call with its own environment.
    let f = unsafe { std::mem::transmute::<usize, Native>(first_registered()) };
    assert_eq!(f(env(), 11, 12, 13, 14, 15, 16, 17, 1., 2., 3., 4., 5., 6., 7., 8., 21, 22), 0x5a);
    let (own, seen) = SEEN.lock().unwrap().take().unwrap();
    assert_eq!(seen, ([own, 11, 12, 13, 14, 15, 16, 17], [1., 2., 3., 4., 5., 6., 7., 8.], [21, 22]));
}
