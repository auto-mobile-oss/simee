//! Android's own allowance for slow hardware, for a guest whose CPU is emulated (software mode
//! without KVM, #4490). `ro.hw_timeout_multiplier` stretches the framework's timeouts: service
//! and app starts, broadcasts, input dispatch, the system server's watchdog. On such a CPU
//! healthy apps overrun them, System UI's services above all, and each gets an "isn't responding"
//! dialog. UiAutomation's connect timeout is fixed and doesn't follow it.
//!
//! The property is read-only and no bootconfig entry maps to it, but init (Android 12 and later)
//! takes it from the ramdisk ([`ramdisk_props`]).
//!
//! init reads the partitions' own files after that one, and of two lines for one property the last
//! read wins: API 37.2's `/vendor/build.prop` says 3 (#5297). So [`own_lines`] finds such lines, and
//! the boot makes each a comment in the system disk's in-memory copy: one byte, whatever the number.

use std::fs::File;
use std::io::{Error, ErrorKind};
use std::path::Path;

use crate::debug_boot::{NOT_GPT, partition};
use crate::ramdisk_props;

/// The multiplier for a guest on any CPU; 1 leaves the image as it is.
pub const MULTIPLIER_ENV: &str = "EMU_TIMEOUT_MULTIPLIER";

/// How many times longer an emulated CPU gets: a 5 s input timeout becomes 50 s.
pub const TIMEOUT_MULTIPLIER: u32 = 10;

/// The same for a CPU that runs one instruction at a time (arm64's `EMU_ARM_CPU=interpreter`): at 10, the system
/// server's watchdog (60 s, so 10 minutes) killed it in the middle of its first boot (#6233).
pub const INTERPRETER_TIMEOUT_MULTIPLIER: u32 = 50;

/// [`multiplier`] for a guest whose CPU is interpreted.
pub fn interpreted(var: Option<&str>) -> Result<u32, String> {
    if var.is_none() { Ok(INTERPRETER_TIMEOUT_MULTIPLIER) } else { multiplier(var, true) }
}

const PROPERTY: &str = "ro.hw_timeout_multiplier";

/// The files init reads properties from after the ramdisk's, as paths in their partitions.
pub(crate) const LATER_PROPS: [(&str, &[&str]); 8] = [
    ("system", &["/system/build.prop"]),
    ("system_ext", &["/build.prop", "/etc/build.prop"]),
    ("system_dlkm", &["/etc/build.prop"]),
    // Without a partition of its own, `/odm` is the vendor's.
    ("vendor", &["/default.prop", "/build.prop", "/odm/build.prop", "/odm/etc/build.prop"]),
    ("vendor_dlkm", &["/etc/build.prop"]),
    ("odm_dlkm", &["/etc/build.prop"]),
    ("odm", &["/build.prop", "/etc/build.prop"]),
    ("product", &["/build.prop", "/etc/build.prop"]),
];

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
/// Android's timeouts `multiplier` times, with the other lines that the boot sets there (`others`).
/// `Ok(None)` when there is nothing to stretch; an error when the ramdisk can't be read.
pub fn archive(ramdisk: &[u8], multiplier: u32, others: &str) -> Result<Option<Vec<u8>>, String> {
    if multiplier <= 1 {
        return Ok(None);
    }
    ramdisk_props::archive(ramdisk, &format!("{others}{PROPERTY}={multiplier}\n")).map(Some)
}

/// The image's own lines for the property, which would win over the ramdisk's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnLines {
    /// (byte offset in the system image, bytes): what turns them off.
    pub writes: Vec<(u64, Vec<u8>)>,
    /// Each line that `writes` turns off: its file and its number.
    pub off: Vec<String>,
    /// Each file that stays as it is though it may have such a line, and why.
    pub kept: Vec<String>,
}

/// Finds them in `system_img`, the disk the boot reads. A partition or a file that isn't there has none.
pub fn own_lines(system_img: &Path) -> Result<OwnLines, String> {
    let disk = File::open(system_img).map_err(|e| format!("{}: {e}", system_img.display()))?;
    let mut own = OwnLines::default();
    for (name, paths) in LATER_PROPS {
        // The system partition is the guest's root directory, the others are directories in it.
        let dir = if name == "system" { String::new() } else { format!("/{name}") };
        let (base, len) = match partition(&disk, name, false) {
            Ok(found) => found,
            // The same for every partition.
            Err(why) if why.contains(NOT_GPT) || why.contains("no super") => {
                own.kept.push(why);
                break;
            }
            Err(why) if why.contains(&format!("no {name} partition")) => continue,
            Err(why) => {
                own.kept.push(why);
                continue;
            }
        };
        let fs = match Fs::open(&disk, base, len) {
            Ok(fs) => fs,
            Err(e) => {
                own.kept.push(format!("the {name} partition: {e}"));
                continue;
            }
        };
        for path in paths {
            let turned_off = fs.read(path).and_then(|props| {
                let mut found = Vec::new();
                for (at, value) in lines(&props)? {
                    // One byte is in one place.
                    let (off, _) = *fs.byte_runs(path, at, 1)?.first().ok_or(ErrorKind::InvalidData)?;
                    found.push((base + off, value));
                }
                Ok(found)
            });
            match turned_off {
                Ok(found) => {
                    for (at, value) in found {
                        own.writes.push((at, b"#".to_vec()));
                        own.off.push(format!("{dir}{path}'s {value}"));
                    }
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => own.kept.push(format!("{dir}{path}: {e}")),
            }
        }
    }
    Ok(own)
}

/// Where the lines of a property file that set [`PROPERTY`] start, and the number each sets. An error when one names it in another way
/// than init and the SDK's images write it.
fn lines(props: &[u8]) -> std::io::Result<Vec<(u64, u32)>> {
    let mut found = Vec::new();
    let mut at = 0u64;
    for line in props.split(|b| *b == b'\n') {
        let text = line.trim_ascii_start();
        if !text.starts_with(b"#") && text.windows(PROPERTY.len()).any(|w| w == PROPERTY.as_bytes()) {
            let value = std::str::from_utf8(text).ok().and_then(|t| t.strip_prefix(PROPERTY)?.strip_prefix('=')?.trim_end().parse().ok());
            let value = value.ok_or_else(|| {
                Error::new(ErrorKind::InvalidData, format!("{:?} isn't {PROPERTY}=<number>", String::from_utf8_lossy(text)))
            })?;
            found.push((at + (line.len() - text.len()) as u64, value));
        }
        at += line.len() as u64 + 1;
    }
    Ok(found)
}

/// A partition's filesystem, to read.
pub(crate) enum Fs<'a> {
    Ext4(emu_ext4::read::Reader<'a>),
    Erofs(emu_ext4::erofs::Editor<'a>),
}

impl<'a> Fs<'a> {
    pub(crate) fn open(file: &'a File, base: u64, len: u64) -> std::io::Result<Fs<'a>> {
        if emu_ext4::erofs::is_erofs(file, base)? {
            return emu_ext4::erofs::Editor::open(file, base, len, 0..0).map(Fs::Erofs);
        }
        emu_ext4::read::Reader::open(file, base, len).map(Fs::Ext4)
    }
    pub(crate) fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        match self {
            Fs::Ext4(fs) => fs.read(path),
            Fs::Erofs(fs) => fs.read(path),
        }
    }
    pub(crate) fn byte_runs(&self, path: &str, at: u64, len: u64) -> std::io::Result<Vec<(u64, u64)>> {
        match self {
            Fs::Ext4(fs) => fs.byte_runs(path, at, len),
            Fs::Erofs(fs) => fs.byte_runs(path, at, len),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_archive_sets_the_number_after_the_boots_other_lines() {
        let image = crate::testing::ramdisk("virtio_mmio.ko\n", "");
        let both = ramdisk_props::archive(&image, "a=1\nro.hw_timeout_multiplier=10\n").expect("archive");
        assert_eq!(archive(&image, 10, "a=1\n"), Ok(Some(both)));
    }

    #[test]
    fn nothing_is_added_for_1_and_a_ramdisk_in_another_format_is_an_error() {
        assert_eq!(archive(b"anything", 1, ""), Ok(None));
        assert!(archive(b"\x1f\x8b gzip", 10, "").expect_err("gzip").contains("LZ4"));
    }

    #[test]
    fn the_variable_overrides_the_multiplier_within_bounds() {
        assert_eq!(multiplier(None, true), Ok(TIMEOUT_MULTIPLIER));
        assert_eq!(multiplier(None, false), Ok(1));
        assert_eq!(interpreted(None), Ok(INTERPRETER_TIMEOUT_MULTIPLIER));
        assert_eq!(interpreted(Some("3")), Ok(3));
        assert!(interpreted(Some("0")).is_err());
        for emulated in [true, false] {
            assert_eq!(multiplier(Some("1"), emulated), Ok(1));
            assert_eq!(multiplier(Some("3"), emulated), Ok(3), "asked for, it holds on every CPU");
        }
        for bad in ["0", "101", "", "fast"] {
            assert!(multiplier(Some(bad), false).expect_err(bad).contains("from 1 to 100"));
        }
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("emu-avd-slow-guest-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("scratch");
        d
    }

    /// Laid over the image, one byte turns each line off and changes nothing else, on ext4 and on EROFS.
    #[test]
    fn the_images_own_lines_become_comments() {
        let dir = scratch("own");
        // On ext4 past the first block, so that the place isn't the file's start.
        let vendor = format!("{}\nro.hw_timeout_multiplier=3\nro.b=2\n", "# comment\n".repeat(500));
        let product = format!("{}ro.hw_timeout_multiplier=25", "ro.x=1\n".repeat(700));
        let img = crate::testing::system_img_props(&dir, &vendor, &product);
        let own = own_lines(&img).expect("read");
        assert_eq!(own.off, ["/vendor/build.prop's 3", "/product/etc/build.prop's 25"]);
        assert_eq!(own.kept, [""; 0]);
        assert!(own.writes.iter().all(|(_, b)| b == b"#"));
        let mut disk = std::fs::read(&img).expect("image");
        for (at, b) in &own.writes {
            disk[*at as usize] = b[0];
        }
        std::fs::write(&img, &disk).expect("apply");
        let file = File::open(&img).expect("open");
        let read = |name: &str, path: &str| {
            let (base, len) = partition(&file, name, false).expect(name);
            String::from_utf8(Fs::open(&file, base, len).expect("fs").read(path).expect("file")).expect("text")
        };
        assert_eq!(read("vendor", "/build.prop"), vendor.replace("ro.hw", "#o.hw"));
        assert_eq!(read("product", "/etc/build.prop"), product.replace("ro.hw", "#o.hw"));
        assert_eq!(own_lines(&img).expect("again"), OwnLines::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_line_in_another_form_leaves_its_file_alone() {
        let ok = |props: &str| lines(props.as_bytes()).expect(props);
        assert_eq!(ok("a=1\n  ro.hw_timeout_multiplier=3 \r\nro.hw_timeout_multiplier=4"), [(6, 3), (35, 4)]);
        assert_eq!(ok("# ro.hw_timeout_multiplier=3\nro.other=1\n"), []);
        for odd in
            ["ro.hw_timeout_multiplier?=3", "ro.hw_timeout_multiplier=", "ro.hw_timeout_multiplier=x", "persist.ro.hw_timeout_multiplier=3"]
        {
            assert!(lines(odd.as_bytes()).expect_err(odd).to_string().contains("isn't ro.hw_timeout_multiplier=<number>"));
        }
        let dir = scratch("odd");
        let img = crate::testing::system_img_props(
            &dir,
            "ro.hw_timeout_multiplier=3\nro.hw_timeout_multiplier?=5\n",
            "ro.hw_timeout_multiplier=2\n",
        );
        let own = own_lines(&img).expect("read");
        assert_eq!((own.writes.len(), own.off.len()), (1, 1), "the other file's: {own:?}");
        assert!(own.kept.len() == 1 && own.kept[0].starts_with("/vendor/build.prop: "), "{own:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_disk_that_cant_be_read_is_said_and_partitions_that_arent_there_are_not() {
        let dir = scratch("layout");
        let img = crate::testing::system_img_dlkm(&dir, &[("modules.dep", b"")]);
        assert_eq!(own_lines(&img).expect("no property file"), OwnLines::default());
        std::fs::write(&img, vec![0u8; 1 << 20]).expect("no GPT");
        let kept = own_lines(&img).expect("read").kept;
        assert!(kept.len() == 1 && kept[0].contains("isn't a GPT disk"), "{kept:?}");
        assert!(own_lines(&dir.join("none.img")).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
