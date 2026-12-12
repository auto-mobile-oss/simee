//! `am dumpheap -n <pid> <file>`: malloc_debug's `backtrace` heap dump of a process, as bionic
//! writes it (`write_malloc_leak_info` in `bionic/libc/malloc_debug`): the live allocations folded
//! into sites, one record per distinct stack and size, then the process's maps so the frames decode.
//!
//! ```text
//! Android Native Heap Dump v1.2
//!
//! Total memory: 233472
//! Allocation records: 3
//! Backtrace size: 16
//!
//! z 0  sz     4096  num   50  bt 0000007f872e305c 0000007f872e3028 0000007f8a1c40b4
//! z 1  sz       64  num    2  bt 0000007f8a1d2000
//!
//! MAPS
//! 7f872e3000-7f872e4000 r-xp 00001000 fe:01 1234  /data/app/x/lib/arm64/libleak.so
//!
//! END
//! ```
//!
//! `z` is 1 for an allocation made before the app forked from the zygote, `sz` the size of each
//! allocation, `num` how many are live, `bt` the pcs innermost first (a record names fewer than
//! `Backtrace size` of them). The dump has sizes and counts per stack but no pointers, so it answers
//! "where is the memory allocated from", never "who allocated this address" (docs/research/android-memory-tools.md,
//! "mem_history"). Frames are decoded to the mapping they fall in and the offset in its file, which
//! is what a symbolizer (`addr2line`, `llvm-symbolizer`) takes; the dump has no function names.

use std::collections::BTreeMap;

/// One mapping of the process: `start-end perms offset dev inode path`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub start: u64,
    pub end: u64,
    /// The file offset the mapping starts at.
    pub offset: u64,
    /// The file or `[anon:…]` name; `None` for an anonymous mapping.
    pub path: Option<String>,
}

/// One record: `count` live allocations of `size` bytes from one stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    /// Allocated before the app forked from the zygote.
    pub zygote: bool,
    pub size: u64,
    pub count: u64,
    /// Program counters, innermost first.
    pub frames: Vec<u64>,
}

/// A parsed dump.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dump {
    /// The title line's version (`1.2`).
    pub version: String,
    /// `Total memory`, as the dump says it.
    pub total_bytes: u64,
    /// `Allocation records`, as the dump says it.
    pub record_count: u64,
    pub sites: Vec<Site>,
    pub maps: Vec<Mapping>,
}

/// A frame decoded through the maps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub pc: u64,
    /// The mapping's path, `None` where no mapping holds the pc.
    pub image: Option<String>,
    /// The pc's offset in the image's file (`pc - start + offset`), `None` with no image.
    pub offset: Option<u64>,
}

/// Sites with one stack, whatever their sizes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stack {
    pub frames: Vec<Frame>,
    /// Live allocations from the stack.
    pub count: u64,
    pub bytes: u64,
    /// Of `count`, those made before the zygote forked.
    pub zygote_count: u64,
    /// `(size, count)` per distinct allocation size, the most bytes first.
    pub sizes: Vec<(u64, u64)>,
}

const TITLE: &str = "Android Native Heap Dump v";

/// Reads a dump. An error says what the text was instead, for a process malloc_debug isn't in
/// (`am dumpheap -n` then writes nothing or an error line).
pub fn parse(text: &str) -> Result<Dump, String> {
    let mut lines = text.lines();
    let first = lines.by_ref().map(str::trim).find(|l| !l.is_empty());
    let Some(version) = first.and_then(|l| l.strip_prefix(TITLE)) else {
        return Err(match first {
            Some(l) => format!("not a native heap dump (it starts `{}`)", l.chars().take(80).collect::<String>()),
            None => "the native heap dump is empty: the process has no malloc_debug backtraces on".to_owned(),
        });
    };
    let mut dump = Dump { version: version.trim().to_owned(), ..Dump::default() };
    let (mut header_records, mut in_maps, mut ended) = (false, false, false);
    for line in lines {
        let line = line.trim();
        if ended || line.is_empty() {
            continue;
        }
        if in_maps {
            if line == "END" {
                ended = true;
            } else if let Some(m) = mapping(line) {
                dump.maps.push(m);
            }
        } else if line == "MAPS" {
            in_maps = true;
        } else if let Some(n) = line.strip_prefix("Total memory:") {
            dump.total_bytes = n.trim().parse().map_err(|_| format!("bad `{line}`"))?;
        } else if let Some(n) = line.strip_prefix("Allocation records:") {
            dump.record_count = n.trim().parse().map_err(|_| format!("bad `{line}`"))?;
            header_records = true;
        } else if line.starts_with("z ") {
            dump.sites.push(site(line).ok_or_else(|| format!("bad record `{line}`"))?);
        }
    }
    if !header_records {
        return Err("the native heap dump has no `Allocation records:` line".into());
    }
    if !ended {
        return Err("the native heap dump is truncated: no END line (the process may have died while writing it)".into());
    }
    Ok(dump)
}

/// `z 0  sz  4096  num  50  bt <hex> <hex> …`.
fn site(line: &str) -> Option<Site> {
    let mut f = line.split_whitespace();
    let mut next = |key: &str| (f.next()? == key).then(|| f.next()).flatten();
    let zygote = next("z")?.parse::<u8>().ok()? != 0;
    let size = next("sz")?.parse().ok()?;
    let count = next("num")?.parse().ok()?;
    (f.next()? == "bt").then_some(())?;
    let mut frames = f.map(|h| u64::from_str_radix(h, 16).ok()).collect::<Option<Vec<_>>>()?;
    // The dump pads a short stack with zeros.
    while frames.last() == Some(&0) {
        frames.pop();
    }
    Some(Site { zygote, size, count, frames })
}

/// `7f872e300000-7f872e310000 r-xp 00001000 fe:01 1234  /path with spaces`.
fn mapping(line: &str) -> Option<Mapping> {
    let mut f = line.split_whitespace();
    let (start, end) = f.next()?.split_once('-')?;
    let _perms = f.next()?;
    let offset = u64::from_str_radix(f.next()?, 16).ok()?;
    let (_dev, _inode) = (f.next()?, f.next()?);
    let path = f.collect::<Vec<_>>().join(" ");
    Some(Mapping {
        start: u64::from_str_radix(start, 16).ok()?,
        end: u64::from_str_radix(end, 16).ok()?,
        offset,
        path: (!path.is_empty()).then_some(path),
    })
}

impl Dump {
    /// The sum of every site's `size * count`.
    pub fn live_bytes(&self) -> u64 {
        self.sites.iter().fold(0, |t, s| t.saturating_add(s.size.saturating_mul(s.count)))
    }

    /// `pc` through the maps.
    pub fn frame(&self, pc: u64) -> Frame {
        match self.maps.iter().find(|m| (m.start..m.end).contains(&pc)) {
            Some(m) => Frame { pc, image: m.path.clone(), offset: m.path.as_ref().and_then(|_| (pc - m.start).checked_add(m.offset)) },
            None => Frame { pc, image: None, offset: None },
        }
    }

    /// The sites folded by stack, most bytes first (ties by count, then the stack, so the order is
    /// fixed). A pointerless dump can't separate two allocations of one stack, which is why this is
    /// the finest answer.
    pub fn stacks(&self) -> Vec<Stack> {
        let mut by_stack: BTreeMap<&[u64], Vec<&Site>> = BTreeMap::new();
        for s in &self.sites {
            by_stack.entry(&s.frames).or_default().push(s);
        }
        let mut stacks: Vec<Stack> = by_stack
            .into_iter()
            .map(|(frames, sites)| {
                let mut sizes: BTreeMap<u64, u64> = BTreeMap::new();
                for s in &sites {
                    let n = sizes.entry(s.size).or_default();
                    *n = u64::saturating_add(*n, s.count);
                }
                let mut sizes: Vec<(u64, u64)> = sizes.into_iter().collect();
                sizes.sort_by_key(|&(size, count)| (std::cmp::Reverse(size.saturating_mul(count)), size));
                Stack {
                    frames: frames.iter().map(|&pc| self.frame(pc)).collect(),
                    count: sites.iter().fold(0, |t, s| t.saturating_add(s.count)),
                    bytes: sites.iter().fold(0, |t, s| t.saturating_add(s.size.saturating_mul(s.count))),
                    zygote_count: sites.iter().filter(|s| s.zygote).fold(0, |t, s| t.saturating_add(s.count)),
                    sizes,
                }
            })
            .collect();
        stacks.sort_by_key(|s| (std::cmp::Reverse(s.bytes), std::cmp::Reverse(s.count)));
        stacks
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DUMP: &str = include_str!("../../testdata/androidmem/native-heap-api35.txt");
    /// A real `am dumpheap -n` of the leak app (`crates/sim-android/testdata/leakapp`) launched with
    /// `malloc_stack_logging` on an API 35 `google_apis` AVD (#698), trimmed (see the README).
    const CAPTURED: &str = include_str!("../../testdata/androidmem/native-heap-api35-captured.txt");

    #[test]
    fn a_dump_reads_its_header_sites_and_maps() {
        let d = parse(DUMP).expect("parse");
        assert_eq!((d.version.as_str(), d.total_bytes, d.record_count), ("1.2", 488_064, 6));
        assert_eq!(d.sites.len(), 6);
        assert_eq!(
            d.sites[0],
            Site { zygote: true, size: 4096, count: 50, frames: vec![0x7f872e305c, 0x7f872e3028, 0x7f8a1c40b4, 0x7f8a1c5e10] }
        );
        assert_eq!(d.maps.len(), 4);
        assert_eq!(d.maps[0].path.as_deref(), Some("/data/app/~~x/com.rl01.leak-y/base.apk!/lib/arm64-v8a/libleak.so"));
        assert_eq!(d.maps[2].path.as_deref(), Some("[anon:scudo:primary]"));
        assert_eq!(d.maps[3].path, None);
        assert_eq!(d.live_bytes(), 4096 * 50 + 8192 * 3 + 8192 * 27 + 64 * 2 + 4096 * 9 + 128 * 4);
    }

    #[test]
    fn frames_decode_to_an_image_and_a_file_offset() {
        let d = parse(DUMP).expect("parse");
        let f = d.frame(0x7f872e305c);
        assert_eq!(f.image.as_deref(), Some("/data/app/~~x/com.rl01.leak-y/base.apk!/lib/arm64-v8a/libleak.so"));
        assert_eq!(f.offset, Some(0x7f872e305c - 0x7f872e3000 + 0x1000));
        assert_eq!(d.frame(0x10), Frame { pc: 0x10, image: None, offset: None });
        // An anonymous mapping holds the pc but has no file to offset into.
        let anon = d.frame(0x7f90000010);
        assert_eq!((anon.image, anon.offset), (None, None));
    }

    #[test]
    fn stacks_fold_sizes_and_order_by_bytes() {
        let d = parse(DUMP).expect("parse");
        let s = d.stacks();
        // leakB's stack: 8192 x 3 and 8192 x 27 are one stack's two records.
        assert_eq!((s[0].bytes, s[0].count, s[0].sizes.clone()), (8192 * 30, 30, vec![(8192, 30)]));
        assert_eq!((s[1].bytes, s[1].count, s[1].zygote_count), (4096 * 50, 50, 50));
        assert!(s.windows(2).all(|w| w[0].bytes >= w[1].bytes));
        assert_eq!(s.iter().map(|x| x.bytes).sum::<u64>(), d.live_bytes());
        let mixed = s.iter().find(|x| x.sizes.len() > 1).expect("a stack with two sizes");
        assert_eq!(mixed.sizes, vec![(4096, 9), (128, 4)]);
    }

    #[test]
    fn a_captured_dump_has_the_leak_apps_4096_by_50_site() {
        let d = parse(CAPTURED).expect("parse");
        assert_eq!((d.version.as_str(), d.total_bytes, d.record_count), ("1.2", 12_523_557, 15));
        assert_eq!(d.sites.len(), 15);
        // The record the device run asserts: 50 live blocks of 4096 bytes, from before the fork.
        let leak_a = d.sites.iter().find(|s| s.size == 4096 && s.count == 50).expect("the 4096 x 50 site");
        assert!(leak_a.zygote);
        assert_eq!(leak_a.frames, vec![0x77_7dec_c61c, 0x74_d9be_505c, 0x74_d9be_5028, 0x74_de17_8f70, 0x74_de57_e408]);
        let stacks = d.stacks();
        let a = stacks.iter().find(|s| s.bytes == 4096 * 50).expect("leakA's stack");
        assert_eq!((a.count, a.zygote_count, a.sizes.clone()), (50, 50, vec![(4096, 50)]));
        // Innermost first: libc's malloc, then libleak.so at +0x405c and +0x4028 in the file.
        let image = |f: &Frame| f.image.as_deref().map(|p| p.rsplit('/').next().unwrap_or(p).to_owned());
        assert_eq!(image(&a.frames[0]).as_deref(), Some("libc.so"));
        assert_eq!((image(&a.frames[1]).as_deref(), a.frames[1].offset), (Some("libleak.so"), Some(0x405c)));
        assert_eq!((image(&a.frames[2]).as_deref(), a.frames[2].offset), (Some("libleak.so"), Some(0x4028)));
        assert_eq!(image(&a.frames[3]).as_deref(), Some("libart.so"));
    }

    #[test]
    fn a_captured_dump_has_the_8192_site_whose_records_fold_into_one_stack() {
        let d = parse(CAPTURED).expect("parse");
        // One leak stays reachable, so the capture has 29 live blocks, in two records (1 and 29).
        let b = d.stacks().into_iter().find(|s| s.sizes == vec![(8192, 30)]).expect("leakB's stack");
        assert_eq!((b.count, b.bytes), (30, 8192 * 30));
        assert_eq!((b.frames[1].offset, b.frames[2].offset), (Some(0x40d0), Some(0x409c)));
        assert!(b.frames[1].image.as_deref().is_some_and(|p| p.ends_with("/lib/arm64/libleak.so")));
    }

    #[test]
    fn a_captured_dump_orders_stacks_by_bytes_and_keeps_its_header_apart_from_the_trim() {
        let d = parse(CAPTURED).expect("parse");
        let s = d.stacks();
        assert!(s.windows(2).all(|w| w[0].bytes >= w[1].bytes));
        assert_eq!(s.iter().map(|x| x.bytes).sum::<u64>(), d.live_bytes());
        // The header's total is the whole process's; the trim keeps 15 of its 11 765 records.
        assert!(d.live_bytes() < d.total_bytes);
        assert_eq!(s[0].bytes, 375_080);
        assert_eq!(d.maps.iter().filter(|m| m.path.as_deref().is_some_and(|p| p.ends_with("/libleak.so"))).count(), 3);
        // Every captured pc is in a kept mapping or has none (the trim dropped the others').
        assert!(d.frame(0x77_7dec_c61c).image.is_some());
    }

    #[test]
    fn what_is_not_a_dump_says_so() {
        assert!(parse("").is_err_and(|e| e.contains("malloc_debug")));
        assert!(parse("Unable to dump native heap\n").is_err_and(|e| e.contains("not a native heap dump")));
        let cut = DUMP.split("\nEND").next().expect("text");
        assert!(parse(cut).is_err_and(|e| e.contains("truncated")));
        assert!(parse(&DUMP.replace("z 0  sz       64", "z 0  sz       xx")).is_err_and(|e| e.contains("bad record")));
        assert!(parse("Android Native Heap Dump v1.2\n\nEND\n").is_err_and(|e| e.contains("Allocation records")));
    }

    #[test]
    fn malformed_numbers_never_panic() {
        let max = u64::MAX;
        let text = format!(
            "Android Native Heap Dump v1.2\n\nTotal memory: 0\nAllocation records: 3\n\n\
             z 0  sz {max}  num {max}  bt {max:x} 10\nz 1  sz {max}  num 2  bt 10\nz 0  sz 8  num {max}  bt 10\n\
             MAPS\n{max:x}-{max:x} r-xp {max:x} 00:00 0 /lib/x.so\n0-{max:x} r-xp {max:x} 00:00 0 /lib/y.so\nEND\n"
        );
        let d = parse(&text).expect("parse");
        assert_eq!(d.live_bytes(), max);
        assert!(d.stacks().iter().all(|s| s.bytes == max || s.bytes > 0));
        // A pc whose offset in the file overflows has an image and no offset.
        assert_eq!(d.frame(0x10), Frame { pc: 0x10, image: Some("/lib/y.so".into()), offset: None });
        // Garbage in every position is an error or a dump, never a panic.
        for cut in 0..text.len().min(400) {
            if text.is_char_boundary(cut) {
                let _ = parse(&text[..cut]);
                let _ = parse(&text[cut..]);
            }
        }
        for junk in ["z", "z 0 sz", "z 0 sz 1 num 1 bt zz", "z 0 sz -1 num 1 bt 1", "z 9999 sz 1 num 1 bt 1"] {
            let _ = parse(&format!("Android Native Heap Dump v1.2\nAllocation records: 1\n{junk}\nMAPS\nEND\n"));
        }
    }

    #[test]
    fn an_empty_dump_has_no_sites() {
        let d = parse("Android Native Heap Dump v1.2\n\nTotal memory: 0\nAllocation records: 0\nBacktrace size: 16\n\nMAPS\n\nEND\n")
            .expect("empty");
        assert_eq!((d.sites.len(), d.stacks().len(), d.live_bytes()), (0, 0, 0));
    }
}
