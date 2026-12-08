//! The host's adb key, `~/.android/adbkey` (#2237): the RSA key stock adb signs adbd's tokens
//! with, so simee and stock adb are one host to a device, and the key emu pre-authorizes in the
//! guest (`androidboot.qemu.adb.pubkey`, from `adbkey.pub`). Loaded when there is one; made in
//! adb's own format when there isn't (a 2048-bit key as PKCS#8 PEM, mode 0600, and its
//! `adbkey.pub` line beside it), as `adb` itself does on first use.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use rsa::traits::PublicKeyParts;
use rsa::{Pkcs1v15Sign, PrivateKey};
use sim_core::adb_wire::{SHA1_DIGEST_INFO, TOKEN_SIZE, public_key_line};

const BITS: usize = 2048;

/// An adb host key: the private key and its `adbkey.pub` line.
pub struct AdbKey {
    key: PrivateKey,
    public: String,
}

impl std::fmt::Debug for AdbKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdbKey").field("public", &self.public).finish_non_exhaustive()
    }
}

/// Where adb keeps its key: `$HOME/.android` (`%USERPROFILE%\.android` on Windows), the
/// directory emu reads `adbkey.pub` from.
pub fn android_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).or_else(|| std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()))?;
    Some(PathBuf::from(home).join(".android"))
}

/// `user@host` for a new key's public line, as adb writes it.
fn user_host() -> String {
    let var = |names: &[&str]| names.iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()));
    format!(
        "{}@{}",
        var(&["USER", "USERNAME"]).unwrap_or_else(|| "unknown".into()),
        var(&["HOSTNAME", "COMPUTERNAME"]).unwrap_or_else(|| "unknown".into())
    )
}

impl AdbKey {
    /// A key from adbkey's PEM (PKCS#8, `BEGIN PRIVATE KEY`).
    pub fn from_pem(pem: &str) -> Result<AdbKey, String> {
        let key = PrivateKey::from_pkcs8_pem(pem).map_err(|e| format!("not an RSA private key in PKCS#8 PEM: {e}"))?;
        AdbKey::from_key(key, &user_host())
    }

    fn from_key(key: PrivateKey, user_host: &str) -> Result<AdbKey, String> {
        let modulus = key.n().to_be_bytes();
        let e = key.e().to_be_bytes();
        let exponent = e.iter().skip_while(|&&b| b == 0).try_fold(0u32, |acc, &b| acc.checked_mul(256).map(|a| a | u32::from(b)));
        let public = exponent
            .and_then(|e| public_key_line(&modulus, e, user_host))
            .ok_or_else(|| format!("adb takes a {BITS}-bit RSA key with a 32-bit exponent; this one is {} bits", modulus.len() * 8))?;
        Ok(AdbKey { key, public })
    }

    /// A new key, made from the host's entropy.
    pub fn generate() -> Result<AdbKey, String> {
        let key = PrivateKey::new(&mut getrandom::SysRng, BITS).map_err(|e| format!("making an adb key: {e}"))?;
        AdbKey::from_key(key, &user_host())
    }

    /// The key as adbkey holds it.
    pub fn to_pem(&self) -> Result<String, String> {
        Ok(self.key.to_pkcs8_pem(LineEnding::LF).map_err(|e| format!("encoding the adb key: {e}"))?.to_string())
    }

    /// The `adbkey.pub` line: what a device is offered when it doesn't know the key yet.
    pub fn public_line(&self) -> &str {
        &self.public
    }

    /// adbd's token signed as adb signs it: PKCS#1 v1.5 with SHA-1's `DigestInfo`, the token
    /// taken as the digest (`RSA_sign(NID_sha1, token, ...)`).
    pub fn sign(&self, token: &[u8]) -> Result<Vec<u8>, String> {
        if token.len() != TOKEN_SIZE {
            return Err(format!("an adb token is {TOKEN_SIZE} bytes, not {}", token.len()));
        }
        let scheme = Pkcs1v15Sign { hash_len: Some(TOKEN_SIZE), prefix: SHA1_DIGEST_INFO.into() };
        self.key.sign(scheme, token).map_err(|e| format!("signing adbd's token: {e}"))
    }

    /// The key in `dir` (`adbkey`), made there first when there is none. A new key's file is
    /// created with mode 0600 and never replaces one another process wrote meanwhile; its
    /// `adbkey.pub` is written too when absent.
    pub fn load_or_create(dir: &Path) -> Result<AdbKey, String> {
        let path = dir.join("adbkey");
        match std::fs::read_to_string(&path) {
            Ok(pem) => return AdbKey::from_pem(&pem).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{}: {e}", path.display())),
            Err(_) => {}
        }
        let key = AdbKey::generate()?;
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        if let Err(e) = write_new(&path, key.to_pem()?.as_bytes(), 0o600) {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                // Another adb or simee made one first: that one is the host's key.
                return read_key_settling(&path, 10, Duration::from_millis(50));
            }
            return Err(format!("{}: {e}", path.display()));
        }
        let _ = write_new(&dir.join("adbkey.pub"), format!("{}\n", key.public_line()).as_bytes(), 0o644);
        Ok(key)
    }

    /// The host's key ([`android_dir`]), loaded once per process.
    pub fn host() -> Result<Arc<AdbKey>, String> {
        let dir = android_dir().ok_or("no home directory for adb's key (HOME is unset)")?;
        AdbKey::host_in(&dir)
    }

    /// The key in `dir` ([`AdbKey::load_or_create`]), kept for the next call with the same `dir`.
    pub fn host_in(dir: &Path) -> Result<Arc<AdbKey>, String> {
        static KEY: Mutex<Option<(PathBuf, Arc<AdbKey>)>> = Mutex::new(None);
        let mut cached = KEY.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((d, key)) = cached.as_ref()
            && *d == dir
        {
            return Ok(key.clone());
        }
        let key = Arc::new(AdbKey::load_or_create(dir)?);
        *cached = Some((dir.to_path_buf(), key.clone()));
        Ok(key)
    }
}

/// The key another process is writing at `path`: its file exists before its bytes do, so a read
/// that finds it empty or cut short is tried again, `tries` times `pause` apart, before it is an error.
fn read_key_settling(path: &Path, tries: u32, pause: Duration) -> Result<AdbKey, String> {
    let mut last = String::new();
    for i in 0..tries.max(1) {
        if i > 0 {
            std::thread::sleep(pause);
        }
        match std::fs::read_to_string(path) {
            Ok(pem) => match AdbKey::from_pem(&pem) {
                Ok(key) => return Ok(key),
                Err(e) => last = format!("{}: {e}", path.display()),
            },
            Err(e) => last = format!("{}: {e}", path.display()),
        }
    }
    Err(last)
}

/// Creates `path` with `mode`, failing if it exists.
fn write_new(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    use sim_core::hostfs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEM: &str = include_str!("../../testdata/adb-testkey.pem");
    const PUB: &str = include_str!("../../testdata/adb-testkey.pub");
    /// `openssl pkeyutl -sign -pkeyopt digest:sha1` of the token 01 02 .. 14 with the test key.
    const SIG: &[u8] = include_bytes!("../../testdata/adb-testkey.token-sig");

    fn token() -> Vec<u8> {
        (1..=20).collect()
    }

    #[test]
    fn signs_a_token_as_openssl_signs_a_sha1_digest() {
        let key = AdbKey::from_pem(PEM).expect("key");
        assert_eq!(key.sign(&token()).expect("sign"), SIG);
        assert!(key.sign(&[0; 19]).is_err());
    }

    #[test]
    fn its_public_line_is_the_one_adb_keygen_wrote() {
        let key = AdbKey::from_pem(PEM).expect("key");
        assert_eq!(key.public_line().split(' ').next(), PUB.split(' ').next());
    }

    #[test]
    fn a_key_that_isnt_pkcs8_rsa_is_refused() {
        assert!(AdbKey::from_pem("-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n").is_err());
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("simee-adbkey-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_key_still_being_written_is_waited_for() {
        let dir = scratch("settle");
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("adbkey");
        std::fs::write(&path, "").expect("empty");
        let writer = {
            let path = path.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                std::fs::write(path, PEM).expect("write");
            })
        };
        let key = read_key_settling(&path, 10, Duration::from_millis(50)).expect("settled");
        assert_eq!(key.sign(&token()).expect("sign"), SIG);
        writer.join().expect("writer");
        std::fs::write(&path, "").expect("empty again");
        assert!(read_key_settling(&path, 2, Duration::from_millis(5)).is_err(), "gives up in the end");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_existing_key_is_loaded_not_replaced() {
        let dir = scratch("load");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("adbkey"), PEM).expect("write");
        let key = AdbKey::load_or_create(&dir).expect("load");
        assert_eq!(key.sign(&token()).expect("sign"), SIG);
        assert_eq!(std::fs::read_to_string(dir.join("adbkey")).expect("read"), PEM);
        assert!(!dir.join("adbkey.pub").exists(), "a loaded key's directory is left as it was");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_key_is_made_in_adbs_format_with_mode_0600() {
        let dir = scratch("make");
        let key = AdbKey::load_or_create(&dir).expect("make");
        let pem = std::fs::read_to_string(dir.join("adbkey")).expect("adbkey");
        assert!(pem.starts_with("-----BEGIN PRIVATE KEY-----\n"), "PKCS#8, as adb writes it");
        let again = AdbKey::from_pem(&pem).expect("reload");
        assert_eq!(again.public_line(), key.public_line());
        assert_eq!(std::fs::read_to_string(dir.join("adbkey.pub")).expect("pub").trim(), key.public_line());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(dir.join("adbkey")).expect("meta").permissions().mode() & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
