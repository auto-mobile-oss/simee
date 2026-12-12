//! Kernel virtual addresses with no vCPU: the stage-1 registers the kernel boots with, derived
//! from its [`Layout`] and the guest address it was loaded at.
//!
//! TTBR1 is `swapper_pg_dir`'s IPA, `entry + (swapper_pg_dir - _text)` (direct boot puts `_text`
//! at `entry`). T1SZ is `64 - CONFIG_ARM64_VA_BITS` and TG1 follows the page size. The kernel's
//! `kimage_voffset` (`_text`'s VA minus its IPA) cross-checks the derivation. Nothing here reads
//! a register, so it works before a vCPU exists and on a stopped guest.

use sim_core::kernel::layout::Layout;

use crate::profile::mmu::{Fault, PhysMem, Translation};

/// Why a layout or a read couldn't be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The layout lacks a symbol the derivation needs (`_text`, `swapper_pg_dir`): an API 29
    /// kernel's kallsyms lists no `swapper_pg_dir`.
    MissingSymbol(&'static str),
    /// The layout has no `CONFIG_ARM64_VA_BITS`.
    NoVaBits,
    /// The layout has no page size.
    NoPageShift,
    /// The symbols are offsets from a base the loader fills in at boot, not link addresses.
    SymbolsAreOffsets,
    /// A page size or address width the walk doesn't handle.
    Unsupported(&'static str),
    /// The walk failed at `va`.
    Fault { va: u64, fault: Fault },
    /// A page of the read is outside guest RAM.
    Unreadable { ipa: u64 },
    /// `kimage_voffset` isn't what the entry and `_text` give: the kernel isn't where it was
    /// loaded, or the layout belongs to another build.
    VoffsetMismatch { expected: u64, actual: u64 },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::MissingSymbol(s) => write!(f, "the layout has no `{s}` symbol"),
            Error::NoVaBits => f.write_str("the layout has no CONFIG_ARM64_VA_BITS"),
            Error::NoPageShift => f.write_str("the layout has no page size"),
            Error::SymbolsAreOffsets => f.write_str("the layout's symbols are offsets, not link addresses"),
            Error::Unsupported(what) => write!(f, "unsupported: {what}"),
            Error::Fault { va, fault } => write!(f, "translating {va:#x}: {fault:?}"),
            Error::Unreadable { ipa } => write!(f, "guest address {ipa:#x} is outside RAM"),
            Error::VoffsetMismatch { expected, actual } => {
                write!(f, "kimage_voffset is {actual:#x}, the load address gives {expected:#x}")
            }
        }
    }
}

impl std::error::Error for Error {}

/// A kernel's address space: its translation and page size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kva {
    pub translation: Translation,
    /// log2 of the page size.
    pub page_shift: u32,
    /// `_text`'s link address.
    text: u64,
    /// `_text`'s IPA: the load entry.
    entry: u64,
}

fn symbol(layout: &Layout, name: &'static str) -> Result<u64, Error> {
    layout.symbols.get(name).copied().ok_or(Error::MissingSymbol(name))
}

impl Kva {
    /// The kernel half's translation for `layout` loaded with `_text` at IPA `entry`
    /// ([`crate::boot::Loaded::entry`]).
    pub fn new(layout: &Layout, entry: u64) -> Result<Kva, Error> {
        if layout.symbols_are_offsets {
            return Err(Error::SymbolsAreOffsets);
        }
        let va_bits = layout.va_bits.ok_or(Error::NoVaBits)?;
        let page_shift = layout.page_shift.ok_or(Error::NoPageShift)?;
        if !(17..=48).contains(&va_bits) {
            return Err(Error::Unsupported("a kernel address width outside 17..=48 bits"));
        }
        // TG1's encoding: 0b01 is 16K, 0b10 is 4K, 0b11 is 64K.
        let tg1 = match page_shift {
            12 => 2,
            14 => 1,
            16 => 3,
            _ => return Err(Error::Unsupported("a page size other than 4K, 16K or 64K")),
        };
        let text = symbol(layout, "_text")?;
        let swapper = symbol(layout, "swapper_pg_dir")?;
        let offset = swapper.checked_sub(text).ok_or(Error::Unsupported("swapper_pg_dir below _text"))?;
        let ttbr1 = entry.checked_add(offset).ok_or(Error::Unsupported("swapper_pg_dir beyond the address space"))?;
        let t1sz = (64 - va_bits) as u64;
        // The user half's walks are off (EPD0): there is no process to name. TG0 is TG1's size.
        let tg0 = match page_shift {
            12 => 0,
            14 => 2,
            _ => 1,
        };
        let tcr = t1sz << 16 | tg1 << 30 | t1sz | tg0 << 14 | 1 << 7;
        let translation = Translation { sctlr: 1, tcr, ttbr0: 0, ttbr1 };
        Ok(Kva { translation, page_shift, text, entry })
    }

    /// The IPA `va` translates to.
    pub fn translate(&self, mem: &impl PhysMem, va: u64) -> Result<u64, Error> {
        self.translation.translate(mem, va).map_err(|fault| Error::Fault { va, fault })
    }

    /// Fills `buf` from the kernel memory at `va`, translating each page.
    pub fn read_kernel(&self, mem: &impl PhysMem, va: u64, buf: &mut [u8]) -> Result<(), Error> {
        let page = 1u64 << self.page_shift;
        let mut done = 0usize;
        while done < buf.len() {
            let at = va.wrapping_add(done as u64);
            let in_page = (page - (at & (page - 1))).min((buf.len() - done) as u64) as usize;
            let ipa = self.translate(mem, at)?;
            read_phys(mem, ipa, &mut buf[done..done + in_page])?;
            done += in_page;
        }
        Ok(())
    }

    /// The little-endian u64 at `va`.
    pub fn read_u64(&self, mem: &impl PhysMem, va: u64) -> Result<u64, Error> {
        let mut b = [0u8; 8];
        self.read_kernel(mem, va, &mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    /// Checks the kernel's own `kimage_voffset` against `_text - entry`. Returns the value.
    pub fn check_voffset(&self, layout: &Layout, mem: &impl PhysMem) -> Result<u64, Error> {
        let va = symbol(layout, "kimage_voffset")?;
        let actual = self.read_u64(mem, va)?;
        let expected = self.text.wrapping_sub(self.entry);
        if actual != expected {
            return Err(Error::VoffsetMismatch { expected, actual });
        }
        Ok(actual)
    }
}

/// Fills `buf` from physical memory at `ipa` through `PhysMem`'s aligned words.
fn read_phys(mem: &impl PhysMem, ipa: u64, buf: &mut [u8]) -> Result<(), Error> {
    let mut done = 0usize;
    while done < buf.len() {
        let at = ipa + done as u64;
        let word = mem.read_u64(at & !7).ok_or(Error::Unreadable { ipa: at & !7 })?.to_le_bytes();
        let from = (at & 7) as usize;
        let n = (8 - from).min(buf.len() - done);
        buf[done..done + n].copy_from_slice(&word[from..from + n]);
        done += n;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::profile::mmu::testing::*;

    const TEXT: u64 = 0xffff_8000_8000_0000;
    const ENTRY: u64 = RAM_BASE;

    fn layout(swapper: Option<u64>, page_shift: u32) -> Layout {
        let mut symbols = BTreeMap::new();
        symbols.insert("_text".to_string(), TEXT);
        if let Some(ipa) = swapper {
            symbols.insert("swapper_pg_dir".to_string(), TEXT + (ipa - ENTRY));
        }
        symbols.insert("kimage_voffset".to_string(), TEXT + 0x1_0000);
        Layout {
            schema: sim_core::kernel::layout::SCHEMA,
            key: "test".into(),
            build_id: None,
            version: None,
            text_offset: 0,
            image_size: 0,
            page_shift: Some(page_shift),
            va_bits: Some(48),
            btf: false,
            symbols_are_offsets: false,
            symbols,
            offsets: BTreeMap::new(),
            sizes: BTreeMap::new(),
            config: BTreeMap::new(),
            notes: Vec::new(),
        }
    }

    fn explicit(tcr: u64, root: u64) -> Translation {
        Translation { sctlr: 1, tcr, ttbr0: 0, ttbr1: root }
    }

    #[test]
    fn a_block_and_a_page_translate_as_with_explicit_registers() {
        let mut t = Tables::new(12, 48);
        let root = t.page();
        let l = layout(Some(root), 12);
        let kva = Kva::new(&l, ENTRY).expect("ok");
        assert_eq!(kva.translation.ttbr1, root);
        let block_va = TEXT & !0x1f_ffff;
        t.map(root, block_va, RAM_BASE + (4 << 20), 2);
        let page_va = TEXT + (64 << 20);
        t.map_page(root, page_va, RAM_BASE + 0x5000);
        let reference = explicit(TCR_4K_48, root);
        for va in [block_va + 0x1234, TEXT + 0x42, page_va + 0x123] {
            let want = reference.translate(&t.ram, va).expect("ok");
            assert_eq!(kva.translate(&t.ram, va), Ok(want), "{va:#x}");
        }
        assert_eq!(kva.translate(&t.ram, page_va + 0x123), Ok(RAM_BASE + 0x5123));
        assert!(matches!(kva.translate(&t.ram, page_va + 0x1000), Err(Error::Fault { .. })));
    }

    #[test]
    fn a_read_spanning_two_pages_returns_the_bytes_written() {
        let mut t = Tables::new(12, 48);
        let root = t.page();
        let kva = Kva::new(&layout(Some(root), 12), ENTRY).expect("ok");
        let va = TEXT + (64 << 20);
        // Adjacent virtual pages on discontiguous physical ones.
        t.map_page(root, va, RAM_BASE + 0x9000);
        t.map_page(root, va + 0x1000, RAM_BASE + 0x3000);
        let data: Vec<u8> = (0..40u8).collect();
        t.ram.write(RAM_BASE + 0x9000 + 0xff3, &data[..13]).expect("ok");
        t.ram.write(RAM_BASE + 0x3000, &data[13..]).expect("ok");
        let mut got = vec![0u8; 40];
        kva.read_kernel(&t.ram, va + 0xff3, &mut got).expect("ok");
        assert_eq!(got, data);
        // The second page unmapped: the read fails, naming the address.
        let mut big = vec![0u8; 0x2000];
        assert!(matches!(kva.read_kernel(&t.ram, va + 0x1ff0, &mut big), Err(Error::Fault { va: v, .. }) if v == va + 0x2000));
    }

    #[test]
    fn a_layout_that_cannot_derive_a_translation_is_a_typed_error() {
        let mut t = Tables::new(12, 48);
        let root = t.page();
        assert_eq!(Kva::new(&layout(None, 12), ENTRY), Err(Error::MissingSymbol("swapper_pg_dir")));
        let mut l = layout(Some(root), 12);
        l.va_bits = None;
        assert_eq!(Kva::new(&l, ENTRY), Err(Error::NoVaBits));
        let mut l = layout(Some(root), 12);
        l.page_shift = None;
        assert_eq!(Kva::new(&l, ENTRY), Err(Error::NoPageShift));
        let mut l = layout(Some(root), 12);
        l.symbols_are_offsets = true;
        assert_eq!(Kva::new(&l, ENTRY), Err(Error::SymbolsAreOffsets));
        assert!(matches!(Kva::new(&layout(Some(root), 13), ENTRY), Err(Error::Unsupported(_))));
        let mut l = layout(Some(root), 12);
        l.va_bits = Some(52);
        assert!(matches!(Kva::new(&l, ENTRY), Err(Error::Unsupported(_))));
        let mut l = layout(Some(root), 12);
        l.symbols.remove("_text");
        assert_eq!(Kva::new(&l, ENTRY), Err(Error::MissingSymbol("_text")));
    }

    #[test]
    fn a_16k_layout_derives_tg1_and_walks_16k_tables() {
        let mut t = Tables::new(14, 48);
        let root = t.page();
        let kva = Kva::new(&layout(Some(root), 14), ENTRY).expect("ok");
        let tcr = kva.translation.tcr;
        assert_eq!(tcr >> 30 & 3, 0b01, "TG1 for 16K");
        assert_eq!(tcr >> 16 & 0x3f, 16, "T1SZ for 48 bits");
        let va = TEXT + (64 << 20);
        t.map_page(root, va, RAM_BASE + 0x4000);
        let reference = explicit(16 | 16 << 16 | 2 << 14 | 1 << 30, root);
        assert_eq!(
            kva.translate(&t.ram, va + 0x3ff0),
            reference.translate(&t.ram, va + 0x3ff0).map_err(|fault| Error::Fault { va: va + 0x3ff0, fault })
        );
        assert_eq!(kva.translate(&t.ram, va + 0x3ff0), Ok(RAM_BASE + 0x7ff0));
        // 4K and 64K encode as the architecture says.
        assert_eq!(Kva::new(&layout(Some(root), 12), ENTRY).expect("ok").translation.tcr >> 30 & 3, 0b10);
        assert_eq!(Kva::new(&layout(Some(root), 16), ENTRY).expect("ok").translation.tcr >> 30 & 3, 0b11);
    }

    #[test]
    fn kimage_voffset_confirms_or_contradicts_the_load_address() {
        let mut t = Tables::new(12, 48);
        let root = t.page();
        let l = layout(Some(root), 12);
        let kva = Kva::new(&l, ENTRY).expect("ok");
        let va = TEXT + 0x1_0000;
        t.map_page(root, va & !0xfff, RAM_BASE + 0x10000);
        let slot = RAM_BASE + 0x10000 + (va & 0xfff);
        t.write_u64(slot, TEXT - ENTRY);
        assert_eq!(kva.check_voffset(&l, &t.ram), Ok(TEXT - ENTRY));
        t.write_u64(slot, TEXT - ENTRY - 0x20_0000);
        assert_eq!(kva.check_voffset(&l, &t.ram), Err(Error::VoffsetMismatch { expected: TEXT - ENTRY, actual: TEXT - ENTRY - 0x20_0000 }));
    }
}
