//! What the file says, read from its bytes. Whatever it names comes from `emu-elfmath`'s checks: this module only
//! knows where the ELF format puts each number. The tables are read in the file and never in the image, so no
//! relocation can change one after it was checked.

use emu_elfmath::{
    Layout, Machine, PAGE, PackedWalk, Part, RelocKind, Segment, SegmentKind, gnu_symbols, hash_symbols, header_ok, info_symbol, info_type,
    kind, segment_kind, strings_end, u32_at, u64_at,
};

/// The most program headers a library may have.
const HEADERS: u64 = 64;
/// The pages of most phones, and what older libraries are built for.
const SMALL: u64 = 4096;
/// The most sections of code that are looked at.
const SECTIONS: usize = 256;

/// The program and section headers.
#[derive(Debug, Default)]
pub struct Headers {
    /// The file is an x86-64 library: its relocation types are x86-64's.
    pub x86: bool,
    /// PT_LOAD, but for those that take no room.
    pub segments: Vec<Segment>,
    /// PT_DYNAMIC's place and size in the image.
    dynamic: (u64, u64),
    /// PT_GNU_RELRO's.
    pub relro: Vec<(u64, u64)>,
    /// PT_TLS's place, its size in the file and in memory, and its alignment.
    pub variables: Option<[u64; 4]>,
    /// The program headers as they are in the file, for whoever asks `dl_iterate_phdr`.
    pub raw: Vec<[u64; 7]>,
    /// The places and sizes of the sections of code, as the file says.
    pub sections: Vec<(u64, u64)>,
    /// How far the library is moved up in its image: 0, or a multiple of [`SMALL`] for one that was built for pages of
    /// that size. All places above but `raw`'s are in the image, so they have it; the numbers in the file's tables don't.
    pub shift: u64,
}

/// The tables the dynamic section leads to.
#[derive(Debug)]
pub struct Tables<'a> {
    /// The names of the libraries it needs, by their places in the strings.
    pub needed: Vec<u32>,
    /// Its own name's place there.
    pub soname: Option<u32>,
    /// `DF_1_GLOBAL`.
    pub global: bool,
    /// `DT_SYMBOLIC`, or its flag.
    pub symbolic: bool,
    /// Every string that begins in it ends in it.
    pub strings: &'a [u8],
    pub symbols: Symbols<'a>,
    pub relr: &'a [u8],
    pub packed: &'a [u8],
    pub rela: &'a [u8],
    pub plt: &'a [u8],
    /// The one that runs before the others (`DT_INIT`), or 0.
    pub first: u64,
    /// Where its initializers' addresses are once they are relocated, and how many bytes they take.
    pub init: (u64, u64),
}

/// The dynamic symbols.
#[derive(Clone, Copy, Debug)]
pub struct Symbols<'a> {
    table: &'a [u8],
    pub count: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Symbol {
    /// Where its name starts in the strings.
    pub name: u32,
    /// STT_: 1 data, 2 a function, 6 a thread-local variable, 10 a function chosen when it is bound (STT_GNU_IFUNC).
    pub kind: u8,
    pub weak: bool,
    /// Nobody else's, and never another's of that name.
    pub local: bool,
    /// Other libraries can have it.
    pub shared: bool,
    pub place: Place,
    pub value: u64,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Another library's.
    Absent,
    /// `value` is not an address (SHN_ABS).
    Absolute,
    /// `value` is in this image.
    Here,
}

/// A relocation: what goes to `at`.
#[derive(Clone, Copy, Debug)]
pub struct Relocation {
    pub at: u64,
    pub addend: u64,
    pub target: Target,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The image's address and the addend (R_AARCH64_RELATIVE).
    Image,
    /// This symbol's address and the addend (R_AARCH64_GLOB_DAT, _JUMP_SLOT, _ABS64).
    Symbol(u32),
    /// Where this thread-local variable is, in two words (R_AARCH64_TLSDESC); 0 is the library's own block.
    Variable(u32),
    /// The number of the module that has this symbol, for `__tls_get_addr` (R_X86_64_DTPMOD64); 0 is the library's own.
    Module(u32),
    /// The symbol's place in its module's block of thread-local variables, with the addend (R_X86_64_DTPOFF64); 0 is the
    /// library's own module.
    Offset(u32),
    /// What the function at the addend answers, called once the library can run (R_X86_64_IRELATIVE).
    Chosen,
    Unknown(u32),
}

/// The part's bytes.
pub fn bytes(file: &[u8], part: Part) -> &[u8] {
    &file[part.offset() as usize..][..part.size() as usize]
}

type Read<T> = Result<T, String>;

fn no<T>(why: impl Into<String>) -> Read<T> {
    Err(why.into())
}

impl Headers {
    /// The headers of a file for `wanted`: the machine of the host, or any that a test asks for.
    pub fn read(file: &[u8], wanted: Machine) -> Read<Headers> {
        let short = || "bad program headers".to_owned();
        let name = if wanted == Machine::X86_64 { "x86-64" } else { "arm64" };
        // A 64-bit (2), little-endian (1) shared object (3) of version 1, for `wanted`.
        let ok = file.len() >= 64
            && header_ok(
                wanted,
                file[4],
                file[5],
                file[6],
                u32_at(file, 16).map_or(0, |w| (w & 0xffff) as u16),
                u32_at(file, 16).map_or(0, |w| (w >> 16) as u16),
            );
        if !ok || file.get(..4) != Some(b"\x7fELF") {
            return no(format!("not an {name} library"));
        }
        let (start, sizes) = (u64_at(file, 32).ok_or_else(short)?, u64_at(file, 52).ok_or_else(short)?);
        // e_phentsize and e_phnum.
        let (each, count) = (sizes >> 16 & 0xffff, sizes >> 32 & 0xffff);
        if each != 56 || count > HEADERS || start % 8 != 0 {
            return Err(short());
        }
        let mut found = Headers { x86: wanted == Machine::X86_64, ..Headers::default() };
        let mut small = false;
        for i in 0..count {
            let at = start.checked_add(56 * i).ok_or_else(short)?;
            let field = |n: u64| at.checked_add(8 * n).and_then(|at| u64_at(file, at)).ok_or_else(short);
            let first = field(0)?;
            let (kind, flags) = (first as u32, (first >> 32) as u32);
            let (offset, vaddr, filesz, memsz, align) = (field(1)?, field(2)?, field(4)?, field(5)?, field(6)?);
            found.raw.push([first, offset, vaddr, field(3)?, filesz, memsz, align]);
            match kind {
                1 => {
                    small |= align % PAGE != 0;
                    if align % SMALL != 0 {
                        return no(format!("its segments are aligned to {align} bytes, and this host's pages are {PAGE}"));
                    }
                    let Some(kind) = segment_kind(flags) else { return no("a segment can be both written and run") };
                    if (filesz, memsz) != (0, 0) {
                        found.segments.push(Segment { offset, filesz, vaddr, memsz, kind });
                    }
                }
                2 => found.dynamic = (vaddr, memsz),
                7 if memsz != 0 => found.variables = Some([vaddr, filesz, memsz, align]),
                0x6474_e552 => found.relro.push((vaddr, memsz)),
                _ => {}
            }
        }
        found.sections = sections(file).unwrap_or_default();
        if small {
            found.settle().ok_or_else(short)?;
        }
        Ok(found)
    }

    /// Moves a library that was built for smaller pages so that what it writes begins on a page of this host, or ends
    /// there if that comes first. No page then has both variables and code, as long as there is one such border, which
    /// is how linkers lay a library out; `emu-elfmath`'s `plan` refuses any other.
    fn settle(&mut self) -> Option<()> {
        let written = |s: &Segment| s.kind == SegmentKind::Variable;
        let border = self.segments.windows(2).find(|w| written(&w[0]) != written(&w[1])).map_or(0, |w| w[1].vaddr);
        self.shift = (PAGE - (border - border % SMALL) % PAGE) % PAGE;
        let places = self.segments.iter_mut().map(|s| &mut s.vaddr);
        let places = places.chain([&mut self.dynamic.0]).chain(self.variables.iter_mut().map(|v| &mut v[0]));
        for at in places.chain(self.relro.iter_mut().chain(&mut self.sections).map(|(at, _)| at)) {
            *at = at.checked_add(self.shift)?;
        }
        // Its last page may have variables that are written later, so what is there stays writable.
        for (at, size) in &mut self.relro {
            let end = at.checked_add(*size)?;
            *size = (end - end % PAGE).saturating_sub(*at);
        }
        Some(())
    }

    /// The places and sizes of the segments of code, as far as the file has them.
    pub fn code(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.segments.iter().filter(|s| s.kind == SegmentKind::Code).map(|s| (s.vaddr, s.filesz))
    }
}

/// The sections of code, or `None` when the headers can't be read.
fn sections(file: &[u8]) -> Option<Vec<(u64, u64)>> {
    let (start, sizes) = (u64_at(file, 40)?, u64_at(file, 56)?);
    // e_shentsize and e_shnum.
    let (each, count) = (sizes >> 16 & 0xffff, sizes >> 32 & 0xffff);
    if each != 64 || start == 0 || start % 8 != 0 {
        return None;
    }
    let mut found = Vec::new();
    for i in 0..count {
        let at = start.checked_add(64 * i)?;
        let field = |n: u64| at.checked_add(8 * n).and_then(|at| u64_at(file, at));
        let (kind, flags, place, size) = (field(0)? >> 32, field(1)?, field(2)?, field(4)?);
        field(7)?;
        // SHT_PROGBITS that is SHF_EXECINSTR.
        if kind == 1 && flags & 4 != 0 && found.len() < SECTIONS {
            found.push((place, size));
        }
    }
    Some(found)
}

impl<'a> Tables<'a> {
    pub fn read(file: &'a [u8], headers: &Headers, image: Layout<'_>) -> Read<Tables<'a>> {
        let (at, size) = headers.dynamic;
        let dynamic = if size == 0 { None } else { image.part(at, size, 8) };
        let Some(dynamic) = dynamic.map(|p| bytes(file, p)) else { return no("no dynamic section") };
        let (mut entries, mut gnu, mut needed, mut global) = ([0; 40], 0, Vec::new(), false);
        let (mut soname, mut symbolic) = (None, false);
        for i in 0.. {
            let (Some(tag), Some(value)) = (u64_at(dynamic, 16 * i), u64_at(dynamic, 16 * i + 8)) else { break };
            match tag {
                0 => break,
                1 => needed.push(u32::try_from(value).map_err(|_| "a name is out of bounds")?),
                14 => soname = u32::try_from(value).ok(),
                16 => symbolic = true,
                // DF_SYMBOLIC and DF_1_GLOBAL.
                30 => symbolic |= value & 2 != 0,
                0x6fff_fffb => global = value & 2 != 0,
                2..38 => entries[tag as usize] = value,
                // Android's own names for DT_RELR and DT_RELRSZ.
                0x6fff_e000 => entries[RELR] = value,
                0x6fff_e001 => entries[RELRSZ] = value,
                0x6fff_fef5 => gnu = value,
                // DT_ANDROID_RELA and its size: Android's own packed form.
                0x6000_0011 => entries[PACKED] = value,
                0x6000_0012 => entries[PACKEDSZ] = value,
                0x6000_000f => entries[REL] = value,
                _ => {}
            }
        }
        if entries[REL] != 0 {
            return no("its relocations have no addends (DT_REL)");
        }
        let table = |at: usize, size: u64, align: u64| -> Read<&'a [u8]> {
            if size == 0 {
                return Ok(&[]);
            }
            image
                .part(entries[at].saturating_add(headers.shift), size, align)
                .map(|p| bytes(file, p))
                .ok_or_else(|| "a table is out of bounds".to_owned())
        };
        let strings = table(STRTAB, entries[STRSZ], 1)?;
        if !strings_end(strings) {
            return no("its names don't end");
        }
        let (rela, plt) = (table(RELA, entries[RELASZ], 8)?, table(JMPREL, entries[PLTRELSZ], 8)?);
        let relr = table(RELR, entries[RELRSZ], 8)?;
        let packed = table(PACKED, entries[PACKEDSZ], 1)?;
        // Neither table says how long it is.
        let from = |at: u64| if at == 0 { None } else { image.rest(at.saturating_add(headers.shift), 4).map(|p| bytes(file, p)) };
        let count = from(entries[HASH]).and_then(hash_symbols).or_else(|| from(gnu).and_then(gnu_symbols)).unwrap_or(0);
        let symbols = if count == 0 { None } else { table(SYMTAB, u64::from(count) * 24, 8).ok() };
        let Some(symbols) = symbols else { return no("its symbols can't be counted") };
        Ok(Tables {
            needed,
            soname,
            global,
            symbolic,
            strings,
            symbols: Symbols { table: symbols, count },
            relr,
            packed,
            rela,
            plt,
            first: entries[INIT_ONE],
            init: (entries[INIT], entries[INITSZ]),
        })
    }

    /// The string at `n`, without its end.
    pub fn name(&self, n: u32) -> Option<&'a std::ffi::CStr> {
        std::ffi::CStr::from_bytes_until_nul(self.strings.get(n as usize..)?).ok()
    }
}

// The dynamic section's tags.
const PLTRELSZ: usize = 2;
const HASH: usize = 4;
const STRTAB: usize = 5;
const SYMTAB: usize = 6;
const RELA: usize = 7;
const RELASZ: usize = 8;
const STRSZ: usize = 10;
const INIT_ONE: usize = 12;
const REL: usize = 17;
const JMPREL: usize = 23;
const INIT: usize = 25;
const INITSZ: usize = 27;
const RELRSZ: usize = 35;
const RELR: usize = 36;
// Of no tag below 40.
const PACKED: usize = 38;
const PACKEDSZ: usize = 39;

impl Symbols<'_> {
    pub fn get(&self, n: u32) -> Option<Symbol> {
        let at = u64::from(n) * 24;
        let (name, rest) = (u32_at(self.table, at)?, u32_at(self.table, at + 4)?);
        let (value, size) = (u64_at(self.table, at + 8)?, u64_at(self.table, at + 16)?);
        let place = match rest >> 16 {
            0 => Place::Absent,
            0xfff1 => Place::Absolute,
            _ => Place::Here,
        };
        let local = rest >> 4 & 15 == 0;
        // STV_INTERNAL and STV_HIDDEN are its own, and so are the sections past SHN_LORESERVE.
        let shared = !local && !matches!(rest >> 8 & 3, 1 | 2) && (1..0xff00).contains(&(rest >> 16));
        Some(Symbol { name, kind: (rest & 15) as u8, weak: rest >> 4 & 15 == 2, local, shared, place, value, size })
    }

    /// All but the first, which stands for none.
    pub fn each(&self) -> impl Iterator<Item = Symbol> + '_ {
        (1..self.count).map_while(|n| self.get(n))
    }
}

/// The entries of a table of relocations with addends, of an x86-64 library when `x86` says so.
pub fn relocations(table: &[u8], x86: bool) -> impl Iterator<Item = Relocation> + '_ {
    (0..table.len() as u64 / 24).map_while(move |i| {
        let (at, info, addend) = (u64_at(table, 24 * i)?, u64_at(table, 24 * i + 8)?, u64_at(table, 24 * i + 16)?);
        Some(relocation(at, info, addend, x86))
    })
}

fn relocation(at: u64, info: u64, addend: u64, x86: bool) -> Relocation {
    let target = if x86 {
        let symbol = info_symbol(info);
        match kind(info_type(info)) {
            Some(RelocKind::Relative) => Target::Image,
            Some(RelocKind::Abs64 | RelocKind::GlobDat | RelocKind::JumpSlot) => Target::Symbol(symbol),
            Some(RelocKind::DtpMod64) => Target::Module(symbol),
            Some(RelocKind::DtpOff64) => Target::Offset(symbol),
            Some(RelocKind::Irelative) => Target::Chosen,
            // By its number: `R_X86_64_NONE`, `PC32` and `TPOFF64` among them, and any that bionic has no use for.
            _ => Target::Unknown(info_type(info)),
        }
    } else {
        match info as u32 {
            1027 => Target::Image,
            1025 | 1026 | 257 => Target::Symbol((info >> 32) as u32),
            1031 => Target::Variable((info >> 32) as u32),
            other => Target::Unknown(other),
        }
    };
    Relocation { at, addend, target }
}

/// What a relocation type that is refused is, for the message: its number, and its name when it has one that the
/// library's reader knows.
pub fn refused(n: u32, x86: bool) -> String {
    let name = match (x86, n) {
        (true, 0) => "R_X86_64_NONE",
        (true, 2) => "R_X86_64_PC32, a 32-bit distance, which a library built to be placed anywhere has no use for",
        (true, 18) => {
            "R_X86_64_TPOFF64: a thread-local variable at a fixed distance below the thread pointer, which glibc's threads have no room for"
        }
        (true, 36) => "R_X86_64_TLSDESC, which bionic has for arm64 and riscv64 only",
        _ => "",
    };
    if name.is_empty() { format!("relocation type {n}") } else { format!("relocation type {n} ({name})") }
}

/// The relocations of Android's packed table, of which an image has room for `most`. The last is an error when the
/// table isn't whole.
pub fn unpacked(table: &[u8], most: u64, x86: bool) -> impl Iterator<Item = Read<Relocation>> + '_ {
    let mut walk = if table.is_empty() { None } else { Some(PackedWalk::start(table, most)) };
    std::iter::from_fn(move || {
        let broken = || Some(no("its packed relocations are broken"));
        let Some(w) = walk.as_mut()?.as_mut() else {
            walk = None;
            return broken();
        };
        if w.left() == 0 {
            return None;
        }
        match w.next(table) {
            Some(r) => Some(Ok(relocation(r.at, r.info, r.addend, x86))),
            None => {
                walk = None;
                broken()
            }
        }
    })
}
