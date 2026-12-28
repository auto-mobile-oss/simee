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
//! The driver's worker comes by the check also when it finds that receiving has stopped (`!rx_run`), as it has on sleep, when the queue
//! may be freed already. There the count nearly always keeps it from the refill; with that check gone the guest's kernel would write to
//! freed memory. So that jump goes past the refill now.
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

/// How far before the refill check its worker looks whether receiving has stopped; it is under 256 bytes in the drivers seen.
const WORKER: usize = 1024;
/// What loads the two counts sits between where that jump lands and the check: 4 to 9 bytes.
const LOADS: usize = 16;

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

/// The module `ko` with the refill unconditional while the driver receives, never done once it has stopped, and without its signature.
fn fixed(ko: &[u8]) -> Result<Vec<u8>, String> {
    let arm64 = match (ko.get(..4), ko.get(18..20)) {
        (Some(b"\x7fELF"), Some(m)) if *m == ELF_ARM64 => true,
        (Some(b"\x7fELF"), Some(m)) if *m == ELF_X86 => false,
        _ => return Err("the vsock driver isn't an arm64 or x86-64 module".into()),
    };
    let (check, nops): (Vec<Option<u8>>, Vec<u8>) = if arm64 {
        (CHECK.iter().flat_map(|w| w.to_le_bytes()).map(Some).collect(), NOP.to_le_bytes().to_vec())
    } else {
        (CHECK_X86.to_vec(), NOPS_X86.to_vec())
    };
    let is_check = |w: &[u8]| w.iter().zip(&check).all(|(b, want)| want.is_none_or(|want| want == *b));
    let mut at = ko.windows(check.len()).enumerate().filter(|(_, w)| is_check(w)).map(|(i, _)| i);
    let (Some(first), None) = (at.next(), at.next()) else {
        return Err("the vsock driver's refill check isn't there once".into());
    };
    let mut ko = unsigned(ko)?.to_vec();
    let end = first + check.len();
    // Where the check's own jump goes: over what sets up the call, and the call.
    let past = end + if arm64 { 8 } else { 12 };
    let worker = first.saturating_sub(WORKER)..first;
    let lands = |to: usize| (first.saturating_sub(LOADS)..=first).contains(&to);
    let stops: Vec<_> = worker.filter_map(|at| if arm64 { stop_arm64(&ko, at, past) } else { stop_x86(&ko, at, past) }).collect();
    let mut stops = stops.into_iter().filter(|stop| lands(stop.to));
    let (Some(stop), None) = (stops.next(), stops.next()) else {
        return Err("the vsock driver's look whether it has stopped isn't there once".into());
    };
    for (at, bytes) in [(end - nops.len(), nops.as_slice()), (stop.at, &stop.past)] {
        ko.get_mut(at..at + bytes.len()).ok_or("the vsock driver's signature is longer than its code")?.copy_from_slice(bytes);
    }
    Ok(ko)
}

/// `if (!rx_run) goto out`, as compiled.
struct Stop {
    /// Where the bytes are that say how far it jumps.
    at: usize,
    /// Where it lands.
    to: usize,
    /// Those bytes for a jump past the refill.
    past: [u8; 4],
}

/// `cmpb $0, <rx_run>(%r14); je`, or with API 37's `$1` and `jne`, at `at`.
fn stop_x86(ko: &[u8], at: usize, past: usize) -> Option<Stop> {
    let code: &[u8; 14] = ko.get(at..)?.first_chunk()?;
    let &[0x41, 0x80, 0xbe, _, _, _, _, value, 0x0f, jump, a, b, c, d] = code else { return None };
    if !matches!((value, jump), (0, 0x84) | (1, 0x85)) {
        return None;
    }
    let next = at + code.len();
    let to = next.checked_add_signed(i32::from_le_bytes([a, b, c, d]) as isize)?;
    Some(Stop { at: next - 4, to, past: i32::try_from(past.checked_sub(next)?).ok()?.to_le_bytes() })
}

/// `ldrb w8, <rx_run>; cbz w8`, or API 37's `ldrb w8, <rx_run>; cmp w8, #1; b.ne`, at `at`.
fn stop_arm64(ko: &[u8], at: usize, past: usize) -> Option<Stop> {
    const FAR: u32 = 0x7_ffff << 5;
    let word = |i: usize| Some(u32::from_le_bytes(*ko.get(at + 4 * i..)?.first_chunk()?));
    if word(0)? & 0xffc0_001f != 0x3940_0008 {
        return None;
    }
    let jump = match (word(1)?, word(2)?) {
        (cbz, _) if cbz & !FAR == 0x3400_0008 => 1,
        (0x7100_051f, bne) if bne & !FAR == 0x5400_0001 => 2,
        _ => return None,
    };
    let from = at + 4 * jump;
    let code = word(jump)?;
    // The distance is 19 bits, signed, in instructions; the jumps here go forward.
    let to = from + ((code & FAR) >> 5) as usize * 4;
    let far = u32::try_from(past.checked_sub(from)? / 4).ok().filter(|far| *far < 1 << 18)?;
    Some(Stop { at: from, to, past: (code & !FAR | far << 5).to_le_bytes() })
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

    /// The worker of API 36's arm64 driver, cut short: `ldrb w8; cbz w8, out`, two instructions, `out:` with the loads, the check, the
    /// call, and what follows it.
    fn module(checks: usize) -> Vec<u8> {
        let mut ko = vec![0u8; 64];
        ko[..4].copy_from_slice(b"\x7fELF");
        ko[18] = 183;
        for _ in 0..checks {
            let code = [0x3944_6288, 0x3400_0068, 0x9000_0016, 0x9100_02d6, 0xb941_2288, 0xb941_1e89];
            ko.extend(code.iter().chain(&CHECK).chain(&[0xd101_4280, 0x9400_0231, 0xaa13_03e0]).flat_map(|w| w.to_le_bytes()));
        }
        ko
    }

    /// The same of an x86-64 driver, `rx_run` at `run`, its count at `place`, compared with `value`.
    fn module_x86(pad: usize, run: u8, place: u32, value: u8) -> Vec<u8> {
        let mut ko = vec![0u8; 64 + pad];
        ko[..4].copy_from_slice(b"\x7fELF");
        ko[18] = 62;
        ko.extend([0x41, 0x80, 0xbe, run, 0, 0, 0, value, 0x0f, 0x84 + value, 5, 0, 0, 0]);
        ko.extend([0x4c, 0x8d, 0x65, 0xcc, 0x90]);
        ko.extend([0x41, 0x8b, 0x86, 0xf0, 0, 0, 0, 0x89, 0xc1]);
        let mut place = place.to_le_bytes().into_iter();
        ko.extend(CHECK_X86.iter().map(|b| b.unwrap_or_else(|| place.next().expect("four"))));
        ko.extend([0x49, 0x83, 0xc6, 0xb0, 0x4c, 0x89, 0xf7, 0xe8, 0, 0, 0, 0, 0x48, 0x89, 0xdf]);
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
    fn the_refill_is_done_while_it_receives_and_not_once_it_has_stopped() {
        let ko = module(1);
        let new = fixed(&ko).expect("fixed");
        let changed: Vec<_> = ko.chunks(4).zip(new.chunks(4)).enumerate().filter(|(_, (a, b))| a != b).map(|(i, _)| i * 4).collect();
        assert_eq!((new.len(), changed), (ko.len(), vec![64 + 4, 64 + 36]));
        assert_eq!(new[100..104], NOP.to_le_bytes());
        // From 68 to 112, what follows the call: 11 instructions.
        assert_eq!(new[68..72], (0x3400_0008u32 | 11 << 5).to_le_bytes());
        assert_eq!(fixed(&signed(ko.clone(), 100)), Ok(new), "without the signature");
        // API 37's compares with 1.
        let mut ko = ko;
        ko.splice(68..76, [0x7100_051fu32, 0x5400_0061].iter().flat_map(|w| w.to_le_bytes()));
        assert_eq!(fixed(&ko).expect("fixed")[72..76], (0x5400_0001u32 | 10 << 5).to_le_bytes());
    }

    #[test]
    fn an_x86_drivers_jumps_go_wherever_its_fields_are_kept() {
        for (pad, run, place, value) in [(1, 0xc8, 0xccu32, 0), (2, 0x18, 0x11c, 0), (3, 0xe8, 0xec, 1)] {
            let ko = module_x86(pad, run, place, value);
            let new = fixed(&ko).expect("fixed");
            let (stop, check) = (64 + pad + 10, 64 + pad + 42);
            let changed: Vec<_> = (0..ko.len()).filter(|&i| ko[i] != new[i]).collect();
            assert_eq!(changed, [stop, check, check + 1]);
            assert_eq!(new[check..check + 2], NOPS_X86);
            assert_eq!(stop + 4 + usize::from(new[stop]), ko.len() - 3, "what follows the call");
        }
    }

    #[test]
    fn a_driver_that_does_not_look_whether_it_has_stopped_stays_as_it_is() {
        let mut ko = module(1);
        ko[68..72].copy_from_slice(&NOP.to_le_bytes());
        assert!(fixed(&ko).expect_err("no jump").contains("stopped"));
        let mut ko = module_x86(0, 0xc8, 0xcc, 0);
        ko[64 + 10] = 0x7f;
        assert!(fixed(&ko).expect_err("it goes elsewhere").contains("stopped"));
        let mut ko = module_x86(0, 0xc8, 0xcc, 0);
        ko[64 + 7] = 1;
        assert!(fixed(&ko).expect_err("the other way round").contains("stopped"));
    }

    #[test]
    fn a_driver_that_looks_otherwise_stays_as_it_is() {
        assert!(fixed(&module(0)).expect_err("none").contains("once"));
        assert!(fixed(&module(2)).expect_err("two").contains("once"));
        assert!(fixed(&signed(module(1), 5000)).expect_err("signature").contains("cut short"));
        assert!(fixed(&signed(module(1), 126)).expect_err("signature").contains("longer"));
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
