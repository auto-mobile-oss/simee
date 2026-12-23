//! Android's own allowance for slow hardware, for a guest whose CPU is emulated (software mode
//! without KVM, #4490). `ro.hw_timeout_multiplier` stretches the framework's timeouts: input
//! dispatch (5 s, then the "isn't responding" dialog), app starts, broadcasts, the system
//! server's watchdog, UiAutomation's connect. Under QEMU's TCG healthy apps overrun them.
//!
//! The property is read-only and no bootconfig entry maps to it, but init (Android 12 and later)
//! loads the ramdisk's own `build.prop` before anything reads a property, so the boot appends an
//! archive holding one after the image's ramdisk. An older init ignores the file.

use sim_core::initramfs::{FILE_0644, TRAILER, entry};

use crate::debug_boot::lz4_legacy;

/// Overrides [`TIMEOUT_MULTIPLIER`]; 1 leaves the image as it is.
pub const MULTIPLIER_ENV: &str = "EMU_TIMEOUT_MULTIPLIER";

/// How many times longer an emulated CPU gets: a 5 s input timeout becomes 50 s.
pub const TIMEOUT_MULTIPLIER: u32 = 10;

/// Where init looks for the ramdisk's properties.
const RAMDISK_PROPS: &str = "system/etc/ramdisk/build.prop";

/// A directory of mode 0755, as `mode` for [`entry`].
const DIR_0755: u32 = 0o040_755;

/// The multiplier to boot with, `var` being [`MULTIPLIER_ENV`]'s value: what it asks for (1 to
/// 100), or an error that says so.
pub fn multiplier(var: Option<&str>) -> Result<u32, String> {
    let Some(var) = var else { return Ok(TIMEOUT_MULTIPLIER) };
    var.parse()
        .ok()
        .filter(|n| (1..=100).contains(n))
        .ok_or_else(|| format!("{MULTIPLIER_ENV}={var}: expected a whole number from 1 to 100"))
}

/// What a boot appends after the image's ramdisk `ramdisk` (the file as shipped) to stretch
/// Android's timeouts `multiplier` times. None when there is nothing to stretch, or when the
/// ramdisk isn't in the LZ4 frame the archive is written in (images older than the file's reader).
pub fn archive(ramdisk: &[u8], multiplier: u32) -> Option<Vec<u8>> {
    if multiplier <= 1 || !ramdisk.starts_with(&lz4_legacy(&[])) {
        return None;
    }
    let mut cpio = Vec::new();
    // The kernel creates no parent directories; one the image already has stays as it is.
    let dirs = RAMDISK_PROPS.match_indices('/').map(|(at, _)| &RAMDISK_PROPS[..at]);
    let mut ino = 0;
    for dir in dirs {
        ino += 1;
        entry(&mut cpio, ino, dir, DIR_0755, &[]);
    }
    let props = format!("ro.hw_timeout_multiplier={multiplier}\n");
    entry(&mut cpio, ino + 1, RAMDISK_PROPS, FILE_0644, props.as_bytes());
    entry(&mut cpio, 0, TRAILER, 0, &[]);
    Some(lz4_legacy(&cpio))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::debug_boot::unlz4_legacy;

    #[test]
    fn the_archive_holds_the_property_file_and_its_directories() {
        let image = lz4_legacy(b"an image's ramdisk");
        let cpio = unlz4_legacy(&archive(&image, 10).expect("archive")).expect("unpacked");
        let es = sim_core::initramfs::entries(&cpio).expect("entries");
        let names: Vec<_> = es.iter().map(|e| (e.name, e.mode)).collect();
        assert_eq!(names, [("system", DIR_0755), ("system/etc", DIR_0755), ("system/etc/ramdisk", DIR_0755), (RAMDISK_PROPS, FILE_0644)]);
        assert_eq!(es[3].data, b"ro.hw_timeout_multiplier=10\n");
    }

    #[test]
    fn nothing_is_added_for_1_or_to_a_ramdisk_in_another_format() {
        assert_eq!(archive(&lz4_legacy(b"x"), 1), None);
        assert_eq!(archive(b"\x1f\x8b gzip", 10), None);
    }

    #[test]
    fn the_variable_overrides_the_multiplier_within_bounds() {
        assert_eq!(multiplier(None), Ok(TIMEOUT_MULTIPLIER));
        assert_eq!(multiplier(Some("1")), Ok(1));
        for bad in ["0", "101", "", "fast"] {
            assert!(multiplier(Some(bad)).expect_err(bad).contains("from 1 to 100"));
        }
    }
}
