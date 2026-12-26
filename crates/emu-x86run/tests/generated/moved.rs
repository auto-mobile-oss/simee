//! The tests of [`super`] once more, with blocks made for another address and moved to where the program is, and what they say when
//! something in a block wasn't changed.
//!
//! Each program runs twice: moved, and made where it is. Beside the result, everything that is counted has to be the same: a block that
//! looks for its page's number in the wrong place still gets where it goes, only by a longer way.

use std::io::{Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};

use emu_x86gen::{Moves, Tally, What, generate_movable, moved};

use super::*;

/// The first and the last page that a program of two pages can be moved to or from.
const FIRST: u64 = (1 << 32) + (1 << 31) + 4096;
const LAST: u64 = (1 << 47) - (1 << 31) - 3 * 4096;

/// Near the data, which an operand relative to RIP needs, and far from it, once where an absolute address reaches it.
static PLACES: [Place; 5] = [
    Place { code: 0x7f12_3450_1000, data: 0x7f12_3456_0000 },
    Place { code: 0x5555_5555_5000, data: 0x5555_1570_0000 },
    Place { code: 0x5555_5555_5000, data: 0x7f12_3456_0000 },
    Place { code: FIRST, data: 0x50_0000 },
    Place { code: LAST, data: 0x7fff_a000_0000 },
];

/// Numbers of a program's first page where it runs and where its blocks are made. A block says it in one byte up to 128.
const NUMBERS: [(u32, u32); 9] =
    [(7, 100), (1, 60), (126, 20), (40, 2), (127, 3), (129, 70_000), (70_000, 200), (4_000_000_000, 129), (300, 4_000_000_000)];
/// Another length for one of the pages or both.
const OTHER_LENGTH: [(u32, u32); 3] = [(7, 70_000), (70_000, 7), (128, 30)];

const KINDS: [What; 7] = [What::Address, What::Opposite, What::Low, What::Entry, What::PageSlot, What::Number, What::ShortNumber];

pub struct Moving {
    random: Random,
    /// What the rest was chosen for: where the program's first page is.
    place: Option<u64>,
    /// From the program to where its blocks are made.
    by: u64,
    /// The number of its first page there.
    first: u32,
    /// Another page that has taken a page's place has the number that it has there.
    lax: bool,
    /// Make them where the program is, for once.
    pub plain: bool,
    /// The area knows the code memory, without which it keeps no jumps. It does after its first run.
    knows: bool,
    /// Every block has one spot of this kind missing in its list.
    leave_out: Option<What>,
    left_out: u64,
    moves: Moves,
    out: Vec<u8>,
}

fn is_short(number: u32) -> bool {
    i8::try_from(number.wrapping_neg() as i32).is_ok()
}

impl Moving {
    pub fn other_number(&self, page: u32) -> u32 {
        if self.lax { self.first + page } else { 99 }
    }

    /// The block at `key`, whose page is the program's `page` and has this number. `None` when it is for the interpreter.
    pub fn make(
        &mut self,
        host: HostCpu,
        key: &Key,
        [number, page]: [u32; 2],
        source: &[u8],
        unit: &mut Unit,
        seen: &mut Seen,
    ) -> Option<()> {
        let (there, number_there) = (Key { pc: key.pc.wrapping_add(self.by), ..*key }, self.first + page);
        if generate_movable(host, &offered(), &there, Some(number_there), source, unit, &mut self.moves).is_err() {
            assert!(generate(host, &offered(), key, Some(number), source, unit).is_err(), "only for {key:x?}, not for {there:x?}");
            return None;
        }
        if let Some(what) = self.leave_out {
            let all: Vec<usize> = (0..self.moves.spots.len()).filter(|n| self.moves.spots[*n].what == what).collect();
            if !all.is_empty() {
                self.moves.spots.remove(all[self.random.below(all.len() as u64) as usize]);
                self.left_out += 1;
            }
        }
        if moved(&unit.code, &self.moves, there.pc, key.pc, number, &mut self.out).is_none() {
            assert!(self.moves.pinned || is_short(number) != is_short(number_there), "{source:02x?} from {there:x?} to {key:x?}");
            seen.refused += 1;
            return generate(host, &offered(), key, Some(number), source, unit).ok();
        }
        seen.moved += 1;
        seen.moved_long += u64::from(!is_short(number));
        std::mem::swap(&mut unit.code, &mut self.out);
        for e in &mut unit.exits {
            e.target = e.target.wrapping_sub(self.by);
        }
        Some(())
    }
}

/// How the CPU got to a result: everything that is counted.
pub struct Way {
    seen: Seen,
    misses: u64,
    tallies: Vec<u64>,
}

impl Cpu {
    fn moving(seed: u64) -> Cpu {
        let moving = Moving {
            random: Random(seed),
            place: None,
            by: 0,
            first: 0,
            lax: false,
            plain: false,
            knows: false,
            leave_out: None,
            left_out: 0,
            moves: Moves::default(),
            out: Vec::new(),
        };
        Cpu { places: &PLACES, moving: Some(moving), ..Cpu::new() }
    }

    /// Chooses where the blocks of the next program, which is at `place`, are made, unless that was done.
    pub fn aim(&mut self, place: Place) {
        let Some(m) = &mut self.moving else { return };
        if m.place == Some(place.code) {
            return;
        }
        m.place = Some(place.code);
        let r = &mut m.random;
        let there = loop {
            let there = match r.below(8) {
                // The next pages, whose numbers and TLB entries are beside each other.
                0 => place.code.wrapping_add(r.below(1200) << 12).wrapping_sub(600 << 12),
                // So near that an instruction can add the distance.
                1..=3 => place.code.wrapping_add(r.below(1 << 32)).wrapping_sub(1 << 31),
                4 => [FIRST, LAST][r.below(2) as usize],
                // The same low half.
                5 => place.code & 0xffff_ffff | r.below(1 << 15) << 32,
                _ => r.below(LAST),
            } & !4095;
            if (FIRST..=LAST).contains(&there) && there != place.code {
                break there;
            }
        };
        m.by = there.wrapping_sub(place.code);
        (self.first, m.first) = if m.leave_out.is_none() && r.one_in(40) {
            OTHER_LENGTH[r.below(OTHER_LENGTH.len() as u64) as usize]
        } else {
            NUMBERS[r.below(NUMBERS.len() as u64) as usize]
        };
        m.lax = r.one_in(2);
        self.host.count = r.one_in(2) || m.leave_out.is_some();
    }

    /// The program that was aimed for is over.
    pub fn aimed(&mut self) {
        if let Some(m) = &mut self.moving {
            m.place = None;
        }
    }

    /// The distance to where the blocks are made, where an instruction can add it.
    pub fn twist(&self) -> Option<i32> {
        self.moving.as_ref().and_then(|m| i32::try_from(m.by as i64).ok())
    }

    pub fn origin(&self) -> String {
        let Some(m) = &self.moving else { return String::new() };
        format!("made {:#x} further, for page {} and not {}, counting: {}", m.by, m.first, self.first, self.host.count)
    }

    pub fn way(&self) -> Way {
        Way { seen: self.seen, misses: self.area.misses(), tallies: Tally::ALL.iter().map(|t| self.area.tally(*t)).collect() }
    }

    /// Before a program whose way is looked at: nothing depends on the one before it.
    pub fn settle(&mut self) {
        let Some(m) = &mut self.moving else { return };
        if self.next > CACHE - (2 << 20) {
            (self.code, self.table, self.next) = (CodeMemory::new(CACHE).expect("code memory"), Table::default(), 0);
            m.knows = false;
        }
        if !std::mem::replace(&mut m.knows, true) {
            let seen = self.seen;
            let block = self.put(key(HERE), made(HERE, 7, &[0xe9, 0xfb, 0, 0, 0]).expect("a block").0);
            assert_eq!(leaves_to(self, HERE, block), HERE + 0x100);
            self.seen = seen;
        }
        self.area.take_requests();
        // Which jump goes when its line is full: the same ones in both runs that are compared.
        self.area.throw_dice_anew();
    }

    /// Runs the program again with blocks made where it is, and says what was counted otherwise. `before`: what had been when it ran first,
    /// and `got` how that ended, but for the `undefined` flags.
    pub fn same_way(
        &mut self,
        before: Way,
        program: &Program,
        state: &CpuState,
        mut random: Random,
        got: &End,
        undefined: u64,
    ) -> Result<(), String> {
        let first = self.way();
        self.seen = before.seen;
        self.settle();
        self.moving.as_mut().expect("moving").plain = true;
        let end = self.run(program, state, &mut random);
        self.moving.as_mut().expect("moving").plain = false;
        let second = self.way();
        self.seen = first.seen;
        let of = |e: &End| (e.fault, e.state.rip, e.state.gpr, e.state.rflags & !undefined);
        if of(&end) != of(got) {
            return Err(format!("the end is {:x?}, not {:x?}", of(got), of(&end)));
        }
        let plain = Seen { moved: first.seen.moved, moved_long: first.seen.moved_long, refused: first.seen.refused, ..second.seen };
        if plain != first.seen {
            return Err(format!("{:?}\nnot {plain:?}", first.seen));
        }
        let misses = [first.misses - before.misses, second.misses - first.misses];
        if misses[0] != misses[1] {
            return Err(format!("{} misses, not {}", misses[0], misses[1]));
        }
        for (n, what) in Tally::ALL.iter().enumerate() {
            let [a, b] = [first.tallies[n] - before.tallies[n], second.tallies[n] - first.tallies[n]];
            if a != b {
                return Err(format!("{}: {a}, not {b}", what.name()));
            }
        }
        Ok(())
    }
}

/// `add qword ptr [rsp], by; ret`: to where the call's block was made, when that is what `by` says.
pub fn twisted_return(by: i32) -> Vec<u8> {
    [&[0x48, 0x81, 0x04, 0x24][..], &by.to_le_bytes(), &[0xc3]].concat()
}

/// Puts operands relative to RIP between the instructions, which are rare among them otherwise.
pub fn with_addresses(r: &mut Random, parts: &mut [Vec<u8>]) {
    // lea eax, ecx, rdx and ax; mov to eax, rdi and from rax; add from ecx; lock add from rcx; cmp with rax; add of 5; movzx edx;
    // push and pop; movups xmm1; call
    let forms: [(&[u8], &[u8]); 16] = [
        (&[0x8d, 0x05], &[]),
        (&[0x8d, 0x0d], &[]),
        (&[0x48, 0x8d, 0x15], &[]),
        (&[0x66, 0x8d, 0x05], &[]),
        (&[0x8b, 0x05], &[]),
        (&[0x48, 0x8b, 0x3d], &[]),
        (&[0x48, 0x89, 0x05], &[]),
        (&[0x01, 0x0d], &[]),
        (&[0xf0, 0x48, 0x01, 0x0d], &[]),
        (&[0x48, 0x39, 0x05], &[]),
        (&[0x83, 0x05], &[5]),
        (&[0x0f, 0xb6, 0x15], &[]),
        (&[0xff, 0x35], &[]),
        (&[0x8f, 0x05], &[]),
        (&[0x0f, 0x10, 0x0d], &[]),
        (&[0xff, 0x15], &[]),
    ];
    for part in parts {
        if r.one_in(4) {
            let (opcode, rest) = forms[r.below(forms.len() as u64) as usize];
            *part = [opcode, &[0; 4], rest].concat();
        }
    }
}

/// Runs one of the tests on moved blocks: nearly all have to move.
fn on_moved_blocks(seed: u64, least: u64, test: fn(&mut Cpu)) {
    let mut cpu = Cpu::moving(seed);
    test(&mut cpu);
    let Seen { programs, moved, moved_long, refused, .. } = cpu.seen;
    println!("{programs} programs, {moved} blocks moved, {moved_long} of them to a page over 128, {refused} refused");
    assert!(moved > least && refused * 15 < moved && moved_long * 4 > moved && moved_long * 4 < moved * 3, "{:?}", cpu.seen);
}

#[test]
fn single_instructions_do_what_the_interpreter_does() {
    on_moved_blocks(21, 15_000, single_instructions);
}

#[test]
fn programs_do_what_the_interpreter_does() {
    on_moved_blocks(22, 8_000, plain_programs);
}

#[test]
fn programs_with_jumps_do_what_the_interpreter_does() {
    on_moved_blocks(23, 10_000, programs_with_jumps);
}

#[test]
fn a_shift_by_nothing_keeps_the_flags_before_it() {
    on_moved_blocks(24, 80, shifts_by_nothing);
}

/// The way out to the block without groups moves too.
#[test]
fn groups_of_accesses_do_what_the_interpreter_does() {
    on_moved_blocks(37, 20_000, groups_of_accesses);
}

/// These have few programs, so each is done again with its blocks from other places.
#[test]
fn ldmxcsr_leaves_the_flags_before_it() {
    on_moved_blocks(35, 300, |cpu| (0..20).for_each(|_| ldmxcsr_and_flags(cpu)));
}

#[test]
fn a_page_that_is_missing_is_not_the_first_fault() {
    on_moved_blocks(36, 450, |cpu| (0..3).for_each(|_| missing_pages(cpu)));
}

#[test]
fn flags_get_to_the_end_of_a_block() {
    on_moved_blocks(25, 20_000, flags_to_the_end);
}

#[test]
fn system_calls_do_what_the_interpreter_does() {
    on_moved_blocks(26, 20_000, system_calls);
}

#[test]
fn flags_saved_and_restored_around_cli_and_sti() {
    on_moved_blocks(27, 20_000, cli_and_sti);
}

#[test]
fn string_and_bit_instructions_do_what_the_interpreter_does() {
    on_moved_blocks(28, 40_000, strings_and_bits);
}

#[test]
fn a_bit_that_faults_keeps_the_flags_before_it() {
    on_moved_blocks(29, 2_000, bits_that_fault);
}

#[test]
fn long_blocks_do_what_the_interpreter_does() {
    on_moved_blocks(30, 500, long_blocks);
}

#[test]
fn a_return_into_a_block_of_another_mode() {
    on_moved_blocks(31, 1_000, returns_to_another_mode);
}

#[test]
fn a_locked_access_across_a_cache_line_is_the_interpreters() {
    on_moved_blocks(32, 2_000, locked_accesses);
}

/// A program's instructions before their places are known.
enum Piece {
    Bytes(Vec<u8>),
    /// An opcode, what the 4 bytes behind it lead to from the instruction's end, and an immediate.
    To(Vec<u8>, Target, Vec<u8>),
    Label(usize),
    /// `nop`s to the end of the page.
    PageEnd,
}

#[derive(Clone, Copy)]
enum Target {
    Label(usize),
    Address(u64),
}

fn assemble(start: u64, pieces: &[Piece]) -> Vec<Vec<u8>> {
    let len = |p: &Piece, at: u64| match p {
        Piece::Bytes(b) => b.len() as u64,
        Piece::To(a, _, b) => (a.len() + 4 + b.len()) as u64,
        Piece::Label(_) => 0,
        Piece::PageEnd => at.next_multiple_of(4096) - at,
    };
    let (mut labels, mut at) = (HashMap::new(), start);
    for p in pieces {
        if let Piece::Label(n) = p {
            labels.insert(*n, at);
        }
        at += len(p, at);
    }
    let (mut parts, mut at) = (Vec::new(), start);
    for p in pieces {
        let end = at + len(p, at);
        parts.push(match p {
            Piece::Bytes(b) => b.clone(),
            Piece::To(a, to, b) => {
                let to = match to {
                    Target::Label(n) => labels[n],
                    Target::Address(to) => *to,
                };
                let away = i32::try_from(to.wrapping_sub(end) as i64).expect("near enough");
                [&a[..], &away.to_le_bytes(), b].concat()
            }
            Piece::Label(_) => Vec::new(),
            Piece::PageEnd => vec![0x90; (end - at) as usize],
        });
        at = end;
    }
    parts.retain(|p| !p.is_empty());
    parts
}

/// A loop that calls into the next page, from where a function in the first is called, and returns both times. Some of the calls are by a
/// register, and some returns `twist`ed. With the state it starts from.
fn journey(r: &mut Random, place: Place, twist: Option<i32>) -> (Vec<Vec<u8>>, CpuState) {
    let [again, near, far, end] = [0, 1, 2, 3];
    let data_is_near = place.data.abs_diff(place.code) < 1 << 30;
    let mut pieces = Vec::new();
    let some = |r: &mut Random, pieces: &mut Vec<Piece>| {
        for _ in 0..r.below(3) {
            // Below the stack.
            let data = Target::Address(place.data + 8 * r.below(510));
            // cmp rax, rcx; adc edx, eax; mov rdi, [rsi]; lea eax and rcx, of data or of anything
            let to = |opcode: &[u8], imm: &[u8]| Piece::To(opcode.to_vec(), data, imm.to_vec());
            let any = Target::Address(place.code + (1 << 30) - r.below(1 << 31));
            pieces.push(match r.below(if data_is_near { 12 } else { 5 }) {
                0 => Piece::Bytes(vec![0x48, 0x39, 0xc8]),
                1 => Piece::Bytes(vec![0x11, 0xc2]),
                2 => Piece::Bytes(vec![0x48, 0x8b, 0x3e]),
                3 => Piece::To(vec![0x8d, 0x05], any, Vec::new()),
                4 => Piece::To(vec![0x48, 0x8d, 0x0d], any, Vec::new()),
                // mov rax and from rax; add from ecx; movzx edx; add of 5; lock add from rcx; cmp with rdx
                5 => to(&[0x48, 0x8b, 0x05], &[]),
                6 => to(&[0x48, 0x89, 0x05], &[]),
                7 => to(&[0x01, 0x0d], &[]),
                8 => to(&[0x0f, 0xb6, 0x15], &[]),
                9 => to(&[0x83, 0x05], &[5]),
                10 => to(&[0xf0, 0x48, 0x01, 0x0d], &[]),
                _ => to(&[0x48, 0x3b, 0x15], &[]),
            });
        }
    };
    let call = |r: &mut Random, pieces: &mut Vec<Piece>, to: usize| {
        if r.one_in(4) {
            // lea rbx, [to]; call rbx
            pieces.push(Piece::To(vec![0x48, 0x8d, 0x1d], Target::Label(to), Vec::new()));
            pieces.push(Piece::Bytes(vec![0xff, 0xd3]));
        } else {
            pieces.push(Piece::To(vec![0xe8], Target::Label(to), Vec::new()));
        }
    };
    // mov ebp, turns
    pieces.push(Piece::Bytes(vec![0xbd, 2 + r.below(9) as u8, 0, 0, 0]));
    pieces.push(Piece::Label(again));
    some(r, &mut pieces);
    call(r, &mut pieces, far);
    some(r, &mut pieces);
    // dec ebp; jne; jmp
    pieces.push(Piece::Bytes(vec![0xff, 0xcd]));
    pieces.push(Piece::To(vec![0x0f, 0x85], Target::Label(again), Vec::new()));
    pieces.push(Piece::To(vec![0xe9], Target::Label(end), Vec::new()));
    pieces.push(Piece::Label(near));
    some(r, &mut pieces);
    pieces.push(Piece::Bytes(vec![0xc3]));
    pieces.push(Piece::PageEnd);
    pieces.push(Piece::Bytes(vec![0x90; r.below(40) as usize]));
    pieces.push(Piece::Label(far));
    some(r, &mut pieces);
    call(r, &mut pieces, near);
    some(r, &mut pieces);
    pieces.push(Piece::Bytes(twist.filter(|_| r.one_in(4)).map_or(vec![0xc3], twisted_return)));
    pieces.push(Piece::Label(end));

    let mut s = state(r, place);
    s.rip = place.code + 4096 - 250 + r.below(30);
    (s.gpr[4], s.gpr[6]) = (place.data + 0x1000 + 8 * (1 + r.below(400)), place.data + 8 * r.below(1000));
    (assemble(s.rip, &pieces), s)
}

/// The program number `n` of these.
fn go_on_a_journey(cpu: &mut Cpu, other: &mut World, n: u64) -> Result<(), Wrong> {
    let mut r = Random(n.wrapping_mul(0x2545_f491_4f6c_dd1d));
    let place = cpu.places[r.below(cpu.places.len() as u64) as usize];
    cpu.aim(place);
    let (parts, start) = journey(&mut r, place, cpu.twist());
    let fill = r.next();
    differs(cpu, other, place, &parts, &start, fill, &mut r).map(|_| ())
}

/// Links from one page to the other go through the entry that looks at the page's number, and returns come back behind their calls.
#[test]
fn journeys_between_pages_do_what_the_interpreter_does() {
    let (mut cpu, mut other) = (Cpu::moving(33), World::new());
    for n in 0..6_000 {
        if let Err(wrong) = go_on_a_journey(&mut cpu, &mut other, n) {
            panic!("journey {n}: {wrong}");
        }
    }
    // Half of them were by blocks made where they ran, as `same_way` has seen.
    let [arrived, wrong, returned, elsewhere] =
        [Tally::Outer, Tally::OuterWrong, Tally::Returned, Tally::ReturnedElsewhere].map(|t| cpu.area.tally(t) / 2);
    let Seen { programs, moved, moved_long, refused, .. } = cpu.seen;
    println!(
        "{programs} journeys, {moved} blocks moved, {moved_long} of them to a page over 128, {refused} refused; {arrived} arrivals from \
         another page, {wrong} at the wrong one; {returned} returns behind their call, {elsewhere} behind another"
    );
    assert!(arrived - wrong > 5_000 && wrong > 500 && returned > 10_000 && elsewhere > 200, "{:?}", cpu.seen);
    assert!(moved > 20_000 && refused * 15 < moved && moved_long * 4 > moved, "{:?}", cpu.seen);
}

/// How a program ended in a process of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ended {
    /// As it should.
    Well,
    WrongResult,
    /// The rig found a state that can't be: an exit for nothing, or code where none is.
    Lost,
    /// The host's memory was accessed where nothing is.
    Crashed,
    ForEver,
    AnotherWay,
    /// None of its blocks had such a spot.
    Without,
}

const ENDS: [Ended; 7] = [Ended::Well, Ended::WrongResult, Ended::Lost, Ended::Crashed, Ended::ForEver, Ended::AnotherWay, Ended::Without];

/// Runs programs with a mistake in their blocks, which may do anything: in a process of their own, and in another after one that took
/// it down or left the rig in a state that can't be.
fn in_processes(count: usize, mut run: impl FnMut(u64) -> Ended) -> Vec<Ended> {
    let mut ends = Vec::new();
    while ends.len() < count {
        let (mut from, mut to) = std::io::pipe().expect("a pipe");
        // SAFETY: the child goes on with this thread alone and leaves by `_exit` below. It takes no lock that another thread of the tests
        // may hold: the C library sees to its own for `fork`, and what is made only once was made before.
        let child = unsafe { libc::fork() };
        assert!(child >= 0, "fork: {}", std::io::Error::last_os_error());
        if child == 0 {
            for n in ends.len()..count {
                // SAFETY: ends the process after a while, but for the next call. Nothing handles the signal.
                unsafe { libc::alarm(20) };
                let end = catch_unwind(AssertUnwindSafe(|| run(n as u64))).unwrap_or(Ended::Lost);
                if to.write_all(&[end as u8]).is_err() || end == Ended::Lost {
                    break;
                }
            }
            // SAFETY: ends the process.
            unsafe { libc::_exit(0) };
        }
        drop(to);
        let mut bytes = Vec::new();
        from.read_to_end(&mut bytes).expect("the ends");
        let mut status = 0;
        // SAFETY: waits for the child, with a pointer to a local.
        let r = unsafe { libc::waitpid(child, &mut status, 0) };
        assert_eq!(r, child, "waitpid: {}", std::io::Error::last_os_error());
        ends.extend(bytes.iter().map(|b| ENDS[usize::from(*b)]));
        if libc::WIFSIGNALED(status) {
            ends.push(match libc::WTERMSIG(status) {
                libc::SIGSEGV | libc::SIGBUS | libc::SIGILL | libc::SIGTRAP => Ended::Crashed,
                libc::SIGALRM => Ended::ForEver,
                signal => panic!("a program ended by signal {signal}"),
            });
        }
        assert!(libc::WIFSIGNALED(status) || !bytes.is_empty(), "a process that did nothing");
    }
    ends
}

/// Journeys whose blocks have each lost a spot of one kind.
#[test]
fn a_spot_that_is_left_out_is_seen_by_running() {
    // What is made only once, before there is a child: the handler, and what the CPU is and has.
    let (mut cpu, mut other) = (Cpu::moving(34), World::new());
    amd();
    go_on_a_journey(&mut cpu, &mut other, 0).expect("as it should");
    drop((cpu, other));
    const JOURNEYS: usize = 300;
    for leave_out in [None].into_iter().chain(KINDS.map(Some)) {
        // Made in the child.
        let mut rig: Option<(Cpu, World)> = None;
        let ends = in_processes(JOURNEYS, |n| {
            let (cpu, other) = rig.get_or_insert_with(|| (Cpu::moving(0), World::new()));
            let m = cpu.moving.as_mut().expect("moving");
            (m.random, m.place, m.leave_out, m.left_out) = (Random(n), None, leave_out, 0);
            let done = go_on_a_journey(cpu, other, n);
            if leave_out.is_some() && cpu.moving.as_ref().is_some_and(|m| m.left_out == 0) {
                // Then nothing is wrong.
                return if done.is_ok() { Ended::Without } else { Ended::Lost };
            }
            match done {
                Ok(()) => Ended::Well,
                Err(Wrong::Result(_)) => Ended::WrongResult,
                Err(Wrong::Way(_)) => Ended::AnotherWay,
            }
        });
        let count = |e: Ended| ends.iter().filter(|end| **end == e).count();
        let list: Vec<String> = ENDS.iter().filter(|e| count(**e) > 0).map(|e| format!("{e:?} {}", count(*e))).collect();
        println!("{}: {}", leave_out.map_or("nothing left out".into(), |w| format!("without a spot of kind {w:?}")), list.join(", "));
        let Some(what) = leave_out else {
            assert_eq!(count(Ended::Well), JOURNEYS, "{list:?}");
            continue;
        };
        let with = JOURNEYS - count(Ended::Without);
        let wrong = count(Ended::WrongResult) + count(Ended::Lost) + count(Ended::Crashed) + count(Ended::ForEver);
        assert!(with > 60 && (wrong + count(Ended::AnotherWay)) * 2 > with, "{what:?}: {list:?}");
        // The entry from another page goes to the same block by another way when it finds the wrong number: the result is right.
        // `the_entry_from_another_page_lets_in_only_its_own` has the case where it isn't.
        let only_the_way = matches!(what, What::PageSlot | What::Number | What::ShortNumber);
        assert!(if only_the_way { wrong == 0 } else { wrong > 15 }, "{what:?}: {list:?}");
    }
}

/// Where the blocks of the next tests are, and where they are made. Their pages' numbers and TLB entries are at different places.
const HERE: u64 = 0x7f12_3450_2000;
const THERE: u64 = 0x5555_5678_9000;

fn user_state() -> CpuState {
    let mut r = Random(1);
    loop {
        let s = state(&mut r, PLACES[0]);
        if s.cpl() == 3 {
            return s;
        }
    }
}

fn key(pc: u64) -> Key {
    Key { pc, frame: 0x8000, mode: user_state().code_mode() }
}

fn made(pc: u64, number: u32, source: &[u8]) -> Option<(Unit, Moves)> {
    let (mut unit, mut moves) = (Unit::default(), Moves::default());
    generate_movable(HostCpu::default(), &offered(), &key(pc), Some(number), source, &mut unit, &mut moves).ok()?;
    Some((unit, moves))
}

/// Moves a block that was made as page `was` to be page `is`.
fn move_to((unit, moves): &(Unit, Moves), [from, to]: [u64; 2], is: u32) -> Option<Unit> {
    let mut out = Unit { code: Vec::new(), ..unit.clone() };
    moved(&unit.code, moves, from, to, is, &mut out.code)?;
    out.exits.iter_mut().for_each(|e| e.target = e.target.wrapping_add(to.wrapping_sub(from)));
    Some(out)
}

fn spot(moves: &Moves, what: What) -> usize {
    moves.spots.iter().find(|s| s.what == what).expect("such a spot").at as usize
}

fn without(block: &(Unit, Moves), what: What) -> (Unit, Moves) {
    let mut less = block.clone();
    less.1.spots.retain(|s| s.what != what);
    assert_eq!(less.1.spots.len() + 1, block.1.spots.len());
    less
}

/// mov eax, 1; hlt
const OLD: &[u8] = &[0xb8, 1, 0, 0, 0, 0xf4];
const NEW: &[u8] = &[0xb8, 2, 0, 0, 0, 0xf4];

/// A jump from the page before is linked to `old`, a block of [`OLD`] at [`HERE`]; the jump cache knows one of [`NEW`] there. Which of the
/// two runs when these pages have these numbers?
fn arrives(old: &Unit, pages: &[(u64, u32)]) -> u64 {
    let mut cpu = Cpu::new();
    let start = CpuState { rip: HERE - 4096, ..user_state() };
    let put = |cpu: &mut Cpu, pc: u64, unit: Unit| cpu.put(key(pc), unit);
    // jmp HERE
    let jump = put(&mut cpu, HERE - 4096, made(HERE - 4096, 5, &[0xe9, 0xfb, 0x0f, 0, 0]).expect("a block").0);
    let old = put(&mut cpu, HERE, old.clone());
    let new = put(&mut cpu, HERE, made(HERE, 6, NEW).expect("a block").0);
    *cpu.area.state() = start.clone();
    let left = cpu.area.run(&cpu.code, &cpu.memory, &cpu.table, jump);
    assert_eq!(left, Left::NoBlock { from: Some((jump.id, 0)) });
    cpu.link((jump.id, 0), old);
    for &(at, number) in pages {
        let code = Page { frame: 0x8000, size: Size::Small, writable: false, user: true, no_execute: false, global: false, dirty: false };
        cpu.area.set_page(&key(at), entry(at, 0, code), PageId(number));
    }
    cpu.area.set_jump(&key(HERE), new);
    *cpu.area.state() = start;
    let left = cpu.area.run(&cpu.code, &cpu.memory, &cpu.table, jump);
    assert_eq!((left, cpu.area.registers().rip), (Left::Interpret, HERE + 5));
    cpu.area.state().gpr[0]
}

#[test]
fn the_entry_from_another_page_lets_in_only_its_own() {
    for (what, was, is) in [(What::ShortNumber, 7, 100), (What::Number, 300, 70_000)] {
        let block = made(THERE, was, OLD).expect("a block");
        let good = move_to(&block, [THERE, HERE], is).expect("it moves");
        assert_eq!([arrives(&good, &[(HERE, is)]), arrives(&good, &[(HERE, was)])], [1, 2]);
        // It knows its page by the number from there: the code of another page runs, and its own doesn't.
        let bad = move_to(&without(&block, what), [THERE, HERE], is).expect("it moves");
        assert_eq!([arrives(&bad, &[(HERE, is)]), arrives(&bad, &[(HERE, was)])], [2, 1]);
        // It looks at the page where it was made.
        let bad = move_to(&without(&block, What::PageSlot), [THERE, HERE], is).expect("it moves");
        let both = [(HERE, 55), (THERE, is)];
        assert_eq!([arrives(&bad, &[(HERE, is)]), arrives(&bad, &both), arrives(&good, &both)], [2, 1, 2]);
    }
}

/// A number up to 128 has one byte, and another in it would be read as something else.
#[test]
fn a_number_forced_into_a_field_of_another_length() {
    let block = made(THERE, 7, OLD).expect("a block");
    assert!(move_to(&block, [THERE, HERE], 200).is_none());
    let mut forced = move_to(&block, [THERE, HERE], 100).expect("it moves");
    forced.code[spot(&block.1, What::ShortNumber)] = 200u32.wrapping_neg() as u8;
    // -200 cut to a byte is 56, so this is what it takes for its page.
    let another = 56u32.wrapping_neg();
    assert_eq!([arrives(&forced, &[(HERE, 200)]), arrives(&forced, &[(HERE, another)])], [2, 1]);
    let good = made(HERE, 200, OLD).expect("a block").0;
    assert_eq!([arrives(&good, &[(HERE, 200)]), arrives(&good, &[(HERE, another)])], [1, 2]);

    // The other way round it would do the same in more bytes than the generator's: only refused for being another block than that.
    let block = made(THERE, 300, OLD).expect("a block");
    assert!(move_to(&block, [THERE, HERE], 7).is_none());
    let mut forced = move_to(&block, [THERE, HERE], 200).expect("it moves");
    forced.code[spot(&block.1, What::Number)..][..4].copy_from_slice(&7u32.wrapping_neg().to_le_bytes());
    assert_eq!([arrives(&forced, &[(HERE, 7)]), arrives(&forced, &[(HERE, 200)])], [1, 2]);
    assert_ne!(forced.code.len(), made(HERE, 7, OLD).expect("a block").0.code.len());
}

/// Where a block at `pc` that ends in a jump leaves to.
fn jumps_to(pc: u64, unit: &Unit) -> u64 {
    let mut cpu = Cpu::new();
    let block = cpu.put(key(pc), unit.clone());
    leaves_to(&mut cpu, pc, block)
}

fn leaves_to(cpu: &mut Cpu, pc: u64, block: Block) -> u64 {
    *cpu.area.state() = CpuState { rip: pc, ..user_state() };
    let left = cpu.area.run(&cpu.code, &cpu.memory, &cpu.table, block);
    assert_eq!(left, Left::NoBlock { from: Some((block.id, 0)) });
    cpu.area.registers().rip
}

/// An address below 4 GiB has 4 bytes, and a higher one doesn't fit there.
#[test]
fn an_address_forced_into_a_field_of_another_length() {
    const LOW: u64 = 0x40_0000;
    // jmp to 0x100 further
    let source = [0xe9, 0xfb, 0, 0, 0];
    let block = made(LOW, 7, &source).expect("a block");
    assert!(move_to(&block, [LOW, HERE], 7).is_none());
    assert_eq!(jumps_to(LOW, &block.0), LOW + 0x100);
    // mov r11d, the target
    let mut forced = block.0;
    let field = [&[0x41, 0xbb][..], &(LOW as u32 + 0x100).to_le_bytes()].concat();
    let at = forced.code.windows(6).position(|w| w == field).expect("the target") + 2;
    forced.code[at..at + 4].copy_from_slice(&(HERE as u32 + 0x100).to_le_bytes());
    assert_eq!(jumps_to(HERE, &forced), u64::from(HERE as u32 + 0x100));
    assert_eq!(jumps_to(HERE, &made(HERE, 7, &source).expect("a block").0), HERE + 0x100);
}

/// Where a jump leads out of the canonical addresses there is no block at all: it faults.
#[test]
fn a_block_forced_to_where_there_is_none() {
    const EDGE: u64 = (1 << 47) - (1 << 30);
    // jmp to nearly 2 GiB further
    let source = [0xe9, 0xf0, 0xff, 0xff, 0x7f];
    let target = |pc: u64| pc + 5 + 0x7fff_fff0;
    let block = made(THERE, 7, &source).expect("a block");
    assert!(move_to(&block, [THERE, EDGE], 7).is_none() && made(EDGE, 7, &source).is_none());
    // To where it can go, a multiple of 4096 pages before, and the addresses alone from there.
    let near = EDGE - (1 << 32);
    let mut forced = move_to(&block, [THERE, near], 7).expect("it moves");
    assert_eq!(jumps_to(near, &forced), target(near));
    for s in block.1.spots.iter().filter(|s| s.what == What::Address) {
        let field = &mut forced.code[s.at as usize..][..8];
        let old = u64::from_le_bytes(field.try_into().expect("8 bytes"));
        field.copy_from_slice(&(old + (1 << 32)).to_le_bytes());
    }
    assert_eq!(jumps_to(EDGE, &forced), target(EDGE));
    let insn = decode(&offered(), Mode::Bits64, &source, EDGE).expect("a jump");
    let mut s = CpuState { rip: EDGE, ..user_state() };
    assert_eq!(step(&mut s, &mut World::new(), &insn), Err(Exception::protection(0)));
}
