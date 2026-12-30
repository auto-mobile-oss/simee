//! The 64-bit Linux boot protocol (Documentation/arch/x86/boot.rst), the part a VMM does in place
//! of a boot loader: read the kernel's setup header, say where the kernel, initrd, command line
//! and ACPI tables go, describe RAM in an e820 map, fill the zero page (`struct boot_params`),
//! lay out the GDT and identity-mapped page tables the kernel is entered with, and name the CPU
//! state it starts in.
//!
//! The kernel is entered at `load address + 0x200` (`startup_64`) in long mode with paging on,
//! interrupts off, `rsi` pointing at the zero page and `__BOOT_CS` (0x10) and `__BOOT_DS` (0x18)
//! loaded. Nothing here touches a hypervisor: [`LongModeState`] is plain data each backend writes
//! into its vCPU (WHPX register values, a VMX guest-state area, KVM's `kvm_sregs`).
use crate::guest_kernel::Release;
use crate::x86::layout::{GDT_ADDR, HIGH_RAM_START, KERNEL_MIN_ADDR, LARGE_PAGE, MIN_RAM, PAGE, PAGE_TABLES_ADDR, STACK_ADDR};

/// The zero page's size.
pub const ZERO_PAGE_LEN: usize = 4096;
/// Entries `boot_params.e820_table` holds.
pub const E820_MAX: usize = 128;
/// The kernel's 64-bit entry, from the start of the protected-mode kernel.
pub const STARTUP_64_OFFSET: u64 = 0x200;
/// The oldest boot protocol taken: 2.12 added `xloadflags` (64-bit entry, loading above 4 GiB),
/// which the entry below depends on.
pub const MIN_PROTOCOL: u16 = 0x020c;
/// `__BOOT_CS` and `__BOOT_DS`: the GDT slots a 64-bit entry finds loaded.
pub const BOOT_CS: u16 = 0x10;
pub const BOOT_DS: u16 = 0x18;

const SETUP_HEADER_START: usize = 0x1f1;
const HEADER_MIN_LEN: usize = 0x268;
const XLF_KERNEL_64: u16 = 1 << 0;
const LOADED_HIGH: u8 = 1 << 0;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BootError {
    #[error("not a bzImage: {0}")]
    NotBzImage(&'static str),
    #[error("boot protocol {major}.{minor:02} is older than {}.{:02}", MIN_PROTOCOL >> 8, MIN_PROTOCOL & 0xff)]
    Protocol { major: u8, minor: u8 },
    #[error("the kernel has no 64-bit entry (XLF_KERNEL_64 is clear)")]
    No64BitEntry,
    #[error("the kernel wants to load at {0:#x}: no address from {KERNEL_MIN_ADDR:#x} up fits that and its alignment")]
    LoadAddress(u64),
    #[error("RAM of {0:#x} bytes: at least {MIN_RAM:#x}, a whole number of pages")]
    Ram(u64),
    #[error("the kernel needs {need:#x} bytes from {at:#x} and low RAM ends at {end:#x}")]
    KernelDoesNotFit { at: u64, need: u64, end: u64 },
    #[error("an initrd of {size:#x} bytes can't be placed between {floor:#x} and {ceil:#x}")]
    Initrd { size: u64, floor: u64, ceil: u64 },
    #[error("the command line is {len} bytes and the kernel takes {max} including the NUL")]
    Cmdline { len: usize, max: u32 },
    #[error("{0} e820 entries: the zero page holds {E820_MAX}")]
    E820(usize),
}

/// What the loader needs from a bzImage's setup header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KernelHeader {
    /// The protocol version, `0x020f` for 2.15.
    pub version: u16,
    /// The protected-mode kernel's offset in the file: `(setup_sects + 1) * 512`.
    pub kernel_offset: usize,
    pub loadflags: u8,
    pub xloadflags: u16,
    pub code32_start: u32,
    pub initrd_addr_max: u32,
    pub kernel_alignment: u32,
    pub relocatable: bool,
    pub cmdline_size: u32,
    pub pref_address: u64,
    /// Memory the kernel needs from its load address: image, BSS, and the decompressor's space.
    pub init_size: u32,
    /// The bytes copied to the load address: the file from `kernel_offset` on.
    pub image_size: u64,
    /// The header's bytes `0x1f1..end` as the kernel wrote them, copied into the zero page.
    setup_header: Vec<u8>,
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3], b[at + 4], b[at + 5], b[at + 6], b[at + 7]])
}

/// Reads a bzImage's setup header, checking it is a kernel this loader can enter in 64-bit mode.
pub fn parse_bzimage(image: &[u8]) -> Result<KernelHeader, BootError> {
    if image.len() < HEADER_MIN_LEN {
        return Err(BootError::NotBzImage("shorter than a setup header"));
    }
    if le16(image, 0x1fe) != 0xaa55 {
        return Err(BootError::NotBzImage("no boot flag 0xaa55"));
    }
    if &image[0x202..0x206] != b"HdrS" {
        return Err(BootError::NotBzImage("no HdrS magic"));
    }
    let version = le16(image, 0x206);
    if version < MIN_PROTOCOL {
        return Err(BootError::Protocol { major: (version >> 8) as u8, minor: version as u8 });
    }
    let xloadflags = le16(image, 0x236);
    if xloadflags & XLF_KERNEL_64 == 0 {
        return Err(BootError::No64BitEntry);
    }
    let loadflags = image[0x211];
    if loadflags & LOADED_HIGH == 0 {
        return Err(BootError::NotBzImage("a zImage (loaded low); a bzImage loads high"));
    }
    let sects = if image[0x1f1] == 0 { 4 } else { usize::from(image[0x1f1]) };
    let kernel_offset = (sects + 1) * 512;
    if kernel_offset >= image.len() {
        return Err(BootError::NotBzImage("setup_sects runs past the file"));
    }
    // The header ends where the jump instruction at 0x200 says: 0x202 plus its offset byte.
    let end = 0x202 + usize::from(image[0x201]);
    if !(HEADER_MIN_LEN..=image.len().min(0x1000)).contains(&end) {
        return Err(BootError::NotBzImage("the header's length is out of range"));
    }
    Ok(KernelHeader {
        version,
        kernel_offset,
        loadflags,
        xloadflags,
        code32_start: le32(image, 0x214),
        initrd_addr_max: le32(image, 0x22c),
        kernel_alignment: le32(image, 0x230),
        relocatable: image[0x234] != 0,
        cmdline_size: le32(image, 0x238),
        pref_address: le64(image, 0x258),
        init_size: le32(image, 0x260),
        image_size: (image.len() - kernel_offset) as u64,
        setup_header: image[SETUP_HEADER_START..end].to_vec(),
    })
}

/// The release a bzImage's header points to (`kernel_version`: a text at that offset past the first sector).
pub fn release(image: &[u8]) -> Option<Release> {
    let field = image.get(0x20e..0x210)?;
    match u16::from_le_bytes([field[0], field[1]]) {
        0 => None,
        at => Release::parse(image.get(0x200 + usize::from(at)..)?),
    }
}

/// A range of guest RAM: where the hypervisor maps host memory, and what the e820 map calls RAM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RamRegion {
    pub gpa: u64,
    pub size: u64,
}

/// The e820 types the kernel reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum E820Type {
    Ram = 1,
    Reserved = 2,
    Acpi = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct E820Entry {
    pub addr: u64,
    pub size: u64,
    pub kind: E820Type,
}

/// The proved map (`verify/`), or the error for RAM no machine takes.
fn check_ram(ram: u64) -> Result<[emu_rammap::Entry; 5], BootError> {
    emu_rammap::e820(ram).ok_or(BootError::Ram(ram))
}

/// Where host memory is mapped into the guest for `ram` bytes of RAM: one region from address 0
/// (the legacy video and BIOS window is backed too, for the ACPI tables) up to [`emu_rammap::LOW_RAM_END`],
/// and a second from 4 GiB for what doesn't fit below the device hole.
pub fn ram_regions(ram: u64) -> Result<Vec<RamRegion>, BootError> {
    check_ram(ram)?;
    let low = emu_rammap::low_ram(ram);
    let mut v = vec![RamRegion { gpa: 0, size: low }];
    if ram > low {
        v.push(RamRegion { gpa: HIGH_RAM_START, size: ram - low });
    }
    Ok(v)
}

/// The e820 map for `ram` bytes of RAM: conventional memory below the video window, the window
/// reserved (its top, from `ACPI_ADDR`, the ACPI tables), then RAM from 1 MiB, and whatever is
/// above the hole.
pub fn e820(ram: u64) -> Result<Vec<E820Entry>, BootError> {
    let kind = |k| match k {
        emu_rammap::Kind::Ram => E820Type::Ram,
        emu_rammap::Kind::Reserved => E820Type::Reserved,
        emu_rammap::Kind::Acpi => E820Type::Acpi,
    };
    let map = check_ram(ram)?;
    Ok(map.iter().filter(|e| e.size > 0).map(|e| E820Entry { addr: e.addr, size: e.size, kind: kind(e.kind) }).collect())
}

/// Where the protected-mode kernel is copied: a relocatable kernel at its preferred address
/// (aligned up to its alignment, never below 1 MiB), any other at the address it was linked for.
pub fn kernel_load_addr(h: &KernelHeader) -> Result<u64, BootError> {
    let want = if h.relocatable { h.pref_address } else { u64::from(h.code32_start) };
    emu_rammap::load_addr(h.relocatable, h.pref_address, h.kernel_alignment, h.code32_start).ok_or(BootError::LoadAddress(want))
}

/// Where a kernel loaded at `load` is entered.
pub fn entry_point(load: u64) -> u64 {
    load + STARTUP_64_OFFSET
}

/// Checks the kernel fits below the device hole with `ram` bytes of RAM, and returns the address
/// just past the memory it uses: `init_size`, or the image where that is longer.
pub fn kernel_end(h: &KernelHeader, load: u64, ram: u64) -> Result<u64, BootError> {
    let need = emu_rammap::kernel_need(h.image_size, h.init_size);
    emu_rammap::kernel_end(load, need, ram).ok_or(BootError::KernelDoesNotFit { at: load, need, end: emu_rammap::low_ram(ram) })
}

/// Where an initrd of `size` bytes goes: page-aligned, as high as the kernel allows
/// (`initrd_addr_max`) and RAM below the hole, and past `kernel_end`.
pub fn initrd_addr(h: &KernelHeader, size: u64, kernel_end: u64, ram: u64) -> Result<u64, BootError> {
    emu_rammap::initrd_addr(size, kernel_end, h.initrd_addr_max, ram).ok_or(BootError::Initrd {
        size,
        floor: kernel_end,
        ceil: emu_rammap::low_ram(ram).min(u64::from(h.initrd_addr_max) + 1),
    })
}

/// The kernel command line as the guest reads it: NUL-terminated, within the kernel's limit.
pub fn cmdline_bytes(h: &KernelHeader, cmdline: &str) -> Result<Vec<u8>, BootError> {
    if cmdline.len() + 1 > h.cmdline_size as usize {
        return Err(BootError::Cmdline { len: cmdline.len(), max: h.cmdline_size });
    }
    let mut v = cmdline.as_bytes().to_vec();
    v.push(0);
    Ok(v)
}

/// What the zero page points at.
#[derive(Debug, Clone)]
pub struct BootInfo<'a> {
    pub cmdline_addr: u64,
    /// The initrd's address and size, if there is one.
    pub initrd: Option<(u64, u64)>,
    /// The RSDP (`crate::x86::acpi::AcpiImage::rsdp`).
    pub rsdp: u64,
    pub e820: &'a [E820Entry],
}

/// The zero page: the kernel's own setup header with the loader's fields filled in, the e820 map,
/// the RSDP, and everything else zero (no video console: `orig_video_isVGA` stays 0).
pub fn zero_page(h: &KernelHeader, info: &BootInfo) -> Result<[u8; ZERO_PAGE_LEN], BootError> {
    if info.e820.len() > E820_MAX {
        return Err(BootError::E820(info.e820.len()));
    }
    let mut p = [0u8; ZERO_PAGE_LEN];
    p[SETUP_HEADER_START..SETUP_HEADER_START + h.setup_header.len()].copy_from_slice(&h.setup_header);
    let put32 = |p: &mut [u8; ZERO_PAGE_LEN], at: usize, v: u32| p[at..at + 4].copy_from_slice(&v.to_le_bytes());
    let put64 = |p: &mut [u8; ZERO_PAGE_LEN], at: usize, v: u64| p[at..at + 8].copy_from_slice(&v.to_le_bytes());
    p[0x1fa..0x1fc].copy_from_slice(&0xffffu16.to_le_bytes()); // vid_mode: normal
    p[0x210] = 0xff; // type_of_loader: undefined
    // cmd_line_ptr and ext_cmd_line_ptr, ramdisk_image and ext_ramdisk_image, and the sizes: the
    // low halves are in the setup header, the high halves in the zero page proper.
    put32(&mut p, 0x228, info.cmdline_addr as u32);
    put32(&mut p, 0x0c8, (info.cmdline_addr >> 32) as u32);
    if let Some((addr, size)) = info.initrd {
        put32(&mut p, 0x218, addr as u32);
        put32(&mut p, 0x0c0, (addr >> 32) as u32);
        put32(&mut p, 0x21c, size as u32);
        put32(&mut p, 0x0c4, (size >> 32) as u32);
    }
    put64(&mut p, 0x070, info.rsdp); // acpi_rsdp_addr
    p[0x1e8] = info.e820.len() as u8;
    for (i, e) in info.e820.iter().enumerate() {
        let at = 0x2d0 + 20 * i;
        put64(&mut p, at, e.addr);
        put64(&mut p, at + 8, e.size);
        put32(&mut p, at + 16, e.kind as u32);
    }
    Ok(p)
}

/// One segment as a hypervisor's guest-state wants it: a selector, base, limit in bytes, and the
/// descriptor's attribute bits in the layout both VMX access rights and WHPX's
/// `WHV_X64_SEGMENT_REGISTER.Attributes` use (type 3:0, S 4, DPL 6:5, P 7, AVL 12, L 13, D/B 14, G 15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub selector: u16,
    pub base: u64,
    pub limit: u32,
    pub attrs: u16,
}

impl Segment {
    /// The segment a GDT descriptor describes, loaded through `selector`.
    pub fn from_descriptor(selector: u16, desc: u64) -> Segment {
        let raw_limit = (desc & 0xffff) as u32 | ((desc >> 32) as u32 & 0xf_0000);
        let attrs = (((desc >> 40) & 0xff) | (((desc >> 52) & 0xf) << 12)) as u16;
        let limit = if attrs & (1 << 15) != 0 { (raw_limit << 12) | 0xfff } else { raw_limit };
        let base = ((desc >> 16) & 0xff_ffff) | ((desc >> 56) << 24);
        Segment { selector, base, limit, attrs }
    }
}

/// The boot GDT: null, null, a 64-bit code segment (`__BOOT_CS`), a flat data segment (`__BOOT_DS`).
pub const GDT: [u64; 4] = [0, 0, 0x00af_9b00_0000_ffff, 0x00cf_9300_0000_ffff];

/// The GDT as the bytes to write at [`GDT_ADDR`].
pub fn gdt_bytes() -> Vec<u8> {
    GDT.iter().flat_map(|d| d.to_le_bytes()).collect()
}

/// Gigabytes the boot page tables map one-to-one: through the device hole, so the kernel can touch
/// the APIC windows before it builds its own tables.
pub const IDENTITY_GIB: u64 = 4;

/// An identity map of the first `gib` gigabytes with 2 MiB pages, for a PML4 at `base`: the PML4,
/// the PDPT after it, then `gib` page directories, `(2 + gib)` pages in all.
pub fn identity_page_tables(base: u64, gib: u64) -> Vec<u8> {
    assert!((1..=512).contains(&gib), "a PDPT holds 512 entries");
    const PRESENT_WRITE: u64 = 0b11;
    const LARGE: u64 = 1 << 7;
    let words = |entries: Vec<u64>| -> Vec<u8> {
        let mut page = vec![0u8; PAGE as usize];
        for (i, e) in entries.iter().enumerate() {
            page[8 * i..8 * i + 8].copy_from_slice(&e.to_le_bytes());
        }
        page
    };
    let mut out = words(vec![(base + PAGE) | PRESENT_WRITE]);
    out.extend(words((0..gib).map(|g| (base + (2 + g) * PAGE) | PRESENT_WRITE).collect()));
    for g in 0..gib {
        let first = g << 30;
        out.extend(words((0..512).map(|i| (first + i * LARGE_PAGE) | PRESENT_WRITE | LARGE).collect()));
    }
    out
}

/// The boot CPU's state at the kernel's entry. Every register not named is zero (and `rflags`
/// bit 1, always set, is).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LongModeState {
    pub rip: u64,
    pub rsp: u64,
    /// The zero page's address.
    pub rsi: u64,
    pub rflags: u64,
    pub cr0: u64,
    pub cr3: u64,
    pub cr4: u64,
    pub efer: u64,
    pub cs: Segment,
    /// Also `es`, `ss`, `fs` and `gs`.
    pub ds: Segment,
    pub gdt_base: u64,
    pub gdt_limit: u16,
}

/// CR0 PE | ET | PG; CR4 PAE; EFER LME | LMA (and the `SCE`-less default the kernel sets itself).
const CR0_PE_ET_PG: u64 = 0x8000_0011;
const CR4_PAE: u64 = 1 << 5;
const EFER_LME_LMA: u64 = (1 << 8) | (1 << 10);

/// The state the kernel at `load` is entered in, with the boot structures at their [`layout`]
/// addresses: page tables at [`PAGE_TABLES_ADDR`], the GDT at [`GDT_ADDR`], the zero page at
/// [`BOOT_PARAMS_ADDR`](crate::x86::layout::BOOT_PARAMS_ADDR).
///
/// [`layout`]: crate::x86::layout
pub fn entry_state(load: u64) -> LongModeState {
    LongModeState {
        rip: entry_point(load),
        rsp: STACK_ADDR,
        rsi: crate::x86::layout::BOOT_PARAMS_ADDR,
        rflags: 2,
        cr0: CR0_PE_ET_PG,
        cr3: PAGE_TABLES_ADDR,
        cr4: CR4_PAE,
        efer: EFER_LME_LMA,
        cs: Segment::from_descriptor(BOOT_CS, GDT[usize::from(BOOT_CS / 8)]),
        ds: Segment::from_descriptor(BOOT_DS, GDT[usize::from(BOOT_DS / 8)]),
        gdt_base: GDT_ADDR,
        gdt_limit: (GDT.len() * 8 - 1) as u16,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::x86::layout::BOOT_PARAMS_ADDR;
    use crate::x86::layout::{ACPI_ADDR, LEGACY_HOLE};

    /// A 2.15 bzImage's header: 64-bit capable, relocatable at 16 MiB with 2 MiB alignment.
    fn fake_bzimage() -> Vec<u8> {
        let mut b = vec![0u8; 512 * 40];
        b[0x1f1] = 31; // setup_sects
        b[0x1fe..0x200].copy_from_slice(&0xaa55u16.to_le_bytes());
        b[0x200] = 0xeb; // jmp short
        b[0x201] = 0x6a; // to 0x26c: the header ends at 0x202 + 0x6a
        b[0x202..0x206].copy_from_slice(b"HdrS");
        b[0x206..0x208].copy_from_slice(&0x020fu16.to_le_bytes());
        b[0x211] = 0x01; // LOADED_HIGH
        b[0x214..0x218].copy_from_slice(&0x10_0000u32.to_le_bytes());
        b[0x22c..0x230].copy_from_slice(&0x7fff_ffffu32.to_le_bytes());
        b[0x230..0x234].copy_from_slice(&0x20_0000u32.to_le_bytes());
        b[0x234] = 1;
        b[0x236..0x238].copy_from_slice(&0x0fu16.to_le_bytes());
        b[0x238..0x23c].copy_from_slice(&4096u32.to_le_bytes());
        b[0x258..0x260].copy_from_slice(&0x100_0000u64.to_le_bytes());
        b[0x260..0x264].copy_from_slice(&0x180_0000u32.to_le_bytes());
        b
    }

    fn header() -> KernelHeader {
        parse_bzimage(&fake_bzimage()).expect("parse")
    }

    #[test]
    fn the_header_is_read() {
        let h = header();
        assert_eq!(h.version, 0x020f);
        assert_eq!(h.kernel_offset, 32 * 512);
        assert!(h.relocatable);
        assert_eq!((h.kernel_alignment, h.pref_address, h.init_size), (0x20_0000, 0x100_0000, 0x180_0000));
        assert_eq!((h.cmdline_size, h.initrd_addr_max), (4096, 0x7fff_ffff));
        assert_eq!(h.setup_header.len(), 0x202 + 0x6a - 0x1f1);
    }

    #[test]
    fn the_release_is_read_where_the_header_says() {
        let mut b = fake_bzimage();
        assert_eq!(release(&b), None, "no offset");
        b[0x20e..0x210].copy_from_slice(&0x3000u16.to_le_bytes());
        assert_eq!(release(&b), None, "no text there");
        b[0x3200..0x3210].copy_from_slice(b"6.6.50-android15");
        assert_eq!(release(&b), Some(Release(6, 6, 50)));
        b[0x20e..0x210].copy_from_slice(&0xffffu16.to_le_bytes());
        assert_eq!(release(&b), None, "past the end");
        assert_eq!(release(&b[..0x20f]), None);
    }

    #[test]
    fn sects_zero_means_four() {
        let mut b = fake_bzimage();
        b[0x1f1] = 0;
        assert_eq!(parse_bzimage(&b).expect("parse").kernel_offset, 5 * 512);
    }

    #[test]
    fn kernels_it_cannot_enter_are_refused() {
        let mutate = |f: &dyn Fn(&mut Vec<u8>)| {
            let mut b = fake_bzimage();
            f(&mut b);
            parse_bzimage(&b)
        };
        assert!(matches!(parse_bzimage(&[0; 100]), Err(BootError::NotBzImage(_))));
        assert!(matches!(mutate(&|b| b[0x1fe] = 0), Err(BootError::NotBzImage(_))));
        assert!(matches!(mutate(&|b| b[0x202] = b'X'), Err(BootError::NotBzImage(_))));
        assert!(matches!(mutate(&|b| b[0x211] = 0), Err(BootError::NotBzImage(_))));
        assert!(matches!(mutate(&|b| b[0x1f1] = 255), Err(BootError::NotBzImage(_))));
        assert!(matches!(mutate(&|b| b[0x201] = 0), Err(BootError::NotBzImage(_))));
        assert_eq!(mutate(&|b| b[0x236] = 0), Err(BootError::No64BitEntry));
        assert_eq!(mutate(&|b| b[0x206] = 0x0b), Err(BootError::Protocol { major: 2, minor: 0x0b }));
    }

    #[test]
    fn load_address_follows_relocatability() {
        let mut h = header();
        assert_eq!(kernel_load_addr(&h), Ok(0x100_0000));
        h.pref_address = 0;
        assert_eq!(kernel_load_addr(&h), Ok(0x20_0000), "never below 1 MiB, aligned up");
        h.pref_address = 0x100_1000;
        assert_eq!(kernel_load_addr(&h), Ok(0x120_0000), "aligned up to 2 MiB");
        h.relocatable = false;
        assert_eq!(kernel_load_addr(&h), Ok(0x10_0000), "at code32_start");
        h.code32_start = 0x1000;
        assert_eq!(kernel_load_addr(&h), Err(BootError::LoadAddress(0x1000)));
        assert_eq!(entry_point(0x100_0000), 0x100_0200);
    }

    #[test]
    fn ram_is_split_around_the_device_hole() {
        let g = 1u64 << 30;
        assert_eq!(ram_regions(g).expect("1G"), [RamRegion { gpa: 0, size: g }]);
        assert_eq!(ram_regions(2 * g).expect("2G"), [RamRegion { gpa: 0, size: 2 * g }]);
        assert_eq!(ram_regions(6 * g).expect("6G"), [RamRegion { gpa: 0, size: 2 * g }, RamRegion { gpa: 4 * g, size: 4 * g }]);
        for bad in [0, MIN_RAM - PAGE, MIN_RAM + 1] {
            assert_eq!(ram_regions(bad), Err(BootError::Ram(bad)));
            assert_eq!(e820(bad), Err(BootError::Ram(bad)));
        }
    }

    #[test]
    fn the_e820_map_covers_the_ram_regions() {
        for ram in [MIN_RAM, 1 << 30, 2 << 30, 6 << 30] {
            let map = e820(ram).expect("e820");
            let total: u64 = map.iter().filter(|e| e.kind == E820Type::Ram).map(|e| e.size).sum();
            // All RAM but the 1 MiB the legacy window and the BIOS area take back from conventional memory.
            assert_eq!(total, ram - (KERNEL_MIN_ADDR - LEGACY_HOLE), "{ram:#x}");
            // Sorted, non-overlapping, and every RAM entry inside a mapped region.
            assert!(map.windows(2).all(|w| w[0].addr + w[0].size <= w[1].addr), "{map:x?}");
            let regions = ram_regions(ram).expect("regions");
            for e in map.iter().filter(|e| e.kind == E820Type::Ram) {
                assert!(regions.iter().any(|r| e.addr >= r.gpa && e.addr + e.size <= r.gpa + r.size), "{e:x?}");
            }
            let acpi = map.iter().find(|e| e.kind == E820Type::Acpi).expect("acpi entry");
            assert_eq!((acpi.addr, acpi.addr + acpi.size), (ACPI_ADDR, KERNEL_MIN_ADDR));
        }
    }

    #[test]
    fn nothing_overlaps_the_kernel() {
        let h = header();
        let ram = 2u64 << 30;
        let load = kernel_load_addr(&h).expect("load");
        let end = kernel_end(&h, load, ram).expect("end");
        assert_eq!(end, 0x100_0000 + 0x180_0000);
        // The initrd goes as high as the header allows, page-aligned, clear of the kernel.
        let at = initrd_addr(&h, 0x123_456, end, ram).expect("initrd");
        assert_eq!(at % PAGE, 0);
        assert!(at >= end && at + 0x123_456 <= 0x8000_0000);
        assert_eq!(at, (0x8000_0000 - 0x123_456) & !0xfff);
        // A small machine: the initrd is capped by RAM, and an oversized one is refused.
        assert!(initrd_addr(&h, 0x10_0000, end, 0x300_0000).is_ok());
        assert!(matches!(initrd_addr(&h, 0x400_0000, end, 0x300_0000), Err(BootError::Initrd { .. })));
        assert!(matches!(kernel_end(&h, load, 0x100_0000), Err(BootError::KernelDoesNotFit { .. })));
        // initrd_addr_max below RAM wins.
        let mut capped = h.clone();
        capped.initrd_addr_max = 0x3fff_ffff;
        assert_eq!(initrd_addr(&capped, 0x1000, end, ram), Ok(0x3fff_f000));
    }

    /// A header is a file's bytes: whatever it says, the answer is an address or an error.
    #[test]
    fn a_header_that_asks_for_the_impossible_is_refused() {
        let mut h = header();
        h.pref_address = u64::MAX - 0xfff;
        assert_eq!(kernel_load_addr(&h), Err(BootError::LoadAddress(u64::MAX - 0xfff)), "no aligned address that high");
        h.kernel_alignment = 0;
        let load = kernel_load_addr(&h).expect("aligned to nothing");
        assert!(matches!(kernel_end(&h, load, 2 << 30), Err(BootError::KernelDoesNotFit { .. })), "its end is past the last address");
        // More bytes to copy than the memory the header asks for: the initrd goes past the bytes.
        let mut h = header();
        (h.init_size, h.image_size) = (0x1000, 0x30_0000);
        let load = kernel_load_addr(&h).expect("load");
        assert_eq!(kernel_end(&h, load, 2 << 30), Ok(load + 0x30_0000));
    }

    #[test]
    fn the_command_line_is_nul_terminated_and_bounded() {
        let h = header();
        assert_eq!(cmdline_bytes(&h, "a b").expect("short"), b"a b\0");
        assert!(cmdline_bytes(&h, &"x".repeat(4095)).is_ok());
        assert_eq!(cmdline_bytes(&h, &"x".repeat(4096)), Err(BootError::Cmdline { len: 4096, max: 4096 }));
    }

    #[test]
    fn the_zero_page_carries_the_loader_fields() {
        let h = header();
        let map = e820(2 << 30).expect("e820");
        let info = BootInfo { cmdline_addr: 0x1_0002_0000, initrd: Some((0x1_7000_0000, 0x1_0000_0100)), rsdp: 0xe_0000, e820: &map };
        let p = zero_page(&h, &info).expect("page");
        assert_eq!(&p[0x202..0x206], b"HdrS", "the kernel's own header is in place");
        assert_eq!(le16(&p, 0x206), 0x020f);
        assert_eq!((le32(&p, 0x228), le32(&p, 0x0c8)), (0x2_0000, 1));
        assert_eq!((le32(&p, 0x218), le32(&p, 0x0c0)), (0x7000_0000, 1));
        assert_eq!((le32(&p, 0x21c), le32(&p, 0x0c4)), (0x100, 1));
        assert_eq!(le64(&p, 0x070), 0xe_0000);
        assert_eq!((p[0x1e8] as usize, p[0x210], le16(&p, 0x1fa)), (map.len(), 0xff, 0xffff));
        assert_eq!(p[0x0f], 0, "no VGA console");
        for (i, e) in map.iter().enumerate() {
            let at = 0x2d0 + 20 * i;
            assert_eq!((le64(&p, at), le64(&p, at + 8), le32(&p, at + 16)), (e.addr, e.size, e.kind as u32));
        }
        const { assert!(0x2d0 + 20 * E820_MAX <= ZERO_PAGE_LEN) };
        // No initrd leaves the fields the kernel's header had.
        let none = zero_page(&h, &BootInfo { initrd: None, ..info.clone() }).expect("page");
        assert_eq!((le32(&none, 0x218), le32(&none, 0x21c)), (0, 0));
        let many = vec![map[0]; E820_MAX + 1];
        assert_eq!(zero_page(&h, &BootInfo { e820: &many, ..info }).err(), Some(BootError::E820(E820_MAX + 1)));
    }

    #[test]
    fn descriptors_decode_to_the_attributes_hypervisors_take() {
        let cs = Segment::from_descriptor(BOOT_CS, GDT[2]);
        assert_eq!(cs, Segment { selector: 0x10, base: 0, limit: 0xffff_ffff, attrs: 0xa09b });
        let ds = Segment::from_descriptor(BOOT_DS, GDT[3]);
        assert_eq!(ds, Segment { selector: 0x18, base: 0, limit: 0xffff_ffff, attrs: 0xc093 });
        // A byte-granular segment keeps its limit and base.
        let seg = Segment::from_descriptor(8, 0x0040_9a12_3456_00ff);
        assert_eq!((seg.base, seg.limit, seg.attrs), (0x12_3456, 0xff, 0x409a));
        assert_eq!(gdt_bytes().len(), 32);
        assert_eq!(&gdt_bytes()[16..24], &0x00af_9b00_0000_ffffu64.to_le_bytes());
    }

    /// Resolves a guest address through the tables `identity_page_tables(base, gib)` wrote at
    /// `base`, with 4-level paging and 2 MiB pages.
    fn walk(tables: &[u8], base: u64, va: u64) -> Option<u64> {
        let entry = |table: u64, idx: u64| -> Option<u64> {
            let off = (table - base) as usize + 8 * idx as usize;
            Some(u64::from_le_bytes(tables.get(off..off + 8)?.try_into().ok()?))
        };
        let e: u64 = entry(base, (va >> 39) & 0x1ff)?;
        (e & 1 != 0).then_some(())?;
        let e: u64 = entry(e & !0xfff, (va >> 30) & 0x1ff)?;
        (e & 1 != 0).then_some(())?;
        let e: u64 = entry(e & !0xfff, (va >> 21) & 0x1ff)?;
        (e & 0x81 == 0x81).then_some((e & !0x1f_ffff) | (va & 0x1f_ffff))
    }

    #[test]
    fn the_page_tables_map_the_first_gigabytes_one_to_one() {
        let t = identity_page_tables(PAGE_TABLES_ADDR, IDENTITY_GIB);
        assert_eq!(t.len() as u64, (2 + IDENTITY_GIB) * PAGE);
        for va in [0, 0x1000, 0x10_0000, 0x1fff_ffff, 0x4000_0000 + 5, 0xfee0_0000, 0xfec0_0010, 0xffff_ffff] {
            assert_eq!(walk(&t, PAGE_TABLES_ADDR, va), Some(va), "{va:#x}");
        }
        assert_eq!(walk(&t, PAGE_TABLES_ADDR, 0x1_0000_0000), None, "4 GiB isn't mapped");
        assert_eq!(walk(&t, PAGE_TABLES_ADDR, 1 << 47), None);
        let one = identity_page_tables(0x2000, 1);
        assert_eq!(one.len(), 3 * 0x1000);
        assert_eq!(walk(&one, 0x2000, 0x3fff_ffff), Some(0x3fff_ffff));
        assert_eq!(walk(&one, 0x2000, 0x4000_0000), None);
    }

    #[test]
    fn the_entry_state_is_long_mode_with_the_boot_gdt() {
        let s = entry_state(0x100_0000);
        assert_eq!((s.rip, s.rsi, s.cr3, s.rflags), (0x100_0200, BOOT_PARAMS_ADDR, PAGE_TABLES_ADDR, 2));
        // Protected mode, paging, PAE, long mode enabled and active.
        assert_eq!((s.cr0 & 0x8000_0001, s.cr4 & 0x20, s.efer & 0x500), (0x8000_0001, 0x20, 0x500));
        assert_eq!((s.cs.selector, s.ds.selector), (BOOT_CS, BOOT_DS));
        assert!(s.cs.attrs & (1 << 13) != 0 && s.cs.attrs & (1 << 14) == 0, "L set, D clear: 64-bit code");
        assert_eq!((s.gdt_base, s.gdt_limit), (GDT_ADDR, 31));
        assert_eq!(s.rsp % 16, 0);
    }
}
