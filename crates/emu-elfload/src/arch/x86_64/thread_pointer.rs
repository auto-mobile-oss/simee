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
use std::sync::atomic::{AtomicUsize, Ordering};

use emu_x86dec::{Insn, Model, Reader, Reg};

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

/// Why `insn` may not be, or `None` when it reads nothing of `%fs` that differs between the two sides: the offset it reads and why.
fn refused(insn: &Insn) -> Option<(u64, String)> {
    // An `%fs` operand needs the 0x64 prefix among the instruction's own bytes: this spares the rest the work of finding the operand.
    if !insn.bytes().contains(&0x64) {
        return None;
    }
    let mem = insn.mem().filter(|m| m.seg == Reg::FS)?;
    let indexed = mem.base.is_some() || mem.index.is_some() || mem.rip_relative;
    refusal(indexed, mem.disp).map(|why| (mem.disp, why))
}

/// What `scan` says of the instruction at `code[pos..]`, which is at `at + pos`.
fn explain(code: &[u8], at: u64, pos: usize) -> String {
    let model = Model::EVERY;
    let named = Reader::new(&model, &code[pos..], at + pos as u64).next().and_then(|insn| {
        let (disp, why) = refused(&insn)?;
        let (op, text) = (insn.op(), insn.bytes());
        Some(format!("its code has {op:?} ({text:02x?}) near {:#x} reading %fs:{disp:#x}: {why}", at + pos as u64))
    });
    // The position was refused when it was walked, and a decoder says the same of the same bytes.
    named.unwrap_or_else(|| format!("its code has an %fs operand it may not near {:#x}", at + pos as u64))
}

/// Visits the positions of the sweep of `code` from `pos` on, and returns the one at which `visit` said to stop, or the first at
/// or past `stop`.
///
/// The sweep: the instruction at a position, and where it ends is the next position; at bytes that no instruction begins with
/// (constants), the next byte. A position decides the rest of the sweep, which is what lets two sweeps be joined.
/// `visit` has the position and whether its instruction is one to refuse, and says whether to stop. Only an instruction with a
/// 0x64 byte among its own can be: the others are not made into [`Insn`]s.
#[inline]
fn walk(code: &[u8], at: u64, mut pos: usize, stop: usize, mut visit: impl FnMut(usize, bool) -> bool) -> usize {
    let model = Model::EVERY;
    while pos < code.len() {
        let mut reader = Reader::new(&model, &code[pos..], at + pos as u64);
        while let Some((len, insn)) = reader.next_with(0x64) {
            if pos >= stop || visit(pos, insn.is_some_and(|i| refused(&i).is_some())) {
                return pos;
            }
            pos += len;
        }
        if pos >= stop || pos >= code.len() || visit(pos, false) {
            return pos;
        }
        pos += 1;
    }
    pos
}

/// How far into a chunk the positions of its guessed sweep are kept, for joining it to the sweep before it.
const HEAD: usize = 256;
/// The bytes of a chunk, and below twice that the threads cost more than they take off: few enough to keep the threads at an even load, many enough that the 15 or so bytes each guess walks
/// twice cost nothing.
const CHUNK: usize = 512 << 10;

/// What a sweep of one chunk found when it began at the chunk's first byte, which may not be where the true sweep is.
struct Guess {
    /// The positions it visited in the first [`HEAD`] bytes, one bit each.
    seen: [u64; HEAD / 64],
    /// The refused instructions in the first [`HEAD`] bytes.
    early: Vec<usize>,
    /// The first refused instruction after those, where it stopped; else where it ended, the first position at or past the chunk's end.
    after: Result<usize, usize>,
}

/// The guessed sweep of `code[start..end]`.
fn guess(code: &[u8], at: u64, start: usize, end: usize) -> Guess {
    let mut seen = [0; HEAD / 64];
    let mut early = Vec::new();
    let mut found = None;
    let last = walk(code, at, start, end, |pos, bad| {
        let from = pos - start;
        if from < HEAD {
            seen[from / 64] |= 1 << (from % 64);
        }
        if bad {
            if from < HEAD {
                early.push(pos);
            } else {
                found = Some(pos);
                return true;
            }
        }
        false
    });
    Guess { seen, early, after: found.ok_or(last) }
}

/// Looks through `code`, which is at `at`: the first instruction that has an `%fs` operand it may not.
///
/// What is meant is the sweep from the first byte, in which each instruction ends where the next begins, so a thread cannot
/// start in the middle. Each sweeps a chunk from its first byte instead, a guess: right when an instruction ends there. The
/// true sweep is then walked from the end of the chunk before it until it lands on a position the guess visited (within
/// [`HEAD`] bytes: x86 code nearly always joins within a few instructions). From there the two are the same walk, because a
/// walk depends on its position alone: what the guess found before is thrown away, and what it found after is true. The true
/// walk looks at every instruction it passes on its own. If they don't join, the true walk goes on to the chunk's end, which is
/// slow and gives the same answer. Nothing real is missed, and nothing is a finding that the full decode doesn't make.
pub fn scan(code: &[u8], at: u64) -> Result<(), String> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(16);
    scan_chunked(code, at, threads, CHUNK)
}

/// [`scan`] with `threads` of them and chunks of `chunk` bytes.
fn scan_chunked(code: &[u8], at: u64, threads: usize, chunk: usize) -> Result<(), String> {
    if threads < 2 || code.len() < 2 * chunk {
        let stopped = walk(code, at, 0, usize::MAX, |_, bad| bad);
        return if stopped < code.len() { Err(explain(code, at, stopped)) } else { Ok(()) };
    }
    let chunks = code.len().div_ceil(chunk);
    let bounds = |k: usize| (k * chunk, ((k + 1) * chunk).min(code.len()));
    let next = AtomicUsize::new(0);
    // The first chunk whose guess ended in a refusal: later chunks are not needed unless that guess does not join.
    let enough = AtomicUsize::new(usize::MAX);
    let mut guesses: Vec<Option<Guess>> = (0..chunks).map(|_| None).collect();
    // The threads end here, before anything else goes on.
    std::thread::scope(|scope| {
        let work = || {
            let mut mine = Vec::new();
            loop {
                let k = next.fetch_add(1, Ordering::Relaxed);
                if k >= chunks || k > enough.load(Ordering::Relaxed) {
                    return mine;
                }
                let (start, end) = bounds(k);
                let g = guess(code, at, start, end);
                if g.after.is_ok() {
                    enough.fetch_min(k, Ordering::Relaxed);
                }
                mine.push((k, g));
            }
        };
        let handles: Vec<_> = (1..threads.min(chunks)).filter_map(|_| std::thread::Builder::new().spawn_scoped(scope, work).ok()).collect();
        let mut done = work();
        // A thread that could not be made (a limit on threads, a sandbox) is one fewer: the others and this one do its chunks.
        // A thread that panicked gave nothing: its chunks are walked below as if never guessed.
        done.extend(handles.into_iter().flat_map(|h| h.join().unwrap_or_default()));
        for (k, g) in done {
            guesses[k] = Some(g);
        }
    });
    // Where the true sweep is when each chunk begins: its first position at or past the chunk's start.
    let mut pos = 0;
    for (k, guessed) in guesses.into_iter().enumerate() {
        let (start, end) = bounds(k);
        let joined = |at_pos: usize| {
            let from = at_pos.wrapping_sub(start);
            from < HEAD && guessed.as_ref().is_some_and(|g| g.seen[from / 64] >> (from % 64) & 1 == 1)
        };
        let mut found = None;
        let reached = walk(code, at, pos, end, |at_pos, bad| {
            if joined(at_pos) {
                return true;
            }
            if bad {
                found = Some(at_pos);
                return true;
            }
            false
        });
        if let Some(bad) = found {
            return Err(explain(code, at, bad));
        }
        let Some(g) = guessed.as_ref().filter(|_| reached < end && joined(reached)) else {
            pos = reached;
            continue;
        };
        if let Some(&bad) = g.early.iter().find(|&&p| p >= reached) {
            return Err(explain(code, at, bad));
        }
        match g.after {
            Ok(bad) => return Err(explain(code, at, bad)),
            Err(last) => pos = last,
        }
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

    /// The scan as it was: the whole of a section from its first byte, a full decode of every instruction. What the quick one must say too.
    fn scan_slow(code: &[u8], at: u64) -> Result<(), String> {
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
            done += 1;
        }
        Ok(())
    }

    /// The same answer from the scan as from the slow one, serial and on threads, with chunks of many sizes (the edges fall in
    /// different places in each).
    fn agree(code: &[u8], at: u64) -> Result<(), String> {
        let slow = scan_slow(code, at);
        for (threads, chunk) in [(1, 1 << 20), (2, 1), (2, 7), (3, 16), (4, 64), (3, 100), (2, 255), (4, 257), (2, 1000)] {
            assert_eq!(
                scan_chunked(code, at, threads, chunk),
                slow,
                "{threads} threads, chunks of {chunk}, {} bytes at {at:#x}",
                code.len()
            );
        }
        assert_eq!(scan(code, at), slow);
        slow
    }

    /// A fixed sequence of numbers (xorshift), for tests that must run the same every time.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    #[test]
    fn the_quick_scan_says_what_the_slow_one_does_of_the_libraries_here() {
        use emu_elfmath::{Layout, Machine};
        for file in [
            &include_bytes!("../../tests/x86_64/libcpp.so")[..],
            include_bytes!("../../tests/x86_64/libfixture.so"),
            include_bytes!("../../tests/x86_64/libjnidemo.so"),
            include_bytes!("../../tests/x86_64/libtls.so"),
        ] {
            let headers = Headers::read(file, Machine::X86_64).unwrap();
            let layout = Layout::new(&headers.segments, file.len() as u64).unwrap();
            let ranges = headers.code().chain(headers.sections.iter().copied());
            for (at, size) in ranges {
                if let Some(part) = layout.part(at, size, 1) {
                    let _ = agree(bytes(file, part), at);
                }
            }
            // And all of the file as code: constants and headers between the instructions, as a sweep must pass them.
            let _ = agree(file, 0x4000);
        }
    }

    /// Pieces of code whose bytes include 0x64 where it is no prefix, and reads of `%fs` that are and aren't allowed.
    fn piece(rng: &mut Rng, one_in: usize) -> Vec<u8> {
        // The reads that are refused come one in `one_in` of the times that one is drawn.
        let mut which = rng.below(14);
        if matches!(which, 6 | 7 | 9) && rng.below(one_in) != 0 {
            which = 11;
        }
        match which {
            0 => vec![0xb8, 0x64, 0x64, 0x64, 0x64],             // mov eax, 0x64646464
            1 => vec![0x48, 0x8b, 0x40, 0x64],                   // mov rax, [rax + 0x64]
            2 => vec![0x48, 0x83, 0xc0, 0x64],                   // add rax, 0x64
            3 => vec![0x48, 0x8b, 0x80, 0x64, 0x64, 0x00, 0x00], // mov rax, [rax + 0x6464]
            4 => mov_fs(0),
            5 => mov_fs(0x28),
            6 => mov_fs(0x10),
            7 => vec![0x64, 0x48, 0x8b, 0x00],                                     // mov rax, fs:[rax]
            8 => vec![0x64, 0x64, 0x90],                                           // a repeated prefix on a nop
            9 => vec![0x66, 0x64, 0x48, 0x8b, 0x04, 0x25, 0x64, 0x00, 0x00, 0x00], // another prefix first, and a displacement of 0x64
            10 => vec![0x06, 0x64],                                                // no instruction, then a prefix with nothing after it
            11 => vec![0x90; 1 + rng.below(20)],
            12 => vec![0x48, 0xc7, 0x04, 0x25, 0x64, 0x64, 0x64, 0x64, 0x64, 0x64, 0x64, 0x64], // mov qword [0x64646464], imm: no fs
            _ => vec![0x65, 0x48, 0x8b, 0x04, 0x25, 0x10, 0, 0, 0],                             // gs, not fs
        }
    }

    #[test]
    fn the_quick_scan_says_what_the_slow_one_does_of_generated_code() {
        let mut rng = Rng(0x5eed_0001);
        let (mut refused, mut passed) = (0, 0);
        for case in 0..400 {
            let mut code = Vec::new();
            // Most cases hold only what is allowed, so that what follows a long run of code is looked at too.
            let wanted = if case % 3 == 0 { 14 } else { 6 };
            let one_in = if case % 2 == 0 { 1 } else { 400 };
            for _ in 0..rng.below(300) {
                code.extend(piece(&mut rng, one_in));
                if one_in == 1 && rng.below(wanted) == 0 && !code.is_empty() {
                    let at = rng.below(code.len());
                    code[at] = [0x64, 0x0f, 0x00, 0xff][rng.below(4)];
                }
            }
            let at = [0, 0x1000, 0xffff_f000][case % 3];
            match agree(&code, at) {
                Ok(()) => passed += 1,
                Err(_) => refused += 1,
            }
        }
        assert!(refused > 40 && passed > 40, "{refused} refused, {passed} passed: the cases should be of both");
    }

    #[test]
    fn the_quick_scan_says_what_the_slow_one_does_of_random_bytes() {
        let mut rng = Rng(0x5eed_0002);
        let mut refused = 0;
        for _ in 0..3000 {
            // Bytes that make 0x64 prefixes and operands that are no more than a few, and all the others.
            let code: Vec<u8> = (0..rng.below(1500))
                .map(|_| match rng.below(6) {
                    0 => 0x64,
                    1 => [0x48, 0x8b, 0x89, 0x04, 0x25, 0x00, 0x28, 0x66, 0x0f][rng.below(9)],
                    _ => rng.next() as u8,
                })
                .collect();
            refused += agree(&code, rng.next() & 0xffff_ffff).is_err() as usize;
        }
        assert!(refused > 100, "{refused} refused");
    }

    #[test]
    fn a_read_at_a_chunks_edge_is_seen_wherever_it_straddles_it() {
        let read = mov_fs(0x10);
        for chunk in [16, 64, 300] {
            for before in 0..=(2 * chunk + 20) {
                let code = [&vec![0x90; before][..], &read, &vec![0x90; 3 * chunk][..]].concat();
                let why = scan_chunked(&code, 0x2000, 3, chunk).unwrap_err();
                assert!(why.contains(&format!("near {:#x}", 0x2000 + before)) && why.contains("TLS_SLOT_APP"), "{chunk}, {before}: {why}");
                assert_eq!(agree(&code, 0x2000).unwrap_err(), why);
            }
        }
    }

    #[test]
    fn a_read_in_the_first_and_in_the_last_bytes_of_a_section_is_seen() {
        let read = mov_fs(0x18);
        let nops = vec![0x90; 1000];
        let first = [&read[..], &nops].concat();
        let last = [&nops[..], &read].concat();
        for code in [first, last] {
            assert!(agree(&code, 0).is_err());
        }
        // The same at the end of a bigger section, and an allowed read there, which passes.
        assert!(agree(&[&vec![0x90; 70_000][..], &read].concat(), 0).is_err());
        assert!(agree(&[&vec![0x90; 70_000][..], &mov_fs(0x28)].concat(), 0).is_ok());
    }

    #[test]
    fn a_section_that_ends_in_the_middle_of_an_instruction_says_what_the_full_decode_does() {
        let read = mov_fs(0x10);
        for cut in 1..=read.len() {
            for lead in [0, 1, 15, 16, 17, 63, 64, 65] {
                let code = [&vec![0x90; lead][..], &read[..cut]].concat();
                // The whole read is refused; a part of it is no instruction and passes, as before.
                assert_eq!(agree(&code, 0).is_err(), cut == read.len(), "{cut} of {} bytes after {lead}", read.len());
            }
        }
    }

    #[test]
    fn a_prefix_byte_inside_another_instruction_is_not_one() {
        // mov eax, 0x64488b04 is no read of fs; the bytes after its first four are a mov of the guard's place.
        let code = [0xb8, 0x64, 0x48, 0x8b, 0x04, 0x25, 0x10, 0, 0, 0];
        assert_eq!(agree(&code, 0), Ok(()));
        // And the sweep that starts in the middle of it, as a chunk's does, is not the answer.
        let long = [&vec![0x90; 63][..], &code].concat();
        assert_eq!(agree(&long, 0), Ok(()));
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
        let start = std::time::Instant::now();
        let _ = scan_slow(&big, 0);
        eprintln!("the scan as it was: {:?}", start.elapsed());
        let start = std::time::Instant::now();
        let _ = scan_chunked(&big, 0, 1, CHUNK);
        eprintln!("the same on one thread: {:?}", start.elapsed());
    }
}
