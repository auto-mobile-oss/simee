//! The wide `printf` and the `scanf` families of Android's C library on x86-64 Linux, called by name as a library's code
//! would, on objects of Android's size between guard bytes: the answers, `errno`, and that nothing outside the object
//! is written. Android's `long double` is 128 bits here and its `wchar_t` 32.

use std::ffi::{CStr, c_char, c_int, c_void};

use crate::arch::x86_64::calls::Arguments;
use crate::bionic;

fn address(name: &CStr) -> usize {
    bionic::find(name).unwrap_or_else(|| panic!("{name:?} has no function")) as usize
}

macro_rules! f {
    ($name:expr, $t:ty) => {
        std::mem::transmute::<usize, $t>(address($name))
    };
}

fn errno() -> c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn set_errno(n: c_int) {
    // SAFETY: this thread's errno.
    unsafe { *libc_errno() = n };
}

unsafe extern "C" {
    #[link_name = "__errno_location"]
    fn libc_errno() -> *mut c_int;
    fn tmpfile() -> *mut c_void;
    fn fputs(s: *const c_char, f: *mut c_void) -> c_int;
    fn rewind(f: *mut c_void);
    fn ftell(f: *mut c_void) -> i64;
    fn fgetc(f: *mut c_void) -> c_int;
    fn fclose(f: *mut c_void) -> c_int;
    fn free(p: *mut c_void);
    fn fflush(f: *mut c_void) -> c_int;
}

const EINVAL: c_int = 22;
const EOVERFLOW: c_int = 75;
const GUARD: u8 = 0xa5;

/// An object of `N` bytes between bytes that a function that thinks it is bigger would overwrite.
#[repr(C, align(16))]
struct Guarded<const N: usize> {
    before: [u8; 32],
    value: [u8; N],
    after: [u8; 32],
}

impl<const N: usize> Guarded<N> {
    fn new() -> Self {
        Guarded { before: [GUARD; 32], value: [0x11; N], after: [GUARD; 32] }
    }
    fn at<T>(&mut self) -> *mut T {
        self.value.as_mut_ptr().cast()
    }
    fn intact(&self) {
        assert_eq!((self.before, self.after), ([GUARD; 32], [GUARD; 32]), "something wrote outside the object");
    }
}

/// What a call leaves for `va_arg`: the registers' save area and the stack, as System V says.
enum Arg {
    Whole(u64),
    Double(f64),
    Quad(u128),
}

struct List {
    registers: Box<[u8; 176]>,
    stack: Vec<u64>,
    list: Arguments,
}

impl List {
    /// The arguments of a call whose fixed ones (`fixed` whole numbers) the callee has taken.
    fn new(fixed: usize, args: &[Arg]) -> List {
        let mut registers = Box::new([0u8; 176]);
        let (mut general, mut vectors, mut stack) = (fixed, 0usize, Vec::<u64>::new());
        for arg in args {
            match *arg {
                Arg::Whole(w) if general < 6 => {
                    registers[general * 8..][..8].copy_from_slice(&w.to_le_bytes());
                    general += 1;
                }
                Arg::Whole(w) => stack.push(w),
                Arg::Double(d) if vectors < 8 => {
                    registers[48 + vectors * 16..][..8].copy_from_slice(&d.to_bits().to_le_bytes());
                    vectors += 1;
                }
                Arg::Double(d) => stack.push(d.to_bits()),
                Arg::Quad(q) if vectors < 8 => {
                    registers[48 + vectors * 16..][..16].copy_from_slice(&q.to_le_bytes());
                    vectors += 1;
                }
                Arg::Quad(q) => {
                    // Aligned to 16: the stack's start is.
                    if stack.len() % 2 == 1 {
                        stack.push(0);
                    }
                    stack.extend([q as u64, (q >> 64) as u64]);
                }
            }
        }
        stack.push(0);
        let list = Arguments {
            gp_offset: (fixed * 8) as u32,
            fp_offset: 48,
            overflow_arg_area: std::ptr::null(),
            reg_save_area: std::ptr::null(),
        };
        let mut l = List { registers, stack, list };
        // SAFETY: the pointers are into this value's own heap blocks, which don't move.
        l.list.overflow_arg_area = l.stack.as_ptr().cast();
        l.list.reg_save_area = l.registers.as_ptr();
        l
    }
}

fn ptr<T>(p: *const T) -> Arg {
    Arg::Whole(p as u64)
}

/// 1.5 in IEEE binary128.
const ONE_AND_A_HALF: u128 = 0x3fff_8000_0000_0000 << 64;

type Vsnprintf = unsafe extern "C" fn(*mut u8, usize, *const u8, *mut Arguments) -> c_int;
type Vswprintf = unsafe extern "C" fn(*mut u32, usize, *const u32, *mut Arguments) -> c_int;

fn wide(s: &str) -> Vec<u32> {
    s.chars().map(|c| c as u32).chain([0]).collect()
}

fn from_wide(s: &[u32]) -> String {
    s.iter().take_while(|&&c| c != 0).map(|&c| char::from_u32(c).unwrap()).collect()
}

#[test]
fn vswprintf_writes_wide_characters_and_answers_their_count() {
    let mut out = Guarded::<64>::new();
    let world = wide("wörld");
    let mut list = List::new(3, &[Arg::Whole(42), ptr(c"héllo".as_ptr()), ptr(world.as_ptr())]);
    // SAFETY: functions of the library, on an object of Android's size (16 wide characters here).
    let n = unsafe { f!(c"vswprintf", Vswprintf)(out.at(), 16, wide("%d %s %ls!").as_ptr(), &mut list.list) };
    let text: Vec<u32> = out.value.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
    assert_eq!(from_wide(&text), "42 héllo wörld!");
    assert_eq!(n, 15);
    out.intact();
}

#[test]
fn vswprintf_that_would_not_fit_says_overflow_and_ends_the_text() {
    let mut out = Guarded::<32>::new();
    let long = wide("0123456789");
    let mut list = List::new(3, &[ptr(long.as_ptr())]);
    set_errno(0);
    // SAFETY: as above: 8 wide characters of room.
    let n = unsafe { f!(c"vswprintf", Vswprintf)(out.at(), 8, wide("%ls").as_ptr(), &mut list.list) };
    assert_eq!((n, errno()), (-1, EOVERFLOW));
    let text: Vec<u32> = out.value.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
    assert_eq!(from_wide(&text), "0123456", "seven characters and the zero");
    assert_eq!(text[7], 0);
    out.intact();
    // The text that is exactly as long as there is room for, before the zero, fits.
    let mut out = Guarded::<32>::new();
    let fits = wide("0123456");
    let mut list = List::new(3, &[ptr(fits.as_ptr())]);
    // SAFETY: as above.
    let n = unsafe { f!(c"vswprintf", Vswprintf)(out.at(), 8, wide("%ls").as_ptr(), &mut list.list) };
    assert_eq!(n, 7);
    out.intact();
}

#[test]
fn vswprintf_with_no_room_at_all_is_invalid() {
    let mut out = Guarded::<8>::new();
    let mut list = List::new(3, &[]);
    set_errno(0);
    // SAFETY: as above: nothing is written.
    let n = unsafe { f!(c"vswprintf", Vswprintf)(out.at(), 0, wide("x").as_ptr(), &mut list.list) };
    assert_eq!((n, errno()), (-1, EINVAL));
    assert_eq!(out.value, [0x11; 8]);
    out.intact();
}

#[test]
fn swprintf_takes_its_arguments_as_a_call_gives_them() {
    type Swprintf = unsafe extern "C" fn(*mut u32, usize, *const u32, ...) -> c_int;
    let mut out = Guarded::<128>::new();
    // SAFETY: as above, with a variable argument list that the format says.
    let n = unsafe { f!(c"swprintf", Swprintf)(out.at(), 32, wide("%3$s|%1$d|%2$ls").as_ptr(), 7, wide("w").as_ptr(), c"s".as_ptr()) };
    let text: Vec<u32> = out.value.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
    assert_eq!((from_wide(&text), n), ("s|7|w".to_string(), 5));
    out.intact();
}

#[test]
fn a_wide_long_double_is_binary128() {
    let mut out = Guarded::<128>::new();
    let mut list = List::new(3, &[Arg::Quad(ONE_AND_A_HALF), Arg::Whole(9), Arg::Quad(0x3fff << 112), Arg::Double(2.5)]);
    // SAFETY: as above.
    let n = unsafe { f!(c"vswprintf", Vswprintf)(out.at(), 32, wide("[%.2Lf|%d|%8.1Lg|%.1f]").as_ptr(), &mut list.list) };
    let text: Vec<u32> = out.value.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
    assert_eq!(from_wide(&text), "[1.50|9|       1|2.5]");
    assert_eq!(n as usize, from_wide(&text).chars().count());
    out.intact();
}

#[test]
fn vsnprintf_still_truncates_and_counts_what_it_would_have_written() {
    let mut out = Guarded::<16>::new();
    let e = wide("é");
    let mut list = List::new(3, &[Arg::Whole(1234), ptr(e.as_ptr())]);
    // SAFETY: as above: 6 bytes of room.
    let n = unsafe { f!(c"vsnprintf", Vsnprintf)(out.at(), 6, c"%d%ls-end".as_ptr().cast(), &mut list.list) };
    assert_eq!(n, 4 + 2 + 4);
    assert_eq!(&out.value[..6], b"1234\xc3\0");
    out.intact();
}

// ---- scanf ----

type Sscanf = unsafe extern "C" fn(*const c_char, *const c_char, ...) -> c_int;
type Vsscanf = unsafe extern "C" fn(*const c_char, *const c_char, *mut Arguments) -> c_int;

#[test]
fn sscanf_reads_numbers_words_and_what_it_counted() {
    let mut a = Guarded::<4>::new();
    let mut b = Guarded::<16>::new();
    let mut n = Guarded::<4>::new();
    // SAFETY: as above.
    unsafe {
        let sscanf = f!(c"sscanf", Sscanf);
        let r = sscanf(c"  -17 word rest".as_ptr(), c"%d %15s%n".as_ptr(), a.at::<i32>(), b.at::<c_char>(), n.at::<i32>());
        assert_eq!(r, 2);
        assert_eq!(i32::from_le_bytes(a.value), -17);
        assert_eq!(&b.value[..5], b"word\0");
        assert_eq!(i32::from_le_bytes(n.value), 10);
    }
    a.intact();
    b.intact();
    n.intact();
}

#[test]
fn the_size_modifiers_write_what_they_say_and_no_more() {
    let mut c = Guarded::<1>::new();
    let mut h = Guarded::<2>::new();
    let mut l = Guarded::<8>::new();
    let mut z = Guarded::<8>::new();
    // SAFETY: as above.
    unsafe {
        let r = f!(c"sscanf", Sscanf)(
            c"-1 -2 -3 4".as_ptr(),
            c"%hhd %hd %lld %zu".as_ptr(),
            c.at::<i8>(),
            h.at::<i16>(),
            l.at::<i64>(),
            z.at::<usize>(),
        );
        assert_eq!(r, 4);
    }
    assert_eq!(
        (c.value[0] as i8, i16::from_le_bytes(h.value), i64::from_le_bytes(l.value), usize::from_le_bytes(z.value)),
        (-1, -2, -3, 4)
    );
    for g in [&c.before, &h.before, &l.before, &z.before] {
        assert_eq!(g, &[GUARD; 32]);
    }
    c.intact();
    h.intact();
    l.intact();
    z.intact();
}

#[test]
fn integers_take_their_base_from_the_prefix_for_i_and_saturate_as_strtoimax_does() {
    let mut v = [Guarded::<8>::new(), Guarded::<8>::new(), Guarded::<8>::new(), Guarded::<8>::new(), Guarded::<8>::new()];
    // SAFETY: as above.
    unsafe {
        let r = f!(c"sscanf", Sscanf)(
            c"0x1F 017 12 99999999999999999999 -0b101".as_ptr(),
            c"%lli %lli %lli %lld %llb".as_ptr(),
            v[0].at::<i64>(),
            v[1].at::<i64>(),
            v[2].at::<i64>(),
            v[3].at::<i64>(),
            v[4].at::<i64>(),
        );
        assert_eq!(r, 5);
    }
    let got: Vec<i64> = v.iter().map(|g| i64::from_le_bytes(g.value)).collect();
    assert_eq!(got, [31, 15, 12, i64::MAX, -5]);
    v.iter().for_each(Guarded::intact);
}

#[test]
fn x_o_u_and_p_are_unsigned() {
    let mut v = [Guarded::<8>::new(), Guarded::<8>::new(), Guarded::<8>::new(), Guarded::<8>::new()];
    // SAFETY: as above.
    unsafe {
        let r = f!(c"sscanf", Sscanf)(
            c"ff 777 -1 0x10".as_ptr(),
            c"%x %o %u %p".as_ptr(),
            v[0].at::<u32>(),
            v[1].at::<u32>(),
            v[2].at::<u32>(),
            v[3].at::<usize>(),
        );
        assert_eq!(r, 4);
    }
    assert_eq!(u32::from_le_bytes(v[0].value[..4].try_into().unwrap()), 255);
    assert_eq!(u32::from_le_bytes(v[1].value[..4].try_into().unwrap()), 511);
    assert_eq!(u32::from_le_bytes(v[2].value[..4].try_into().unwrap()), u32::MAX);
    assert_eq!(v[2].value[4..], [0x11; 4], "an unsigned int is four bytes");
    assert_eq!(u64::from_le_bytes(v[3].value), 16);
    v.iter().for_each(Guarded::intact);
}

#[test]
fn a_width_limits_a_number_and_a_string() {
    let mut a = Guarded::<4>::new();
    let mut b = Guarded::<4>::new();
    let mut s = Guarded::<8>::new();
    // SAFETY: as above.
    unsafe {
        let r = f!(c"sscanf", Sscanf)(c"123456abcdefgh".as_ptr(), c"%2d%3d%5s".as_ptr(), a.at::<i32>(), b.at::<i32>(), s.at::<c_char>());
        assert_eq!(r, 3);
    }
    assert_eq!((i32::from_le_bytes(a.value), i32::from_le_bytes(b.value)), (12, 345));
    assert_eq!(&s.value[..6], b"6abcd\0");
    a.intact();
    b.intact();
    s.intact();
}

#[test]
fn c_reads_what_it_is_told_without_skipping_blanks_and_without_a_zero() {
    let mut c = Guarded::<8>::new();
    // SAFETY: as above.
    unsafe {
        let r = f!(c"sscanf", Sscanf)(c" ab cd".as_ptr(), c"%4c".as_ptr(), c.at::<c_char>());
        assert_eq!(r, 1);
    }
    assert_eq!(c.value, *b" ab \x11\x11\x11\x11");
    c.intact();
}

#[test]
fn a_scan_set_takes_ranges_negation_and_a_first_closing_bracket() {
    let mut a = Guarded::<16>::new();
    let mut b = Guarded::<16>::new();
    let mut c = Guarded::<16>::new();
    // SAFETY: as above.
    unsafe {
        let r = f!(c"sscanf", Sscanf)(
            c"abcXYZ,tail]]X-".as_ptr(),
            c"%[a-c]%[^,],%[]a-z]".as_ptr(),
            a.at::<c_char>(),
            b.at::<c_char>(),
            c.at::<c_char>(),
        );
        assert_eq!(r, 3);
    }
    assert_eq!(&a.value[..4], b"abc\0");
    assert_eq!(&b.value[..4], b"XYZ\0");
    assert_eq!(&c.value[..7], b"tail]]\0");
    a.intact();
    b.intact();
    c.intact();
}

#[test]
fn a_scan_set_that_matches_nothing_is_a_failure_and_a_star_stores_nothing() {
    let mut a = Guarded::<8>::new();
    let mut n = Guarded::<4>::new();
    // SAFETY: as above.
    unsafe {
        assert_eq!(f!(c"sscanf", Sscanf)(c"xyz".as_ptr(), c"%[a-c]".as_ptr(), a.at::<c_char>()), 0);
        assert_eq!(a.value, [0x11; 8]);
        // `%*d` is not counted, and `%n` after it says what it read.
        assert_eq!(f!(c"sscanf", Sscanf)(c"12 abc".as_ptr(), c"%*d %n%s".as_ptr(), n.at::<i32>(), a.at::<c_char>()), 1);
        assert_eq!(i32::from_le_bytes(n.value), 3);
        assert_eq!(&a.value[..4], b"abc\0");
    }
    a.intact();
    n.intact();
}

#[test]
fn a_text_that_ends_early_answers_what_was_read_or_eof() {
    let mut a = Guarded::<4>::new();
    let mut b = Guarded::<4>::new();
    // SAFETY: as above.
    unsafe {
        let sscanf = f!(c"sscanf", Sscanf);
        assert_eq!(sscanf(c"12".as_ptr(), c"%d %d".as_ptr(), a.at::<i32>(), b.at::<i32>()), 1);
        assert_eq!(sscanf(c"".as_ptr(), c"%d".as_ptr(), a.at::<i32>()), -1, "nothing at all is EOF");
        assert_eq!(sscanf(c"   ".as_ptr(), c"%d".as_ptr(), a.at::<i32>()), -1);
        assert_eq!(sscanf(c"x".as_ptr(), c"%d".as_ptr(), a.at::<i32>()), 0, "a match failure is 0");
        assert_eq!(sscanf(c"12 x".as_ptr(), c"%d %d".as_ptr(), a.at::<i32>(), b.at::<i32>()), 1);
        // A sign alone, and `0x` with no digit after it.
        assert_eq!(sscanf(c"-".as_ptr(), c"%d".as_ptr(), a.at::<i32>()), 0);
        assert_eq!(sscanf(c"0xg".as_ptr(), c"%i%c".as_ptr(), a.at::<i32>(), b.at::<c_char>()), 2);
        assert_eq!(i32::from_le_bytes(a.value), 0);
        assert_eq!(b.value[0], b'x', "the x is the next character");
        assert_eq!(sscanf(c"5".as_ptr(), c"%d%".as_ptr(), a.at::<i32>()), -1, "a format that ends after a percent sign is EOF");
        // A literal that doesn't match stops the scan; one that the text lacks is an input failure.
        assert_eq!(sscanf(c"ab".as_ptr(), c"ax%d".as_ptr(), a.at::<i32>()), 0);
        assert_eq!(sscanf(c"a".as_ptr(), c"ax%d".as_ptr(), a.at::<i32>()), -1);
    }
    a.intact();
    b.intact();
}

#[test]
fn floats_are_float_double_and_binary128() {
    let mut f = Guarded::<4>::new();
    let mut d = Guarded::<8>::new();
    let mut q = Guarded::<16>::new();
    let mut e = Guarded::<8>::new();
    // SAFETY: as above.
    unsafe {
        let r = f!(c"sscanf", Sscanf)(
            c"1.5 -2.25e2 1.5 0x1p-2".as_ptr(),
            c"%f %lf %Lf %lf".as_ptr(),
            f.at::<f32>(),
            d.at::<f64>(),
            q.at::<u128>(),
            e.at::<f64>(),
        );
        assert_eq!(r, 4);
    }
    assert_eq!(f32::from_le_bytes(f.value), 1.5);
    assert_eq!(f64::from_le_bytes(d.value), -225.0);
    assert_eq!(u128::from_le_bytes(q.value), ONE_AND_A_HALF);
    assert_eq!(f64::from_le_bytes(e.value), 0.25);
    f.intact();
    d.intact();
    q.intact();
    e.intact();
}

#[test]
fn a_float_stops_where_the_number_does() {
    let mut d = Guarded::<8>::new();
    let mut c = Guarded::<4>::new();
    // SAFETY: as above.
    unsafe {
        let sscanf = f!(c"sscanf", Sscanf);
        assert_eq!(sscanf(c"1.5e+x".as_ptr(), c"%lf%c".as_ptr(), d.at::<f64>(), c.at::<c_char>()), 2);
        assert_eq!(f64::from_le_bytes(d.value), 1.5);
        assert_eq!(c.value[0], b'e', "the exponent that has no digits is not read");
        assert_eq!(sscanf(c"infinity!".as_ptr(), c"%lf%c".as_ptr(), d.at::<f64>(), c.at::<c_char>()), 2);
        assert!(f64::from_le_bytes(d.value).is_infinite());
        assert_eq!(c.value[0], b'!');
        assert_eq!(sscanf(c"nan(abc) ".as_ptr(), c"%lf".as_ptr(), d.at::<f64>()), 1);
        assert!(f64::from_le_bytes(d.value).is_nan());
        assert_eq!(sscanf(c".e1".as_ptr(), c"%lf".as_ptr(), d.at::<f64>()), 0);
        // The width counts the sign and the point.
        assert_eq!(sscanf(c"-12.5".as_ptr(), c"%4lf".as_ptr(), d.at::<f64>()), 1);
        assert_eq!(f64::from_le_bytes(d.value), -12.0);
    }
    d.intact();
    c.intact();
}

#[test]
fn a_long_double_is_binary128_through_a_va_list_too() {
    let mut q = Guarded::<16>::new();
    let mut list = List::new(2, &[ptr(q.at::<u8>())]);
    // SAFETY: as above.
    let r = unsafe { f!(c"vsscanf", Vsscanf)(c"1.5".as_ptr(), c"%Lf".as_ptr(), &mut list.list as *mut Arguments) };
    assert_eq!(r, 1);
    assert_eq!(u128::from_le_bytes(q.value), ONE_AND_A_HALF);
    q.intact();
}

#[test]
fn ls_and_lc_read_utf8_into_32_bit_characters() {
    let mut w = Guarded::<64>::new();
    let mut c = Guarded::<8>::new();
    // SAFETY: as above.
    unsafe {
        let r = f!(c"sscanf", Sscanf)(c"héllo wörld".as_ptr(), c"%ls %lc".as_ptr(), w.at::<u32>(), c.at::<u32>());
        assert_eq!(r, 2);
    }
    let text: Vec<u32> = w.value.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
    assert_eq!(from_wide(&text), "héllo");
    assert_eq!(u32::from_le_bytes(c.value[..4].try_into().unwrap()), 'w' as u32);
    w.intact();
    c.intact();
}

#[test]
fn m_allocates_the_string_and_the_library_frees_it() {
    let mut p = Guarded::<8>::new();
    // SAFETY: as above; the string is malloc's.
    unsafe {
        let r = f!(c"sscanf", Sscanf)(c"some-long-text-that-is-longer-than-32-bytes-yes".as_ptr(), c"%ms".as_ptr(), p.at::<*mut c_char>());
        assert_eq!(r, 1);
        let s = *p.at::<*mut c_char>();
        assert_eq!(CStr::from_ptr(s).to_str().unwrap(), "some-long-text-that-is-longer-than-32-bytes-yes");
        free(s.cast());
    }
    p.intact();
}

#[test]
fn a_stream_is_read_and_left_where_the_conversions_stopped() {
    // SAFETY: glibc's own `FILE`, as `fopen` makes it, which a library's `fscanf` is given.
    unsafe {
        let file = tmpfile();
        fputs(c"12 abc 1.5e+x tail".as_ptr(), file);
        rewind(file);
        let mut a = Guarded::<4>::new();
        let mut s = Guarded::<8>::new();
        let mut q = Guarded::<16>::new();
        let r = f!(c"fscanf", unsafe extern "C" fn(*mut c_void, *const c_char, ...) -> c_int)(
            file,
            c"%d %7s %Lf".as_ptr(),
            a.at::<i32>(),
            s.at::<c_char>(),
            q.at::<u128>(),
        );
        assert_eq!(r, 3);
        assert_eq!(i32::from_le_bytes(a.value), 12);
        assert_eq!(&s.value[..4], b"abc\0");
        assert_eq!(u128::from_le_bytes(q.value), ONE_AND_A_HALF);
        // `1.5` was read; `e+` was read too and put back, with the `x` that follows.
        assert_eq!(ftell(file), 10);
        assert_eq!(fgetc(file), i32::from(b'e'));
        a.intact();
        s.intact();
        q.intact();
        fclose(file);
    }
}

#[test]
fn vfscanf_at_the_end_of_a_stream_is_eof() {
    // SAFETY: as above.
    unsafe {
        let file = tmpfile();
        fputs(c"7".as_ptr(), file);
        fflush(file);
        rewind(file);
        let mut a = Guarded::<4>::new();
        let mut list = List::new(2, &[ptr(a.at::<u8>()), ptr(a.at::<u8>())]);
        let vfscanf = f!(c"vfscanf", unsafe extern "C" fn(*mut c_void, *const c_char, *mut Arguments) -> c_int);
        assert_eq!(vfscanf(file, c"%d".as_ptr(), &mut list.list), 1);
        let mut list = List::new(2, &[ptr(a.at::<u8>())]);
        assert_eq!(vfscanf(file, c"%d".as_ptr(), &mut list.list), -1);
        fclose(file);
    }
}

// ---- printf to a stream ----

#[test]
fn vprintf_writes_to_standard_output() {
    if std::env::var_os("SIMEE_CHILD").is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::c_text::vprintf_writes_to_standard_output", "--nocapture"])
            .env("SIMEE_CHILD", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(said.contains("<<vprintf 42 1.50>>"), "{said}");
        return;
    }
    let mut list = List::new(1, &[Arg::Whole(42), Arg::Quad(ONE_AND_A_HALF)]);
    // SAFETY: as above.
    let n = unsafe {
        f!(c"vprintf", unsafe extern "C" fn(*const c_char, *mut Arguments) -> c_int)(c"<<vprintf %d %.2Lf>>\n".as_ptr(), &mut list.list)
    };
    assert_eq!(n, 20);
    // SAFETY: glibc's.
    unsafe { fflush(std::ptr::null_mut()) };
}

// ---- more scanf ----

#[test]
fn a_wide_scan_set_and_a_wide_string_stop_where_a_character_is_not_in_them() {
    let mut a = Guarded::<64>::new();
    let mut b = Guarded::<64>::new();
    // SAFETY: as above.
    unsafe {
        let r = f!(c"sscanf", Sscanf)(c"héé!tail".as_ptr(), c"%l[h]%l[^t]".as_ptr(), a.at::<u32>(), b.at::<u32>());
        assert_eq!(r, 2);
    }
    let text = |g: &Guarded<64>| -> Vec<u32> { g.value.chunks(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect() };
    // A character that isn't ASCII is in every set but a negated one's, as bionic's `wctob` says; `!` is not in the first.
    assert_eq!(from_wide(&text(&a)), "héé");
    assert_eq!(from_wide(&text(&b)), "!");
    a.intact();
    b.intact();
}

#[test]
fn a_wide_string_that_is_not_utf8_is_an_input_failure_with_eilseq() {
    let mut a = Guarded::<32>::new();
    set_errno(0);
    // SAFETY: as above.
    unsafe {
        let r = f!(c"sscanf", Sscanf)(c"ab\xffcd".as_ptr(), c"%ls".as_ptr(), a.at::<u32>());
        assert_eq!((r, errno()), (-1, 84));
    }
    a.intact();
}

#[test]
fn the_fixed_width_sizes_of_c23_pick_the_integer_size() {
    let mut v = [Guarded::<8>::new(), Guarded::<8>::new(), Guarded::<8>::new(), Guarded::<8>::new()];
    // SAFETY: as above.
    unsafe {
        let r = f!(c"sscanf", Sscanf)(
            c"-1 -2 -3 -4".as_ptr(),
            c"%w8d %w16d %w32d %w64d".as_ptr(),
            v[0].at::<i8>(),
            v[1].at::<i16>(),
            v[2].at::<i32>(),
            v[3].at::<i64>(),
        );
        assert_eq!(r, 4);
    }
    assert_eq!(v[0].value, [0xff, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11]);
    assert_eq!(v[1].value[..2], (-2i16).to_le_bytes());
    assert_eq!(v[1].value[2..], [0x11; 6]);
    assert_eq!(v[2].value[..4], (-3i32).to_le_bytes());
    assert_eq!(v[3].value, (-4i64).to_le_bytes());
    v.iter().for_each(Guarded::intact);
}

/// Runs this test again in a process of its own, which must end the way a library that asks for what the host doesn't
/// do: with 97, naming `what`.
fn ends(test: &str, what: &str) -> bool {
    if std::env::var_os("SIMEE_CHILD").is_some() {
        return true;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("tests::c_text::{test}"), "--nocapture"])
        .env("SIMEE_CHILD", "1")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.code() == Some(97) && said.contains(what), "{:?}: {said}", out.status);
    false
}

#[test]
fn m_with_a_number_ends_the_run_naming_what_it_prevented() {
    if !ends("m_with_a_number_ends_the_run_naming_what_it_prevented", "scanf 'm' only works with %c/%s/%[") {
        return;
    }
    let mut p = Guarded::<8>::new();
    // SAFETY: the run ends before the call writes.
    unsafe { f!(c"sscanf", Sscanf)(c"12".as_ptr(), c"%md".as_ptr(), p.at::<*mut c_char>()) };
    unreachable!("the run ends");
}

#[test]
fn m_with_a_star_ends_the_run() {
    if !ends("m_with_a_star_ends_the_run", "scanf 'm' makes no sense with '*'") {
        return;
    }
    // SAFETY: as above.
    unsafe { f!(c"sscanf", Sscanf)(c"12".as_ptr(), c"%*ms".as_ptr()) };
    unreachable!("the run ends");
}

#[test]
fn a_size_that_bionic_has_no_flag_for_ends_the_run() {
    if !ends("a_size_that_bionic_has_no_flag_for_ends_the_run", "%w24 is unsupported") {
        return;
    }
    let mut p = Guarded::<8>::new();
    // SAFETY: as above.
    unsafe { f!(c"sscanf", Sscanf)(c"12".as_ptr(), c"%w24d".as_ptr(), p.at::<i32>()) };
    unreachable!("the run ends");
}
