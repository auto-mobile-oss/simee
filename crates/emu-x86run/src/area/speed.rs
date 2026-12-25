//! TEMPORARY: the recorded boot asked again of an area as it was, with each way to scan, and as it is now.

use std::arch::asm;
use std::arch::x86_64::*;
use std::io::Read;
use std::time::Instant;

use super::*;
use crate::second::SLOTS;
use crate::{lab_area, lab_second};
use emu_x86cache::BlockId;
use emu_x86walk::{Page, Size};

/// Which way: 0 as it was.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Arm {
    /// 1 scalar, 2 SSE2, 3 AVX2, 4 AVX-512, all over the numbers apart; 5 counts by half.
    pub page: u8,
    /// 2, 3, 4 as above.
    pub code: u8,
    /// 1 scalar over the entries side by side, 2, 3, 4 as above.
    pub jumps: u8,
    /// 1 `rep stosb`, 2 AVX2, 3 AVX2 past the caches.
    pub clear: u8,
}

/// The second table's page numbers apart from the rest, and counts by half.
#[derive(Debug)]
pub(crate) struct Near {
    numbers: [u32; 4096],
    pieces: crate::held::Pieces,
    on: bool,
}

impl Default for Near {
    fn default() -> Self {
        Near { numbers: [u32::MAX; 4096], pieces: crate::held::Pieces::NONE, on: false }
    }
}

fn size(flags: u64) -> Size {
    crate::held::page_size(flags)
}

impl Near {
    pub fn put(&mut self, i: usize, va: u64, flags: u64) {
        if self.on {
            self.numbers[i] = (va >> 12) as u32;
            self.pieces.count(va, size(flags), 1);
        }
    }
    pub fn remove(&mut self, i: usize, va: u64, flags: u64) {
        if self.on {
            self.numbers[i] = u32::MAX;
            self.pieces.count(va, size(flags), -1);
        }
    }
    pub fn clear(&mut self) {
        if self.on {
            self.numbers.fill(u32::MAX);
            self.pieces = crate::held::Pieces::NONE;
        }
    }
    pub fn any(&self, va: u64) -> bool {
        self.pieces.near(va)
    }
    /// The slots with a page in the same 1 GiB.
    pub fn scan(&self, way: u8, va: u64) -> [u64; 64] {
        let (n, mask) = ((va >> 12) as u32, !0x3ffff_u32);
        let mut hits = [0; 64];
        // SAFETY: the bench asks for what the CPU has.
        unsafe {
            match way {
                2 => scan_sse2(&self.numbers, n, mask, &mut hits),
                3 => scan_avx2(&self.numbers, n, mask, &mut hits),
                4 => scan_avx512(&self.numbers, n, mask, &mut hits),
                _ => {
                    for (w, some) in self.numbers.chunks_exact(64).enumerate() {
                        for (i, x) in some.iter().enumerate() {
                            hits[w] |= u64::from((x ^ n) & mask == 0) << i;
                        }
                    }
                }
            }
        }
        hits
    }
}

#[target_feature(enable = "sse2")]
fn scan_sse2(all: &[u32; 4096], n: u32, mask: u32, hits: &mut [u64; 64]) {
    let (n, mask) = (_mm_set1_epi32((n & mask) as i32), _mm_set1_epi32(mask as i32));
    for (w, some) in all.as_chunks::<64>().0.iter().enumerate() {
        let mut bits = 0;
        for i in 0..4 {
            let four = |j: usize| {
                // SAFETY: 4 of the 64.
                let x = unsafe { _mm_loadu_si128(some.as_ptr().add(16 * i + 4 * j).cast()) };
                _mm_cmpeq_epi32(_mm_and_si128(x, mask), n)
            };
            let all = _mm_packs_epi16(_mm_packs_epi32(four(0), four(1)), _mm_packs_epi32(four(2), four(3)));
            bits |= u64::from(_mm_movemask_epi8(all) as u32) << (16 * i);
        }
        hits[w] = bits;
    }
}

#[target_feature(enable = "avx2")]
fn scan_avx2(all: &[u32; 4096], n: u32, mask: u32, hits: &mut [u64; 64]) {
    let (n, mask) = (_mm256_set1_epi32((n & mask) as i32), _mm256_set1_epi32(mask as i32));
    for (w, some) in all.as_chunks::<64>().0.iter().enumerate() {
        let mut bits = 0;
        for i in 0..8 {
            // SAFETY: 8 of the 64.
            let x = unsafe { _mm256_loadu_si256(some.as_ptr().add(8 * i).cast()) };
            let same = _mm256_cmpeq_epi32(_mm256_and_si256(x, mask), n);
            bits |= u64::from(_mm256_movemask_ps(_mm256_castsi256_ps(same)) as u32) << (8 * i);
        }
        hits[w] = bits;
    }
}

#[target_feature(enable = "avx512f")]
fn scan_avx512(all: &[u32; 4096], n: u32, mask: u32, hits: &mut [u64; 64]) {
    let (n, mask) = (_mm512_set1_epi32((n & mask) as i32), _mm512_set1_epi32(mask as i32));
    for (w, some) in all.as_chunks::<64>().0.iter().enumerate() {
        let mut bits = 0;
        for i in 0..4 {
            // SAFETY: 16 of the 64.
            let x = unsafe { _mm512_loadu_si512(some.as_ptr().add(16 * i).cast()) };
            bits |= u64::from(_mm512_cmpeq_epi32_mask(_mm512_and_si512(x, mask), n)) << (16 * i);
        }
        hits[w] = bits;
    }
}

/// Whether one of 512 page numbers is in the 2 MiB of `va`.
pub(crate) fn pieces(way: u8, page: &[u64; 512], va: u64) -> bool {
    const REGION: u64 = !0x1f_ffff;
    #[target_feature(enable = "sse2")]
    fn sse2(page: &[u64; 512], va: u64) -> bool {
        let (n, mask) = (_mm_set1_epi64x((va & REGION) as i64), _mm_set1_epi64x(REGION as i64));
        page.as_chunks::<8>().0.iter().any(|some| {
            // SAFETY: 2 of the 8.
            let two = |i: usize| _mm_cmpeq_epi32(_mm_and_si128(unsafe { _mm_loadu_si128(some.as_ptr().add(2 * i).cast()) }, mask), n);
            let whole = |x| _mm_and_si128(x, _mm_shuffle_epi32::<0b10_11_00_01>(x));
            _mm_movemask_epi8(_mm_or_si128(_mm_or_si128(whole(two(0)), whole(two(1))), _mm_or_si128(whole(two(2)), whole(two(3))))) != 0
        })
    }
    #[target_feature(enable = "avx2")]
    fn avx2(page: &[u64; 512], va: u64) -> bool {
        let (n, mask) = (_mm256_set1_epi64x((va & REGION) as i64), _mm256_set1_epi64x(REGION as i64));
        page.as_chunks::<16>().0.iter().any(|some| {
            // SAFETY: 4 of the 16.
            let four =
                |i: usize| _mm256_cmpeq_epi64(_mm256_and_si256(unsafe { _mm256_loadu_si256(some.as_ptr().add(4 * i).cast()) }, mask), n);
            _mm256_movemask_epi8(_mm256_or_si256(_mm256_or_si256(four(0), four(1)), _mm256_or_si256(four(2), four(3)))) != 0
        })
    }
    #[target_feature(enable = "avx512f")]
    fn avx512(page: &[u64; 512], va: u64) -> bool {
        let (n, mask) = (_mm512_set1_epi64((va & REGION) as i64), _mm512_set1_epi64(REGION as i64));
        page.as_chunks::<16>().0.iter().any(|some| {
            // SAFETY: 8 of the 16.
            let eight = |i: usize| {
                _mm512_cmpeq_epi64_mask(_mm512_and_si512(unsafe { _mm512_loadu_si512(some.as_ptr().add(8 * i).cast()) }, mask), n)
            };
            eight(0) | eight(1) != 0
        })
    }
    // SAFETY: the bench asks for what the CPU has.
    unsafe {
        match way {
            2 => sse2(page, va),
            3 => avx2(page, va),
            _ => avx512(page, va),
        }
    }
}

/// Empties the entries for addresses in `page` of the 256 it can have. `first`: entry 0 is the table's.
pub(crate) fn jumps(way: u8, all: &mut [[u64; 2]; 256], page: u64, first: bool) {
    fn hits(all: &mut [[u64; 2]; 256], at: usize, mut bits: u32, first: bool) {
        while bits != 0 {
            let i = at + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            all[i][0] = if first && i == 0 { empty_jump(0) } else { 0 };
        }
    }
    #[target_feature(enable = "sse2")]
    fn sse2(all: &mut [[u64; 2]; 256], page: u64, first: bool) {
        let (n, mask) = (_mm_set1_epi64x(page as i64), _mm_set1_epi64x(PAGE_MASK as i64));
        for at in (0..256).step_by(4) {
            let p = all[at].as_ptr().cast::<__m128i>();
            // SAFETY: entries at to at + 3.
            let two = |i: usize| unsafe {
                let x = _mm_unpacklo_epi64(_mm_loadu_si128(p.add(i)), _mm_loadu_si128(p.add(i + 1)));
                let same = _mm_cmpeq_epi32(_mm_and_si128(x, mask), n);
                _mm_movemask_pd(_mm_castsi128_pd(_mm_and_si128(same, _mm_shuffle_epi32::<0b10_11_00_01>(same)))) as u32
            };
            let bits = two(0) | two(2) << 2;
            if bits != 0 {
                hits(all, at, bits, first);
            }
        }
    }
    #[target_feature(enable = "avx2")]
    fn avx2(all: &mut [[u64; 2]; 256], page: u64, first: bool) {
        let (n, mask) = (_mm256_set1_epi64x(page as i64), _mm256_set1_epi64x(PAGE_MASK as i64));
        for at in (0..256).step_by(4) {
            let p = all[at].as_ptr().cast::<__m256i>();
            // SAFETY: entries at to at + 3.
            let x = unsafe { _mm256_unpacklo_epi64(_mm256_loadu_si256(p), _mm256_loadu_si256(p.add(1))) };
            let same = _mm256_cmpeq_epi64(_mm256_and_si256(x, mask), n);
            // Entries 0, 2, 1 and 3.
            let bits = _mm256_movemask_pd(_mm256_castsi256_pd(same)) as u32;
            if bits != 0 {
                hits(all, at, bits & 9 | (bits & 2) << 1 | (bits & 4) >> 1, first);
            }
        }
    }
    #[target_feature(enable = "avx512f")]
    fn avx512(all: &mut [[u64; 2]; 256], page: u64, first: bool) {
        let (n, mask) = (_mm512_set1_epi64(page as i64), _mm512_set1_epi64(PAGE_MASK as i64));
        let even = _mm512_setr_epi64(0, 2, 4, 6, 8, 10, 12, 14);
        for at in (0..256).step_by(8) {
            let p = all[at].as_ptr().cast::<__m512i>();
            // SAFETY: entries at to at + 7.
            let x = unsafe { _mm512_permutex2var_epi64(_mm512_loadu_si512(p), even, _mm512_loadu_si512(p.add(1))) };
            let bits = _mm512_cmpeq_epi64_mask(_mm512_and_si512(x, mask), n);
            if bits != 0 {
                hits(all, at, bits.into(), first);
            }
        }
    }
    // SAFETY: the bench asks for what the CPU has.
    unsafe {
        match way {
            1 => {
                for i in 0..256 {
                    if (all[i][0] ^ page) & PAGE_MASK == 0 {
                        hits(all, i, 1, first);
                    }
                }
            }
            2 => sse2(all, page, first),
            3 => avx2(all, page, first),
            _ => avx512(all, page, first),
        }
    }
}

/// Zeroes `len` bytes, a multiple of 64 aligned so.
///
/// # Safety
///
/// They are the caller's.
pub(crate) unsafe fn zero(way: u8, at: *mut u8, len: usize) {
    #[target_feature(enable = "avx2")]
    unsafe fn avx2(at: *mut u8, len: usize, past: bool) {
        let zero = _mm256_setzero_si256();
        // SAFETY: the caller's.
        unsafe {
            for i in (0..len).step_by(64) {
                let p = at.add(i).cast::<__m256i>();
                if past {
                    _mm256_stream_si256(p, zero);
                    _mm256_stream_si256(p.add(1), zero);
                } else {
                    _mm256_store_si256(p, zero);
                    _mm256_store_si256(p.add(1), zero);
                }
            }
            if past {
                _mm_sfence();
            }
        }
    }
    // SAFETY: the caller's, and the bench asks for what the CPU has.
    unsafe {
        match way {
            0 => std::ptr::write_bytes(at, 0, len),
            1 => asm!("rep stosb", inout("rdi") at => _, inout("rcx") len => _, in("al") 0u8, options(nostack, preserves_flags)),
            _ => avx2(at, len, way == 3),
        }
    }
}

// ---- the record

#[derive(Clone, Copy)]
enum Ask {
    Select(u16),
    Flush(Flush),
    Insert { va: u64, entry: Entry, writable: bool },
    Page { key: Key, entry: Entry, id: PageId },
    Jump { key: Key, block: Block },
    Writes(u64),
    Forget,
}

struct Record {
    file: std::fs::File,
    bytes: Vec<u8>,
    at: usize,
    end: usize,
}

impl Record {
    fn open() -> Option<Record> {
        let Some(path) = std::env::var_os("SIMEE_X86_RECORD_FILE") else {
            println!("skipped: SIMEE_X86_RECORD_FILE names no record");
            return None;
        };
        Some(Record { file: std::fs::File::open(path).expect("the record"), bytes: vec![0; 128 << 10], at: 0, end: 0 })
    }

    fn word(&mut self) -> u64 {
        let word = u64::from_le_bytes(self.bytes[self.at..self.at + 8].try_into().expect("8 bytes"));
        self.at += 8;
        word
    }

    fn next(&mut self) -> Option<Ask> {
        if self.end - self.at < 40 {
            self.bytes.copy_within(self.at..self.end, 0);
            (self.end, self.at) = (self.end - self.at, 0);
            while self.end < self.bytes.len() {
                let n = self.file.read(&mut self.bytes[self.end..]).expect("the record");
                if n == 0 {
                    break;
                }
                self.end += n;
            }
        }
        if self.at == self.end {
            return None;
        }
        let op = self.bytes[self.at];
        self.at += 1;
        Some(match op {
            b'S' => Ask::Select(self.word() as u16),
            b'F' => {
                let (kind, va) = (self.word(), self.word());
                let pcid = (kind >> 8) as u16;
                Ask::Flush(match kind & 0xff {
                    0 => Flush::Nothing,
                    1 => Flush::All,
                    2 => Flush::NotGlobal,
                    3 => Flush::Pcid(pcid),
                    4 => Flush::Page { va, pcid },
                    _ => Flush::PageNotGlobal { va, pcid },
                })
            }
            b'I' => {
                let (va, frame, bits) = (self.word(), self.word(), self.word());
                Ask::Insert { va, entry: entry(va, frame, bits), writable: bits >> 32 & 1 != 0 }
            }
            b'P' => {
                let (pc, mode, frame, bits) = (self.word(), self.word(), self.word(), self.word());
                let key = Key { pc, frame: 0, mode: CodeMode(mode as u32) };
                Ask::Page { key, entry: entry(pc, frame, bits), id: PageId((mode >> 32) as u32) }
            }
            b'J' => {
                let (pc, mode) = (self.word(), self.word());
                let block = Block { id: BlockId(0), entry: (mode >> 32) as u32 };
                Ask::Jump { key: Key { pc, frame: 0, mode: CodeMode(mode as u32) }, block }
            }
            b'W' => Ask::Writes(self.word()),
            b'C' => Ask::Forget,
            _ => panic!("no operation: {op}"),
        })
    }
}

fn entry(va: u64, frame: u64, bits: u64) -> Entry {
    let flag = |i: u32| bits >> (18 + i) & 1 != 0;
    let size = [Size::Small, Size::Large, Size::Huge][(bits >> 16 & 3) as usize];
    let page = Page { frame, size, writable: flag(0), user: flag(1), no_execute: flag(2), global: flag(3), dirty: flag(4) };
    Entry { base: va & !offset_mask(size), pcid: bits as u16 & 0xfff, page }
}

fn offset_mask(size: Size) -> u64 {
    emu_x86walk::offset_mask(size)
}

trait Tables {
    fn ask(&mut self, ask: &Ask);
    /// What the miss stub does after an insert.
    fn copy(&mut self, va: u64, entry: &Entry, writable: bool, both: bool);
    /// All it holds, in one number.
    fn sum(&self) -> [u64; 4];
}

macro_rules! tables {
    ($area:ty, $get:expr, $page:expr) => {
        impl Tables for $area {
            #[inline(never)]
            fn ask(&mut self, ask: &Ask) {
                match *ask {
                    Ask::Select(pcid) => self.select(pcid),
                    Ask::Flush(what) => self.flush(what),
                    Ask::Insert { va, entry, writable } => self.insert(
                        va,
                        entry,
                        HostPage { address: (entry.page.frame & PAGE_MASK) as usize + (1 << 40), stamp: 1 },
                        writable,
                    ),
                    Ask::Page { key, entry, id } => self.set_page(&key, entry, id),
                    Ask::Jump { key, block } => self.set_jump(&key, block),
                    Ask::Writes(frame) => self.take_write_tags(frame),
                    Ask::Forget => self.clear_jumps(),
                }
            }

            fn copy(&mut self, va: u64, entry: &Entry, writable: bool, both: bool) {
                if entry.pcid != self.pcid {
                    return;
                }
                let table = match (both, entry.page.user) {
                    (true, _) => area::BOTH_TLB,
                    (_, true) => area::USER_TLB,
                    _ => area::KERNEL_TLB,
                };
                let offset = tlb_offset(va, TLB_MASK);
                let (at, page) = (table + offset as usize, va & PAGE_MASK);
                self.put(at, page);
                self.put(at + 8, if writable { page } else { empty_tag(offset / emu_x86math::ENTRY) });
                self.put(at + 16, 1 << 40);
                if both {
                    self.put32(own::BOTH, 1);
                }
            }

            fn sum(&self) -> [u64; 4] {
                let mix = |all: u64, x: u64| (all ^ x).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29);
                let second = (0..SLOTS).filter_map(|i| $get(self, i)).fold(0, mix);
                let mut code = 0;
                for table in std::iter::once(None).chain((0..VIEWS).map(Some)) {
                    for slot in 0..area::PAGES {
                        let page = $page(self, table, slot);
                        code = mix(mix(code, page), if page == 0 { 0 } else { self.page_number(table, slot).into() });
                    }
                }
                let words = |view: usize, from: usize, to: usize, all| {
                    // SAFETY: the area's tables, between two operations.
                    (from..to).step_by(8).fold(all, |all, at| mix(all, unsafe { self.pages.view(view).add(at).cast::<u64>().read() }))
                };
                let jumps = |view: usize, from: usize, all| {
                    (0..area::JUMPS).fold(all, |all, i| {
                        // SAFETY: as above.
                        let [tag, block] = unsafe { self.pages.view(view).add(from + 16 * i).cast::<[u64; 2]>().read() };
                        if tag == empty_jump(i) { mix(all, 0) } else { mix(mix(all, tag), block) }
                    })
                };
                let first = (0..VIEWS).fold(0, |all, view| words(view, area::USER_TLB, area::USER_PAGES, all));
                let jumps = (0..VIEWS).fold(jumps(0, area::KERNEL_JUMPS, 0), |all, view| jumps(view, area::USER_JUMPS, all));
                [second, code, jumps, first]
            }
        }
    };
}

tables!(Area, |a: &Area, i| a.second.get(i).map(|s| s.read ^ s.host), |a: &Area, table: Option<usize>, slot| table
    .map_or(&a.kernel, |v| &a.views[v].code)
    .at(slot)
    .page);
tables!(
    lab_area::Area,
    |a: &lab_area::Area, i| a.second.get(i).map(|s: lab_second::Slot| s.read ^ s.host),
    |a: &lab_area::Area, table: Option<usize>, slot: usize| a.page_at(table, slot)
);

fn cpu() -> String {
    let all = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    all.lines().find_map(|l| l.strip_prefix("model name")).unwrap_or("?").trim_start_matches(['\t', ' ', ':']).to_string()
}

fn make(arm: Option<Arm>) -> Box<dyn Tables> {
    match arm {
        Some(arm) => {
            let mut area = lab_area::Area::new(&Model::ANDROID).expect("an area");
            area.arm = arm;
            area.second.near.turn_on(arm.page != 0);
            (area.code, area.here.code) = (1, 0..usize::MAX);
            Box::new(area)
        }
        None => {
            let mut area = Area::new(&Model::ANDROID).expect("an area");
            (area.code, area.here.code) = (1, 0..usize::MAX);
            Box::new(area)
        }
    }
}

impl Near {
    pub fn turn_on(&mut self, on: bool) {
        self.on = on;
    }
}

fn ticks() -> u64 {
    // SAFETY: two instructions that every x86-64 CPU has.
    unsafe {
        _mm_lfence();
        let now = _rdtsc();
        _mm_lfence();
        now
    }
}

/// The kinds that are timed by themselves.
const KINDS: [&str; 8] = ["select", "flush page", "flush pcid", "flush all", "insert", "set page", "jump/forget", "write tags"];

fn kind(ask: &Ask) -> usize {
    match ask {
        Ask::Select(_) => 0,
        Ask::Flush(Flush::Page { .. } | Flush::PageNotGlobal { .. }) => 1,
        Ask::Flush(Flush::Pcid(_)) => 2,
        Ask::Flush(_) => 3,
        Ask::Insert { .. } => 4,
        Ask::Page { .. } => 5,
        Ask::Jump { .. } => 6,
        Ask::Forget => 6,
        Ask::Writes(_) => 7,
    }
}

const WINDOW: usize = 2048;

/// Hands the record's operations to `f`, some at a time.
fn windows(mut f: impl FnMut(&[Ask])) -> bool {
    let Some(mut record) = Record::open() else { return false };
    let mut window = Vec::with_capacity(WINDOW);
    loop {
        window.clear();
        while window.len() < WINDOW
            && let Some(ask) = record.next()
        {
            window.push(ask);
        }
        if window.is_empty() {
            return true;
        }
        f(&window);
    }
}

fn both(va: u64, entry: &Entry) -> bool {
    // Some of what the kernel reaches with AC set: nobody recorded which.
    (va >> 12).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 61 == 0 && (entry.page.user || va >> 12 & 3 == 0)
}

fn arms() -> Vec<(&'static str, Option<Arm>)> {
    let arm = |page, code, jumps, clear| Some(Arm { page, code, jumps, clear });
    let mut all = vec![
        ("as it was", arm(0, 0, 0, 0)),
        ("apart scalar, jumps scalar", arm(1, 0, 1, 0)),
        ("SSE2, rep stosb", arm(2, 0, 2, 1)),
        ("counts by half", arm(5, 0, 0, 0)),
        ("counts by half, code SSE2", arm(5, 2, 0, 0)),
        ("now", None),
    ];
    if is_x86_feature_detected!("avx2") {
        all.push(("AVX2, stores", arm(3, 0, 3, 2)));
        all.push(("counts by half, code AVX2, stores past", arm(5, 3, 3, 3)));
    }
    if is_x86_feature_detected!("avx512f") {
        all.push(("AVX-512", arm(4, 0, 4, 0)));
        all.push(("counts by half, code AVX-512", arm(5, 4, 4, 0)));
    }
    all
}

#[test]
#[ignore = "a measurement"]
fn simd_speed_whole_replay() {
    println!("\n{}", cpu());
    let mut sums = None;
    for (name, arm) in arms() {
        let mut tables = make(arm);
        let mut time = 0;
        let start = (Instant::now(), ticks());
        let done = windows(|asks| {
            let from = ticks();
            for ask in asks {
                tables.ask(ask);
                if let Ask::Insert { va, entry, writable } = ask {
                    tables.copy(*va, entry, *writable, both(*va, entry));
                }
            }
            time += ticks() - from;
        });
        if !done {
            return;
        }
        let ns = start.0.elapsed().as_nanos() as f64 / (ticks() - start.1) as f64;
        println!("whole\t{name}\t{:.3} s", time as f64 * ns / 1e9);
        let sum = tables.sum();
        assert_eq!(*sums.get_or_insert(sum), sum, "{name} ends with other tables");
    }
}

#[test]
#[ignore = "a measurement"]
fn simd_speed_each_operation() {
    println!("\n{}", cpu());
    let mut other = vec![1u64; (1 << 20) / 8];
    for disturbed in [false, true] {
        for (name, arm) in arms() {
            let mut tables = make(arm);
            let (mut time, mut timed, mut count) = ([0u64; 8], [0u64; 8], [0u64; 8]);
            let empty = (0..1000)
                .map(|_| {
                    let a = ticks();
                    ticks() - a
                })
                .min()
                .unwrap_or(0);
            let start = (Instant::now(), ticks());
            let done = windows(|asks| {
                for ask in asks {
                    let k = kind(ask);
                    count[k] += 1;
                    let every = match (disturbed, k) {
                        (false, 4..=6) => 8,
                        (false, _) => 1,
                        (true, 4..=6) => 512,
                        (true, _) => 8,
                    };
                    if count[k] % every != 0 && k != 3 {
                        tables.ask(ask);
                    } else {
                        if disturbed {
                            for i in (0..other.len()).step_by(8) {
                                other[i] = other[i].wrapping_add(1);
                            }
                        }
                        let from = ticks();
                        tables.ask(ask);
                        time[k] += (ticks() - from).saturating_sub(empty);
                        timed[k] += 1;
                    }
                    if let Ask::Insert { va, entry, writable } = ask {
                        tables.copy(*va, entry, *writable, both(*va, entry));
                    }
                }
            });
            if !done {
                return;
            }
            let ns = start.0.elapsed().as_nanos() as f64 / (ticks() - start.1) as f64;
            let how = if disturbed { "disturbed" } else { "hot" };
            let mut line = format!("each\t{how}\t{name}");
            for k in 0..8 {
                let one = time[k] as f64 * ns / timed[k].max(1) as f64;
                line += &format!("\t{} {one:.1} ns {:.3} s", KINDS[k], one * count[k] as f64 / 1e9);
            }
            println!("{line}");
        }
    }
    assert!(other[0] > 1);
}

/// The view of a space: one compare of eight, and one at a time.
#[test]
#[ignore = "a measurement"]
fn simd_speed_owners() {
    let owners = Owners([3, 9, 12, 7, 100, 45, 2, 81]);
    for (name, f) in [
        ("SSE2", (|o: &Owners, s| o.having(s)) as fn(&Owners, u16) -> u32),
        ("scalar", |o, s| o.0.iter().enumerate().fold(0, |all, (i, x)| all | u32::from(*x == s) << i)),
        ("first", |o, s| o.0.iter().position(|x| *x == s).map_or(0, |i| 1 << i)),
    ] {
        let mut x = 1u64;
        let start = Instant::now();
        for _ in 0..10_000_000 {
            x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            let s = if x >> 63 == 0 { 500 } else { owners.0[(x >> 60 & 7) as usize] };
            x ^= u64::from(f(std::hint::black_box(&owners), s));
        }
        println!("owners\t{name}\t{:.2} ns\t{x:x}", start.elapsed().as_nanos() as f64 / 1e7);
    }
}

/// 16 bytes at a time, as another agent.
#[inline(always)]
unsafe fn copy_16(from: *const u8, to: &mut [u8]) {
    // SAFETY: the bench's memory, and lengths that are a multiple of 32.
    unsafe {
        asm!("2:", "movdqu {v}, [{f} + {i}]", "movdqu {w}, [{f} + {i} + 16]", "movdqu [{t} + {i}], {v}", "movdqu [{t} + {i} + 16], {w}",
             "add {i}, 32", "cmp {i}, {n}", "jb 2b",
             v = out(xmm_reg) _, w = out(xmm_reg) _, f = in(reg) from, t = in(reg) to.as_mut_ptr(), i = inout(reg) 0usize => _,
             n = in(reg) to.len(), options(nostack));
    }
}

/// And 32.
#[target_feature(enable = "avx")]
unsafe fn copy_32(from: *const u8, to: &mut [u8]) {
    // SAFETY: as above.
    unsafe {
        asm!("2:", "vmovdqu {v}, [{f} + {i}]", "vmovdqu [{t} + {i}], {v}", "add {i}, 32", "cmp {i}, {n}", "jb 2b",
             v = out(ymm_reg) _, f = in(reg) from, t = in(reg) to.as_mut_ptr(), i = inout(reg) 0usize => _, n = in(reg) to.len(), options(nostack));
    }
    _mm256_zeroupper();
}

/// The translator's bytes for a block.
#[test]
#[ignore = "a measurement"]
fn simd_speed_source_bytes() {
    println!("\n{}", cpu());
    const ALL: usize = 1024;
    let len = 256u64 << 20;
    let memory = Memory::new(Arc::new(emu_hvf::GuestRam::new(0, len).expect("RAM")));
    for at in (0..len).step_by(4096) {
        assert!(memory.write(at, &at.to_le_bytes()));
    }
    for (place, span) in [("64 KiB", 64u64 << 10), ("4 MiB", 4 << 20), ("256 MiB", len)] {
        for (name, bytes, way, zeroed) in [
            ("words 1024", ALL, 0, true),
            ("now 1024", ALL, 4, true),
            ("SSE2 1024", ALL, 1, true),
            ("AVX2 1024", ALL, 2, true),
            ("rep movsb 1024", ALL, 3, true),
            ("words 256", 256, 0, true),
            ("now 256", 256, 4, true),
            ("words 256 kept", 256, 0, false),
            ("now 256 kept", 256, 4, false),
            ("SSE2 256 kept", 256, 1, false),
            ("words 128 kept", 128, 0, false),
            ("now 128 kept", 128, 4, false),
        ] {
            if way == 2 && !is_x86_feature_detected!("avx2") {
                continue;
            }
            let (mut x, mut sum) = (1u64, 0u64);
            let mut kept = [0u8; ALL];
            const TIMES: u64 = 400_000;
            let start = Instant::now();
            for _ in 0..TIMES {
                x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
                // In the first three quarters of a page, on any byte.
                let at = ((x >> 20) % span & !0xfff) + (x >> 50) % 3072;
                if zeroed {
                    kept = std::hint::black_box([0; ALL]);
                }
                let to = &mut kept[..bytes];
                if way == 4 {
                    assert!(memory.read(at, to));
                } else {
                    let from = (memory.page(at).expect("RAM").address + (at % 4096) as usize) as *mut u8;
                    // SAFETY: inside a page of guest memory, and the bench asks for what the CPU has.
                    unsafe {
                        match way {
                            0 => crate::ram::copy_words(from, to),
                            1 => copy_16(from, to),
                            2 => copy_32(from, to),
                            _ => {
                                asm!("rep movsb", inout("rsi") from => _, inout("rdi") to.as_mut_ptr() => _, inout("rcx") bytes => _, options(nostack, preserves_flags))
                            }
                        }
                    }
                }
                sum = sum.wrapping_add(std::hint::black_box(&kept)[(x >> 8) as usize % 64].into());
            }
            let ns = start.elapsed().as_nanos() as f64 / TIMES as f64;
            println!("source\t{place}\t{name}\t{ns:.1} ns\t{:.3} s for 4.2 million\t{sum}", ns * 4.2e6 / 1e9);
        }
    }
}
