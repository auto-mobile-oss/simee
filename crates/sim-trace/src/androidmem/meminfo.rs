//! `dumpsys meminfo [-d] <pkg|pid>`: a table of memory categories (`Native Heap`, `Dalvik Heap`,
//! `.so mmap` …) whose columns the release decides, an optional `Dalvik Details` table in the same
//! columns, and an `Objects` block of counts (Android's dumpsys documentation, "View memory
//! allocations": the output "might vary slightly" between versions). Columns are named by the two
//! header lines above the table (`Pss` over `Total`), never by position, and a row's missing
//! trailing columns (the heap columns of every row but the heaps) are `None`.

use serde::Serialize;

/// One row of a table, in bytes (the dump prints KiB).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Row {
    pub name: String,
    pub pss_bytes: u64,
    pub private_dirty_bytes: u64,
    pub private_clean_bytes: u64,
    /// `Swapped Dirty` before API 29's `SwapPss Dirty`: what the release calls it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swapped_dirty_bytes: Option<u64>,
    /// `Rss Total`, from Android 10 on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rss_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heap_size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heap_alloc_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heap_free_bytes: Option<u64>,
}

/// A parsed report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meminfo {
    pub pid: Option<i32>,
    pub process: Option<String>,
    /// The `TOTAL` row.
    pub total: Row,
    /// Every category row but `TOTAL`, in the order printed.
    pub categories: Vec<Row>,
    /// `-d`'s `Dalvik Details` rows; `None` without it.
    pub dalvik_details: Option<Vec<Row>>,
    /// The `Objects` block, `ViewRootImpl: 1` as `("view_root_impl", 1)`, in the order printed.
    pub objects: Vec<(String, u64)>,
}

fn kib(n: u64) -> u64 {
    n.saturating_mul(1024)
}

/// The column names the two header lines make: `Pss` over `Total` is `pss total`.
fn columns(top: &str, bottom: &str) -> Vec<String> {
    let (top, bottom): (Vec<&str>, Vec<&str>) = (top.split_whitespace().collect(), bottom.split_whitespace().collect());
    top.iter().zip(&bottom).map(|(a, b)| format!("{a} {b}").to_ascii_lowercase()).collect()
}

/// A row: its label, then numbers. A number may carry a footnote (`5110(3)`) in old releases.
fn row(line: &str, columns: &[String]) -> Option<Row> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let number = |w: &str| w.split('(').next().and_then(|n| n.parse::<u64>().ok());
    let first = words.iter().rposition(|w| number(w).is_none())? + 1;
    if first == 0 || first == words.len() {
        return None;
    }
    let mut out = Row { name: words[..first].join(" "), ..Row::default() };
    for (name, w) in columns.iter().zip(&words[first..]) {
        let n = kib(number(w)?);
        match name.as_str() {
            "pss total" => out.pss_bytes = n,
            "private dirty" => out.private_dirty_bytes = n,
            "private clean" => out.private_clean_bytes = n,
            "swapped dirty" | "swappss dirty" | "swap dirty" => out.swapped_dirty_bytes = Some(n),
            "rss total" => out.rss_bytes = Some(n),
            "heap size" => out.heap_size_bytes = Some(n),
            "heap alloc" => out.heap_alloc_bytes = Some(n),
            "heap free" => out.heap_free_bytes = Some(n),
            _ => {}
        }
    }
    Some(out)
}

/// `ViewRootImpl` → `view_root_impl`, `Local Binders` → `local_binders`.
fn snake(name: &str) -> String {
    let mut out = String::new();
    let mut prev_lower = false;
    for c in name.chars() {
        if c.is_ascii_uppercase() && prev_lower {
            out.push('_');
        }
        out.push(if c == ' ' { '_' } else { c.to_ascii_lowercase() });
        prev_lower = c.is_ascii_lowercase();
    }
    out
}

/// `Views:       90         ViewRootImpl:        1` → the pairs on one line.
fn objects(line: &str) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut name: Vec<&str> = Vec::new();
    let mut words = line.split_whitespace();
    while let Some(w) = words.next() {
        match w.strip_suffix(':') {
            Some(last) => {
                name.push(last);
                let value = words.next().and_then(|v| v.split('(').next()).and_then(|v| v.parse().ok());
                if let Some(v) = value {
                    out.push((snake(&name.join(" ")), v));
                }
                name.clear();
            }
            None => name.push(w),
        }
    }
    out
}

/// The report: its process, both tables and the object counts.
pub fn parse(text: &str) -> Result<Meminfo, String> {
    let lines: Vec<&str> = text.lines().collect();
    let at = lines.iter().position(|l| l.contains("MEMINFO in pid")).ok_or("no `** MEMINFO in pid …` line in it")?;
    let mut out = Meminfo::default();
    // `** MEMINFO in pid 18227 [com.google.android.apps.maps] **`
    let head = lines[at];
    out.pid = head.split("pid").nth(1).and_then(|r| r.split_whitespace().next()).and_then(|p| p.parse().ok());
    out.process = head.split_once('[').and_then(|(_, r)| r.split_once(']')).map(|(p, _)| p.to_owned());
    let mut i = at + 1;
    let cols = columns(lines.get(i).ok_or("the report ends after its header line")?, lines.get(i + 1).copied().unwrap_or(""));
    if !cols.contains(&"pss total".to_owned()) {
        return Err("no `Pss Total` column in its table".into());
    }
    // The two header lines and the rule under them.
    i += 3;
    let mut total = None;
    while let Some(line) = lines.get(i).filter(|l| !l.trim().is_empty()) {
        let r = row(line, &cols).ok_or_else(|| format!("unreadable row `{}`", line.trim()))?;
        if r.name == "TOTAL" {
            total = Some(r);
        } else {
            out.categories.push(r);
        }
        i += 1;
    }
    out.total = total.ok_or("no TOTAL row in its table")?;
    for (j, line) in lines.iter().enumerate().skip(i) {
        match line.trim() {
            "Dalvik Details" => {
                let rows = lines[j + 1..].iter().take_while(|l| !l.trim().is_empty()).filter_map(|l| row(l, &cols)).collect();
                out.dalvik_details = Some(rows);
            }
            "Objects" => {
                out.objects = lines[j + 1..].iter().take_while(|l| !l.trim().is_empty()).flat_map(|l| objects(l)).collect();
                break;
            }
            _ => {}
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAPS: &str = include_str!("../../testdata/androidmem/meminfo-d-maps-nexus5.txt");

    #[test]
    fn the_documented_maps_report_parses() {
        let m = parse(MAPS).expect("meminfo");
        assert_eq!((m.pid, m.process.as_deref()), (Some(18227), Some("com.google.android.apps.maps")));
        assert_eq!(m.categories.len(), 16);
        let find = |n: &str| m.categories.iter().find(|r| r.name == n).unwrap_or_else(|| panic!("{n}"));
        let native = find("Native Heap");
        assert_eq!((native.pss_bytes, native.private_dirty_bytes, native.private_clean_bytes), (10468 * 1024, 10408 * 1024, 0));
        assert_eq!(native.swapped_dirty_bytes, Some(0));
        assert_eq!(
            (native.heap_size_bytes, native.heap_alloc_bytes, native.heap_free_bytes),
            (Some(20480 * 1024), Some(14462 * 1024), Some(6017 * 1024))
        );
        // A row without heap columns has none, and a label with a space or a dot reads whole.
        assert_eq!(find("Dalvik Other").heap_size_bytes, None);
        assert_eq!(find(".so mmap").private_clean_bytes, 188 * 1024);
        assert_eq!(find("EGL mtrack").pss_bytes, 73072 * 1024);
        assert_eq!((m.total.name.as_str(), m.total.pss_bytes, m.total.heap_alloc_bytes), ("TOTAL", 216524 * 1024, Some(68345 * 1024)));
        // The categories add up to the TOTAL's PSS, as the documentation says.
        assert_eq!(m.categories.iter().map(|r| r.pss_bytes).sum::<u64>(), m.total.pss_bytes);
        assert_eq!(m.total.rss_bytes, None);
    }

    #[test]
    fn dalvik_details_and_objects_are_read() {
        let m = parse(MAPS).expect("meminfo");
        let details = m.dalvik_details.expect("-d");
        assert_eq!(
            details.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            [".Heap", ".LOS", ".GC", ".JITCache", ".Zygote", ".NonMoving", ".IndirectRef"]
        );
        assert_eq!(details[1].pss_bytes, 24771 * 1024);
        let get = |k: &str| m.objects.iter().find(|(n, _)| n == k).map(|(_, v)| *v);
        assert_eq!((get("views"), get("view_root_impl"), get("app_contexts"), get("activities")), (Some(90), Some(1), Some(4), Some(1)));
        assert_eq!(
            (get("local_binders"), get("parcel_memory"), get("death_recipients"), get("open_ssl_sockets")),
            (Some(21), Some(18), Some(2), Some(2))
        );
        assert_eq!(m.objects.len(), 12);
        // Without -d there are no details.
        let cut = MAPS.split(" Dalvik Details").next().expect("head");
        assert_eq!(parse(cut).expect("plain").dalvik_details, None);
    }

    const LEAKAPP_API34: &str = include_str!("../../testdata/androidmem/meminfo-d-api34-google-apis-leakapp.txt");
    const LEAKAPP_API35: &str = include_str!("../../testdata/androidmem/meminfo-d-api35-google-apis-leakapp.txt");
    const LEAKAPP_API36_PLAY: &str = include_str!("../../testdata/androidmem/meminfo-d-api36-playstore-leakapp.txt");

    #[test]
    fn the_leak_app_s_meminfo_totals_on_each_image() {
        // (image, text, pid, [TOTAL pss, private dirty, private clean, swap pss, rss], Native Heap pss, its heap alloc), KiB.
        let images = [
            ("API 34 google_apis", LEAKAPP_API34, 5790, [24321, 13796, 3016, 294, 102_872], 5609, 8265),
            ("API 35 google_apis", LEAKAPP_API35, 4985, [37607, 17200, 3136, 355, 127_480], 6146, 13_912),
            ("API 36 google_apis_playstore", LEAKAPP_API36_PLAY, 4696, [35956, 16840, 2948, 409, 124_352], 5211, 10_394),
        ];
        for (image, text, pid, t, native_pss, native_alloc) in images {
            let m = parse(text).unwrap_or_else(|e| panic!("{image}: {e}"));
            assert_eq!((m.pid, m.process.as_deref()), (Some(pid), Some("com.rl01.leak")), "{image}");
            assert_eq!(m.categories.len(), 15, "{image}");
            let got = [m.total.pss_bytes, m.total.private_dirty_bytes, m.total.private_clean_bytes];
            assert_eq!(got, [t[0] * 1024, t[1] * 1024, t[2] * 1024], "{image}");
            assert_eq!((m.total.swapped_dirty_bytes, m.total.rss_bytes), (Some(t[3] * 1024), Some(t[4] * 1024)), "{image}");
            let native = m.categories.iter().find(|r| r.name == "Native Heap").expect("Native Heap");
            assert_eq!((native.pss_bytes, native.heap_alloc_bytes), (native_pss * 1024, Some(native_alloc * 1024)), "{image}");
            // From API 29 on the TOTAL's PSS counts the swapped PSS too.
            let pss: u64 = m.categories.iter().map(|r| r.pss_bytes).sum();
            assert_eq!(pss + m.total.swapped_dirty_bytes.expect("swap"), m.total.pss_bytes, "{image}");
            let rss: u64 = m.categories.iter().map(|r| r.rss_bytes.expect("rss")).sum();
            assert_eq!(rss, m.total.rss_bytes.expect("rss"), "{image}");
            let details = m.dalvik_details.as_ref().expect("-d");
            assert_eq!(details.last().map(|r| r.name.as_str()), Some(".Boot art"), "{image}");
            let get = |k: &str| m.objects.iter().find(|(n, _)| n == k).map(|(_, v)| *v);
            assert_eq!((get("activities"), get("web_views")), (Some(1), Some(0)), "{image}");
        }
    }

    const SETTINGS_API36: &str = include_str!("../../testdata/androidmem/meminfo-d-api36-settings.txt");

    #[test]
    fn an_api36_report_parses() {
        let m = parse(SETTINGS_API36).expect("meminfo");
        assert_eq!((m.pid, m.process.as_deref()), (Some(1298), Some("com.android.settings")));
        assert_eq!(m.categories.len(), 15);
        let find = |n: &str| m.categories.iter().find(|r| r.name == n).unwrap_or_else(|| panic!("{n}"));
        let native = find("Native Heap");
        assert_eq!(
            (native.pss_bytes, native.private_dirty_bytes, native.private_clean_bytes, native.swapped_dirty_bytes, native.rss_bytes),
            (9257 * 1024, 9196 * 1024, 40 * 1024, Some(1064 * 1024), Some(10088 * 1024))
        );
        assert_eq!(
            (native.heap_size_bytes, native.heap_alloc_bytes, native.heap_free_bytes),
            (Some(21376 * 1024), Some(14895 * 1024), Some(2640 * 1024))
        );
        // The blank heap columns of a row that isn't a heap (padded with spaces in this release).
        assert_eq!((find(".apk mmap").rss_bytes, find(".apk mmap").heap_size_bytes), (Some(31080 * 1024), None));
        assert_eq!(m.total.rss_bytes, Some(149_160 * 1024));
        // From API 29 on, the TOTAL's PSS also counts the swapped PSS: the categories' PSS plus the
        // TOTAL's SwapPss Dirty.
        let pss: u64 = m.categories.iter().map(|r| r.pss_bytes).sum();
        assert_eq!(pss + m.total.swapped_dirty_bytes.expect("swap"), m.total.pss_bytes);
        let details = m.dalvik_details.expect("-d");
        assert_eq!(
            details.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            [
                ".Heap",
                ".LOS",
                ".Zygote",
                ".NonMoving",
                ".LinearAlloc",
                ".GC",
                ".AppJIT",
                ".IndirectRef",
                ".Boot vdex",
                ".App dex",
                ".App vdex",
                ".Boot art"
            ]
        );
        // `.Boot art` is the whole `.art mmap` row.
        assert_eq!(details[11].pss_bytes, find(".art mmap").pss_bytes);
        // The `App Summary`, `Native Allocations`, `SQL` and `DATABASES` blocks around them are skipped.
        let get = |k: &str| m.objects.iter().find(|(n, _)| n == k).map(|(_, v)| *v);
        assert_eq!(m.objects.len(), 12);
        assert_eq!(
            (get("views"), get("activities"), get("proxy_binders"), get("parcel_count"), get("web_views")),
            (Some(164), Some(1), Some(150), Some(93), Some(0))
        );
    }

    #[test]
    fn a_newer_layout_is_read_by_its_header_names() {
        // Android 10+ add `Rss Total` and call the swap column `SwapPss Dirty`; the columns after
        // the first five are blank on rows that aren't heaps.
        let text = "\
** MEMINFO in pid 4321 [com.example.app] **
                   Pss  Private  Private  SwapPss      Rss     Heap     Heap     Heap
                 Total    Dirty    Clean    Dirty    Total     Size    Alloc     Free
                ------   ------   ------   ------   ------   ------   ------   ------
  Native Heap    16164    16120        0       60    17908    24576    20536     4039
     .so mmap     5236     1500     1260        0    11000
        TOTAL    21400    17620     1260       60    28908    24576    20536     4039
";
        let m = parse(text).expect("meminfo");
        assert_eq!(m.categories[0].swapped_dirty_bytes, Some(60 * 1024));
        assert_eq!(m.categories[0].rss_bytes, Some(17908 * 1024));
        assert_eq!(m.categories[0].heap_free_bytes, Some(4039 * 1024));
        assert_eq!((m.categories[1].rss_bytes, m.categories[1].heap_size_bytes), (Some(11000 * 1024), None));
        assert_eq!(m.total.pss_bytes, 21400 * 1024);
        assert!(m.objects.is_empty() && m.dalvik_details.is_none());
    }

    #[test]
    fn what_is_not_a_report_is_refused() {
        for bad in [
            "",
            "No process found for: com.example.nothing\n",
            "** MEMINFO in pid 1 [x] **\n",
            "** MEMINFO in pid 1 [x] **\nfoo\nbar\n---\n  A 1\n",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        let no_total = "** MEMINFO in pid 1 [x] **\n Pss\n Total\n ---\n  Native Heap 1\n";
        assert!(parse(no_total).is_err_and(|e| e.contains("TOTAL")));
    }

    #[test]
    fn object_names_are_snake_case() {
        assert_eq!(snake("ViewRootImpl"), "view_root_impl");
        assert_eq!(snake("Local Binders"), "local_binders");
        assert_eq!(snake("Views"), "views");
        assert_eq!(
            objects("      Assets:      2        AssetManagers:        2"),
            [("assets".to_owned(), 2), ("asset_managers".to_owned(), 2)]
        );
        // An old release's footnote on a count.
        assert_eq!(
            objects("   AppContexts:      6(7)        Activities:        2(7)"),
            [("app_contexts".to_owned(), 6), ("activities".to_owned(), 2)]
        );
    }
}
