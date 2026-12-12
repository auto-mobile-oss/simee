//! Identical files across shut-down simulators shared as APFS clones (#2750): what `reclaim
//! {dedupe: true}` replaces. Pure: which files may be shared, how identical files are grouped and
//! which copy of a group the others become clones of. `sim-api` walks the devices' `data`
//! directories into [`Candidate`]s, hashes them, compares each pair byte for byte and clones.
//!
//! Devices of one runtime hold the same downloaded model assets, rendered wallpapers and log string
//! tables as separate copies (measured on the owner's Mac: about half of six iOS 27.2 devices'
//! bytes in files of 4 KiB or more were identical to another device's). Matching is by content,
//! never by path: a wallpaper rendered again lands under a new UUID path with the same bytes.
//!
//! Left alone: files under [`MIN_BYTES`] (the walk and the clone cost more than they free),
//! hard links (`nlink > 1`: replacing one name would split the link), SQLite databases and their
//! journals (written in place by a booted device; never worth sharing), anything that isn't a
//! regular file, and a pair whose extended attributes or file flags differ (a clone carries the
//! source's: a wallpaper on one device carries a backup-exclude attribute its twin lacks). Files are matched only within one runtime and one volume (`st_dev`): a clone
//! can't cross volumes.

use std::collections::BTreeMap;

/// The smallest file a dedupe shares.
pub const MIN_BYTES: u64 = 64 * 1024;

/// A regular file on a device that may be shared: found by the walk, hashed when another file of
/// its runtime, volume and size exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// The device's UDID.
    pub device: String,
    /// The device's runtime: files are only matched within one.
    pub runtime: String,
    /// The path under the device's `data` directory, `/`-separated.
    pub rel: String,
    /// The volume (`st_dev`).
    pub dev: u64,
    pub size: u64,
    /// The content's SHA-256, lowercase hex.
    pub hash: String,
    /// A digest of what a clone carries besides the bytes (extended attributes, file flags);
    /// empty when there is none. Files are matched only when it is equal too: a clone would
    /// otherwise take the shared copy's.
    pub meta: String,
}

/// One file replaced by a clone of another with the same content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    /// The device whose file is replaced, and the file under its `data` directory.
    pub device: String,
    pub rel: String,
    /// The device and file it becomes a clone of.
    pub source_device: String,
    pub source_rel: String,
    pub size: u64,
    pub hash: String,
    pub meta: String,
}

impl Replacement {
    /// Its line in the plan token: what is replaced by what, and the content they share.
    pub fn token_line(&self) -> String {
        format!("dedupe\t{}\t{}\t{}\t{}\t{}\t{}", self.device, self.rel, self.source_device, self.source_rel, self.hash, self.meta)
    }
}

/// Whether a file named `name` is a SQLite database or one of its journals, by name: never shared.
pub fn is_sqlite_name(name: &str) -> bool {
    const SUFFIXES: [&str; 8] = [".db", ".sqlite", ".sqlite3", ".sqlitedb", ".storedata", "-wal", "-shm", "-journal"];
    let lower = name.to_ascii_lowercase();
    SUFFIXES.iter().any(|s| lower.ends_with(s))
}

/// The first bytes of every SQLite database file.
pub const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// Whether a file starting with `head` is a SQLite database, whatever its name.
pub fn is_sqlite_header(head: &[u8]) -> bool {
    head.starts_with(SQLITE_HEADER)
}

/// Whether a regular file of `size` bytes with `nlink` names may be shared.
pub fn is_candidate(name: &str, size: u64, nlink: u64) -> bool {
    size >= MIN_BYTES && nlink == 1 && !is_sqlite_name(name)
}

/// The key two files must share to be compared at all: runtime, volume and size.
pub type SizeKey = (String, u64, u64);

/// The keys held by more than one file: only those files are worth hashing.
pub fn shared_sizes(files: impl IntoIterator<Item = SizeKey>) -> std::collections::BTreeSet<SizeKey> {
    let mut count: BTreeMap<SizeKey, usize> = BTreeMap::new();
    for k in files {
        *count.entry(k).or_default() += 1;
    }
    count.into_iter().filter(|(_, n)| *n > 1).map(|(k, _)| k).collect()
}

/// The replacements: within each group of identical files (runtime, volume, size, hash and
/// [`Candidate::meta`]), the
/// first by device then path stays and every other becomes a clone of it. Sorted by device, then
/// path.
pub fn plan(candidates: &[Candidate]) -> Vec<Replacement> {
    let mut groups: BTreeMap<(&str, u64, u64, &str, &str), Vec<&Candidate>> = BTreeMap::new();
    for c in candidates {
        groups.entry((c.runtime.as_str(), c.dev, c.size, c.hash.as_str(), c.meta.as_str())).or_default().push(c);
    }
    let mut out: Vec<Replacement> = Vec::new();
    for mut members in groups.into_values().filter(|g| g.len() > 1) {
        members.sort_by(|a, b| (&a.device, &a.rel).cmp(&(&b.device, &b.rel)));
        let source = members[0];
        out.extend(members[1..].iter().map(|c| Replacement {
            device: c.device.clone(),
            rel: c.rel.clone(),
            source_device: source.device.clone(),
            source_rel: source.rel.clone(),
            size: c.size,
            hash: c.hash.clone(),
            meta: c.meta.clone(),
        }));
    }
    out.sort_by(|a, b| (&a.device, &a.rel).cmp(&(&b.device, &b.rel)));
    out
}

/// What a dedupe does to one device: the files it replaces and their bytes, and how many of its
/// files others become clones of.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceSummary {
    pub files: usize,
    pub bytes: u64,
    pub source_of: usize,
}

/// Each device's summary, every device in `replacements` named (as a replaced or a source file).
pub fn summaries(replacements: &[Replacement]) -> BTreeMap<String, DeviceSummary> {
    let mut out: BTreeMap<String, DeviceSummary> = BTreeMap::new();
    for r in replacements {
        let d = out.entry(r.device.clone()).or_default();
        d.files += 1;
        d.bytes += r.size;
        out.entry(r.source_device.clone()).or_default().source_of += 1;
    }
    out
}

/// The devices whose files `device`'s replacements are clones of (itself included when a file is
/// a copy of another of its own): each must still be shut down when they are cloned.
pub fn sources_of<'a>(replacements: &'a [Replacement], device: &str) -> std::collections::BTreeSet<&'a str> {
    replacements.iter().filter(|r| r.device == device).map(|r| r.source_device.as_str()).collect()
}

/// What sits in a temporary file's name between the replaced file's name and the run's pid.
const TEMP_TAG: &str = ".simee-dedupe-";

/// The temporary name beside `name` a run with process id `pid` clones into, its `seq`th:
/// `.<name>.simee-dedupe-<pid>-<seq>`.
pub fn temp_name(name: &str, pid: u32, seq: u64) -> String {
    format!(".{name}{TEMP_TAG}{pid}-{seq}")
}

/// The process id in `name` when it is exactly a [`temp_name`] (a hidden name, a non-empty
/// replaced name, the tag, then `<pid>-<seq>` in decimal digits); `None` for anything else, so a
/// file of the device's own is never taken for one.
pub fn temp_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix('.')?;
    let (base, ids) = rest.rsplit_once(TEMP_TAG)?;
    let (pid, seq) = ids.split_once('-')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if base.is_empty() || !digits(pid) || !digits(seq) || seq.parse::<u64>().is_err() {
        return None;
    }
    pid.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(device: &str, rel: &str, size: u64, hash: &str) -> Candidate {
        Candidate {
            device: device.into(),
            runtime: "iOS-27-2".into(),
            rel: rel.into(),
            dev: 1,
            size,
            hash: hash.into(),
            meta: String::new(),
        }
    }

    #[test]
    fn identical_files_become_clones_of_the_first_by_device_then_path() {
        let files = [
            c("B", "Poster/uuid-2/snap", 200_000, "h1"),
            c("A", "Poster/uuid-1/snap", 200_000, "h1"),
            c("C", "Poster/uuid-3/snap", 200_000, "h1"),
            c("A", "MobileAsset/x", 300_000, "h2"),
            c("B", "MobileAsset/x", 300_000, "h3"),
        ];
        let plan = plan(&files);
        let lines: Vec<(&str, &str, &str, &str)> =
            plan.iter().map(|r| (r.device.as_str(), r.rel.as_str(), r.source_device.as_str(), r.source_rel.as_str())).collect();
        assert_eq!(
            lines,
            [("B", "Poster/uuid-2/snap", "A", "Poster/uuid-1/snap"), ("C", "Poster/uuid-3/snap", "A", "Poster/uuid-1/snap")],
            "matched by content under new paths; the same path with other bytes stays"
        );
        let s = summaries(&plan);
        assert_eq!(s["A"], DeviceSummary { files: 0, bytes: 0, source_of: 2 });
        assert_eq!(s["B"], DeviceSummary { files: 1, bytes: 200_000, source_of: 0 });
        assert_eq!(sources_of(&plan, "C").into_iter().collect::<Vec<_>>(), ["A"]);
    }

    #[test]
    fn files_match_only_within_one_runtime_volume_and_size() {
        let other_runtime = Candidate { runtime: "iOS-26-5".into(), ..c("B", "x", 100_000, "h") };
        let other_volume = Candidate { dev: 2, ..c("C", "x", 100_000, "h") };
        assert!(plan(&[c("A", "x", 100_000, "h"), other_runtime, other_volume]).is_empty());
        // Other extended attributes or flags: never matched (a clone carries the source's), but
        // two that agree with each other still are.
        let tagged = |d: &str| Candidate { meta: "backup-exclude".into(), ..c(d, "x", 100_000, "h") };
        let p = plan(&[c("A", "x", 100_000, "h"), tagged("B"), tagged("C")]);
        assert_eq!(p.iter().map(|r| (r.device.as_str(), r.source_device.as_str())).collect::<Vec<_>>(), [("C", "B")]);
        // A copy inside one device is shared too: it is the same volume.
        let within = plan(&[c("A", "a", 100_000, "h"), c("A", "b", 100_000, "h")]);
        assert_eq!(within.len(), 1);
        assert_eq!((within[0].rel.as_str(), within[0].source_rel.as_str()), ("b", "a"));
    }

    #[test]
    fn small_files_hard_links_and_sqlite_are_never_candidates() {
        assert!(is_candidate("snapshot.ktx", MIN_BYTES, 1));
        assert!(!is_candidate("snapshot.ktx", MIN_BYTES - 1, 1), "under 64 KiB");
        assert!(!is_candidate("snapshot.ktx", MIN_BYTES, 2), "a hard link");
        for name in ["Photos.sqlite", "x.db", "store.db-wal", "store.db-shm", "a.sqlite3", "UAF.SQLITE", "j-journal", "Model.storedata"] {
            assert!(!is_candidate(name, 1 << 20, 1), "{name}");
        }
        assert!(is_sqlite_header(b"SQLite format 3\0\x10\x00"));
        assert!(!is_sqlite_header(b"SQLite format 3"), "too short");
        assert!(!is_sqlite_header(b"bplist00"));
    }

    #[test]
    fn only_sizes_two_files_share_are_hashed() {
        let keys = [("r".to_owned(), 1, 10), ("r".to_owned(), 1, 10), ("r".to_owned(), 1, 11), ("s".to_owned(), 1, 11)];
        assert_eq!(shared_sizes(keys).into_iter().collect::<Vec<_>>(), [("r".to_owned(), 1, 10)]);
    }

    #[test]
    fn the_token_line_names_both_files_and_the_content() {
        let r = &plan(&[c("A", "a", 100_000, "h"), c("B", "b", 100_000, "h")])[0];
        assert_eq!(r.token_line(), "dedupe\tB\tb\tA\ta\th\t");
    }

    #[test]
    fn a_temp_name_is_recognized_exactly() {
        let name = temp_name("snapshot.ktx", 4242, 7);
        assert_eq!(name, ".snapshot.ktx.simee-dedupe-4242-7");
        assert_eq!(temp_pid(&name), Some(4242));
        assert_eq!(temp_pid(&temp_name(".hidden.simee-dedupe-1-2", 9, 0)), Some(9), "the last tag counts");
        for other in [
            "snapshot.ktx",
            "snapshot.ktx.simee-dedupe-4242-7",
            "..simee-dedupe-4242-7",
            ".a.simee-dedupe-4242",
            ".a.simee-dedupe-4242-",
            ".a.simee-dedupe--7",
            ".a.simee-dedupe-42x-7",
            ".a.simee-dedupe-42-7x",
            ".a.simee-dedupe-+42-7",
            ".a.simee-dedupe-42-7-1",
            ".a.simee-dedupe-99999999999-1",
            ".a.simee-dedupes-42-7",
        ] {
            assert_eq!(temp_pid(other), None, "{other}");
        }
    }
}
