//! The handful of offsets and addresses a host-side reader needs from one kernel build, derived
//! from the image once and cached as JSON beside the other builds' (several AVDs share a kernel).
//!
//! The key is the GNU build id, or a SHA-256 of the image when it has none. A layout records what
//! it could not read in `notes` instead of failing: an API 29-31 kernel has symbols but no types,
//! and a reader that only wants `init_task` still gets it.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::btf::{self, Btf};
use super::ikconfig;
use super::image::{self, Header};
use super::kallsyms_image::Table;
use super::{hex, u64_at};

/// Bumped when the JSON's meaning changes, so older cache files are recomputed.
pub const SCHEMA: u32 = 2;

/// Symbols kept: the ones a reader starts from.
pub const SYMBOLS: &[&str] = &[
    "_text",
    "_end",
    "init_task",
    "init_mm",
    "init_pid_ns",
    "swapper_pg_dir",
    "kimage_voffset",
    "memstart_addr",
    "vabits_actual",
    "__per_cpu_offset",
    "jiffies",
    "linux_banner",
    "__start_BTF",
    "__stop_BTF",
];

/// Member paths kept (those the kernel lacks are left out).
pub const OFFSETS: &[&str] = &[
    "task_struct.tasks",
    "task_struct.pid",
    "task_struct.tgid",
    "task_struct.comm",
    "task_struct.real_cred",
    "task_struct.mm",
    "task_struct.active_mm",
    "task_struct.signal",
    "task_struct.group_leader",
    "task_struct.thread_group",
    "task_struct.children",
    "task_struct.sibling",
    "task_struct.real_parent",
    "task_struct.start_time",
    "task_struct.utime",
    "task_struct.stime",
    "task_struct.se.sum_exec_runtime",
    "signal_struct.sum_sched_runtime",
    "cred.uid",
    "cred.euid",
    "mm_struct.pgd",
    "mm_struct.arg_start",
    "mm_struct.arg_end",
    "mm_struct.rss_stat",
    "mm_struct.mm_count",
    "pid_namespace.idr",
    "list_head.next",
    "list_head.prev",
];

/// Structs whose size is kept.
pub const SIZES: &[&str] = &["task_struct", "mm_struct", "cred", "signal_struct", "list_head"];

/// Config options kept.
pub const CONFIG: &[&str] = &[
    "ARM64_VA_BITS",
    "ARM64_VA_BITS_39",
    "ARM64_VA_BITS_48",
    "ARM64_VA_BITS_52",
    "ARM64_4K_PAGES",
    "ARM64_16K_PAGES",
    "ARM64_64K_PAGES",
    "ARM64_PA_BITS",
    "PGTABLE_LEVELS",
    "KALLSYMS_ALL",
    "KALLSYMS_BASE_RELATIVE",
    "RANDOMIZE_BASE",
    "DEBUG_INFO_BTF",
    "RANDSTRUCT_NONE",
    "RANDSTRUCT_FULL",
    "RANDSTRUCT_PERFORMANCE",
    "TICK_CPU_ACCOUNTING",
    "VIRT_CPU_ACCOUNTING_GEN",
    "HZ",
    "SCHEDSTATS",
    "ARM64_MTE",
    "KASAN_HW_TAGS",
    "SMP",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    pub schema: u32,
    /// The cache key: `build_id` or `sha256-<hex of the image>`.
    pub key: String,
    pub build_id: Option<String>,
    /// The `Linux version ...` banner.
    pub version: Option<String>,
    pub text_offset: u64,
    pub image_size: u64,
    /// log2 of the page size, from the config or else the image header.
    pub page_shift: Option<u32>,
    /// `CONFIG_ARM64_VA_BITS`, which with the page size gives TCR's T1SZ.
    pub va_bits: Option<u32>,
    /// The image has BTF (the types behind `offsets` and `sizes`).
    pub btf: bool,
    /// `symbols` are offsets from `kallsyms_relative_base`, which the loader fills in at boot (4.14),
    /// not link addresses.
    #[serde(default)]
    pub symbols_are_offsets: bool,
    /// Symbols of [`SYMBOLS`] the kallsyms tables list, by their link address.
    pub symbols: BTreeMap<String, u64>,
    pub offsets: BTreeMap<String, u64>,
    pub sizes: BTreeMap<String, u64>,
    pub config: BTreeMap<String, String>,
    /// What could not be read, one line each.
    pub notes: Vec<String>,
}

/// The cache key of `image`.
pub fn key(image: &[u8]) -> String {
    image::build_id_hex(image).unwrap_or_else(|| format!("sha256-{}", hex(&Sha256::digest(image))))
}

impl Layout {
    /// Reads what an arm64 `Image` says about itself. Only a foreign file is an error.
    pub fn from_image(image: &[u8]) -> Result<Layout, String> {
        let header = Header::parse(image)?;
        let mut notes = Vec::new();
        let mut layout = Layout {
            schema: SCHEMA,
            key: key(image),
            build_id: image::build_id_hex(image),
            version: image::version(image),
            text_offset: header.text_offset,
            image_size: header.image_size,
            page_shift: header.page_size().map(u64::trailing_zeros),
            va_bits: None,
            btf: false,
            symbols_are_offsets: false,
            symbols: BTreeMap::new(),
            offsets: BTreeMap::new(),
            sizes: BTreeMap::new(),
            config: BTreeMap::new(),
            notes: Vec::new(),
        };
        if layout.build_id.is_none() {
            notes.push("no GNU build id: keyed by the image's SHA-256".to_owned());
        }
        match ikconfig::from_image(image) {
            Ok(Some(config)) => {
                for &name in CONFIG {
                    if let Some(v) = config.get(name) {
                        layout.config.insert(name.to_owned(), v.to_owned());
                    }
                }
                layout.va_bits = config.number("ARM64_VA_BITS").and_then(|n| u32::try_from(n).ok());
                for (opt, shift) in [("ARM64_4K_PAGES", 12), ("ARM64_16K_PAGES", 14), ("ARM64_64K_PAGES", 16)] {
                    if config.is_set(opt) {
                        layout.page_shift = Some(shift);
                    }
                }
            }
            Ok(None) => notes.push("no embedded config (CONFIG_IKCONFIG is off)".to_owned()),
            Err(e) => notes.push(e),
        }
        let mut btf_range = None;
        match Table::parse(image) {
            Ok(table) => {
                layout.symbols_are_offsets = table.relative_base == Some(0);
                for (name, sym) in table.find_all(SYMBOLS) {
                    layout.symbols.insert(name, sym.addr);
                }
                if let (Some(&text), Some(&start), Some(&stop)) =
                    (layout.symbols.get("_text"), layout.symbols.get("__start_BTF"), layout.symbols.get("__stop_BTF"))
                {
                    // The image starts at `_text`.
                    let range = (start.wrapping_sub(text) as usize)..(stop.wrapping_sub(text) as usize);
                    // `__start_BTF` is the blob's first byte: a header, not a symbol's value.
                    if range.start < range.end && range.end <= image.len() && u64_at(image, range.start).is_some() {
                        btf_range = Some(range);
                    }
                }
            }
            Err(e) => notes.push(format!("kallsyms: {e}")),
        }
        let range = btf_range.or_else(|| btf::locate(image));
        match range.as_ref().map(|r| Btf::parse(&image[r.clone()])) {
            Some(Ok(btf)) => {
                layout.btf = true;
                for &path in OFFSETS {
                    if let Some(o) = btf.offset_of(path) {
                        layout.offsets.insert(path.to_owned(), o);
                    }
                }
                for &name in SIZES {
                    if let Some(s) = btf.struct_size(name) {
                        layout.sizes.insert(name.to_owned(), s);
                    }
                }
            }
            Some(Err(e)) => notes.push(format!("BTF: {e}")),
            None => notes.push("no BTF in the image".to_owned()),
        }
        layout.notes = notes;
        Ok(layout)
    }

    /// The layout for `image`: read from `<dir>/<key>.json` when a current one is there, else
    /// derived and written. The bool says it came from the cache. A cache that can't be written
    /// is not an error: the layout is still right.
    pub fn cached(dir: &Path, image: &[u8]) -> Result<(Layout, bool), String> {
        let key = key(image);
        if let Some(l) = Layout::load(dir, &key) {
            return Ok((l, true));
        }
        let layout = Layout::from_image(image)?;
        // A reader that failed on this image may be fixed later: don't pin its answer.
        if !layout.has_read_failure() {
            let _ = layout.store(dir);
        }
        Ok((layout, false))
    }

    /// A reader failed (as opposed to the image lacking BTF or a config): its note says so.
    pub fn has_read_failure(&self) -> bool {
        self.notes.iter().any(|n| n.starts_with("kallsyms:") || n.starts_with("BTF:") || n.starts_with("embedded config"))
    }

    fn path(dir: &Path, key: &str) -> std::path::PathBuf {
        dir.join(format!("{key}.json"))
    }

    /// A cached layout of this schema, or `None` (missing, unreadable, from another schema).
    pub fn load(dir: &Path, key: &str) -> Option<Layout> {
        let layout: Layout = serde_json::from_slice(&std::fs::read(Layout::path(dir, key)).ok()?).ok()?;
        (layout.schema == SCHEMA && layout.key == key).then_some(layout)
    }

    /// Writes the layout atomically (a temp file renamed into place), creating `dir`.
    pub fn store(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".{}.{}.tmp", self.key, std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(&tmp, Layout::path(dir, &self.key)).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use crate::kernel::btf::testing::Writer;
    use crate::kernel::kallsyms_image::testing::{Options, build};
    use crate::kernel::{ikconfig, image};

    pub const TEXT: u64 = 0xffff_ffc0_8000_0000;

    /// A synthetic arm64 image: header, version, note, config, BTF and kallsyms tables, in the
    /// order a real one has them (the BTF is placed where `__start_BTF` says).
    pub fn image(with_btf: bool, with_config: bool, id: &[u8]) -> Vec<u8> {
        let mut img = image::testing::header(0x8_0000, 0x200_0000, 0b0010);
        img.extend(image::testing::note(id));
        img.extend(b"\0Linux version 6.6.66-android15-8-gabc (build@host) #1 SMP\0");
        if with_config {
            img.extend(ikconfig::testing::embed(
                "CONFIG_ARM64_VA_BITS=39\nCONFIG_ARM64_4K_PAGES=y\nCONFIG_KALLSYMS_ALL=y\nCONFIG_HZ=250\n",
            ));
        }
        img.resize(img.len().next_multiple_of(8), 0);
        let blob = if with_btf {
            let mut w = Writer::new();
            let (int, u64_) = (w.int("int", 4), w.int("u64", 8));
            let ch = w.int("char", 1);
            let comm = w.array(ch, int, 16);
            let se = w.struct_("sched_entity", 16, &[("load", u64_, 0), ("sum_exec_runtime", u64_, 8)]);
            let cred = w.struct_("cred", 8, &[("usage", int, 0), ("uid", int, 4)]);
            let cp = w.ptr(cred);
            w.struct_("task_struct", 64, &[("pid", int, 0), ("se", se, 8), ("comm", comm, 24), ("real_cred", cp, 40)]);
            w.build()
        } else {
            Vec::new()
        };
        let btf_at = img.len();
        img.extend(&blob);
        img.resize(img.len().next_multiple_of(8), 0);
        let mut syms = vec![(TEXT, 'T', "_text".to_owned())];
        for i in 0..1100 {
            syms.push((TEXT + 0x1000 + i * 0x40, 't', format!("fn_{i}")));
        }
        syms.push((TEXT + 0x40_0000, 'D', "init_task".into()));
        syms.push((TEXT + 0x40_1000, 'D', "swapper_pg_dir".into()));
        if with_btf {
            syms.push((TEXT + btf_at as u64, 'R', "__start_BTF".into()));
            syms.push((TEXT + (btf_at + blob.len()) as u64, 'R', "__stop_BTF".into()));
        }
        syms.sort();
        let refs: Vec<(u64, char, &str)> = syms.iter().map(|(a, k, n)| (*a, *k, n.as_str())).collect();
        img.extend(build(&refs, Options { relative: true, wide: false, after: true }, 0, TEXT));
        img
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::testing::*;
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("simee-kernel-layout-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_full_image_gives_symbols_offsets_and_config() {
        let l = Layout::from_image(&image(true, true, &[0xab; 20])).unwrap();
        assert_eq!(l.key, "ab".repeat(20));
        assert_eq!(l.version.as_deref(), Some("Linux version 6.6.66-android15-8-gabc (build@host) #1 SMP"));
        assert_eq!((l.text_offset, l.image_size), (0x8_0000, 0x200_0000));
        assert_eq!((l.page_shift, l.va_bits), (Some(12), Some(39)));
        assert_eq!(l.symbols["init_task"], TEXT + 0x40_0000);
        assert_eq!(l.symbols["_text"], TEXT);
        assert!(l.btf);
        assert_eq!(l.offsets["task_struct.se.sum_exec_runtime"], 16);
        assert_eq!(l.offsets["cred.uid"], 4);
        assert!(!l.offsets.contains_key("mm_struct.pgd"));
        assert_eq!(l.sizes["task_struct"], 64);
        assert_eq!(l.config["HZ"], "250");
        assert!(l.notes.is_empty(), "{:?}", l.notes);
    }

    #[test]
    fn an_image_without_btf_or_config_says_so_and_keeps_its_symbols() {
        let l = Layout::from_image(&image(false, false, &[1; 20])).unwrap();
        assert!(!l.btf && l.offsets.is_empty() && l.config.is_empty());
        assert_eq!(l.page_shift, Some(12), "from the header flags");
        assert_eq!(l.va_bits, None);
        assert!(l.symbols.contains_key("init_task"));
        assert!(l.notes.iter().any(|n| n.contains("no BTF")));
        assert!(l.notes.iter().any(|n| n.contains("CONFIG_IKCONFIG")));
    }

    #[test]
    fn btf_is_found_by_its_header_when_kallsyms_cannot_say() {
        let mut img = image(true, true, &[2; 20]);
        // Wreck the token table so kallsyms fails; BTF is still scanned for.
        let at = crate::kernel::find_bytes(&img, b"0\x001\x002\x00", 0).unwrap();
        img[at] = b'#';
        let l = Layout::from_image(&img).unwrap();
        assert!(l.btf && l.symbols.is_empty());
        assert!(l.notes.iter().any(|n| n.starts_with("kallsyms:")));
    }

    #[test]
    fn a_missing_build_id_keys_by_the_images_hash() {
        let mut img = image(false, false, &[3; 20]);
        let at = crate::kernel::find_bytes(&img, b"GNU\0", 0).unwrap();
        img[at] = b'X';
        let l = Layout::from_image(&img).unwrap();
        assert!(l.key.starts_with("sha256-") && l.key.len() == 7 + 64);
        assert_eq!(l.build_id, None);
        assert!(l.notes.iter().any(|n| n.contains("no GNU build id")));
        assert_eq!(key(&img), l.key);
    }

    #[test]
    fn a_foreign_file_is_an_error() {
        assert!(Layout::from_image(&[0; 128]).is_err());
    }

    #[test]
    fn the_cache_is_written_once_and_read_back() {
        let dir = tmp("cache");
        let img = image(true, true, &[4; 20]);
        let (first, hit) = Layout::cached(&dir, &img).unwrap();
        assert!(!hit);
        assert!(dir.join(format!("{}.json", first.key)).exists());
        let (second, hit) = Layout::cached(&dir, &img).unwrap();
        assert!(hit);
        assert_eq!(first, second);
        // The cache answers by key: a different file with the same build id is a hit.
        let mut other = img.clone();
        other.extend(b"trailing");
        assert!(Layout::cached(&dir, &other).unwrap().1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_stale_or_damaged_cache_file_is_recomputed() {
        let dir = tmp("stale");
        let img = image(false, true, &[5; 20]);
        let (l, _) = Layout::cached(&dir, &img).unwrap();
        let path = dir.join(format!("{}.json", l.key));
        let stale = std::fs::read_to_string(&path).unwrap().replace(&format!("\"schema\": {SCHEMA}"), "\"schema\": 0");
        std::fs::write(&path, stale).unwrap();
        assert!(!Layout::cached(&dir, &img).unwrap().1);
        std::fs::write(&path, "{ not json").unwrap();
        assert!(!Layout::cached(&dir, &img).unwrap().1);
        assert!(Layout::cached(&dir, &img).unwrap().1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_read_is_not_cached() {
        let dir = tmp("failed");
        let mut img = image(true, true, &[7; 20]);
        let at = crate::kernel::find_bytes(&img, b"0\x001\x002\x00", 0).unwrap();
        img[at] = b'#';
        let (l, hit) = Layout::cached(&dir, &img).unwrap();
        assert!(!hit && l.has_read_failure());
        assert!(!dir.join(format!("{}.json", l.key)).exists());
        assert!(!Layout::cached(&dir, &img).unwrap().1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unwritable_cache_still_answers() {
        let dir = tmp("ro");
        std::fs::create_dir_all(&dir).unwrap();
        // The cache "directory" is a file.
        let file = dir.join("file");
        std::fs::write(&file, "x").unwrap();
        let (l, hit) = Layout::cached(&file, &image(false, true, &[6; 20])).unwrap();
        assert!(!hit && l.symbols.contains_key("init_task"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
