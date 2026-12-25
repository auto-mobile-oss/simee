//! Android's own allowance for slow hardware, for a guest whose CPU is emulated (software mode
//! without KVM, #4490). `ro.hw_timeout_multiplier` stretches the framework's timeouts: service
//! and app starts, broadcasts, input dispatch, the system server's watchdog. Under QEMU's TCG
//! healthy apps overrun them, System UI's services above all, and each gets an "isn't responding"
//! dialog. UiAutomation's connect timeout is fixed and doesn't follow it.
//!
//! The property is read-only and no bootconfig entry maps to it, but init (Android 12 and later)
//! loads the ramdisk's own `build.prop` before anything reads a property, so the boot appends an
//! archive holding one after the image's ramdisk. An older init ignores the file. An image may ship
//! one (API 35's names the boot image's build): the archive's file replaces it, so it keeps its lines.

use sim_core::initramfs::{FILE_0644, TRAILER, entries, entry, file};

use crate::debug_boot::{lz4_legacy, unlz4_legacy};

/// The multiplier for a guest on any CPU; 1 leaves the image as it is.
pub const MULTIPLIER_ENV: &str = "EMU_TIMEOUT_MULTIPLIER";

/// How many times longer an emulated CPU gets: a 5 s input timeout becomes 50 s.
pub const TIMEOUT_MULTIPLIER: u32 = 10;

/// Where init looks for the ramdisk's properties.
const RAMDISK_PROPS: &str = "system/etc/ramdisk/build.prop";

/// A directory of mode 0755, as `mode` for [`entry`].
const DIR_0755: u32 = 0o040_755;

/// The multiplier to boot with, `var` being [`MULTIPLIER_ENV`]'s value: what it asks for (1 to
/// 100), or an error that says so. Unset, it is [`TIMEOUT_MULTIPLIER`] when software runs the guest's
/// CPU (`emulated`), and 1 when the host's CPU does.
pub fn multiplier(var: Option<&str>, emulated: bool) -> Result<u32, String> {
    let Some(var) = var else { return Ok(if emulated { TIMEOUT_MULTIPLIER } else { 1 }) };
    var.parse()
        .ok()
        .filter(|n| (1..=100).contains(n))
        .ok_or_else(|| format!("{MULTIPLIER_ENV}={var}: expected a whole number from 1 to 100"))
}

/// What a boot appends after the image's ramdisk `ramdisk` (the file as shipped) to stretch
/// Android's timeouts `multiplier` times. `Ok(None)` when there is nothing to stretch; an error when
/// the ramdisk can't be read (images older than the file's reader use another compression).
pub fn archive(ramdisk: &[u8], multiplier: u32) -> Result<Option<Vec<u8>>, String> {
    if multiplier <= 1 {
        return Ok(None);
    }
    let unpacked = unlz4_legacy(ramdisk).map_err(|e| format!("the image's ramdisk is {e}"))?;
    let es = entries(&unpacked).map_err(|e| format!("the image's ramdisk: {e}"))?;
    let mut props = file(&es, RAMDISK_PROPS).unwrap_or_default().to_vec();
    if props.last().is_some_and(|b| *b != b'\n') {
        props.push(b'\n');
    }
    // Of two lines for one property in a file, init takes the last.
    props.extend_from_slice(format!("ro.hw_timeout_multiplier={multiplier}\n").as_bytes());
    let mut cpio = Vec::new();
    // The kernel creates no parent directories; one the image already has stays as it is.
    let dirs = RAMDISK_PROPS.match_indices('/').map(|(at, _)| &RAMDISK_PROPS[..at]);
    let mut ino = 0;
    for dir in dirs {
        ino += 1;
        entry(&mut cpio, ino, dir, DIR_0755, &[]);
    }
    entry(&mut cpio, ino + 1, RAMDISK_PROPS, FILE_0644, &props);
    entry(&mut cpio, 0, TRAILER, 0, &[]);
    Ok(Some(lz4_legacy(&cpio)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_archive_holds_the_property_file_and_its_directories() {
        let image = crate::testing::ramdisk("virtio_mmio.ko\n", "");
        let cpio = unlz4_legacy(&archive(&image, 10).expect("read").expect("archive")).expect("unpacked");
        let es = sim_core::initramfs::entries(&cpio).expect("entries");
        let names: Vec<_> = es.iter().map(|e| (e.name, e.mode)).collect();
        assert_eq!(names, [("system", DIR_0755), ("system/etc", DIR_0755), ("system/etc/ramdisk", DIR_0755), (RAMDISK_PROPS, FILE_0644)]);
        assert_eq!(es[3].data, b"ro.hw_timeout_multiplier=10\n");
    }

    #[test]
    fn the_images_own_properties_stay() {
        let own = b"ro.bootimage.build.id=AE3A\nro.bootimage.build.type=userdebug";
        let image = lz4_legacy(&sim_core::initramfs::archive(&[("init", b"\x7fELF"), (RAMDISK_PROPS, own)]));
        let mut unpacked = unlz4_legacy(&image).expect("image");
        unpacked.extend(unlz4_legacy(&archive(&image, 10).expect("read").expect("archive")).expect("added"));
        let es = entries(&unpacked).expect("entries");
        // As the kernel unpacks them: the later file wins.
        let now = es.iter().rev().find(|e| e.name == RAMDISK_PROPS).expect("props").data;
        assert_eq!(now, b"ro.bootimage.build.id=AE3A\nro.bootimage.build.type=userdebug\nro.hw_timeout_multiplier=10\n");
    }

    #[test]
    fn nothing_is_added_for_1_and_a_ramdisk_in_another_format_is_an_error() {
        assert_eq!(archive(b"anything", 1), Ok(None));
        assert!(archive(b"\x1f\x8b gzip", 10).expect_err("gzip").contains("LZ4"));
    }

    #[test]
    fn the_variable_overrides_the_multiplier_within_bounds() {
        assert_eq!(multiplier(None, true), Ok(TIMEOUT_MULTIPLIER));
        assert_eq!(multiplier(None, false), Ok(1));
        for emulated in [true, false] {
            assert_eq!(multiplier(Some("1"), emulated), Ok(1));
            assert_eq!(multiplier(Some("3"), emulated), Ok(3), "asked for, it holds on every CPU");
        }
        for bad in ["0", "101", "", "fast"] {
            assert!(multiplier(Some(bad), false).expect_err(bad).contains("from 1 to 100"));
        }
    }
}
