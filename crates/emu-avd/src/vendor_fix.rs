//! The fixes a boot lays over an image's prebuilt vendor files (`sim_core::vendor_fix`): writes
//! over the system disk's in-memory copy, where the `vendor` logical partition (in `super`) holds
//! the file. The SDK's image and the AVD directory are never written; a boot without a fix that
//! matches is the image's own.
//!
//! The vendor partition is an ext4 filesystem (dynamic partitions, no dm-verity on emu's boots:
//! `dmctl table vendor` is one `linear` target), so a fix is the file's bytes rewritten in place,
//! at the blocks its extents name. Play Store images have an EROFS one with the files compressed: there
//! a new file with the fix in it takes the old one's place, in blocks the filesystem doesn't use (#4729).
//! A boot lays several patches over one disk, so each is given what is laid over it already.
//! A fix whose file isn't there, or is another build, changes nothing, and neither does a vendor layout
//! this can't read (no GPT, several pieces). A block another file also maps is an error: the fix is refused.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;

use emu_ext4::erofs::{Editor, is_erofs};
use emu_ext4::read::Reader;
use sim_core::hostfs::FileExt as _;
use sim_core::vendor_fix::{self, VendorFix};

use crate::debug_boot::{NOT_GPT, PIECES, partition};

/// Bytes laid over the system image: the byte offset, and what is there then.
pub type Write = (u64, Vec<u8>);

/// What a boot lays over the system disk for the image's vendor fixes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Patch {
    /// (byte offset in the system image, bytes).
    pub writes: Vec<Write>,
    /// What each applied fix does, for the boot plan.
    pub fixed: Vec<&'static str>,
}

impl Patch {
    pub fn is_empty(&self) -> bool {
        self.writes.is_empty()
    }

    /// Adds the writes that put `edits` (byte, bytes) into the file at `path` of `fs`, which starts at `base`.
    fn add(&mut self, base: u64, fs: &Reader<'_>, path: &str, edits: &[(u64, Vec<u8>)]) -> Result<(), String> {
        // All at once: each call looks at every file of the partition.
        let ranges: Vec<(u64, u64)> = edits.iter().map(|(at, bytes)| (*at, bytes.len() as u64)).collect();
        let places = fs.byte_runs_of(path, &ranges).map_err(|e| format!("{path}: {e}"))?;
        for ((_, bytes), runs) in edits.iter().zip(places) {
            let mut from = 0usize;
            for (off, n) in runs {
                let n = n as usize;
                self.writes.push((base + off, bytes[from..from + n].to_vec()));
                from += n;
            }
        }
        Ok(())
    }

    /// Adds what `fs`, which starts at `base` of `image`, changes over `laid`: the blocks it took, whole, and of any other block the
    /// bytes that differ. Such a block holds many files' inodes and small contents, and another patch may change one of those.
    fn add_edits(&mut self, image: &File, base: u64, laid: &[Write], fs: &Editor<'_>) -> std::io::Result<()> {
        for (off, block) in fs.writes() {
            if fs.is_new(off) {
                self.writes.push((base + off, block));
            } else {
                self.add_changes(image, laid, base + off, &block)?;
            }
        }
        Ok(())
    }

    /// Adds the bytes of `block`, meant for byte `at` of `image` with `laid` over it, that differ from what is there.
    fn add_changes(&mut self, image: &File, laid: &[Write], at: u64, block: &[u8]) -> std::io::Result<()> {
        let mut old = vec![0u8; block.len()];
        image.read_exact_at(&mut old, at)?;
        for (off, data) in laid {
            let (from, to) = ((*off).max(at), (off + data.len() as u64).min(at + block.len() as u64));
            if from < to {
                old[(from - at) as usize..(to - at) as usize].copy_from_slice(&data[(from - off) as usize..(to - off) as usize]);
            }
        }
        let mut from = 0;
        while let Some(start) = (from..block.len()).find(|&i| block[i] != old[i]) {
            let end = (start..block.len()).find(|&i| block[i] == old[i]).unwrap_or(block.len());
            self.writes.push((at + start as u64, block[start..end].to_vec()));
            from = end;
        }
        Ok(())
    }
}

/// The fixes for an AVD's image: none (without reading the image) unless one is for its API level.
pub fn for_avd(avd: &crate::Avd) -> Option<Result<Patch, String>> {
    for_image(avd, &avd.system_image())
}

/// [`for_avd`] computed from `system_img`, the image the boot actually reads (a
/// `-writable-system` boot's copy, #3593).
pub fn for_image(avd: &crate::Avd, system_img: &Path) -> Option<Result<Patch, String>> {
    let mut fixes = wanted(avd.api_level(), avd.sensor_mask()).peekable();
    fixes.peek()?;
    Some(patch(system_img, &[], fixes))
}

/// The fixes for a device of API level `api` with the sensors in `sensors`: the wrist tilt sensor's only where it has one.
fn wanted(api: Option<u32>, sensors: u32) -> impl Iterator<Item = &'static VendorFix> {
    let tilts = sim_core::goldfish::sensor_handle("wrist-tilt").is_some_and(|h| sensors & (1 << h) != 0);
    vendor_fix::for_api(api).chain(vendor_fix::WRIST_TILT.iter().filter(move |f| tilts && Some(f.api) == api))
}

/// `EMU_GUEST_WAITS=sleep` changes the guest's waits for the host. Without it they stay as shipped: with the change apps
/// crashed more (#6310).
pub const WAITS_ENV: &str = "EMU_GUEST_WAITS";

/// Whether a boot changes the guest's waits for the host ([`sleeping_waits`]), `var` being [`WAITS_ENV`]'s value.
pub fn waits_wanted(var: Option<&str>) -> Result<bool, String> {
    match var {
        None | Some("" | "stock") => Ok(false),
        Some("sleep") => Ok(true),
        Some(other) => Err(format!("{WAITS_ENV} is `stock` (the default) or `sleep`, not `{other}`")),
    }
}

/// The writes that make the guest's graphics driver sleep while it waits for the host (`vendor_fix::SLEEPING_WAITS`), over
/// `system_img` with `laid` over it. Empty when the image has no build they are for, and the image isn't read when none is for its
/// API level. On an EROFS vendor (Play Store images), whose unused blocks don't hold the driver uncompressed, the compressed
/// clusters are changed where they are, and a library whose clusters have no room for it stays as it is (#5968).
pub fn sleeping_waits(avd: &crate::Avd, system_img: &Path, laid: &[Write]) -> Result<Patch, String> {
    let mut fixes = vendor_fix::SLEEPING_WAITS.iter().filter(|f| avd.is_x86_64() && Some(f.api) == avd.api_level()).peekable();
    if fixes.peek().is_none() { Ok(Patch::default()) } else { patch_by(system_img, laid, fixes, true) }
}

/// The writes that keep the guest's Vulkan driver from telling a thread of a half-filled list of extensions (`vendor_fix::EXTENSION_LISTS` or, by the AVD's ABI, `EXTENSION_LISTS_ARM64`), over
/// `system_img` with `laid` over it. Empty as [`sleeping_waits`] is, and on an EROFS vendor changed where the file is, like them.
pub fn extension_lists(avd: &crate::Avd, system_img: &Path, laid: &[Write]) -> Result<Patch, String> {
    let lists = if avd.is_x86_64() { vendor_fix::EXTENSION_LISTS } else { vendor_fix::EXTENSION_LISTS_ARM64 };
    let mut fixes = lists.iter().filter(|f| Some(f.api) == avd.api_level()).peekable();
    if fixes.peek().is_none() { Ok(Patch::default()) } else { patch_by(system_img, laid, fixes, true) }
}

/// The writes that apply `fixes` to the vendor partition of `system_img` (a GPT disk whose `super`
/// holds `vendor`), over what is `laid` over it already. A fix whose file is missing or is another build, as the
/// image has it, is skipped, and so is every fix when the vendor is neither ext4 nor EROFS or the disk's layout isn't
/// one this reads (no GPT, a vendor in pieces): nothing is written, and no error is reported.
pub fn patch<'a>(system_img: &Path, laid: &[Write], fixes: impl IntoIterator<Item = &'a VendorFix>) -> Result<Patch, String> {
    patch_by(system_img, laid, fixes, false)
}

/// [`patch`], where on EROFS `in_place` changes the compressed file where it is (`Editor::edit_in_place`), and skips a fix that
/// has no room there, instead of writing a new file.
fn patch_by<'a>(
    system_img: &Path,
    laid: &[Write],
    fixes: impl IntoIterator<Item = &'a VendorFix>,
    in_place: bool,
) -> Result<Patch, String> {
    let image = File::open(system_img).map_err(|e| format!("{}: {e}", system_img.display()))?;
    in_vendor(system_img, laid, |base, mut fs| {
        let mut out = Patch::default();
        // Two fixes may be for one file, which is read once: it is compressed on EROFS.
        let mut shipped: BTreeMap<&str, Option<Vec<u8>>> = BTreeMap::new();
        for fix in fixes {
            let contents = match shipped.entry(fix.path) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => e.insert(found(fix.path, fs.shipped(fix.path))?),
            };
            let Some(edits) = contents.as_ref().and_then(|c| vendor_fix::edits(fix, c)) else { continue };
            match &mut fs {
                Vendor::Ext4(fs) => out.add(base, fs, fix.path, &edits)?,
                Vendor::Erofs { now, .. } if in_place => {
                    if !now.edit_in_place(fix.path, &edits).map_err(|e| format!("{}: {e}", fix.path))? {
                        continue;
                    }
                }
                Vendor::Erofs { now, .. } => {
                    let fail = |e| format!("{}: {e}", fix.path);
                    let mut data = now.read(fix.path).map_err(fail)?;
                    for (at, bytes) in edits {
                        let at = at as usize;
                        let place = data.get_mut(at..at + bytes.len());
                        place.ok_or_else(|| format!("{}: shorter than the image's", fix.path))?.copy_from_slice(&bytes);
                    }
                    now.replace_file(fix.path, &data).map_err(fail)?;
                }
            }
            out.fixed.push(fix.what);
        }
        if let (Vendor::Erofs { now, .. }, false) = (&fs, out.fixed.is_empty()) {
            out.add_edits(&image, base, laid, now).map_err(|e| format!("the vendor partition: {e}"))?;
        }
        Ok(out)
    })
}

/// The writes that make the vendor file at `path` what `change` answers for its contents, which has to be as long as they
/// are. Empty when the file isn't there, or `change` has none. `what` says what it is for. On an ext4 vendor the file's own bytes
/// are written; on an EROFS one (Play Store images), where it is compressed, a new file takes its place (`Editor::replace_file`).
pub(crate) fn rewrite(
    system_img: &Path,
    laid: &[Write],
    path: &str,
    what: &'static str,
    change: impl FnOnce(&[u8]) -> Option<Vec<u8>>,
) -> Result<Patch, String> {
    let image = File::open(system_img).map_err(|e| format!("{}: {e}", system_img.display()))?;
    in_vendor(system_img, laid, |base, fs| {
        let mut out = Patch::default();
        let Some(contents) = found(path, fs.read(path))? else { return Ok(out) };
        let Some(new) = change(&contents).filter(|n| n.len() == contents.len()) else { return Ok(out) };
        match fs {
            Vendor::Ext4(fs) => out.add(base, &fs, path, &[(0, new)])?,
            Vendor::Erofs { mut now, .. } => {
                now.replace_file(path, &new).and_then(|()| out.add_edits(&image, base, laid, &now)).map_err(|e| format!("{path}: {e}"))?
            }
        }
        out.fixed.push(what);
        Ok(out)
    })
}

/// The vendor partition's filesystem.
enum Vendor<'a> {
    Ext4(Reader<'a>),
    Erofs {
        /// As the image has it.
        shipped: Box<Editor<'a>>,
        /// With what is laid over it.
        now: Box<Editor<'a>>,
    },
}

impl<'a> Vendor<'a> {
    /// The one of `len` bytes at `base`, with `laid` over the disk. Another kind is an `InvalidData` error.
    fn open(file: &'a File, base: u64, len: u64, laid: &[Write]) -> std::io::Result<Vendor<'a>> {
        if !is_erofs(file, base)? {
            return Reader::open(file, base, len).map(Vendor::Ext4);
        }
        let mut tail = [0u8; 64];
        file.read_exact_at(&mut tail, base + len.saturating_sub(64))?;
        let open = || Editor::open(file, base, len, crate::system_ca::erofs_free(&tail, len)).map(Box::new);
        let mut now = open()?;
        let own = laid.iter().filter(|(off, _)| (base..base + len).contains(off));
        now.lay(own.map(|(off, data)| (off - base, data.clone())))?;
        Ok(Vendor::Erofs { shipped: open()?, now })
    }

    /// The file at `path` as the image has it.
    fn shipped(&self, path: &str) -> std::io::Result<Vec<u8>> {
        match self {
            Vendor::Ext4(fs) => fs.read(path),
            Vendor::Erofs { shipped, .. } => shipped.read(path),
        }
    }

    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        match self {
            Vendor::Ext4(fs) => fs.read(path),
            Vendor::Erofs { now, .. } => now.read(path),
        }
    }
}

/// What reading `path` gave, None when it isn't there.
fn found(path: &str, read: std::io::Result<Vec<u8>>) -> Result<Option<Vec<u8>>, String> {
    match read {
        Ok(c) => Ok(Some(c)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

/// `make`'s patch for the vendor partition of `system_img` with `laid` over it, given where it starts and its filesystem. Empty when the disk or
/// the partition isn't one this reads.
fn in_vendor(system_img: &Path, laid: &[Write], make: impl FnOnce(u64, Vendor<'_>) -> Result<Patch, String>) -> Result<Patch, String> {
    let file = File::open(system_img).map_err(|e| format!("{}: {e}", system_img.display()))?;
    let (base, len) = match partition(&file, "vendor", false) {
        Ok(found) => found,
        // A disk with no GPT or a vendor in pieces is a layout no fix is written for.
        Err(e) if e.contains(NOT_GPT) || e.contains(PIECES) => return Ok(Patch::default()),
        Err(e) => return Err(e),
    };
    match Vendor::open(&file, base, len, laid) {
        Ok(fs) => make(base, fs),
        // Neither ext4 nor EROFS.
        Err(e) if e.kind() == ErrorKind::InvalidData => Ok(Patch::default()),
        Err(e) => Err(format!("the vendor partition: {e}")),
    }
}

/// The text of the file at `path` in the vendor partition of `system_img`. None when it isn't there, or when the disk or the
/// partition isn't one this reads ([`patch`]).
pub fn vendor_text(system_img: &Path, path: &str) -> Option<String> {
    let file = File::open(system_img).ok()?;
    let (base, len) = partition(&file, "vendor", false).ok()?;
    let bytes = Vendor::open(&file, base, len, &[]).ok()?.read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{gpt, lp, vendor_image};
    use sim_core::vendor_fix::Edit;

    const PATH: &str = "/bin/hw/allocator";

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("emu-avd-vendor-fix-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("scratch");
        d
    }

    /// [`vendor_image`] with `/bin/hw/allocator` holding `data`.
    fn image(dir: &Path, data: &[u8]) -> std::path::PathBuf {
        vendor_image(dir, PATH, data)
    }

    fn sha(b: &[u8]) -> &'static str {
        let mut r = b;
        Box::leak(sim_core::desktop_fetch::sha256_hex(&mut r).expect("sha").into_boxed_str())
    }

    #[test]
    fn a_vendor_file_reads_as_text_and_what_cannot_be_read_is_none() {
        let dir = scratch("text");
        let img = image(&dir, b"service vendor.uwb_hal\n");
        assert_eq!(vendor_text(&img, PATH).as_deref(), Some("service vendor.uwb_hal\n"));
        assert_eq!(vendor_text(&img, "/etc/none.rc"), None);
        assert_eq!(vendor_text(&dir.join("no.img"), PATH), None);
        std::fs::write(dir.join("flat.img"), [0u8; 4096]).expect("flat");
        assert_eq!(vendor_text(&dir.join("flat.img"), PATH), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_a_device_with_the_wrist_tilt_sensor_gets_its_fixes() {
        let tilt = 1 << sim_core::goldfish::sensor_handle("wrist-tilt").expect("a handle");
        let count = |api, sensors| wanted(Some(api), sensors).filter(|f| vendor_fix::WRIST_TILT.contains(f)).count();
        for api in [34, 35, 36] {
            assert_eq!((count(api, tilt), count(api, !tilt)), (2, 0), "API {api}: one build per ABI");
        }
        assert_eq!((count(33, tilt), count(37, tilt)), (0, 0));
        assert_eq!(wanted(Some(36), !tilt).count(), 0, "an API 36 phone's image isn't read");
        assert_eq!(wanted(None, tilt).count(), 0);
    }

    #[test]
    fn a_matching_build_is_rewritten_in_place_and_reads_back_fixed() {
        let dir = scratch("match");
        let data: Vec<u8> = (0..3 * 4096 + 77).map(|i| (i * 7 % 251) as u8).collect();
        let img = image(&dir, &data);
        // One edit inside a block, one across a block boundary.
        let (a_at, b_at) = (100u64, 4096 - 2);
        let a_before: &'static [u8] = Box::leak(data[100..104].to_vec().into_boxed_slice());
        let b_before: &'static [u8] = Box::leak(data[b_at as usize..b_at as usize + 4].to_vec().into_boxed_slice());
        let fix = VendorFix {
            api: 35,
            path: PATH,
            sha256: sha(&data),
            edits: Box::leak(Box::new([
                Edit { at: a_at, before: a_before, after: &[1, 2, 3, 4] },
                Edit { at: b_at, before: b_before, after: &[5, 6, 7, 8] },
            ])),
            what: "test fix",
        };
        let p = patch(&img, &[], [&fix]).expect("patch");
        assert_eq!(p.fixed, vec!["test fix"]);
        assert_eq!(p.writes.len(), 3, "one write, then two for the edit across blocks");
        // Laid over a copy, as emu lays it over its in-memory one, the file reads back changed.
        let f = File::options().read(true).write(true).open(&img).expect("open");
        for (off, b) in &p.writes {
            f.write_all_at(b, *off).expect("apply");
        }
        let (base, len) = partition(&f, "vendor", false).expect("vendor");
        let got = emu_ext4::read::Reader::open(&f, base, len).expect("fs").read(PATH).expect("read");
        let mut want = data.clone();
        want[100..104].copy_from_slice(&[1, 2, 3, 4]);
        want[b_at as usize..b_at as usize + 4].copy_from_slice(&[5, 6, 7, 8]);
        assert_eq!(got, want);
        // The fixed file is no longer the build the fix is for: a second pass changes nothing.
        assert!(patch(&img, &[], [&fix]).expect("again").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #4729: a Play Store image's vendor, with every patch of a boot laid over the ones before.
    #[test]
    fn a_fix_goes_into_a_compressed_file_where_it_is_or_not_at_all() {
        let dir = scratch("erofs-in-place");
        let data: Vec<u8> = (0..6 * 4096u32).map(|i| (i / 9 % 200) as u8).collect();
        let img = crate::testing::vendor_image_erofs(&dir, PATH, &data, true);
        let fix = |at: usize, after: Vec<u8>, what| {
            let before = Box::leak(data[at..at + after.len()].to_vec().into_boxed_slice());
            let edits = Box::leak(Box::new([Edit { at: at as u64, before, after: Box::leak(after.into_boxed_slice()) }]));
            VendorFix { api: 35, path: PATH, sha256: sha(&data), edits, what }
        };
        // Bytes with no pattern don't fit into a cluster of 4 KiB.
        let mut x = 1u32;
        let noise = std::iter::repeat_with(|| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        });
        let (small, big, later) =
            (fix(100, vec![1, 2, 3, 4], "small"), fix(9000, noise.take(6000).collect(), "big"), fix(20_000, vec![9; 4], "later"));
        let done = patch_by(&img, &[], [&small, &big], true).expect("in place");
        assert_eq!(done.fixed, ["small"]);
        let mut laid = done.writes;
        assert!(laid.iter().map(|w| w.1.len()).sum::<usize>() <= 4096, "one cluster");
        laid.extend(patch_by(&img, &laid, [&later], true).expect("over the first").writes);
        let mut want = data.clone();
        want[100..104].copy_from_slice(&[1, 2, 3, 4]);
        want[20_000..20_004].fill(9);
        let f = File::options().read(true).write(true).open(&img).expect("open");
        for (off, bytes) in &laid {
            f.write_all_at(bytes, *off).expect("apply");
        }
        let (base, len) = partition(&f, "vendor", false).expect("vendor");
        assert_eq!(Editor::open(&f, base, len, 0..0).expect("still EROFS").read(PATH).expect("read"), want);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn patches_of_an_erofs_vendor_add_up() {
        let dir = scratch("erofs");
        // Zeros at the end: a new block that is the same as the empty one below it has to be written all the same.
        let mut data: Vec<u8> = (0..2 * 4096).map(|i| (i * 7 % 251) as u8).collect();
        data.resize(5 * 4096, 0);
        let img = crate::testing::vendor_image_erofs(&dir, PATH, &data, false);
        let before = |at: usize| -> &'static [u8] { Box::leak(data[at..at + 4].to_vec().into_boxed_slice()) };
        let fix = |at: usize, after: &'static [u8], what| {
            let edits = Box::leak(Box::new([Edit { at: at as u64, before: before(at), after }]));
            VendorFix { api: 35, path: PATH, sha256: sha(&data), edits, what }
        };
        let (a, b, c) = (fix(100, &[1, 2, 3, 4], "a"), fix(4094, &[5, 6, 7, 8], "b"), fix(9000, &[9, 9, 9, 9], "c"));
        let first = patch(&img, &[], [&a, &b]).expect("the first");
        assert_eq!(first.fixed, ["a", "b"]);
        let mut laid = first.writes;
        // The same file again, by the build the image has, then by what it holds now.
        let second = patch(&img, &laid, [&c]).expect("the second");
        assert_eq!(second.fixed, ["c"]);
        laid.extend(second.writes);
        let mut want = data.clone();
        want[100..104].copy_from_slice(&[1, 2, 3, 4]);
        want[4094..4098].copy_from_slice(&[5, 6, 7, 8]);
        want[9000..9004].copy_from_slice(&[9, 9, 9, 9]);
        let third = rewrite(&img, &laid, PATH, "d", |now| {
            assert_eq!(now, want);
            let mut new = now.to_vec();
            new[0] = !new[0];
            Some(new)
        });
        laid.extend(third.expect("the third").writes);
        want[0] = !want[0];

        let f = File::options().read(true).write(true).open(&img).expect("open");
        for (off, bytes) in &laid {
            f.write_all_at(bytes, *off).expect("apply");
        }
        let (base, len) = partition(&f, "vendor", false).expect("vendor");
        let fs = Editor::open(&f, base, len, 0..0).expect("still EROFS");
        assert_eq!(fs.read(PATH).expect("read"), want);
        // Another build, and nothing to do, write nothing.
        let other = VendorFix { sha256: "00", ..a };
        assert_eq!(patch(&img, &laid, [&other]), Ok(Patch::default()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn another_build_a_missing_file_or_no_vendor_partition_changes_nothing() {
        let dir = scratch("other");
        let img = image(&dir, b"another build of the allocator");
        let real = &sim_core::vendor_fix::ALLOCATOR_YV12_API35;
        assert_eq!(patch(&img, &[], [real]).expect("other build"), Patch::default());
        let missing = VendorFix { path: "/bin/hw/nope", ..*real };
        assert_eq!(patch(&img, &[], [&missing]).expect("missing"), Patch::default());
        // An image without a vendor partition is an error the boot reports, not a crash.
        let sys_dir = dir.join("sys");
        std::fs::create_dir_all(&sys_dir).expect("sys dir");
        let (sys, _) = crate::testing::system_img(&sys_dir, false);
        assert!(patch(&sys, &[], [real]).expect_err("no vendor").contains("no vendor partition"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_guests_waits_are_as_shipped_unless_sleeps_are_asked_for() {
        assert_eq!([None, Some(""), Some("sleep"), Some("stock")].map(waits_wanted), [Ok(false), Ok(false), Ok(true), Ok(false)]);
        assert!(waits_wanted(Some("no")).expect_err("a typo").contains("EMU_GUEST_WAITS"));
    }

    #[test]
    fn a_vendor_layout_that_cant_be_read_changes_nothing_and_says_nothing() {
        let real = &sim_core::vendor_fix::ALLOCATOR_YV12_API35;
        let dir = scratch("layouts");
        // Neither ext4 nor EROFS: the superblock's magic is wiped.
        let img = image(&dir, b"data");
        let f = File::options().read(true).write(true).open(&img).expect("open");
        let (base, _) = partition(&f, "vendor", false).expect("vendor");
        f.write_all_at(&[0, 0], base + 1024 + 0x38).expect("wipe magic");
        assert_eq!(patch(&img, &[], [real]), Ok(Patch::default()), "not ext4");
        // Not a GPT disk.
        let plain = dir.join("plain.img");
        std::fs::write(&plain, vec![0u8; 1 << 20]).expect("plain");
        assert_eq!(patch(&plain, &[], [real]), Ok(Patch::default()), "no GPT");
        // A vendor in two pieces.
        let (super_lba, sectors) = (2048u64, 20480u64);
        let mut disk = gpt(sectors, &[("super", super_lba, sectors - super_lba)]);
        let meta = lp(&[("vendor", &[(4096, 8), (8192, 8)])]);
        let s = (super_lba * 512) as usize;
        disk[s..s + meta.len()].copy_from_slice(&meta);
        let split = dir.join("split.img");
        std::fs::write(&split, &disk).expect("split");
        assert_eq!(patch(&split, &[], [real]), Ok(Patch::default()), "two pieces");
        let _ = std::fs::remove_dir_all(dir);
    }
}
