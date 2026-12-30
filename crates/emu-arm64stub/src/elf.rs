//! The stub's own ELF file, written here so that no build step or second binary is needed, and reading a static arm64
//! program. `exec`ing a file of its own gives a stub an empty address space and its own pointer authentication keys.

const PAGE_MAX: u64 = 0x1_0000;
const EM_AARCH64: u16 = 183;
const PT_LOAD: u32 = 1;
const PT_PHDR: u32 = 6;
const PT_GNU_STACK: u32 = 0x6474_e551;

/// An executable whose only memory is `code` at `base`, read and execute, entered at its first byte.
pub fn stub_file(code: &[u8], base: u64) -> Vec<u8> {
    let mut f = Vec::with_capacity(PAGE_MAX as usize + code.len());
    f.extend_from_slice(b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0");
    f.extend_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    f.extend_from_slice(&EM_AARCH64.to_le_bytes());
    f.extend_from_slice(&1u32.to_le_bytes());
    for v in [base, 64, 0] {
        f.extend_from_slice(&v.to_le_bytes()); // entry, program headers, section headers
    }
    f.extend_from_slice(&0u32.to_le_bytes());
    for v in [64u16, 56, 2, 64, 0, 0] {
        f.extend_from_slice(&v.to_le_bytes());
    }
    let len = code.len() as u64;
    for (kind, flags, offset, addr, size, align) in [(PT_LOAD, 5u32, PAGE_MAX, base, len, PAGE_MAX), (PT_GNU_STACK, 6, 0, 0, 0, 16)] {
        f.extend_from_slice(&kind.to_le_bytes());
        f.extend_from_slice(&flags.to_le_bytes());
        for v in [offset, addr, addr, size, size, align] {
            f.extend_from_slice(&v.to_le_bytes());
        }
    }
    f.resize(PAGE_MAX as usize, 0);
    f.extend_from_slice(code);
    f
}

#[derive(Debug, PartialEq, Eq)]
pub struct Segment<'a> {
    pub addr: u64,
    pub size: u64,
    /// `PROT_*` bits.
    pub prot: u64,
    pub data: &'a [u8],
}

#[derive(Debug)]
pub struct Program<'a> {
    pub entry: u64,
    /// Where the program headers are once loaded, and how many there are (`AT_PHDR`, `AT_PHNUM`).
    pub headers: (u64, u64),
    pub segments: Vec<Segment<'a>>,
}

fn word(f: &[u8], at: usize, len: usize) -> Option<u64> {
    let mut b = [0u8; 8];
    b[..len].copy_from_slice(f.get(at..at.checked_add(len)?)?);
    Some(u64::from_le_bytes(b))
}

/// A statically linked, fixed address arm64 executable. `None` for anything else or a damaged file.
pub fn program(f: &[u8]) -> Option<Program<'_>> {
    if f.get(..6)? != b"\x7fELF\x02\x01" || word(f, 16, 2)? != 2 || word(f, 18, 2)? != u64::from(EM_AARCH64) {
        return None;
    }
    let (entry, table, count) = (word(f, 24, 8)?, usize::try_from(word(f, 32, 8)?).ok()?, word(f, 56, 2)?);
    let mut segments = Vec::new();
    let mut headers = 0;
    for i in 0..count as usize {
        let at = table.checked_add(i * 56)?;
        let kind = word(f, at, 4)? as u32;
        let flags = word(f, at + 4, 4)?;
        let offset = word(f, at + 8, 8)?;
        let addr = word(f, at + 16, 8)?;
        let (file_size, size) = (word(f, at + 32, 8)?, word(f, at + 40, 8)?);
        if kind == PT_PHDR {
            headers = addr;
        }
        if kind != PT_LOAD {
            continue;
        }
        if file_size > size || addr.checked_add(size)? > 1 << 47 {
            return None;
        }
        let end = usize::try_from(offset.checked_add(file_size)?).ok()?;
        let data = f.get(usize::try_from(offset).ok()?..end)?;
        if offset <= table as u64 && (table as u64) < offset + file_size && headers == 0 {
            headers = addr + (table as u64 - offset);
        }
        let prot = ((flags >> 2) & 1) | (flags & 2) | ((flags & 1) << 2);
        segments.push(Segment { addr, size, prot, data });
    }
    (!segments.is_empty()).then_some(Program { entry, headers: (headers, count), segments })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stub_file_reads_back() {
        let code = [1u8, 2, 3, 4];
        let f = stub_file(&code, 1 << 40);
        let p = program(&f).expect("an executable");
        assert_eq!(p.entry, 1 << 40);
        assert_eq!(p.segments, [Segment { addr: 1 << 40, size: 4, prot: 5, data: &code }]);
    }

    #[test]
    fn damaged_files_are_refused() {
        let f = stub_file(&[0; 8], 0x40_0000);
        for len in 0..200 {
            assert!(program(&f[..len]).is_none(), "{len} bytes");
        }
        let mut g = f.clone();
        g[64 + 32..64 + 40].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(program(&g).is_none());
    }
}
