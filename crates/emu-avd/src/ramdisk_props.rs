//! Properties a boot gives Android through the ramdisk: init (Android 12 and later) loads the ramdisk's own `build.prop` before
//! anything reads a property, so the boot appends an archive holding one after the image's ramdisk. An older init ignores the file.
//!
//! An image may ship one (API 35's names the boot image's build). The archive's file replaces it, so it keeps its lines. For the
//! same reason a boot appends one such archive with every line it has, not one for each.

use sim_core::initramfs::{FILE_0644, TRAILER, entries, entry, file};

use crate::debug_boot::{lz4_legacy, unlz4_legacy};

/// Where init looks for the ramdisk's properties.
pub const PATH: &str = "system/etc/ramdisk/build.prop";

/// A directory of mode 0755, as `mode` for [`entry`].
const DIR_0755: u32 = 0o040_755;

/// What a boot appends after the image's ramdisk `ramdisk` (the file as shipped) to set `lines`, each `name=value` and a newline. An
/// error when the ramdisk can't be read (images older than the file's reader use another compression).
pub fn archive(ramdisk: &[u8], lines: &str) -> Result<Vec<u8>, String> {
    let unpacked = unlz4_legacy(ramdisk).map_err(|e| format!("the image's ramdisk is {e}"))?;
    let es = entries(&unpacked).map_err(|e| format!("the image's ramdisk: {e}"))?;
    let mut props = file(&es, PATH).unwrap_or_default().to_vec();
    if props.last().is_some_and(|b| *b != b'\n') {
        props.push(b'\n');
    }
    // Of two lines for one property in a file, init takes the last.
    props.extend_from_slice(lines.as_bytes());
    let mut cpio = Vec::new();
    // The kernel creates no parent directories; one the image already has stays as it is.
    let dirs = PATH.match_indices('/').map(|(at, _)| &PATH[..at]);
    let mut ino = 0;
    for dir in dirs {
        ino += 1;
        entry(&mut cpio, ino, dir, DIR_0755, &[]);
    }
    entry(&mut cpio, ino + 1, PATH, FILE_0644, &props);
    entry(&mut cpio, 0, TRAILER, 0, &[]);
    Ok(lz4_legacy(&cpio))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_archive_holds_the_property_file_and_its_directories() {
        let image = crate::testing::ramdisk("virtio_mmio.ko\n", "");
        let cpio = unlz4_legacy(&archive(&image, "a=1\nb=2\n").expect("archive")).expect("unpacked");
        let es = entries(&cpio).expect("entries");
        let names: Vec<_> = es.iter().map(|e| (e.name, e.mode)).collect();
        assert_eq!(names, [("system", DIR_0755), ("system/etc", DIR_0755), ("system/etc/ramdisk", DIR_0755), (PATH, FILE_0644)]);
        assert_eq!(es[3].data, b"a=1\nb=2\n");
    }

    #[test]
    fn the_images_own_properties_stay() {
        let own = b"ro.bootimage.build.id=AE3A\nro.bootimage.build.type=userdebug";
        let image = lz4_legacy(&sim_core::initramfs::archive(&[("init", b"\x7fELF"), (PATH, own)]));
        let mut unpacked = unlz4_legacy(&image).expect("image");
        unpacked.extend(unlz4_legacy(&archive(&image, "a=1\n").expect("archive")).expect("added"));
        let es = entries(&unpacked).expect("entries");
        // As the kernel unpacks them: the later file wins.
        let now = es.iter().rev().find(|e| e.name == PATH).expect("props").data;
        assert_eq!(now, b"ro.bootimage.build.id=AE3A\nro.bootimage.build.type=userdebug\na=1\n");
    }

    #[test]
    fn a_ramdisk_in_another_format_is_an_error() {
        assert!(archive(b"\x1f\x8b gzip", "a=1\n").expect_err("gzip").contains("LZ4"));
    }
}
