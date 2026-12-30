//! Locales, characters and numbers. Android has two locales, C and C.UTF-8, and its multibyte functions are UTF-8 in
//! both. The Mac's functions follow the process's locale, so each is asked with one named.

use std::arch::aarch64::uint64x2_t;
use std::cell::{Cell, RefCell};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use super::print::wide;
use super::{errno, set_errno};
use crate::wide::{Read, State, write};
use crate::{quad, sys};

/// The Mac's own UTF-8 locale, for characters alone: the rest of it is C's.
pub fn utf8() -> *mut c_void {
    static UTF8: OnceLock<usize> = OnceLock::new();
    // SAFETY: a category, the name of a locale every Mac has, and no locale to start from.
    let l = *UTF8.get_or_init(|| unsafe { sys::newlocale(2, c"UTF-8".as_ptr(), std::ptr::null_mut()) } as usize);
    if l == 0 {
        say!("the host has no UTF-8 locale");
        sys::end();
    }
    l as *mut c_void
}

/// The C locale, as the Mac's functions take it.
const C: *mut c_void = std::ptr::null_mut();

pub unsafe extern "C" fn strerror_r(e: c_int, to: *mut c_char, size: usize) -> c_int {
    let name = CString::new(crate::errno::name(e)).unwrap_or_default();
    if unsafe { sys::strlcpy(to, name.as_ptr(), size) } >= size { 34 } else { 0 }
}
pub unsafe extern "C" fn gnu_strerror_r(e: c_int, to: *mut c_char, size: usize) -> *mut c_char {
    unsafe { strerror_r(e, to, size) };
    to
}
pub extern "C" fn strerror(e: c_int) -> *const c_char {
    thread_local!(static SAID: RefCell<CString> = RefCell::default());
    let name = CString::new(crate::errno::name(e)).unwrap_or_default();
    // Good until this thread asks again.
    SAID.with_borrow_mut(|s| {
        *s = name;
        s.as_ptr()
    })
}

/// Android's `locale_t`: how many bytes a character has at most, 1 or 4. LC_GLOBAL_LOCALE is -1.
type Locale = *mut usize;
const GLOBAL: Locale = std::ptr::without_provenance_mut(usize::MAX);
static GLOBAL_IS_UTF8: AtomicBool = AtomicBool::new(true);
thread_local!(static HERE: Cell<Locale> = const { Cell::new(GLOBAL) });

/// Whether Android has a locale, and then whether it is C.UTF-8.
fn known(name: &CStr) -> Option<bool> {
    match name.to_bytes() {
        b"" | b"C.UTF-8" | b"en_US.UTF-8" => Some(true),
        b"C" | b"POSIX" => Some(false),
        _ => None,
    }
}

pub unsafe extern "C" fn newlocale(mask: c_int, name: *const c_char, _base: Locale) -> Locale {
    if mask & !0x1fff != 0 || name.is_null() {
        set_errno(22);
        return std::ptr::null_mut();
    }
    match known(unsafe { CStr::from_ptr(name) }) {
        Some(utf8) => Box::into_raw(Box::new(if utf8 { 4 } else { 1 })),
        None => {
            set_errno(2);
            std::ptr::null_mut()
        }
    }
}
pub unsafe extern "C" fn freelocale(l: Locale) {
    if !l.is_null() && l != GLOBAL {
        drop(unsafe { Box::from_raw(l) });
    }
}
pub extern "C" fn uselocale(l: Locale) -> Locale {
    HERE.with(|here| if l.is_null() { here.get() } else { here.replace(l) })
}
pub unsafe extern "C" fn setlocale(category: c_int, name: *const c_char) -> *const c_char {
    if !(0..=12).contains(&category) {
        set_errno(22);
        return std::ptr::null();
    }
    if !name.is_null() {
        let Some(utf8) = known(unsafe { CStr::from_ptr(name) }) else {
            set_errno(2);
            return std::ptr::null();
        };
        GLOBAL_IS_UTF8.store(utf8, Ordering::Relaxed);
    }
    if GLOBAL_IS_UTF8.load(Ordering::Relaxed) { c"C.UTF-8".as_ptr() } else { c"C".as_ptr() }
}
pub extern "C" fn mb_cur_max() -> usize {
    match HERE.get() {
        GLOBAL if GLOBAL_IS_UTF8.load(Ordering::Relaxed) => 4,
        GLOBAL => 1,
        // SAFETY: what `newlocale` made and the library uses.
        l => unsafe { *l },
    }
}

/// Android's `struct lconv`.
#[repr(C)]
pub struct Conventions {
    text: [*const c_char; 10],
    numbers: [u8; 14],
}
// SAFETY: constants.
unsafe impl Sync for Conventions {}
pub extern "C" fn localeconv() -> *const Conventions {
    static ONLY: Conventions = {
        let mut text = [c"".as_ptr(); 10];
        text[0] = c".".as_ptr();
        Conventions { text, numbers: [255; 14] }
    };
    &ONLY
}

macro_rules! of_a_character {
    ($($name:ident, $host:ident;)*) => { $(
        pub extern "C" fn $name(c: u32, _: Locale) -> c_int {
            // SAFETY: takes any number.
            unsafe { sys::$host(c as c_int, utf8()) }
        }
    )* };
}
of_a_character! {
    iswalnum, iswalnum_l; iswalpha, iswalpha_l; iswblank, iswblank_l; iswcntrl, iswcntrl_l; iswdigit, iswdigit_l; iswlower, iswlower_l;
    iswgraph, iswgraph_l; iswprint, iswprint_l; iswpunct, iswpunct_l; iswspace, iswspace_l; iswupper, iswupper_l; iswxdigit, iswxdigit_l;
    towlower, towlower_l; towupper, towupper_l;
}
pub extern "C" fn toupper(c: c_int, _: Locale) -> c_int {
    if (0x61..=0x7a).contains(&c) { c - 32 } else { c }
}
pub extern "C" fn tolower(c: c_int, _: Locale) -> c_int {
    if (0x41..=0x5a).contains(&c) { c + 32 } else { c }
}
pub unsafe extern "C" fn strxfrm(to: *mut c_char, from: *const c_char, size: usize, _: Locale) -> usize {
    unsafe { sys::strlcpy(to, from, size) }
}
pub unsafe extern "C" fn wcsxfrm(to: *mut u32, from: *const u32, size: usize, _: Locale) -> usize {
    let from = unsafe { wide(from) };
    if let Some(most) = size.checked_sub(1) {
        let n = from.len().min(most);
        unsafe {
            std::ptr::copy_nonoverlapping(from.as_ptr(), to, n);
            to.add(n).write(0);
        }
    }
    from.len()
}
fn order(o: std::cmp::Ordering) -> c_int {
    o as c_int
}
/// `wchar_t` has no sign on Android.
pub unsafe extern "C" fn wcscoll(a: *const u32, b: *const u32, _: Locale) -> c_int {
    order(unsafe { wide(a).cmp(wide(b)) })
}
/// The first difference in up to `n` characters, each made `alike` first. Nothing is read past the end of either.
unsafe fn compare(a: *const u32, b: *const u32, n: usize, alike: impl Fn(u32) -> u32) -> c_int {
    for i in 0..n {
        let (x, y) = unsafe { (*a.add(i), *b.add(i)) };
        let o = alike(x).cmp(&alike(y));
        if o.is_ne() || x == 0 {
            return order(o);
        }
    }
    0
}
fn small(c: u32) -> u32 {
    towlower(c, std::ptr::null_mut()) as u32
}
pub unsafe extern "C" fn wcsncmp(a: *const u32, b: *const u32, n: usize) -> c_int {
    unsafe { compare(a, b, n, |c| c) }
}
pub unsafe extern "C" fn wcscasecmp(a: *const u32, b: *const u32) -> c_int {
    unsafe { compare(a, b, usize::MAX, small) }
}
pub unsafe extern "C" fn wcsncasecmp(a: *const u32, b: *const u32, n: usize) -> c_int {
    unsafe { compare(a, b, n, small) }
}
pub unsafe extern "C" fn wmemcmp(a: *const u32, b: *const u32, n: usize) -> c_int {
    let differ = (0..n).map(|i| unsafe { (*a.add(i)).cmp(&*b.add(i)) }).find(|o| o.is_ne());
    differ.map_or(0, order)
}
pub unsafe extern "C" fn strftime(to: *mut c_char, size: usize, format: *const c_char, time: *const c_void, _: Locale) -> usize {
    unsafe { sys::strftime_l(to, size, format, time, C) }
}

const WRONG: usize = usize::MAX;
const MORE: usize = usize::MAX - 1;

/// Runs `f` on the state the caller has, or on this thread's own one for the function.
macro_rules! with_state {
    ($given:expr, $f:expr) => {{
        thread_local!(static OWN: Cell<State> = const { Cell::new(State::START) });
        let f = $f;
        // SAFETY: the caller's state, or none.
        match unsafe { $given.as_mut() } {
            Some(s) => f(s),
            None => {
                let mut s = OWN.get();
                let r = f(&mut s);
                OWN.set(s);
                r
            }
        }
    }};
}

/// Reads one character of at most `size` bytes: its size, 0 for the zero, [`WRONG`] or [`MORE`].
unsafe fn read(from: *const u8, size: usize, s: &mut State, mut out: impl FnMut(u32)) -> usize {
    match s.read(|i| (i < size).then(|| unsafe { *from.add(i) })) {
        Read::Is(c, n) => {
            out(c);
            if c == 0 { 0 } else { n }
        }
        Read::More => MORE,
        Read::Wrong => {
            set_errno(84);
            WRONG
        }
    }
}
unsafe fn read_to(to: *mut u32, from: *const u8, size: usize, s: &mut State) -> usize {
    if from.is_null() {
        return unsafe { read(c"".as_ptr().cast(), 1, s, |_| ()) };
    }
    unsafe {
        read(from, size, s, |c| {
            if !to.is_null() {
                to.write(c)
            }
        })
    }
}
pub unsafe extern "C" fn mbrtowc(to: *mut u32, from: *const u8, size: usize, state: *mut State) -> usize {
    with_state!(state, |s: &mut State| unsafe { read_to(to, from, size, s) })
}
pub unsafe extern "C" fn mbrlen(from: *const u8, size: usize, state: *mut State) -> usize {
    with_state!(state, |s: &mut State| unsafe { read_to(std::ptr::null_mut(), from, size, s) })
}
pub unsafe extern "C" fn mbtowc(to: *mut u32, from: *const u8, size: usize) -> c_int {
    if from.is_null() {
        return 0;
    }
    match unsafe { read_to(to, from, size, &mut State::default()) } {
        MORE => {
            set_errno(84);
            -1
        }
        WRONG => -1,
        n => n as c_int,
    }
}
pub unsafe extern "C" fn mbsinit(state: *const State) -> c_int {
    unsafe { state.as_ref() }.is_none_or(State::is_start).into()
}

/// One character's bytes, given to `out`. `None` for one that can't be written.
fn put_character(c: u32, s: &mut State, out: impl FnOnce(&[u8])) -> usize {
    let begun = !std::mem::replace(s, State::START).is_start();
    match write(c).filter(|_| !begun) {
        Some((bytes, n)) => {
            out(&bytes[..n]);
            n
        }
        None => {
            set_errno(84);
            WRONG
        }
    }
}
pub unsafe extern "C" fn wcrtomb(to: *mut u8, c: u32, state: *mut State) -> usize {
    with_state!(state, |s: &mut State| {
        if to.is_null() {
            *s = State::START;
            return 1;
        }
        put_character(c, s, |b| unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), to, b.len()) })
    })
}
pub unsafe extern "C" fn mbsnrtowcs(to: *mut u32, from: *mut *const u8, bytes: usize, room: usize, state: *mut State) -> usize {
    with_state!(state, |s: &mut State| {
        let (mut at, mut left, mut n) = (unsafe { *from }, bytes, 0);
        while (to.is_null() || n < room) && left > 0 {
            match unsafe {
                read(at, left, s, |c| {
                    if !to.is_null() {
                        to.add(n).write(c)
                    }
                })
            } {
                0 => {
                    at = std::ptr::null();
                    break;
                }
                WRONG => {
                    n = WRONG;
                    break;
                }
                MORE => (at, left) = (unsafe { at.add(left) }, 0),
                took => (at, left, n) = (unsafe { at.add(took) }, left - took, n + 1),
            }
        }
        if !to.is_null() {
            unsafe { from.write(at) };
        }
        n
    })
}
/// With a state of its own, so a string that ends inside a character is wrong.
pub unsafe extern "C" fn mbstowcs(to: *mut u32, mut from: *const u8, room: usize) -> usize {
    unsafe { mbsrtowcs(to, &mut from, room, &mut State::default()) }
}
/// The string ends itself.
pub unsafe extern "C" fn mbsrtowcs(to: *mut u32, from: *mut *const u8, room: usize, state: *mut State) -> usize {
    with_state!(state, |s: &mut State| unsafe { mbsnrtowcs(to, from, sys::strlen((*from).cast()) + 1, room, s) })
}
pub unsafe extern "C" fn wcsnrtombs(to: *mut u8, from: *mut *const u32, characters: usize, room: usize, state: *mut State) -> usize {
    with_state!(state, |s: &mut State| {
        let (mut at, mut n) = (unsafe { *from }, 0);
        for _ in 0..characters {
            let c = unsafe { *at };
            let mut fits = true;
            let size = put_character(c, s, |b| {
                fits = to.is_null() || room - n >= b.len();
                if fits && !to.is_null() {
                    unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), to.add(n), b.len()) };
                }
            });
            if size == WRONG {
                n = WRONG;
                break;
            }
            if !fits {
                break;
            }
            if c == 0 {
                at = std::ptr::null();
                break;
            }
            n += size;
            at = unsafe { at.add(1) };
        }
        if !to.is_null() {
            unsafe { from.write(at) };
        }
        n
    })
}
/// With a state of its own, so the string is a whole one.
pub unsafe extern "C" fn wcstombs(to: *mut u8, mut from: *const u32, room: usize) -> usize {
    unsafe { wcsrtombs(to, &mut from, room, &mut State::default()) }
}
pub unsafe extern "C" fn wcsrtombs(to: *mut u8, from: *mut *const u32, room: usize, state: *mut State) -> usize {
    with_state!(state, |s: &mut State| unsafe { wcsnrtombs(to, from, usize::MAX, room, s) })
}
pub extern "C" fn btowc(c: c_int) -> u32 {
    if (0..0x80).contains(&c) { c as u32 } else { u32::MAX }
}
pub extern "C" fn wctob(c: u32) -> c_int {
    if c < 0x80 { c as c_int } else { -1 }
}

/// Runs a host's `strtol`, which says EINVAL for no number at all, where Android says it for a wrong base alone.
fn whole<T>(base: c_int, ask: impl FnOnce() -> T) -> T {
    let before = errno();
    set_errno(0);
    let r = ask();
    if errno() != 34 && !(errno() == 22 && !matches!(base, 0 | 2..=36)) {
        set_errno(before);
    }
    r
}
pub unsafe extern "C" fn strtoll(s: *const c_char, end: *mut *mut c_char, base: c_int) -> i64 {
    whole(base, || unsafe { sys::strtoll_l(s, end, base, C) })
}
pub unsafe extern "C" fn strtoull(s: *const c_char, end: *mut *mut c_char, base: c_int) -> u64 {
    whole(base, || unsafe { sys::strtoull_l(s, end, base, C) })
}
pub unsafe extern "C" fn wcstoll(s: *const u32, end: *mut *mut u32, base: c_int) -> i64 {
    whole(base, || unsafe { sys::wcstoll_l(s, end, base, utf8()) })
}
pub unsafe extern "C" fn wcstoull(s: *const u32, end: *mut *mut u32, base: c_int) -> u64 {
    whole(base, || unsafe { sys::wcstoull_l(s, end, base, utf8()) })
}
pub unsafe extern "C" fn strtod(s: *const c_char, end: *mut *mut c_char) -> f64 {
    unsafe { sys::strtod_l(s, end, C) }
}
pub unsafe extern "C" fn strtof(s: *const c_char, end: *mut *mut c_char) -> f32 {
    unsafe { sys::strtof_l(s, end, C) }
}
pub unsafe extern "C" fn wcstod(s: *const u32, end: *mut *mut u32) -> f64 {
    unsafe { sys::wcstod_l(s, end, utf8()) }
}
pub unsafe extern "C" fn wcstof(s: *const u32, end: *mut *mut u32) -> f32 {
    unsafe { sys::wcstof_l(s, end, utf8()) }
}

/// A `long double`'s answer goes in q0, where a `double`'s has only half of it.
fn parsed<T>(text: &[u8], s: *const T, end: *mut *const T) -> uint64x2_t {
    let p = quad::parse(text);
    if p.range {
        set_errno(34);
    }
    // SAFETY: the caller's place for one, or none, and the text has that many characters.
    unsafe {
        if !end.is_null() {
            end.write(s.add(p.length));
        }
        std::mem::transmute::<u128, uint64x2_t>(p.value)
    }
}
#[allow(improper_ctypes_definitions, reason = "Android returns a long double in q0, as this type is")]
pub unsafe extern "C" fn strtold(s: *const c_char, end: *mut *const c_char) -> uint64x2_t {
    parsed(unsafe { CStr::from_ptr(s) }.to_bytes(), s, end)
}
#[allow(improper_ctypes_definitions, reason = "as above")]
pub unsafe extern "C" fn wcstold(s: *const u32, end: *mut *const u32) -> uint64x2_t {
    // No number has a character that isn't ASCII.
    let text: Vec<u8> = unsafe { wide(s) }.iter().map(|&c| if c < 0x80 { c as u8 } else { 1 }).collect();
    parsed(&text, s, end)
}

/// The next number after `x` on the way to a `long double`.
#[allow(improper_ctypes_definitions, reason = "Android passes a long double in a q register, as this type is")]
pub extern "C" fn nexttoward(x: f64, y: uint64x2_t) -> f64 {
    // SAFETY: two types of 16 bytes, each of which may hold any.
    match quad::order(quad::of(x), unsafe { std::mem::transmute::<uint64x2_t, u128>(y) }) {
        None => f64::NAN,
        Some(std::cmp::Ordering::Equal) => x,
        Some(std::cmp::Ordering::Less) => x.next_up(),
        Some(std::cmp::Ordering::Greater) => x.next_down(),
    }
}
#[allow(improper_ctypes_definitions, reason = "as above")]
pub extern "C" fn nexttowardf(x: f32, y: uint64x2_t) -> f32 {
    // SAFETY: as above.
    match quad::order(quad::of(f64::from(x)), unsafe { std::mem::transmute::<uint64x2_t, u128>(y) }) {
        None => f32::NAN,
        Some(std::cmp::Ordering::Equal) => x,
        Some(std::cmp::Ordering::Less) => x.next_up(),
        Some(std::cmp::Ordering::Greater) => x.next_down(),
    }
}

/// A string for a message, or what stands for none.
pub unsafe fn shown(s: *const c_char) -> String {
    if s.is_null() { "?".into() } else { unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned() }
}

/// The one-byte functions, which know ASCII alone in both of Android's locales. EOF is no character.
macro_rules! ascii {
    ($($name:ident, $is:expr;)*) => { $(
        pub extern "C" fn $name(c: c_int) -> c_int {
            let is: fn(&u8) -> bool = $is;
            u8::try_from(c).is_ok_and(|c| is(&c)).into()
        }
    )* };
}
ascii! {
    isalnum, u8::is_ascii_alphanumeric;
    isalpha, u8::is_ascii_alphabetic;
    isdigit, u8::is_ascii_digit;
    islower, u8::is_ascii_lowercase;
    isprint, |c| (b' '..=b'~').contains(c);
    ispunct, u8::is_ascii_punctuation;
    isspace, |c| matches!(c, b' ' | 9..=13);
    isupper, u8::is_ascii_uppercase;
    isxdigit, u8::is_ascii_hexdigit;
}
pub extern "C" fn lower(c: c_int) -> c_int {
    if isupper(c) != 0 { c | 0x20 } else { c }
}
pub extern "C" fn upper(c: c_int) -> c_int {
    if islower(c) != 0 { c & !0x20 } else { c }
}

/// BSD's table of the kinds of characters, which older code reads by itself: EOF first, then each byte.
static KINDS: [u8; 257] = {
    // Upper case, lower case, digit, space, punctuation, control, hexadecimal letter, blank.
    const fn kind(c: u8) -> u8 {
        match c {
            b' ' => 8 | 0x80,
            b'\t'..=b'\r' => 8 | 0x20,
            0..=0x1f | 0x7f => 0x20,
            b'0'..=b'9' => 4,
            b'A'..=b'F' => 1 | 0x40,
            b'G'..=b'Z' => 1,
            b'a'..=b'f' => 2 | 0x40,
            b'g'..=b'z' => 2,
            0x80.. => 0,
            _ => 0x10,
        }
    }
    let mut kinds = [0; 257];
    let mut c = 0;
    while c < 256 {
        kinds[c + 1] = kind(c as u8);
        c += 1;
    }
    kinds
};
/// `_ctype_`: where it is.
pub static CTYPE: &[u8; 257] = &KINDS;

/// Android's answers for what has no exponent are others: for 0, and for infinity and what is no number.
pub extern "C" fn ilogb(a: f64) -> c_int {
    if a == 0.0 {
        return -c_int::MAX;
    }
    // SAFETY: a number.
    if a.is_finite() { unsafe { crate::sys::ilogb(a) } } else { c_int::MAX }
}
pub extern "C" fn ilogbf(a: f32) -> c_int {
    ilogb(a.into())
}
