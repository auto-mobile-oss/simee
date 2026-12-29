//! `printf` and `scanf`. The format is read here, and each conversion done alone: by the host's own functions, with
//! its argument laid out as Apple's, or by [`quad`] for a `long double`.

use std::ffi::{CStr, CString, c_char, c_int, c_void};

use super::text::utf8;
use super::{errno, error, set_errno, unsupported};
use crate::calls::Arguments;
use crate::quad::{self, Spec};
use crate::sys;

/// A character of a format and of what is made of it: a byte, or a `wchar_t`.
pub trait Unit: Copy {
    fn new(ascii: u8) -> Self;
    /// This one if it is ASCII, else 0xff.
    fn ascii(self) -> u8;
}
impl Unit for u8 {
    fn new(ascii: u8) -> u8 {
        ascii
    }
    fn ascii(self) -> u8 {
        if self.is_ascii() { self } else { 0xff }
    }
}
impl Unit for u32 {
    fn new(ascii: u8) -> u32 {
        u32::from(ascii)
    }
    fn ascii(self) -> u8 {
        u8::try_from(self).unwrap_or(0xff).ascii()
    }
}

/// A number in a format, or `*` for one among the arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    Is(usize),
    Argument,
}

/// The size of a conversion's argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    Bits(u32),
    Quad,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Conversion {
    pub spec: Spec,
    pub width: Count,
    pub precision: Option<Count>,
    pub size: Size,
    pub letter: u8,
}

/// Reads the conversion that starts at `f[*i]`, after its `%`. `None` for a numbered argument, which nothing uses.
pub fn conversion<T: Unit>(f: &[T], i: &mut usize) -> Option<Conversion> {
    let at = |i: usize| f.get(i).map_or(0, |c| c.ascii());
    let count = |i: &mut usize| {
        if at(*i) == b'*' {
            *i += 1;
            return Count::Argument;
        }
        let mut n = 0usize;
        while at(*i).is_ascii_digit() {
            n = n.saturating_mul(10).saturating_add(usize::from(at(*i) - b'0'));
            *i += 1;
        }
        // The most an `int` holds.
        Count::Is(n.min(0x7fff_ffff))
    };
    let mut s = Spec::default();
    loop {
        match at(*i) {
            b'-' => s.left = true,
            b'+' => s.plus = true,
            b' ' => s.space = true,
            b'#' => s.alternate = true,
            b'0' => s.zero = true,
            b'\'' => {}
            _ => break,
        }
        *i += 1;
    }
    let width = count(i);
    if at(*i) == b'$' {
        return None;
    }
    let precision = (at(*i) == b'.').then(|| {
        *i += 1;
        count(i)
    });
    let mut size = Size::Bits(32);
    loop {
        size = match (at(*i), size) {
            (b'h', Size::Bits(16)) => Size::Bits(8),
            (b'h', _) => Size::Bits(16),
            (b'l' | b'j' | b'z' | b't' | b'q', _) => Size::Bits(64),
            (b'L', _) => Size::Quad,
            _ => break,
        };
        *i += 1;
    }
    let letter = at(*i);
    *i += 1;
    Some(Conversion { spec: s, width, precision, size, letter })
}

/// What the format and its arguments make. `Err` has what came before a character that can't be written, and `errno`
/// says so.
///
/// # Safety
/// The arguments are those the format asks for.
pub unsafe fn render<T: Unit>(f: &[T], a: &mut Arguments) -> Result<Vec<T>, Vec<T>> {
    let before = errno();
    let mut out = Vec::with_capacity(f.len() + 64);
    let mut i = 0;
    while let Some(&c) = f.get(i) {
        i += 1;
        if c.ascii() != b'%' {
            out.push(c);
        } else if f.get(i).is_some_and(|c| c.ascii() == b'%') {
            out.push(c);
            i += 1;
        } else {
            let Some(c) = conversion(f, &mut i) else { unsupported("printf", "a numbered argument before", i as i64) };
            if unsafe { convert(c, a, before, &mut out) }.is_none() {
                return Err(out);
            }
        }
    }
    set_errno(before);
    Ok(out)
}

unsafe fn convert<T: Unit>(c: Conversion, a: &mut Arguments, error: c_int, out: &mut Vec<T>) -> Option<()> {
    let mut s = c.spec;
    s.width = match c.width {
        Count::Is(n) => n,
        Count::Argument => {
            let n = unsafe { a.whole() } as i32;
            s.left |= n < 0;
            n.unsigned_abs() as usize
        }
    };
    s.precision = match c.precision {
        None => None,
        Some(Count::Is(n)) => Some(n),
        // A negative one is as none.
        Some(Count::Argument) => usize::try_from(unsafe { a.whole() } as i32).ok(),
    };
    let long = c.size == Size::Bits(64);
    let shift = 64 - if let Size::Bits(n) = c.size { n } else { 64 };
    let text;
    let (value, as_host) = match c.letter {
        b'd' | b'i' => ((((unsafe { a.whole() } << shift) as i64) >> shift) as u64, "lld"),
        b'o' | b'u' | b'x' | b'X' => (
            unsafe { a.whole() } << shift >> shift,
            [("llo", b'o'), ("llu", b'u'), ("llx", b'x'), ("llX", b'X')].iter().find(|l| l.1 == c.letter)?.0,
        ),
        b'c' | b'C' => (u64::from(unsafe { a.whole() } as u32), if long || c.letter == b'C' { "lc" } else { "c" }),
        b's' | b'S' => (unsafe { a.whole() }, if long || c.letter == b'S' { "ls" } else { "s" }),
        b'p' => (unsafe { a.whole() }, "p"),
        b'm' => {
            text = CString::new(crate::errno::name(error)).unwrap_or_default();
            (text.as_ptr() as u64, "s")
        }
        letter @ (b'a' | b'A' | b'e' | b'E' | b'f' | b'F' | b'g' | b'G') => {
            if c.size == Size::Quad {
                let made = quad::text(unsafe { a.quad() }, letter, s);
                out.extend(made.bytes().map(T::new));
                return Some(());
            }
            let letters = ["a", "A", "e", "E", "f", "F", "g", "G"];
            (unsafe { a.double() }.to_bits(), *letters.iter().find(|l| l.as_bytes()[0] == letter)?)
        }
        letter => unsupported("printf", "the conversion", i64::from(letter)),
    };
    let mut format = String::from("%");
    for (is, flag) in [(s.left, '-'), (s.plus, '+'), (s.space, ' '), (s.alternate, '#'), (s.zero, '0')] {
        if is {
            format.push(flag);
        }
    }
    if s.width > 0 {
        format.push_str(&s.width.to_string());
    }
    if let Some(p) = s.precision {
        format.push_str(&format!(".{p}"));
    }
    format.push_str(as_host);
    unsafe { by_host(&format, value, size_of::<T>() == 4, |c| out.push(c)) }
}

/// One conversion by the host's `printf`, of one value in the eight bytes Apple gives each.
unsafe fn by_host<T: Unit>(format: &str, value: u64, wide: bool, mut out: impl FnMut(T)) -> Option<()> {
    let slot = [value];
    let list = slot.as_ptr().cast_mut().cast::<c_void>();
    set_errno(0);
    if wide {
        let format: Vec<u32> = format.chars().map(u32::from).chain([0]).collect();
        let mut room = 128usize;
        loop {
            let mut made = vec![0u32; room];
            let n = unsafe { sys::vswprintf_l(made.as_mut_ptr(), room, utf8(), format.as_ptr(), list) };
            if let Ok(n) = usize::try_from(n) {
                // SAFETY: `T` is `u32` here: it is `wide` when it has four bytes, and there are two kinds.
                made[..n].iter().for_each(|c| out(unsafe { std::mem::transmute_copy::<u32, T>(c) }));
                return Some(());
            }
            // The Mac says only that it failed: for want of room, unless it names a character.
            if errno() == 92 || room > 1 << 28 {
                return failed();
            }
            room *= 4;
        }
    }
    let format = CString::new(format).ok()?;
    // Not `vasprintf`: the Mac's says that there is no memory, whatever went wrong.
    let mut few = [0u8; 128];
    let mut many = Vec::new();
    let n = unsafe { sys::vsnprintf_l(few.as_mut_ptr().cast(), few.len(), utf8(), format.as_ptr(), list) };
    let Ok(n) = usize::try_from(n) else { return failed() };
    let made = if n < few.len() {
        &few[..n]
    } else {
        many.resize(n + 1, 0u8);
        unsafe { sys::vsnprintf_l(many.as_mut_ptr().cast(), n + 1, utf8(), format.as_ptr(), list) };
        &many[..n]
    };
    // `%c` may have written a zero: `n` counts it.
    // SAFETY: `T` is `u8` here.
    made.iter().for_each(|c| out(unsafe { std::mem::transmute_copy::<u8, T>(c) }));
    Some(())
}

fn failed() -> Option<()> {
    set_errno(error(errno()));
    None
}

/// The characters before the zero.
pub unsafe fn wide<'a>(s: *const u32) -> &'a [u32] {
    unsafe { std::slice::from_raw_parts(s, sys::wcslen(s)) }
}

pub unsafe extern "C" fn vsscanf(text: *const c_char, format: *const c_char, list: *const Arguments) -> c_int {
    unsafe { scan(Some(text), format, list, |format, slots| sys::vsscanf_l(text, utf8(), format, slots)) }
}

/// Every argument is an address, which the host takes as it is, but a `long double`'s: the text it covers is found
/// with two `%n` and read here. That is for a text: a stream's is gone by then.
pub unsafe fn scan(
    text: Option<*const c_char>,
    format: *const c_char,
    list: *const Arguments,
    host: impl FnOnce(*const c_char, *mut c_void) -> c_int,
) -> c_int {
    let mut a = unsafe { *list };
    let f = unsafe { CStr::from_ptr(format) }.to_bytes();
    let at = |i: usize| f.get(i).copied().unwrap_or(0);
    let mut out: Vec<u8> = Vec::with_capacity(f.len() + 16);
    let mut slots: Vec<u64> = Vec::new();
    // Where each `long double` goes, and the start and end of its text. Each stays in its place while the list grows.
    let mut quads: Vec<(*mut u128, Box<[c_int; 2]>)> = Vec::new();
    let mut i = 0;
    while i < f.len() {
        let start = i;
        i += 1;
        if at(start) != b'%' {
            out.push(at(start));
            continue;
        }
        let skip = at(i) == b'*';
        i += usize::from(skip);
        let width = i;
        while at(i).is_ascii_digit() {
            i += 1;
        }
        let size = i;
        if matches!(at(i), b'$' | b'm') {
            unsupported("scanf", "the modifier", i64::from(at(i)));
        }
        while matches!(at(i), b'h' | b'l' | b'j' | b'z' | b't' | b'q' | b'L') {
            i += 1;
        }
        let letter = at(i);
        i += 1;
        if f.get(size..i).is_some_and(|s| s.contains(&b'L')) && matches!(letter | 32, b'a' | b'e' | b'f' | b'g') {
            if text.is_none() {
                unsupported("fscanf", "a long double, conversion", i64::from(letter));
            }
            out.extend_from_slice(b" %n%*");
            out.extend_from_slice(&f[width..size]);
            out.extend_from_slice(&[b'l', letter]);
            if skip {
                continue;
            }
            out.extend_from_slice(b"%n");
            let place = Box::new([0, -1]);
            let [from, to] = [0, 1].map(|n| (&raw const place[n]) as u64);
            slots.extend([from, to]);
            quads.push((unsafe { a.whole() } as *mut u128, place));
            continue;
        }
        if letter == b'[' {
            i += usize::from(at(i) == b'^');
            i += usize::from(at(i) == b']');
            while !matches!(at(i), 0 | b']') {
                i += 1;
            }
            i += 1;
        }
        // One that isn't finished ends the format.
        let Some(whole) = f.get(start..i) else { break };
        out.extend_from_slice(whole);
        if !skip && letter != b'%' {
            slots.push(unsafe { a.whole() });
        }
    }
    let out = CString::new(out).unwrap_or_default();
    let r = host(out.as_ptr(), slots.as_ptr().cast_mut().cast());
    let Some(text) = text else { return r };
    let mut found = 0;
    for (to, place) in &quads {
        // Written by the host through the addresses above.
        let [from, till] = unsafe { std::ptr::from_ref(&**place).read_volatile() };
        if till < 0 {
            break;
        }
        let covered = unsafe { std::slice::from_raw_parts(text.add(from as usize).cast::<u8>(), (till - from) as usize) };
        unsafe { to.write_unaligned(quad::parse(covered).value) };
        found += 1;
    }
    if r < 0 && found == 0 { r } else { r.max(0) + found }
}
