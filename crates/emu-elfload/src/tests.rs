//! What each host can test: reading a file's headers and tables. The rest, in `mac`, runs where the loader does.

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod bionic;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod calls;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod java;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod mac;
// Most of what it makes is for the tests that load it, on a Mac.
#[cfg(any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64")))]
pub mod guard;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod linux;
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
mod made;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod many;
mod pure;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod registers;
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
