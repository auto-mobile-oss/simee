//! Just enough PE (Windows DLLs) to list a library's load-time dependencies, the import table's
//! DLL names, so the renderer's bundled libraries can be preloaded in dependency order like
//! `elf.rs` and `macho.rs` do. Delay-load imports are not listed: the loader resolves those when
//! first called, not at load. Nothing here trusts the file: every offset is checked, counts are
//! capped, and malformed input is `None`, never a panic.
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const MZ: &[u8; 2] = b"MZ";
const PE_SIGNATURE: &[u8; 4] = b"PE\0\0";
const OPT_MAGIC_PE32: u16 = 0x10b;
const OPT_MAGIC_PE32_PLUS: u16 = 0x20b;
/// Index of the import table in the optional header's data directories.
const DIR_IMPORT: usize = 1;
const SECTION_HEADER: usize = 40;
const IMPORT_DESCRIPTOR: usize = 20;
/// The most sections, imports and bytes of a DLL name read; real libraries have a few dozen of
/// each (the loader itself allows 96 sections and 255-byte names).
const MAX_SECTIONS: usize = 96;
const MAX_IMPORTS: usize = 4096;
const MAX_NAME: usize = 256;

fn u16_at(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(off..off.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off.checked_add(4)?)?.try_into().ok()?))
}

/// Reads `len` bytes at `off`.
fn read_at(f: &mut (impl Read + Seek), off: u64, len: usize) -> Option<Vec<u8>> {
    f.seek(SeekFrom::Start(off)).ok()?;
    let mut buf = vec![0; len];
    f.read_exact(&mut buf).ok()?;
    Some(buf)
}

/// Up to `MAX_NAME` bytes at `off`, cut at the first NUL (which must be there).
fn cstr_at(f: &mut (impl Read + Seek), off: u64) -> Option<String> {
    f.seek(SeekFrom::Start(off)).ok()?;
    let mut buf = Vec::new();
    f.take(MAX_NAME as u64).read_to_end(&mut buf).ok()?;
    let end = buf.iter().position(|&b| b == 0)?;
    String::from_utf8(buf[..end].to_vec()).ok()
}

struct Section {
    virtual_address: u32,
    virtual_size: u32,
    raw_size: u32,
    raw_offset: u32,
}

impl Section {
    /// The file offset of `rva`, when this section's raw data holds it.
    fn file_offset(&self, rva: u32) -> Option<u64> {
        let into = rva.checked_sub(self.virtual_address)?;
        let extent = self.virtual_size.max(self.raw_size);
        (into < extent && into < self.raw_size).then(|| u64::from(self.raw_offset) + u64::from(into))
    }
}

/// The DLL names in the import table of a PE32 or PE32+ file, in table order; `None` if it isn't
/// one or is malformed. A file without an import table imports nothing (`Some(vec![])`).
pub fn parse_imports(f: &mut (impl Read + Seek)) -> Option<Vec<String>> {
    let dos = read_at(f, 0, 64)?;
    if dos[..2] != *MZ {
        return None;
    }
    let pe = u64::from(u32_at(&dos, 0x3c)?);
    // Signature, COFF header (20 bytes), then the optional header's fixed part.
    let head = read_at(f, pe, 4 + 20 + 112)?;
    if head[..4] != *PE_SIGNATURE {
        return None;
    }
    let sections_n = usize::from(u16_at(&head, 4 + 2)?);
    let opt_size = usize::from(u16_at(&head, 4 + 16)?);
    if sections_n > MAX_SECTIONS {
        return None;
    }
    let opt = 4 + 20;
    // The data directories follow the fixed fields: 96 bytes (PE32) or 112 (PE32+) in.
    let (dirs_at, count_at) = match u16_at(&head, opt)? {
        OPT_MAGIC_PE32 => (opt + 96, opt + 92),
        OPT_MAGIC_PE32_PLUS => (opt + 112, opt + 108),
        _ => return None,
    };
    // The optional header whole, for the directories' count and entries.
    let opt_bytes = read_at(f, pe + opt as u64, opt_size)?;
    let (dirs_at, count_at) = (dirs_at - opt, count_at - opt);
    let dir_count = usize::try_from(u32_at(&opt_bytes, count_at)?).ok()?;
    if dir_count <= DIR_IMPORT {
        return Some(Vec::new());
    }
    let entry = dirs_at + DIR_IMPORT * 8;
    let (import_rva, import_size) = (u32_at(&opt_bytes, entry)?, u32_at(&opt_bytes, entry + 4)?);
    if import_rva == 0 || import_size == 0 {
        return Some(Vec::new());
    }
    let table = read_at(f, pe + (opt + opt_size) as u64, sections_n * SECTION_HEADER)?;
    let sections: Vec<Section> = (0..sections_n)
        .map(|i| {
            let e = i * SECTION_HEADER;
            Some(Section {
                virtual_size: u32_at(&table, e + 8)?,
                virtual_address: u32_at(&table, e + 12)?,
                raw_size: u32_at(&table, e + 16)?,
                raw_offset: u32_at(&table, e + 20)?,
            })
        })
        .collect::<Option<_>>()?;
    let to_file = |rva: u32| sections.iter().find_map(|s| s.file_offset(rva));
    let mut names = Vec::new();
    for i in 0..MAX_IMPORTS {
        let at = to_file(import_rva.checked_add(u32::try_from(i * IMPORT_DESCRIPTOR).ok()?)?)?;
        let d = read_at(f, at, IMPORT_DESCRIPTOR)?;
        // The table ends with an all-zero descriptor.
        if d.iter().all(|&b| b == 0) {
            return Some(names);
        }
        names.push(cstr_at(f, to_file(u32_at(&d, 12)?)?)?);
    }
    None
}

/// The imported DLL names of the library at `path`.
pub fn imports(path: &Path) -> std::io::Result<Vec<String>> {
    let mut f = std::fs::File::open(path)?;
    parse_imports(&mut f).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{}: not a PE file", path.display())))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    /// A minimal PE32+ (or PE32) DLL importing `deps`: one `.idata` section holding the
    /// descriptors and names, at a virtual address that is not its file offset.
    pub fn fake_dll_with(deps: &[&str], pe32_plus: bool) -> Vec<u8> {
        const VA: u32 = 0x2000;
        const RAW: u32 = 0x400;
        let (opt_size, magic, dirs_at) = if pe32_plus { (240usize, OPT_MAGIC_PE32_PLUS, 112usize) } else { (224, OPT_MAGIC_PE32, 96) };
        let desc_len = (deps.len() + 1) * IMPORT_DESCRIPTOR;
        let mut idata = vec![0u8; desc_len];
        for (i, d) in deps.iter().enumerate() {
            let name_rva = VA + idata.len() as u32;
            idata[i * IMPORT_DESCRIPTOR + 12..i * IMPORT_DESCRIPTOR + 16].copy_from_slice(&name_rva.to_le_bytes());
            idata.extend_from_slice(d.as_bytes());
            idata.push(0);
        }
        let mut f = vec![0u8; RAW as usize];
        f[..2].copy_from_slice(MZ);
        f[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        f[0x80..0x84].copy_from_slice(PE_SIGNATURE);
        f[0x84 + 2..0x84 + 4].copy_from_slice(&1u16.to_le_bytes());
        f[0x84 + 16..0x84 + 18].copy_from_slice(&(opt_size as u16).to_le_bytes());
        let opt = 0x98;
        f[opt..opt + 2].copy_from_slice(&magic.to_le_bytes());
        f[opt + dirs_at - 4..opt + dirs_at].copy_from_slice(&16u32.to_le_bytes());
        let import = opt + dirs_at + DIR_IMPORT * 8;
        f[import..import + 4].copy_from_slice(&VA.to_le_bytes());
        f[import + 4..import + 8].copy_from_slice(&(desc_len as u32).to_le_bytes());
        let sec = opt + opt_size;
        f[sec..sec + 6].copy_from_slice(b".idata");
        f[sec + 8..sec + 12].copy_from_slice(&(idata.len() as u32).to_le_bytes());
        f[sec + 12..sec + 16].copy_from_slice(&VA.to_le_bytes());
        f[sec + 16..sec + 20].copy_from_slice(&(idata.len() as u32).to_le_bytes());
        f[sec + 20..sec + 24].copy_from_slice(&RAW.to_le_bytes());
        f.extend_from_slice(&idata);
        f
    }

    pub fn fake_dll(deps: &[&str]) -> Vec<u8> {
        fake_dll_with(deps, true)
    }

    fn parse(bytes: Vec<u8>) -> Option<Vec<String>> {
        parse_imports(&mut Cursor::new(bytes))
    }

    #[test]
    fn imports_come_from_the_import_table_in_order() {
        let names = ["KERNEL32.dll", "libGLESv2.dll", "vulkan-1.dll"];
        assert_eq!(parse(fake_dll(&names)).expect("pe32+"), names);
        assert_eq!(parse(fake_dll_with(&names, false)).expect("pe32"), names);
        assert_eq!(parse(fake_dll(&[])).expect("none"), Vec::<String>::new());
    }

    #[test]
    fn a_file_without_an_import_directory_imports_nothing() {
        let mut dll = fake_dll(&["a.dll"]);
        let import = 0x98 + 112 + DIR_IMPORT * 8;
        dll[import..import + 8].fill(0);
        assert_eq!(parse(dll).expect("parse"), Vec::<String>::new());
    }

    #[test]
    fn not_a_pe_is_none() {
        assert!(parse(b"\x7fELF not a pe file, but long enough to have a header.....................".to_vec()).is_none());
        assert!(parse(Vec::new()).is_none());
        let mut bad_magic = fake_dll(&["a.dll"]);
        bad_magic[0x98] = 0;
        assert!(parse(bad_magic).is_none(), "optional header magic");
        let mut bad_sig = fake_dll(&["a.dll"]);
        bad_sig[0x80] = b'X';
        assert!(parse(bad_sig).is_none(), "PE signature");
    }

    #[test]
    fn a_name_without_its_nul_or_an_unmapped_rva_is_none() {
        let dll = fake_dll(&["liba.dll"]);
        assert!(parse(dll[..dll.len() - 1].to_vec()).is_none(), "NUL cut off");
        let mut wild = fake_dll(&["liba.dll"]);
        let name_rva = 0x400 + 12;
        wild[name_rva..name_rva + 4].copy_from_slice(&0xffff_fff0u32.to_le_bytes());
        assert!(parse(wild).is_none(), "name RVA in no section");
    }

    #[test]
    fn an_import_table_that_never_ends_is_none() {
        let mut dll = fake_dll(&["a.dll"]);
        // Make the terminator a copy of the first descriptor, then point the table at itself so
        // it can't run out within MAX_IMPORTS entries.
        let (first, second) = (0x400, 0x400 + IMPORT_DESCRIPTOR);
        let d = dll[first..second].to_vec();
        dll[second..second + IMPORT_DESCRIPTOR].copy_from_slice(&d);
        let sec = 0x98 + 240;
        let size = (MAX_IMPORTS as u32 * IMPORT_DESCRIPTOR as u32 + 64).to_le_bytes();
        dll[sec + 8..sec + 12].copy_from_slice(&size);
        dll[sec + 16..sec + 20].copy_from_slice(&size);
        dll.resize(0x400 + MAX_IMPORTS * IMPORT_DESCRIPTOR + 64, 0);
        for i in 0..MAX_IMPORTS {
            let at = 0x400 + i * IMPORT_DESCRIPTOR;
            dll[at..at + IMPORT_DESCRIPTOR].copy_from_slice(&d);
        }
        assert!(parse(dll).is_none());
    }

    #[test]
    fn counts_beyond_the_caps_are_refused() {
        let mut many = fake_dll(&["a.dll"]);
        many[0x84 + 2..0x84 + 4].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(parse(many).is_none(), "section count");
        let mut huge_opt = fake_dll(&["a.dll"]);
        huge_opt[0x84 + 16..0x84 + 18].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(parse(huge_opt).is_none(), "optional header past the end");
    }

    /// Every prefix of a valid file parses to the names or to `None`, and so does the file with
    /// any one byte replaced: never a panic, never an out-of-bounds read.
    #[test]
    fn truncation_and_byte_flips_never_panic() {
        let valid = fake_dll(&["KERNEL32.dll", "libEGL.dll"]);
        for len in 0..valid.len() {
            let _ = parse(valid[..len].to_vec());
        }
        for at in 0..valid.len() {
            for v in [0u8, 1, 0x7f, 0x80, 0xff] {
                let mut b = valid.clone();
                b[at] = v;
                let _ = parse(b);
            }
        }
    }

    /// A xorshift generator drives whole-file garbage and garbled headers.
    #[test]
    fn random_bytes_never_panic() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let valid = fake_dll(&["a.dll", "b.dll"]);
        for _ in 0..2000 {
            let mut b = valid.clone();
            for _ in 0..1 + next() % 8 {
                let at = (next() % b.len() as u64) as usize;
                b[at] = next() as u8;
            }
            let _ = parse(b);
            let junk: Vec<u8> = (0..next() % 600).map(|_| next() as u8).collect();
            let mut with_mz = b"MZ".to_vec();
            with_mz.extend(junk);
            let _ = parse(with_mz);
        }
    }

    #[test]
    fn a_file_on_disk_is_read_through_its_path() {
        let dir = std::env::temp_dir().join(format!("simee-pe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("libgfxstream_backend.dll");
        std::fs::write(&path, fake_dll(&["libcommon.dll"])).expect("write");
        assert_eq!(imports(&path).expect("imports"), ["libcommon.dll"]);
        std::fs::write(&path, b"not a dll").expect("write");
        assert_eq!(imports(&path).expect_err("garbage").kind(), std::io::ErrorKind::InvalidData);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
