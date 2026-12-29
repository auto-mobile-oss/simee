//! Libraries made by hand, loaded and called with a Java environment that has just what the loader asks of one.
//! The cases of the C loader's `loader_test.c` that need no Java; `java` and `registers` have the others. Its timings
//! are not ported yet.

use std::cell::Cell;

use super::made::*;
use crate::library::{File, Library, Source};
use crate::sys;

/// Pages between two that nobody may touch, and how many areas this thread has.
pub mod guard {
    use super::*;
    const PAGE: usize = 16384;
    thread_local!(pub static AREAS: Cell<isize> = const { Cell::new(0) });

    pub fn map(size: usize) -> Option<*mut u8> {
        let all = sys::map(size + 2 * PAGE, sys::NONE)?;
        AREAS.set(AREAS.get() + 1);
        // SAFETY: inside the pages that were just made.
        unsafe {
            let at = all.add(PAGE);
            assert_eq!(sys::mprotect(at.cast(), size, sys::READ | sys::WRITE), 0);
            Some(at)
        }
    }

    pub fn unmap(at: *mut u8, size: usize) {
        AREAS.set(AREAS.get() - 1);
        // SAFETY: `at` is one `map` answered for this size.
        assert_eq!(unsafe { sys::munmap(at.sub(PAGE).cast(), size + 2 * PAGE) }, 0);
    }
}

/// One library alone, with nothing but Android's own to look in.
pub fn alone(bytes: &[u8]) -> Result<Library, String> {
    File::read(c"/made.so", bytes.into())?.map(0)?.link(&[Source::System])
}

fn load(m: &Made) -> Result<Library, String> {
    alone(&m.bytes)
}

fn word(l: &Library, at: u64) -> u64 {
    // SAFETY: the callers ask for words of a segment that may be read.
    unsafe { ((l.exports.base + at) as *const u64).read() }
}

/// Calls JNI_OnLoad with nothing.
fn on_load(l: &Library) -> i32 {
    // SAFETY: the made library's, which looks at no argument.
    unsafe { std::mem::transmute::<usize, extern "C" fn(usize, usize) -> i32>(l.on_load.unwrap().address())(0, 0) }
}

/// Runs this test again in a process of its own, which must end by naming `what`. True in that process.
pub fn ends(test: &str, what: &str) -> bool {
    if std::env::var_os("SIMEE_CHILD").is_some() {
        return true;
    }
    let mut c = std::process::Command::new(std::env::current_exe().unwrap());
    let out = c.args(["--exact", &format!("tests::{test}"), "--nocapture"]).env("SIMEE_CHILD", "1").output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.code() == Some(97) && said.contains(what), "{:?}: {said}", out.status);
    false
}

/// An app that sends its standard error somewhere else, as one does that logs it, doesn't lose what the loader says.
#[test]
fn what_the_loader_says_stays_on_the_first_standard_error() {
    if !ends("mac::what_the_loader_says_stays_on_the_first_standard_error", "said: later") {
        return;
    }
    crate::said::keep();
    let elsewhere = std::fs::File::create("/dev/null").unwrap();
    // SAFETY: an open file in place of another, in this process alone.
    assert_eq!(unsafe { crate::sys::dup2(std::os::fd::AsRawFd::as_raw_fd(&elsewhere), 2) }, 2);
    crate::said::line(format_args!("said: later"));
    std::process::exit(97);
}

#[test]
fn plain_loads() {
    assert_eq!(on_load(&load(&Made::new()).unwrap()), 0x1_0001);
    assert_eq!(alone(b"").unwrap_err(), "not an arm64 library");
}

#[test]
fn code_and_data_share_a_page() {
    let mut m = Made::new();
    m.segment(0, 5, 0, 0x3000);
    m.segment(1, 6, 0x3000, 0x5000);
    assert!(load(&m).unwrap_err().contains("share"));
}

#[test]
fn on_load_is_code_or_nothing() {
    for value in [0x7fff_0000, (1 << 32) + CODE, DATA, CODE + 2] {
        let mut m = Made::new();
        m.symbol(2, 9, 0x12, 1, value);
        assert_eq!(load(&m).unwrap_err(), "JNI_OnLoad is not in its code", "{value:#x}");
    }
}

#[test]
fn names_before_symbols() {
    let mut m = Made::new();
    m.bytes.copy_within(NAMES as usize..NAMES as usize + 34, 0x300);
    m.tag(5, 0x300);
    assert!(load(&m).unwrap().on_load.is_some());
}

#[test]
fn initializers() {
    let mut m = Made::new();
    m.initializers(INITS, &[0, u64::MAX]);
    assert!(load(&m).unwrap().init.is_empty());
    m.initializers(INITS, &[0x12_3456]);
    assert_eq!(load(&m).unwrap_err(), "an initializer is not in its code");
    m.initializers(INITS, &[CODE]);
    m.packed(&[INITS]);
    assert_eq!(load(&m).unwrap().init.len(), 1);
    m.tag(12, CODE + 12);
    let l = load(&m).unwrap();
    assert_eq!((l.init.len(), l.init[0].address() - l.init[1].address()), (2, 12), "the old kind first");
    m.tag(12, DATA);
    assert_eq!(load(&m).unwrap_err(), "an initializer is not in its code");
}

#[test]
fn constant_like_thread_pointer() {
    // A constant beside the code, in the same segment, that equals `mrs x3, TPIDR_EL0`; one section of 12 bytes.
    let mut m = Made::new();
    m.put(40, SECTIONS);
    m.put(56, 64 << 16 | 2 << 32 | 3);
    (0..).zip([1 << 32, 6, CODE, CODE, 12]).for_each(|(i, v)| m.put(SECTIONS + 64 + 8 * i, v));
    m.put(CODE + 8, 0xd53b_d043_d65f_03c0);
    let l = load(&m).unwrap();
    assert_eq!((l.reads, word(&l, CODE + 8) >> 32), (0, 0xd53b_d043));
    // Without that section all of the segment is code.
    m.put(40, 0);
    assert_eq!(load(&m).unwrap().reads, 1);
}

#[test]
fn read_into_zero_register() {
    let mut m = Made::new();
    m.code(&[0xd53b_d05f, 0x5280_0020]);
    assert_eq!(on_load(&load(&m).unwrap()), 1);
}

#[test]
fn write_of_thread_pointer() {
    if ends("mac::write_of_thread_pointer", "made.so called the instruction msr TPIDR_EL0") {
        let mut m = Made::new();
        m.code(&[0xd51b_d040]);
        on_load(&load(&m).unwrap());
    }
}

/// A library's own `svc`, without the C library: the answer is the kernel's, and nothing but x0 changes.
#[test]
fn supervisor_call() {
    let run = |before: &[u32], number: u32, after: &[u32]| {
        let mut m = Made::new();
        // movz x8, #number; svc #0; and ret at the end
        m.code(&[before, &[0xd280_0008 | number << 5, 0xd400_0001], after, &[0xd65f_03c0]].concat());
        on_load(&load(&m).unwrap())
    };
    assert_eq!(run(&[], 172, &[]), std::process::id() as i32, "getpid");
    // movn x0, #0
    assert_eq!(run(&[0x9280_0000], 57, &[]), -9, "close(-1) is EBADF, below 0");
    // movz x1, #7 and x17, #5; then add x0, x1, x17; add x0, x0, x8
    assert_eq!(run(&[0xd280_00e1, 0xd280_00b1], 178, &[0x8b11_0020, 0x8b08_0000]), 7 + 5 + 178, "the other registers stay");
    if ends("mac::supervisor_call", "syscall: the number 219 is not supported on the host") {
        run(&[], 219, &[]);
    }
}

/// A Mac ends a process that reads the size of its caches' lines, as every library that changes code does.
#[test]
fn the_size_of_a_cache_line() {
    let mut m = Made::new();
    // mrs x0, CTR_EL0; mrs x9, CTR_EL0; sub x9, x9, x0; add x0, x0, x9; ret
    m.code(&[0xd53b_0020, 0xd53b_0029, 0xcb00_0129, 0x8b09_0000, 0xd65f_03c0]);
    assert_eq!(on_load(&load(&m).unwrap()), 0x4_0004);
}

#[test]
fn missing_data() {
    let mut m = Made::new();
    m.relocation(0, DATA, 3 << 32 | 1025, 0);
    m.relocations(1);
    assert!(load(&m).unwrap_err().contains("data data_sym"));
}

/// A symbol with no type may be data: it is taken for a function only where the linkage table alone names it.
#[test]
fn missing_and_untyped() {
    let mut m = Made::new();
    m.symbol(1, 1, 0x10, 0, 0);
    m.relocation(0, DATA, 1 << 32 | 1025, 0);
    m.relocations(1);
    assert!(load(&m).unwrap_err().contains("doesn't say whether that is data"));
    m.relocations(0);
    m.tag(23, RELAS);
    m.tag(2, 24);
    assert_eq!(load(&m).unwrap().missing().collect::<Vec<_>>(), [c"nowhere"]);
}

#[test]
fn many_uses_of_one_missing_function() {
    let mut m = Made::new();
    (0..80).for_each(|n| m.relocation(n, DATA, 1 << 32 | 1026, 0));
    m.relocations(80);
    assert_eq!(load(&m).unwrap().missing().count(), 1);
}

#[test]
fn values_that_relocations_write() {
    let mut m = Made::new();
    m.symbol(1, 1, 0x12, 0xfff1, 1234);
    m.relocation(0, DATA, 1 << 32 | 1025, 0);
    m.relocation(1, DATA + 8, 2 << 32 | 257, 4);
    m.relocation(2, DATA + 16, 1027, 0x40);
    m.relocation(3, DATA + 32, 257, 6);
    m.relocations(4);
    // Android's own names for the packed ones.
    m.put(TABLE, DATA + 24);
    m.tag(0x6fff_e000, TABLE);
    m.tag(0x6fff_e001, 8);
    let l = load(&m).unwrap();
    let base = l.image.address();
    assert_eq!([0, 8, 16, 24, 32].map(|i| word(&l, DATA + i)), [1234, base + CODE + 4, base + 0x40, base, 6]);
    m.relocation(0, DATA, 1024, 0);
    assert_eq!(load(&m).unwrap_err(), "relocation type 1024");
}

#[test]
fn relocations_only_into_data() {
    let refused = "a relocation is not in the library's data";
    // NAMES + 24: over the names' last byte, so that a missing function's name ran on.
    for at in [CODE, NAMES + 24, 0x7ffc, 0x8000, DATA + 4, u64::MAX - 7] {
        let mut m = Made::new();
        m.relocation(0, at, 1027, 0xd400_0001);
        m.relocations(1);
        assert_eq!(load(&m).unwrap_err(), refused, "{at:#x}");
        let mut m = Made::new();
        m.packed(&[at]);
        assert_eq!(load(&m).unwrap_err(), refused, "{at:#x}, packed");
    }
    let mut m = Made::new();
    m.packed(&[3]);
    assert_eq!(load(&m).unwrap_err(), "its RELR relocations begin with a bitmap");
    m.packed(&[0x7ff8, 3]);
    assert_eq!(load(&m).unwrap_err(), refused, "a bitmap past the end");
}

/// A branch reaches 128 MB: the library may be larger, but not what lies between its first changed instruction and its end.
#[test]
fn a_library_may_be_larger_than_a_branch_reaches() {
    let made = || {
        let mut m = Made::new();
        // mrs x3, TPIDR_EL0, and JNI_OnLoad as it was.
        m.code(&[0xd53b_d043, 0x5280_0020, 0x72a0_0020, 0xd65f_03c0]);
        m
    };
    let mut m = made();
    m.behind(300 << 20);
    let l = load(&m).unwrap();
    assert_eq!((l.reads, on_load(&l)), (1, 0x1_0001));
    let mut m = made();
    // The writable segment's size in memory.
    m.put(m.header(1) + 40, 130 << 20);
    assert_eq!(load(&m).unwrap_err(), "its code is too far from what replaces 1 instructions");
}

#[test]
fn a_library_may_be_built_for_smaller_pages() {
    for by in [0x1000, 0x2000, 0x3000, 0x4000] {
        let mut m = Made::new();
        m.behind(by);
        m.put(m.header(0) + 48, 0x1000);
        m.put(m.header(1) + 48, 0x1000);
        // PT_GNU_RELRO, the first 4 KB of what is written.
        let seal = [4 << 32 | 0x6474_e552, DYNAMIC, DYNAMIC + by, 0, 0x1000, 0x1000, 1];
        (0..).zip(seal).for_each(|(i, v)| m.put(m.header(3) + 8 * i, v));
        m.put(52, 56 << 16 | 4 << 32);
        m.relocation(0, DATA + by, 1027, CODE + by);
        m.tag(7, RELAS + by);
        m.tag(8, 24);
        let l = load(&m).unwrap();
        assert_eq!((l.exports.base % 0x1000, on_load(&l)), (0, 0x1_0001), "{by:#x}");
        assert_eq!(word(&l, DATA + by), l.exports.base + CODE + by, "{by:#x}");
        // What is written later is on a page with the end of what isn't.
        // SAFETY: the made library's own variable, which nothing else reads or writes.
        unsafe { ((l.exports.base + DATA + by) as *mut u64).write_volatile(7) };
        assert_eq!(word(&l, DATA + by), 7);
    }
}

#[test]
fn a_refusal_gives_memory_back() {
    let mut m = Made::new();
    m.relocation(0, DATA, 1 << 32 | 1026, 0);
    m.relocation(1, DATA, 1000, 0);
    m.relocations(2);
    let before = guard::AREAS.get();
    assert!(load(&m).is_err());
    assert_eq!(guard::AREAS.get(), before);
}

/// `SEED`, `COUNT`, `LIBRARIES` (paths with `:` between them) and `OUT`, where a line for each file goes: its number,
/// a hash of its bytes, and what the loader said. To be compared with the same lines from the C loader.
#[test]
#[ignore = "takes minutes, and real libraries"]
fn many_changed_files() {
    use std::io::Write as _;
    let get = |n: &str| std::env::var(n).unwrap_or_default();
    let mut from: Vec<Vec<u8>> = get("LIBRARIES").split(':').filter(|p| !p.is_empty()).map(|p| std::fs::read(p).unwrap()).collect();
    from.push(Made::full().bytes);
    let (seed, count) = (get("SEED").parse().unwrap_or(1), get("COUNT").parse().unwrap_or(60_000));
    let mut out = std::io::BufWriter::new(std::fs::File::create(get("OUT")).unwrap());
    for n in 0..count {
        let b = changed(&from[n as usize % from.len()], seed, n);
        let r = alone(&b);
        let hash = b.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &x| (h ^ u64::from(x)).wrapping_mul(0x100_0000_01b3));
        writeln!(out, "{n} {hash:016x} {}", r.map_or_else(|e| e.replace('\n', " "), |_| "ok".into())).unwrap();
    }
}

/// The library `host_app`'s end to end test packs into its fixture app is what [`Made::fixture`] makes. After a change
/// to that, `SIMEE_WRITE_FIXTURE=1` writes the file.
#[test]
fn the_fixture_apps_library_is_the_one_made_here() {
    let made = Made::fixture();
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/tests/libfixture.so");
    if std::env::var_os("SIMEE_WRITE_FIXTURE").is_some() {
        std::fs::write(path, &made.bytes).unwrap();
    }
    assert!(std::fs::read(path).unwrap() == made.bytes, "src/tests/libfixture.so is stale");
    assert_eq!(on_load(&load(&made).unwrap()), 0x1_0006);
}

/// What Kotlin's `Natives` packs is read as it was written, and nothing shorter is.
#[test]
fn what_java_packs_for_a_window_is_read_whole_or_not_at_all() {
    use crate::window::{Rect, Shape, within, words};
    let ints = |all: &[i32]| all.iter().flat_map(|n| n.to_ne_bytes()).collect::<Vec<u8>>();
    let whole = |bytes: &[u8], read: &dyn Fn(&[u8]) -> bool| (0..bytes.len()).all(|n| !read(&bytes[..n])) && read(bytes);

    // A key: its kind, source, device, action, flags and meta, two times, and its code, repeats and scan code.
    let key = [ints(&[1, 0x101, 4, 0, 8, 0]), 5i64.to_ne_bytes().to_vec(), 6i64.to_ne_bytes().to_vec(), ints(&[29, 0, 30])].concat();
    assert!(whole(&key, &|b| crate::input::read(b).is_some()));
    let numbers: Vec<i32> = (0..crate::configuration::NUMBERS as i32).collect();
    let configuration = [b"enUS".to_vec(), ints(&numbers)].concat();
    assert!(whole(&configuration, &|b| crate::configuration::read(b).is_some()));

    let shape = |width, height, format| words(Shape { width, height, format });
    assert_eq!((shape(3, 1, 4), shape(1080, 2400, 1), shape(16384, 16384, 1)), (Some(1), Some(1_296_000), Some(134_217_728)));
    for (w, h, f) in [(0, 1, 1), (1, -1, 1), (16385, 1, 1), (i32::MAX, i32::MAX, 1), (1, 1, 0), (1, 1, 22)] {
        assert_eq!(shape(w, h, f), None, "{w}x{h} format {f}");
    }

    let all = Rect { left: 0, top: 0, right: 100, bottom: 50 };
    let sides = |r: Rect| [r.left, r.top, r.right, r.bottom];
    let part = |left, top, right, bottom| sides(within(Rect { left, top, right, bottom }, all));
    assert_eq!((part(10, 20, 30, 40), part(-5, -5, 500, 10)), ([10, 20, 30, 40], [0, 0, 100, 10]));
    assert_eq!((part(5, 5, 5, 9), part(200, 0, 300, 50)), (sides(all), sides(all)), "a part that is empty is all of it");
}
