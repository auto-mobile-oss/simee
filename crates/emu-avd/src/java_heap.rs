//! A larger starting Java heap for a guest on simee's own x86-64 CPU (#4837). Each collection costs far more time there than on a
//! host CPU, and with these three values ART collects less often while an app's heap is small. The values are ours, not the image's:
//! a guest with them collects on another schedule than a stock one. Guests on any other CPU keep the image's.
//!
//! ART reads them when zygote starts, and no bootconfig entry maps to them, so they go where `slow_guest.rs`'s property goes: the
//! ramdisk's `build.prop`, which init (Android 12 and later) loads first. Every image sets them again in `vendor`'s `build.prop`,
//! read later, so each such line is made a comment in the system disk's in-memory copy.

use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;

use crate::debug_boot::{NOT_GPT, partition};
use crate::slow_guest::{Fs, LATER_PROPS};
use crate::vendor_fix::{self, Write};

/// `EMU_GUEST_HEAP=stock` keeps the image's values.
pub const ENV: &str = "EMU_GUEST_HEAP";

/// The properties and their values.
pub const PROPERTIES: [(&str, &str); 3] =
    [("dalvik.vm.heapstartsize", "32m"), ("dalvik.vm.heapminfree", "8m"), ("dalvik.vm.heapmaxfree", "32m")];

/// Whether a boot on simee's own CPU gets [`PROPERTIES`], `var` being [`ENV`]'s value.
pub fn wanted(var: Option<&str>) -> Result<bool, String> {
    match var {
        None | Some("" | "large") => Ok(true),
        Some("stock") => Ok(false),
        Some(other) => Err(format!("{ENV} is `large` (the default) or `stock`, not `{other}`")),
    }
}

/// [`PROPERTIES`] as a property file's lines.
pub fn lines() -> String {
    PROPERTIES.iter().map(|(name, value)| format!("{name}={value}\n")).collect()
}

/// The image's own lines for [`PROPERTIES`], which would win over the ramdisk's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnLines {
    /// What turns them off, over the system image.
    pub writes: Vec<Write>,
    /// What they said, as `name=value`.
    pub had: Vec<String>,
}

/// Finds them in `system_img` with `laid` over it. An error when a property file can't be read or changed: then the boot keeps the
/// image's values, all three of them.
pub fn own_lines(system_img: &Path, laid: &[Write]) -> Result<OwnLines, String> {
    own_lines_of(system_img, laid, &PROPERTIES.map(|(name, _)| name), "Java heap")
}

/// [`own_lines`] for any properties: the image's own lines for each of `names`, which would win over the ramdisk's, made comments.
/// `what` says what the change is for.
pub fn own_lines_of(system_img: &Path, laid: &[Write], names: &[&str], what: &'static str) -> Result<OwnLines, String> {
    let disk = File::open(system_img).map_err(|e| format!("{}: {e}", system_img.display()))?;
    let mut own = OwnLines::default();
    for (name, paths) in LATER_PROPS {
        // The system partition is the guest's root directory, the others are directories in it.
        let dir = if name == "system" { String::new() } else { format!("/{name}") };
        let (base, len) = match partition(&disk, name, false) {
            Ok(found) => found,
            Err(why) if !why.contains(NOT_GPT) && why.contains(&format!("no {name} partition")) => continue,
            Err(why) => return Err(why),
        };
        let fs = Fs::open(&disk, base, len).map_err(|e| format!("the {name} partition: {e}"))?;
        for path in paths {
            let failed = |e: &dyn std::fmt::Display| format!("{dir}{path}: {e}");
            let props = match fs.read(path) {
                Ok(props) => props,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(failed(&e)),
            };
            let (new, had) = off(&props, names);
            if had.is_empty() {
                continue;
            }
            // A `#` where each line starts, in the file's own blocks.
            let mut writes = Vec::new();
            let in_place = (0..).zip(props.iter().zip(&new)).filter(|(_, (old, new))| old != new).try_for_each(|(at, _)| {
                let (to, _) = *fs.byte_runs(path, at, 1)?.first().ok_or(ErrorKind::InvalidData)?;
                writes.push((base + to, b"#".to_vec()));
                std::io::Result::Ok(())
            });
            match in_place {
                Ok(()) => own.writes.extend(writes),
                // Compressed, as on Play Store images: a new file takes its place, made from what is laid over the image.
                Err(_) if name == "vendor" => {
                    let over: Vec<Write> = laid.iter().chain(&own.writes).cloned().collect();
                    let patch =
                        vendor_fix::rewrite(system_img, &over, path, what, |now| Some(off(now, names).0)).map_err(|e| failed(&e))?;
                    if patch.is_empty() {
                        return Err(failed(&"can't be changed"));
                    }
                    own.writes.extend(patch.writes);
                }
                Err(e) => return Err(failed(&e)),
            }
            own.had.extend(had);
        }
    }
    Ok(own)
}

/// The property file `props` with each line that sets one of `names` made a comment, and what those lines said.
fn off(props: &[u8], names: &[&str]) -> (Vec<u8>, Vec<String>) {
    let mut new = props.to_vec();
    let mut had = Vec::new();
    let mut at = 0;
    for line in props.split(|b| *b == b'\n') {
        let text = line.trim_ascii();
        // As init reads a line: the name is what comes before `=`, without the spaces around it.
        let mut sides = text.splitn(2, |b| *b == b'=');
        if let (Some(name), Some(value)) = (sides.next(), sides.next())
            && !text.starts_with(b"#")
            && names.iter().any(|ours| name.trim_ascii_end() == ours.as_bytes())
        {
            new[at + (line.len() - line.trim_ascii_start().len())] = b'#';
            had.push(format!("{}={}", String::from_utf8_lossy(name.trim_ascii_end()), String::from_utf8_lossy(value.trim_ascii_start())));
        }
        at += line.len() + 1;
    }
    (new, had)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VENDOR: &str = "a=1\ndalvik.vm.heapstartsize=8m\ndalvik.vm.heapsize=512m\n  dalvik.vm.heapminfree = 512k\n\
        # dalvik.vm.heapmaxfree=1m\ndalvik.vm.heapmaxfree=8m\n";

    #[test]
    fn only_the_three_properties_lines_become_comments() {
        let (new, had) = off(VENDOR.as_bytes(), &PROPERTIES.map(|(name, _)| name));
        assert_eq!(had, ["dalvik.vm.heapstartsize=8m", "dalvik.vm.heapminfree=512k", "dalvik.vm.heapmaxfree=8m"]);
        let want = VENDOR
            .replace("\ndalvik.vm.heapstartsize", "\n#alvik.vm.heapstartsize")
            .replace("  dalvik.vm.heapminfree", "  #alvik.vm.heapminfree")
            .replace("\ndalvik.vm.heapmaxfree", "\n#alvik.vm.heapmaxfree");
        assert_eq!(String::from_utf8(new).expect("text"), want);
    }

    #[test]
    fn laid_over_the_image_every_partitions_lines_are_off() {
        let dir = std::env::temp_dir().join(format!("emu-avd-java-heap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        let product = "ro.x=1\ndalvik.vm.heapstartsize=16m\n";
        let img = crate::testing::system_img_props(&dir, VENDOR, product);
        // What another patch already changed in the same file stays.
        let at = std::fs::read(&img).expect("image").windows(4).position(|w| w == b"a=1\n").expect("vendor's file") as u64;
        let laid = vec![(at + 2, b"7".to_vec())];
        let own = own_lines(&img, &laid).expect("read");
        assert_eq!(own.had.len(), 4, "{own:?}");
        let mut disk = std::fs::read(&img).expect("image");
        for (at, bytes) in laid.iter().chain(&own.writes) {
            disk[*at as usize..*at as usize + bytes.len()].copy_from_slice(bytes);
        }
        std::fs::write(&img, &disk).expect("apply");
        let file = File::open(&img).expect("open");
        let read = |name: &str, path: &str| {
            let (base, len) = partition(&file, name, false).expect(name);
            String::from_utf8(Fs::open(&file, base, len).expect("fs").read(path).expect("file")).expect("text")
        };
        assert_eq!(
            read("vendor", "/build.prop"),
            String::from_utf8(off(VENDOR.as_bytes(), &PROPERTIES.map(|(name, _)| name)).0).expect("text").replace("a=1", "a=7")
        );
        assert_eq!(read("product", "/etc/build.prop"), product.replace("dalvik", "#alvik"));
        assert_eq!(own_lines(&img, &[]).expect("again"), OwnLines::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_disk_that_cant_be_read_is_an_error_and_the_variable_says_which_heap() {
        let none = std::env::temp_dir().join(format!("emu-avd-java-heap-none-{}", std::process::id()));
        std::fs::write(&none, vec![0u8; 1 << 20]).expect("no GPT");
        assert!(own_lines(&none, &[]).expect_err("no GPT").contains("isn't a GPT disk"));
        let _ = std::fs::remove_file(none);
        assert_eq!((wanted(None), wanted(Some("large")), wanted(Some("stock"))), (Ok(true), Ok(true), Ok(false)));
        assert!(wanted(Some("32m")).expect_err("a value").contains("EMU_GUEST_HEAP"));
        assert_eq!(lines(), "dalvik.vm.heapstartsize=32m\ndalvik.vm.heapminfree=8m\ndalvik.vm.heapmaxfree=32m\n");
    }
}
