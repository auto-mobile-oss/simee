//! An APK's signing block (APK Signature Scheme v2 and v3), read from the few ranges of the file
//! a caller fetches, so an `app_info` reads tens of kilobytes of a large APK, not all of it
//! (#2443). The block sits just before the ZIP central directory, whose offset the end of central
//! directory record at the file's tail gives: [`central_directory_offset`] reads that tail,
//! [`block_len`] the 24-byte footer before the directory, and [`signers`] the block itself, whose
//! signers' certificates are answered as SHA-256 digests of their DER, as `apksigner` prints them.
//!
//! An APK signed with v1 (JAR signing) alone has no block: its signature is the PKCS#7 file
//! `META-INF/*.RSA|DSA|EC`, read from the central directory ([`end_record`], [`signature_entries`]),
//! the entry's local header ([`data_offset`]) and its bytes ([`v1_signature`] inflates them), and
//! [`v1_signers`] answers the certificates the signatures name, as `apksigner` prints them.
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
    end_record(tail).map(|(offset, _)| offset)
}

/// The central directory's offset and size, from the same record [`central_directory_offset`] reads.
pub fn end_record(tail: &[u8]) -> Option<(u64, u64)> {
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
        let size = u32::from_le_bytes(rec[12..16].try_into().ok()?);
        (offset != u32::MAX && size != u32::MAX).then_some((u64::from(offset), u64::from(size)))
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
    let Some((scheme, certificates)) = signer_certificates(block) else { return Signing::default() };
    Signing { scheme: Some(scheme), certificates: certificates.iter().map(|der| sim_core::cert::hex(&sha2::Sha256::digest(der))).collect() }
}

/// The certificates behind [`signers`]' digests, as DER, and their scheme; `None` with no v2 or v3 signer.
pub fn signer_certificates(block: &[u8]) -> Option<(&'static str, Vec<&[u8]>)> {
    let pairs = block.get(8..block.len().saturating_sub(FOOTER_LEN as usize))?;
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
                return Some((scheme, certificates));
            }
        }
    }
    None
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
fn certificates(value: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let Some(signers) = first(value) else { return out };
    for signer in items(signers) {
        let Some(signed) = first(signer) else { continue };
        let Some(certs) = items(signed).get(1).copied() else { continue };
        for der in items(certs) {
            if !out.contains(&der) {
                out.push(der);
            }
        }
    }
    out
}

/// The largest central directory read: its size is the record's own word, so a hostile one can't ask for more.
pub const MAX_DIRECTORY: u64 = 16 << 20;

/// The largest signature file read (they are a few kilobytes), compressed or not.
pub const MAX_SIGNATURE: u64 = 1 << 20;

/// The most signature files read: an APK has one per signer.
pub const MAX_SIGNATURES: usize = 8;

/// The fixed part of a ZIP local file header.
pub const LOCAL_HEADER_LEN: u64 = 30;

/// A v1 signature file in the central directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Where its local header starts in the file.
    pub offset: u64,
    /// 0 stored, 8 deflated.
    pub method: u16,
    pub compressed: u64,
    pub size: u64,
}

/// One file as the central directory lists it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Listed<'a> {
    pub name: &'a [u8],
    pub entry: Entry,
    /// Neither encrypted nor ZIP64, so `entry` says where its bytes are.
    pub plain: bool,
}

/// The files in the central directory `cd`, in its order, up to the first record that isn't whole.
pub fn listed(cd: &[u8]) -> impl Iterator<Item = Listed<'_>> {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        let h = cd.get(at..at.checked_add(46)?).filter(|h| h[..4] == [0x50, 0x4b, 0x01, 0x02])?;
        let word = |i: usize| u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
        let half = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]);
        let name_len = usize::from(half(28));
        let name = cd.get(at + 46..at + 46 + name_len)?;
        at += 46 + name_len + usize::from(half(30)) + usize::from(half(32));
        let (compressed, size, offset) = (word(20), word(24), word(42));
        Some(Listed {
            name,
            entry: Entry { offset: u64::from(offset), method: half(10), compressed: u64::from(compressed), size: u64::from(size) },
            plain: h[8] & 1 == 0 && ![compressed, size, offset].contains(&u32::MAX),
        })
    })
}

/// The `META-INF/<name>.RSA|DSA|EC` files in the central directory `cd`, at most
/// [`MAX_SIGNATURES`], that [`v1_signature`] can read (stored or deflated, not encrypted, not
/// ZIP64, within [`MAX_SIGNATURE`]).
pub fn signature_entries(cd: &[u8]) -> Vec<Entry> {
    let signature = |name: &[u8]| {
        let name = String::from_utf8_lossy(name).to_ascii_uppercase();
        name.strip_prefix("META-INF/")
            .is_some_and(|f| !f.contains('/') && (f.ends_with(".RSA") || f.ends_with(".DSA") || f.ends_with(".EC")))
    };
    listed(cd)
        .filter(|l| l.plain && signature(l.name))
        .map(|l| l.entry)
        .filter(|e| matches!(e.method, 0 | 8) && e.compressed <= MAX_SIGNATURE && e.size <= MAX_SIGNATURE)
        .take(MAX_SIGNATURES)
        .collect()
}

/// Where `entry`'s bytes start in the file, from its local header (the first [`LOCAL_HEADER_LEN`]
/// bytes at [`Entry::offset`]), whose name and extra field lengths can differ from the directory's.
pub fn data_offset(entry: &Entry, local: &[u8]) -> Option<u64> {
    let h = local.get(..LOCAL_HEADER_LEN as usize).filter(|h| h[..4] == [0x50, 0x4b, 0x03, 0x04])?;
    let name = u64::from(u16::from_le_bytes([h[26], h[27]]));
    let extra = u64::from(u16::from_le_bytes([h[28], h[29]]));
    entry.offset.checked_add(LOCAL_HEADER_LEN + name + extra)
}

/// The signature file `entry` holds, from its `data` ([`Entry::compressed`] bytes at
/// [`data_offset`]), inflated when deflated. `None` when it doesn't inflate to `entry.size`.
pub fn v1_signature(entry: &Entry, data: &[u8]) -> Option<Vec<u8>> {
    if data.len() as u64 != entry.compressed {
        return None;
    }
    let out = match entry.method {
        0 => data.to_vec(),
        8 => inflate(data)?,
        _ => return None,
    };
    (out.len() as u64 == entry.size).then_some(out)
}

/// `data` inflated, at most [`MAX_SIGNATURE`] bytes. The wasm build has no inflate (nor a guest to read).
#[cfg(not(target_family = "wasm"))]
fn inflate(data: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let mut out = Vec::new();
    flate2::read::DeflateDecoder::new(data).take(MAX_SIGNATURE + 1).read_to_end(&mut out).ok()?;
    Some(out)
}

#[cfg(target_family = "wasm")]
fn inflate(_: &[u8]) -> Option<Vec<u8>> {
    None
}

/// The signers of a v1-signed APK, from its signature files ([`v1_signature`]'s answers): the
/// certificate each names as its signer (`apksigner`'s answer, not the chain bundled with it),
/// as SHA-256 of its DER.
pub fn v1_signers(files: &[Vec<u8>]) -> Signing {
    let mut certificates: Vec<String> = Vec::new();
    for der in files.iter().flat_map(|f| pkcs7_signers(f)) {
        let digest = sim_core::cert::hex(&sha2::Sha256::digest(der));
        if !certificates.contains(&digest) {
            certificates.push(digest);
        }
    }
    Signing { scheme: (!certificates.is_empty()).then_some("v1"), certificates }
}

/// The signer certificates (DER) of a PKCS#7 SignedData `data`: those a SignerInfo's issuer and
/// serial number name; with no match, every certificate in it.
fn pkcs7_signers(data: &[u8]) -> Vec<&[u8]> {
    use sim_core::cert::{element, elements};
    let signed = (|| {
        let (0x30, content_info, _, _) = element(data)? else { return None };
        let (0xa0, explicit, _, _) = *elements(content_info)?.get(1)? else { return None };
        let (0x30, signed, _, _) = element(explicit)? else { return None };
        elements(signed)
    })()
    .unwrap_or_default();
    let certs: Vec<&[u8]> = signed
        .iter()
        .find(|e| e.0 == 0xa0)
        .and_then(|e| elements(e.1))
        .map(|v| v.into_iter().filter(|e| e.0 == 0x30).map(|e| e.3).collect())
        .unwrap_or_default();
    // Each SignerInfo: version, issuerAndSerialNumber (issuer Name, serial), ...
    let wanted: Vec<(&[u8], &[u8])> = signed
        .last()
        .filter(|e| e.0 == 0x31)
        .and_then(|e| elements(e.1))
        .into_iter()
        .flatten()
        .filter_map(|info| {
            let parts = elements(info.1)?;
            let ias = elements(parts.get(1).filter(|p| p.0 == 0x30)?.1)?;
            Some((ias.first()?.3, ias.get(1)?.1))
        })
        .collect();
    let matched: Vec<&[u8]> = wanted
        .iter()
        .filter_map(|&(issuer, serial)| {
            certs.iter().copied().find(|c| issuer_and_serial(c).is_some_and(|(i, s)| i == issuer && s == serial))
        })
        .collect();
    if matched.is_empty() { certs } else { matched }
}

/// A certificate's issuer Name (whole) and serial number (contents).
fn issuer_and_serial(cert: &[u8]) -> Option<(&[u8], &[u8])> {
    use sim_core::cert::{element, elements};
    let (0x30, certificate, _, _) = element(cert)? else { return None };
    let (0x30, tbs, _, _) = element(certificate)? else { return None };
    let fields = elements(tbs)?;
    let at = usize::from(fields.first()?.0 == 0xa0);
    Some((fields.get(at + 2)?.3, fields.get(at)?.1))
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

    /// A DER SEQUENCE (or any element) of `tag` around `body`.
    pub fn der(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        match body.len() {
            n if n < 0x80 => out.push(n as u8),
            n if n < 0x100 => out.extend([0x81, n as u8]),
            n => out.extend([0x82, (n >> 8) as u8, n as u8]),
        }
        out.extend_from_slice(body);
        out
    }

    /// A minimal certificate: serial `serial` and issuer name `issuer`; nothing else is real.
    pub fn fake_cert(serial: u8, issuer: &str) -> Vec<u8> {
        let name = der(0x30, &der(0x31, &der(0x30, &[der(0x06, &[0x55, 0x04, 0x03]), der(0x0c, issuer.as_bytes())].concat())));
        let tbs = [der(0xa0, &der(0x02, &[2])), der(0x02, &[serial]), der(0x30, &[]), name].concat();
        der(0x30, &[der(0x30, &tbs), der(0x30, &[]), der(0x03, &[0])].concat())
    }

    /// A PKCS#7 SignedData bundling `certs`, signed by the one at `signer`.
    pub fn pkcs7(certs: &[Vec<u8>], signer: usize) -> Vec<u8> {
        let (issuer, serial) = issuer_and_serial(&certs[signer]).expect("cert");
        let info = der(0x30, &[der(0x02, &[1]), der(0x30, &[issuer, &der(0x02, serial)].concat())].concat());
        let signed = der(0x30, &[der(0x02, &[1]), der(0x31, &[]), der(0x30, &[]), der(0xa0, &certs.concat()), der(0x31, &info)].concat());
        der(0x30, &[der(0x06, &[0x2a, 0x86, 0x48]), der(0xa0, &signed)].concat())
    }

    /// An APK-shaped file with a real central directory holding `entries` (name, bytes, deflate),
    /// and no signing block: the shape of one signed with v1 alone.
    #[cfg(not(target_family = "wasm"))]
    pub fn zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        use std::io::Write as _;
        let mut out = Vec::new();
        let mut directory = Vec::new();
        for (name, data, deflate) in entries {
            let packed = if *deflate {
                let mut e = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(data).expect("deflate");
                e.finish().expect("deflate")
            } else {
                data.to_vec()
            };
            let method: u16 = if *deflate { 8 } else { 0 };
            let at = out.len() as u32;
            let mut crc = flate2::Crc::new();
            crc.update(data);
            // The checksum, and the sizes packed and not.
            let sizes = [crc.sum(), packed.len() as u32, data.len() as u32].map(u32::to_le_bytes).concat();
            out.extend_from_slice(&[0x50, 0x4b, 3, 4, 20, 0, 0, 0]);
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&[0; 4]);
            out.extend_from_slice(&sizes);
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&4u16.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&[0xfe, 0xca, 0, 0]);
            out.extend_from_slice(&packed);
            directory.extend_from_slice(&[0x50, 0x4b, 1, 2, 20, 0, 20, 0, 0, 0]);
            directory.extend_from_slice(&method.to_le_bytes());
            directory.extend_from_slice(&[0; 4]);
            directory.extend_from_slice(&sizes);
            directory.extend_from_slice(&(name.len() as u16).to_le_bytes());
            directory.extend_from_slice(&[0; 12]);
            directory.extend_from_slice(&at.to_le_bytes());
            directory.extend_from_slice(name.as_bytes());
        }
        let cd = out.len() as u32;
        out.extend_from_slice(&directory);
        out.extend_from_slice(&EOCD_MAGIC);
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes().repeat(2));
        out.extend_from_slice(&(directory.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    /// `zip` ([`zip`]'s) with a signing block before its central directory: one signer of `cert`, by the
    /// scheme whose block id is `scheme`.
    #[cfg(not(target_family = "wasm"))]
    pub fn signed(zip: &[u8], scheme: u32, cert: &[u8]) -> Vec<u8> {
        let at = zip.len() - 22 + 16;
        let cd = u32::from_le_bytes(zip[at..at + 4].try_into().expect("offset"));
        let block = block(&[(scheme, scheme_value(&[cert]))]);
        let mut out = [&zip[..cd as usize], &block, &zip[cd as usize..]].concat();
        let at = at + block.len();
        out[at..at + 4].copy_from_slice(&(cd + block.len() as u32).to_le_bytes());
        out
    }

    /// A v1-only APK signed by the certificate at `signer` of `certs`, its signature deflated.
    #[cfg(not(target_family = "wasm"))]
    pub fn v1_apk(certs: &[Vec<u8>], signer: usize) -> Vec<u8> {
        zip(&[
            ("classes.dex", b"dex", true),
            ("META-INF/MANIFEST.MF", b"Manifest-Version: 1.0", true),
            ("META-INF/CERT.RSA", &pkcs7(certs, signer), true),
        ])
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
        assert_eq!(got.certificates, [sim_core::cert::hex(&sha2::Sha256::digest(b"cert-der"))]);
    }

    #[test]
    fn v3_1_is_reported_as_v3_1_and_v3_alone_as_v3() {
        let both = apk(Some(&block(&[(V3_ID, scheme_value(&[b"old"])), (V31_ID, scheme_value(&[b"new"]))])));
        let got = read(&both).expect("signed");
        assert_eq!(got.scheme, Some("v3.1"));
        assert_eq!(got.certificates, [sim_core::cert::hex(&sha2::Sha256::digest(b"new"))]);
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

    /// What a caller reads of a v1 APK: tail, directory, each local header, each file.
    fn read_v1(file: &[u8]) -> Signing {
        let (cd, size) = end_record(file).expect("zip");
        let (cd, size) = (cd as usize, size as usize);
        let files: Vec<Vec<u8>> = signature_entries(&file[cd..cd + size])
            .iter()
            .filter_map(|e| {
                let at = data_offset(e, &file[e.offset as usize..])? as usize;
                v1_signature(e, &file[at..at + e.compressed as usize])
            })
            .collect();
        v1_signers(&files)
    }

    fn sha(der: &[u8]) -> String {
        sim_core::cert::hex(&sha2::Sha256::digest(der))
    }

    #[test]
    fn a_v1_signature_names_its_signer_not_the_bundled_chain() {
        let (leaf, ca) = (fake_cert(7, "leaf"), fake_cert(1, "ca"));
        let got = read_v1(&v1_apk(&[ca.clone(), leaf.clone()], 1));
        assert_eq!(got, Signing { scheme: Some("v1"), certificates: vec![sha(&leaf)] });
        let got = read_v1(&v1_apk(&[leaf.clone(), ca.clone()], 1));
        assert_eq!(got.certificates, [sha(&ca)]);
    }

    #[test]
    fn stored_and_several_signature_files_and_other_entries_ignored() {
        let (a, b) = (fake_cert(1, "a"), fake_cert(2, "b"));
        let file = zip(&[
            ("META-INF/A.RSA", &pkcs7(std::slice::from_ref(&a), 0), false),
            ("META-INF/b.ec", &pkcs7(std::slice::from_ref(&b), 0), true),
            ("META-INF/A.SF", b"not a signature block", true),
            ("META-INF/sub/C.RSA", &pkcs7(&[fake_cert(3, "c")], 0), true),
            ("res/x.RSA", b"x", true),
        ]);
        assert_eq!(read_v1(&file).certificates, [sha(&a), sha(&b)]);
        assert_eq!(read_v1(&zip(&[("classes.dex", b"x", true)])), Signing::default());
    }

    #[test]
    fn a_damaged_v1_signature_is_empty_never_a_panic() {
        let file = v1_apk(&[fake_cert(1, "a")], 0);
        let (cd, size) = end_record(&file).expect("zip");
        let cd_bytes = &file[cd as usize..(cd + size) as usize];
        let entry = signature_entries(cd_bytes)[0];
        let at = data_offset(&entry, &file[entry.offset as usize..]).expect("local") as usize;
        let data = &file[at..at + entry.compressed as usize];
        assert!(v1_signature(&entry, data).is_some());
        assert_eq!(v1_signature(&entry, &data[1..]), None, "short");
        assert_eq!(v1_signature(&Entry { size: entry.size + 1, ..entry }, data), None, "wrong size");
        assert_eq!(v1_signature(&Entry { method: 9, ..entry }, data), None, "unknown method");
        assert_eq!(data_offset(&entry, b"short"), None);
        assert_eq!(v1_signers(&[b"junk".to_vec(), Vec::new(), vec![0x30, 0x84, 0xff, 0xff, 0xff, 0xff]]), Signing::default());
        for cut in 0..cd_bytes.len() {
            let _ = signature_entries(&cd_bytes[..cut]);
        }
        let blob = pkcs7(&[fake_cert(1, "a")], 0);
        for cut in 0..blob.len() {
            let _ = v1_signers(&[blob[..cut].to_vec()]);
        }
        let only = zip(&[("META-INF/CERT.RSA", b"x", false)]);
        let (cd, size) = end_record(&only).expect("zip");
        let mut zip64 = only[cd as usize..(cd + size) as usize].to_vec();
        assert_eq!(signature_entries(&zip64).len(), 1);
        zip64[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(signature_entries(&zip64).is_empty(), "ZIP64 sizes aren't read");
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
