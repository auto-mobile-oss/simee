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
//! then, when malloc_debug backtraces are on, a `#00 pc …` frame per line. The report names at most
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
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// All leaks, from the summary line (the leaks listed may be fewer).
    pub leak_count: u64,
    pub leak_bytes: u64,
    pub abi: Option<String>,
    pub leaks: Vec<Leak>,
    /// Whether the report carries backtrace frames (they are not parsed).
    pub has_backtraces: bool,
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
        return Err("the app has no unreachable-memory report: libmemunreachable needs to ptrace it, which a process that is neither \
             debuggable nor profileable by the shell refuses (give the manifest `android:debuggable=\"true\"` or \
             `<profileable android:shell=\"true\"/>`)"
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
