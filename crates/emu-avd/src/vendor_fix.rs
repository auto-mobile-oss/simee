//! The fixes a boot lays over an image's prebuilt vendor files (`sim_core::vendor_fix`): writes
//! over the system disk's in-memory copy, where the `vendor` logical partition (in `super`) holds
//! the file. The SDK's image and the AVD directory are never written; a boot without a fix that
//! matches is the image's own.
//!
//! The vendor partition is an ext4 filesystem (dynamic partitions, no dm-verity on emu's boots:
//! `dmctl table vendor` is one `linear` target), so a fix is the file's bytes rewritten in place,
//! at the blocks its extents name. A fix whose file isn't there, or is another build, changes
//! nothing, and neither does a vendor layout this can't read (EROFS, no GPT, several pieces).
//! A block another file also maps is an error: the fix is refused.

use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;

use sim_core::vendor_fix::{self, VendorFix};

use crate::debug_boot::{NOT_GPT, PIECES, partition};

/// What a boot lays over the system disk for the image's vendor fixes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Patch {
    /// (byte offset in the system image, bytes).
    pub writes: Vec<(u64, Vec<u8>)>,
    /// What each applied fix does, for the boot plan.
    pub fixed: Vec<&'static str>,
}

impl Patch {
    pub fn is_empty(&self) -> bool {
        self.writes.is_empty()
    }
}

/// The fixes for an AVD's image: none (without reading the image) unless one is for its API level.
pub fn for_avd(avd: &crate::Avd) -> Option<Result<Patch, String>> {
    for_image(avd, &avd.system_image())
}

/// [`for_avd`] computed from `system_img`, the image the boot actually reads (a
/// `-writable-system` boot's copy, #3593).
pub fn for_image(avd: &crate::Avd, system_img: &Path) -> Option<Result<Patch, String>> {
    let spin = std::env::var("EMU_GUEST_SPIN").ok().and_then(|v| v.parse::<u32>().ok());
    if spin.is_none() {
        vendor_fix::for_api(avd.api_level()).next()?;
    }
    Some(patch(system_img, vendor_fix::for_api(avd.api_level())).and_then(|mut p| {
        if let Some(n) = spin {
            spin_limit(system_img, n, &mut p)?;
        }
        Ok(p)
    }))
}

/// Trial only: the guest graphics libraries' waits for the host sleep after `limit` looks, not 50,000,000.
fn spin_limit(system_img: &Path, limit: u32, out: &mut Patch) -> Result<(), String> {
    let file = File::open(system_img).map_err(|e| e.to_string())?;
    let (base, len) = partition(&file, "vendor", false)?;
    let fs = emu_ext4::read::Reader::open(&file, base, len).map_err(|e| e.to_string())?;
    for path in ["/lib64/hw/vulkan.ranchu.so", "/lib64/libOpenglSystemCommon.so"] {
        let b = fs.read(path).map_err(|e| format!("{path}: {e}"))?;
        let (mut n, mut g) = (0, 0);
        for i in 3..b.len().saturating_sub(4) {
            // mov qword [r64+0x148], 50000000: the count after a longer sleep was set. From 100000000 each sleep doubles.
            let grow = std::env::var_os("EMU_GUEST_SPIN_GROW").is_some();
            if grow && i >= 7 && b[i..i + 4] == 50_000_000u32.to_le_bytes() && b[i - 6] == 0xc7 && b[i - 4..i] == [0x48, 1, 0, 0] {
                g += 1;
                let (bytes, mut from) = (100_000_000u32.to_le_bytes(), 0);
                for (off, k) in fs.byte_runs(path, i as u64, 4).map_err(|e| e.to_string())? {
                    out.writes.push((base + off, bytes[from..from + k as usize].to_vec()));
                    from += k as usize;
                }
                continue;
            }
            // cmp r64, 50000001
            let cmp = b[i - 2..i] == [0x48, 0x3d] || ((b[i - 3] | 1) == 0x49 && b[i - 2] == 0x81 && b[i - 1] >= 0xf8);
            if b[i..i + 4] != 50_000_001u32.to_le_bytes() || !cmp {
                continue;
            }
            n += 1;
            let (bytes, mut from) = ((limit + 1).to_le_bytes(), 0);
            for (off, k) in fs.byte_runs(path, i as u64, 4).map_err(|e| e.to_string())? {
                out.writes.push((base + off, bytes[from..from + k as usize].to_vec()));
                from += k as usize;
            }
        }
        eprintln!("emu: guest spin limit {limit}: {n} places, {g} longer, in {path}");
    }
    out.fixed.push("trial: the guest sleeps sooner while it waits for the host");
    Ok(())
}

/// The writes that apply `fixes` to the vendor partition of `system_img` (a GPT disk whose `super`
/// holds `vendor`). A fix whose file is missing or is another build is skipped, and so is every fix
/// when the vendor isn't an ext4 filesystem or the disk's layout isn't one this reads (no GPT, a
/// vendor in pieces): nothing is written, and no error is reported.
pub fn patch<'a>(system_img: &Path, fixes: impl IntoIterator<Item = &'a VendorFix>) -> Result<Patch, String> {
    let file = File::open(system_img).map_err(|e| format!("{}: {e}", system_img.display()))?;
    let (base, len) = match partition(&file, "vendor", false) {
        Ok(found) => found,
        // A disk with no GPT or a vendor in pieces is a layout no fix is written for.
        Err(e) if e.contains(NOT_GPT) || e.contains(PIECES) => return Ok(Patch::default()),
        Err(e) => return Err(e),
    };
    let fs = match emu_ext4::read::Reader::open(&file, base, len) {
        Ok(fs) => fs,
        // Not an ext4 filesystem (EROFS, say): no fix is written for it.
        Err(e) if e.kind() == ErrorKind::InvalidData => return Ok(Patch::default()),
        Err(e) => return Err(format!("the vendor partition: {e}")),
    };
    let mut out = Patch::default();
    for fix in fixes {
        let contents = match fs.read(fix.path) {
            Ok(c) => c,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("{}: {e}", fix.path)),
        };
        let Some(edits) = vendor_fix::edits(fix, &contents) else { continue };
        for (at, bytes) in edits {
            let mut from = 0usize;
            for (off, n) in fs.byte_runs(fix.path, at, bytes.len() as u64).map_err(|e| format!("{}: {e}", fix.path))? {
                let n = n as usize;
                out.writes.push((base + off, bytes[from..from + n].to_vec()));
                from += n;
            }
        }
        out.fixed.push(fix.what);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{gpt, lp};
    use sim_core::hostfs::FileExt as _;
    use sim_core::vendor_fix::Edit;

    const PATH: &str = "/bin/hw/allocator";

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("emu-avd-vendor-fix-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("scratch");
        d
    }

    /// A GPT disk whose super holds `system` (empty) and an ext4 `vendor` with `/bin/hw/allocator`
    /// holding `data`. Returns the image's path.
    fn image(dir: &Path, data: &[u8]) -> std::path::PathBuf {
        let fs_path = dir.join("vendor.fs");
        let fs = File::options().read(true).write(true).create(true).truncate(true).open(&fs_path).expect("fs");
        emu_ext4::format(&fs, emu_ext4::MIN_SIZE, "vendor", [2; 16]).expect("format");
        let mut ed = emu_ext4::edit::Editor::open(&fs, 0, emu_ext4::MIN_SIZE).expect("editor");
        ed.add_dir("/", "bin").expect("bin");
        ed.add_dir("/bin", "hw").expect("hw");
        ed.add_file("/bin/hw", "allocator", data).expect("file");
        for (off, b) in ed.writes() {
            fs.write_all_at(&b, off).expect("apply");
        }
        let fs_bytes = std::fs::read(&fs_path).expect("fs bytes");
        let (super_lba, vendor_sector) = (2048u64, 4096u64);
        let sectors = super_lba + vendor_sector + fs_bytes.len() as u64 / 512;
        let mut disk = gpt(sectors, &[("vbmeta", 34, 8), ("super", super_lba, sectors - super_lba)]);
        let meta = lp(&[("system", &[(2048, 8)]), ("vendor", &[(vendor_sector, fs_bytes.len() as u64 / 512)])]);
        let s = (super_lba * 512) as usize;
        disk[s..s + meta.len()].copy_from_slice(&meta);
        let at = s + (vendor_sector * 512) as usize;
        disk[at..at + fs_bytes.len()].copy_from_slice(&fs_bytes);
        let img = dir.join("system.img");
        std::fs::write(&img, &disk).expect("disk");
        img
    }

    fn sha(b: &[u8]) -> &'static str {
        let mut r = b;
        Box::leak(sim_core::desktop_fetch::sha256_hex(&mut r).expect("sha").into_boxed_str())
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
        let p = patch(&img, [&fix]).expect("patch");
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
        assert!(patch(&img, [&fix]).expect("again").is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn another_build_a_missing_file_or_no_vendor_partition_changes_nothing() {
        let dir = scratch("other");
        let img = image(&dir, b"another build of the allocator");
        let real = &sim_core::vendor_fix::ALLOCATOR_YV12_API35;
        assert_eq!(patch(&img, [real]).expect("other build"), Patch::default());
        let missing = VendorFix { path: "/bin/hw/nope", ..*real };
        assert_eq!(patch(&img, [&missing]).expect("missing"), Patch::default());
        // An image without a vendor partition is an error the boot reports, not a crash.
        let sys_dir = dir.join("sys");
        std::fs::create_dir_all(&sys_dir).expect("sys dir");
        let (sys, _) = crate::testing::system_img(&sys_dir, false);
        assert!(patch(&sys, [real]).expect_err("no vendor").contains("no vendor partition"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_vendor_layout_that_cant_be_read_changes_nothing_and_says_nothing() {
        let real = &sim_core::vendor_fix::ALLOCATOR_YV12_API35;
        let dir = scratch("layouts");
        // Not ext4 (an EROFS vendor has another magic): the superblock's is wiped.
        let img = image(&dir, b"data");
        let f = File::options().read(true).write(true).open(&img).expect("open");
        let (base, _) = partition(&f, "vendor", false).expect("vendor");
        f.write_all_at(&[0, 0], base + 1024 + 0x38).expect("wipe magic");
        assert_eq!(patch(&img, [real]), Ok(Patch::default()), "not ext4");
        // Not a GPT disk.
        let plain = dir.join("plain.img");
        std::fs::write(&plain, vec![0u8; 1 << 20]).expect("plain");
        assert_eq!(patch(&plain, [real]), Ok(Patch::default()), "no GPT");
        // A vendor in two pieces.
        let (super_lba, sectors) = (2048u64, 20480u64);
        let mut disk = gpt(sectors, &[("super", super_lba, sectors - super_lba)]);
        let meta = lp(&[("vendor", &[(4096, 8), (8192, 8)])]);
        let s = (super_lba * 512) as usize;
        disk[s..s + meta.len()].copy_from_slice(&meta);
        let split = dir.join("split.img");
        std::fs::write(&split, &disk).expect("split");
        assert_eq!(patch(&split, [real]), Ok(Patch::default()), "two pieces");
        let _ = std::fs::remove_dir_all(dir);
    }
}
