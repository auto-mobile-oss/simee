//! An APK's signing block (APK Signature Scheme v2 and v3), read from the few ranges of the file
//! a caller fetches, so an `app_info` reads tens of kilobytes of a large APK, not all of it
//! (#2443). The block sits just before the ZIP central directory, whose offset the end of central
//! directory record at the file's tail gives: [`central_directory_offset`] reads that tail,
//! [`block_len`] the 24-byte footer before the directory, and [`signers`] the block itself, whose
//! signers' certificates are answered as SHA-256 digests of their DER, as `apksigner` prints them.
//!
//! Every length is checked against the bytes given, so a damaged or hostile file is `None` or an
//! empty answer, never a panic.

use sha2::Digest as _;

/// The bytes a caller reads from the end of the APK to find the end of central directory record:
/// the record (22 bytes) and the longest comment it may carry.
pub const TAIL_LEN: u64 = 22 + 0xffff;

/// The footer before the central directory: the block's size and its magic.
pub const FOOTER_LEN: u64 = 24;

/// The largest signing block read: a block names its own size, so a hostile one can't ask for more.
pub const MAX_BLOCK: u64 = 16 << 20;

const EOCD_MAGIC: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
const BLOCK_MAGIC: &[u8; 16] = b"APK Sig Block 42";
const V2_ID: u32 = 0x7109_871a;
const V3_ID: u32 = 0xf053_68c0;
const V31_ID: u32 = 0x1b93_ad61;

/// The central directory's offset in the file, from `tail` (the file's last [`TAIL_LEN`] bytes,
/// or all of a shorter file): the last end of central directory record whose comment runs exactly
/// to the end. `None` when `tail` has none (not a ZIP) or the directory is ZIP64's.
pub fn central_directory_offset(tail: &[u8]) -> Option<u64> {
    let last = tail.len().checked_sub(22)?;
    (0..=last).rev().find_map(|at| {
        let rec = &tail[at..];
        if rec[..4] != EOCD_MAGIC {
            return None;
        }
        let comment = usize::from(u16::from_le_bytes([rec[20], rec[21]]));
        if at + 22 + comment != tail.len() {
            return None;
        }
        let offset = u32::from_le_bytes(rec[16..20].try_into().ok()?);
        (offset != u32::MAX).then_some(u64::from(offset))
    })
}

/// The whole signing block's length (its leading size field included), from the [`FOOTER_LEN`]
/// bytes before the central directory: `None` when they aren't a signing block's footer (an APK
/// signed with v1 alone has none) or the block is larger than [`MAX_BLOCK`].
pub fn block_len(footer: &[u8]) -> Option<u64> {
    if footer.len() != FOOTER_LEN as usize || &footer[8..] != BLOCK_MAGIC {
        return None;
    }
    let size = u64::from_le_bytes(footer[..8].try_into().ok()?);
    let whole = size.checked_add(8)?;
    (size >= FOOTER_LEN && whole <= MAX_BLOCK).then_some(whole)
}

/// Who signed the APK: the newest scheme the block carries and its signers' certificates.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Signing {
    /// `v3.1`, `v3` or `v2`: the scheme the certificates come from. `None`: no v2 or v3 signers.
    pub scheme: Option<&'static str>,
    /// Each signer's certificates, as SHA-256 of their DER (lowercase hex), signer by signer.
    pub certificates: Vec<String>,
}

/// The signers in `block` (the whole block [`block_len`] measured, from its leading size).
pub fn signers(block: &[u8]) -> Signing {
    let Some(pairs) = block.get(8..block.len().saturating_sub(FOOTER_LEN as usize)) else { return Signing::default() };
    let mut found: Vec<(u32, &[u8])> = Vec::new();
    let mut rest = pairs;
    while rest.len() >= 8 {
        let Ok(len) = usize::try_from(u64::from_le_bytes(rest[..8].try_into().unwrap_or_default())) else { break };
        let Some(pair) = rest.get(8..8usize.saturating_add(len)).filter(|p| p.len() >= 4) else { break };
        found.push((u32::from_le_bytes(pair[..4].try_into().unwrap_or_default()), &pair[4..]));
        rest = &rest[8 + len..];
    }
    for (id, scheme) in [(V31_ID, "v3.1"), (V3_ID, "v3"), (V2_ID, "v2")] {
        if let Some((_, value)) = found.iter().find(|(i, _)| *i == id) {
            let certificates = certificates(value);
            if !certificates.is_empty() {
                return Signing { scheme: Some(scheme), certificates };
            }
        }
    }
    Signing::default()
}

/// A sequence of u32-length-prefixed items.
fn items(mut bytes: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    while bytes.len() >= 4 {
        let len = u32::from_le_bytes(bytes[..4].try_into().unwrap_or_default()) as usize;
        let Some(item) = bytes.get(4..4usize.saturating_add(len)) else { break };
        out.push(item);
        bytes = &bytes[4 + len..];
    }
    out
}

/// One length-prefixed field at the start of `bytes`.
fn first(bytes: &[u8]) -> Option<&[u8]> {
    items(bytes).into_iter().next()
}

/// The certificates of every signer in a v2 or v3 value: signers → signer → signed data →
/// (digests, certificates).
fn certificates(value: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let Some(signers) = first(value) else { return out };
    for signer in items(signers) {
        let Some(signed) = first(signer) else { continue };
        let Some(certs) = items(signed).get(1).copied() else { continue };
        for der in items(certs) {
            let digest = crate::cert::hex(&sha2::Sha256::digest(der));
            if !out.contains(&digest) {
                out.push(digest);
            }
        }
    }
    out
}

/// Builders of small APKs for tests (here and in the crates that read one through a fake adb).
pub mod testing {
    use super::*;

    fn prefixed(body: &[u8]) -> Vec<u8> {
        let mut out = (body.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(body);
        out
    }

    /// A v2 or v3 value with one signer holding `certs` (DER bytes, any content).
    pub fn scheme_value(certs: &[&[u8]]) -> Vec<u8> {
        let certs: Vec<u8> = certs.iter().flat_map(|c| prefixed(c)).collect();
        let signed = [prefixed(&[]), prefixed(&certs), prefixed(&[])].concat();
        let signer = [prefixed(&signed), prefixed(&[]), prefixed(b"key")].concat();
        prefixed(&prefixed(&signer))
    }

    /// A signing block of `(id, value)` pairs.
    pub fn block(pairs: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (id, value) in pairs {
            body.extend_from_slice(&((value.len() + 4) as u64).to_le_bytes());
            body.extend_from_slice(&id.to_le_bytes());
            body.extend_from_slice(value);
        }
        let size = (body.len() + FOOTER_LEN as usize) as u64;
        [size.to_le_bytes().to_vec(), body, size.to_le_bytes().to_vec(), BLOCK_MAGIC.to_vec()].concat()
    }

    /// An APK-shaped file: some entries, `block` (if any), a central directory and its end record.
    pub fn apk(block: Option<&[u8]>) -> Vec<u8> {
        let mut out = [b"PK\x03\x04".as_slice(), &[0; 40]].concat();
        out.extend_from_slice(block.unwrap_or_default());
        let cd = out.len() as u32;
        out.extend_from_slice(b"PK\x01\x02 central directory");
        let cd_size = out.len() as u32 - cd;
        out.extend_from_slice(&EOCD_MAGIC);
        out.extend_from_slice(&[0; 6]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    /// A v2-and-v3 signed APK whose one certificate is `cert`.
    pub fn signed_apk(cert: &[u8]) -> Vec<u8> {
        apk(Some(&block(&[(V2_ID, scheme_value(&[cert])), (V3_ID, scheme_value(&[cert])), (0x4272_7577, vec![0; 12])])))
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    /// The three reads a caller makes, from the whole file.
    fn read(file: &[u8]) -> Option<Signing> {
        let tail = &file[file.len().saturating_sub(TAIL_LEN as usize)..];
        let cd = central_directory_offset(tail)? as usize;
        let len = block_len(file.get(cd.checked_sub(FOOTER_LEN as usize)?..cd)?)? as usize;
        Some(signers(&file[cd - len..cd]))
    }

    #[test]
    fn a_v3_signers_certificate_is_its_ders_sha256() {
        let got = read(&signed_apk(b"cert-der")).expect("signed");
        assert_eq!(got.scheme, Some("v3"), "v3 wins over v2");
        assert_eq!(got.certificates, [crate::cert::hex(&sha2::Sha256::digest(b"cert-der"))]);
    }

    #[test]
    fn v3_1_is_reported_as_v3_1_and_v3_alone_as_v3() {
        let both = apk(Some(&block(&[(V3_ID, scheme_value(&[b"old"])), (V31_ID, scheme_value(&[b"new"]))])));
        let got = read(&both).expect("signed");
        assert_eq!(got.scheme, Some("v3.1"));
        assert_eq!(got.certificates, [crate::cert::hex(&sha2::Sha256::digest(b"new"))]);
        let only = apk(Some(&block(&[(V3_ID, scheme_value(&[b"old"]))])));
        assert_eq!(read(&only).expect("signed").scheme, Some("v3"));
    }

    #[test]
    fn v2_alone_and_several_certificates() {
        let file = apk(Some(&block(&[(V2_ID, scheme_value(&[b"a", b"b", b"a"]))])));
        let got = read(&file).expect("signed");
        assert_eq!(got.scheme, Some("v2"));
        assert_eq!(got.certificates.len(), 2, "a repeated certificate is listed once");
    }

    #[test]
    fn a_v1_only_apk_has_no_block() {
        let file = apk(None);
        let cd = central_directory_offset(&file).expect("zip") as usize;
        assert_eq!(block_len(&file[cd - 24..cd]), None);
    }

    #[test]
    fn the_end_record_with_a_comment_and_not_a_zip() {
        let mut file = apk(None);
        let n = file.len();
        file[n - 2..].copy_from_slice(&3u16.to_le_bytes());
        file.extend_from_slice(b"abc");
        assert!(central_directory_offset(&file).is_some(), "a comment runs to the end");
        file.push(b'x');
        assert_eq!(central_directory_offset(&file), None, "a comment that doesn't end the file isn't the record");
        assert_eq!(central_directory_offset(b"short"), None);
    }

    #[test]
    fn damaged_blocks_are_empty_never_a_panic() {
        assert_eq!(block_len(&[0; 3]), None);
        let mut footer = vec![0u8; 8];
        footer.extend_from_slice(BLOCK_MAGIC);
        footer[..8].copy_from_slice(&(MAX_BLOCK + 1).to_le_bytes());
        assert_eq!(block_len(&footer), None, "too large");
        footer[..8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(block_len(&footer), None, "overflow");
        let good = block(&[(V3_ID, scheme_value(&[b"c"]))]);
        for cut in 0..good.len() {
            let _ = signers(&good[..cut]);
        }
        let mut bad = good.clone();
        bad[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(signers(&bad), Signing::default());
    }
}
