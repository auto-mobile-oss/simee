//! The guest kernel's function symbols, from `/proc/kallsyms` (`ffffffc008010000 T _text`, a
//! module's with ` [name]` after) or a `System.map` (the same lines, link-time addresses: add the
//! KASLR slide with [`Kallsyms::slid`]).
//!
//! Neither lists sizes, so a function runs to the next symbol. The core kernel's last one ends at
//! `_etext`; a module's last one covers at most [`MODULE_TAIL`] bytes, since nothing marks where
//! a module's text ends.

use std::collections::HashMap;
use std::sync::Arc;

/// How far past a module's last symbol an address still belongs to it.
pub const MODULE_TAIL: u64 = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Symbol {
    addr: u64,
    name: Arc<str>,
    /// The symbol after it in the same image, or where the image's text ends.
    end: u64,
}

/// The kernel's text symbols, in address order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Kallsyms {
    symbols: Vec<Symbol>,
}

/// Text symbols: local and global functions, and weak ones (`w`/`W`, which kallsyms gives
/// functions overridden by architecture code).
fn is_text(kind: &str) -> bool {
    matches!(kind, "t" | "T" | "w" | "W")
}

impl Kallsyms {
    /// Parses kallsyms or `System.map` text. Lines it can't read are skipped; a file with no text
    /// symbol, or whose addresses are all zero (kallsyms read without root under
    /// `kptr_restrict`), is an error.
    pub fn parse(text: &str) -> Result<Kallsyms, String> {
        // (address, name, module) for every text symbol, and where the core kernel's text ends.
        let mut raw: Vec<(u64, &str, Option<&str>)> = Vec::new();
        let (mut etext, mut lines, mut zero) = (None, 0usize, 0usize);
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let (Some(addr), Some(kind), Some(name)) = (parts.next(), parts.next(), parts.next()) else { continue };
            let Ok(addr) = u64::from_str_radix(addr, 16) else { continue };
            lines += 1;
            if addr == 0 {
                zero += 1;
                continue;
            }
            let module = parts.next().and_then(|m| m.strip_prefix('[')).and_then(|m| m.strip_suffix(']'));
            if name == "_etext" && module.is_none() {
                etext = Some(addr);
            }
            if is_text(kind) {
                raw.push((addr, name, module));
            }
        }
        if lines > 0 && zero == lines {
            return Err("every address is zero: read /proc/kallsyms as root (kptr_restrict hides them)".into());
        }
        if raw.is_empty() {
            return Err("no text symbols (expected lines like `ffffffc008010000 T _text`)".into());
        }
        raw.sort_by_key(|&(addr, ..)| addr);
        raw.dedup_by_key(|&mut (addr, ..)| addr);
        // Walked from the top, so each symbol meets the next one of its own image first.
        let mut next_in: HashMap<Option<&str>, u64> = HashMap::new();
        let mut symbols = Vec::with_capacity(raw.len());
        for &(addr, name, module) in raw.iter().rev() {
            let next = next_in.insert(module, addr);
            let end = match (module, next) {
                (None, Some(next)) => etext.filter(|&e| e > addr && e < next).unwrap_or(next),
                (None, None) => etext.filter(|&e| e > addr).unwrap_or(addr),
                (Some(_), Some(next)) => next,
                (Some(_), None) => addr.saturating_add(MODULE_TAIL),
            };
            let name: Arc<str> = match module {
                Some(m) => Arc::from(format!("{name} [{m}]")),
                None => Arc::from(name),
            };
            symbols.push(Symbol { addr, name, end });
        }
        symbols.reverse();
        Ok(Kallsyms { symbols })
    }

    /// The same symbols moved by `slide` bytes: a `System.map`'s link addresses where a running
    /// kernel randomized its base (KASLR).
    pub fn slid(&self, slide: i64) -> Kallsyms {
        let at = |a: u64| a.wrapping_add_signed(slide);
        let symbols = self.symbols.iter().map(|s| Symbol { addr: at(s.addr), name: s.name.clone(), end: at(s.end) }).collect();
        Kallsyms { symbols }
    }

    /// The address of a symbol by name (`_text`, for working out a slide).
    pub fn address_of(&self, name: &str) -> Option<u64> {
        self.symbols.iter().find(|s| &*s.name == name).map(|s| s.addr)
    }

    /// The function `addr` is in, and its start.
    pub fn lookup(&self, addr: u64) -> Option<(&Arc<str>, u64)> {
        let i = self.symbols.partition_point(|s| s.addr <= addr).checked_sub(1)?;
        let s = &self.symbols[i];
        (addr < s.end).then_some((&s.name, s.addr))
    }

    pub fn len(&self) -> usize {
        self.symbols.len()
    }

    pub fn is_empty(&self) -> bool {
        self.symbols.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KALLSYMS: &str = "\
ffffffc008000000 T _text
ffffffc008010000 t __do_softirq
ffffffc008010400 T el0_svc
ffffffc008010800 d some_data
ffffffc008010900 W arch_cpu_idle
ffffffc008011000 T _etext
ffffffc008011000 D _sdata
ffffffc001000000 t virtblk_probe\t[virtio_blk]
ffffffc001000200 t virtblk_remove\t[virtio_blk]
not a line
";

    fn name(k: &Kallsyms, addr: u64) -> Option<String> {
        k.lookup(addr).map(|(n, _)| n.to_string())
    }

    #[test]
    fn a_function_runs_to_the_next_text_symbol_and_the_last_to_etext() {
        let k = Kallsyms::parse(KALLSYMS).expect("parse");
        assert_eq!(name(&k, 0xffffffc008010000), Some("__do_softirq".into()));
        assert_eq!(name(&k, 0xffffffc0080103fc), Some("__do_softirq".into()));
        assert_eq!(k.lookup(0xffffffc008010404).map(|(_, start)| start), Some(0xffffffc008010400));
        // Data symbols don't cut a function short.
        assert_eq!(name(&k, 0xffffffc008010850), Some("el0_svc".into()));
        assert_eq!(name(&k, 0xffffffc008010ffc), Some("arch_cpu_idle".into()));
        assert_eq!(name(&k, 0xffffffc008011000), None, "past _etext");
        assert_eq!(name(&k, 0xffffffc007ffffff), None, "before the first symbol");
    }

    #[test]
    fn a_modules_symbols_carry_its_name_and_its_last_covers_a_page() {
        let k = Kallsyms::parse(KALLSYMS).expect("parse");
        assert_eq!(name(&k, 0xffffffc001000010), Some("virtblk_probe [virtio_blk]".into()));
        assert_eq!(name(&k, 0xffffffc001000200 + MODULE_TAIL - 4), Some("virtblk_remove [virtio_blk]".into()));
        assert_eq!(name(&k, 0xffffffc001000200 + MODULE_TAIL), None);
    }

    #[test]
    fn a_system_map_slides_to_where_kaslr_put_the_kernel() {
        let map = Kallsyms::parse(KALLSYMS).expect("parse");
        let base = map.address_of("_text").expect("_text");
        let live = map.slid(0x2_0000_0000);
        assert_eq!(live.address_of("_text"), Some(base + 0x2_0000_0000));
        assert_eq!(name(&live, 0xffffffc208010404), Some("el0_svc".into()));
        assert_eq!(name(&live, 0xffffffc008010404), None);
    }

    #[test]
    fn hidden_addresses_and_empty_files_are_errors() {
        let hidden = "0000000000000000 T _text\n0000000000000000 t foo\n";
        assert!(Kallsyms::parse(hidden).expect_err("hidden").contains("as root"));
        assert!(Kallsyms::parse("").expect_err("empty").contains("no text symbols"));
        assert!(Kallsyms::parse("ffff0000 D only_data\n").is_err());
    }
}
