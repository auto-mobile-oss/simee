//! A guest that may sleep (#5037). Google's images hold a wake lock from boot to the end, so Android on the stock emulator never does.
//! [`FLAG`] or [`CONFIG_KEY`] boots without it: with the screen off and nothing to do, Android suspends to RAM as a phone does, and a long
//! `clock step` passes that way. adb drops for as long as the guest sleeps, which is why it isn't the default.
//!
//! Such a boot also gets a vsock driver that still works after the guest slept twice, or adb would hang.
//!
//! Linux's `virtio_transport.c` counts the receive buffers it has given the device (`rx_buf_nr`) and gives it more when fewer than half
//! of the most it ever had (`rx_buf_max_nr`) are left. On sleep it frees them all. Up to at least 6.6.66 it doesn't put the count back
//! to 0 then, so after a resume it counts buffers that are gone; after about two sleeps the count can't fall below half any more, the
//! driver never gives the device another buffer, and adb and the pipes hang. 6.12.58 has it fixed. A larger queue only
//! moves that by a few sleeps, since what it adds is counted the same way at the next one.
//!
//! [`archive`] answers with the ramdisk's own module for the kernel to unpack over it, the one jump past the refill made a `nop`: the
//! driver then fills the queue each time it has taken packets from it. With a full queue that costs one buffer allocated and freed.
//! A module that carries a signature loses it, since it no longer holds: these kernels load modules without one, as API 35's are.
//! In memory only, and a module that doesn't look as expected stays as it is.

use sim_core::initramfs::{TRAILER, entries, entry, file};

use crate::debug_boot::{lz4_legacy, unlz4_legacy};

/// For one boot.
pub const FLAG: &str = "-allow-suspend";

/// For one AVD, in its `config.ini`: `allow`, or `never` (the default).
pub const CONFIG_KEY: &str = "simee.suspend";

/// The boot property that makes the image's `init.ranchu-core.sh` let go of `emulator_wake_lock`.
pub const BOOT_PROPERTY: &str = "androidboot.qemu.allowsuspend";

/// Whether the boot property `name` set to `value` asks for sleep as [`FLAG`] does. The property alone would let the guest sleep without
/// the driver it needs for that.
pub fn is_asked_by(name: &str, value: &str) -> bool {
    let name = name.strip_prefix("androidboot.").or_else(|| name.strip_prefix("ro.boot.")).unwrap_or(name);
    name == "qemu.allowsuspend" && value == "1"
}

/// Whether the guest may sleep, `flag` being whether [`FLAG`] was given, `config` [`CONFIG_KEY`]'s value and `can` whether this machine
/// can suspend. An error is a value that is neither, or a flag that can't be followed; an AVD's setting is left out there, with a word.
pub fn asked(flag: bool, config: Option<&str>, can: bool) -> Result<bool, String> {
    let config = match config {
        None | Some("" | "never") => false,
        Some("allow") => true,
        Some(other) => return Err(format!("{CONFIG_KEY}={other}: expected allow or never")),
    };
    const WHERE: &str = "an arm64 guest can sleep only on Apple silicon, an x86_64 one only on Linux (#5550)";
    if flag && !can {
        return Err(format!("{FLAG}: {WHERE}"));
    }
    if config && !can {
        eprintln!("emu: {CONFIG_KEY}=allow is left out: {WHERE}");
    }
    Ok((flag || config) && can)
}

const MODULE: &str = "lib/modules/vmw_vsock_virtio_transport.ko";
const FILE_0644: u32 = 0o100_644;

/// `if (rx_buf_nr < rx_buf_max_nr / 2)` on arm64, the same in API 34's, 35's, 36's and 37's drivers:
/// `cmp w8, #0; cinc w8, w8, lt; cmp w9, w8, asr #1; b.ge` over the call.
const CHECK: [u32; 4] = [0x7100_011f, 0x1a88_a508, 0x6b88_053f, 0x5400_006a];
const NOP: u32 = 0xd503_201f;
const ELF_ARM64: [u8; 2] = [183, 0];

/// The same on x86-64, in API 34's to 37.2's drivers: `shr $31, %ecx; add %eax, %ecx; sar %ecx; cmp %ecx, <rx_buf_nr>(%r14); jge` over
/// the call. `None` is a byte of the field's place, which differs between kernels.
const CHECK_X86: [Option<u8>; 16] = [
    Some(0xc1),
    Some(0xe9),
    Some(0x1f),
    Some(0x01),
    Some(0xc1),
    Some(0xd1),
    Some(0xf9),
    Some(0x41),
    Some(0x39),
    Some(0x8e),
    None,
    None,
    None,
    None,
    Some(0x7d),
    Some(0x0c),
];
const NOPS_X86: [u8; 2] = [0x90; 2];
const ELF_X86: [u8; 2] = [62, 0];

/// Kernel command line of an x86-64 guest that may sleep. With kvm-clock, Linux asks the host for the wall clock when it wakes, and a
/// `clock step` never happened; without it, it reads the board's RTC, which follows the guest's clock. It counts time with the TSC
/// either way.
pub const X86_CMDLINE: &str = "no-kvmclock";
/// A signed module ends in the signature, 12 bytes that end in its length (big-endian), and this.
const SIGNED: &[u8] = b"~Module signature appended~\n";

/// What a boot appends after the image's ramdisk (the file as shipped), or why its driver stays as it is.
pub fn archive(ramdisk: &[u8]) -> Result<Vec<u8>, String> {
    let unpacked = unlz4_legacy(ramdisk).map_err(|e| format!("the image's ramdisk is {e}"))?;
    let es = entries(&unpacked).map_err(|e| format!("the image's ramdisk: {e}"))?;
    let ko = fixed(file(&es, MODULE).ok_or_else(|| format!("the image's ramdisk has no {MODULE}"))?)?;
    let mut cpio = Vec::new();
    entry(&mut cpio, 1, MODULE, FILE_0644, &ko);
    entry(&mut cpio, 0, TRAILER, 0, &[]);
    Ok(lz4_legacy(&cpio))
}

/// The module `ko` with the refill unconditional and without its signature.
fn fixed(ko: &[u8]) -> Result<Vec<u8>, String> {
    let (check, nops): (Vec<Option<u8>>, Vec<u8>) = match (ko.get(..4), ko.get(18..20)) {
        (Some(b"\x7fELF"), Some(m)) if *m == ELF_ARM64 => {
            (CHECK.iter().flat_map(|w| w.to_le_bytes()).map(Some).collect(), NOP.to_le_bytes().to_vec())
        }
        (Some(b"\x7fELF"), Some(m)) if *m == ELF_X86 => (CHECK_X86.to_vec(), NOPS_X86.to_vec()),
        _ => return Err("the vsock driver isn't an arm64 or x86-64 module".into()),
    };
    let is_check = |w: &[u8]| w.iter().zip(&check).all(|(b, want)| want.is_none_or(|want| want == *b));
    let mut at = ko.windows(check.len()).enumerate().filter(|(_, w)| is_check(w)).map(|(i, _)| i);
    let (Some(first), None) = (at.next(), at.next()) else {
        return Err("the vsock driver's refill check isn't there once".into());
    };
    let mut ko = unsigned(ko)?.to_vec();
    let end = first + check.len();
    ko.get_mut(end - nops.len()..end).ok_or("the vsock driver's signature is longer than its code")?.copy_from_slice(&nops);
    Ok(ko)
}

fn unsigned(ko: &[u8]) -> Result<&[u8], String> {
    let Some(rest) = ko.strip_suffix(SIGNED) else { return Ok(ko) };
    let len = rest.last_chunk::<4>().map(|b| u32::from_be_bytes(*b) as usize);
    len.and_then(|len| rest.len().checked_sub(12)?.checked_sub(len))
        .map(|end| &rest[..end])
        .ok_or_else(|| "the vsock driver's signature is cut short".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flag_or_the_avd_lets_the_guest_sleep_where_it_can() {
        assert_eq!(asked(false, None, true), Ok(false));
        assert_eq!(asked(false, Some("never"), true), Ok(false));
        assert_eq!(asked(true, Some("never"), true), Ok(true));
        assert_eq!(asked(false, Some("allow"), true), Ok(true));
        assert_eq!(asked(false, Some("allow"), false), Ok(false));
        assert!(asked(true, None, false).expect_err("x86").contains("Apple silicon"));
        assert!(asked(false, Some("yes"), true).expect_err("yes").contains("allow or never"));
    }

    fn module(checks: usize) -> Vec<u8> {
        let mut ko = vec![0u8; 64];
        ko[..4].copy_from_slice(b"\x7fELF");
        ko[18] = 183;
        for _ in 0..checks {
            ko.extend(CHECK.iter().flat_map(|w| w.to_le_bytes()));
            ko.extend([7; 8]);
        }
        ko
    }

    fn signed(mut ko: Vec<u8>, len: u32) -> Vec<u8> {
        ko.extend([9; 100]);
        ko.extend([0; 8]);
        ko.extend(len.to_be_bytes());
        ko.extend(SIGNED);
        ko
    }

    #[test]
    fn only_the_jump_past_the_refill_changes() {
        let ko = module(1);
        let new = fixed(&ko).expect("fixed");
        let changed: Vec<_> = ko.chunks(4).zip(new.chunks(4)).enumerate().filter(|(_, (a, b))| a != b).map(|(i, _)| i * 4).collect();
        assert_eq!((new.len(), changed), (ko.len(), vec![64 + 12]));
        assert_eq!(new[76..80], NOP.to_le_bytes());
        assert_eq!(fixed(&signed(ko, 100)), Ok(new), "without the signature");
    }

    #[test]
    fn an_x86_drivers_jump_goes_wherever_its_count_is_kept() {
        for (pad, place) in [(1, 0xccu32), (2, 0x11c)] {
            let mut ko = vec![0u8; 64 + pad];
            ko[..4].copy_from_slice(b"\x7fELF");
            ko[18] = 62;
            let mut place = place.to_le_bytes().into_iter();
            ko.extend(CHECK_X86.iter().map(|b| b.unwrap_or_else(|| place.next().expect("four"))));
            ko.extend([0x49, 0x83]);
            let new = fixed(&ko).expect("fixed");
            let at = 64 + pad + 14;
            assert_eq!((new[..at] == ko[..at], &new[at..at + 2], new[at + 2..] == ko[at + 2..]), (true, &[0x90, 0x90][..], true));
        }
    }

    #[test]
    fn a_driver_that_looks_otherwise_stays_as_it_is() {
        assert!(fixed(&module(0)).expect_err("none").contains("once"));
        assert!(fixed(&module(2)).expect_err("two").contains("once"));
        assert!(fixed(&signed(module(1), 5000)).expect_err("signature").contains("cut short"));
        assert!(fixed(&signed(module(1), 170)).expect_err("signature").contains("longer"));
        let mut other = module(1);
        other[18] = 40;
        assert!(fixed(&other).expect_err("arm").contains("arm64 or x86-64"));
        other[18] = 62;
        assert!(fixed(&other).expect_err("arm64's code").contains("once"));
        assert!(archive(&crate::testing::ramdisk("", "")).expect_err("no driver").contains(MODULE));
    }

    #[test]
    fn the_archive_replaces_the_ramdisks_driver() {
        let ko = module(1);
        let mut all = sim_core::initramfs::archive(&[("init", b"i"), (MODULE, &ko)]);
        all.extend(unlz4_legacy(&archive(&lz4_legacy(&all)).expect("an archive")).expect("unpacked"));
        let es = entries(&all).expect("entries");
        assert_eq!(file(&es, MODULE), Some(&fixed(&ko).expect("fixed")[..]));
    }

    /// `SIMEE_RAMDISKS=a:b cargo nextest run -p simee-emu-avd --run-ignored only suspend`: ramdisks as Google ships them.
    #[test]
    #[ignore = "needs SIMEE_RAMDISKS, the ramdisk.img of images from API 34 on"]
    fn googles_images_have_the_check() {
        for path in std::env::var("SIMEE_RAMDISKS").expect("SIMEE_RAMDISKS").split(':') {
            archive(&std::fs::read(path).expect(path)).unwrap_or_else(|why| panic!("{path}: {why}"));
        }
    }
}
