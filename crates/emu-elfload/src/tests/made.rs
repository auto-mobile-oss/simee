//! A library made by hand, a readable and executable segment at 0 and a writable one at 0x4000, and seeded changes to
//! it or to a real one. Meant to be byte for byte what the C loader's tests (#5573's proof) made of the same seeds.

pub const SYMBOLS: u64 = 0x400;
pub const NAMES: u64 = 0x600;
const HASHES: u64 = 0x700;
pub const RELAS: u64 = 0x800;
/// Free, in the first segment.
pub const TABLE: u64 = 0x900;
pub const CODE: u64 = 0x1000;
pub const SECTIONS: u64 = 0x2000;
pub const DYNAMIC: u64 = 0x4000;
pub const INITS: u64 = 0x5000;
pub const DATA: u64 = 0x5100;
const SIZE: usize = 0x8000;

#[derive(Clone)]
pub struct Made {
    pub bytes: Vec<u8>,
    tags: u64,
}

impl Made {
    /// Four symbols: a missing function, JNI_OnLoad, missing data and `atoi`. JNI_OnLoad answers 0x10001.
    pub fn new() -> Made {
        let mut m = Made { bytes: vec![0; SIZE], tags: 0 };
        m.bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        m.put(16, 183 << 16 | 3);
        m.put(32, 64);
        // e_phentsize (54) and e_phnum (56).
        m.put(52, 56 << 16 | 3 << 32);
        m.segment(0, 5, 0, 0x4000);
        m.segment(1, 6, 0x4000, 0x4000);
        let dynamic = [6 << 32 | 2, DYNAMIC, DYNAMIC, 0, 0x200, 0x200, 8];
        (0..).zip(dynamic).for_each(|(i, v)| m.put(m.header(2) + 8 * i, v));
        m.bytes[NAMES as usize..][..34].copy_from_slice(b"\0nowhere\0JNI_OnLoad\0data_sym\0atoi\0");
        m.symbol(1, 1, 0x12, 0, 0);
        m.symbol(2, 9, 0x12, 1, CODE);
        m.put(SYMBOLS + 2 * 24 + 16, 12);
        m.symbol(3, 20, 0x11, 0, 0);
        m.symbol(4, 29, 0x12, 0, 0);
        m.put(HASHES, 5 << 32 | 1);
        m.code(&[0x5280_0020, 0x72a0_0020, 0xd65f_03c0]); // mov w0, #1; movk w0, #1, lsl #16; ret
        for (tag, value) in [(4, HASHES), (5, NAMES), (10, 34), (6, SYMBOLS), (11, 24)] {
            m.tag(tag, value);
        }
        m
    }

    pub fn put(&mut self, at: u64, v: u64) {
        self.bytes[at as usize..][..8].copy_from_slice(&v.to_le_bytes());
    }

    pub fn header(&self, n: u64) -> u64 {
        64 + 56 * n
    }

    pub fn segment(&mut self, n: u64, flags: u64, at: u64, size: u64) {
        let fields = [flags << 32 | 1, at, at, 0, size, size, 0x4000];
        (0..).zip(fields).for_each(|(i, v)| self.put(self.header(n) + 8 * i, v));
    }

    pub fn symbol(&mut self, n: u64, name: u64, info: u64, section: u64, value: u64) {
        self.put(SYMBOLS + 24 * n, section << 48 | info << 32 | name);
        self.put(SYMBOLS + 24 * n + 8, value);
    }

    pub fn code(&mut self, words: &[u32]) {
        (0..).zip(words).for_each(|(i, w)| self.bytes[CODE as usize + 4 * i..][..4].copy_from_slice(&w.to_le_bytes()));
    }

    /// Sets a tag of the dynamic section.
    pub fn tag(&mut self, tag: u64, value: u64) {
        let at = |i: u64| DYNAMIC + 16 * i;
        let same = |i: &u64| self.bytes[at(*i) as usize..][..8] == tag.to_le_bytes();
        let i = (0..self.tags).find(same).unwrap_or(self.tags);
        self.tags = self.tags.max(i + 1);
        self.put(at(i), tag);
        self.put(at(i) + 8, value);
    }

    /// Another entry of the dynamic section, whatever is there.
    pub fn add(&mut self, tag: u64, value: u64) {
        self.put(DYNAMIC + 16 * self.tags, tag);
        self.put(DYNAMIC + 16 * self.tags + 8, value);
        self.tags += 1;
    }

    pub fn relocation(&mut self, n: u64, at: u64, info: u64, addend: u64) {
        (0..).zip([at, info, addend]).for_each(|(i, v)| self.put(RELAS + 24 * n + 8 * i, v));
    }

    pub fn relocations(&mut self, count: u64) {
        self.tag(7, RELAS);
        self.tag(8, 24 * count);
    }

    /// DT_RELR.
    pub fn packed(&mut self, words: &[u64]) {
        (0..).zip(words).for_each(|(i, &w)| self.put(TABLE + 8 * i, w));
        self.tag(36, TABLE);
        self.tag(35, 8 * words.len() as u64);
    }

    pub fn initializers(&mut self, at: u64, functions: &[u64]) {
        (0..).zip(functions).for_each(|(i, &f)| self.put(at + 8 * i, f));
        self.tag(25, at);
        self.tag(27, 8 * functions.len() as u64);
    }

    /// Has everything `by` bytes further along in memory, as code is behind a large library's constants.
    pub fn behind(&mut self, by: u64) {
        let mut add = |at: u64| self.put(at, u64::from_le_bytes(*self.bytes[at as usize..].first_chunk().unwrap()) + by);
        for n in 0..3 {
            add(64 + 56 * n + 16);
        }
        // DT_HASH, DT_STRTAB and DT_SYMTAB, the tags `new` begins with, and JNI_OnLoad.
        for n in [0, 1, 3] {
            add(DYNAMIC + 16 * n + 8);
        }
        add(SYMBOLS + 2 * 24 + 8);
    }

    /// The library of host_app's fixture app: `simee.fixture.broadcasts.Own._answer()` is 42, and nothing is missing.
    pub fn fixture() -> Made {
        const NAME: &[u8] = b"Java_simee_fixture_broadcasts_Own__1answer\0";
        let mut m = Made::new();
        m.bytes[NAMES as usize + 34..][..NAME.len()].copy_from_slice(NAME);
        m.tag(10, 34 + NAME.len() as u64);
        // JNI_OnLoad answers 0x10006, as ART takes no 0x10001: mov w0, #6; movk w0, #1, lsl #16; ret; mov w0, #42; ret.
        m.code(&[0x5280_00c0, 0x72a0_0020, 0xd65f_03c0, 0x5280_0540, 0xd65f_03c0]);
        m.symbol(1, 34, 0x12, 1, CODE + 12);
        m.put(SYMBOLS + 24 + 16, 8);
        m.symbol(3, 20, 0x11, 2, DATA);
        m
    }

    /// An x86-64 library of the same layout: JNI_OnLoad answers 0x10001, and six symbols, the sixth the exported
    /// function `pick` (STT_GNU_IFUNC, whose resolver is at `CODE + 0x20`). `CODE + 0x10` is `seven`, which answers 7,
    /// and the resolver answers its address. Nothing is relocated.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub fn x86_64() -> Made {
        let mut m = Made::new();
        m.put(16, 62 << 16 | 3);
        m.bytes_at(CODE, &[0; 16]);
        m.bytes_at(CODE, &[0xb8, 1, 0, 1, 0, 0xc3]); // mov eax, 0x10001; ret
        m.bytes_at(CODE + 0x10, &[0xb8, 7, 0, 0, 0, 0xc3]); // mov eax, 7; ret
        m.bytes_at(CODE + 0x20, &[0x48, 0x8d, 0x05, 0xe9, 0xff, 0xff, 0xff, 0xc3]); // lea rax, [rip - 0x17]; ret
        m.bytes_at(NAMES + 34, b"pick\0");
        m.tag(10, 39);
        m.symbol(5, 34, 0x1a, 1, CODE + 0x20);
        m.put(SYMBOLS + 5 * 24 + 16, 8);
        m.put(HASHES, 6 << 32 | 1);
        // One section of code: the names and tables beside it are not scanned for instructions.
        m.put(40, SECTIONS);
        m.put(56, 3 | 64 << 16 | 1 << 32);
        (0..).zip([1 << 32, 6, CODE, CODE, 0x30]).for_each(|(i, v)| m.put(SECTIONS + 8 * i, v));
        m
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    pub fn bytes_at(&mut self, at: u64, bytes: &[u8]) {
        self.bytes[at as usize..][..bytes.len()].copy_from_slice(bytes);
    }

    /// With some of everything, to be changed: the C tests' own.
    pub fn full() -> Made {
        let mut m = Made::new();
        m.relocation(0, DATA, 1027, 64);
        m.relocation(1, DATA + 8, 1 << 32 | 1026, 0);
        m.relocation(2, DATA + 24, 4 << 32 | 1026, 0);
        m.relocations(3);
        m.packed(&[DATA + 16, 0xff]);
        m.initializers(INITS, &[0]);
        m
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

const ODD: [u64; 17] = [
    0,
    1,
    7,
    8,
    0x3fff,
    0x4000,
    0x4001,
    0x7fff_ffff,
    0x8000_0000,
    0xffff_ffff,
    0x1_0000_0000,
    0x7fff_ffff_ffff_ffff,
    0x8000_0000_0000_0000,
    u64::MAX,
    u64::MAX - 7,
    u64::MAX - 15,
    u64::MAX - 0x3fff,
];

/// File `n` of a seed: one to four changes to `from`, of a program header's field, a dynamic entry, a word of the
/// tables, or a byte anywhere, and now and then its end cut off.
pub fn changed(from: &[u8], seed: u64, n: u32) -> Vec<u8> {
    let mut r = Random((seed << 32 | u64::from(n)).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    r.next();
    r.next();
    let mut b = from.to_vec();
    let word = |b: &[u8], at: u64| u64::from_le_bytes(b[at as usize..][..8].try_into().unwrap());
    let size = b.len() as u64;
    let headers = word(&b, 56) & 0xffff;
    let of_dynamic = (0..headers).map(|i| 64 + 56 * i).rfind(|&at| word(&b, at) as u32 == 2);
    let dynamic = of_dynamic.map_or(0, |at| word(&b, at + 8));
    for _ in 0..1 + r.next() % 4 {
        let at = match r.next() % 8 {
            0 | 1 => 64 + r.next() % (headers * 7) * 8,
            2..=4 => dynamic + r.next() % 60 * 8,
            5 | 6 => 0x238 + r.next() % 0x300 * 8,
            _ => {
                // C leaves the order of these two open: compare the files' hashes with what clang did.
                let (v, at) = (r.next() as u8, r.next() % size);
                b[at as usize] = v;
                continue;
            }
        };
        if at + 8 > size {
            continue;
        }
        let v = word(&b, at);
        let v = match r.next() % 4 {
            0 => ODD[(r.next() % 17) as usize],
            1 => v ^ 1 << (r.next() % 64),
            2 => v.wrapping_add((r.next() % 64 * 8).wrapping_sub(256)),
            _ => r.next() % (size * 2),
        };
        b[at as usize..][..8].copy_from_slice(&v.to_le_bytes());
    }
    if r.next().is_multiple_of(16) {
        b.truncate(1 + (r.next() % size) as usize);
    }
    b
}
