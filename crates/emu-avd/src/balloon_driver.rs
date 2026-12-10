//! The balloon's driver loaded at boot without root (#2719). Stock images build `virtio_balloon`
//! as a module in `system_dlkm` and never load it (the stock board has no balloon), and loading it
//! later takes `adb root` (`emu_proto::memory::LOAD_DRIVER`), which Play Store and user images
//! refuse. With `-balloon`, emu reads the module (and any module it needs) from the image's own
//! `system_dlkm`, else `vendor_dlkm`, else the vendor partition's `/lib/modules` (so its vermagic
//! is the image kernel's), and appends an archive after the image's ramdisk holding the files and
//! first-stage init's module lists with it added (`sim_core::initramfs::with_modules`). First-stage
//! init loads every module `modules.load` names before it mounts anything, so the balloon's driver
//! is bound before Android starts: no root, no adb, nothing for a front end to do.
//!
//! The image's lists are read from its ramdisk at each boot and only extended, never replaced
//! wholesale: every module the image loaded still loads, in its order, and the balloon after them.
//! Nothing in the image or the AVD changes.

use std::fs::File;
use std::path::Path;

use crate::debug_boot::{lz4_legacy, partition, unlz4_legacy};
use crate::{Error, Result};

/// The balloon's module.
pub const MODULE: &str = "virtio_balloon.ko";

/// Where each place keeps its modules: a partition of the system image (logical, in super), or of
/// the vendor image, and the directory in its filesystem.
const PLACES: [(Image, &str, &str); 3] = [
    (Image::System, "system_dlkm", "/lib/modules"),
    (Image::System, "vendor_dlkm", "/lib/modules"),
    (Image::Vendor, "vendor", "/lib/modules"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Image {
    System,
    Vendor,
}

/// The balloon's driver as an image ships it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Driver {
    /// The partition it came from (`system_dlkm`).
    pub partition: &'static str,
    /// Each module to load, dependencies first: its file name, its dependencies' file names (as
    /// the partition's `modules.dep` lists them) and its bytes. The balloon's is last.
    pub modules: Vec<(String, Vec<String>, Vec<u8>)>,
    /// The kernel release its vermagic names, when it has one.
    pub release: Option<String>,
}

impl Driver {
    /// The free page reporting order for this driver's kernel (`sim_core::initramfs::reporting_order`).
    pub fn reporting_order(&self) -> Option<u32> {
        sim_core::initramfs::reporting_order(self.release.as_deref()?)
    }

    /// What a boot appends after the image's ramdisk `ramdisk` (the file as shipped, in the legacy
    /// LZ4 frame): the modules and the ramdisk's `modules.load` and `modules.dep` with them added,
    /// archived and framed as the image's own. `Ok(None)` when the ramdisk lists the balloon
    /// already. An error when the ramdisk isn't one first-stage init loads modules from (no
    /// `lib/modules/modules.load`: images before API 33, or another compression).
    pub fn archive(&self, ramdisk: &[u8]) -> std::result::Result<Option<Vec<u8>>, String> {
        use sim_core::initramfs::{MODULE_DIR, archive, entries, file, with_modules};
        let unpacked = unlz4_legacy(ramdisk).map_err(|e| format!("the image's ramdisk is {e}"))?;
        let es = entries(&unpacked).map_err(|e| format!("the image's ramdisk: {e}"))?;
        let load_path = format!("{MODULE_DIR}/modules.load");
        let dep_path = format!("{MODULE_DIR}/modules.dep");
        let text = |p: &str| file(&es, p).map(|b| String::from_utf8_lossy(b).into_owned());
        let load = text(&load_path).ok_or_else(|| format!("the image's ramdisk has no {load_path}: its first stage loads no modules"))?;
        let dep = text(&dep_path).unwrap_or_default();
        let lists: Vec<(&str, &[String])> = self.modules.iter().map(|(n, d, _)| (n.as_str(), d.as_slice())).collect();
        let Some((load, dep)) = with_modules(&load, &dep, &lists) else { return Ok(None) };
        let paths: Vec<String> = self.modules.iter().map(|(n, ..)| format!("{MODULE_DIR}/{n}")).collect();
        let mut files: Vec<(&str, &[u8])> = paths.iter().zip(&self.modules).map(|(p, (.., ko))| (p.as_str(), ko.as_slice())).collect();
        files.push((&load_path, load.as_bytes()));
        files.push((&dep_path, dep.as_bytes()));
        Ok(Some(lz4_legacy(&archive(&files))))
    }
}

/// A filesystem read at an offset of an image file: ext4 or EROFS.
fn read(file: &File, off: u64, len: u64, path: &str) -> std::io::Result<Vec<u8>> {
    if emu_ext4::erofs::is_erofs(file, off)? {
        // Read only: an empty free range, so nothing could be allocated.
        emu_ext4::erofs::Editor::open(file, off, len, 0..0)?.read(path)
    } else {
        emu_ext4::read::Reader::open(file, off, len)?.read(path)
    }
}

/// The balloon's driver in the image at `sysdir` (`system.img`, `vendor.img`): the first place in
/// [`PLACES`] that has [`MODULE`], with what it needs from the same directory. An error lists
/// where it looked.
pub fn find(sysdir: &Path) -> Result<Driver> {
    let mut tried = Vec::new();
    for (image, part, dir) in PLACES {
        let img = sysdir.join(match image {
            Image::System => "system.img",
            Image::Vendor => "vendor.img",
        });
        let Ok(file) = File::open(&img) else {
            tried.push(format!("{part} (no {})", img.display()));
            continue;
        };
        // The vendor image is a GPT disk with one partition, or the filesystem itself.
        let Ok((off, len)) = partition(&file, part, image == Image::Vendor) else {
            tried.push(format!("{part} (no such partition)"));
            continue;
        };
        let ko = match read(&file, off, len, &format!("{dir}/{MODULE}")) {
            Ok(ko) => ko,
            Err(e) => {
                tried.push(format!("{part} ({e})"));
                continue;
            }
        };
        let dep =
            read(&file, off, len, &format!("{dir}/modules.dep")).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let mut modules = Vec::new();
        let mut want = vec![MODULE.to_owned()];
        // Dependencies first: each module's own before it, read once each.
        while let Some(name) = want.pop() {
            if modules.iter().any(|(n, ..): &(String, Vec<String>, Vec<u8>)| *n == name) {
                continue;
            }
            let needs = sim_core::initramfs::deps_of(&dep, &name).unwrap_or_default();
            let missing: Vec<String> = needs.iter().filter(|d| !modules.iter().any(|(n, ..)| n == *d)).cloned().collect();
            if !missing.is_empty() {
                if want.len() + missing.len() > 64 {
                    return Err(Error::Config(format!("{part}'s modules.dep: {MODULE}'s dependencies don't end")));
                }
                want.push(name);
                want.extend(missing);
                continue;
            }
            let bytes = if name == MODULE {
                ko.clone()
            } else {
                read(&file, off, len, &format!("{dir}/{name}"))
                    .map_err(|e| Error::Config(format!("{part}: {dir}/{name}, which {MODULE} needs: {e}")))?
            };
            modules.push((name, needs, bytes));
        }
        let release = sim_core::initramfs::vermagic(&ko).and_then(sim_core::initramfs::release).map(str::to_owned);
        return Ok(Driver { partition: part, modules, release });
    }
    Err(Error::Config(format!("no {MODULE} in {}: looked in {}", sysdir.display(), tried.join(", "))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::ramdisk;

    const KO: &[u8] = b"\x7fELF\0vermagic=6.12.81-android16-6-g4f69fc7b210c-ab16167562-4k SMP preempt mod_unload aarch64\0";

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("emu-avd-balloon-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("scratch");
        d
    }

    /// An image directory whose system.img has an EROFS `system_dlkm` holding `files` in
    /// `/lib/modules`.
    fn sysdir(tag: &str, files: &[(&str, &[u8])]) -> std::path::PathBuf {
        let dir = scratch(tag);
        crate::testing::system_img_dlkm(&dir, files);
        dir
    }

    #[test]
    fn the_driver_comes_from_system_dlkm_with_the_kernels_release() {
        let dir = sysdir("found", &[(MODULE, KO), ("modules.dep", b"/system_dlkm/lib/modules/virtio_balloon.ko:\n")]);
        let d = find(&dir).expect("found");
        assert_eq!(d.partition, "system_dlkm");
        assert_eq!(d.modules, vec![(MODULE.to_owned(), vec![], KO.to_vec())]);
        assert_eq!(d.release.as_deref(), Some("6.12.81-android16-6-g4f69fc7b210c-ab16167562-4k"));
        assert_eq!(d.reporting_order(), Some(2));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_dependency_comes_along_and_loads_first() {
        let dep = b"/system_dlkm/lib/modules/virtio_balloon.ko: /system_dlkm/lib/modules/helper.ko\n/system_dlkm/lib/modules/helper.ko:\n";
        let dir = sysdir("deps", &[(MODULE, KO), ("helper.ko", b"helper"), ("modules.dep", dep)]);
        let d = find(&dir).expect("found");
        let names: Vec<&str> = d.modules.iter().map(|(n, ..)| n.as_str()).collect();
        assert_eq!(names, ["helper.ko", MODULE]);
        assert_eq!(d.modules[1].1, ["helper.ko"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn no_module_says_where_it_looked() {
        let dir = sysdir("none", &[("modules.dep", b"")]);
        let e = find(&dir).expect_err("none").to_string();
        assert!(e.contains("system_dlkm") && e.contains("vendor_dlkm") && e.contains("vendor"), "{e}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_archive_extends_the_images_lists_and_unpacks_over_them() {
        let d = Driver { partition: "system_dlkm", modules: vec![(MODULE.to_owned(), vec![], KO.to_vec())], release: None };
        let (load, dep) = ("virtio_mmio.ko\n", "/lib/modules/virtio_mmio.ko:\n");
        let image = ramdisk(load, dep);
        let added = d.archive(&image).expect("ramdisk").expect("added");
        // As the kernel sees the initrd: the image's archive, then this one.
        let mut initrd = unlz4_legacy(&image).expect("image");
        initrd.extend(unlz4_legacy(&added).expect("added"));
        let es = sim_core::initramfs::entries(&initrd).expect("entries");
        let f = |p| sim_core::initramfs::file(&es, p).expect(p);
        assert_eq!(f("lib/modules/modules.load"), b"virtio_mmio.ko\nvirtio_balloon.ko\n");
        assert_eq!(f("lib/modules/modules.dep"), b"/lib/modules/virtio_mmio.ko:\n/lib/modules/virtio_balloon.ko:\n");
        assert_eq!(f("lib/modules/virtio_balloon.ko"), KO);
        assert_eq!(f("lib/modules/virtio_mmio.ko"), b"mmio", "the image's modules stay");
        // An image that loads it already gets nothing appended.
        let listed = ramdisk("virtio_mmio.ko\nvirtio_balloon.ko\n", dep);
        assert_eq!(d.archive(&listed), Ok(None));
    }

    #[test]
    fn a_ramdisk_without_a_first_stage_module_list_is_refused_with_why() {
        let d = Driver { partition: "system_dlkm", modules: vec![(MODULE.to_owned(), vec![], KO.to_vec())], release: None };
        let bare = lz4_legacy(&sim_core::initramfs::archive(&[("init", b"\x7fELF")]));
        assert!(d.archive(&bare).expect_err("no list").contains("loads no modules"));
        assert!(d.archive(b"\x1f\x8b\x08\0gzip").expect_err("gzip").contains("legacy LZ4"));
    }

    /// The SDK's own images, when installed: where the module is and that the archive builds.
    #[test]
    #[ignore = "reads the installed SDK's system images"]
    fn installed_images_have_the_driver() {
        let sdk = std::env::var("ANDROID_HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("Library/Android/sdk"));
        for api in ["android-33", "android-34", "android-35", "android-36", "android-37.0"] {
            for tag in ["google_apis", "google_apis_playstore"] {
                let dir = sdk.join("system-images").join(api).join(tag).join("arm64-v8a");
                if !dir.join("system.img").is_file() {
                    continue;
                }
                let found = find(&dir);
                let ramdisk = std::fs::read(dir.join("ramdisk.img")).expect("ramdisk");
                match found {
                    Ok(d) => {
                        // Read whole: an ELF whose section headers end the file (a compressed
                        // file decoded wrong would not).
                        for (name, _, ko) in &d.modules {
                            assert_eq!(&ko[..4], b"\x7fELF", "{api}/{tag} {name}");
                            let u16_at = |at: usize| u64::from(u16::from_le_bytes([ko[at], ko[at + 1]]));
                            let shoff = u64::from_le_bytes(ko[0x28..0x30].try_into().expect("8 bytes"));
                            // A signed module ends with its signature, its 12-byte descriptor
                            // (the signature's big-endian length last) and the marker.
                            const MARK: &[u8] = b"~Module signature appended~\n";
                            let end = match ko.strip_suffix(MARK) {
                                Some(k) => {
                                    let sig = u32::from_be_bytes(k[k.len() - 4..].try_into().expect("4 bytes")) as usize;
                                    k.len() - 12 - sig
                                }
                                None => ko.len(),
                            };
                            assert_eq!(shoff + u16_at(0x3C) * u16_at(0x3A), end as u64, "{api}/{tag} {name}");
                        }
                        let names: Vec<&str> = d.modules.iter().map(|(n, ..)| n.as_str()).collect();
                        let a = d.archive(&ramdisk).map(|a| a.map(|a| a.len()));
                        eprintln!(
                            "{api}/{tag}: {} {names:?} release {:?} order {:?} archive {a:?}",
                            d.partition,
                            d.release,
                            d.reporting_order()
                        );
                    }
                    Err(e) => eprintln!("{api}/{tag}: {e}"),
                }
            }
        }
    }
}
