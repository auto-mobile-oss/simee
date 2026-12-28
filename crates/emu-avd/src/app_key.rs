//! The key simee signs the apps it makes with (#4050): an RSA key of its own, made on first use in a
//! directory of simee's state that only the user can read (0700, the file 0600). It is no one's release
//! key and no other tool's: Android only checks that an update of an app has the key the app was
//! installed with, so a host keeps one, and losing it means uninstalling the apps before stamping again.
//!
//! The key is never logged or printed. Its certificate is made from it, the same each time.

use std::io::Write as _;
use std::path::Path;

use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, EncodePublicKey, LineEnding};
use rsa::{Pkcs1v15Sign, PrivateKey};
use sim_core::apk_signer::{Hash, certificate};
use sim_core::hostfs::OpenOptionsExt as _;

const BITS: usize = 2048;
/// The key's file in its directory, PKCS#8 PEM.
pub const FILE: &str = "key.pem";
/// The certificate's name.
const NAME: &str = "simee prototype apps";
/// ASN.1's `DigestInfo` for SHA-256, which PKCS#1 v1.5 puts before the digest.
const SHA256_INFO: [u8; 19] =
    [0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05, 0x00, 0x04, 0x20];

pub struct AppKey {
    key: PrivateKey,
    /// The public key, a DER SubjectPublicKeyInfo.
    pub public_key: Vec<u8>,
    /// The certificate, DER.
    pub certificate: Vec<u8>,
}

impl std::fmt::Debug for AppKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppKey").finish_non_exhaustive()
    }
}

impl AppKey {
    fn from_key(key: PrivateKey) -> Result<AppKey, String> {
        let public = key.to_public_key().to_public_key_der().map_err(|e| format!("encoding the app key: {e}"))?.into_vec();
        let certificate = certificate(&public, NAME, &|digest| sign(&key, digest))?;
        Ok(AppKey { key, public_key: public, certificate })
    }

    /// The key a PKCS#8 PEM holds.
    pub fn from_pem(pem: &str) -> Result<AppKey, String> {
        AppKey::from_key(PrivateKey::from_pkcs8_pem(pem).map_err(|_| "it isn't an RSA private key in PKCS#8 PEM")?)
    }

    fn generate() -> Result<AppKey, String> {
        AppKey::from_key(PrivateKey::new(&mut getrandom::SysRng, BITS).map_err(|e| format!("making an app key: {e}"))?)
    }

    /// The key in `dir`, made there first when there is none.
    pub fn load_or_create(dir: &Path) -> Result<AppKey, String> {
        AppKey::load_or_create_with(dir, AppKey::generate)
    }

    fn load_or_create_with(dir: &Path, make: impl FnOnce() -> Result<AppKey, String>) -> Result<AppKey, String> {
        let path = dir.join(FILE);
        let failed = |e: std::io::Error| format!("{}: {e}", path.display());
        if let Some(key) = load(&path)? {
            return Ok(key);
        }
        crate::private::private_dir(dir).map_err(failed)?;
        let key = make()?;
        let pem = key.key.to_pkcs8_pem(LineEnding::LF).map_err(|e| format!("encoding the app key: {e}"))?;
        // Written whole beside its place, then linked there, which fails if another process was first: a
        // reader never sees half a key, and a key in use is never replaced.
        let whole = dir.join(format!(".{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&whole);
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&whole).map_err(failed)?;
        let linked = file.write_all(pem.as_bytes()).and_then(|()| file.sync_all()).and_then(|()| std::fs::hard_link(&whole, &path));
        let _ = std::fs::remove_file(&whole);
        match linked {
            Ok(()) => Ok(key),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => load(&path)?.ok_or_else(|| failed(e)),
            Err(e) => Err(failed(e)),
        }
    }

    /// The PKCS#1 v1.5 signature of a SHA-256 digest.
    pub fn sign(&self, digest: &Hash) -> Result<Vec<u8>, String> {
        sign(&self.key, digest)
    }
}

fn sign(key: &PrivateKey, digest: &Hash) -> Result<Vec<u8>, String> {
    let scheme = Pkcs1v15Sign { hash_len: Some(digest.len()), prefix: SHA256_INFO.into() };
    key.sign(scheme, digest).map_err(|e| format!("signing the app: {e}"))
}

/// The key at `path`, or `None` when there is none. One that others can read isn't used.
fn load(path: &Path) -> Result<Option<AppKey>, String> {
    let pem = match std::fs::read_to_string(path) {
        Ok(pem) => pem,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let mode = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.mode();
        if mode & 0o077 != 0 {
            return Err(format!(
                "{} can be read by other users (mode {:o}), so simee doesn't sign with it: `chmod 600` it, or delete it and a new one is made",
                path.display(),
                mode & 0o777
            ));
        }
    }
    AppKey::from_pem(&pem).map(Some).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use rsa::PublicKey;
    use rsa::pkcs8::DecodePublicKey as _;
    use sim_core::apk_signer::{self, Signer, sha256};
    use sim_core::scratch::Scratch;

    /// The committed test key: making one takes seconds unoptimized.
    const PEM: &str = include_str!("../../sim-android/testdata/adb-testkey.pem");

    fn key() -> AppKey {
        AppKey::from_pem(PEM).unwrap()
    }

    /// RSA PKCS#1 v1.5 with SHA-256, as `rsa` checks it.
    fn rsa_verify(public: &[u8], message: &[u8], signature: &[u8]) -> bool {
        let scheme = Pkcs1v15Sign { hash_len: Some(32), prefix: SHA256_INFO.into() };
        PublicKey::from_public_key_der(public).is_ok_and(|k| k.verify(scheme, &sha256(message), signature).is_ok())
    }

    fn signed(zip: &[u8]) -> Vec<u8> {
        let key = key();
        let sign = |d: &Hash| key.sign(d);
        apk_signer::sign(zip, &Signer { certificate: &key.certificate, public_key: &key.public_key, sign: &sign }).unwrap()
    }

    #[test]
    fn a_signed_app_passes_a_check_that_apksigners_own_passes() {
        let template = sim_core::apk_stamp::testing::TEMPLATE;
        let theirs = apk_signer::testing::verify(template, &rsa_verify).unwrap();
        assert_eq!(theirs.iter().map(|(scheme, _)| *scheme).collect::<Vec<_>>(), [2, 3], "apksigner's");
        // Over 1 MB, so there is more than one chunk.
        let mut zip = sim_core::apk_zip::Archive::read(template).unwrap();
        zip.put("big", (0..2_500_000u32).map(|i| (i % 251) as u8).collect(), false).unwrap();
        let out = signed(&zip.write().unwrap());
        let ours = apk_signer::testing::verify(&out, &rsa_verify).unwrap();
        assert_eq!(ours, [(2, key().certificate), (3, key().certificate)]);
        // A byte changed anywhere breaks it.
        for at in [100, 1_500_000, out.len() - 60, out.len() - 5] {
            let mut bad = out.clone();
            bad[at] ^= 1;
            assert!(apk_signer::testing::verify(&bad, &rsa_verify).is_err(), "byte {at}");
        }
        // The reader `apk_check` and `app_info` use names the same signer.
        let block = |apk: &[u8]| {
            let at = sim_core::apk_sign::central_directory_offset(&apk[apk.len() - 22..]).unwrap() as usize;
            let len = sim_core::apk_sign::block_len(&apk[at - 24..at]).unwrap() as usize;
            sim_core::apk_sign::signers(&apk[at - len..at])
        };
        let hex: String = sha256(&key().certificate).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!((block(&out).scheme, block(&out).certificates), (Some("v3"), vec![hex]));
    }

    #[test]
    fn the_certificate_is_the_keys_own_and_never_changes() {
        let cert = sim_core::cert::Cert::from_der(&key().certificate).unwrap();
        assert!(cert.self_signed && cert.subject == "CN=simee prototype apps", "{cert:?}");
        // An app installed with one certificate only updates with the same one, so a change here strands every app stamped before.
        assert_eq!(cert.sha256, "3a8ed140d35a386c690cc193b3a709e25e318e1c2a5dded1c52a6d60692dd57d");
    }

    #[cfg(unix)]
    #[test]
    fn a_key_is_made_once_and_kept_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = Scratch::new("simee-app-key");
        let home = dir.path().join("prototype-apps");
        let first = AppKey::load_or_create_with(&home, || Ok(key())).unwrap();
        let again = AppKey::load_or_create_with(&home, || panic!("made twice")).unwrap();
        assert_eq!(first.certificate, again.certificate);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&home), mode(&home.join(FILE))), (0o700, 0o600));
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 1, "nothing is left beside it");
        assert!(!format!("{first:?}").contains("PRIVATE"));

        std::fs::set_permissions(home.join(FILE), std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(AppKey::load_or_create(&home).unwrap_err().contains("chmod 600"));
        std::fs::set_permissions(home.join(FILE), std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(home.join(FILE), "not a key").unwrap();
        let e = AppKey::load_or_create(&home).unwrap_err();
        assert!(e.contains("PKCS#8") && !e.contains("not a key"), "{e}");
    }

    #[test]
    fn the_key_another_process_made_first_is_the_one_used() {
        let dir = Scratch::new("simee-app-key-race");
        let home = dir.path().join("k");
        let other = std::sync::OnceLock::new();
        let made = AppKey::load_or_create_with(&home, || {
            other.set(AppKey::load_or_create_with(&home, || Ok(key())).unwrap().certificate).unwrap();
            Ok(key())
        });
        assert_eq!(Some(&made.unwrap().certificate), other.get());
    }
}
