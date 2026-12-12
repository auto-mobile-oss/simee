//! `/proc/<pid>/smaps`: one block per mapping, a header line in `/proc/<pid>/maps` format and then
//! `Key:  N kB` lines (kernel `Documentation/filesystems/proc.rst`). [`vmmap`] sums the mappings by
//! kind into the rows `mem_vmmap` answers.

use serde::Serialize;

/// One mapping's counters, in KiB.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mapping {
    pub name: String,
    pub size: u64,
    pub rss: u64,
    pub pss: u64,
    pub shared_dirty: u64,
    pub private_clean: u64,
    pub private_dirty: u64,
    pub swap: u64,
}

/// Whether `line` opens a mapping: `start-end perms offset dev inode [name]`. Returns the name.
fn header(line: &str) -> Option<String> {
    let mut words = line.split_whitespace();
    let (range, perms) = (words.next()?, words.next()?);
    let (start, end) = range.split_once('-')?;
    let hex = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit());
    if !hex(start) || !hex(end) || perms.len() != 4 || !perms.chars().all(|c| "rwxsp-".contains(c)) {
        return None;
    }
    // The name is what follows the fifth field (it may hold spaces: `/dev/ashmem/dalvik-main space`).
    let mut rest = line.trim_start();
    for _ in 0..5 {
        rest = rest.split_once(char::is_whitespace).map_or("", |(_, r)| r.trim_start());
    }
    Some(rest.trim().to_owned())
}

/// `Rss:     1972 kB` → `("Rss", 1972)`.
fn counter(line: &str) -> Option<(&str, u64)> {
    let (key, value) = line.split_once(':')?;
    let n = value.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some((key, n))
}

/// The mappings of an `smaps` file.
pub fn parse(text: &str) -> Result<Vec<Mapping>, String> {
    let mut out: Vec<Mapping> = Vec::new();
    for line in text.lines() {
        if let Some(name) = header(line) {
            out.push(Mapping { name, ..Mapping::default() });
        } else if let (Some(m), Some((key, n))) = (out.last_mut(), counter(line)) {
            match key {
                "Size" => m.size = n,
                "Rss" => m.rss = n,
                "Pss" => m.pss = n,
                "Shared_Dirty" => m.shared_dirty = n,
                "Private_Clean" => m.private_clean = n,
                "Private_Dirty" => m.private_dirty = n,
                "Swap" => m.swap = n,
                _ => {}
            }
        }
    }
    if out.is_empty() {
        return Err("no mappings in it".into());
    }
    Ok(out)
}

/// The kind of memory a mapping's name says it is. Names are the kernel's (`[heap]`, `[stack]`),
/// bionic's and ART's `[anon:…]` and `[anon_shmem:…]` labels, and file paths by extension; the
/// categories are simee's (named after `dumpsys meminfo`'s rows, without claiming its buckets).
/// `testdata/androidmem/smaps-names-api36.txt` is every name two API 36 apps had.
pub fn kind(name: &str) -> &'static str {
    let name = name.strip_suffix(" (deleted)").unwrap_or(name);
    let anon = name.strip_prefix("[anon:").or_else(|| name.strip_prefix("[anon_shmem:"));
    match name {
        "" => return "anonymous",
        "[heap]" => return "native heap",
        "[vdso]" | "[vvar]" | "[vectors]" | "[sigpage]" => return "vdso",
        _ => {}
    }
    if let Some(label) = anon {
        let label = label.strip_suffix(']').unwrap_or(label);
        return match label {
            l if l.starts_with("libc_malloc") || l.starts_with("scudo") || l.starts_with("GWP-ASan") => "native heap",
            l if l.starts_with("stack_and_tls") || l.starts_with("thread signal stack") => "stack",
            // `dalvik-jit-code-cache`, and the zygote's `dalvik-zygote-jit-code-cache` (shared memory).
            l if l.starts_with("dalvik-") && (l.contains("jit-code-cache") || l.starts_with("dalvik-data-code-cache")) => "jit cache",
            // The boot image's copy in anonymous memory (`dalvik-/system/framework/boot.art`):
            // `dumpsys meminfo` counts it in `.art mmap`, as its `.Boot art` detail row says.
            l if l.starts_with("dalvik-") && l.ends_with(".art") => ".art mmap",
            l if l.starts_with("dalvik-") => "art heap",
            // A library's zero-initialized data, mapped after its file (dumpsys gives it the .so's row).
            ".bss" => ".so mmap",
            // The C library's and the linker's own allocators and tables, outside malloc.
            l if l.starts_with("linker_alloc")
                || l.starts_with("bionic_alloc")
                || l == "cfi shadow"
                || l == "System property context nodes"
                || l == "atexit handlers"
                || l == "arc4random data" =>
            {
                "bionic"
            }
            _ => "other anonymous",
        };
    }
    if name.starts_with("[stack") {
        return "stack";
    }
    if name.starts_with('[') {
        return "other";
    }
    if name.starts_with("/dev/ashmem/dalvik-") {
        return "art heap";
    }
    if name.starts_with("/dev/ashmem") || name.starts_with("/memfd:") {
        return if name.contains("jit-cache") || name.contains("jit-zygote-cache") { "jit cache" } else { "ashmem/memfd" };
    }
    if name.starts_with("/dev/") {
        return "device";
    }
    let file = name.rsplit('/').next().unwrap_or(name);
    let ext = file.rsplit_once('.').map_or("", |(_, e)| e);
    match ext {
        // A versioned library (`libc.so.6`).
        _ if file.contains(".so.") => ".so mmap",
        "so" => ".so mmap",
        "apk" => ".apk mmap",
        "jar" => ".jar mmap",
        "ttf" | "otf" | "ttc" => ".ttf mmap",
        "dex" | "vdex" | "odex" => ".dex mmap",
        "oat" => ".oat mmap",
        "art" => ".art mmap",
        _ => "other file mmap",
    }
}

/// One row of `mem_vmmap`: a kind of mapping, or (without `region`) the totals.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Region {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    pub virtual_bytes: u64,
    pub resident_bytes: u64,
    pub dirty_bytes: u64,
    pub swapped_bytes: u64,
    pub region_count: u64,
    pub pss_bytes: u64,
    pub private_dirty_bytes: u64,
    pub private_clean_bytes: u64,
}

impl Region {
    fn add(&mut self, m: &Mapping) {
        const KIB: u64 = 1024;
        self.virtual_bytes += m.size * KIB;
        self.resident_bytes += m.rss * KIB;
        self.dirty_bytes += (m.private_dirty + m.shared_dirty) * KIB;
        self.swapped_bytes += m.swap * KIB;
        self.region_count += 1;
        self.pss_bytes += m.pss * KIB;
        self.private_dirty_bytes += m.private_dirty * KIB;
        self.private_clean_bytes += m.private_clean * KIB;
    }
}

/// The rows by [`kind`], most resident first, and their totals.
pub fn vmmap(mappings: &[Mapping]) -> (Vec<Region>, Region) {
    let mut rows: Vec<Region> = Vec::new();
    let mut total = Region::default();
    for m in mappings {
        let kind = kind(&m.name);
        let at = match rows.iter().position(|r| r.region.as_deref() == Some(kind)) {
            Some(at) => at,
            None => {
                rows.push(Region { region: Some(kind.to_owned()), ..Region::default() });
                rows.len() - 1
            }
        };
        rows[at].add(m);
        total.add(m);
    }
    rows.sort_by(|a, b| b.resident_bytes.cmp(&a.resident_bytes).then_with(|| a.region.cmp(&b.region)));
    (rows, total)
}

/// `smaps_rollup`'s whole-process sums that `smaps` has no line for, in bytes (`None`: the kernel
/// didn't print it).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Rollup {
    pub pss_anon_bytes: Option<u64>,
    pub pss_file_bytes: Option<u64>,
    pub pss_shmem_bytes: Option<u64>,
    pub swap_pss_bytes: Option<u64>,
}

pub fn rollup(text: &str) -> Rollup {
    let mut out = Rollup::default();
    for (key, n) in text.lines().filter_map(counter) {
        let bytes = Some(n * 1024);
        match key {
            "Pss_Anon" => out.pss_anon_bytes = bytes,
            "Pss_File" => out.pss_file_bytes = bytes,
            "Pss_Shmem" => out.pss_shmem_bytes = bytes,
            "SwapPss" => out.swap_pss_bytes = bytes,
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMAPS: &str = include_str!("../../testdata/androidmem/smaps-linux-6.1.txt");
    const ROLLUP: &str = include_str!("../../testdata/androidmem/smaps_rollup-linux-6.1.txt");

    #[test]
    fn a_real_smaps_file_parses_into_its_mappings() {
        let m = parse(SMAPS).expect("smaps");
        // `grep -c` of the header lines: one per mapping.
        let headers = SMAPS.lines().filter(|l| header(l).is_some()).count();
        assert_eq!(m.len(), headers);
        assert!(m.len() > 10, "{} mappings", m.len());
        assert_eq!(m[0].name, "/usr/bin/sleep");
        assert_eq!((m[0].size, m[0].rss, m[0].pss), (8, 8, 4));
        // A field line is never taken for a header, and each mapping's Size is its address range.
        let sum: u64 = m.iter().map(|m| m.rss).sum();
        let from_text: u64 = SMAPS
            .lines()
            .filter_map(|l| l.strip_prefix("Rss:"))
            .map(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().expect("n"))
            .sum();
        assert_eq!(sum, from_text);
        // The rollup's RSS is the sum over the mappings. Its PSS is summed before the kernel rounds
        // each mapping's to kB, so the rounded rows come to at most one kB per mapping less.
        let rolled = |key: &str| {
            ROLLUP.lines().find_map(|l| l.strip_prefix(key)).and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
        };
        assert_eq!(Some(sum), rolled("Rss:"));
        let pss: u64 = m.iter().map(|m| m.pss).sum();
        let rolled_pss = rolled("Pss:").expect("Pss");
        assert!(pss <= rolled_pss && rolled_pss - pss <= m.len() as u64, "{pss} vs {rolled_pss}");
    }

    #[test]
    fn the_rollup_reads_the_whole_process_sums() {
        let r = rollup(ROLLUP);
        assert_eq!(
            (r.pss_anon_bytes, r.pss_file_bytes, r.pss_shmem_bytes, r.swap_pss_bytes),
            (Some(112 * 1024), Some(108 * 1024), Some(0), Some(0))
        );
        // An older kernel's rollup has no Pss_Anon: those stay absent, not zero.
        assert_eq!(rollup("Rss: 4 kB\nPss: 4 kB\n"), Rollup::default());
    }

    #[test]
    fn headers_keep_names_with_spaces_and_skip_field_lines() {
        let text = "\
12c00000-12e00000 rw-p 00000000 00:00 0                                  [anon:dalvik-main space (region space)]
Size:               2048 kB
Rss:                 100 kB
Pss:                  50 kB
Shared_Dirty:         10 kB
Private_Clean:         0 kB
Private_Dirty:        90 kB
Swap:                  4 kB
VmFlags: rd wr mr mw me ac
7f00000000-7f00001000 rw-s 00000000 00:05 12                             /dev/ashmem/dalvik-main space (deleted)
Size:                  4 kB
Rss:                   4 kB
";
        let m = parse(text).expect("parse");
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].name, "[anon:dalvik-main space (region space)]");
        assert_eq!((m[0].size, m[0].rss, m[0].pss, m[0].shared_dirty, m[0].private_dirty, m[0].swap), (2048, 100, 50, 10, 90, 4));
        assert_eq!(m[1].name, "/dev/ashmem/dalvik-main space (deleted)");
        assert!(parse("").is_err() && parse("Rss: 4 kB\n").is_err());
    }

    #[test]
    fn names_group_by_kind() {
        for (name, want) in [
            ("", "anonymous"),
            ("[heap]", "native heap"),
            ("[anon:libc_malloc]", "native heap"),
            ("[anon:scudo:primary]", "native heap"),
            ("[anon:scudo:secondary]", "native heap"),
            ("[stack]", "stack"),
            ("[stack:1234]", "stack"),
            ("[anon:stack_and_tls:1234]", "stack"),
            ("[anon:dalvik-main space (region space)]", "art heap"),
            ("[anon:dalvik-LinearAlloc]", "art heap"),
            ("/dev/ashmem/dalvik-zygote space (deleted)", "art heap"),
            ("[anon:dalvik-jit-code-cache]", "jit cache"),
            ("/memfd:jit-cache (deleted)", "jit cache"),
            ("/dev/ashmem/other", "ashmem/memfd"),
            ("/memfd:doublemapper (deleted)", "ashmem/memfd"),
            ("/dev/kgsl-3d0", "device"),
            ("/system/lib64/libc.so", ".so mmap"),
            ("/data/app/~~x/com.example-y/base.apk", ".apk mmap"),
            ("/system/framework/framework.jar", ".jar mmap"),
            ("/system/fonts/Roboto-Regular.ttf", ".ttf mmap"),
            ("/data/app/~~x/oat/arm64/base.vdex", ".dex mmap"),
            ("/system/framework/arm64/boot.oat", ".oat mmap"),
            ("/system/framework/arm64/boot.art", ".art mmap"),
            ("/data/misc/x.bin", "other file mmap"),
            ("/apex/com.android.runtime/lib64/libart.so (deleted)", ".so mmap"),
            ("[vdso]", "vdso"),
            ("[page_table]", "other"),
            // Names an API 36 app has (smaps-names-api36.txt).
            ("[anon:dalvik-/system/framework/boot-framework.art]", ".art mmap"),
            ("[anon_shmem:dalvik-jit-code-cache]", "jit cache"),
            ("[anon_shmem:dalvik-zygote-jit-code-cache]", "jit cache"),
            ("/memfd:jit-zygote-cache (deleted)", "jit cache"),
            ("[anon:dalvik-Pre-zygote-LinearAlloc]", "art heap"),
            ("[anon:.bss]", ".so mmap"),
            ("[anon:linker_alloc]", "bionic"),
            ("[anon:bionic_alloc_small_objects]", "bionic"),
            ("[anon:cfi shadow]", "bionic"),
            ("[anon:System property context nodes]", "bionic"),
            ("[anon:GWP-ASan Metadata]", "native heap"),
            ("[anon:stack_and_tls:main]", "stack"),
            ("[anon:libwebview reservation]", "other anonymous"),
        ] {
            assert_eq!(kind(name), want, "{name:?}");
        }
    }

    const NAMES_API36: &str = include_str!("../../testdata/androidmem/smaps-names-api36.txt");
    const EXCERPT_API36: &str = include_str!("../../testdata/androidmem/smaps-api36-excerpt.txt");
    const ROLLUP_API36: &str = include_str!("../../testdata/androidmem/smaps_rollup-api36.txt");

    #[test]
    fn every_name_a_real_app_has_gets_a_kind() {
        // What is left unnamed holds no memory in the capture: sanitizer runtime scratch and
        // address-space reservations, and the kernel's 16 KiB page compatibility marker.
        let unnamed = ["[anon:Allocate]", "[anon:InternalMmapVector]", "[anon:ReadFileToBuffer]", "[anon:libwebview reservation]"];
        let names: Vec<&str> = NAMES_API36.lines().collect();
        assert!(names.len() > 500, "{} names", names.len());
        for name in names {
            match kind(name) {
                "other anonymous" => assert!(unnamed.contains(&name), "{name:?} has no kind"),
                "other" => assert_eq!(name, "[page size compat]"),
                _ => {}
            }
        }
    }

    #[test]
    fn an_api36_app_s_smaps_parses_by_kind() {
        let m = parse(EXCERPT_API36).expect("smaps");
        assert_eq!(m.len(), EXCERPT_API36.lines().filter(|l| header(l).is_some()).count());
        assert_eq!(m.len(), 50);
        assert_eq!(m[0].name, "[anon:dalvik-main space]");
        assert_eq!((m[0].size, m[0].rss, m[0].pss, m[0].private_dirty, m[0].swap), (196_608, 1644, 1644, 1644, 104));
        let (rows, total) = vmmap(&m);
        let row = |k: &str| rows.iter().find(|r| r.region.as_deref() == Some(k)).unwrap_or_else(|| panic!("{k}"));
        // The boot image's anonymous copy and its file are both `.art mmap`.
        assert_eq!(row(".art mmap").region_count, 2);
        assert_eq!(row(".art mmap").resident_bytes, 2648 * 1024);
        // The JIT's shared-memory cache and its memfd views.
        assert_eq!(row("jit cache").resident_bytes, (3684 + 1812) * 1024);
        assert!(rows.iter().all(|r| r.region.as_deref() != Some("other anonymous") || r.resident_bytes == 0), "{rows:?}");
        let rss: u64 = m.iter().map(|m| m.rss).sum();
        assert_eq!(total.resident_bytes, rss * 1024);
    }

    const EXCERPT_API34: &str = include_str!("../../testdata/androidmem/smaps-api34-google-apis-excerpt.txt");
    const EXCERPT_API35: &str = include_str!("../../testdata/androidmem/smaps-api35-google-apis-excerpt.txt");
    const ROLLUP_API34: &str = include_str!("../../testdata/androidmem/smaps_rollup-api34-google-apis.txt");
    const ROLLUP_API35: &str = include_str!("../../testdata/androidmem/smaps_rollup-api35-google-apis.txt");
    const NO_SU_API36_PLAY: &str = include_str!("../../testdata/androidmem/smaps-api36-playstore-no-su.txt");

    #[test]
    fn the_leak_app_s_smaps_on_api_34_and_35_parse_by_kind() {
        for (image, text, blocks) in [("API 34", EXCERPT_API34, 60), ("API 35", EXCERPT_API35, 62)] {
            let m = parse(text).unwrap_or_else(|e| panic!("{image}: {e}"));
            assert_eq!(m.len(), blocks, "{image}");
            assert_eq!(m.len(), text.lines().filter(|l| header(l).is_some()).count(), "{image}");
            let (rows, total) = vmmap(&m);
            let names: Vec<_> = rows.iter().filter_map(|r| r.region.as_deref()).collect();
            for kind in ["native heap", "art heap", ".so mmap", "stack"] {
                assert!(names.contains(&kind), "{image}: {kind} in {names:?}");
            }
            // Nothing in the excerpt falls outside a named kind but the guard and its kin.
            let other = rows.iter().find(|r| r.region.as_deref() == Some("other anonymous"));
            assert!(other.is_none_or(|r| r.resident_bytes == 0), "{image}: {rows:?}");
            assert_eq!(total.resident_bytes, m.iter().map(|m| m.rss).sum::<u64>() * 1024, "{image}");
            assert_eq!(rows.iter().map(|r| r.region_count).sum::<u64>(), total.region_count, "{image}");
        }
    }

    #[test]
    fn the_16_kib_compat_guard_mappings_hold_no_memory() {
        // API 35 maps a 4 KiB `---p` guard named `[page size compat]` next to an app's libraries
        // (507 of them in the capture's 3 000 mappings). They are `other`, and every counter is 0.
        let m = parse(EXCERPT_API35).expect("smaps");
        let guards: Vec<&Mapping> = m.iter().filter(|m| m.name == "[page size compat]").collect();
        assert!(!guards.is_empty());
        for g in guards {
            assert_eq!((g.size, g.rss, g.pss, g.shared_dirty, g.private_clean, g.private_dirty, g.swap), (4, 0, 0, 0, 0, 0, 0));
            assert_eq!(kind(&g.name), "other");
        }
        // Dropping them changes no total but the mapping count.
        let (_, with) = vmmap(&m);
        let kept: Vec<Mapping> = m.iter().filter(|m| m.name != "[page size compat]").cloned().collect();
        let (_, without) = vmmap(&kept);
        assert_eq!(
            (with.resident_bytes, with.pss_bytes, with.dirty_bytes),
            (without.resident_bytes, without.pss_bytes, without.dirty_bytes)
        );
        assert!(with.region_count > without.region_count);
        // API 34's kernel has none.
        assert!(parse(EXCERPT_API34).expect("smaps").iter().all(|m| m.name != "[page size compat]"));
    }

    #[test]
    fn the_leak_app_s_rollups_read_their_sums() {
        let r = rollup(ROLLUP_API34);
        assert_eq!(
            (r.pss_anon_bytes, r.pss_file_bytes, r.pss_shmem_bytes, r.swap_pss_bytes),
            (Some(16716 * 1024), Some(7416 * 1024), Some(65 * 1024), Some(361 * 1024))
        );
        let r = rollup(ROLLUP_API35);
        assert_eq!(
            (r.pss_anon_bytes, r.pss_file_bytes, r.pss_shmem_bytes, r.swap_pss_bytes),
            (Some(19977 * 1024), Some(12316 * 1024), Some(5157 * 1024), Some(447 * 1024))
        );
    }

    #[test]
    fn a_user_build_with_no_su_has_no_smaps_to_parse() {
        // What `su 0 cat /proc/<pid>/smaps` printed on an API 36 `google_apis_playstore` image.
        assert!(parse(NO_SU_API36_PLAY).is_err());
        assert_eq!(rollup(NO_SU_API36_PLAY), Rollup::default());
        assert_eq!(
            super::super::smaps_access::failed(NO_SU_API36_PLAY.lines().next().expect("line")),
            super::super::smaps_access::Failed::Refused
        );
    }

    #[test]
    fn an_api36_rollup_reads_its_sums() {
        let r = rollup(ROLLUP_API36);
        assert_eq!(
            (r.pss_anon_bytes, r.pss_file_bytes, r.pss_shmem_bytes, r.swap_pss_bytes),
            (Some(26771 * 1024), Some(15173 * 1024), Some(5709 * 1024), Some(515 * 1024))
        );
    }

    #[test]
    fn vmmap_sums_each_kind_and_the_totals() {
        let (rows, total) = vmmap(&parse(SMAPS).expect("smaps"));
        let sum = |f: fn(&Region) -> u64| rows.iter().map(f).sum::<u64>();
        assert_eq!(sum(|r| r.region_count), total.region_count);
        assert_eq!(sum(|r| r.resident_bytes), total.resident_bytes);
        assert_eq!(sum(|r| r.pss_bytes), total.pss_bytes);
        assert_eq!(total.region, None);
        assert!(rows.windows(2).all(|w| w[0].resident_bytes >= w[1].resident_bytes), "most resident first");
        // The totals are the kernel's own rollup, in bytes.
        assert_eq!(total.resident_bytes, 1972 * 1024);
        assert_eq!(total.dirty_bytes, 112 * 1024);
        let names: Vec<_> = rows.iter().filter_map(|r| r.region.as_deref()).collect();
        assert!(names.contains(&".so mmap") && names.contains(&"native heap"), "{names:?}");
    }

    #[test]
    fn dirty_is_private_plus_shared_and_sizes_are_bytes() {
        let m = Mapping { name: "[heap]".into(), size: 8, rss: 4, pss: 3, shared_dirty: 1, private_clean: 2, private_dirty: 3, swap: 1 };
        let (rows, total) = vmmap(&[m]);
        assert_eq!(rows[0].region.as_deref(), Some("native heap"));
        assert_eq!((rows[0].virtual_bytes, rows[0].resident_bytes, rows[0].dirty_bytes, rows[0].swapped_bytes), (8192, 4096, 4096, 1024));
        assert_eq!((rows[0].pss_bytes, rows[0].private_dirty_bytes, rows[0].private_clean_bytes), (3072, 3072, 2048));
        assert_eq!(rows[0], Region { region: rows[0].region.clone(), ..total.clone() });
    }
}
