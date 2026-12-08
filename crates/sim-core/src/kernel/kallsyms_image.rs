//! The compressed kallsyms tables of a raw kernel image, which give every symbol's link address
//! with no root and no running guest (`kernel/kallsyms.c`, `scripts/kallsyms.c`; vmlinux-to-elf
//! does the same). With `CONFIG_KALLSYMS_ALL` that includes data such as `init_task`.
//!
//! In the image the tables sit in this order, and each is found from the one before it:
//!
//! 1. `kallsyms_token_table`: 256 NUL-terminated strings, the expansions of the 256 byte values.
//!    Bytes no name uses expand to themselves, so the digits `0`..`9` come out as `0\0 1\0 ... 9\0`,
//!    a pattern to search for. `kallsyms_token_index` (256 `u16` offsets into it) follows and is
//!    checked against it.
//! 2. `kallsyms_names` (before the token table): entries of a length byte (two when its top bit is
//!    set) then tokens; the first expanded byte is the symbol's type letter. Just before it is
//!    `kallsyms_num_syms`, and just after it `kallsyms_markers`, the names offset of every 256th
//!    entry, which is how a candidate for the names table is confirmed.
//! 3. The addresses: `kallsyms_offsets` (`u32`s from `kallsyms_relative_base`, the 8 bytes before
//!    `kallsyms_num_syms`) or, on older kernels, absolute `kallsyms_addresses`.
//!
//! That is the order up to Linux 6.3. From 6.4 (`scripts/kallsyms.c`, "change the output order")
//! only the addresses move: `kallsyms_num_syms`, names, markers, token table and token index come
//! first, then `kallsyms_offsets` (or `kallsyms_addresses`), `kallsyms_relative_base` and
//! `kallsyms_seqs_of_names`, each `.balign 8`. So `num_syms` is before the names in both, and the
//! addresses are looked for in both places, each candidate checked by [`plausible`]. Older kernels
//! also widen `num_syms` and the markers to 8 bytes; the search tolerates that.

use std::collections::HashMap;

use super::{find_bytes, u16_at, u32_at, u64_at};

/// How far before the token table the names are looked for.
const SEARCH_BACK: usize = 48 << 20;
/// A kernel pointer's top 16 bits.
const KERNEL_TOP: u64 = 0xffff;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sym {
    /// The link address (before any KASLR slide).
    pub addr: u64,
    /// `T`, `t`, `D`, `d`, `B`, `b`, `R`, `r`, `A`... as `nm` prints them.
    pub kind: char,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    /// `kallsyms_relative_base`, on a kernel that has one. `Some(0)` is a kernel whose loader fills
    /// the slot in at boot (4.14): `addr` is then the offset from the base, and `_text`, which is
    /// the base, is at offset 0 or the one every address is relative to.
    pub relative_base: Option<u64>,
    pub syms: Vec<Sym>,
}

impl Table {
    /// Reads the tables out of `image`.
    pub fn parse(image: &[u8]) -> Result<Table, String> {
        let candidates = find_tokens(image);
        let mut error = "no kallsyms token table in the image";
        for tokens in &candidates {
            let Some(names) = find_names(image, tokens) else {
                error = "no kallsyms names table in the image";
                continue;
            };
            let Some((relative_base, addrs)) = find_addresses(image, &names, tokens) else {
                error = "no kallsyms address table in the image";
                continue;
            };
            return Table::decode(image, tokens, &names, relative_base, &addrs);
        }
        Err(error.into())
    }

    fn decode(image: &[u8], tokens: &Tokens, names: &Names, relative_base: Option<u64>, addrs: &[u64]) -> Result<Table, String> {
        let mut syms = Vec::with_capacity(names.count);
        let mut at = names.start;
        for &addr in addrs {
            let (len, head) = entry_len(image, at).ok_or("a kallsyms name is cut")?;
            let body = image.get(at + head..at + head + len).ok_or("a kallsyms name is cut")?;
            at += head + len;
            let mut text: Vec<u8> = Vec::with_capacity(len * 2);
            for &b in body {
                text.extend(tokens.expand(image, b));
            }
            let Some((&kind, name)) = text.split_first() else { continue };
            syms.push(Sym { addr, kind: kind as char, name: String::from_utf8_lossy(name).into_owned() });
        }
        Ok(Table { relative_base, syms })
    }

    /// The first symbol called `name`.
    pub fn find(&self, name: &str) -> Option<&Sym> {
        self.syms.iter().find(|s| s.name == name)
    }

    /// Several symbols at once (one pass), by name.
    pub fn find_all<'a>(&'a self, names: &[&str]) -> HashMap<String, &'a Sym> {
        let mut out = HashMap::new();
        for s in &self.syms {
            if names.contains(&s.name.as_str()) {
                out.entry(s.name.clone()).or_insert(s);
            }
        }
        out
    }
}

struct Tokens {
    /// Offset of the token table in the image.
    table: usize,
    /// Each byte value's offset in the table.
    index: [u16; 256],
    /// Where `kallsyms_token_index` ends.
    index_end: usize,
}

impl Tokens {
    fn expand<'a>(&self, image: &'a [u8], b: u8) -> &'a [u8] {
        let from = self.table + self.index[b as usize] as usize;
        let s = &image[from..];
        &s[..s.iter().position(|&c| c == 0).unwrap_or(0)]
    }
}

/// Every token table the image seems to hold: other identity-mapped byte tables look like one, so
/// a table must also have real (multi-byte) tokens, and the caller tries each in turn.
fn find_tokens(image: &[u8]) -> Vec<Tokens> {
    let mut found = Vec::new();
    const DIGITS: &[u8] = b"0\x001\x002\x003\x004\x005\x006\x007\x008\x009\x00";
    let mut from = 0;
    while let Some(d) = find_bytes(image, DIGITS, from) {
        from = d + 1;
        // Entries 58..=255 follow the digits.
        let mut end = d + DIGITS.len();
        let mut ok = true;
        for _ in 58..256 {
            match image.get(end..).and_then(|s| s.iter().position(|&c| c == 0)) {
                Some(n) if n <= 16 => end += n + 1,
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if !ok {
            continue;
        }
        // The index follows after alignment padding (a few bytes, or a few hundred on 4.14).
        for q in (end..=end + leading_zeros(image, end)).filter(|q| q % 2 == 0) {
            let mut index = [0u16; 256];
            for (i, slot) in index.iter_mut().enumerate() {
                let Some(v) = u16_at(image, q + 2 * i) else { break };
                *slot = v;
            }
            let Some(table) = d.checked_sub(index[48] as usize) else { continue };
            if index[0] != 0 {
                continue;
            }
            // Every entry runs to the next one's offset; the last to the end found above.
            let valid = (0..256).all(|i| {
                let from = table + index[i] as usize;
                let stop = if i == 255 { end } else { table + index[i + 1] as usize };
                image.get(from..stop).is_some_and(|s| s.last() == Some(&0) && !s[..s.len() - 1].contains(&0))
            });
            let multi = (0..255).filter(|&i| index[i + 1] - index[i] > 2).count();
            if valid && multi >= 8 {
                found.push(Tokens { table, index, index_end: q + 512 });
            }
        }
    }
    found
}

/// (payload length, bytes of length prefix) of the name entry at `at`.
fn entry_len(image: &[u8], at: usize) -> Option<(usize, usize)> {
    let b = *image.get(at)? as usize;
    if b & 0x80 == 0 { Some((b, 1)) } else { Some(((b & 0x7f) | (*image.get(at + 1)? as usize) << 7, 2)) }
}

struct Names {
    start: usize,
    count: usize,
    /// Where `kallsyms_num_syms` sits.
    num_syms_at: usize,
}

/// Zero bytes from `at`, at most 512.
fn leading_zeros(image: &[u8], at: usize) -> usize {
    image.get(at..).map_or(0, |s| s.iter().take(512).take_while(|&&b| b == 0).count())
}

/// `num_syms` sits right before the names in every order.
fn find_names(image: &[u8], tokens: &Tokens) -> Option<Names> {
    let end = tokens.table;
    let lo = end.saturating_sub(SEARCH_BACK);
    let mut p = end & !3;
    while p > lo {
        p -= 4;
        let n = u32_at(image, p)? as usize;
        let span = end - p;
        // Each entry takes a few bytes, plus its marker and sequence share.
        if !(1000..4_000_000).contains(&n) || span / n < 3 || span / n > 64 {
            continue;
        }
        // The names follow `num_syms` after its padding (its upper half when it is 8 bytes wide,
        // and on 4.14 up to the next 256-byte boundary); no entry starts with a zero length.
        let start = p + 4 + leading_zeros(image, p + 4);
        if walk(image, start, n, end).is_some_and(|e| markers_match(image, start, n, e, end)) {
            return Some(Names { start, count: n, num_syms_at: p });
        }
    }
    None
}

/// Walks `n` name entries from `start`; where they end, if all fit before `limit`.
fn walk(image: &[u8], start: usize, n: usize, limit: usize) -> Option<usize> {
    let mut at = start;
    for _ in 0..n {
        let (len, head) = entry_len(image, at)?;
        if len == 0 {
            return None;
        }
        at += head + len;
        if at > limit {
            return None;
        }
    }
    Some(at)
}

/// Whether the markers after `names_end` give the offset of every 256th entry.
fn markers_match(image: &[u8], start: usize, n: usize, names_end: usize, limit: usize) -> bool {
    let count = n.div_ceil(256);
    // The markers follow the names after alignment padding, which their own leading zero may extend.
    let run = leading_zeros(image, names_end);
    for width in [4usize, 8] {
        for m in (names_end..=names_end + run).filter(|m| m % width == 0) {
            if m + count * width > limit {
                continue;
            }
            let (mut at, mut ok) = (start, true);
            for i in 0..count {
                let want = at - start;
                let got =
                    if width == 4 { u32_at(image, m + i * 4).map(|v| v as usize) } else { u64_at(image, m + i * 8).map(|v| v as usize) };
                if got != Some(want) {
                    ok = false;
                    break;
                }
                for _ in 0..256.min(n - i * 256) {
                    let Some((len, head)) = entry_len(image, at) else { return false };
                    at += head + len;
                }
            }
            if ok {
                return true;
            }
        }
    }
    false
}

/// How many addresses are lower than the one before: symbols are sorted, bar a few.
fn descents(addrs: &[u64]) -> usize {
    addrs.windows(2).filter(|w| w[1] < w[0]).count()
}

/// `Some(descents)` when `addrs` look like a kernel's symbol table: nearly all kernel pointers,
/// nearly sorted.
fn plausible(addrs: &[u64]) -> Option<usize> {
    let good = addrs.iter().filter(|&&a| a >> 48 == KERNEL_TOP).count();
    let d = descents(addrs);
    (!addrs.is_empty() && good * 10 >= addrs.len() * 9 && d * 50 <= addrs.len()).then_some(d)
}

/// Reads `n` offsets at `offsets_at` against the base at `base_at`: arm64 adds the offset; kernels
/// with `KALLSYMS_ABSOLUTE_PERCPU` keep a non-negative one as itself and a negative one as
/// `base - 1 - offset`. The better-sorted reading that looks like kernel pointers, with its
/// score.
fn relative(image: &[u8], offsets_at: usize, base_at: usize, n: usize) -> Option<((usize, u64), u64, Vec<u64>)> {
    let base = u64_at(image, base_at)?;
    let raw: Vec<u32> = (0..n).map(|i| u32_at(image, offsets_at + 4 * i)).collect::<Option<_>>()?;
    if base == 0 {
        // A relocatable kernel before the loader fills the slot in (4.14 keeps its value in the relocation table): the
        // offsets are from the base, whatever it turns out to be. Taken only when nothing else fits.
        let addrs: Vec<u64> = raw.iter().map(|&o| u64::from(o)).collect();
        let (min, max) = (addrs.iter().min()?, addrs.iter().max()?);
        return (descents(&addrs) * 50 <= n && max > min).then_some(((descents(&addrs), u64::MAX), 0, addrs));
    }
    if base >> 48 != KERNEL_TOP {
        return None;
    }
    let plain: Vec<u64> = raw.iter().map(|&o| base.wrapping_add(u64::from(o))).collect();
    let percpu: Vec<u64> = raw
        .iter()
        .map(|&o| if (o as i32) >= 0 { u64::from(o) } else { base.wrapping_sub(1).wrapping_sub(i64::from(o as i32) as u64) })
        .collect();
    [plain, percpu]
        .into_iter()
        .filter_map(|addrs| {
            let d = plausible(&addrs)?;
            // Fewest descents, then the narrowest range: padding read as an offset is an outlier.
            let span = addrs.iter().max().unwrap_or(&0) - addrs.iter().min().unwrap_or(&0);
            Some(((d, span), base, addrs))
        })
        .min_by_key(|c| c.0)
}

fn find_addresses(image: &[u8], names: &Names, tokens: &Tokens) -> Option<(Option<u64>, Vec<u64>)> {
    let (n, p) = (names.count, names.num_syms_at);
    let mut best: Option<((usize, u64), u64, Vec<u64>)> = None;
    let mut consider = |c: Option<((usize, u64), u64, Vec<u64>)>| {
        if let Some(c) = c
            && best.as_ref().is_none_or(|b| c.0 < b.0)
        {
            best = Some(c);
        }
    };
    // Before 6.4: n u32 offsets, 0 or 4 bytes of padding to the base's 8-byte alignment, the
    // 8-byte base, then num_syms.
    if let Some(base_at) = p.checked_sub(8) {
        for pad in [0, 4] {
            if let Some(offsets) = base_at.checked_sub(pad + 4 * n) {
                consider(relative(image, offsets, base_at, n));
            }
        }
    }
    // From 6.4: offsets after the token index, then the base.
    let offsets = tokens.index_end.next_multiple_of(8);
    consider(relative(image, offsets, (offsets + 4 * n).next_multiple_of(8), n));
    if let Some((_, base, addrs)) = best {
        return Some((Some(base), addrs));
    }
    // Absolute: n u64 addresses just before num_syms, or after the token index.
    for from in [p.checked_sub(8 * n), Some(tokens.index_end.next_multiple_of(8))].into_iter().flatten() {
        let abs: Option<Vec<u64>> = (0..n).map(|i| u64_at(image, from + 8 * i)).collect();
        if let Some(abs) = abs
            && plausible(&abs).is_some()
        {
            return Some((None, abs));
        }
    }
    None
}

/// Builds kallsyms tables for tests, here and in `layout`.
pub mod testing {
    /// The layout variants a kernel version chooses.
    #[derive(Clone, Copy)]
    pub struct Options {
        /// `kallsyms_offsets` and a base; otherwise absolute addresses.
        pub relative: bool,
        /// 8-byte `num_syms` and markers (4.x).
        pub wide: bool,
        /// The 6.4+ order: `num_syms`, names, markers, tokens, then the addresses and
        /// `kallsyms_seqs_of_names` after `kallsyms_token_index`.
        pub after: bool,
    }

    /// Two-byte tokens the writer uses, at byte values 1..=10.
    const PAIRS: [&[u8; 2]; 10] = [b"ta", b"_s", b"ru", b"in", b"it", b"fn", b"_t", b"sy", b"at", b"ar"];

    fn align(v: &mut Vec<u8>, to: usize) {
        while !v.len().is_multiple_of(to) {
            v.push(0);
        }
    }

    fn encode(text: &[u8]) -> Vec<u8> {
        let (mut out, mut i) = (Vec::new(), 0);
        while i < text.len() {
            match text.get(i..i + 2).and_then(|p| PAIRS.iter().position(|q| &q[..] == p)) {
                Some(k) => {
                    out.push(k as u8 + 1);
                    i += 2;
                }
                None => {
                    out.push(text[i]);
                    i += 1;
                }
            }
        }
        out
    }

    /// Image bytes holding the tables for `syms` (sorted by address), after `lead` bytes of junk.
    pub fn build(syms: &[(u64, char, &str)], opts: Options, lead: usize, base: u64) -> Vec<u8> {
        let mut v = vec![0xaa; lead];
        align(&mut v, 8);
        let n = syms.len() as u64;
        let addresses = |v: &mut Vec<u8>| {
            if opts.relative {
                for &(a, _, _) in syms {
                    v.extend(((a - base) as u32).to_le_bytes());
                }
                align(v, 8);
                v.extend(base.to_le_bytes());
            } else {
                for &(a, _, _) in syms {
                    v.extend(a.to_le_bytes());
                }
            }
        };
        let num_syms = |v: &mut Vec<u8>| {
            v.extend(if opts.wide { n.to_le_bytes().to_vec() } else { (n as u32).to_le_bytes().to_vec() });
        };
        if !opts.after {
            addresses(&mut v);
        }
        num_syms(&mut v);
        align(&mut v, if opts.wide { 8 } else { 4 });
        let names_start = v.len();
        let mut marks = Vec::new();
        for (i, &(_, kind, name)) in syms.iter().enumerate() {
            if i % 256 == 0 {
                marks.push(v.len() - names_start);
            }
            let mut text = vec![kind as u8];
            text.extend(name.as_bytes());
            let enc = encode(&text);
            if enc.len() < 0x80 {
                v.push(enc.len() as u8);
            } else {
                v.push((enc.len() & 0x7f) as u8 | 0x80);
                v.push((enc.len() >> 7) as u8);
            }
            v.extend(enc);
        }
        align(&mut v, if opts.wide { 8 } else { 4 });
        for m in marks {
            if opts.wide {
                v.extend((m as u64).to_le_bytes());
            } else {
                v.extend((m as u32).to_le_bytes());
            }
        }
        let table_at = v.len();
        let mut index = Vec::new();
        for b in 0..=255u8 {
            index.push((v.len() - table_at) as u16);
            match b {
                1..=10 => v.extend(PAIRS[b as usize - 1]),
                0 => {}
                _ => v.push(b),
            }
            v.push(0);
        }
        align(&mut v, 2);
        for i in index {
            v.extend(i.to_le_bytes());
        }
        if opts.after {
            align(&mut v, 8);
            addresses(&mut v);
            v.extend(vec![0x11; 3 * syms.len()]);
        }
        v.extend(vec![0xbb; 32]);
        v
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::testing::{Options, build};
    use super::*;

    const BASE: u64 = 0xffff_ffc0_8000_0000;

    fn syms(n: usize) -> Vec<(u64, char, String)> {
        let mut v = vec![(BASE, 'T', "_text".to_owned())];
        for i in 0..n {
            v.push((BASE + 0x1000 + i as u64 * 0x40, if i % 7 == 0 { 'D' } else { 't' }, format!("init_task_sym{i}_start")));
        }
        v.push((BASE + 0x40_0000, 'D', "init_task".into()));
        v.push((BASE + 0x40_1000, 'b', "x".repeat(200)));
        v
    }

    fn table(opts: Options, lead: usize, n: usize) -> (Vec<u8>, Vec<(u64, char, String)>) {
        let s = syms(n);
        let refs: Vec<(u64, char, &str)> = s.iter().map(|(a, k, n)| (*a, *k, n.as_str())).collect();
        (build(&refs, opts, lead, BASE), s)
    }

    fn check(opts: Options, lead: usize, n: usize) {
        let (image, want) = table(opts, lead, n);
        let got = Table::parse(&image).unwrap();
        assert_eq!(got.relative_base, opts.relative.then_some(BASE));
        assert_eq!(got.syms.len(), want.len());
        for (g, (a, k, name)) in got.syms.iter().zip(&want) {
            assert_eq!((g.addr, g.kind, g.name.as_str()), (*a, *k, name.as_str()));
        }
        assert_eq!(got.find("init_task").unwrap().addr, BASE + 0x40_0000);
        assert_eq!(got.find("nope"), None);
    }

    #[test]
    fn relative_tables_before_6_4() {
        check(Options { relative: true, wide: false, after: false }, 100, 1500);
        // Counts of both parities: an odd one pads the offsets to the base's alignment.
        check(Options { relative: true, wide: false, after: false }, 8, 1201);
    }

    #[test]
    fn tables_in_the_6_4_order_follow_the_token_index() {
        // 6.4 and later: num_syms, names, markers, token table and index, then the addresses.
        check(Options { relative: true, wide: false, after: true }, 3, 2600);
        check(Options { relative: true, wide: false, after: true }, 40, 1201);
        check(Options { relative: false, wide: false, after: true }, 9, 1500);
    }

    #[test]
    fn absolute_wide_tables_of_an_old_kernel() {
        check(Options { relative: false, wide: true, after: false }, 77, 1200);
    }

    #[test]
    fn a_base_the_loader_fills_in_reads_as_offsets() {
        // 4.14 keeps the relative base in its relocation table: the slot is zero in the file.
        let (mut image, want) = table(Options { relative: true, wide: true, after: false }, 0, 1200);
        let at = image.windows(8).position(|w| w == BASE.to_le_bytes()).unwrap();
        image[at..at + 8].fill(0);
        let got = Table::parse(&image).unwrap();
        assert_eq!(got.relative_base, Some(0));
        assert_eq!(got.syms.len(), want.len());
        assert_eq!(got.syms[0].name, "_text");
        for (g, (a, _, _)) in got.syms.iter().zip(&want) {
            assert_eq!(g.addr, a - BASE);
        }
    }

    #[test]
    fn long_names_use_the_two_byte_length() {
        let (image, _) = table(Options { relative: true, wide: false, after: false }, 0, 1100);
        let got = Table::parse(&image).unwrap();
        assert_eq!(got.syms.last().unwrap().name, "x".repeat(200));
    }

    #[test]
    fn find_all_takes_the_first_of_each_name() {
        let (image, _) = table(Options { relative: true, wide: false, after: false }, 0, 1100);
        let got = Table::parse(&image).unwrap();
        let found = got.find_all(&["_text", "init_task", "missing"]);
        assert_eq!(found.len(), 2);
        assert_eq!(found["_text"].addr, BASE);
    }

    #[test]
    fn images_without_the_tables_are_errors() {
        assert!(Table::parse(&[0; 4096]).unwrap_err().contains("token table"));
        let (image, _) = table(Options { relative: true, wide: false, after: false }, 0, 1100);
        // Tokens present but the count wrong: the markers no longer follow the names.
        let n = 1103u32;
        let p = image.windows(4).position(|w| w == n.to_le_bytes()).unwrap();
        let mut bad = image.clone();
        bad[p..p + 4].copy_from_slice(&(n + 1).to_le_bytes());
        assert!(Table::parse(&bad).unwrap_err().contains("names"));
        // Names intact but the addresses aren't kernel pointers.
        let mut low = image;
        low[p - 8..p].copy_from_slice(&5u64.to_le_bytes());
        assert!(Table::parse(&low).unwrap_err().contains("address"));
    }
}
