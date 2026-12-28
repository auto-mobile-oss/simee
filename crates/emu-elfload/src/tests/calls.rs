//! Calls whose arguments Android and Apple pass differently. A Rust function here is Apple's side. Arguments of eight
//! bytes are passed alike on both once the registers are full, so one that takes only those is Android's side too.

use std::ffi::{CStr, c_void};
use std::sync::PoisonError;

use super::java::{CALLED, Case, VALUES, first_registered, guest, register_from};
use crate::calls::{Arguments, on_stack};
use crate::jni::{Method, Object, Vm};
use crate::thunk::Moved;

type G = *const usize;

fn at(n: usize) -> Object {
    std::ptr::without_provenance_mut(n)
}

#[test]
fn what_apple_puts_on_the_stack() {
    let moved =
        |s: &str, critical| on_stack(s.as_bytes(), critical).map(|m| m.iter().map(|m| (char::from(m.kind), m.at)).collect::<Vec<_>>());
    assert_eq!(moved("(IJLa/B;ZZZ)V", false), Some(vec![]));
    // Bytes 0, 1, 2..4, 4..8, 8..16, 16, 24..32.
    assert_eq!(moved("(IIIIIIZBSIJZ[I)V", false), Some(vec![('Z', 0), ('B', 1), ('S', 1), ('I', 1), ('J', 1), ('Z', 16), ('[', 3)]));
    assert_eq!(moved("(FFFFDDDDFD)V", false), Some(vec![('F', 0), ('D', 1)]));
    // A critical one gets no environment and no class.
    assert_eq!((moved("(IIIIIIII)V", true), moved("(IIIIIIIII)V", true)), (Some(vec![]), Some(vec![('I', 0)])));
    assert_eq!((moved("(I", false), moved("I)V", false)), (None, None));
    let (most, over) = (format!("({})V", "J".repeat(255)), format!("({})V", "J".repeat(256)));
    assert_eq!((on_stack(most.as_bytes(), false).map(|m| m.len()), on_stack(over.as_bytes(), false)), (Some(249), None::<Vec<Moved>>));
}

const MIXED: &CStr = c"(IJZDFDDDDDDDCLa/B;)V";

/// Each value of a call to a method of [`MIXED`]'s signature: general registers x3 to x7, all eight d registers, then a
/// double and nothing else on the stack.
fn expected() -> Vec<u64> {
    let d = f64::to_bits;
    let f = u64::from(1.5f32.to_bits());
    vec![u64::MAX, 1 << 40, 1, d(0.1), f, d(0.2), d(0.3), d(0.4), d(0.5), d(0.6), d(0.7), d(0.8), 0x263a, 0x77]
}

fn last() -> (usize, usize, usize, Vec<u64>) {
    CALLED.lock().unwrap_or_else(PoisonError::into_inner).take().unwrap()
}

/// The method's id, as a library gets it.
fn id(g: G, table: &[usize], is_static: bool) -> *const c_void {
    // SAFETY: GetMethodID and GetStaticMethodID.
    unsafe {
        let f = std::mem::transmute::<usize, extern "C" fn(G, Object, *const i8, *const i8) -> *const c_void>(
            table[if is_static { 113 } else { 33 }],
        );
        f(g, at(1), c"mixed".as_ptr().cast(), MIXED.as_ptr().cast())
    }
}

#[test]
fn a_method_is_called_with_variable_arguments() {
    extern "C" fn loaded(vm: &Vm, _: *const c_void) -> i32 {
        let (g, t) = guest(vm);
        type Call<R> = extern "C" fn(G, Object, *const c_void, u64, u64, u64, u64, u64, f64, f64, f64, f64, f64, f64, f64, f64, f64) -> R;
        // SAFETY: CallIntMethod, CallStaticDoubleMethod and NewObject, with what `MIXED` takes.
        let (int, double, new) = unsafe {
            (
                std::mem::transmute::<usize, Call<i32>>(t[49]),
                std::mem::transmute::<usize, Call<f64>>(t[138]),
                std::mem::transmute::<usize, Call<usize>>(t[28]),
            )
        };
        macro_rules! call {
            ($f:expr, $id:expr) => {
                $f(g, at(0x51), $id, u64::MAX, 1 << 40, 1, 0x263a, 0x77, 0.1, 1.5, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8)
            };
        }
        assert_eq!(call!(int, id(g, t, false)), -51);
        assert_eq!(last(), (51, 0x51, 0, expected()));
        assert_eq!(call!(double, id(g, t, true)), -0.25);
        assert_eq!(last(), (140, 0, 0x51, expected()));
        assert_eq!(call!(new, id(g, t, false)), 0x30);
        assert_eq!(last(), (30, 0, 0x51, expected()));
        0x1_0006
    }
    assert_eq!(Case::new().on_load(loaded), None);
}

#[test]
fn a_method_is_called_with_a_list_of_arguments() {
    extern "C" fn loaded(vm: &Vm, _: *const c_void) -> i32 {
        let (g, t) = guest(vm);
        // Two general registers and one other are left, as in a function that was given more before them.
        let general = [u64::MAX, 1 << 40];
        let floating = [0.1f64.to_bits(), 0];
        let stack: Vec<u64> =
            [1, 1.5f64.to_bits()].into_iter().chain([0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8].map(f64::to_bits)).chain([0x263a, 0x77]).collect();
        let list = Arguments {
            stack: stack.as_ptr().cast(),
            general: general.as_ptr_range().end.cast(),
            floating: floating.as_ptr_range().end.cast(),
            general_at: -16,
            floating_at: -16,
        };
        // SAFETY: CallNonvirtualFloatMethodV.
        let f = unsafe { std::mem::transmute::<usize, extern "C" fn(G, Object, Object, *const c_void, *const Arguments) -> f32>(t[86]) };
        assert_eq!(f(g, at(0x51), at(0x52), id(g, t, false), &list), 0.5);
        assert_eq!(last(), (87, 0x51, 0x52, expected()));
        0x1_0006
    }
    assert_eq!(Case::new().on_load(loaded), None);
    assert_eq!(expected().len(), VALUES);
}

#[test]
fn a_narrow_argument_is_extended() {
    extern "C" fn loaded(vm: &Vm, _: *const c_void) -> i32 {
        let (g, t) = guest(vm);
        // SAFETY: SetStaticByteField, as Android calls it: what is above the byte is anything.
        let f = unsafe { std::mem::transmute::<usize, extern "C" fn(G, Object, *const c_void, u64)>(t[156]) };
        f(g, at(0), std::ptr::null(), 0x1234_5678_9abc_def0);
        assert_eq!(last().1 as i32, -16);
        0x1_0006
    }
    assert_eq!(Case::new().on_load(loaded), None);
}

const PACKED: &CStr = c"(IIIIIIZBSCIFJDDDDDDDDFD)J";

/// As Android's compiler reads [`PACKED`]: eight bytes on the stack for each argument that is there.
extern "C" fn packed(
    _g: G,
    _class: Object,
    a: i32,
    b: i32,
    c: i32,
    d: i32,
    e: i32,
    f: i32,
    f0: f32,
    d1: f64,
    d2: f64,
    d3: f64,
    d4: f64,
    d5: f64,
    d6: f64,
    d7: f64,
    z: u64,
    b2: u64,
    s: u64,
    ch: u64,
    i: u64,
    j: u64,
    d8: f64,
    f9: u64,
    d10: f64,
) -> i64 {
    assert_eq!((a, b, c, d, e, f), (1, 2, 3, 4, 5, 6));
    assert_eq!((f0, d1, d2, d3, d4, d5, d6, d7, d8), (0.5, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0));
    assert_eq!((z as u8, b2 as i32, s as i32, ch as u32, i as i32, j), (1, -2, -300, 0xfffe, -5, u64::MAX - 5));
    assert_eq!((f32::from_bits(f9 as u32), d10), (9.5, 10.5));
    -77
}

#[test]
fn a_native_gets_its_arguments_on_the_stack() {
    extern "C" fn registers(vm: &Vm, _: *const c_void) -> i32 {
        register_from(vm, &[Method { name: c"packed".as_ptr(), signature: PACKED.as_ptr(), function: packed as *const c_void }]) + 0x1_0006
    }
    let case = Case::new();
    assert_eq!(case.on_load(registers), None);
    type Apples = extern "C" fn(
        crate::jni::Env,
        Object,
        i32,
        i32,
        i32,
        i32,
        i32,
        i32,
        bool,
        i8,
        i16,
        u16,
        i32,
        f32,
        i64,
        f64,
        f64,
        f64,
        f64,
        f64,
        f64,
        f64,
        f64,
        f32,
        f64,
    ) -> i64;
    // SAFETY: the entry ART was given for the method, with the arguments of its signature.
    let f = unsafe { std::mem::transmute::<usize, Apples>(first_registered()) };
    let n = f(
        super::java::env(),
        at(0),
        1,
        2,
        3,
        4,
        5,
        6,
        true,
        -2,
        -300,
        0xfffe,
        -5,
        0.5,
        -6,
        1.0,
        2.0,
        3.0,
        4.0,
        5.0,
        6.0,
        7.0,
        8.0,
        9.5,
        10.5,
    );
    assert_eq!(n, -77);
}
