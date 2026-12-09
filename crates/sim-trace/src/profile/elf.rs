//! A native library's functions from its ELF symbol tables (`.symtab`, and `.dynsym` where it is
//! stripped), and where its file offsets load: what a sampled PC in one of its mappings is.
//!
//! 64-bit little-endian ELF only (arm64's). Every offset and count is checked against the file;
//! a malformed file is an error, never a panic. Android's system libraries keep most local
//! symbols in an xz-compressed `.gnu_debugdata` (MiniDebugInfo), which this doesn't read: their
//! exported functions still name, and a PC in a local function names only the library.

use std::sync::Arc;

const PT_LOAD: u32 = 1;
const SHT_SYMTAB: u32 = 2;
const SHT_DYNSYM: u32 = 11;
const STT_FUNC: u8 = 2;
const STT_GNU_IFUNC: u8 = 10;
const SHN_UNDEF: u16 = 0;
const SYM_SIZE: usize = 24;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Func {
    addr: u64,
    /// 0 when the table doesn't say: then it runs to the next function.
    size: u64,
    name: Arc<str>,
}

/// A `PT_LOAD` segment: `filesz` bytes at file `offset` load at `vaddr`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Load {
    offset: u64,
    vaddr: u64,
    filesz: u64,
}

/// One ELF file's functions and load segments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ElfSymbols {
    funcs: Vec<Func>,
    loads: Vec<Load>,
}

fn u16_at(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(off..off.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off.checked_add(4)?)?.try_into().ok()?))
}

fn u64_at(b: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(off..off.checked_add(8)?)?.try_into().ok()?))
}

/// `len` bytes at `off`, both from the file's own headers.
fn slice(b: &[u8], off: u64, len: u64) -> Option<&[u8]> {
    let off = usize::try_from(off).ok()?;
    b.get(off..off.checked_add(usize::try_from(len).ok()?)?)
}

/// The NUL-terminated string at `off` in a string table.
fn c_str(table: &[u8], off: u32) -> Option<&str> {
    let rest = table.get(off as usize..)?;
    let end = rest.iter().position(|&c| c == 0)?;
    std::str::from_utf8(&rest[..end]).ok()
}

struct Section {
    kind: u32,
    offset: u64,
    size: u64,
    link: u32,
}

impl ElfSymbols {
    /// Reads `bytes`, a whole ELF file.
    pub fn parse(bytes: &[u8]) -> Result<ElfSymbols, String> {
        if bytes.get(..4) != Some(b"\x7fELF") {
            return Err("not an ELF file".into());
        }
        if bytes.get(4) != Some(&2) || bytes.get(5) != Some(&1) {
            return Err("not a 64-bit little-endian ELF file".into());
        }
        let short = || "the ELF header is cut short".to_string();
        let (phoff, shoff) = (u64_at(bytes, 0x20).ok_or_else(short)?, u64_at(bytes, 0x28).ok_or_else(short)?);
        let (phentsize, phnum) = (u16_at(bytes, 0x36).ok_or_else(short)?, u16_at(bytes, 0x38).ok_or_else(short)?);
        let (shentsize, shnum) = (u16_at(bytes, 0x3a).ok_or_else(short)?, u16_at(bytes, 0x3c).ok_or_else(short)?);

        let mut loads = Vec::new();
        for i in 0..u64::from(phnum) {
            let ph = slice(bytes, phoff.saturating_add(i * u64::from(phentsize)), 56).ok_or("a program header is outside the file")?;
            if u32_at(ph, 0) == Some(PT_LOAD) {
                let (Some(offset), Some(vaddr), Some(filesz)) = (u64_at(ph, 8), u64_at(ph, 16), u64_at(ph, 32)) else { continue };
                loads.push(Load { offset, vaddr, filesz });
            }
        }

        let mut sections = Vec::new();
        for i in 0..u64::from(shnum) {
            let sh = slice(bytes, shoff.saturating_add(i * u64::from(shentsize)), 64).ok_or("a section header is outside the file")?;
            let (Some(kind), Some(offset), Some(size), Some(link)) = (u32_at(sh, 4), u64_at(sh, 24), u64_at(sh, 32), u32_at(sh, 40)) else {
                continue;
            };
            sections.push(Section { kind, offset, size, link });
        }

        let mut funcs = Vec::new();
        // `.symtab` first: where both name an address, its name wins.
        for kind in [SHT_SYMTAB, SHT_DYNSYM] {
            for table in sections.iter().filter(|s| s.kind == kind) {
                let syms = slice(bytes, table.offset, table.size).ok_or("a symbol table is outside the file")?;
                let strtab = sections.get(table.link as usize).ok_or("a symbol table's string table is missing")?;
                let strings = slice(bytes, strtab.offset, strtab.size).ok_or("a string table is outside the file")?;
                for sym in syms.as_chunks::<SYM_SIZE>().0 {
                    let (Some(name), Some(&info), Some(shndx), Some(addr), Some(size)) =
                        (u32_at(sym, 0), sym.get(4), u16_at(sym, 6), u64_at(sym, 8), u64_at(sym, 16))
                    else {
                        continue;
                    };
                    if !matches!(info & 0xf, STT_FUNC | STT_GNU_IFUNC) || shndx == SHN_UNDEF || addr == 0 {
                        continue;
                    }
                    let Some(name) = c_str(strings, name).filter(|n| !n.is_empty()) else { continue };
                    funcs.push(Func { addr, size, name: Arc::from(name) });
                }
            }
        }
        // Stable: the first table's entry stays first among those at one address, and keeps its
        // name; an unsized one takes the size of a sized alias there.
        funcs.sort_by_key(|f| f.addr);
        funcs.dedup_by(|later, kept| {
            let same = later.addr == kept.addr;
            if same && kept.size == 0 {
                kept.size = later.size;
            }
            same
        });
        Ok(ElfSymbols { funcs, loads })
    }

    /// The virtual address (as the symbols count them) that file offset `offset` loads at.
    pub fn vaddr_of_offset(&self, offset: u64) -> Option<u64> {
        let load = self.loads.iter().find(|l| offset >= l.offset && offset - l.offset < l.filesz)?;
        Some(load.vaddr + (offset - load.offset))
    }

    /// The function covering virtual address `vaddr`, and its start.
    pub fn lookup(&self, vaddr: u64) -> Option<(&Arc<str>, u64)> {
        let i = self.funcs.partition_point(|f| f.addr <= vaddr).checked_sub(1)?;
        let f = &self.funcs[i];
        let end = if f.size > 0 { f.addr.saturating_add(f.size) } else { self.funcs.get(i + 1).map_or(f.addr, |n| n.addr) };
        (vaddr < end).then_some((&f.name, f.addr))
    }

    pub fn len(&self) -> usize {
        self.funcs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.funcs.is_empty()
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! A small ELF file built field by field: what the symbol tests read.

    /// `(name, value, size, info)` symbols, in `.symtab` and `.dynsym`; one `PT_LOAD` per
    /// `(offset, vaddr, filesz)`.
    pub fn elf(symtab: &[(&str, u64, u64, u8)], dynsym: &[(&str, u64, u64, u8)], loads: &[(u64, u64, u64)]) -> Vec<u8> {
        fn table(syms: &[(&str, u64, u64, u8)]) -> (Vec<u8>, Vec<u8>) {
            let (mut sym, mut str) = (vec![0u8; 24], vec![0u8]);
            for &(name, value, size, info) in syms {
                sym.extend_from_slice(&(str.len() as u32).to_le_bytes());
                sym.push(info);
                sym.push(0);
                sym.extend_from_slice(&1u16.to_le_bytes());
                sym.extend_from_slice(&value.to_le_bytes());
                sym.extend_from_slice(&size.to_le_bytes());
                str.extend_from_slice(name.as_bytes());
                str.push(0);
            }
            (sym, str)
        }
        let (symtab, strtab) = table(symtab);
        let (dynsym, dynstr) = table(dynsym);
        // Header, program headers, then each table's bytes, then the section headers.
        let phoff = 64u64;
        let mut body = Vec::new();
        let data_start = phoff + 56 * loads.len() as u64;
        let mut place = |bytes: &[u8]| {
            let off = data_start + body.len() as u64;
            body.extend_from_slice(bytes);
            (off, bytes.len() as u64)
        };
        let (symtab, strtab, dynsym, dynstr) = (place(&symtab), place(&strtab), place(&dynsym), place(&dynstr));
        let shoff = data_start + body.len() as u64;
        // Sections: null, .symtab (link 2), .strtab, .dynsym (link 4), .dynstr.
        let sections = [(0u32, (0, 0), 0u32), (2, symtab, 2), (3, strtab, 0), (11, dynsym, 4), (3, dynstr, 0)];

        let mut out = vec![0u8; 64];
        out[..4].copy_from_slice(b"\x7fELF");
        out[4] = 2;
        out[5] = 1;
        out[6] = 1;
        out[0x12..0x14].copy_from_slice(&183u16.to_le_bytes());
        out[0x20..0x28].copy_from_slice(&phoff.to_le_bytes());
        out[0x28..0x30].copy_from_slice(&shoff.to_le_bytes());
        out[0x34..0x36].copy_from_slice(&64u16.to_le_bytes());
        out[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
        out[0x38..0x3a].copy_from_slice(&(loads.len() as u16).to_le_bytes());
        out[0x3a..0x3c].copy_from_slice(&64u16.to_le_bytes());
        out[0x3c..0x3e].copy_from_slice(&(sections.len() as u16).to_le_bytes());
        for &(offset, vaddr, filesz) in loads {
            let mut ph = vec![0u8; 56];
            ph[..4].copy_from_slice(&1u32.to_le_bytes());
            ph[4..8].copy_from_slice(&5u32.to_le_bytes());
            ph[8..16].copy_from_slice(&offset.to_le_bytes());
            ph[16..24].copy_from_slice(&vaddr.to_le_bytes());
            ph[32..40].copy_from_slice(&filesz.to_le_bytes());
            ph[40..48].copy_from_slice(&filesz.to_le_bytes());
            out.extend_from_slice(&ph);
        }
        out.extend_from_slice(&body);
        for (kind, (offset, size), link) in sections {
            let mut sh = vec![0u8; 64];
            sh[4..8].copy_from_slice(&kind.to_le_bytes());
            sh[24..32].copy_from_slice(&offset.to_le_bytes());
            sh[32..40].copy_from_slice(&size.to_le_bytes());
            sh[40..44].copy_from_slice(&link.to_le_bytes());
            sh[56..64].copy_from_slice(&if kind == 2 || kind == 11 { 24u64 } else { 0 }.to_le_bytes());
            out.extend_from_slice(&sh);
        }
        out
    }

    /// `STT_FUNC` with global binding.
    pub const FUNC: u8 = 0x12;
    /// `STT_OBJECT` with global binding.
    pub const OBJECT: u8 = 0x11;
}

#[cfg(test)]
mod tests {
    use super::testing::{FUNC, OBJECT, elf};
    use super::*;

    fn name(e: &ElfSymbols, vaddr: u64) -> Option<String> {
        e.lookup(vaddr).map(|(n, _)| n.to_string())
    }

    #[test]
    fn functions_come_from_both_tables_and_the_symtab_names_an_address_first() {
        let file = elf(
            &[("spin_hot", 0x1000, 0x40, FUNC), ("local_helper", 0x1100, 0, 0x02), ("table", 0x3000, 0x100, OBJECT)],
            &[("exported_alias", 0x1000, 0x40, FUNC), ("Java_App_work", 0x1200, 0x80, FUNC)],
            &[(0, 0, 0x2000)],
        );
        let e = ElfSymbols::parse(&file).expect("parse");
        assert_eq!(e.len(), 3, "objects are not functions; one name per address");
        assert_eq!(name(&e, 0x1000), Some("spin_hot".into()));
        assert_eq!(name(&e, 0x103c), Some("spin_hot".into()));
        assert_eq!(name(&e, 0x1040), None, "past a sized function and before the next");
        // An unsized function runs to the next one.
        assert_eq!(name(&e, 0x11fc), Some("local_helper".into()));
        assert_eq!(e.lookup(0x1250).map(|(n, start)| (n.to_string(), start)), Some(("Java_App_work".into(), 0x1200)));
        assert_eq!(name(&e, 0x3010), None);
    }

    #[test]
    fn an_unsized_symtab_name_takes_the_size_of_a_sized_alias() {
        let file =
            elf(&[("local_name", 0x1000, 0, FUNC)], &[("exported", 0x1000, 0x40, FUNC), ("next", 0x2000, 4, FUNC)], &[(0, 0, 0x3000)]);
        let e = ElfSymbols::parse(&file).expect("parse");
        assert_eq!(name(&e, 0x1010), Some("local_name".into()), "the .symtab name stays");
        assert_eq!(name(&e, 0x1040), None, "and it ends where the sized alias does, not at the next function");
    }

    #[test]
    fn a_file_offset_maps_through_the_load_segment_holding_it() {
        let file = elf(&[], &[], &[(0, 0, 0x1000), (0x1000, 0x11000, 0x3000)]);
        let e = ElfSymbols::parse(&file).expect("parse");
        assert_eq!(e.vaddr_of_offset(0x800), Some(0x800));
        assert_eq!(e.vaddr_of_offset(0x1234), Some(0x11234));
        assert_eq!(e.vaddr_of_offset(0x4000), None);
    }

    #[test]
    fn malformed_files_are_errors_not_panics() {
        assert!(ElfSymbols::parse(b"").is_err());
        assert!(ElfSymbols::parse(b"\x7fELF\x01\x01").expect_err("32-bit").contains("64-bit"));
        let file = elf(&[("f", 0x1000, 4, FUNC)], &[], &[(0, 0, 0x2000)]);
        // Every cut of a good file either parses or fails cleanly.
        for len in 0..file.len() {
            let _ = ElfSymbols::parse(&file[..len]);
        }
        // Headers pointing past the end.
        let mut bad = file.clone();
        bad[0x28..0x30].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(ElfSymbols::parse(&bad).is_err());
        let mut bad = file;
        bad[0x20..0x28].copy_from_slice(&(u64::MAX - 10).to_le_bytes());
        assert!(ElfSymbols::parse(&bad).is_err());
    }
}
