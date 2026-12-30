//! `regcomp`, `regexec`, `regerror` and `regfree` with bionic's `regex_t` and `regmatch_t` (`regex.h`, Android 16) over
//! glibc's matcher.
//!
//! bionic's `regex_t` is 32 bytes (a magic number, `re_nsub`, `re_endp` and a pointer) and glibc's is 64, so the
//! library's object only holds the magic and a pointer to what this module made: glibc's own `regex_t` in a box that no
//! library sees, the same box for each compile, found again by the pointer (a pointer that isn't in the set of live ones is
//! never followed). bionic's `regoff_t` is 8 bytes and glibc's 4, so the matches are converted both ways, and a library's
//! `nmatch` is never more than the pattern's groups plus one to glibc: the rest of the array is `-1`, as bionic fills it.
//! The flags are bionic's (`REG_NEWLINE` is 8 and `REG_NOSUB` 4 there, 4 and 8 in glibc), and so are the error numbers
//! and their texts.
//!
//! What is not the same as bionic's matcher: the syntax is glibc's (a pattern that bionic refuses, such as `a**` or an
//! empty group, may be accepted); a pattern with a NUL in it (`REG_PEND`) and a text with a NUL in it (`REG_STARTEND`)
//! answer `REG_BADPAT` and `REG_INVARG`, as glibc can't be told a length; and `REG_NOSPEC` is for basic patterns only.

use std::collections::HashSet;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::{Mutex, PoisonError};

unsafe extern "C" {
    #[link_name = "regcomp"]
    fn glibc_regcomp(preg: *mut Glibc, pattern: *const c_char, flags: c_int) -> c_int;
    #[link_name = "regexec"]
    fn glibc_regexec(preg: *const Glibc, text: *const c_char, nmatch: usize, pmatch: *mut Match4, flags: c_int) -> c_int;
    #[link_name = "regfree"]
    fn glibc_regfree(preg: *mut Glibc);
}

const REG_EXTENDED: c_int = 1;
const REG_ICASE: c_int = 2;
const REG_NOSUB: c_int = 4;
const REG_NEWLINE: c_int = 8;
const REG_NOSPEC: c_int = 0x10;
const REG_PEND: c_int = 0x20;
const REG_NOTBOL: c_int = 1;
const REG_NOTEOL: c_int = 2;
const REG_STARTEND: c_int = 4;

const NOMATCH: c_int = 1;
const BADPAT: c_int = 2;
const EPAREN: c_int = 8;
const ESPACE: c_int = 12;
const INVARG: c_int = 16;
/// `REG_ATOI` and `REG_ITOA`, the two ways `regerror` converts a code and its name.
const ATOI: c_int = 255;
const ITOA: c_int = 0o400;

/// The magic number of a compiled `regex_t`, and of none.
const MAGIC: c_int = 0xf265;
/// bionic refuses a pattern of more than this many bytes (`INT_MAX / sizeof(sop)`).
const LONGEST: usize = (i32::MAX / 8) as usize;
/// The longest text that `REG_STARTEND` copies.
const LARGEST_TEXT: i64 = 1 << 30;

/// bionic's `regex_t`.
#[repr(C)]
pub struct Regex {
    magic: c_int,
    groups: usize,
    end: *const c_char,
    compiled: *mut c_void,
}

/// bionic's `regmatch_t`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Match {
    start: i64,
    end: i64,
}

/// glibc's `regmatch_t`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Match4 {
    start: c_int,
    end: c_int,
}

/// glibc's `regex_t`: 64 bytes, which only glibc reads.
#[repr(C, align(8))]
struct Glibc([u8; 64]);

struct Compiled {
    glibc: Glibc,
    groups: usize,
    flags: c_int,
}

/// The `Compiled` that are alive, by address.
static LIVE: Mutex<Option<HashSet<usize>>> = Mutex::new(None);

fn live<R>(f: impl FnOnce(&mut HashSet<usize>) -> R) -> R {
    f(LIVE.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(HashSet::new))
}

/// glibc's error number for bionic's.
fn error(glibc: c_int) -> c_int {
    match glibc {
        // REG_EEND, "premature end of the pattern"; REG_ESIZE, "too big"; REG_ERPAREN, "unmatched )".
        14 => BADPAT,
        15 => ESPACE,
        16 => EPAREN,
        n => n,
    }
}

/// A pattern as glibc reads it: with `REG_NOSPEC` each character that a basic pattern gives a meaning is quoted.
fn quoted(pattern: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pattern.len() * 2 + 1);
    for &b in pattern {
        if b"\\.[*^$".contains(&b) {
            out.push(b'\\');
        }
        out.push(b);
    }
    out
}

pub unsafe extern "C" fn regcomp(preg: *mut Regex, pattern: *const c_char, flags: c_int) -> c_int {
    if preg.is_null() || pattern.is_null() || flags & REG_NOSPEC != 0 && flags & REG_EXTENDED != 0 {
        return INVARG;
    }
    // SAFETY: a string that ends, as `regcomp` is given one, or one that ends where `re_endp` says with `REG_PEND`.
    let text = unsafe {
        if flags & REG_PEND != 0 {
            let length = (*preg).end.offset_from(pattern);
            let Ok(length) = usize::try_from(length) else { return ESPACE };
            if length >= LONGEST {
                return ESPACE;
            }
            std::slice::from_raw_parts(pattern.cast::<u8>(), length)
        } else {
            CStr::from_ptr(pattern).to_bytes()
        }
    };
    if text.len() >= LONGEST {
        return ESPACE;
    }
    if text.contains(&0) {
        return BADPAT;
    }
    let mut own = if flags & REG_NOSPEC != 0 { quoted(text) } else { text.to_vec() };
    own.push(0);
    let host = [(REG_EXTENDED, 1), (REG_ICASE, 2), (REG_NEWLINE, 4), (REG_NOSUB, 8)]
        .iter()
        .filter(|(android, _)| flags & android != 0)
        .fold(0, |n, (_, glibc)| n | glibc);
    let mut compiled = Box::new(Compiled { glibc: Glibc([0; 64]), groups: 0, flags });
    // SAFETY: a pattern that ends, and a `regex_t` of glibc's size that stays where it is until `regfree`.
    let answer = unsafe { glibc_regcomp(&raw mut compiled.glibc, own.as_ptr().cast(), host) };
    if answer != 0 {
        // SAFETY: the library's object, which isn't compiled.
        unsafe { (*preg).magic = 0 };
        return error(answer);
    }
    // glibc keeps the number of groups where its `regex_t` has it, as the first word after its buffers.
    compiled.groups = groups_of(&compiled.glibc);
    let (groups, at) = (compiled.groups, Box::into_raw(compiled));
    live(|set| set.insert(at as usize));
    // SAFETY: the library's object, of bionic's size.
    unsafe { preg.write(Regex { magic: MAGIC, groups, end: (*preg).end, compiled: at.cast() }) };
    0
}

/// `re_nsub` of glibc's `regex_t` (`off regex_t.re_nsub 48` in `abi/glibc.tsv`).
fn groups_of(glibc: &Glibc) -> usize {
    usize::from_ne_bytes(glibc.0[48..56].try_into().unwrap_or([0; 8]))
}

/// The compiled pattern of a library's `regex_t`: none for an object that isn't one of `regcomp`'s that is alive.
unsafe fn compiled<'a>(preg: *const Regex) -> Option<&'a Compiled> {
    // SAFETY: the library's object, of bionic's size.
    let (magic, at) = unsafe { ((*preg).magic, (*preg).compiled) };
    if magic != MAGIC || !live(|set| set.contains(&(at as usize))) {
        return None;
    }
    // SAFETY: one of this module's, alive until `regfree`, which the library doesn't call during a match.
    Some(unsafe { &*at.cast::<Compiled>() })
}

pub unsafe extern "C" fn regexec(preg: *const Regex, string: *const c_char, nmatch: usize, pmatch: *mut Match, flags: c_int) -> c_int {
    if preg.is_null() || string.is_null() {
        return INVARG;
    }
    // SAFETY: the library's `regex_t`.
    let Some(c) = (unsafe { compiled(preg) }) else { return BADPAT };
    let wanted = if c.flags & REG_NOSUB != 0 || pmatch.is_null() { 0 } else { nmatch };
    if flags & REG_STARTEND != 0 && pmatch.is_null() {
        return INVARG;
    }
    let (mut own, mut offset) = (Vec::new(), 0);
    let mut text = string;
    if flags & REG_STARTEND != 0 {
        // SAFETY: the library's first match, which says where its text is.
        let Match { start, end } = unsafe { pmatch.read() };
        if start < 0 || start > end {
            return INVARG;
        }
        if end - start > LARGEST_TEXT {
            return ESPACE;
        }
        // SAFETY: the library's text, from `start` for as long as it says.
        own.extend_from_slice(unsafe { std::slice::from_raw_parts(string.cast::<u8>().add(start as usize), (end - start) as usize) });
        if own.contains(&0) {
            return INVARG;
        }
        own.push(0);
        (text, offset) = (own.as_ptr().cast(), start);
    }
    let used = wanted.min(c.groups + 1);
    let mut found = vec![Match4 { start: -1, end: -1 }; used];
    // SAFETY: a compiled pattern, a text that ends, and room for `used` matches.
    let answer = unsafe {
        glibc_regexec(
            &raw const c.glibc,
            text,
            used,
            if used == 0 { std::ptr::null_mut() } else { found.as_mut_ptr() },
            flags & (REG_NOTBOL | REG_NOTEOL),
        )
    };
    if answer != 0 {
        return if answer == NOMATCH { NOMATCH } else { error(answer) };
    }
    for i in 0..wanted {
        let m = found.get(i).filter(|m| m.start >= 0);
        // SAFETY: the library's array of `nmatch` matches.
        unsafe {
            pmatch.add(i).write(
                m.map_or(Match { start: -1, end: -1 }, |m| Match { start: i64::from(m.start) + offset, end: i64::from(m.end) + offset }),
            )
        };
    }
    0
}

pub unsafe extern "C" fn regfree(preg: *mut Regex) {
    if preg.is_null() {
        return;
    }
    // SAFETY: the library's `regex_t`.
    let Some(c) = (unsafe { compiled(preg) }) else { return };
    let at = std::ptr::from_ref(c).cast_mut();
    live(|set| set.remove(&(at as usize)));
    // SAFETY: the box of `regcomp`, which no other `regfree` can find any more; and the library's object.
    unsafe {
        let mut own = Box::from_raw(at);
        glibc_regfree(&raw mut own.glibc);
        (*preg).magic = 0;
        (*preg).compiled = std::ptr::null_mut();
    }
}

/// bionic's `regerror` texts: the name and the explanation of each number (`regerror.c`).
const ERRORS: [(&str, &str); 16] = [
    ("REG_NOMATCH", "regexec() failed to match"),
    ("REG_BADPAT", "invalid regular expression"),
    ("REG_ECOLLATE", "invalid collating element"),
    ("REG_ECTYPE", "invalid character class"),
    ("REG_EESCAPE", "trailing backslash (\\)"),
    ("REG_ESUBREG", "invalid backreference number"),
    ("REG_EBRACK", "brackets ([ ]) not balanced"),
    ("REG_EPAREN", "parentheses not balanced"),
    ("REG_EBRACE", "braces not balanced"),
    ("REG_BADBR", "invalid repetition count(s)"),
    ("REG_ERANGE", "invalid character range"),
    ("REG_ESPACE", "out of memory"),
    ("REG_BADRPT", "repetition-operator operand invalid"),
    ("REG_EMPTY", "empty (sub)expression"),
    ("REG_ASSERT", "\"can't happen\" -- you found a bug"),
    ("REG_INVARG", "invalid argument to regex routine"),
];

/// The text for a code, as `regerror` gives it: the length with the NUL, and what of it fits.
fn message(code: c_int, name: Option<&[u8]>) -> String {
    let named = |n: c_int| usize::try_from(n - 1).ok().and_then(|i| ERRORS.get(i));
    if code == ATOI {
        return ERRORS.iter().position(|(n, _)| Some(n.as_bytes()) == name).map_or("0".into(), |i| (i + 1).to_string());
    }
    if code & ITOA != 0 {
        let target = code & !ITOA;
        return named(target).map_or_else(|| format!("REG_0x{target:x}"), |(n, _)| (*n).into());
    }
    named(code).map_or("*** unknown regexp error code ***", |(_, text)| text).into()
}

pub unsafe extern "C" fn regerror(code: c_int, preg: *const Regex, buffer: *mut c_char, size: usize) -> usize {
    // SAFETY: with `REG_ATOI` the library's `regex_t` has the name to convert in `re_endp`, a string that ends.
    let name = if code == ATOI && !preg.is_null() && !unsafe { (*preg).end }.is_null() {
        Some(unsafe { CStr::from_ptr((*preg).end) }.to_bytes())
    } else {
        None
    };
    let text = message(code, name);
    if size > 0 && !buffer.is_null() {
        let n = text.len().min(size - 1);
        // SAFETY: `size` bytes of the library's, of which `n` and the NUL are written.
        unsafe {
            std::ptr::copy_nonoverlapping(text.as_ptr(), buffer.cast(), n);
            buffer.add(n).cast::<u8>().write(0);
        }
    }
    text.len() + 1
}
