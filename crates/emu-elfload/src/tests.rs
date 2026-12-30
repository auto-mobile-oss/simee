//! What each host can test: reading a file's headers and tables. The rest, in `mac`, runs where the loader does.

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod bionic;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod calls;
#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64")))]
mod gl;
#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64")))]
mod java;
#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64")))]
mod java_gl;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod mac;
// Most of what it makes is for the tests that load it, on a Mac.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod c_functions;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod c_host;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod c_libc;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod c_text;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod fonts;
#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64")))]
pub mod guard;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod ifunc;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod linux;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod loaded;
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
mod made;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod many;
#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64")))]
mod opensl;
mod pure;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod registers;
#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64")))]
mod sound;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod x86_64;

use emu_elfmath::{Layout, Machine};
use made::{DATA, DYNAMIC, Made, NAMES, RELAS};

use crate::plan::{Headers, Place, Tables, Target, relocations};

fn read(m: &Made) -> Result<(usize, u32), String> {
    let headers = Headers::read(&m.bytes, Machine::Arm64)?;
    let image = Layout::new(&headers.segments, m.bytes.len() as u64).ok_or("layout")?;
    let t = Tables::read(&m.bytes, &headers, image)?;
    Ok((t.needed.len(), t.symbols.count))
}

#[test]
fn headers_and_tables_are_read() {
    let mut m = Made::new();
    m.tag(1, 1);
    m.relocation(0, DATA, 3 << 32 | 1025, 7);
    m.relocation(1, DATA + 8, 1027, 64);
    m.relocations(2);
    assert_eq!(read(&m), Ok((1, 5)));
    let headers = Headers::read(&m.bytes, Machine::Arm64).unwrap();
    let image = Layout::new(&headers.segments, m.bytes.len() as u64).unwrap();
    let t = Tables::read(&m.bytes, &headers, image).unwrap();
    assert_eq!(t.name(9), Some(c"JNI_OnLoad"));
    let places: Vec<Place> = t.symbols.each().map(|s| s.place).collect();
    assert_eq!(places, [Place::Absent, Place::Here, Place::Absent, Place::Absent]);
    let r: Vec<_> = relocations(t.rela, false).map(|r| (r.at, r.addend, r.target)).collect();
    assert_eq!(r, [(DATA, 7, Target::Symbol(3)), (DATA + 8, 64, Target::Image)]);
}

#[test]
fn what_no_library_says_is_refused() {
    let refused = |change: &dyn Fn(&mut Made)| {
        let mut m = Made::new();
        change(&mut m);
        read(&m).unwrap_err()
    };
    assert_eq!(refused(&|m| m.bytes.truncate(63)), "not an arm64 library");
    assert_eq!(refused(&|m| m.bytes[18] = 62), "not an arm64 library", "an x86-64 one");
    assert_eq!(refused(&|m| m.put(32, u64::MAX - 7)), "bad program headers");
    assert_eq!(refused(&|m| m.segment(0, 7, 0, 0x4000)), "a segment can be both written and run");
    assert_eq!(refused(&|m| m.put(m.header(2) + 16, u64::MAX - 15)), "no dynamic section", "it wraps");
    assert_eq!(refused(&|m| m.put(m.header(2) + 16, DYNAMIC + 1)), "no dynamic section", "misaligned");
    assert_eq!(refused(&|m| m.tag(5, 0x3ff0)), "a table is out of bounds");
    assert_eq!(refused(&|m| m.tag(10, 33)), "its names don't end");
    assert_eq!(refused(&|m| m.tag(17, RELAS)), "its relocations have no addends (DT_REL)");
    assert_eq!(refused(&|m| m.tag(0x6000_000f, RELAS)), "its relocations have no addends (DT_REL)", "packed");
    assert_eq!(refused(&|m| m.tag(4, 0)), "its symbols can't be counted");
    assert_eq!(refused(&|m| m.tag(6, NAMES + 4)), "its symbols can't be counted");
    assert!(refused(&|m| m.put(m.header(1) + 48, 0x800)).contains("aligned to 2048"), "no page is that small");
}

/// Built by the NDK for x86-64 (`tests/x86_64/build.sh`): both hosts read what it says of itself.
const X86_64: &[u8] = include_bytes!("tests/x86_64/libfixture.so");

#[test]
fn an_x86_64_library_is_read_on_any_host() {
    let headers = Headers::read(X86_64, Machine::X86_64).unwrap();
    assert!(headers.x86);
    // Built for 4 KB pages, as an NDK before r28 does: moved up in the image.
    assert!(headers.shift > 0 && headers.shift.is_multiple_of(4096));
    let image = Layout::new(&headers.segments, X86_64.len() as u64).unwrap();
    let t = Tables::read(X86_64, &headers, image).unwrap();
    assert_eq!(t.needed.iter().filter_map(|&n| t.name(n)).collect::<Vec<_>>(), [c"libdl.so", c"libc.so"]);
    let targets = |table| relocations(table, true).map(|r| r.target).collect::<Vec<_>>();
    // R_X86_64_RELATIVE, and R_X86_64_64 of two symbols; then a procedure linkage entry of each function it calls.
    let plain = targets(t.rela);
    assert_eq!(plain.iter().filter(|t| **t == Target::Image).count(), 8);
    assert_eq!(plain.iter().filter(|t| matches!(t, Target::Symbol(_))).count(), 2);
    assert!(targets(t.plt).iter().all(|t| matches!(t, Target::Symbol(_))));
}

#[test]
fn a_library_of_the_other_machine_is_refused_by_its_name() {
    assert_eq!(Headers::read(X86_64, Machine::Arm64).unwrap_err(), "not an arm64 library");
    assert_eq!(Headers::read(&Made::new().bytes, Machine::X86_64).unwrap_err(), "not an x86-64 library");
    assert_eq!(Headers::read(b"", Machine::X86_64).unwrap_err(), "not an x86-64 library");
}

#[test]
fn x86_64_relocation_types_are_read_by_their_numbers() {
    let entry = |at: u64, symbol: u64, kind: u64, addend: u64| [at, symbol << 32 | kind, addend].map(u64::to_le_bytes).concat();
    // RELATIVE, 64, GLOB_DAT, JUMP_SLOT, DTPMOD64, DTPOFF64, then NONE, PC32, TPOFF64, TLSDESC and one that no
    // x86-64 library has.
    let kinds = [8, 1, 6, 7, 16, 17, 0, 2, 18, 36, 37, 1027];
    let table: Vec<u8> = kinds.iter().enumerate().flat_map(|(i, &k)| entry(0x100 * i as u64, 3, k, 5)).collect();
    let got: Vec<Target> = relocations(&table, true).map(|r| r.target).collect();
    assert_eq!(
        got,
        [
            Target::Image,
            Target::Symbol(3),
            Target::Symbol(3),
            Target::Symbol(3),
            Target::Module(3),
            Target::Offset(3),
            Target::Unknown(0),
            Target::Unknown(2),
            Target::Unknown(18),
            Target::Unknown(36),
            Target::Chosen,
            Target::Unknown(1027),
        ]
    );
    // The same numbers are other things for arm64: 1027 is RELATIVE there, and 8 is nothing.
    let arm: Vec<Target> = relocations(&table, false).map(|r| r.target).collect();
    assert_eq!((arm[0], arm[11]), (Target::Unknown(8), Target::Image));
    for n in [0, 2, 18, 36, 1027] {
        assert!(crate::plan::refused(n, true).starts_with(&format!("relocation type {n}")));
    }
    assert!(crate::plan::refused(18, true).contains("TPOFF64"));
    assert_eq!(crate::plan::refused(9999, true), "relocation type 9999");
}
