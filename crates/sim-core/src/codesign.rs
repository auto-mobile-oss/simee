//! A Mach-O executable's code signature, read in process (#2443): the signing identifier, the
//! team, the cdhash `codesign -dvvv` prints (`CDHash=`), whether the signature is ad hoc, and the
//! entitlements. A simulator build carries its entitlements in a `__TEXT,__entitlements` section
//! (its ad hoc signature holds few or none), so the section is read first and the signature's
//! entitlements blob second.
//!
//! A thin 64-bit Mach-O or a universal one (its arm64 slice, else its first) is read; every
//! offset and length is checked against the bytes given, so a damaged file is `None`, never a
//! panic.

use sha2::Digest as _;

const MH_MAGIC_64: u32 = 0xfeed_facf;
const FAT_MAGIC: u32 = 0xcafe_babe;
const CPU_ARM64: u32 = 0x0100_000c;
const LC_SEGMENT_64: u32 = 0x19;
const LC_CODE_SIGNATURE: u32 = 0x1d;
const SUPERBLOB: u32 = 0xfade_0cc0;
const CODE_DIRECTORY: u32 = 0xfade_0c02;
const ENTITLEMENTS: u32 = 0xfade_7171;
const CMS: u32 = 0xfade_0b01;
/// The CodeDirectory's flag for an ad hoc signature.
const CS_ADHOC: u32 = 0x2;
const SHA256: u8 = 2;

/// What an executable's signature says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Signature {
    /// The signing identifier (usually the bundle id).
    pub identifier: Option<String>,
    /// The team identifier; `None` for an ad hoc or a platform signature.
    pub team_id: Option<String>,
    /// The SHA-256 CodeDirectory's hash, first 20 bytes in hex: `codesign`'s `CDHash`.
    pub cdhash: Option<String>,
    /// Whether the signature is ad hoc (no certificate), as a simulator build's is.
    pub adhoc: bool,
    /// Whether a CMS signature (a certificate chain) is present.
    pub has_certificate: bool,
    /// The entitlements' XML property list, if the executable carries one.
    pub entitlements_xml: Option<String>,
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn le64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

fn c_string(b: &[u8], at: usize) -> Option<String> {
    let rest = b.get(at..)?;
    let end = rest.iter().position(|&c| c == 0)?;
    String::from_utf8(rest[..end].to_vec()).ok()
}

/// The thin 64-bit image inside `file`: the file itself, or a universal file's arm64 slice (its
/// first slice when it has none).
fn thin(file: &[u8]) -> Option<&[u8]> {
    if le32(file, 0)? == MH_MAGIC_64 {
        return Some(file);
    }
    if be32(file, 0)? != FAT_MAGIC {
        return None;
    }
    let n = be32(file, 4)? as usize;
    let slices: Vec<(u32, usize, usize)> = (0..n.min(64))
        .filter_map(|i| {
            let at = 8 + i * 20;
            Some((be32(file, at)?, be32(file, at + 8)? as usize, be32(file, at + 12)? as usize))
        })
        .collect();
    let (_, off, size) = slices.iter().find(|s| s.0 == CPU_ARM64).or(slices.first())?;
    file.get(*off..off.checked_add(*size)?).filter(|s| le32(s, 0) == Some(MH_MAGIC_64))
}

/// Reads `file`'s signature and entitlements; `None` when it isn't a 64-bit Mach-O.
pub fn read(file: &[u8]) -> Option<Signature> {
    let image = thin(file)?;
    let ncmds = le32(image, 16)? as usize;
    let mut at = 32usize;
    let mut sig = Signature::default();
    let mut section_entitlements = None;
    for _ in 0..ncmds.min(4096) {
        let (cmd, size) = (le32(image, at)?, le32(image, at + 4)? as usize);
        if size < 8 {
            break;
        }
        match cmd {
            LC_CODE_SIGNATURE => {
                let (off, len) = (le32(image, at + 8)? as usize, le32(image, at + 12)? as usize);
                if let Some(blob) = image.get(off..off.saturating_add(len)) {
                    read_superblob(blob, &mut sig);
                }
            }
            LC_SEGMENT_64 if image.get(at + 8..at + 24).is_some_and(|n| n.starts_with(b"__TEXT\0")) => {
                let nsects = le32(image, at + 64)? as usize;
                for i in 0..nsects.min(256) {
                    let s = at + 72 + i * 80;
                    if image.get(s..s + 16).is_some_and(|n| n.starts_with(b"__entitlements\0")) {
                        let (size, off) = (le64(image, s + 40)? as usize, le32(image, s + 48)? as usize);
                        section_entitlements = image.get(off..off.saturating_add(size)).and_then(xml);
                    }
                }
            }
            _ => {}
        }
        at = at.checked_add(size)?;
    }
    if section_entitlements.is_some() {
        sig.entitlements_xml = section_entitlements;
    }
    Some(sig)
}

/// The property list in `bytes`, trailing NULs dropped.
fn xml(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?.trim_end_matches('\0').trim();
    text.contains("<plist").then(|| text.to_owned())
}

/// The embedded signature's blobs.
fn read_superblob(blob: &[u8], sig: &mut Signature) {
    if be32(blob, 0) != Some(SUPERBLOB) {
        return;
    }
    let count = be32(blob, 8).unwrap_or(0) as usize;
    let mut best_cd: Option<(u8, &[u8])> = None;
    for i in 0..count.min(64) {
        let Some(off) = be32(blob, 12 + i * 8 + 4).map(|o| o as usize) else { break };
        let (Some(magic), Some(len)) = (be32(blob, off), off.checked_add(4).and_then(|at| be32(blob, at))) else { continue };
        let Some(inner) = blob.get(off..off.saturating_add(len as usize)) else { continue };
        match magic {
            CODE_DIRECTORY => {
                let hash_type = inner.get(37).copied().unwrap_or(0);
                // The primary directory first; a SHA-256 one wins over a SHA-1 one.
                if best_cd.is_none_or(|(t, _)| t != SHA256 && hash_type == SHA256) {
                    best_cd = Some((hash_type, inner));
                }
            }
            ENTITLEMENTS => sig.entitlements_xml = inner.get(8..).and_then(xml),
            CMS => sig.has_certificate = inner.len() > 8,
            _ => {}
        }
    }
    let Some((hash_type, cd)) = best_cd else { return };
    let version = be32(cd, 8).unwrap_or(0);
    sig.adhoc = be32(cd, 12).is_some_and(|f| f & CS_ADHOC != 0);
    sig.identifier = be32(cd, 20).and_then(|o| c_string(cd, o as usize));
    if version >= 0x20200 {
        sig.team_id = be32(cd, 48).filter(|&o| o != 0).and_then(|o| c_string(cd, o as usize));
    }
    if hash_type == SHA256 {
        sig.cdhash = Some(crate::cert::hex(&sha2::Sha256::digest(cd)[..20]));
    }
}

/// Builders of small Mach-O files for tests.
pub mod testing {
    use super::*;

    /// A CodeDirectory blob (version 0x20400) for `identifier` and `team`, with `flags`.
    pub fn code_directory(identifier: &str, team: Option<&str>, flags: u32) -> Vec<u8> {
        let header = 88usize;
        let ident_off = header;
        let team_off = ident_off + identifier.len() + 1;
        let len = team_off + team.map_or(0, |t| t.len() + 1);
        let mut cd = vec![0u8; header];
        cd[0..4].copy_from_slice(&CODE_DIRECTORY.to_be_bytes());
        cd[4..8].copy_from_slice(&(len as u32).to_be_bytes());
        cd[8..12].copy_from_slice(&0x20400u32.to_be_bytes());
        cd[12..16].copy_from_slice(&flags.to_be_bytes());
        cd[20..24].copy_from_slice(&(ident_off as u32).to_be_bytes());
        cd[36] = 32;
        cd[37] = SHA256;
        if team.is_some() {
            cd[48..52].copy_from_slice(&(team_off as u32).to_be_bytes());
        }
        cd.extend_from_slice(identifier.as_bytes());
        cd.push(0);
        if let Some(t) = team {
            cd.extend_from_slice(t.as_bytes());
            cd.push(0);
        }
        cd
    }

    /// A superblob of `(slot, blob)`s.
    pub fn superblob(blobs: &[(u32, Vec<u8>)]) -> Vec<u8> {
        let mut index = Vec::new();
        let mut body = Vec::new();
        let start = 12 + blobs.len() * 8;
        for (slot, blob) in blobs {
            index.extend_from_slice(&slot.to_be_bytes());
            index.extend_from_slice(&((start + body.len()) as u32).to_be_bytes());
            body.extend_from_slice(blob);
        }
        let len = start + body.len();
        [SUPERBLOB.to_be_bytes().to_vec(), (len as u32).to_be_bytes().to_vec(), (blobs.len() as u32).to_be_bytes().to_vec(), index, body]
            .concat()
    }

    /// An entitlements blob holding `xml`.
    pub fn entitlements(xml: &str) -> Vec<u8> {
        [ENTITLEMENTS.to_be_bytes().to_vec(), ((xml.len() + 8) as u32).to_be_bytes().to_vec(), xml.as_bytes().to_vec()].concat()
    }

    /// A CMS blob of `n` bytes of content (0: the empty one an ad hoc signature carries).
    pub fn cms(n: usize) -> Vec<u8> {
        [CMS.to_be_bytes().to_vec(), ((n + 8) as u32).to_be_bytes().to_vec(), vec![7; n]].concat()
    }

    /// A thin arm64 Mach-O with `signature` (a superblob) and, if given, an `__entitlements`
    /// section holding `section`.
    pub fn macho(signature: &[u8], section: Option<&str>) -> Vec<u8> {
        let seg_size = 72 + 80;
        let sig_cmd = 16;
        let cmds = if section.is_some() { seg_size + sig_cmd } else { sig_cmd };
        let data = 32 + cmds;
        let mut out = vec![0u8; 32];
        out[0..4].copy_from_slice(&MH_MAGIC_64.to_le_bytes());
        out[4..8].copy_from_slice(&CPU_ARM64.to_le_bytes());
        out[16..20].copy_from_slice(&(if section.is_some() { 2u32 } else { 1 }).to_le_bytes());
        out[20..24].copy_from_slice(&(cmds as u32).to_le_bytes());
        let section_bytes = section.map(|s| [s.as_bytes(), &[0, 0]].concat()).unwrap_or_default();
        if section.is_some() {
            let mut seg = vec![0u8; seg_size];
            seg[0..4].copy_from_slice(&LC_SEGMENT_64.to_le_bytes());
            seg[4..8].copy_from_slice(&(seg_size as u32).to_le_bytes());
            seg[8..14].copy_from_slice(b"__TEXT");
            seg[64..68].copy_from_slice(&1u32.to_le_bytes());
            seg[72..86].copy_from_slice(b"__entitlements");
            seg[88..94].copy_from_slice(b"__TEXT");
            seg[112..120].copy_from_slice(&(section_bytes.len() as u64).to_le_bytes());
            seg[120..124].copy_from_slice(&(data as u32).to_le_bytes());
            out.extend_from_slice(&seg);
        }
        let sig_off = data + section_bytes.len();
        let mut cmd = vec![0u8; sig_cmd];
        cmd[0..4].copy_from_slice(&LC_CODE_SIGNATURE.to_le_bytes());
        cmd[4..8].copy_from_slice(&(sig_cmd as u32).to_le_bytes());
        cmd[8..12].copy_from_slice(&(sig_off as u32).to_le_bytes());
        cmd[12..16].copy_from_slice(&(signature.len() as u32).to_le_bytes());
        out.extend_from_slice(&cmd);
        out.extend_from_slice(&section_bytes);
        out.extend_from_slice(signature);
        out
    }

    /// `thin` wrapped in a universal file, behind an x86_64 slice that isn't a Mach-O.
    pub fn universal(thin: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 48];
        out[0..4].copy_from_slice(&FAT_MAGIC.to_be_bytes());
        out[4..8].copy_from_slice(&2u32.to_be_bytes());
        out[8..12].copy_from_slice(&0x0100_0007u32.to_be_bytes());
        out[16..20].copy_from_slice(&48u32.to_be_bytes());
        out[20..24].copy_from_slice(&4u32.to_be_bytes());
        out[28..32].copy_from_slice(&CPU_ARM64.to_be_bytes());
        out[36..40].copy_from_slice(&52u32.to_be_bytes());
        out[40..44].copy_from_slice(&(thin.len() as u32).to_be_bytes());
        out.extend_from_slice(b"junk");
        out.extend_from_slice(thin);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    const ENT: &str = r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>get-task-allow</key><true/></dict></plist>"#;

    #[test]
    fn a_team_signature_with_its_cdhash_identifier_and_entitlements() {
        let cd = code_directory("com.example.demo", Some("ABCDE12345"), 0);
        let file = macho(&superblob(&[(0, cd.clone()), (5, entitlements(ENT)), (0x10000, cms(40))]), None);
        let sig = read(&file).expect("mach-o");
        assert_eq!(sig.identifier.as_deref(), Some("com.example.demo"));
        assert_eq!(sig.team_id.as_deref(), Some("ABCDE12345"));
        assert_eq!(sig.cdhash, Some(crate::cert::hex(&sha2::Sha256::digest(&cd)[..20])));
        assert_eq!(sig.cdhash.as_ref().map(String::len), Some(40));
        assert!(!sig.adhoc && sig.has_certificate);
        assert_eq!(sig.entitlements_xml.as_deref(), Some(ENT));
        assert_eq!(read(&universal(&file)), Some(sig), "a universal file's arm64 slice");
    }

    #[test]
    fn a_simulator_build_ad_hoc_with_its_entitlements_in_a_section() {
        let cd = code_directory("Demo", None, CS_ADHOC);
        let file = macho(&superblob(&[(0, cd), (5, entitlements("<plist><dict/></plist>")), (0x10000, cms(0))]), Some(ENT));
        let sig = read(&file).expect("mach-o");
        assert!(sig.adhoc && !sig.has_certificate);
        assert_eq!(sig.team_id, None);
        assert_eq!(sig.entitlements_xml.as_deref(), Some(ENT), "the section wins over the signature's");
    }

    #[test]
    fn a_blob_offset_near_the_top_of_the_range_is_skipped() {
        let mut sig = Signature::default();
        let mut blob = superblob(&[(0, code_directory("x", None, 0))]);
        // Point the one index entry at usize-range's top: `off + 4` must not overflow.
        blob[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
        read_superblob(&blob, &mut sig);
        assert_eq!(sig, Signature::default());
    }

    #[test]
    fn not_a_mach_o_or_cut_short_is_never_a_panic() {
        assert_eq!(read(b"#!/bin/sh\n"), None);
        assert_eq!(read(&[]), None);
        let file = macho(&superblob(&[(0, code_directory("x", Some("T"), 0))]), Some(ENT));
        for cut in 0..file.len() {
            let _ = read(&file[..cut]);
        }
        let unsigned = macho(&[], None);
        assert_eq!(read(&unsigned), Some(Signature::default()));
    }
}
