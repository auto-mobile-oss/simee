//! The properties `verify/` proves, on sampled inputs.
use super::*;

#[test]
fn a_config_address_names_one_function_and_dword() {
    for a in (0..=u32::MAX).step_by(0x1_0101 * 3 + 2) {
        match config_target(a) {
            Some(t) => {
                assert!(a >> 31 == 1 && (a >> 16) & 0xff == 0, "{a:#x}");
                assert!(t.dev < 32 && t.func < 8 && t.reg.is_multiple_of(4), "{a:#x}");
                let back = (u32::from(t.dev) << 11) | (u32::from(t.func) << 8) | u32::from(t.reg);
                assert_eq!(back, a & 0xfffc);
            }
            None => assert!(a >> 31 == 0 || (a >> 16) & 0xff != 0, "{a:#x}"),
        }
    }
}

#[test]
fn a_config_access_stays_in_the_space() {
    for offset in (0..600).chain([usize::MAX - 1, usize::MAX]) {
        for i in (0..9).chain([usize::MAX]) {
            let at = offset.checked_add(i).filter(|&at| at < CONFIG_LEN);
            let got = config_byte(offset, i).map(|b| b.word + b.shift as usize / 8);
            assert_eq!(got, at, "{offset:#x}+{i}");
            assert_eq!(device_byte(offset, i), at.and_then(|at| at.checked_sub(HEADER_LEN)), "{offset:#x}+{i}");
        }
    }
}

#[test]
fn a_merge_changes_only_the_bytes_named() {
    let (old, v) = (0x4433_2211u32, 0xddcc_bbaau32);
    for at in 0..8 {
        for len in 0..9 {
            let got = merge(old, at, len, v).to_le_bytes();
            for (k, &byte) in got.iter().enumerate() {
                let written = k >= at % 4 && k < at % 4 + len;
                let want = if written { v.to_le_bytes()[k - at % 4] } else { old.to_le_bytes()[k] };
                assert_eq!(byte, want, "byte {k} of {len} at {at}");
            }
        }
    }
}

#[test]
fn an_msix_byte_is_in_the_table_or_the_pending_bits_or_nowhere() {
    for vectors in [0, 1, 2, 33, 64, 500] {
        for offset in (0..0x1010u64).chain([u64::MAX - 3, u64::MAX]) {
            for i in 0..8 {
                let at = offset.checked_add(i as u64);
                match msix_byte(offset, i, vectors) {
                    MsixByte::Entry { entry, byte } => {
                        assert!(entry < vectors && byte < 16);
                        assert_eq!(at, Some((entry * 16 + byte) as u64));
                    }
                    MsixByte::Pending { shift } => {
                        assert!(shift < 64 && shift.is_multiple_of(8));
                        assert_eq!(at, Some(PENDING + u64::from(shift) / 8));
                    }
                    MsixByte::Reserved => {
                        let table = at.is_some_and(|at| at < PENDING && at / 16 < vectors as u64);
                        let pending = at.is_some_and(|at| (PENDING..PENDING + 8).contains(&at));
                        assert!(!table && !pending, "{offset:#x}+{i}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_doorbell_is_a_queue_the_device_has() {
    for queues in [0, 1, 3, 65, u16::MAX] {
        for offset in (0..0x1000).chain([4 * 65534, 4 * 65535, 4 * 65536, u64::MAX, u64::MAX - 3]) {
            let want = (offset % 4 == 0 && offset / 4 < u64::from(queues)).then_some((offset / 4) as u16);
            assert_eq!(doorbell(offset, 4, queues), want, "{offset:#x} of {queues}");
            assert_eq!(doorbell(offset, 0, queues), None);
        }
    }
}

#[test]
fn slots_never_share_an_address() {
    let start = 0x8000_0000;
    let mut end = start;
    for slot in 0..32 {
        let b = slot_bars(start, slot).expect("a slot");
        assert!(b.msix >= end && b.cfg >= b.msix + 0x1000);
        end = b.cfg + SLOT_CFG_LEN;
    }
    assert!(end <= start + 32 * SLOT_WINDOW);
    assert!(slot_bars(start, 32).is_none() && slot_bars(u64::MAX, 0).is_none());
}
