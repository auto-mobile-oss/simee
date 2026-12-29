//! `sscanf`, `fscanf` and their `va_list` forms, as bionic's `vfscanf.cpp` does them (Android 16; `parsefloat.c` reads
//! a float, `vsscanf.c` makes a string a stream). glibc's would differ where it matters to a library: a `long double`
//! is binary128 here and the x87's 80 bits there, `%b`, `%w8d`-style sizes and `%m` are bionic's, and a number that
//! overflows is saturated as `strtoimax` does. So the format is read here, and the arguments are taken from the
//! `va_list` as bionic takes them. Characters come from a text or a glibc stream a byte at a time and are put back with
//! `ungetc`, as bionic's own buffer does.
//!
//! What is not the same as bionic: `isspace` and `iswspace` are the C locale's (ASCII), and a `%ls` with a byte
//! that no UTF-8 character starts with is an input failure, as it is there. The wide `scanf` family (`swscanf`,
//! `wscanf` and kin) is not in `abi/names.tsv` and not written.

use std::ffi::{CStr, c_char, c_int, c_void};

use crate::arch::variadic;
use crate::arch::x86_64::calls::{Arguments, Registers};
use crate::quad;
use crate::sys;
use crate::wide::{Read, State};

unsafe extern "C" {
    fn fgetc(f: *mut c_void) -> c_int;
    fn ungetc(c: c_int, f: *mut c_void) -> c_int;
    fn flockfile(f: *mut c_void);
    fn funlockfile(f: *mut c_void);
    fn malloc(size: usize) -> *mut c_void;
    fn realloc(p: *mut c_void, size: usize) -> *mut c_void;
    fn free(p: *mut c_void);
    fn strtod(s: *const c_char, end: *mut *mut c_char) -> f64;
    fn strtof(s: *const c_char, end: *mut *mut c_char) -> f32;
    #[link_name = "__errno_location"]
    fn errno() -> *mut c_int;
}

/// Where the characters come from.
trait Source {
    fn get(&mut self) -> Option<u8>;
    /// Puts back the character that `get` last answered, or one before it.
    fn put(&mut self, c: u8);
}

/// A text that ends with a zero (`vsscanf` makes it a stream whose refill finds nothing).
struct Text(*const u8);

impl Source for Text {
    fn get(&mut self) -> Option<u8> {
        // SAFETY: a string that ends, and this never goes past its zero.
        let c = unsafe { self.0.read() };
        if c == 0 {
            return None;
        }
        // SAFETY: inside the string, as there is a byte after this one at most the zero.
        self.0 = unsafe { self.0.add(1) };
        Some(c)
    }
    fn put(&mut self, _c: u8) {
        // SAFETY: only what `get` took is put back.
        self.0 = unsafe { self.0.sub(1) };
    }
}

/// A glibc `FILE`.
struct Stream(*mut c_void);

impl Source for Stream {
    fn get(&mut self) -> Option<u8> {
        // SAFETY: the caller's stream.
        u8::try_from(unsafe { fgetc(self.0) }).ok()
    }
    fn put(&mut self, c: u8) {
        // SAFETY: as above.
        unsafe { ungetc(c_int::from(c), self.0) };
    }
}

fn peek(s: &mut impl Source) -> Option<u8> {
    let c = s.get()?;
    s.put(c);
    Some(c)
}

// The flags of a conversion, as bionic's `scanf_common.h` has them.
const LONG: u32 = 0x1;
const LONGDBL: u32 = 0x2;
const SHORT: u32 = 0x4;
const SHORTSHORT: u32 = 0x8;
const LLONG: u32 = 0x10;
const POINTER: u32 = 0x20;
const SIZEINT: u32 = 0x40;
const MAXINT: u32 = 0x80;
const PTRINT: u32 = 0x100;
const NOSKIP: u32 = 0x200;
const SUPPRESS: u32 = 0x400;
const UNSIGNED: u32 = 0x800;
const ALLOCATE: u32 = 0x1000;
const SIGNOK: u32 = 0x2000;
const HAVESIGN: u32 = 0x4000;
const NDIGITS: u32 = 0x8000;
const PFXOK: u32 = 0x10000;
const PFBOK: u32 = 0x20000;
const NZDIGITS: u32 = 0x40000;

/// The most characters of a number that is read, and bionic's `BUF` less the zero.
const BUF: usize = 512;
/// `MB_CUR_MAX` of Android's UTF-8.
const MB_CUR_MAX: usize = 4;
const EILSEQ: c_int = 84;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Char,
    Class,
    String,
    Int,
    Float,
}

/// Why a conversion ended the scan.
enum Stop {
    Input,
    Match,
}

fn is_space(c: u8) -> bool {
    matches!(c, 9..=13 | b' ')
}

/// bionic's `__fortify_fatal`.
fn fatal(what: std::fmt::Arguments<'_>) -> ! {
    say!("FORTIFY: {what}");
    sys::end()
}

/// bionic's `__sccl`: the table of a scan set, from the format just after the `[`. Answers where the format goes on.
fn set(tab: &mut [bool; 256], f: &[u8], mut i: usize) -> usize {
    let at = |i: usize| f.get(i).copied().unwrap_or(0);
    let mut c = usize::from(at(i));
    i += 1;
    let negated = c == usize::from(b'^');
    if negated {
        c = usize::from(at(i));
        i += 1;
    }
    tab.fill(negated);
    if c == 0 {
        return i - 1;
    }
    let v = !negated;
    loop {
        tab[c] = v;
        loop {
            let n = usize::from(at(i));
            i += 1;
            match n {
                0 => return i - 1,
                0x5d => return i,
                0x2d => {
                    // A range, unless the `-` is last or the next is not above the last.
                    let n = usize::from(at(i));
                    if n == 0x5d || n < c {
                        c = 0x2d;
                        break;
                    }
                    i += 1;
                    while c < n {
                        c += 1;
                        tab[c] = v;
                    }
                }
                _ => {
                    c = n;
                    break;
                }
            }
        }
    }
}

/// `strtoimax` and `strtoumax` on what a conversion scanned: the sign, the base's prefix, digits. Too large is the most
/// there is, and a minus sign on an unsigned number negates it.
fn number(text: &[u8], base: u32, unsigned: bool) -> u64 {
    let (negative, mut rest) = match text.first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let prefix = match base {
        16 => *b"xX",
        2 => *b"bB",
        _ => [0, 0],
    };
    if rest.len() > 2 && rest[0] == b'0' && prefix.contains(&rest[1]) {
        rest = &rest[2..];
    }
    let mut value = 0u64;
    let mut over = false;
    for &d in rest {
        let Some(d) = char::from(d).to_digit(base) else { break };
        match value.checked_mul(u64::from(base)).and_then(|v| v.checked_add(u64::from(d))) {
            Some(v) => value = v,
            None => over = true,
        }
    }
    if unsigned {
        if over {
            u64::MAX
        } else if negative {
            value.wrapping_neg()
        } else {
            value
        }
    } else if negative {
        if over || value > 1 << 63 { i64::MIN as u64 } else { value.wrapping_neg() }
    } else if over || value > i64::MAX as u64 {
        i64::MAX as u64
    } else {
        value
    }
}

/// bionic's `parsefloat`: the longest prefix of the stream that is the start of a float, and then what was read past the
/// last whole one is put back. `None` when there is none.
fn float(s: &mut impl Source, end: usize) -> Option<Vec<u8>> {
    #[derive(Clone, Copy)]
    enum Phase {
        Start,
        GotSign,
        Inf,
        Nan,
        MaybeHex,
        Digits,
        Frac,
        Exp,
        ExpDigits,
    }
    let mut buf: Vec<u8> = Vec::new();
    let mut state = Phase::Start;
    let (mut commit, mut infnanpos) = (-1isize, 0i32);
    let (mut gotmantdig, mut ishex) = (false, false);
    while buf.len() < end {
        let Some(c) = s.get() else { break };
        let p = buf.len() as isize;
        let accepted = loop {
            match state {
                Phase::Start => {
                    state = Phase::GotSign;
                    if c == b'-' || c == b'+' {
                        break true;
                    }
                }
                Phase::GotSign => match c {
                    b'0' => {
                        state = Phase::MaybeHex;
                        commit = p;
                        break true;
                    }
                    b'I' | b'i' => {
                        state = Phase::Inf;
                        break true;
                    }
                    b'N' | b'n' => {
                        state = Phase::Nan;
                        break true;
                    }
                    _ => state = Phase::Digits,
                },
                Phase::Inf => {
                    let at = usize::try_from(infnanpos).unwrap_or(usize::MAX);
                    if at > 6 || (c != b"nfinity"[at] && c != b"NFINITY"[at]) {
                        break false;
                    }
                    if infnanpos == 1 || infnanpos == 6 {
                        commit = p;
                    }
                    infnanpos += 1;
                    break true;
                }
                Phase::Nan => {
                    match infnanpos {
                        -1 => break false,
                        0 if c != b'A' && c != b'a' => break false,
                        1 if c != b'N' && c != b'n' => break false,
                        1 => commit = p,
                        2 if c != b'(' => break false,
                        0 | 2 => {}
                        _ if c == b')' => {
                            commit = p;
                            infnanpos = -2;
                        }
                        _ if !c.is_ascii_alphanumeric() && c != b'_' => break false,
                        _ => {}
                    }
                    infnanpos += 1;
                    break true;
                }
                Phase::MaybeHex => {
                    state = Phase::Digits;
                    if c == b'X' || c == b'x' {
                        ishex = true;
                        break true;
                    }
                    // A `0` and no `x`.
                    gotmantdig = true;
                }
                Phase::Digits => {
                    if (ishex && c.is_ascii_hexdigit()) || c.is_ascii_digit() {
                        gotmantdig = true;
                    } else {
                        state = Phase::Frac;
                        if c != b'.' {
                            continue;
                        }
                    }
                    if gotmantdig {
                        commit = p;
                    }
                    break true;
                }
                Phase::Frac => {
                    if ((c == b'E' || c == b'e') && !ishex) || ((c == b'P' || c == b'p') && ishex) {
                        if !gotmantdig {
                            break false;
                        }
                        state = Phase::Exp;
                    } else if (ishex && c.is_ascii_hexdigit()) || c.is_ascii_digit() {
                        commit = p;
                        gotmantdig = true;
                    } else {
                        break false;
                    }
                    break true;
                }
                Phase::Exp => {
                    state = Phase::ExpDigits;
                    if c == b'-' || c == b'+' {
                        break true;
                    }
                }
                Phase::ExpDigits => {
                    if c.is_ascii_digit() {
                        commit = p;
                        break true;
                    }
                    break false;
                }
            }
        };
        if !accepted {
            s.put(c);
            break;
        }
        buf.push(c);
    }
    let keep = usize::try_from(commit + 1).unwrap_or(0);
    while buf.len() > keep {
        if let Some(c) = buf.pop() {
            s.put(c);
        }
    }
    (keep > 0).then_some(buf)
}

/// The character that the bytes so far are, or that they may become.
fn decode(bytes: &[u8]) -> Read {
    let mut start = State::START;
    start.read(|k| bytes.get(k).copied())
}

/// A conversion's place to put an allocated string or characters, and what has been read into it.
struct Allocation {
    at: *mut c_void,
    /// How many units it holds room for.
    capacity: usize,
}

/// One `scanf`: where it reads, its arguments, and what it has done.
struct Scan<'a, S: Source> {
    s: &'a mut S,
    a: &'a mut Arguments,
    assigned: c_int,
    read: usize,
}

impl<S: Source> Scan<'_, S> {
    /// An argument that is an address.
    unsafe fn place<T>(&mut self) -> *mut T {
        // SAFETY: the format says there is a pointer.
        unsafe { self.a.whole() as *mut T }
    }

    /// `%c`, and its wide form `%lc`.
    unsafe fn chars(&mut self, mut width: usize, flags: u32) -> Result<(), Stop> {
        if width == 0 {
            width = 1;
        }
        let units = if flags & LONG != 0 { 4 } else { 1 };
        let mut got = Allocation { at: std::ptr::null_mut(), capacity: 0 };
        let to: *mut u8 = if flags & ALLOCATE != 0 {
            // SAFETY: glibc's.
            got.at = unsafe { malloc(width.saturating_mul(units)) };
            if got.at.is_null() {
                return Err(Stop::Input);
            }
            got.at.cast()
        } else if flags & SUPPRESS != 0 {
            std::ptr::null_mut()
        } else {
            // SAFETY: as above.
            unsafe { self.place() }
        };
        let done = if flags & LONG != 0 { self.wide_chars(width, to.cast()) } else { self.narrow_chars(width, to) };
        match done {
            Ok(()) => {}
            Err(e) => {
                // SAFETY: nothing, or glibc's allocation.
                unsafe { free(got.at) };
                return Err(e);
            }
        }
        if !got.at.is_null() {
            // SAFETY: the place for the pointer is the next argument.
            unsafe { self.place::<*mut c_void>().write(got.at) };
        }
        if flags & SUPPRESS == 0 {
            self.assigned += 1;
        }
        Ok(())
    }

    fn narrow_chars(&mut self, width: usize, to: *mut u8) -> Result<(), Stop> {
        let mut n = 0;
        while n < width {
            let Some(c) = self.s.get() else { break };
            if !to.is_null() {
                // SAFETY: `width` bytes are the caller's, which is what it asked for.
                unsafe { to.add(n).write(c) };
            }
            n += 1;
        }
        if n == 0 {
            return Err(Stop::Input);
        }
        self.read += n;
        Ok(())
    }

    fn wide_chars(&mut self, mut width: usize, mut to: *mut u32) -> Result<(), Stop> {
        let mut bytes = Vec::with_capacity(MB_CUR_MAX);
        while width != 0 {
            let Some(c) = self.s.get() else {
                return if bytes.is_empty() { Ok(()) } else { Err(Stop::Input) };
            };
            if bytes.len() == MB_CUR_MAX {
                return Err(Stop::Input);
            }
            bytes.push(c);
            match decode(&bytes) {
                Read::Wrong => {
                    // SAFETY: this thread's errno.
                    unsafe { *errno() = EILSEQ };
                    return Err(Stop::Input);
                }
                Read::More => {}
                Read::Is(ch, _) => {
                    if !to.is_null() {
                        // SAFETY: room for `width` characters, which the caller said.
                        unsafe {
                            to.write_unaligned(ch);
                            to = to.add(1);
                        }
                    }
                    self.read += bytes.len();
                    width -= 1;
                    bytes.clear();
                }
            }
        }
        Ok(())
    }

    /// `%s` and `%[`, narrow and wide.
    unsafe fn string(&mut self, kind: Kind, mut width: usize, flags: u32, table: &[bool; 256]) -> Result<(), Stop> {
        if width == 0 {
            width = usize::MAX;
        }
        let wide = flags & LONG != 0;
        let unit = if wide { 4 } else { 1 };
        let mut got = Allocation { at: std::ptr::null_mut(), capacity: 0 };
        let store = flags & SUPPRESS == 0;
        let mut to: *mut u8 = std::ptr::null_mut();
        if flags & ALLOCATE != 0 {
            got.capacity = width.min(32);
            // SAFETY: glibc's.
            got.at = unsafe { malloc(got.capacity * unit) };
            if got.at.is_null() {
                return Err(Stop::Input);
            }
            to = got.at.cast();
        } else if store {
            // SAFETY: the next argument is the place.
            to = unsafe { self.place() };
        }
        let mut n = 0usize;
        let result = unsafe { self.string_into(kind, width, wide, table, &mut to, &mut got, &mut n) };
        let result = result.and_then(|()| if kind == Kind::Class && n == 0 { Err(Stop::Match) } else { Ok(()) });
        if let Err(e) = result {
            // SAFETY: nothing, or glibc's allocation.
            unsafe { free(got.at) };
            return Err(e);
        }
        if !got.at.is_null() {
            // SAFETY: the next argument is the place for the pointer.
            unsafe { self.place::<*mut c_void>().write(got.at) };
        }
        if store {
            // SAFETY: room for `n` units and a zero, which is the caller's word and an allocation's growth.
            unsafe {
                if wide {
                    to.cast::<u32>().add(n).write_unaligned(0);
                } else {
                    to.add(n).write(0);
                }
            }
            self.assigned += 1;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn string_into(
        &mut self,
        kind: Kind,
        mut width: usize,
        wide: bool,
        table: &[bool; 256],
        to: &mut *mut u8,
        got: &mut Allocation,
        n: &mut usize,
    ) -> Result<(), Stop> {
        let unit = if wide { 4 } else { 1 };
        // Room for one more unit and the zero after, when the string is allocated.
        let mut grow = |to: &mut *mut u8, n: usize| -> Result<(), Stop> {
            if got.at.is_null() || n != got.capacity {
                return Ok(());
            }
            got.capacity *= 2;
            // SAFETY: glibc's allocation, made larger.
            let bigger = unsafe { realloc(got.at, got.capacity * unit) };
            if bigger.is_null() {
                return Err(Stop::Input);
            }
            got.at = bigger;
            *to = bigger.cast();
            Ok(())
        };
        let store = !to.is_null();
        if !wide {
            while width != 0 {
                let Some(c) = self.s.get() else { break };
                if !table[usize::from(c)] {
                    self.s.put(c);
                    break;
                }
                if store {
                    // SAFETY: room for it: the caller's, or the allocation's, which grows below.
                    unsafe { to.add(*n).write(c) };
                }
                *n += 1;
                grow(to, *n)?;
                width -= 1;
                self.read += 1;
            }
            return Ok(());
        }
        let mut bytes = Vec::with_capacity(MB_CUR_MAX);
        while width != 0 {
            let Some(c) = self.s.get() else {
                return if bytes.is_empty() { Ok(()) } else { Err(Stop::Input) };
            };
            if kind == Kind::String && bytes.is_empty() && is_space(c) {
                self.s.put(c);
                break;
            }
            if bytes.len() == MB_CUR_MAX {
                return Err(Stop::Input);
            }
            bytes.push(c);
            match decode(&bytes) {
                Read::Wrong => {
                    // SAFETY: this thread's errno.
                    unsafe { *errno() = EILSEQ };
                    return Err(Stop::Input);
                }
                Read::More => {}
                Read::Is(ch, _) => {
                    let ascii = u8::try_from(ch).ok().filter(u8::is_ascii);
                    let ends = match kind {
                        Kind::Class => ascii.is_some_and(|b| !table[usize::from(b)]),
                        _ => ascii.is_some_and(is_space),
                    };
                    if ends {
                        while let Some(b) = bytes.pop() {
                            self.s.put(b);
                        }
                        break;
                    }
                    if store {
                        // SAFETY: as above.
                        unsafe { to.cast::<u32>().add(*n).write_unaligned(ch) };
                    }
                    *n += 1;
                    grow(to, *n)?;
                    self.read += bytes.len();
                    width -= 1;
                    bytes.clear();
                }
            }
        }
        if kind == Kind::Class && !bytes.is_empty() {
            return Err(Stop::Input);
        }
        Ok(())
    }

    unsafe fn int(&mut self, width: usize, mut flags: u32, mut base: u32) -> Result<(), Stop> {
        let width = if width == 0 { BUF } else { width.min(BUF) };
        flags |= SIGNOK | NDIGITS | NZDIGITS;
        let mut buf: Vec<u8> = Vec::with_capacity(width);
        while buf.len() < width {
            let Some(c) = self.s.get() else { break };
            let sign = usize::from(flags & HAVESIGN != 0);
            let ok = match c {
                b'0' => {
                    if base == 0 {
                        base = 8;
                        flags |= PFBOK | PFXOK;
                    }
                    if flags & NZDIGITS != 0 {
                        flags &= !(SIGNOK | NZDIGITS | NDIGITS);
                    } else {
                        flags &= !(SIGNOK | PFBOK | PFXOK | NDIGITS);
                    }
                    true
                }
                b'B' | b'b' if flags & PFBOK != 0 && buf.len() == 1 + sign => {
                    base = 2;
                    flags &= !PFBOK;
                    true
                }
                b'1'..=b'9' | b'A'..=b'F' | b'a'..=b'f' => {
                    if base == 0 {
                        base = 10;
                    }
                    if base != 16 && u32::from(c).wrapping_sub(u32::from(b'0')) >= base {
                        false
                    } else {
                        flags &= !(SIGNOK | PFBOK | PFXOK | NDIGITS);
                        true
                    }
                }
                b'+' | b'-' if flags & SIGNOK != 0 => {
                    flags &= !SIGNOK;
                    flags |= HAVESIGN;
                    true
                }
                b'x' | b'X' if flags & PFXOK != 0 && buf.len() == 1 + sign => {
                    base = 16;
                    flags &= !PFXOK;
                    true
                }
                _ => false,
            };
            if !ok {
                self.s.put(c);
                break;
            }
            buf.push(c);
        }
        // Only a sign: put it back. `[-+]0[BbXx]` is `[-+]0`.
        if flags & NDIGITS != 0 {
            if let Some(c) = buf.pop() {
                self.s.put(c);
            }
            return Err(Stop::Match);
        }
        if let Some(&last) = buf.last()
            && ((base == 2 && matches!(last, b'b' | b'B')) || matches!(last, b'x' | b'X'))
        {
            buf.pop();
            self.s.put(last);
        }
        if flags & SUPPRESS == 0 {
            let res = number(&buf, base, flags & UNSIGNED != 0);
            // SAFETY: the next argument is a pointer to what the size says.
            unsafe {
                if flags & (POINTER | MAXINT | LLONG | SIZEINT | PTRINT | LONG) != 0 {
                    self.place::<u64>().write_unaligned(res);
                } else if flags & SHORT != 0 {
                    self.place::<u16>().write_unaligned(res as u16);
                } else if flags & SHORTSHORT != 0 {
                    self.place::<u8>().write(res as u8);
                } else {
                    self.place::<u32>().write_unaligned(res as u32);
                }
            }
            self.assigned += 1;
        }
        self.read += buf.len();
        Ok(())
    }

    unsafe fn real(&mut self, width: usize, flags: u32) -> Result<(), Stop> {
        let width = if width == 0 || width > BUF { BUF } else { width };
        let Some(text) = float(self.s, width) else { return Err(Stop::Match) };
        if flags & SUPPRESS == 0 {
            // SAFETY: the next argument is a pointer to what the size says, and the text has no zero.
            unsafe {
                if flags & LONGDBL != 0 {
                    self.place::<u128>().write_unaligned(quad::parse(&text).value);
                } else {
                    let z = std::ffi::CString::new(text.clone()).unwrap_or_default();
                    if flags & LONG != 0 {
                        self.place::<f64>().write_unaligned(strtod(z.as_ptr(), std::ptr::null_mut()));
                    } else {
                        self.place::<f32>().write_unaligned(strtof(z.as_ptr(), std::ptr::null_mut()));
                    }
                }
            }
            self.assigned += 1;
        }
        self.read += text.len();
        Ok(())
    }
}

/// `%wN` and `%wfN` (C23): the size of an integer argument.
fn width_flag(size: usize, fast: bool) -> u32 {
    match (size, fast) {
        (8, _) => SHORTSHORT,
        (16, false) => SHORT,
        (16 | 32 | 64, true) | (64, false) => LLONG,
        (32, false) => 0,
        _ => fatal(format_args!("%w{}{size} is unsupported", if fast { "f" } else { "" })),
    }
}

/// bionic's `__svfscanf`: what the format reads of the source, into the arguments; how many were assigned, or -1 for
/// input that ended before the first.
unsafe fn scan<S: Source>(s: &mut S, format: &[u8], a: &mut Arguments) -> c_int {
    let at = |i: usize| format.get(i).copied().unwrap_or(0);
    let mut sc = Scan { s, a, assigned: 0, read: 0 };
    let mut i = 0;
    let mut table = [false; 256];
    'main: loop {
        let mut c = at(i);
        i += 1;
        if c == 0 {
            return sc.assigned;
        }
        if is_space(c) {
            while let Some(x) = sc.s.get() {
                if !is_space(x) {
                    sc.s.put(x);
                    break;
                }
                sc.read += 1;
            }
            continue;
        }
        let (mut width, mut flags, mut base) = (0usize, 0u32, 0u32);
        let kind = if c == b'%' {
            'convert: loop {
                c = at(i);
                i += 1;
                'again: loop {
                    match c {
                        b'%' => break 'convert None,
                        b'*' => flags |= SUPPRESS,
                        b'j' => flags |= MAXINT,
                        b'L' => flags |= LONGDBL,
                        b'h' if at(i) == b'h' => {
                            i += 1;
                            flags |= SHORTSHORT;
                        }
                        b'h' => flags |= SHORT,
                        b'l' if at(i) == b'l' => {
                            i += 1;
                            flags |= LLONG;
                        }
                        b'l' => flags |= LONG,
                        b'm' => flags |= ALLOCATE,
                        b'q' => flags |= LLONG,
                        b't' => flags |= PTRINT,
                        b'z' => flags |= SIZEINT,
                        b'0'..=b'9' => width = width.saturating_mul(10).saturating_add(usize::from(c - b'0')),
                        b'b' => {
                            base = 2;
                            flags |= PFBOK;
                            break 'convert Some(Kind::Int);
                        }
                        b'D' | b'd' => {
                            flags |= if c == b'D' { LONG } else { 0 };
                            base = 10;
                            break 'convert Some(Kind::Int);
                        }
                        b'i' => break 'convert Some(Kind::Int),
                        b'O' | b'o' => {
                            flags |= UNSIGNED | if c == b'O' { LONG } else { 0 };
                            base = 8;
                            break 'convert Some(Kind::Int);
                        }
                        b'u' => {
                            flags |= UNSIGNED;
                            base = 10;
                            break 'convert Some(Kind::Int);
                        }
                        b'w' => {
                            let mut size = 0usize;
                            c = at(i);
                            i += 1;
                            let fast = c == b'f';
                            if fast {
                                c = at(i);
                                i += 1;
                            }
                            while c.is_ascii_digit() {
                                size = size.saturating_mul(10).saturating_add(usize::from(c - b'0'));
                                c = at(i);
                                i += 1;
                            }
                            flags |= width_flag(size, fast);
                            continue 'again;
                        }
                        b'X' | b'x' => {
                            flags |= PFXOK | UNSIGNED;
                            base = 16;
                            break 'convert Some(Kind::Int);
                        }
                        b'e' | b'E' | b'f' | b'F' | b'g' | b'G' | b'a' | b'A' => break 'convert Some(Kind::Float),
                        b's' => {
                            table.fill(true);
                            for w in [b'\t', b'\n', 0x0b, 0x0c, b'\r', b' '] {
                                table[usize::from(w)] = false;
                            }
                            break 'convert Some(Kind::String);
                        }
                        b'[' => {
                            i = set(&mut table, format, i);
                            flags |= NOSKIP;
                            break 'convert Some(Kind::Class);
                        }
                        b'c' => {
                            flags |= NOSKIP;
                            break 'convert Some(Kind::Char);
                        }
                        b'p' => {
                            flags |= POINTER | PFXOK | UNSIGNED;
                            base = 16;
                            break 'convert Some(Kind::Int);
                        }
                        b'n' => {
                            if flags & SUPPRESS == 0 {
                                let n = sc.read as u64;
                                // SAFETY: the next argument is a pointer to what the size says.
                                unsafe {
                                    if flags & SHORTSHORT != 0 {
                                        sc.place::<u8>().write(n as u8);
                                    } else if flags & SHORT != 0 {
                                        sc.place::<u16>().write_unaligned(n as u16);
                                    } else if flags & (LONG | SIZEINT | PTRINT | LLONG | MAXINT) != 0 {
                                        sc.place::<u64>().write_unaligned(n);
                                    } else {
                                        sc.place::<u32>().write_unaligned(n as u32);
                                    }
                                }
                            }
                            continue 'main;
                        }
                        // A format that ends after the percent sign.
                        0 => return -1,
                        _ => {
                            // The old spellings: a capital letter is the long one, and the rest read an integer.
                            if c.is_ascii_uppercase() {
                                flags |= LONG;
                            }
                            base = 10;
                            break 'convert Some(Kind::Int);
                        }
                    }
                    break 'again;
                }
            }
        } else {
            None
        };
        let Some(kind) = kind else {
            // A character that is to be there, a `%` among them.
            match sc.s.get() {
                None => return finish(&sc, Stop::Input),
                Some(x) if x != c => {
                    sc.s.put(x);
                    return finish(&sc, Stop::Match);
                }
                Some(_) => sc.read += 1,
            }
            continue;
        };
        if flags & ALLOCATE != 0 && matches!(kind, Kind::Int | Kind::Float) {
            fatal(format_args!("scanf 'm' only works with %c/%s/%["));
        }
        if flags & (ALLOCATE | SUPPRESS) == (ALLOCATE | SUPPRESS) {
            fatal(format_args!("scanf 'm' makes no sense with '*'"));
        }
        // A conversion that needs input.
        if peek(sc.s).is_none() {
            return finish(&sc, Stop::Input);
        }
        if flags & NOSKIP == 0 {
            loop {
                match sc.s.get() {
                    None => return finish(&sc, Stop::Input),
                    Some(x) if is_space(x) => sc.read += 1,
                    Some(x) => {
                        sc.s.put(x);
                        break;
                    }
                }
            }
        }
        // SAFETY: the format says what the arguments are.
        let done = unsafe {
            match kind {
                Kind::Char => sc.chars(width, flags),
                Kind::Class | Kind::String => sc.string(kind, width, flags, &table),
                Kind::Int => sc.int(width, flags, base),
                Kind::Float => sc.real(width, flags),
            }
        };
        if let Err(stop) = done {
            return finish(&sc, stop);
        }
    }
}

/// What the scan answers when it ends early: the count, and -1 if input ended before any was assigned.
fn finish<S: Source>(sc: &Scan<'_, S>, stop: Stop) -> c_int {
    match stop {
        Stop::Input if sc.assigned == 0 => -1,
        _ => sc.assigned,
    }
}

// A `va_list` comes as the address of one, which the caller doesn't use again.
pub unsafe extern "C" fn vsscanf(text: *const c_char, format: *const c_char, list: &mut Arguments) -> c_int {
    // SAFETY: strings that end, and the arguments the format asks for.
    unsafe { scan(&mut Text(text.cast()), CStr::from_ptr(format).to_bytes(), list) }
}

pub unsafe extern "C" fn vfscanf(file: *mut c_void, format: *const c_char, list: &mut Arguments) -> c_int {
    let file = super::stdio::file(file);
    // SAFETY: the caller's stream, locked as bionic's `vfscanf` does, a format that ends, and its arguments.
    unsafe {
        flockfile(file);
        let r = scan(&mut Stream(file), CStr::from_ptr(format).to_bytes(), list);
        funlockfile(file);
        r
    }
}

variadic! {
    sscanf, sscanf_with;
    fscanf, fscanf_with;
}

unsafe extern "C" fn sscanf_with(r: &mut Registers, stack: *const u8) {
    let [text, format] = r.first();
    let answer = unsafe { vsscanf(text as *const c_char, format as *const c_char, &mut r.after(stack, 2)) };
    r.answer(i64::from(answer));
}

unsafe extern "C" fn fscanf_with(r: &mut Registers, stack: *const u8) {
    let [file, format] = r.first();
    let answer = unsafe { vfscanf(file as *mut c_void, format as *const c_char, &mut r.after(stack, 2)) };
    r.answer(i64::from(answer));
}
