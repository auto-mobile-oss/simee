//! Signs an APK with APK Signature Schemes v2 and v3 (#4050), as `apksigner` does with one RSA key and
//! SHA-256: a digest over the file in 1 MB chunks, signed, in a block before the ZIP's central directory.
//! [`crate::apk_sign`] reads such a block. v2 alone counts on Android 7 to 8.1 and v3 from Android 9.
//!
//! The private key stays with the caller, who signs the digests ([`Signer::sign`]), so nothing here
//! holds one. The certificate names nobody and says nothing beyond its key: Android compares an update's
//! certificate with the installed app's and checks nothing else in it.

use sha2::{Digest as _, Sha256};

use crate::apk_sign::{TAIL_LEN, end_record};

const V2: u32 = 0x7109_871a;
const V3: u32 = 0xf053_68c0;
/// RSASSA-PKCS1-v1_5 with SHA2-256, over SHA2-256 digests of 1 MB chunks.
const RSA_SHA256: u32 = 0x0103;
const CHUNK: usize = 1 << 20;
/// In v2's signed data: a v3 signature belongs here too, so removing it fails the check.
const STRIPPING_PROTECTION: u32 = 0xbeef_f00d;
/// v3 signs for Android 9 (API 28) and later, as `apksigner` writes it.
const V3_MIN_SDK: u32 = 28;

pub type Hash = [u8; 32];

pub fn sha256(bytes: &[u8]) -> Hash {
    Sha256::digest(bytes).into()
}

/// Whose signature the APK gets.
pub struct Signer<'a> {
    /// The certificate, DER ([`certificate`] makes one).
    pub certificate: &'a [u8],
    /// The public key, a DER SubjectPublicKeyInfo.
    pub public_key: &'a [u8],
    /// The key's PKCS#1 v1.5 signature of a SHA-256 digest.
    pub sign: &'a dyn Fn(&Hash) -> Result<Vec<u8>, String>,
}

/// `parts` joined, after their length.
fn prefixed(parts: &[&[u8]]) -> Vec<u8> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let mut out = Vec::with_capacity(4 + len);
    out.extend((len as u32).to_le_bytes());
    parts.iter().for_each(|p| out.extend_from_slice(p));
    out
}

/// The digest of the archive's three parts (files, central directory, end record), each cut into 1 MB chunks.
fn content_digest(parts: [&[u8]; 3]) -> Hash {
    let mut chunks = Vec::new();
    for chunk in parts.iter().flat_map(|p| p.chunks(CHUNK)) {
        let mut h = Sha256::new();
        h.update([0xa5]);
        h.update((chunk.len() as u32).to_le_bytes());
        h.update(chunk);
        chunks.extend(h.finalize());
    }
    let mut h = Sha256::new();
    h.update([0x5a]);
    h.update(((chunks.len() / 32) as u32).to_le_bytes());
    h.update(&chunks);
    h.finalize().into()
}

/// The unsigned archive `zip` with v2 and v3 signatures by `signer`.
pub fn sign(zip: &[u8], signer: &Signer<'_>) -> Result<Vec<u8>, String> {
    let (offset, size) = end_record(&zip[zip.len().saturating_sub(TAIL_LEN as usize)..]).ok_or("not a ZIP archive")?;
    let (directory, end) = usize::try_from(offset)
        .ok()
        .zip(usize::try_from(offset + size).ok())
        .filter(|(d, e)| d <= e && *e < zip.len() && zip[*e..].starts_with(b"PK\x05\x06"))
        .ok_or("the ZIP archive has something between its directory and its end")?;
    // The end record is digested as if the directory still started where the signing block will.
    let digest = content_digest([&zip[..directory], &zip[directory..end], &zip[end..]]);
    let algorithm = RSA_SHA256.to_le_bytes();
    let digests = prefixed(&[&prefixed(&[&algorithm, &prefixed(&[&digest])])]);
    let certificates = prefixed(&[&prefixed(&[signer.certificate])]);
    let signatures = |data: &[u8]| -> Result<Vec<u8>, String> {
        let signature = (signer.sign)(&sha256(data))?;
        Ok(prefixed(&[&prefixed(&[&algorithm, &prefixed(&[&signature])])]))
    };
    let public_key = prefixed(&[signer.public_key]);

    let attributes = prefixed(&[&prefixed(&[&STRIPPING_PROTECTION.to_le_bytes(), &3u32.to_le_bytes()])]);
    let data = [&digests[..], &certificates, &attributes].concat();
    let v2 = prefixed(&[&prefixed(&[&prefixed(&[&data]), &signatures(&data)?, &public_key])]);

    let range = [V3_MIN_SDK.to_le_bytes(), (i32::MAX as u32).to_le_bytes()].concat();
    let data = [&digests[..], &certificates, &range, &prefixed(&[])].concat();
    let v3 = prefixed(&[&prefixed(&[&prefixed(&[&data]), &range, &signatures(&data)?, &public_key])]);

    let mut pairs = Vec::new();
    for (id, value) in [(V2, v2), (V3, v3)] {
        pairs.extend((value.len() as u64 + 4).to_le_bytes());
        pairs.extend(id.to_le_bytes());
        pairs.extend(value);
    }
    let len = (pairs.len() as u64 + 24).to_le_bytes();
    let block = [&len[..], &pairs, &len, b"APK Sig Block 42"].concat();
    let moved = u32::try_from(directory + block.len()).ok().filter(|_| zip.len() + block.len() < u32::MAX as usize);
    let moved = moved.ok_or("the app would be over 4 GB")?;
    let mut out = [&zip[..directory], &block, &zip[directory..]].concat();
    let record = end + block.len();
    out[record + 16..record + 20].copy_from_slice(&moved.to_le_bytes());
    Ok(out)
}

/// One DER element.
fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let mut out = vec![tag];
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let bytes = len.to_be_bytes();
        let bytes = &bytes[bytes.iter().take_while(|b| **b == 0).count()..];
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
    parts.iter().for_each(|p| out.extend_from_slice(p));
    out
}

/// A self-signed certificate for the DER `public_key`, by `common_name`, from 2024 to 2049. The same key
/// always gives the same certificate, so only the key has to be kept.
pub fn certificate(public_key: &[u8], common_name: &str, sign: &dyn Fn(&Hash) -> Result<Vec<u8>, String>) -> Result<Vec<u8>, String> {
    // sha256WithRSAEncryption, with its NULL parameters.
    let algorithm = der(0x30, &[&[0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b], &[0x05, 0x00]]);
    let name = der(0x30, &[&der(0x31, &[&der(0x30, &[&[0x06, 0x03, 0x55, 0x04, 0x03], &der(0x0c, &[common_name.as_bytes()])])])]);
    let mut serial = sha256(public_key);
    // Positive, and in DER's shortest form.
    serial[0] = serial[0] & 0x7f | 0x40;
    let version = der(0xa0, &[&[0x02, 0x01, 0x02]]);
    let validity = der(0x30, &[&der(0x17, &[b"240101000000Z"]), &der(0x17, &[b"491231235959Z"])]);
    let body = der(0x30, &[&version, &der(0x02, &[&serial[..16]]), &algorithm, &name, &validity, &name, public_key]);
    let signature = sign(&sha256(&body))?;
    Ok(der(0x30, &[&body, &algorithm, &der(0x03, &[&[0], &signature])]))
}

/// An APK signature check for tests, written from the scheme's own description and sharing nothing with
/// [`sign`]: a test runs it on an APK `apksigner` signed too.
#[cfg(any(test, feature = "testing"))]
pub mod testing {
    /// Splits a length-prefixed field off the front of `b`.
    fn field<'a>(b: &mut &'a [u8]) -> Result<&'a [u8], String> {
        let (len, rest) = b.split_first_chunk::<4>().ok_or("a length is cut short")?;
        let len = u32::from_le_bytes(*len) as usize;
        let (field, rest) = rest.split_at_checked(len).ok_or("a field is cut short")?;
        *b = rest;
        Ok(field)
    }

    fn number(b: &mut &[u8]) -> Result<u32, String> {
        let (n, rest) = b.split_first_chunk::<4>().ok_or("a number is cut short")?;
        *b = rest;
        Ok(u32::from_le_bytes(*n))
    }

    /// Answers for a public key, a message and a signature.
    pub type Verify<'a> = &'a dyn Fn(&[u8], &[u8], &[u8]) -> bool;

    /// The certificate each scheme (2, 3) of `apk` is signed by. `verify`
    /// checks RSA PKCS#1 v1.5 with SHA-256.
    pub fn verify(apk: &[u8], verify: Verify<'_>) -> Result<Vec<(u32, Vec<u8>)>, String> {
        use sha2::Digest as _;
        let end = apk.windows(4).rposition(|w| w == b"PK\x05\x06").ok_or("no end record")?;
        let directory = u32::from_le_bytes(apk[end + 16..end + 20].try_into().map_err(|_| "end record")?) as usize;
        if &apk[directory - 16..directory] != b"APK Sig Block 42" {
            return Err("no signing block".into());
        }
        let len = |at: usize| u64::from_le_bytes(apk[at..at + 8].try_into().unwrap_or_default()) as usize;
        let start = directory - len(directory - 24) - 8;
        if len(start) != len(directory - 24) {
            return Err("the block's two sizes differ".into());
        }
        // The content's digest, one byte stream a section: count first, then each chunk's.
        let mut tail = apk[end..].to_vec();
        tail[16..20].copy_from_slice(&(start as u32).to_le_bytes());
        let mut leaves: Vec<u8> = Vec::new();
        for section in [&apk[..start], &apk[directory..end], &tail[..]] {
            for chunk in section.chunks(1048576) {
                let message = [&[0xa5], &(chunk.len() as u32).to_le_bytes()[..], chunk].concat();
                leaves.extend_from_slice(&sha2::Sha256::digest(&message));
            }
        }
        let top = [&[0x5a], &(leaves.len() as u32 / 32).to_le_bytes()[..], &leaves].concat();
        let content = sha2::Sha256::digest(&top);
        let (mut at, mut found) = (start + 8, Vec::new());
        while at < directory - 24 {
            let size = len(at);
            let mut pair = &apk[at + 8..at + 8 + size];
            at += 8 + size;
            let scheme = match number(&mut pair)? {
                0x7109871a => 2,
                0xf05368c0 => 3,
                _ => continue,
            };
            let mut signers = field(&mut pair)?;
            let mut signer = field(&mut signers)?;
            if !signers.is_empty() {
                return Err("more than one signer".into());
            }
            let signed = field(&mut signer)?;
            let range = if scheme == 3 { Some((number(&mut signer)?, number(&mut signer)?)) } else { None };
            let (mut signatures, key) = (field(&mut signer)?, field(&mut signer)?);
            let mut one = field(&mut signatures)?;
            let algorithm = number(&mut one)?;
            if algorithm != 0x0103 || !verify(key, signed, field(&mut one)?) {
                return Err(format!("v{scheme}: the signature (algorithm {algorithm:#x}) doesn't match"));
            }
            let mut data = signed;
            let (mut digests, mut certificates) = (field(&mut data)?, field(&mut data)?);
            let mut digest = field(&mut digests)?;
            if number(&mut digest)? != algorithm || field(&mut digest)? != &content[..] {
                return Err(format!("v{scheme}: the content's digest doesn't match"));
            }
            if let Some(range) = range
                && (number(&mut data)?, number(&mut data)?) != range
            {
                return Err("v3: the SDK range outside the signed data differs".into());
            }
            let mut attributes = field(&mut data)?;
            let mut protected = false;
            while !attributes.is_empty() {
                let mut a = field(&mut attributes)?;
                protected |= (number(&mut a)?, a) == (0xbeeff00d, &[3, 0, 0, 0]);
            }
            if scheme == 2 && !protected {
                return Err("v2 doesn't say there is a v3 signature".into());
            }
            let certificate = field(&mut certificates)?;
            if !certificate.windows(key.len()).any(|w| w == key) {
                return Err(format!("v{scheme}: the certificate isn't the key's"));
            }
            found.push((scheme, certificate.to_vec()));
        }
        Ok(found)
    }
}
