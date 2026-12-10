//! What emu appends to an Android image's ramdisk, as the kernel unpacks it: `newc` cpio
//! archives, one after another, a later file of the same name replacing an earlier one
//! (`init/initramfs.c` opens each regular file with `O_TRUNC`). `-debug-boot`'s archive (#424)
//! and the balloon driver's (#2719) are built with [`entry`].
//!
//! The balloon driver goes in through first-stage init's module list. GKI images (API 33 and
//! later) keep their first-stage modules in the ramdisk's `lib/modules`, with `modules.load`
//! naming what init loads (one file name a line, in order) and `modules.dep` mapping each module's
//! path to the paths of its dependencies (`/lib/modules/virtio_pci.ko: /lib/modules/...`). init
//! loads every listed module and stops the boot when one fails, so a module goes in only with its
//! dependencies, and a list that already names it is left alone ([`with_modules`]).

/// The last entry's name in every archive.
pub const TRAILER: &str = "TRAILER!!!";

/// A regular file of mode 0644, as `mode` for [`entry`].
pub const FILE_0644: u32 = 0o100_644;

/// Where first-stage init reads its modules in the ramdisk.
pub const MODULE_DIR: &str = "lib/modules";

/// One `newc` entry (`070701`): `name` with mode `mode`, owned by root, holding `data`, its name
/// and data each padded to 4 bytes.
pub fn entry(out: &mut Vec<u8>, ino: u32, name: &str, mode: u32, data: &[u8]) {
    let fields = [ino, mode, 0, 0, 1, 0, data.len() as u32, 0, 0, 0, 0, name.len() as u32 + 1, 0];
    out.extend_from_slice(b"070701");
    for f in fields {
        out.extend_from_slice(format!("{f:08X}").as_bytes());
    }
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out.resize(out.len().next_multiple_of(4), 0);
    out.extend_from_slice(data);
    out.resize(out.len().next_multiple_of(4), 0);
}

/// An archive of regular files (`(name, data)`, mode 0644), then the trailer.
pub fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::with_capacity(files.iter().map(|(n, d)| 128 + n.len() + d.len()).sum::<usize>() + 128);
    for (i, (name, data)) in files.iter().enumerate() {
        entry(&mut out, i as u32 + 1, name, FILE_0644, data);
    }
    entry(&mut out, 0, TRAILER, 0, &[]);
    out
}

/// One entry read back: its name, mode and data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    pub name: &'a str,
    pub mode: u32,
    pub data: &'a [u8],
}

/// Every entry in `bytes`, archive after archive (trailers left out), as the kernel reads them:
/// zero bytes between archives are skipped. Reading stops at the first thing that isn't a `newc`
/// entry (an `Err` says where), so a caller never takes half an archive for the whole.
pub fn entries(bytes: &[u8]) -> Result<Vec<Entry<'_>>, String> {
    let mut out = Vec::new();
    let mut at = 0usize;
    loop {
        while bytes.get(at) == Some(&0) {
            at += 1;
        }
        if at >= bytes.len() {
            return Ok(out);
        }
        if !bytes[at..].starts_with(b"070701") {
            return Err(format!("no newc cpio entry at byte {at}"));
        }
        let head = bytes.get(at..at + 110).ok_or_else(|| format!("a cpio header cut short at byte {at}"))?;
        let field = |n: usize| -> Result<usize, String> {
            let hex = std::str::from_utf8(&head[6 + n * 8..14 + n * 8]).map_err(|_| format!("a bad cpio header at byte {at}"))?;
            usize::from_str_radix(hex, 16).map_err(|_| format!("a bad cpio header at byte {at}"))
        };
        let (mode, size, name_len) = (field(1)?, field(6)?, field(11)?);
        let name_at = at + 110;
        let name = bytes
            .get(name_at..name_at + name_len.saturating_sub(1))
            .and_then(|n| std::str::from_utf8(n).ok())
            .ok_or_else(|| format!("a bad cpio name at byte {name_at}"))?;
        let data_at = (name_at + name_len).next_multiple_of(4);
        let data = bytes.get(data_at..data_at + size).ok_or_else(|| format!("{name}'s data runs past the end"))?;
        at = (data_at + size).next_multiple_of(4);
        if name != TRAILER {
            out.push(Entry { name, mode: mode as u32, data });
        }
    }
}

/// The regular file `path` (no leading `/`) as the kernel leaves it after unpacking `bytes`: the
/// last entry of that name.
pub fn file<'a>(entries: &[Entry<'a>], path: &str) -> Option<&'a [u8]> {
    entries.iter().rev().find(|e| e.name == path && e.mode & 0o170_000 == 0o100_000).map(|e| e.data)
}

/// The file name of a module path (`/lib/modules/virtio_blk.ko`, `kernel/drivers/x.ko`).
fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The modules a `modules.dep` says `module` (a file name, `virtio_balloon.ko`) needs, as file
/// names, in the order listed (modprobe loads them last to first); `None` when it has no line.
pub fn deps_of(dep: &str, module: &str) -> Option<Vec<String>> {
    dep.lines().find_map(|line| {
        let (path, needs) = line.split_once(':')?;
        (base(path.trim()) == module).then(|| needs.split_whitespace().map(|d| base(d).to_owned()).collect())
    })
}

/// A ramdisk's `modules.load` and `modules.dep` with `modules` added: each `(file name, its
/// dependencies' file names)`, dependencies listed before the module that needs them. A module the
/// list names already is left as it is, so nothing loads twice. A new `modules.dep` line uses the
/// directory the file's other lines do (`/lib/modules` on every image seen), and each line ends
/// with a newline. Returns `None` when every module is listed already.
pub fn with_modules(load: &str, dep: &str, modules: &[(&str, &[String])]) -> Option<(String, String)> {
    let listed = |name: &str| load.lines().any(|l| base(l.trim()) == name);
    let new: Vec<&(&str, &[String])> = modules.iter().filter(|(name, _)| !listed(name)).collect();
    if new.is_empty() {
        return None;
    }
    let dir = dep
        .lines()
        .find_map(|l| l.split_once(':').map(|(p, _)| p.trim()))
        .and_then(|p| p.rsplit_once('/').map(|(d, _)| d.to_owned()))
        .unwrap_or_else(|| format!("/{MODULE_DIR}"));
    let line_ended = |s: &str| if s.is_empty() || s.ends_with('\n') { s.to_owned() } else { format!("{s}\n") };
    let (mut load, mut dep_out) = (line_ended(load), line_ended(dep));
    for (name, needs) in new {
        load.push_str(name);
        load.push('\n');
        if deps_of(dep, name).is_none() {
            let needs: Vec<String> = needs.iter().map(|d| format!("{dir}/{d}")).collect();
            dep_out.push_str(&format!("{dir}/{name}:"));
            if !needs.is_empty() {
                dep_out.push(' ');
                dep_out.push_str(&needs.join(" "));
            }
            dep_out.push('\n');
        }
    }
    Some((load, dep_out))
}

/// A module's `vermagic` (its `.modinfo` entry: the kernel release, then `SMP preempt
/// mod_unload ...`), which the kernel checks before it loads it.
pub fn vermagic(ko: &[u8]) -> Option<&str> {
    const KEY: &[u8] = b"vermagic=";
    let at = ko.windows(KEY.len()).position(|w| w == KEY)? + KEY.len();
    let end = ko[at..].iter().position(|&b| b == 0)? + at;
    std::str::from_utf8(&ko[at..end]).ok()
}

/// The kernel release a `vermagic` names (its first word).
pub fn release(vermagic: &str) -> Option<&str> {
    vermagic.split_whitespace().next()
}

/// The free page reporting order (`page_reporting.page_reporting_order`, #997) for a guest whose
/// kernel release is `release`: blocks of the host's 16 KiB page, order 2 on a 4 KiB-page kernel
/// and 0 on a 16 KiB one (GKI names those `-16k`). `None` for a 64 KiB-page kernel, which keeps
/// the kernel's own order.
pub fn reporting_order(release: &str) -> Option<u32> {
    if release.ends_with("-64k") {
        None
    } else if release.ends_with("-16k") {
        Some(0)
    } else {
        Some(2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The API 34-36 ramdisks' lists, as the SDK's images ship them.
    const LOAD: &str = "virtio_dma_buf.ko\nvirtio_mmio.ko\nvirtio-rng.ko\nvirtio_blk.ko\nvirtio_console.ko\nvirtio_pci.ko\n";
    const DEP: &str = "/lib/modules/virtio_mmio.ko:\n/lib/modules/virtio-rng.ko:\n\
/lib/modules/virtio_pci.ko: /lib/modules/virtio_pci_legacy_dev.ko /lib/modules/virtio_pci_modern_dev.ko\n";

    #[test]
    fn an_archive_reads_back_entry_by_entry_and_a_later_file_wins() {
        let first = archive(&[("lib/modules/modules.load", b"a.ko\n"), ("init", b"\x7fELF")]);
        let second = archive(&[("lib/modules/modules.load", b"a.ko\nb.ko\n"), ("lib/modules/b.ko", b"ko")]);
        assert_eq!(first.len() % 4, 0);
        // The kernel skips zero padding between archives; so does the reader.
        let mut both = first.clone();
        both.extend_from_slice(&[0; 8]);
        both.extend_from_slice(&second);
        let es = entries(&both).expect("entries");
        assert_eq!(
            es.iter().map(|e| e.name).collect::<Vec<_>>(),
            ["lib/modules/modules.load", "init", "lib/modules/modules.load", "lib/modules/b.ko"]
        );
        assert_eq!(es[1].mode, FILE_0644);
        assert_eq!(file(&es, "lib/modules/modules.load"), Some(&b"a.ko\nb.ko\n"[..]));
        assert_eq!(file(&es, "init"), Some(&b"\x7fELF"[..]));
        assert_eq!(file(&es, "nope"), None);
    }

    #[test]
    fn a_header_byte_for_byte_and_junk_is_an_error_not_a_short_list() {
        let mut out = Vec::new();
        entry(&mut out, 7, "ab", FILE_0644, b"xyz");
        let head = std::str::from_utf8(&out[..110]).expect("ascii");
        assert_eq!(&head[..14], "07070100000007");
        assert_eq!(&head[14..22], "000081A4", "mode 0100644");
        assert_eq!(&head[54..62], "00000003", "size");
        assert_eq!(&head[94..102], "00000003", "name length with its NUL");
        // 110 + "ab\0" padded to 116, then "xyz" padded to 120.
        assert_eq!(out.len(), 120);
        assert!(entries(b"070701garbage").is_err());
        let mut cut = archive(&[("f", b"0123456789")]);
        cut.truncate(120);
        assert!(entries(&cut).expect_err("cut").contains("runs past"));
        assert!(entries(b"\x02\x21\x4c\x18").expect_err("lz4").contains("no newc"));
    }

    #[test]
    fn deps_are_read_by_file_name_whatever_the_directory() {
        assert_eq!(deps_of(DEP, "virtio_pci.ko").expect("listed"), ["virtio_pci_legacy_dev.ko", "virtio_pci_modern_dev.ko"]);
        assert_eq!(deps_of(DEP, "virtio_mmio.ko").expect("listed"), Vec::<String>::new());
        assert_eq!(deps_of("kernel/drivers/virtio/virtio_balloon.ko: kernel/mm/x.ko\n", "virtio_balloon.ko").expect("listed"), ["x.ko"]);
        assert_eq!(deps_of(DEP, "virtio_balloon.ko"), None);
    }

    #[test]
    fn the_balloon_goes_last_in_the_load_list_with_its_line_in_the_dep_file() {
        let (load, dep) = with_modules(LOAD, DEP, &[("virtio_balloon.ko", &[])]).expect("added");
        assert_eq!(load, format!("{LOAD}virtio_balloon.ko\n"));
        assert_eq!(dep, format!("{DEP}/lib/modules/virtio_balloon.ko:\n"));
        // Every line the image had is still there, in its order: nothing it loaded is dropped.
        assert!(load.starts_with(LOAD) && dep.starts_with(DEP));
    }

    #[test]
    fn dependencies_load_first_and_a_listed_module_is_left_alone() {
        let needs = vec!["helper.ko".to_owned()];
        let (load, dep) = with_modules(LOAD, DEP, &[("helper.ko", &[]), ("virtio_balloon.ko", &needs)]).expect("added");
        assert!(load.ends_with("helper.ko\nvirtio_balloon.ko\n"), "{load}");
        assert!(dep.ends_with("/lib/modules/helper.ko:\n/lib/modules/virtio_balloon.ko: /lib/modules/helper.ko\n"), "{dep}");
        // An image that loads it already (or a second append): nothing changes.
        assert_eq!(with_modules(&load, &dep, &[("virtio_balloon.ko", &[])]), None);
        assert_eq!(with_modules(LOAD, DEP, &[("virtio_mmio.ko", &[])]), None);
    }

    #[test]
    fn lists_without_a_final_newline_or_lines_get_one_each() {
        let (load, dep) = with_modules("a.ko", "/lib/modules/a.ko:", &[("b.ko", &[])]).expect("added");
        assert_eq!((load.as_str(), dep.as_str()), ("a.ko\nb.ko\n", "/lib/modules/a.ko:\n/lib/modules/b.ko:\n"));
        let (load, dep) = with_modules("", "", &[("b.ko", &[])]).expect("added");
        assert_eq!((load.as_str(), dep.as_str()), ("b.ko\n", "/lib/modules/b.ko:\n"));
        // A module the dep file knows but the load list doesn't: listed, its dep line kept as is.
        let (_, dep) = with_modules("", "/lib/modules/b.ko: /lib/modules/c.ko\n", &[("b.ko", &[])]).expect("added");
        assert_eq!(dep, "/lib/modules/b.ko: /lib/modules/c.ko\n");
    }

    #[test]
    fn vermagic_names_the_release_and_the_page_size_picks_the_order() {
        let ko = b"\x7fELF....license=GPL\0vermagic=6.12.81-android16-6-g4f69fc7b210c-ab16167562-4k SMP preempt mod_unload modversions aarch64\0name=virtio_balloon\0";
        let v = vermagic(ko).expect("vermagic");
        assert_eq!(release(v), Some("6.12.81-android16-6-g4f69fc7b210c-ab16167562-4k"));
        assert_eq!(vermagic(b"no modinfo"), None);
        assert_eq!(reporting_order("6.12.81-android16-6-g4f69fc7b210c-ab16167562-4k"), Some(2));
        assert_eq!(reporting_order("6.1.23-android14-4-00257-g7e35917775b8-ab9964412"), Some(2));
        assert_eq!(reporting_order("6.6.30-android15-8-gdd9c02ccfe27-ab11987101-16k"), Some(0));
        assert_eq!(reporting_order("6.6.30-android15-8-64k"), None);
    }
}
