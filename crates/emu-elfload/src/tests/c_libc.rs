//! `wcstombs`, `iswgraph`, `tmpnam`, `creat`, `gethostbyname_r`, the `regcomp` family and `pthread_attr_setguardsize` of
//! Android's C library on x86-64 Linux, called by name as a library's code would, on objects of Android's size between
//! guard bytes: the answers, `errno`, and that nothing outside the object is written.

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};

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

fn clear_errno() {
    // SAFETY: this thread's errno.
    unsafe { *libc_errno() = 0 };
}

unsafe extern "C" {
    #[link_name = "__errno_location"]
    fn libc_errno() -> *mut c_int;
}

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

fn wide(text: &str) -> Vec<u32> {
    text.chars().map(u32::from).chain([0]).collect()
}

type Wcstombs = unsafe extern "C" fn(*mut u8, *const u32, usize) -> usize;

#[test]
fn wcstombs_counts_and_writes_whole_characters_in_utf8() {
    let text = wide("a\u{e9}\u{20ac}\u{1f600}");
    let mut out = Guarded::<16>::new();
    // SAFETY: the library's function, a wide string that ends, and an object of 16 bytes.
    unsafe {
        let wcstombs = f!(c"wcstombs", Wcstombs);
        // The count, with no place to write: 1 + 2 + 3 + 4.
        assert_eq!(wcstombs(std::ptr::null_mut(), text.as_ptr(), 0), 10);
        assert_eq!(wcstombs(out.at(), text.as_ptr(), 16), 10);
        assert_eq!(&out.value[..11], "a\u{e9}\u{20ac}\u{1f600}\0".as_bytes());
        // A character that doesn't fit isn't written in part, and no NUL is written after it.
        out.value = [0x11; 16];
        assert_eq!(wcstombs(out.at(), text.as_ptr(), 5), 3);
        assert_eq!(out.value[..5], [b'a', 0xc3, 0xa9, 0x11, 0x11]);
        assert_eq!(wcstombs(out.at(), text.as_ptr(), 6), 6);
        // Room for the characters and no NUL: none is written, and it isn't counted.
        out.value = [0x11; 16];
        assert_eq!(wcstombs(out.at(), wide("ab").as_ptr(), 2), 2);
        assert_eq!(out.value[..3], [b'a', b'b', 0x11]);
        assert_eq!(wcstombs(out.at(), wide("ab").as_ptr(), 3), 2);
        assert_eq!(out.value[2], 0);
        // None asked for: nothing is read or written.
        out.value = [0x11; 16];
        assert_eq!(wcstombs(out.at(), std::ptr::null(), 0), 0);
        assert_eq!(out.value, [0x11; 16]);
        // The empty string.
        assert_eq!(wcstombs(out.at(), wide("").as_ptr(), 16), 0);
        assert_eq!(out.value[0], 0);
    }
    out.intact();
}

#[test]
fn wcstombs_refuses_a_character_that_has_no_bytes_with_eilseq() {
    let bad = [0x61, 0x20_0000, 0];
    let mut out = Guarded::<16>::new();
    clear_errno();
    // SAFETY: as above.
    unsafe {
        let wcstombs = f!(c"wcstombs", Wcstombs);
        assert_eq!((wcstombs(out.at(), bad.as_ptr(), 16), errno()), (usize::MAX, 84));
        clear_errno();
        assert_eq!((wcstombs(std::ptr::null_mut(), bad.as_ptr(), 0), errno()), (usize::MAX, 84));
    }
    out.intact();
}

#[test]
fn iswgraph_is_a_character_with_a_glyph_in_utf8() {
    // SAFETY: the library's functions.
    unsafe {
        let [iswgraph, iswgraph_l] = [c"iswgraph", c"iswgraph_l"].map(|n| f!(n, unsafe extern "C" fn(u32, *mut c_void) -> c_int));
        let nothing = std::ptr::null_mut();
        for graph in [iswgraph, iswgraph_l] {
            assert_eq!([graph(0x21, nothing), graph(b'a'.into(), nothing), graph(0x7e, nothing)], [1, 1, 1]);
            assert_eq!([graph(0x20, nothing), graph(0x0a, nothing), graph(0, nothing), graph(0x7f, nothing)], [0; 4]);
            // Past ASCII: a letter, a currency sign and an emoji, and not an ideographic space, a control or a number past Unicode.
            assert_eq!([graph(0xe9, nothing), graph(0x20ac, nothing), graph(0x1f600, nothing)], [1, 1, 1]);
            assert_eq!([graph(0x3000, nothing), graph(0x85, nothing), graph(0x11_0000, nothing), graph(u32::MAX, nothing)], [0; 4]);
        }
    }
}

type Tmpnam = unsafe extern "C" fn(*mut c_char) -> *mut c_char;

/// The folder `TMPDIR` names, set once for the tests that read it: they run in one process.
fn folder() -> std::path::PathBuf {
    static FOLDER: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    FOLDER
        .get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("c-libc-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            // SAFETY: nothing else in the test process reads or writes the environment while it is set, before any test of this file calls `tmpnam`.
            unsafe { std::env::set_var("TMPDIR", &dir) };
            dir
        })
        .clone()
}

#[test]
fn tmpnam_names_a_file_in_tmpdir_that_does_not_exist() {
    let dir = folder();
    let mut buffer = Guarded::<1024>::new();
    // SAFETY: the library's function and an object of `L_tmpnam` bytes.
    unsafe {
        let tmpnam = f!(c"tmpnam", Tmpnam);
        let got = tmpnam(buffer.at());
        assert_eq!(got, buffer.at::<c_char>());
        let name = CStr::from_ptr(got).to_str().unwrap().to_owned();
        let letters = name.strip_prefix(&format!("{}/tmp.", dir.display())).unwrap_or_else(|| panic!("{name}"));
        assert!(letters.len() == 10 && letters.bytes().all(|b| b.is_ascii_alphanumeric()), "{name}");
        assert!(!std::path::Path::new(&name).exists());
        // Another call gives another name.
        let second = CStr::from_ptr(tmpnam(buffer.at())).to_str().unwrap().to_owned();
        assert_ne!(name, second);
        // A null buffer is the function's own, which the next call writes again.
        let (one, two) = (tmpnam(std::ptr::null_mut()), tmpnam(std::ptr::null_mut()));
        assert!(!one.is_null() && one == two);
    }
    buffer.intact();
}

#[test]
fn tmpnam_has_no_name_for_a_folder_that_does_not_fit() {
    // The shape of a name and its limit are `tmpname.rs`'s own tests; here is only what `tmpnam` answers for a long one.
    let long = "d".repeat(1100);
    let template = crate::tmpname::template(Some(long.as_bytes()));
    assert!(template.is_none());
}

#[test]
fn creat_makes_an_empty_file_that_is_written_and_truncates_an_old_one() {
    let dir = folder();
    let path = CString::new(dir.join("created").to_str().unwrap()).unwrap();
    // SAFETY: the library's `creat`, and the host's calls on the file it makes.
    unsafe {
        let creat = f!(c"creat", unsafe extern "C" fn(*const c_char, c_uint) -> c_int);
        let fd = creat(path.as_ptr(), 0o640);
        assert!(fd >= 0, "{}", errno());
        assert_eq!(libc_write(fd, b"hello".as_ptr().cast(), 5), 5);
        libc_close(fd);
        let meta = std::fs::metadata(dir.join("created")).unwrap();
        assert_eq!(meta.len(), 5);
        // Write-only: reading the descriptor fails.
        let fd = creat(path.as_ptr(), 0o640);
        assert_eq!(libc_read(fd, [0u8; 4].as_mut_ptr().cast(), 4), -1);
        libc_close(fd);
        assert_eq!(std::fs::metadata(dir.join("created")).unwrap().len(), 0, "an old file is emptied");
        // The mode: 0o640 with the process's umask.
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.join("created")).unwrap().permissions().mode() & 0o750, 0o640 & 0o750);
        // A folder that isn't there says so as Android does: ENOENT.
        let none = CString::new(dir.join("no/such/file").to_str().unwrap()).unwrap();
        assert_eq!((creat(none.as_ptr(), 0o600), errno()), (-1, 2));
    }
}

unsafe extern "C" {
    #[link_name = "write"]
    fn libc_write(f: c_int, from: *const c_void, n: usize) -> isize;
    #[link_name = "read"]
    fn libc_read(f: c_int, to: *mut c_void, n: usize) -> isize;
    #[link_name = "close"]
    fn libc_close(f: c_int) -> c_int;
}

type ByName = unsafe extern "C" fn(*const c_char, *mut c_void, *mut c_char, usize, *mut *mut c_void, *mut c_int) -> c_int;

/// Android's `struct hostent`.
#[repr(C)]
struct Entry {
    name: *const c_char,
    aliases: *const *const c_char,
    family: c_int,
    length: c_int,
    addresses: *const *const u8,
}

#[test]
fn gethostbyname_r_answers_an_address_into_the_callers_buffer() {
    let mut entry = Guarded::<40>::new();
    let mut buffer = vec![0u8; 512];
    let mut result: *mut c_void = std::ptr::dangling_mut::<c_void>();
    let mut reason = -7;
    let name = c"127.0.0.1";
    // SAFETY: the library's function, an object of `struct hostent`'s size and a buffer.
    unsafe {
        let by_name = f!(c"gethostbyname_r", ByName);
        assert_eq!(by_name(name.as_ptr(), entry.at(), buffer.as_mut_ptr().cast(), buffer.len(), &mut result, &mut reason), 0);
        assert_eq!(result, entry.at::<c_void>());
        let e = &*entry.at::<Entry>();
        assert_eq!((e.family, e.length), (2, 4));
        assert_eq!(e.addresses.read().cast::<[u8; 4]>().read(), [127, 0, 0, 1]);
        assert!(e.addresses.add(1).read().is_null());
        let inside = |p: *const c_void| (buffer.as_ptr() as usize..buffer.as_ptr() as usize + buffer.len()).contains(&(p as usize));
        assert!(inside(e.name.cast()) && inside(e.addresses.cast()));
    }
    entry.intact();
}

#[test]
fn gethostbyname_r_with_a_buffer_too_small_says_erange_and_no_result() {
    let mut entry = Guarded::<40>::new();
    let mut buffer = [0u8; 8];
    let mut result: *mut c_void = std::ptr::dangling_mut::<c_void>();
    let mut reason = -7;
    // SAFETY: as above.
    unsafe {
        let by_name = f!(c"gethostbyname_r", ByName);
        let answer = by_name(c"127.0.0.1".as_ptr(), entry.at(), buffer.as_mut_ptr().cast(), buffer.len(), &mut result, &mut reason);
        assert_eq!((answer, result), (34, std::ptr::null_mut()));
        assert_eq!(reason, -1, "NETDB_INTERNAL: the reason is in errno");
    }
    entry.intact();
}

#[test]
fn gethostbyname_r_refuses_what_is_not_there() {
    let mut entry = Guarded::<40>::new();
    let mut buffer = [0u8; 256];
    let mut result: *mut c_void = std::ptr::dangling_mut::<c_void>();
    // SAFETY: as above; the nulls are the point.
    unsafe {
        let by_name = f!(c"gethostbyname_r", ByName);
        let mut go = |name: *const c_char, entry: *mut c_void, result: *mut *mut c_void| {
            by_name(name, entry, buffer.as_mut_ptr().cast(), 256, result, std::ptr::null_mut())
        };
        assert_eq!(go(std::ptr::null(), entry.at(), &mut result), 22);
        assert_eq!(result, std::ptr::null_mut(), "a result that is asked for is never left as it was");
        assert_eq!(go(c"127.0.0.1".as_ptr(), std::ptr::null_mut(), &mut result), 22);
        assert_eq!(go(c"127.0.0.1".as_ptr(), entry.at(), std::ptr::null_mut()), 22);
        // No place for the reason is allowed.
        assert_eq!(go(c"127.0.0.1".as_ptr(), entry.at(), &mut result), 0);
        assert!(!result.is_null());
    }
    entry.intact();
}

/// Bionic's `regex_t`: 32 bytes.
type Regex = Guarded<32>;
/// An array of bionic's `regmatch_t`: 16 bytes each.
type Matches<const N: usize> = Guarded<N>;

type Regcomp = unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int;
type Regexec = unsafe extern "C" fn(*const c_void, *const c_char, usize, *mut i64, c_int) -> c_int;
type Regerror = unsafe extern "C" fn(c_int, *const c_void, *mut c_char, usize) -> usize;
type Regfree = unsafe extern "C" fn(*mut c_void);

const EXTENDED: c_int = 1;
const ICASE: c_int = 2;
const NOSUB: c_int = 4;
const NEWLINE: c_int = 8;
const NOSPEC: c_int = 0x10;
const PEND: c_int = 0x20;

fn compiled(re: &mut Regex, pattern: &CStr, flags: c_int) -> c_int {
    // SAFETY: the library's function, and an object of bionic's size.
    unsafe { f!(c"regcomp", Regcomp)(re.at(), pattern.as_ptr(), flags) }
}

fn matches<const N: usize>(re: &Regex, text: &CStr, out: &mut Matches<N>, flags: c_int) -> (c_int, Vec<i64>) {
    let n = N / 16;
    out.value = [0x77; N];
    // SAFETY: the library's function, a compiled object, and an array of `n` matches of bionic's size.
    let answer = unsafe { f!(c"regexec", Regexec)(re.value.as_ptr().cast(), text.as_ptr(), n, out.value.as_mut_ptr().cast(), flags) };
    let longs = out.value.chunks(8).map(|c| i64::from_ne_bytes(c.try_into().unwrap())).collect();
    (answer, longs)
}

fn free(re: &mut Regex) {
    // SAFETY: as above.
    unsafe { f!(c"regfree", Regfree)(re.at()) };
}

#[test]
fn a_pattern_compiles_into_bionics_32_bytes_and_matches_with_8_byte_offsets() {
    let mut re = Regex::new();
    let mut out = Matches::<48>::new();
    assert_eq!(compiled(&mut re, c"b(c+)(d)?", EXTENDED), 0);
    // Magic, then `re_nsub`: two groups.
    assert_eq!(i64::from_ne_bytes(re.value[8..16].try_into().unwrap()), 2);
    let (answer, m) = matches(&re, c"abccx", &mut out, 0);
    assert_eq!(answer, 0);
    // The whole match, the first group, and the group that didn't take part: -1 both.
    assert_eq!(m, [1, 4, 2, 4, -1, -1]);
    free(&mut re);
    re.intact();
    out.intact();
}

#[test]
fn matches_past_the_groups_are_minus_one_and_a_short_array_is_never_overrun() {
    let mut re = Regex::new();
    assert_eq!(compiled(&mut re, c"a(b)", EXTENDED), 0);
    let mut out = Matches::<64>::new();
    let (answer, m) = matches(&re, c"xab", &mut out, 0);
    assert_eq!((answer, m), (0, vec![1, 3, 2, 3, -1, -1, -1, -1]));
    out.intact();
    // Room for one: the whole match only, and nothing after it.
    let mut one = Matches::<16>::new();
    let (answer, m) = matches(&re, c"xab", &mut one, 0);
    assert_eq!((answer, m), (0, vec![1, 3]));
    one.intact();
    // No match leaves the array as it was.
    let (answer, m) = matches(&re, c"xyz", &mut out, 0);
    assert_eq!((answer, m.iter().all(|&n| n == 0x7777_7777_7777_7777)), (1, true));
    free(&mut re);
    re.intact();
}

#[test]
fn the_flags_are_bionics_not_glibcs() {
    let mut re = Regex::new();
    let mut out = Matches::<16>::new();
    // REG_ICASE.
    assert_eq!(compiled(&mut re, c"HELLO", ICASE), 0);
    assert_eq!(matches(&re, c"say hello", &mut out, 0).0, 0);
    free(&mut re);
    // REG_NEWLINE is 8 here (glibc's REG_NOSUB): `^` matches after a newline, and `.` not on one.
    assert_eq!(compiled(&mut re, c"^b$", NEWLINE), 0);
    assert_eq!(matches(&re, c"a\nb\nc", &mut out, 0).0, 0);
    free(&mut re);
    assert_eq!(compiled(&mut re, c"^b$", 0), 0);
    assert_eq!(matches(&re, c"a\nb\nc", &mut out, 0).0, 1);
    free(&mut re);
    assert_eq!(compiled(&mut re, c"a.b", NEWLINE), 0);
    assert_eq!(matches(&re, c"a\nb", &mut out, 0).0, 1);
    free(&mut re);
    // REG_NOSUB is 4 here (glibc's REG_NEWLINE): the array isn't written.
    assert_eq!(compiled(&mut re, c"b", NOSUB), 0);
    let (answer, m) = matches(&re, c"abc", &mut out, 0);
    assert_eq!((answer, m.iter().all(|&n| n == 0x7777_7777_7777_7777)), (0, true));
    free(&mut re);
    // REG_NOTBOL (1) and REG_NOTEOL (2) of regexec.
    assert_eq!(compiled(&mut re, c"^a$", 0), 0);
    assert_eq!(matches(&re, c"a", &mut out, 0).0, 0);
    assert_eq!(matches(&re, c"a", &mut out, 1).0, 1);
    assert_eq!(matches(&re, c"a", &mut out, 2).0, 1);
    free(&mut re);
    re.intact();
}

#[test]
fn reg_nospec_takes_every_character_as_itself_and_not_with_reg_extended() {
    let mut re = Regex::new();
    let mut out = Matches::<16>::new();
    assert_eq!(compiled(&mut re, c"a.*[b", NOSPEC), 0);
    assert_eq!(matches(&re, c"xa.*[b", &mut out, 0), (0, vec![1, 6]));
    assert_eq!(matches(&re, c"xaxxb", &mut out, 0).0, 1);
    free(&mut re);
    assert_eq!(compiled(&mut re, c"a.b", NOSPEC | EXTENDED), 16, "REG_INVARG");
    re.intact();
}

#[test]
fn reg_pend_ends_the_pattern_where_re_endp_says() {
    let mut re = Regex::new();
    let mut out = Matches::<16>::new();
    let pattern = c"abcdef";
    // `re_endp` is the third word of bionic's object, after the magic and `re_nsub`.
    re.value[16..24].copy_from_slice(&(pattern.as_ptr() as usize + 3).to_ne_bytes());
    assert_eq!(compiled(&mut re, pattern, PEND), 0);
    assert_eq!(matches(&re, c"xxabcxx", &mut out, 0), (0, vec![2, 5]));
    assert_eq!(matches(&re, c"xxabdefx", &mut out, 0).0, 1);
    free(&mut re);
    // An end before the start, and one with a NUL before it.
    re.value[16..24].copy_from_slice(&(pattern.as_ptr() as usize - 1).to_ne_bytes());
    assert_eq!(compiled(&mut re, pattern, PEND), 12, "REG_ESPACE");
    let with_nul = b"ab\0cd\0";
    re.value[16..24].copy_from_slice(&(with_nul.as_ptr() as usize + 5).to_ne_bytes());
    // SAFETY: the library's function, a pattern that ends, and the object.
    assert_eq!(unsafe { f!(c"regcomp", Regcomp)(re.at(), with_nul.as_ptr().cast(), PEND) }, 2, "REG_BADPAT");
    re.intact();
}

#[test]
fn reg_startend_matches_a_range_and_reports_offsets_from_the_start_of_the_string() {
    let mut re = Regex::new();
    let mut out = Matches::<32>::new();
    assert_eq!(compiled(&mut re, c"^b+(c)", EXTENDED), 0);
    let text = c"abbcbbc";
    let at = |out: &mut Matches<32>, from: i64, to: i64| {
        out.value = [0x77; 32];
        out.value[..8].copy_from_slice(&from.to_ne_bytes());
        out.value[8..16].copy_from_slice(&to.to_ne_bytes());
        // SAFETY: as `matches`.
        let answer = unsafe { f!(c"regexec", Regexec)(re.value.as_ptr().cast(), text.as_ptr(), 2, out.value.as_mut_ptr().cast(), 4) };
        (answer, out.value.chunks(8).take(4).map(|c| i64::from_ne_bytes(c.try_into().unwrap())).collect::<Vec<_>>())
    };
    // `^` is the start of the range.
    assert_eq!(at(&mut out, 1, 7), (0, vec![1, 4, 3, 4]));
    assert_eq!(at(&mut out, 4, 7), (0, vec![4, 7, 6, 7]));
    // Only the range is read: the end stops the match.
    assert_eq!(at(&mut out, 1, 3).0, 1);
    // A start after the end, and a negative one.
    assert_eq!(at(&mut out, 5, 2).0, 16);
    assert_eq!(at(&mut out, -1, 2).0, 16);
    out.intact();
    // A NUL inside the range can't be matched by glibc.
    let mut out = Matches::<32>::new();
    out.value[..8].copy_from_slice(&0i64.to_ne_bytes());
    out.value[8..16].copy_from_slice(&3i64.to_ne_bytes());
    let text_with_nul = [b'b', 0, b'c', 0];
    // SAFETY: as above, with a text of three bytes and a NUL.
    let answer =
        unsafe { f!(c"regexec", Regexec)(re.value.as_ptr().cast(), text_with_nul.as_ptr().cast(), 2, out.value.as_mut_ptr().cast(), 4) };
    assert_eq!(answer, 16);
    free(&mut re);
    re.intact();
    out.intact();
}

#[test]
fn bad_patterns_say_bionics_numbers() {
    let mut re = Regex::new();
    for (pattern, flags, number) in [
        (c"a(b", EXTENDED, 8),
        (c"[a", 0, 7),
        (c"a{1", EXTENDED, 9),
        (c"a{2,1}", EXTENDED, 10),
        (c"[z-a]", 0, 11),
        (c"a\\", 0, 5),
        (c"\\(a\\)\\2", 0, 6),
        (c"[[:nope:]]", 0, 4),
    ] {
        assert_eq!(compiled(&mut re, pattern, flags), number, "{pattern:?}");
        assert_eq!(i32::from_ne_bytes(re.value[..4].try_into().unwrap()), 0, "{pattern:?}: not compiled");
    }
    // SAFETY: the library's function: the nulls are the point.
    unsafe {
        let regcomp = f!(c"regcomp", Regcomp);
        assert_eq!(regcomp(std::ptr::null_mut(), c"a".as_ptr(), 0), 16);
        assert_eq!(regcomp(re.at(), std::ptr::null(), 0), 16);
    }
    re.intact();
}

#[test]
fn an_object_that_is_not_compiled_is_refused_and_a_freed_one_too() {
    let mut re = Regex::new();
    let mut out = Matches::<16>::new();
    // An object of the library's own: whatever it holds, it isn't one of ours.
    assert_eq!(matches(&re, c"a", &mut out, 0).0, 2, "REG_BADPAT");
    re.value[..4].copy_from_slice(&0xf265i32.to_ne_bytes());
    re.value[24..32].copy_from_slice(&0x1000usize.to_ne_bytes());
    assert_eq!(matches(&re, c"a", &mut out, 0).0, 2, "the right magic and a pointer that nothing made");
    free(&mut re);
    assert_eq!(re.value[24..32], 0x1000usize.to_ne_bytes(), "a pointer that isn't ours isn't followed or changed");
    let mut re = Regex::new();
    assert_eq!(compiled(&mut re, c"a", 0), 0);
    free(&mut re);
    assert_eq!(matches(&re, c"a", &mut out, 0).0, 2, "freed");
    // Twice is nothing.
    free(&mut re);
    // SAFETY: the library's function: a null is nothing.
    unsafe { f!(c"regfree", Regfree)(std::ptr::null_mut()) };
    // And null arguments to regexec.
    // SAFETY: as above.
    unsafe {
        let regexec = f!(c"regexec", Regexec);
        assert_eq!(regexec(std::ptr::null(), c"a".as_ptr(), 0, std::ptr::null_mut(), 0), 16);
        assert_eq!(regexec(re.value.as_ptr().cast(), std::ptr::null(), 0, std::ptr::null_mut(), 0), 16);
    }
    re.intact();
}

#[test]
fn many_patterns_compile_and_free_in_threads() {
    std::thread::scope(|s| {
        for t in 0..4 {
            s.spawn(move || {
                for i in 0..50 {
                    let mut re = Regex::new();
                    let mut out = Matches::<32>::new();
                    let pattern = CString::new(format!("x{t}y{i}(z)?")).unwrap();
                    assert_eq!(compiled(&mut re, &pattern, EXTENDED), 0);
                    let text = CString::new(format!("..x{t}y{i}z")).unwrap();
                    assert_eq!(matches(&re, &text, &mut out, 0).0, 0);
                    free(&mut re);
                }
            });
        }
    });
}

#[test]
fn regerror_has_bionics_texts_and_the_size_it_needs() {
    let mut out = Guarded::<64>::new();
    let text = |code: c_int, preg: *const c_void, room: usize, out: &mut Guarded<64>| {
        out.value = [0x11; 64];
        // SAFETY: the library's function, and an object of 64 bytes.
        let needed = unsafe { f!(c"regerror", Regerror)(code, preg, out.at(), room) };
        (needed, out.value.iter().position(|&b| b == 0).map_or(String::new(), |n| String::from_utf8_lossy(&out.value[..n]).into_owned()))
    };
    assert_eq!(text(1, std::ptr::null(), 64, &mut out), (26, "regexec() failed to match".into()));
    assert_eq!(text(8, std::ptr::null(), 64, &mut out), (25, "parentheses not balanced".into()));
    assert_eq!(text(16, std::ptr::null(), 64, &mut out), (34, "invalid argument to regex routine".into()));
    assert_eq!(text(99, std::ptr::null(), 64, &mut out).1, "*** unknown regexp error code ***");
    assert_eq!(text(0, std::ptr::null(), 64, &mut out).1, "*** unknown regexp error code ***");
    // Too little room: the text is cut and ends, and the size is what all of it needs.
    assert_eq!(text(8, std::ptr::null(), 5, &mut out), (25, "pare".into()));
    assert_eq!(out.value[5], 0x11);
    // No room: nothing is written, and the size is answered.
    assert_eq!(text(8, std::ptr::null(), 0, &mut out), (25, String::new()));
    assert_eq!(out.value[..4], [0x11; 4]);
    // REG_ITOA (0o400) turns a number into its name, and REG_ATOI (255) the name in `re_endp` into a number.
    assert_eq!(text(0o400 | 2, std::ptr::null(), 64, &mut out).1, "REG_BADPAT");
    assert_eq!(text(0o400 | 77, std::ptr::null(), 64, &mut out).1, "REG_0x4d");
    let mut re = Regex::new();
    let name = c"REG_EBRACK";
    re.value[16..24].copy_from_slice(&(name.as_ptr() as usize).to_ne_bytes());
    assert_eq!(text(255, re.value.as_ptr().cast(), 64, &mut out).1, "7");
    out.intact();
}

#[test]
fn pthread_attr_setguardsize_keeps_what_getguardsize_answers() {
    let mut attr = Guarded::<56>::new();
    // SAFETY: the library's functions on an object of bionic's `pthread_attr_t` size, which glibc's fits in.
    unsafe {
        let init = f!(c"pthread_attr_init", unsafe extern "C" fn(*mut c_void) -> c_int);
        let set = f!(c"pthread_attr_setguardsize", unsafe extern "C" fn(*mut c_void, usize) -> c_int);
        let get = f!(c"pthread_attr_getguardsize", unsafe extern "C" fn(*const c_void, *mut usize) -> c_int);
        let destroy = f!(c"pthread_attr_destroy", unsafe extern "C" fn(*mut c_void) -> c_int);
        assert_eq!(init(attr.at()), 0);
        let mut size = 0;
        assert_eq!((get(attr.at(), &mut size), size), (0, 4096), "a page, as a new attribute has");
        for guard in [0, 8192, 1 << 20] {
            assert_eq!(set(attr.at(), guard), 0);
            assert_eq!((get(attr.at(), &mut size), size), (0, guard));
        }
        assert_eq!(destroy(attr.at()), 0);
    }
    attr.intact();
}

#[test]
fn nothing_here_is_a_stub() {
    for name in [
        c"wcstombs",
        c"iswgraph",
        c"iswgraph_l",
        c"tmpnam",
        c"creat",
        c"gethostbyname_r",
        c"regcomp",
        c"regexec",
        c"regerror",
        c"regfree",
        c"pthread_attr_setguardsize",
    ] {
        assert!(bionic::find(name).is_some(), "{name:?}");
    }
    // Starting a program isn't done here.
    for name in [c"system", c"popen"] {
        assert!(bionic::find(name).is_none(), "{name:?}");
    }
}
