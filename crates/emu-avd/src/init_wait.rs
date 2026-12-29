//! The one change simee makes to a program of the Android image: two seconds of waiting taken out of `/init` (#4826), in memory only.
//!
//! The first stage of init in Google's x86_64 images (API 31 and later) sleeps 2 s for nothing. Their fstab verifies `/system`
//! (`avb=vbmeta`), and their vbmeta chains to a partition `system`. libavb reads that one twice, its footer and then its vbmeta, and
//! each time `FsManagerAvbOps::GetPartitionPath` (AOSP, system/core, fs_mgr/libfs_avb/avb_ops.cpp) first waits 1 s for
//! `/dev/block/by-name/system`. That link never comes: `system` is a logical partition of `super`, which the function turns to after
//! the wait. The arm64 images' fstab has no `avb`, so they don't wait and stay as they are.
//!
//! [`for_boot`] answers with an archive for the kernel to unpack after the image's ramdisk. It holds the ramdisk's own `/init` with
//! that wait's limit, 1000 ms, at 0: two bytes. `WaitForFile` still looks once and sleeps 50 ms, so 0.1 s of the 2 s stay. What
//! is verified and mounted is the same, the files on disk aren't touched, and the guest drops the ramdisk when it switches to
//! `/system`, whose own init runs from there on. An `/init` that doesn't look as expected boots as shipped.
//!
//! Why not a link instead of a changed `/init`: docs/research/first-stage-wait.md.

use sim_core::initramfs::{TRAILER, entries, entry, file};

use crate::debug_boot::{lz4_legacy, unlz4_legacy};

/// `stock` boots the image's `/init` as shipped, `short` (the default) without the wait. It goes before [`CONFIG_KEY`].
pub const ENV: &str = "EMU_INIT_WAIT";

/// The same for one AVD, in its `config.ini`.
pub const CONFIG_KEY: &str = "simee.init.wait";

/// The `/init` a boot runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Init {
    /// Without the wait: the archive to append after the image's ramdisk.
    Short(Vec<u8>),
    /// The image's own, and why.
    Shipped(String),
}

impl std::fmt::Display for Init {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Init::Short(_) => {
                write!(f, "changed in memory: it doesn't wait 2 s for a link that never comes ({ENV}=stock boots it as shipped)")
            }
            Init::Shipped(why) => write!(f, "as shipped, with any wait it has: {why}"),
        }
    }
}

/// The `/init` to boot the image's ramdisk `ramdisk` (the file as shipped) with, `var` being [`ENV`]'s value and `config`
/// [`CONFIG_KEY`]'s. An error is a value that is neither `stock` nor `short`.
pub fn for_boot(ramdisk: &[u8], var: Option<&str>, config: Option<&str>) -> Result<Init, String> {
    let asked = [(ENV, var), (CONFIG_KEY, config)].into_iter().find_map(|(name, v)| v.filter(|v| !v.is_empty()).map(|v| (name, v)));
    match asked {
        Some((name, "stock")) => Ok(Init::Shipped(format!("{name}=stock"))),
        None | Some((_, "short")) => Ok(archive(ramdisk).map_or_else(Init::Shipped, Init::Short)),
        Some((name, other)) => Err(format!("{name}={other}: expected stock or short")),
    }
}

/// The image's own mode for `/init`.
const FILE_0750: u32 = 0o100_750;

/// `mov esi, 1000; xor edx, edx; call`: `WaitForFile(path, 1s, FileWaitMode::Exists)`, up to the call's displacement.
pub(crate) const WAIT: [u8; 8] = [0xbe, 0xe8, 0x03, 0, 0, 0x31, 0xd2, 0xe8];
/// `test al, al` after it.
pub(crate) const TEST: [u8; 2] = [0x84, 0xc0];
/// Where the milliseconds are in [`WAIT`].
const LIMIT: std::ops::Range<usize> = 1..5;
/// The function's log line, which only it has.
pub(crate) const MESSAGE: &[u8] = b"Device path not found: ";
/// Its two waits are at most this far apart; 0x389 in API 36.
const APART: usize = 0x800;

fn positions(bytes: &[u8], what: &[u8]) -> Vec<usize> {
    bytes.windows(what.len()).enumerate().filter(|(_, w)| *w == what).map(|(at, _)| at).collect()
}

/// Where in `init` the wait for the by-name link is, or why that can't be told. The function has two such calls of one function: the link's
/// goes past the fallback when the file is there (`jne`), and the fallback's own gives up when it isn't (`je`).
fn wait_at(init: &[u8]) -> Result<usize, String> {
    if init.get(..4) != Some(b"\x7fELF") || init.get(18..20) != Some(&[62, 0]) {
        return Err("init isn't an x86-64 program".into());
    }
    let messages = positions(init, MESSAGE).len();
    if messages != 1 {
        return Err(format!("init has {messages} places for the message about the link, not 1"));
    }
    let calls: Vec<_> = positions(init, &WAIT)
        .into_iter()
        .filter_map(|at| {
            let end = at + WAIT.len() + 4;
            let to = i32::from_le_bytes(init.get(end - 4..end)?.try_into().ok()?);
            let after = init.get(end..end + 4)?;
            (after[..2] == TEST).then(|| (at, (end as i64) + i64::from(to), [after[2], after[3]]))
        })
        .collect();
    match calls[..] {
        [(first, a, [0x0f, 0x85]), (second, b, [0x0f, 0x84] | [0x74, _])] if a == b && second - first < APART => Ok(first),
        _ => Err(format!("init has {} waits of 1 s, not the two expected", calls.len())),
    }
}

/// What a boot appends after the image's ramdisk, or why this image stays as it is.
fn archive(ramdisk: &[u8]) -> Result<Vec<u8>, String> {
    let unpacked = unlz4_legacy(ramdisk).map_err(|e| format!("the image's ramdisk is {e}"))?;
    let es = entries(&unpacked).map_err(|e| format!("the image's ramdisk: {e}"))?;
    let mut init = file(&es, "init").ok_or("the image's ramdisk has no init")?.to_vec();
    let at = wait_at(&init)?;
    init[at + LIMIT.start..at + LIMIT.end].fill(0);
    let mut cpio = Vec::new();
    entry(&mut cpio, 1, "init", FILE_0750, &init);
    entry(&mut cpio, 0, TRAILER, 0, &[]);
    Ok(lz4_legacy(&cpio))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{wait_call, waiting_init as init};

    fn ramdisk(init: &[u8]) -> Vec<u8> {
        lz4_legacy(&sim_core::initramfs::archive(&[("init", init), ("lib/modules/modules.load", b"virtio_blk.ko\n")]))
    }

    #[test]
    fn only_the_first_waits_limit_changes() {
        let image = init();
        let cpio = unlz4_legacy(&archive(&ramdisk(&image)).expect("an archive")).expect("unpacked");
        let es = entries(&cpio).expect("entries");
        assert_eq!(es.iter().map(|e| (e.name, e.mode)).collect::<Vec<_>>(), [("init", 0o100_750)]);
        let changed: Vec<_> = (0..image.len()).filter(|&i| image[i] != es[0].data[i]).collect();
        assert_eq!((es[0].data.len(), changed), (image.len(), vec![0x201, 0x202]));
        assert_eq!(es[0].data[0x201..0x205], [0; 4]);
    }

    #[test]
    fn an_init_that_looks_otherwise_stays_as_it_is() {
        let refused = |change: &dyn Fn(&mut Vec<u8>)| {
            let mut other = init();
            change(&mut other);
            archive(&ramdisk(&other)).expect_err("refused")
        };
        assert!(refused(&|i| i[18] = 183).contains("x86-64"), "arm64");
        assert!(refused(&|i| i[0x80] = b'd').contains("0 places"));
        assert!(refused(&|i| i[0x203] = 1).contains("1 waits"), "another limit");
        assert!(refused(&|i| i[0x20f] = 0x84).contains("2 waits"), "the first gives up too");
        assert!(refused(&|i| i[0x591] ^= 1).contains("2 waits"), "calls of two functions");
        assert!(refused(&|i| wait_call(i, 0x700, &[0x74, 0x1a])).contains("3 waits"));
        assert!(archive(b"\x1f\x8b gzip").expect_err("gzip").contains("LZ4"));
        assert!(archive(&crate::testing::ramdisk("", "")).is_err());
    }

    #[test]
    fn stock_keeps_the_images_init_and_the_variable_goes_first() {
        let ramdisk = ramdisk(&init());
        let boot = |var, config| for_boot(&ramdisk, var, config);
        let short = Ok(Init::Short(archive(&ramdisk).expect("an archive")));
        for (var, config) in [(None, None), (Some(""), None), (Some("short"), Some("stock")), (None, Some("short"))] {
            assert_eq!(boot(var, config), short, "{var:?} {config:?}");
        }
        assert_eq!(boot(Some("stock"), Some("short")), Ok(Init::Shipped("EMU_INIT_WAIT=stock".into())));
        assert_eq!(boot(None, Some("stock")), Ok(Init::Shipped("simee.init.wait=stock".into())));
        assert_eq!(boot(Some("0"), None).expect_err("neither"), "EMU_INIT_WAIT=0: expected stock or short");
        let odd = for_boot(b"\x1f\x8b gzip", None, None).expect("boots").to_string();
        assert!(odd.starts_with("as shipped") && odd.contains("LZ4"), "{odd}");
    }

    /// `SIMEE_RAMDISKS=a:b cargo nextest run -p simee-emu-avd --run-ignored only init_wait`: ramdisks as Google ships them.
    #[test]
    #[ignore = "needs SIMEE_RAMDISKS, the ramdisk.img of x86_64 images"]
    fn googles_images_have_the_wait() {
        for path in std::env::var("SIMEE_RAMDISKS").expect("SIMEE_RAMDISKS").split(':') {
            let image = std::fs::read(path).expect(path);
            let added = archive(&image).unwrap_or_else(|why| panic!("{path}: {why}"));
            let mut unpacked = unlz4_legacy(&image).expect(path);
            let own = file(&entries(&unpacked).expect(path), "init").expect(path).to_vec();
            unpacked.extend(unlz4_legacy(&added).expect(path));
            let es = entries(&unpacked).expect(path);
            let last = es.iter().rev().find(|e| e.name == "init").expect(path);
            assert_eq!(last.mode, es.iter().find(|e| e.name == "init").expect(path).mode, "{path}");
            assert_eq!(own.iter().zip(last.data).filter(|(a, b)| a != b).count(), 2, "{path}");
            println!("{path}: at {:#x}, {} bytes appended", wait_at(&own).expect(path), added.len());
        }
    }
}
