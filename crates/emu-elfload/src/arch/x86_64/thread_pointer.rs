//! What an x86-64 library's code may read of `%fs`, and the refusal of the rest.
//!
//! Android's x86-64 code and glibc's have the thread pointer in `%fs`, and each keeps words at fixed places from it:
//! bionic's slots (`bionic/tls.h`) and glibc's `tcbhead_t`. Two mean the same on both sides: `%fs:0`, the pointer to the
//! block itself, and `%fs:0x28`, the stack protector's guard, which a library only reads. Every other place is bionic's
//! slot in the library's view and a field of glibc's in fact (its dynamic vector, its thread descriptor, the pointer
//! guard that `setjmp` mangles with), so code that reads one gets a value of the wrong meaning, and code that writes one
//! corrupts glibc's thread. A library whose code has such an operand is refused, naming the instruction.
//!
//! The decoder goes by the sections of code, as the Mac's reader does, and not by the whole segment: constants lie
//! between functions, and one of those can look like an instruction. A byte that no instruction begins with is passed
//! over, and the next is tried. This is not a guard against a library that is written to get past it (an instruction
//! that begins in the middle of another is not seen): it keeps a library that was compiled in good faith from
//! colliding with glibc, and the sandbox is what confines one that was not.

use emu_elfmath::Layout;
use emu_x86dec::{Model, Reader, Reg};

use crate::plan::{Headers, bytes};

/// What bionic calls the slot at `offset`, when that is one of its slots.
fn slot(offset: u64) -> Option<&'static str> {
    const SLOTS: [&str; 11] = [
        "SELF",
        "THREAD_ID",
        "APP",
        "OPENGL",
        "OPENGL_API",
        "STACK_GUARD",
        "SANITIZER",
        "ART_THREAD_SELF",
        "DTV",
        "BIONIC_TLS",
        "NATIVE_BRIDGE_GUEST_STATE",
    ];
    if offset.is_multiple_of(8) { SLOTS.get((offset / 8) as usize).copied() } else { None }
}

/// Why `%fs:[base + index * scale + disp]` isn't one of the two places that are the same on both sides, or `None` when it is.
fn refusal(has_register: bool, disp: u64) -> Option<String> {
    if has_register {
        return Some("an indexed access, which is how initial-exec thread-local variables are reached: glibc's threads have no room below the thread pointer for them".into());
    }
    match disp {
        0 | 0x28 => None,
        _ => Some(match slot(disp) {
            Some(name) => format!("bionic's TLS_SLOT_{name}, which is a field of glibc's thread block here"),
            None => "a fixed offset from the thread pointer, of which only 0 and 0x28 mean the same here as on Android".into(),
        }),
    }
}

/// Looks through `code`, which is at `at`: the first instruction that has an `%fs` operand it may not.
pub fn scan(code: &[u8], at: u64) -> Result<(), String> {
    let model = Model::EVERY;
    let mut done = 0;
    while done < code.len() {
        for insn in Reader::new(&model, &code[done..], at + done as u64) {
            if let Some(mem) = insn.mem().filter(|m| m.seg == Reg::FS) {
                let indexed = mem.base.is_some() || mem.index.is_some() || mem.rip_relative;
                if let Some(why) = refusal(indexed, mem.disp) {
                    let (op, text) = (insn.op(), insn.bytes());
                    let here = at + done as u64;
                    return Err(format!("its code has {op:?} ({text:02x?}) near {here:#x} reading %fs:{:#x}: {why}", mem.disp));
                }
            }
            done += insn.bytes().len();
        }
        // The decoder stopped at bytes that no instruction begins with: constants. Try the next byte.
        done += 1;
    }
    Ok(())
}

/// Looks through the library's sections of code, or all that its segments of code have when it has no section headers.
pub fn check(layout: Layout<'_>, file: &[u8], headers: &Headers) -> Result<(), String> {
    let whole = headers.code().filter_map(|(at, size)| layout.part(at, size, 1).map(|p| (at, p)));
    let sections: Vec<_> = headers.sections.iter().filter_map(|&(at, size)| layout.part(at, size, 1).map(|p| (at, p))).collect();
    let mut ranges: Vec<_> = if sections.is_empty() { whole.collect() } else { sections };
    ranges.sort_by_key(|r| r.0);
    for (at, part) in ranges {
        scan(bytes(file, part), at.saturating_sub(headers.shift))?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// `mov rax, fs:[disp]`.
    fn mov_fs(disp: u32) -> Vec<u8> {
        [&[0x64, 0x48, 0x8b, 0x04, 0x25][..], &disp.to_le_bytes()].concat()
    }

    #[test]
    fn the_thread_pointer_and_the_stack_guard_are_the_same_on_both_sides() {
        assert_eq!(scan(&mov_fs(0), 0x1000), Ok(()));
        assert_eq!(scan(&mov_fs(0x28), 0x1000), Ok(()));
    }

    #[test]
    fn another_slot_is_refused_with_its_instruction_and_its_name() {
        let why = scan(&[&[0x90][..], &mov_fs(0x10)].concat(), 0x1000).unwrap_err();
        assert!(why.contains("Mov") && why.contains("0x1001") && why.contains("%fs:0x10") && why.contains("TLS_SLOT_APP"), "{why}");
        let why = scan(&mov_fs(0x30), 0).unwrap_err();
        assert!(why.contains("SANITIZER"), "{why}");
        let why = scan(&mov_fs(0x1234), 0).unwrap_err();
        assert!(why.contains("only 0 and 0x28"), "{why}");
        // A store, and a negative offset (a local-exec variable).
        assert!(scan(&[0x64, 0x48, 0x89, 0x04, 0x25, 0x08, 0, 0, 0], 0).is_err());
        assert!(scan(&mov_fs(0xffff_fff8), 0).is_err());
    }

    #[test]
    fn an_access_through_a_register_is_an_initial_exec_variable() {
        // mov rax, fs:[rax]
        let why = scan(&[0x64, 0x48, 0x8b, 0x00], 0).unwrap_err();
        assert!(why.contains("initial-exec"), "{why}");
    }

    #[test]
    fn code_without_fs_passes_and_so_do_bytes_that_are_no_instruction() {
        // push rbp; mov rbp, rsp; xor eax, eax; pop rbp; ret
        assert_eq!(scan(&[0x55, 0x48, 0x89, 0xe5, 0x31, 0xc0, 0x5d, 0xc3], 0), Ok(()));
        // A constant that is not code, then a read of the guard: the next byte is tried until one decodes.
        assert_eq!(scan(&[&[0x06, 0x06, 0x06][..], &mov_fs(0x28)].concat(), 0), Ok(()));
        assert!(scan(&[&[0x06, 0x06, 0x06][..], &mov_fs(0x18)].concat(), 0).is_err(), "and one that is not allowed is seen after it");
    }

    /// A rough measure, for the note in docs/research/elfload-x86-64.md: the code of a library with the C++ runtime inside it,
    /// repeated to 32 MB, which is as much as a large app's libraries have. `cargo test --release -- --ignored`.
    #[test]
    #[ignore = "measures"]
    fn how_long_the_scan_of_32_mb_of_code_takes() {
        use emu_elfmath::{Layout, Machine};
        let file: &[u8] = include_bytes!("../../tests/x86_64/libcpp.so");
        let headers = Headers::read(file, Machine::X86_64).unwrap();
        let layout = Layout::new(&headers.segments, file.len() as u64).unwrap();
        let (at, size) = headers.code().next().unwrap();
        let code = bytes(file, layout.part(at, size, 1).unwrap());
        let big: Vec<u8> = code.iter().copied().cycle().take(32 << 20).collect();
        let start = std::time::Instant::now();
        let _ = scan(&big, 0);
        eprintln!("scan of {} MB of code: {:?} ({} bytes of it a real library's)", big.len() >> 20, start.elapsed(), code.len());
    }
}
