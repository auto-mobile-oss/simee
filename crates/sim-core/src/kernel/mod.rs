//! What a guest kernel's image file says about its own structures, read on the host with no
//! guest running (docs/research/vm-introspection.md, #2576): the arm64 `Image` header, GNU build id
//! and version ([`image`]), the embedded config ([`ikconfig`]), the BTF type blob ([`btf`]), the
//! compressed kallsyms tables ([`kallsyms_image`]), and the handful of offsets and addresses a
//! reader needs, cached as JSON per build id ([`layout`]).
//!
//! Everything takes the decompressed image as a byte slice and never panics on a cut or foreign
//! one: a reader answers `None` or an error string.

pub mod btf;
pub mod ikconfig;
pub mod image;
pub mod kallsyms_image;
pub mod layout;

/// The first offset at or after `from` where `needle` occurs in `hay`.
pub(crate) fn find_bytes(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    let (&first, n) = (needle.first()?, needle.len());
    let mut at = from;
    while at + n <= hay.len() {
        let i = hay[at..=hay.len() - n].iter().position(|&b| b == first)? + at;
        if &hay[i..i + n] == needle {
            return Some(i);
        }
        at = i + 1;
    }
    None
}

pub(crate) fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

pub(crate) fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

pub(crate) fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn find_bytes_finds_each_occurrence_and_stops() {
        let h = b"xxabxabcab";
        assert_eq!(find_bytes(h, b"ab", 0), Some(2));
        assert_eq!(find_bytes(h, b"ab", 3), Some(5));
        assert_eq!(find_bytes(h, b"ab", 8), Some(8));
        assert_eq!(find_bytes(h, b"ab", 9), None);
        assert_eq!(find_bytes(h, b"zz", 0), None);
        assert_eq!(find_bytes(b"a", b"ab", 0), None);
        assert_eq!(find_bytes(h, b"", 0), None);
    }

    #[test]
    fn short_reads_are_none() {
        assert_eq!(u32_at(&[1, 0, 0, 0], 0), Some(1));
        assert_eq!(u32_at(&[1, 0, 0], 0), None);
        assert_eq!(u64_at(&[0; 8], usize::MAX), None);
        assert_eq!(u16_at(&[1, 2], 1), None);
    }

    /// Every `kernel-ranchu` in the local SDK (`$ANDROID_HOME` or `$ANDROID_SDK_ROOT`, else
    /// `~/Library/Android/sdk`), or every file in `$SIMEE_KERNEL_DIR`, reads: symbols always, and
    /// on an image whose config sets `DEBUG_INFO_BTF` the offsets `processes` needs. Run it with
    /// `cargo test -p simee-core --lib kernel::tests::sdk_kernels -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs an Android SDK with system images"]
    fn sdk_kernels_read() {
        use std::io::Read;
        let mut paths = Vec::new();
        if let Some(dir) = std::env::var_os("SIMEE_KERNEL_DIR") {
            paths.extend(std::fs::read_dir(dir).expect("SIMEE_KERNEL_DIR").flatten().map(|e| e.path()));
        } else {
            let sdk = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
                .iter()
                .find_map(std::env::var_os)
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join("Library/Android/sdk")))
                .expect("no SDK");
            for api in std::fs::read_dir(sdk.join("system-images")).expect("no system-images").flatten() {
                for tag in std::fs::read_dir(api.path()).into_iter().flatten().flatten() {
                    for abi in std::fs::read_dir(tag.path()).into_iter().flatten().flatten() {
                        paths.push(abi.path().join("kernel-ranchu"));
                    }
                }
            }
        }
        paths.sort();
        let mut found = 0;
        let mut failures = Vec::new();
        for path in paths {
            let Ok(mut bytes) = std::fs::read(&path) else { continue };
            if bytes.starts_with(&[0x1f, 0x8b]) {
                let mut raw = Vec::new();
                flate2::read::MultiGzDecoder::new(&bytes[..]).read_to_end(&mut raw).expect("gzip kernel");
                bytes = raw;
            }
            if image::Header::parse(&bytes).is_err() {
                println!("{}: not an arm64 Image, skipped", path.display());
                continue;
            }
            let start = std::time::Instant::now();
            let l = layout::Layout::from_image(&bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let table = kallsyms_image::Table::parse(&bytes).ok();
            println!(
                "{}: {} in {:?}; {} kallsyms, relative_base {}, init_task {:x?}, btf {}, {} offsets, va {:?}, notes {:?}",
                path.display(),
                image::release(&bytes).unwrap_or_default(),
                start.elapsed(),
                table.as_ref().map_or(0, |t| t.syms.len()),
                table.as_ref().is_some_and(|t| t.relative_base.is_some()),
                l.symbols.get("init_task"),
                l.btf,
                l.offsets.len(),
                l.va_bits,
                l.notes
            );
            // 4.14's kallsyms lacks the linker-script symbols such as `swapper_pg_dir`.
            let needed: &[&str] = if l.symbols_are_offsets { &["init_task"] } else { &["init_task", "swapper_pg_dir"] };
            for need in needed {
                if !l.symbols.contains_key(*need) {
                    failures.push(format!("{}: no {need}", path.display()));
                }
            }
            if l.config.get("DEBUG_INFO_BTF").is_some_and(|v| v == "y") && !(l.btf && l.offsets.contains_key("task_struct.tasks")) {
                failures.push(format!("{}: no BTF offsets", path.display()));
            }
            found += 1;
        }
        assert!(found > 0, "no kernel found");
        assert!(failures.is_empty(), "{failures:#?}");
    }
}
