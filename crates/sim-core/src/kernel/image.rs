//! The arm64 `Image` header, the GNU build id note and the version banner.
//!
//! The header is 64 bytes ([booting.rst](https://docs.kernel.org/arch/arm64/booting.html)): the
//! `text_offset`, `image_size` and flags at 8, 16 and 24, and the magic `ARM\x64` at 56. The
//! build id is the `NT_GNU_BUILD_ID` note the linker puts in the image; two AVDs on one kernel
//! share it.

use super::{find_bytes, hex, u32_at, u64_at};

/// `ARM\x64`, little-endian at offset 56.
const MAGIC: u32 = 0x644d_5241;

/// A parsed arm64 `Image` header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    /// Where the image wants to sit, from the start of a 2 MiB aligned RAM base.
    pub text_offset: u64,
    /// The image's size in memory (zero in some old kernels).
    pub image_size: u64,
    pub flags: u64,
}

impl Header {
    pub fn parse(image: &[u8]) -> Result<Header, String> {
        if image.len() < 64 {
            return Err(format!("image is {} bytes, shorter than an arm64 Image header", image.len()));
        }
        if u32_at(image, 56) != Some(MAGIC) {
            return Err("not an arm64 Image (no ARM\\x64 magic at offset 56)".into());
        }
        Ok(Header {
            text_offset: u64_at(image, 8).unwrap_or(0),
            image_size: u64_at(image, 16).unwrap_or(0),
            flags: u64_at(image, 24).unwrap_or(0),
        })
    }

    pub fn big_endian(&self) -> bool {
        self.flags & 1 != 0
    }

    /// The kernel's page size in bytes, when the flags say (bits 1-2: 1 is 4K, 2 is 16K, 3 is 64K).
    pub fn page_size(&self) -> Option<u64> {
        match (self.flags >> 1) & 3 {
            1 => Some(4096),
            2 => Some(16384),
            3 => Some(65536),
            _ => None,
        }
    }
}

/// The GNU build id, as bytes.
pub fn build_id(image: &[u8]) -> Option<Vec<u8>> {
    let mut from = 12;
    while let Some(at) = find_bytes(image, b"GNU\0", from) {
        from = at + 1;
        // A note is namesz, descsz, type, then the name ("GNU\0") and the descriptor.
        let (Some(name), Some(desc), Some(kind)) =
            (u32_at(image, at.wrapping_sub(12)), u32_at(image, at.wrapping_sub(8)), u32_at(image, at.wrapping_sub(4)))
        else {
            continue;
        };
        if at >= 12
            && name == 4
            && kind == 3
            && (8..=64).contains(&desc)
            && let Some(id) = image.get(at + 4..at + 4 + desc as usize)
        {
            return Some(id.to_vec());
        }
    }
    None
}

pub fn build_id_hex(image: &[u8]) -> Option<String> {
    build_id(image).map(|id| hex(&id))
}

/// The `Linux version 6.6.66-android15-8-... (...) #1 SMP ...` banner, one line.
pub fn version(image: &[u8]) -> Option<String> {
    const PREFIX: &[u8] = b"Linux version ";
    let mut from = 0;
    while let Some(at) = find_bytes(image, PREFIX, from) {
        from = at + 1;
        // The banner, not a format string such as "Linux version %s": a digit follows.
        if !image.get(at + PREFIX.len()).is_some_and(u8::is_ascii_digit) {
            continue;
        }
        let end = image[at..].iter().position(|&b| b == 0 || b == b'\n').map_or(image.len(), |n| at + n);
        return Some(String::from_utf8_lossy(&image[at..end]).into_owned());
    }
    None
}

/// The bare release (`6.6.66-android15-8`) out of [`version`].
pub fn release(image: &[u8]) -> Option<String> {
    version(image)?.split_whitespace().nth(2).map(str::to_owned)
}

#[cfg(test)]
pub(crate) mod testing {
    /// A 64-byte header with the given fields.
    pub fn header(text_offset: u64, image_size: u64, flags: u64) -> Vec<u8> {
        let mut h = vec![0u8; 64];
        h[8..16].copy_from_slice(&text_offset.to_le_bytes());
        h[16..24].copy_from_slice(&image_size.to_le_bytes());
        h[24..32].copy_from_slice(&flags.to_le_bytes());
        h[56..60].copy_from_slice(b"ARMd");
        h
    }

    /// A GNU build id note.
    pub fn note(id: &[u8]) -> Vec<u8> {
        let mut n = Vec::new();
        n.extend(4u32.to_le_bytes());
        n.extend((id.len() as u32).to_le_bytes());
        n.extend(3u32.to_le_bytes());
        n.extend(b"GNU\0");
        n.extend(id);
        n
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::testing::*;
    use super::*;

    #[test]
    fn header_fields_and_page_size() {
        let h = Header::parse(&header(0x80000, 0x1234, 0b0100)).unwrap();
        assert_eq!((h.text_offset, h.image_size), (0x80000, 0x1234));
        assert_eq!(h.page_size(), Some(16384));
        assert!(!h.big_endian());
        assert_eq!(Header::parse(&header(0, 0, 0)).unwrap().page_size(), None);
        assert_eq!(Header::parse(&header(0, 0, 0b0111)).unwrap().page_size(), Some(65536));
        assert!(Header::parse(&header(0, 0, 1)).unwrap().big_endian());
    }

    #[test]
    fn header_refuses_foreign_and_short_files() {
        assert!(Header::parse(&[0; 63]).unwrap_err().contains("shorter"));
        assert!(Header::parse(&[0; 64]).unwrap_err().contains("magic"));
    }

    #[test]
    fn build_id_is_the_gnu_note() {
        let mut img = header(0, 0, 0);
        img.extend(b"GNU\0not a note before this");
        img.extend(vec![0; 8]);
        img.extend(note(&[0xde, 0xad, 0xbe, 0xef, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]));
        assert_eq!(build_id_hex(&img).unwrap(), "deadbeef0102030405060708090a0b0c0d0e0f10");
    }

    #[test]
    fn build_id_missing_or_cut_is_none() {
        assert_eq!(build_id(&header(0, 0, 0)), None);
        let mut cut = header(0, 0, 0);
        cut.extend(&note(&[7; 20])[..30]);
        assert_eq!(build_id(&cut), None);
    }

    #[test]
    fn version_skips_format_strings() {
        let mut img = header(0, 0, 0);
        img.extend(b"\0Linux version %s\0Linux version 6.6.66-android15-8-g1 (x@y) #1 SMP\nrest\0");
        assert_eq!(version(&img).unwrap(), "Linux version 6.6.66-android15-8-g1 (x@y) #1 SMP");
        assert_eq!(release(&img).unwrap(), "6.6.66-android15-8-g1");
        assert_eq!(version(&header(0, 0, 0)), None);
    }
}
