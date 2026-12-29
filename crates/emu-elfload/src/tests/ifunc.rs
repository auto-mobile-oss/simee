//! Functions chosen when a library is linked (#5875): `R_X86_64_IRELATIVE` and `STT_GNU_IFUNC` symbols, on libraries made byte
//! by byte (`made`). No library built by an NDK has one: none was tried.

use std::sync::PoisonError;

use super::made::{CODE, DATA, Made, RELAS};
use crate::library::{File, Library, Source, address};
use crate::thread;

const SEVEN: u64 = CODE + 0x10;
const RESOLVER: u64 = CODE + 0x20;
const IRELATIVE: u64 = 37;
const RELATIVE: u64 = 8;
const SLOT: u64 = 7;
const GLOB_DAT: u64 = 6;
const ABS64: u64 = 1;
/// The symbol `pick`, which is the sixth.
const PICK: u64 = 5 << 32;

fn link(m: &Made, scope: &[Source]) -> Result<Library, String> {
    let _one = super::java::ONE.lock().unwrap_or_else(PoisonError::into_inner);
    File::read(c"/made.so", m.bytes.clone())?.map(thread::free_block())?.link(scope)
}

fn word(l: &Library, at: u64) -> u64 {
    // SAFETY: a word of the library's data, which is readable and stays while `l` does.
    unsafe { ((l.exports.base + at) as *const u64).read() }
}

fn calls(at: u64) -> u32 {
    // SAFETY: the function of `x86_64`, which takes nothing and answers a number.
    unsafe { std::mem::transmute::<u64, extern "C" fn() -> u32>(at)() }
}

#[test]
fn a_hidden_function_chosen_at_load_time_is_written_as_what_its_resolver_answers() {
    let mut m = Made::x86_64();
    m.relocation(0, DATA, IRELATIVE, RESOLVER);
    m.relocations(1);
    let l = link(&m, &[Source::System]).unwrap();
    assert_eq!(word(&l, DATA), l.exports.base + SEVEN);
    assert_eq!(calls(word(&l, DATA)), 7);
}

#[test]
fn an_exported_one_is_written_by_jump_slot_glob_dat_and_64_and_dlsym_answers_the_function() {
    let mut m = Made::x86_64();
    // The procedure linkage table's own, and the other two in the ordinary table; the 64 has an addend.
    m.relocation(0, DATA, SLOT | PICK, 0);
    m.tag(23, RELAS);
    m.tag(2, 24);
    m.relocation(1, DATA + 8, GLOB_DAT | PICK, 0);
    m.relocation(2, DATA + 16, ABS64 | PICK, 8);
    m.tag(7, RELAS + 24);
    m.tag(8, 48);
    let l = link(&m, &[Source::System]).unwrap();
    let base = l.exports.base;
    assert_eq!([word(&l, DATA), word(&l, DATA + 8), word(&l, DATA + 16)], [base + SEVEN, base + SEVEN, base + SEVEN + 8]);
    assert_eq!(address(&[Source::Library(l.exports.clone())], c"pick"), Some(base + SEVEN));
}

#[test]
fn a_library_loaded_with_it_uses_an_exported_one_and_dlsym_answers_the_function_not_the_resolver() {
    let first = link(&Made::x86_64(), &[Source::System]).unwrap();
    let scope = [Source::System, Source::Library(first.exports.clone())];
    // `pick` is another library's here: the symbol has no section.
    let mut second = Made::x86_64();
    second.symbol(5, 34, 0x12, 0, 0);
    second.relocation(0, DATA, SLOT | PICK, 0);
    second.relocation(1, DATA + 8, GLOB_DAT | PICK, 0);
    second.relocations(2);
    let l = link(&second, &scope).unwrap();
    assert_eq!([word(&l, DATA), word(&l, DATA + 8)], [first.exports.base + SEVEN; 2]);
}

#[test]
fn a_resolver_reads_what_is_relocated_whatever_the_order_of_the_table() {
    let mut m = Made::x86_64();
    // mov rax, [rip + DATA + 8 - (RESOLVER + 7)]; ret
    let distance = (DATA + 8 - (RESOLVER + 7)) as u32;
    m.bytes_at(RESOLVER, &[&[0x48, 0x8b, 0x05][..], &distance.to_le_bytes(), &[0xc3]].concat());
    // The IRELATIVE comes first, and what it reads is written by the RELATIVE behind it.
    m.relocation(0, DATA, IRELATIVE, RESOLVER);
    m.relocation(1, DATA + 8, RELATIVE, SEVEN);
    m.relocations(2);
    let l = link(&m, &[Source::System]).unwrap();
    assert_eq!(word(&l, DATA), l.exports.base + SEVEN);
}

#[test]
fn a_resolver_outside_the_code_is_refused_naming_the_relocation_and_never_called() {
    let guard = super::guard::AREAS.get();
    for resolver in [DATA + 0x100, 0x7000_0000, u64::MAX - 7] {
        let mut m = Made::x86_64();
        m.relocation(0, DATA, IRELATIVE, resolver);
        m.relocations(1);
        let why = link(&m, &[Source::System]).expect_err("refused");
        assert!(why.contains("R_X86_64_IRELATIVE") && why.contains(&format!("{resolver:#x}")), "{why}");
        assert_eq!(super::guard::AREAS.get(), guard, "the pages are given back");
    }
    // A symbol's: a function that is in the data.
    let mut m = Made::x86_64();
    m.symbol(5, 34, 0x1a, 1, DATA + 0x100);
    m.relocation(0, DATA, SLOT | PICK, 0);
    m.relocations(1);
    let why = link(&m, &[Source::System]).expect_err("refused");
    assert!(why.contains("pick") && why.contains("resolver"), "{why}");
    assert_eq!(super::guard::AREAS.get(), guard);
    // Another library's, which dlsym answers none for.
    let mut m = Made::x86_64();
    m.symbol(5, 34, 0x1a, 1, DATA + 0x100);
    let l = link(&m, &[Source::System]).unwrap();
    assert_eq!(address(&[Source::Library(l.exports.clone())], c"pick"), None);
    let mut other = Made::x86_64();
    other.symbol(5, 34, 0x12, 0, 0);
    other.relocation(0, DATA, SLOT | PICK, 0);
    other.relocations(1);
    let why = link(&other, &[Source::System, Source::Library(l.exports.clone())]).expect_err("refused");
    assert!(why.contains("pick") && why.contains("resolver"), "{why}");
}

#[test]
fn the_relro_pages_end_read_only_with_the_answer_in_them() {
    let mut m = Made::x86_64();
    m.relocation(0, DATA, IRELATIVE, RESOLVER);
    m.relocations(1);
    // PT_GNU_RELRO over the page of DATA, as a linker makes it for a table of such functions.
    m.segment(3, 4, DATA & !0x3fff, 0x4000);
    m.put(m.header(3), 4 << 32 | 0x6474_e552);
    m.put(56, 4 | 64 << 16 | 1 << 32);
    let l = link(&m, &[Source::System]).unwrap();
    assert_eq!(word(&l, DATA), l.exports.base + SEVEN);
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
    let page = l.exports.base + (DATA & !0x3fff);
    let flags = maps.lines().find_map(|line| {
        let (range, rest) = line.split_once(' ')?;
        let (from, to) = range.split_once('-')?;
        let (from, to) = (u64::from_str_radix(from, 16).ok()?, u64::from_str_radix(to, 16).ok()?);
        (from <= page && page < to).then(|| rest[..4].to_owned())
    });
    assert_eq!(flags.as_deref(), Some("r--p"));
}

#[test]
fn a_resolver_that_reads_a_slot_that_is_glibcs_is_refused_before_it_is_called() {
    let mut m = Made::x86_64();
    // mov rax, fs:[0x10]; ret: bionic's slot 2 is glibc's thread descriptor.
    m.bytes_at(RESOLVER, &[0x64, 0x48, 0x8b, 0x04, 0x25, 0x10, 0, 0, 0, 0xc3]);
    m.relocation(0, DATA, IRELATIVE, RESOLVER);
    m.relocations(1);
    let guard = super::guard::AREAS.get();
    let why = link(&m, &[Source::System]).expect_err("refused");
    assert!(why.contains("%fs:0x10"), "{why}");
    assert_eq!(super::guard::AREAS.get(), guard);
}

#[test]
fn what_another_library_exports_is_not_called_before_that_library_is_linked() {
    let file = File::read(c"/first.so", Made::x86_64().bytes).unwrap();
    let _one = super::java::ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let one = file.map(thread::free_block()).unwrap();
    drop(_one);
    let mut second = Made::x86_64();
    second.symbol(5, 34, 0x12, 0, 0);
    second.relocation(0, DATA, SLOT | PICK, 0);
    second.relocations(1);
    let why = link(&second, &[Source::System, Source::Library(one.exports.clone())]).expect_err("refused");
    assert!(why.contains("pick") && why.contains("not linked yet"), "{why}");
    assert_eq!(address(&[Source::Library(one.exports.clone())], c"pick"), None);
}
