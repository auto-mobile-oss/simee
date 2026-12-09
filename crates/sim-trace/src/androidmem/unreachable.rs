//! `dumpsys meminfo --unreachable <pkg>`: libmemunreachable's report of native allocations nothing
//! points at. The text is `UnreachableMemoryInfo::ToString` and `Leak::ToString` in AOSP's
//! `system/memory/libmemunreachable/MemUnreachable.cpp`:
//!
//! ```text
//!  Unreachable memory
//!   512 bytes in 2 unreachable allocations
//!   ABI: 'arm64'
//!
//!   320 bytes unreachable at 71d37787d0
//!    [referencing N unreachable bytes in M allocation(s)]
//!    [and N similar unreachable bytes in M allocation(s)]
//!    [referencing N unreachable bytes in M allocation(s)]
//!    first 20 bytes of contents:   (or `contents:`)
//!    71d37787d0: 00 00 … ................
//! ```
//!
//! then, when malloc_debug backtraces are on, a frame per line, from `backtrace::FormatFrame`:
//!
//! ```text
//!    #00 pc 0000000000012345  /apex/com.android.runtime/lib64/bionic/libc.so (malloc+16)
//!    #01 pc 00000000000a1b2c  /data/app/~~x/com.example-y/base.apk!libfoo.so (offset 0x1000) (Foo::bar(int)+20) (BuildId: ab12)
//! ```
//!
//! (the symbol, the `offset`, the build id and the image are each optional, and an app's image may have
//! spaces: `[anon:scudo:primary]`). The report names at most
//! the 100 largest leaks (`Debug.getUnreachableMemory(100, …)`), while its summary counts all.

/// One leak the report names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Leak {
    /// Hex, without `0x`, as printed.
    pub address: String,
    /// The allocation's size (an upper bound).
    pub size: u64,
    /// What it points at that nothing else does.
    pub referenced_bytes: u64,
    pub referenced_count: u64,
    /// Other leaks with the same backtrace, folded into this one (only with backtraces).
    pub similar_bytes: u64,
    pub similar_count: u64,
    /// Where it was allocated, innermost frame first; empty without backtraces.
    pub stack: Vec<Frame>,
}

/// One backtrace frame of a leak.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    /// The frame's pc as `0x<hex>`, as printed (a file offset into the image for a mapped one).
    pub address: String,
    /// The function, without its `+offset`; `""` when the report names none (no symbols in the image).
    pub symbol: String,
    /// The mapping the pc is in.
    pub image: Option<String>,
}

/// The last `( … )` group of `text` (parentheses inside nest, as a C++ signature's do) and what
/// precedes it.
fn trailing_group(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_end();
    let mut depth = 0usize;
    if !text.ends_with(')') {
        return None;
    }
    for (i, c) in text.char_indices().rev() {
        match c {
            ')' => depth += 1,
            '(' => {
                depth -= 1;
                if depth == 0 {
                    return Some((text[..i].trim_end(), &text[i + 1..text.len() - 1]));
                }
            }
            _ => {}
        }
    }
    None
}

/// `#00 pc 0000000000012345  /system/lib64/libc.so (malloc+16)` as a frame.
fn frame(line: &str) -> Option<Frame> {
    let (_, rest) = line.split_once(" pc ")?;
    let (address, rest) = rest.trim_start().split_once(' ').unwrap_or((rest.trim(), ""));
    if address.is_empty() || !address.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut rest = rest.trim();
    if let Some((before, _)) = trailing_group(rest).filter(|(_, g)| g.starts_with("BuildId:")) {
        rest = before;
    }
    let mut symbol = String::new();
    if let Some((before, group)) = trailing_group(rest).filter(|(_, g)| !g.starts_with("offset ") && *g != "deleted") {
        // Only a group after the image is a symbol: an image that is itself `(deleted)` has none.
        if !before.is_empty() {
            symbol = group
                .rsplit_once('+')
                .filter(|(_, o)| o.chars().all(|c| c.is_ascii_digit()) && !o.is_empty())
                .map_or(group, |(n, _)| n)
                .to_owned();
            rest = before;
        }
    }
    if let Some((before, _)) = trailing_group(rest).filter(|(_, g)| g.starts_with("offset ")) {
        rest = before;
    }
    Some(Frame { address: format!("0x{address}"), symbol, image: Some(rest.to_owned()).filter(|i| !i.is_empty()) })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// All leaks, from the summary line (the leaks listed may be fewer).
    pub leak_count: u64,
    pub leak_bytes: u64,
    pub abi: Option<String>,
    pub leaks: Vec<Leak>,
    /// Whether the report carries backtrace frames (`Leak::stack` has them).
    pub has_backtraces: bool,
}

/// Leaks that share one allocation stack. A leak without a stack is a group of its own: nothing says
/// it has anything in common with another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group<'a> {
    pub stack: &'a [Frame],
    /// In the report's order.
    pub leaks: Vec<&'a Leak>,
}

impl Group<'_> {
    /// The listed leaks' sizes.
    pub fn bytes(&self) -> u64 {
        self.leaks.iter().map(|l| l.size).sum()
    }
}

/// `report`'s leaks grouped by stack (pc and image of each frame, as symbols may be missing), the
/// group with the most bytes first; ties keep the report's order.
pub fn group_by_stack(report: &Report) -> Vec<Group<'_>> {
    let mut groups: Vec<Group<'_>> = Vec::new();
    for leak in &report.leaks {
        let same = |g: &Group<'_>| {
            !leak.stack.is_empty()
                && g.stack.len() == leak.stack.len()
                && g.stack.iter().zip(&leak.stack).all(|(a, b)| a.address == b.address && a.image == b.image)
        };
        match groups.iter_mut().find(|g| same(g)) {
            Some(g) => g.leaks.push(leak),
            None => groups.push(Group { stack: &leak.stack, leaks: vec![leak] }),
        }
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.bytes()));
    groups
}

/// `N bytes in M allocation(s)`, `N similar unreachable bytes in M allocation(s)` →
/// `(N, M)` for the line with `middle` between them.
fn pair(line: &str, middle: &str) -> Option<(u64, u64)> {
    let (bytes, count) = line.split_once(middle)?;
    let bytes = bytes.rsplit(' ').next()?.parse().ok()?;
    let count = count.trim().split(' ').next()?.parse().ok()?;
    Some((bytes, count))
}

/// The report in `text` (the output of `dumpsys meminfo --unreachable`).
pub fn parse(text: &str) -> Result<Report, String> {
    if text.contains("Failed to get unreachable memory") {
        // The report's own advice (`disable selinux first using setenforce 0`) follows every failure;
        // Settings on an API 36 google_apis image still failed with SELinux permissive.
        return Err("the app has no unreachable-memory report: libmemunreachable needs to ptrace it, which a process that is neither \
             debuggable nor profileable by the shell refuses (give the manifest `android:debuggable=\"true\"` or \
             `<profileable android:shell=\"true\"/>`); an app the system image ships (Settings, for example) is refused \
             too, even on a google_apis image"
            .into());
    }
    if text.contains("Got IoException!") {
        return Err(
            "the scan didn't finish in the 30 s the activity manager waits for it (AOSP's cap, not simee's); a smaller heap finishes"
                .into(),
        );
    }
    let start = text.lines().position(|l| l.trim() == "Unreachable memory").ok_or("no `Unreachable memory` report in it")?;
    let mut report = Report::default();
    let mut summary = false;
    for line in text.lines().skip(start + 1).map(str::trim) {
        if !summary {
            if let Some((bytes, count)) = pair(line, " bytes in ").filter(|_| line.contains(" unreachable allocation")) {
                (report.leak_bytes, report.leak_count, summary) = (bytes, count, true);
            }
            continue;
        }
        if let Some(abi) = line.strip_prefix("ABI: '").and_then(|a| a.strip_suffix('\'')) {
            report.abi = Some(abi.to_owned());
        } else if let Some((size, address)) = line.split_once(" bytes unreachable at ") {
            let size = size.parse().map_err(|_| format!("unreadable leak line `{line}`"))?;
            report.leaks.push(Leak { address: address.trim().to_owned(), size, ..Leak::default() });
        } else if let (Some(leak), Some((bytes, count))) = (report.leaks.last_mut(), pair(line, " similar unreachable bytes in ")) {
            (leak.similar_bytes, leak.similar_count) = (bytes, count);
        } else if let (Some(leak), true, Some((bytes, count))) =
            (report.leaks.last_mut(), line.starts_with("referencing "), pair(line, " unreachable bytes in "))
        {
            // After a `similar` line these are the similar leaks' references; both count here.
            leak.referenced_bytes += bytes;
            leak.referenced_count += count;
        } else if line.starts_with('#') && line.chars().nth(1).is_some_and(|c| c.is_ascii_digit()) {
            report.has_backtraces = true;
            if let (Some(leak), Some(frame)) = (report.leaks.last_mut(), frame(line)) {
                leak.stack.push(frame);
            }
        }
    }
    if !summary {
        return Err("no summary line (`N bytes in M unreachable allocations`) in its report".into());
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BACKTRACES: &str = "\
 Unreachable memory
  3 bytes in 3 unreachable allocations
  ABI: 'arm64'

  64 bytes unreachable at 7f00aa
   first 16 bytes of contents:
   7f00aa: 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 ................
   #00 pc 0000000000012345  /apex/com.android.runtime/lib64/bionic/libc.so (malloc+16)
   #01 pc 00000000000a1b2c  /data/app/~~x/com.example-y/base.apk!libfoo.so (offset 0x1000) (Foo::bar(int)+20) (BuildId: ab12)
   #02 pc 0000000000000040  [anon:scudo:primary]
   #03 pc 0000000000000050  /system/lib64/libz.so

  32 bytes unreachable at 7f00bb
   #00 pc 0000000000012345  /apex/com.android.runtime/lib64/bionic/libc.so (malloc+16)

  16 bytes unreachable at 7f00cc
";

    const README: &str = include_str!("../../testdata/androidmem/unreachable-readme.txt");

    #[test]
    fn the_documented_report_parses() {
        let r = parse(README).expect("report");
        assert_eq!((r.leak_count, r.leak_bytes, r.abi.as_deref()), (2, 512, Some("arm64")));
        assert_eq!(
            r.leaks,
            [
                Leak { address: "71d37787d0".into(), size: 320, ..Leak::default() },
                Leak { address: "71b37b2f50".into(), size: 192, ..Leak::default() },
            ]
        );
        assert!(!r.has_backtraces);
    }

    #[test]
    fn referenced_and_similar_lines_attach_to_the_leak_above() {
        // `Leak::ToString`'s optional lines, in its order.
        let text = "\
Applications Memory Usage (in Kilobytes):

 Unreachable memory
  1 bytes in 1 unreachable allocation
  ABI: 'x86_64'

  1060 bytes unreachable at 7f00aa
   referencing 40 unreachable bytes in 2 allocations
   and 2000 similar unreachable bytes in 2 allocations
   referencing 80 unreachable bytes in 4 allocations
   contents:
   7f00aa: 01 02 03 04 05 06 07 08 09 0a 0b 0c 0d 0e 0f 10 ................
          #00  pc 0000000000012345  /apex/com.android.runtime/lib64/bionic/libc.so (malloc+16)
";
        let r = parse(text).expect("report");
        assert_eq!(r.leaks.len(), 1);
        let l = &r.leaks[0];
        assert_eq!((l.size, l.referenced_bytes, l.referenced_count, l.similar_bytes, l.similar_count), (1060, 120, 6, 2000, 2));
        assert!(r.has_backtraces);
        assert_eq!(r.abi.as_deref(), Some("x86_64"));
    }

    #[test]
    fn backtrace_frames_attach_to_their_leak_innermost_first() {
        let r = parse(BACKTRACES).expect("report");
        assert_eq!((r.leaks.len(), r.has_backtraces), (3, true));
        assert_eq!(
            r.leaks[0].stack,
            [
                Frame {
                    address: "0x0000000000012345".into(),
                    symbol: "malloc".into(),
                    image: Some("/apex/com.android.runtime/lib64/bionic/libc.so".into()),
                },
                Frame {
                    address: "0x00000000000a1b2c".into(),
                    symbol: "Foo::bar(int)".into(),
                    image: Some("/data/app/~~x/com.example-y/base.apk!libfoo.so".into()),
                },
                Frame { address: "0x0000000000000040".into(), symbol: String::new(), image: Some("[anon:scudo:primary]".into()) },
                Frame { address: "0x0000000000000050".into(), symbol: String::new(), image: Some("/system/lib64/libz.so".into()) },
            ]
        );
        // The first leak's frames didn't spill into the second's.
        assert_eq!(r.leaks[1].stack.len(), 1);
        assert_eq!(r.leaks[1].stack[0].symbol, "malloc");
        assert!(r.leaks[2].stack.is_empty());
    }

    #[test]
    fn leaks_with_one_stack_are_one_group_and_the_biggest_group_is_first() {
        let leak = |address: &str, size: u64, pcs: &[&str]| Leak {
            address: address.into(),
            size,
            stack: pcs.iter().map(|p| Frame { address: (*p).into(), symbol: String::new(), image: Some("/x/libc.so".into()) }).collect(),
            ..Leak::default()
        };
        let report = Report {
            leaks: vec![
                leak("a", 100, &["0x1", "0x2"]),
                leak("b", 300, &["0x1", "0x9"]),
                leak("c", 50, &["0x1", "0x2"]),
                leak("d", 80, &[]),
                leak("e", 70, &[]),
            ],
            ..Report::default()
        };
        let groups = group_by_stack(&report);
        let shape: Vec<(u64, Vec<&str>)> =
            groups.iter().map(|g| (g.bytes(), g.leaks.iter().map(|l| l.address.as_str()).collect())).collect();
        assert_eq!(
            shape,
            [(300, vec!["b"]), (150, vec!["a", "c"]), (80, vec!["d"]), (70, vec!["e"])],
            "same pcs group, a differing frame doesn't, unstacked leaks stay apart"
        );
        assert!(group_by_stack(&Report::default()).is_empty());
    }

    #[test]
    fn frames_without_a_symbol_or_an_image_keep_what_they_have() {
        let f = |l: &str| frame(l).expect(l);
        // As an API 36 device printed it.
        let real = f("          #00  pc 00000000000596e4  /apex/com.android.runtime/lib64/bionic/libc.so (malloc+80)");
        assert_eq!(
            (real.address.as_str(), real.symbol.as_str(), real.image.as_deref()),
            ("0x00000000000596e4", "malloc", Some("/apex/com.android.runtime/lib64/bionic/libc.so"))
        );
        assert_eq!(f("#02 pc 00001000").image, None);
        assert_eq!(f("#02 pc 00001000  /x/libc.so").symbol, "");
        assert_eq!(f("#02 pc 00001000  /x/libc.so (offset 0x2000)").image.as_deref(), Some("/x/libc.so"));
        let s = f("#02 pc 00001000  /x/libc.so (offset 0x2000) (a::b<(c)>()+7) (BuildId: 1a2b)");
        assert_eq!((s.symbol.as_str(), s.image.as_deref()), ("a::b<(c)>()", Some("/x/libc.so")));
        assert_eq!(f("#02 pc 00001000  /x/libc.so (f)").symbol, "f", "a name without an offset");
        assert_eq!(frame("#02 pc zz  /x"), None);
        let d = f("#05 pc 0000000000001000  /memfd:jit-cache (deleted)");
        assert_eq!((d.symbol.as_str(), d.image.as_deref()), ("", Some("/memfd:jit-cache (deleted)")));
    }

    #[test]
    fn a_clean_app_reports_no_leaks() {
        let r = parse(" Unreachable memory\n  0 bytes in 0 unreachable allocations\n  ABI: 'arm64'\n\n").expect("report");
        assert_eq!((r.leak_count, r.leak_bytes, r.leaks.len()), (0, 0, 0));
    }

    #[test]
    fn the_listed_leaks_may_be_fewer_than_the_summary_counts() {
        let r = parse(" Unreachable memory\n  9000 bytes in 150 unreachable allocations\n  ABI: 'arm64'\n\n  64 bytes unreachable at 1a\n")
            .expect("report");
        assert_eq!((r.leak_count, r.leaks.len()), (150, 1));
    }

    const API36: &str = include_str!("../../testdata/androidmem/unreachable-api36.txt");
    const API36_SYSTEM_APP: &str = include_str!("../../testdata/androidmem/unreachable-api36-system-app.txt");

    #[test]
    fn an_api36_report_parses_after_the_meminfo_it_follows() {
        let r = parse(API36).expect("report");
        assert_eq!((r.leak_count, r.leak_bytes, r.abi.as_deref()), (8, 64, Some("arm64")));
        assert_eq!(r.leaks.len(), 8);
        assert!(r.leaks.iter().all(|l| l.size == 8 && l.stack.is_empty() && l.referenced_bytes == 0));
        assert_eq!((r.leaks[0].address.as_str(), r.leaks[7].address.as_str()), ("6ecb40c010", "6ecb40c630"));
        assert!(!r.has_backtraces);
        // Without backtraces each leak is its own group.
        assert_eq!(group_by_stack(&r).len(), 8);
    }

    #[test]
    fn a_system_app_s_refusal_names_both_causes() {
        let e = parse(API36_SYSTEM_APP).expect_err("refused");
        assert!(e.contains("debuggable") && e.contains("system image ships"), "{e}");
    }

    #[test]
    fn failures_say_why() {
        let denied =
            parse("Failed to get unreachable memory\nIf you are trying to get unreachable memory from a system app\n").expect_err("failed");
        assert!(denied.contains("debuggable") && denied.contains("profileable"), "{denied}");
        assert!(parse("Got IoException!\n").expect_err("io").contains("30 s"));
        assert!(parse("").is_err());
        assert!(parse(" Unreachable memory\n  nonsense\n").expect_err("no summary").contains("summary"));
        assert!(parse(" Unreachable memory\n  1 bytes in 1 unreachable allocation\n  x bytes unreachable at 1\n").is_err());
    }
}
