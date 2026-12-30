//! ACPI tables for x86 guests whose goldfish devices are ACPI platform devices: the goldfish pipe
//! binds to `GFSH0003` and nothing else on x86 (its module's aliases are that and a device-tree
//! compatible), the battery to `GFSH0001`.
//!
//! Only the AML these tables and the board's own (`x86/acpi.rs`) need is encoded here (ACPI 6.5, chapter 20).

/// `GFSH0003` for a board whose pipe sits at a fixed address: `len` bytes of registers at `base`,
/// and global system interrupt `gsi` (level, active high, exclusive).
pub fn fixed_goldfish_pipe_ssdt(base: u32, len: u32, gsi: u32) -> Vec<u8> {
    fixed_ssdt(*b"GFSHPIPE", "GFPP", "GFSH0003", base, len, gsi)
}

/// `GFSH0001`, the goldfish battery (stock's DSDT calls it `GFBY`), at a fixed address, as
/// [`fixed_goldfish_pipe_ssdt`].
pub fn fixed_goldfish_battery_ssdt(base: u32, len: u32, gsi: u32) -> Vec<u8> {
    fixed_ssdt(*b"GFSHBATT", "GFBY", "GFSH0001", base, len, gsi)
}

fn fixed_ssdt(table_id: [u8; 8], device_name: &str, hid: &str, base: u32, len: u32, gsi: u32) -> Vec<u8> {
    // Memory32Fixed(ReadWrite, base, len), Interrupt(Consumer, Level, ActiveHigh, Exclusive)
    // {gsi}, end tag.
    let mut rbuf = vec![0x86, 0x09, 0x00, 0x01];
    rbuf.extend(base.to_le_bytes());
    rbuf.extend(len.to_le_bytes());
    rbuf.extend([0x89, 0x06, 0x00, 0x01, 0x01]);
    rbuf.extend(gsi.to_le_bytes());
    rbuf.extend([0x79, 0x00]);
    let mut device = name_seg(device_name);
    device.extend(name("_HID", string(hid)));
    device.extend(name("_UID", vec![ZERO]));
    device.extend(name("_CRS", buffer(&rbuf)));
    let mut scope = vec![ROOT];
    scope.extend(name_seg("_SB_"));
    scope.extend([EXT, DEVICE]);
    scope.extend(pkg(device));
    let mut body = vec![SCOPE];
    body.extend(pkg(scope));
    table(*b"SSDT", 2, table_id, &body)
}

pub(crate) const ZERO: u8 = 0x00;
pub(crate) const BYTE_PREFIX: u8 = 0x0a;
const DWORD_PREFIX: u8 = 0x0c;
const STRING_PREFIX: u8 = 0x0d;
pub(crate) const SCOPE: u8 = 0x10;
const BUFFER: u8 = 0x11;
pub(crate) const NAME: u8 = 0x08;
pub(crate) const ROOT: u8 = 0x5c;
pub(crate) const EXT: u8 = 0x5b;
pub(crate) const DEVICE: u8 = 0x82;

/// A 4-character name segment, padded with `_`.
pub(crate) fn name_seg(s: &str) -> Vec<u8> {
    let mut b: Vec<u8> = s.bytes().take(4).collect();
    b.resize(4, b'_');
    b
}

/// `PkgLength` then `body`: the length counts itself (one to four bytes) and the body.
pub(crate) fn pkg(body: Vec<u8>) -> Vec<u8> {
    let n = body.len();
    let mut out = if n + 1 < 0x40 {
        vec![(n + 1) as u8]
    } else if n + 2 < 0x1000 {
        let t = n + 2;
        vec![0x40 | (t & 0xf) as u8, (t >> 4) as u8]
    } else if n + 3 < 0x10_0000 {
        let t = n + 3;
        vec![0x80 | (t & 0xf) as u8, (t >> 4) as u8, (t >> 12) as u8]
    } else {
        let t = n + 4;
        vec![0xc0 | (t & 0xf) as u8, (t >> 4) as u8, (t >> 12) as u8, (t >> 20) as u8]
    };
    out.extend(body);
    out
}

pub(crate) fn byte(v: u8) -> Vec<u8> {
    vec![BYTE_PREFIX, v]
}

pub(crate) fn dword(v: u32) -> Vec<u8> {
    let mut b = vec![DWORD_PREFIX];
    b.extend_from_slice(&v.to_le_bytes());
    b
}

pub(crate) fn string(s: &str) -> Vec<u8> {
    let mut b = vec![STRING_PREFIX];
    b.extend_from_slice(s.as_bytes());
    b.push(0);
    b
}

pub(crate) fn buffer(data: &[u8]) -> Vec<u8> {
    let mut body = byte(data.len() as u8);
    body.extend_from_slice(data);
    let mut b = vec![BUFFER];
    b.extend(pkg(body));
    b
}

pub(crate) fn name(n: &str, value: Vec<u8>) -> Vec<u8> {
    let mut b = vec![NAME];
    b.extend(name_seg(n));
    b.extend(value);
    b
}

/// A system description table: the 36-byte header (OEM "SIMEE", creator "SIME") and `body`, with
/// its length and checksum (all bytes sum to zero).
pub(crate) fn table(signature: [u8; 4], revision: u8, oem_table: [u8; 8], body: &[u8]) -> Vec<u8> {
    let len = 36 + body.len();
    let mut t = Vec::with_capacity(len);
    t.extend_from_slice(&signature);
    t.extend_from_slice(&(len as u32).to_le_bytes());
    t.push(revision);
    t.push(0); // checksum, below
    t.extend_from_slice(b"SIMEE ");
    t.extend_from_slice(&oem_table);
    t.extend_from_slice(&1u32.to_le_bytes());
    t.extend_from_slice(b"SIME");
    t.extend_from_slice(&1u32.to_le_bytes());
    t.extend_from_slice(body);
    t[9] = 0u8.wrapping_sub(t.iter().fold(0u8, |a, &b| a.wrapping_add(b)));
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decodes a `PkgLength` at the start of `b`: (value, bytes it takes).
    fn pkg_len(b: &[u8]) -> (usize, usize) {
        let extra = (b[0] >> 6) as usize;
        if extra == 0 {
            return ((b[0] & 0x3f) as usize, 1);
        }
        let mut v = (b[0] & 0x0f) as usize;
        for (i, &x) in b[1..=extra].iter().enumerate() {
            v |= (x as usize) << (4 + 8 * i);
        }
        (v, extra + 1)
    }

    #[test]
    fn package_lengths_count_themselves() {
        for n in [0usize, 1, 61, 62, 63, 200, 4093, 4094, 70_000] {
            let p = pkg(vec![0xaa; n]);
            let (v, w) = pkg_len(&p);
            assert_eq!((v, p.len()), (p.len(), w + n), "body of {n}");
        }
    }

    #[test]
    fn the_fixed_pipe_table_names_its_registers_and_interrupt() {
        let t = fixed_goldfish_pipe_ssdt(0xfed8_0000, 0x2000, 20);
        assert_eq!(u32::from_le_bytes(t[4..8].try_into().unwrap_or_default()) as usize, t.len());
        assert_eq!(t.iter().fold(0u8, |a, &b| a.wrapping_add(b)), 0, "checksum");
        let (len, w) = pkg_len(&t[37..]);
        assert_eq!((t[36], 37 + len), (SCOPE, t.len()));
        // Device (GFPP) is the rest of the scope.
        let dev = 37 + w + 5;
        assert_eq!(t[dev..dev + 2], [EXT, DEVICE]);
        assert_eq!(dev + 2 + pkg_len(&t[dev + 2..]).0, t.len());
        let crs = [
            &[0x86, 0x09, 0x00, 0x01, 0x00, 0x00, 0xd8, 0xfe, 0x00, 0x20, 0x00, 0x00][..],
            &[0x89, 0x06, 0x00, 0x01, 0x01, 20, 0, 0, 0, 0x79, 0x00],
        ]
        .concat();
        assert!(t.ends_with(&crs), "{t:02x?}");
        assert_eq!((&t[..4], &t[37 + w..dev]), (&b"SSDT"[..], &b"\\_SB_"[..]));
        assert!(t.windows(9).any(|x| x == b"GFSH0003\0"));
        let battery = fixed_goldfish_battery_ssdt(0xfed8_2000, 0x1000, 21);
        assert_eq!(battery.iter().fold(0u8, |a, &b| a.wrapping_add(b)), 0, "checksum");
        assert!(battery.windows(9).any(|x| x == b"GFSH0001\0"));
        assert!(battery.ends_with(&[0x89, 0x06, 0x00, 0x01, 0x01, 21, 0, 0, 0, 0x79, 0x00]));
    }

    /// Writes the table for a disassembler: `EMU_ACPI_DUMP=<path> cargo test -p simee-emu-vmm dump_for_iasl -- --ignored`.
    #[test]
    #[ignore = "writes a file"]
    fn dump_for_iasl() {
        if let Some(path) = std::env::var_os("EMU_ACPI_DUMP") {
            std::fs::write(path, fixed_goldfish_pipe_ssdt(0xfed8_0000, 0x2000, 20)).expect("write");
        }
    }
}
