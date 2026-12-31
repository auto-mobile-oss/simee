//! The host's adb key, `adbkey` in adb's directory ([`android_dir`], #2237): the RSA key stock
//! adb signs adbd's tokens with, so simee and stock adb are one host to a device, and the key emu
//! pre-authorizes in the guest (`androidboot.qemu.adb.pubkey`, from `adbkey.pub`, or pushed from a
//! debug boot on API 29/30, #2295). Loaded when there is one; made in adb's own format when there
//! isn't (a 2048-bit key as PKCS#8 PEM, mode 0600, and its `adbkey.pub` line beside it, 0644), as
//! `adb` itself does on first use. Here rather than in sim-android so emu reaches it without
//! linking the client crate; sim-android re-exports it (`adb::key`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use emu_proto::adb_wire::{SHA1_DIGEST_INFO, TOKEN_SIZE, public_key_line};
use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use rsa::traits::PublicKeyParts;
use rsa::{Pkcs1v15Sign, PrivateKey};

const BITS: usize = 2048;

/// How long a key made here has to stay before it counts as the host's ([`settled`]): longer than adb takes to make one.
const WATCH: Duration = Duration::from_secs(2);
/// The looks that have to find the key unchanged, a twentieth of [`WATCH`] apart.
const LOOKS: u32 = 20;

/// The pause between two looks in [`settled`].
fn pause() {
    std::thread::sleep(WATCH / LOOKS);
}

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

/// Where adb keeps its key: `ANDROID_USER_HOME` when set, else `$HOME/.android`
/// (`%USERPROFILE%\.android` on Windows), the directory emu reads `adbkey.pub` from.
pub fn android_dir() -> Option<PathBuf> {
    android_dir_in(&|k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from))
}

/// [`android_dir`] over the variables `var` reads (a set, non-empty value or `None`).
pub fn android_dir_in(var: &dyn Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    var("ANDROID_USER_HOME").or_else(|| var("HOME").or_else(|| var("USERPROFILE")).map(|home| home.join(".android")))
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
    /// `adbkey.pub` is written too when absent. An adb that was making its own at that moment replaces it, so a new key is
    /// watched for 2 seconds, and the answer is the one that is there in the end (#6052).
    pub fn load_or_create(dir: &Path) -> Result<AdbKey, String> {
        AdbKey::load_or_create_with(dir, pause, AdbKey::generate)
    }

    /// [`AdbKey::load_or_create`] with the key maker passed in, so a test can skip the prime search.
    fn load_or_create_with(dir: &Path, pause: impl FnMut(), make: impl FnOnce() -> Result<AdbKey, String>) -> Result<AdbKey, String> {
        let path = dir.join("adbkey");
        match std::fs::read_to_string(&path) {
            Ok(pem) => return AdbKey::from_pem(&pem).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{}: {e}", path.display())),
            Err(_) => {}
        }
        let key = make()?;
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        if let Err(e) = write_new(&path, key.to_pem()?.as_bytes(), 0o600) {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                // Another adb or simee made one first: that one is the host's key.
                return read_key_settling(&path, 10, Duration::from_millis(50));
            }
            return Err(format!("{}: {e}", path.display()));
        }
        let _ = write_new(&dir.join("adbkey.pub"), format!("{}\n", key.public_line()).as_bytes(), 0o644);
        settled(dir, key, pause)
    }

    /// Makes sure `dir` has an `adbkey.pub` for a boot to pass to the guest (#5662): from `adbkey` when only that is there,
    /// else as a new pair. True when it wrote one. Without it, a device whose first boot comes before adb's own first use is
    /// not authorized, and an image that takes the key only on its first boot never is.
    pub fn ensure_public(dir: &Path) -> Result<bool, String> {
        AdbKey::ensure_public_with(dir, pause, AdbKey::generate)
    }

    /// [`AdbKey::ensure_public`] with the key maker passed in, as [`AdbKey::load_or_create_with`] has it.
    fn ensure_public_with(dir: &Path, pause: impl FnMut(), make: impl FnOnce() -> Result<AdbKey, String>) -> Result<bool, String> {
        if matches!(crate::debug_boot::host_key(dir), crate::debug_boot::HostKey::Public(_)) {
            return Ok(false);
        }
        let private = dir.join("adbkey");
        // An adb server that starts at the same moment may still be writing its own.
        let key = if private.exists() {
            read_key_settling(&private, 10, Duration::from_millis(50))?
        } else {
            AdbKey::load_or_create_with(dir, pause, make)?
        };
        let public = dir.join("adbkey.pub");
        match write_new(&public, format!("{}\n", key.public_line()).as_bytes(), 0o644) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(format!("{}: {e}", public.display())),
            _ => Ok(true),
        }
    }

    /// The host's key ([`android_dir`]), loaded once per process.
    pub fn host() -> Result<Arc<AdbKey>, String> {
        let dir = android_dir().ok_or("no home directory for adb's key (ANDROID_USER_HOME and HOME are unset)")?;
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

/// The key `dir` has once [`LOOKS`] looks in a row, a `pause` before each, found the same one, `key` being the one just written there.
/// adb looks for a key, makes one, and then writes it over whatever is there by now: a device given `key` before that would never trust
/// the host (#6052). The pause is the caller's, so a test replaces the key between two looks and not against a clock (#6319).
fn settled(dir: &Path, mut key: AdbKey, mut pause: impl FnMut()) -> Result<AdbKey, String> {
    let base64 = |line: &str| line.split_whitespace().next().unwrap_or_default().to_owned();
    let mut unchanged = 0;
    while unchanged < LOOKS {
        pause();
        // Unreadable for a moment is adb writing it.
        let now = read_key_settling(&dir.join("adbkey"), 10, Duration::from_millis(50))?;
        if base64(now.public_line()) == base64(key.public_line()) {
            unchanged += 1;
        } else {
            key = now;
            unchanged = 0;
        }
    }
    // adb writes the public half after the private one. Without it, or with the replaced key's, it is written here.
    let public = dir.join("adbkey.pub");
    if std::fs::read_to_string(&public).map(|line| base64(&line)).ok() != Some(base64(key.public_line())) {
        std::fs::write(&public, format!("{}\n", key.public_line())).map_err(|e| format!("{}: {e}", public.display()))?;
    }
    Ok(key)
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

    /// A committed key: the tests of file handling don't need a freshly made one.
    const PEM: &str = include_str!("../../sim-android/testdata/adb-testkey.pem");

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("emu-avd-adbkey-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn android_user_home_is_adbs_directory_else_home_dot_android() {
        let vars =
            |set: &'static [(&'static str, &'static str)]| move |k: &str| set.iter().find(|(n, _)| *n == k).map(|(_, v)| PathBuf::from(v));
        assert_eq!(android_dir_in(&vars(&[("HOME", "/h")])), Some(PathBuf::from("/h/.android")));
        assert_eq!(android_dir_in(&vars(&[("HOME", "/h"), ("ANDROID_USER_HOME", "/u")])), Some(PathBuf::from("/u")));
        assert_eq!(android_dir_in(&vars(&[("ANDROID_USER_HOME", "/u")])), Some(PathBuf::from("/u")), "no HOME needed");
        assert_eq!(android_dir_in(&vars(&[("USERPROFILE", "p")])), Some(PathBuf::from("p").join(".android")));
        assert_eq!(android_dir_in(&vars(&[])), None);
    }

    #[test]
    fn a_boot_finds_a_public_key_whatever_the_host_had() {
        let line = AdbKey::from_pem(PEM).expect("key").public_line().split(' ').next().expect("base64").to_owned();
        let public = |dir: &Path| std::fs::read_to_string(dir.join("adbkey.pub")).expect("adbkey.pub");
        let never = || -> Result<AdbKey, String> { panic!("the host has a key") };
        // Nothing: the pair is made, and the next boot leaves it alone.
        let dir = scratch("ensure");
        assert_eq!(AdbKey::ensure_public_with(&dir, || {}, || AdbKey::from_pem(PEM)), Ok(true));
        assert!(public(&dir).starts_with(&line) && dir.join("adbkey").is_file());
        assert_eq!(AdbKey::ensure_public_with(&dir, || {}, never), Ok(false));
        let _ = std::fs::remove_dir_all(&dir);
        // Only the private key: its public line.
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("adbkey"), PEM).expect("adbkey");
        assert_eq!(AdbKey::ensure_public_with(&dir, || {}, never), Ok(true));
        assert!(public(&dir).starts_with(&line));
        // adb's own is kept as it is.
        std::fs::write(dir.join("adbkey.pub"), "QAAAAB== user@host\n").expect("pub");
        assert_eq!(AdbKey::ensure_public_with(&dir, || {}, never), Ok(false));
        assert_eq!(public(&dir), "QAAAAB== user@host\n");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_key_adb_replaces_right_after_is_not_the_one_a_device_gets() {
        const ADBS: &str = include_str!("../../sim-android/testdata/adb-testkey-2.pem");
        let adbs = AdbKey::from_pem(ADBS).expect("adb's").public_line().to_owned();
        // adb has written both halves, or only the private one by the time emu looks.
        for both in [true, false] {
            let dir = scratch(if both { "replaced" } else { "half-replaced" });
            // adb's writes land before the first look.
            let mut looks = 0;
            let replace = || {
                if looks == 0 {
                    std::fs::write(dir.join("adbkey"), ADBS).expect("adbkey");
                    if both {
                        std::fs::write(dir.join("adbkey.pub"), format!("{adbs}\n")).expect("adbkey.pub");
                    }
                }
                looks += 1;
            };
            assert_eq!(AdbKey::ensure_public_with(&dir, replace, || AdbKey::from_pem(PEM)), Ok(true));
            assert_eq!(looks, LOOKS + 1, "the watch starts again at the new key");
            assert_eq!(std::fs::read_to_string(dir.join("adbkey.pub")).expect("adbkey.pub"), format!("{adbs}\n"));
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn a_key_still_being_written_is_waited_for() {
        let dir = scratch("settle");
        std::fs::create_dir_all(&dir).expect("dir");
        let pem = AdbKey::from_pem(PEM).expect("key").to_pem().expect("pem");
        let path = dir.join("adbkey");
        std::fs::write(&path, "").expect("empty");
        let writer = {
            let (path, pem) = (path.clone(), pem.clone());
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(60));
                std::fs::write(path, pem).expect("write");
            })
        };
        // Up to 30 s, as a busy machine can hold the writer up (#6029): only a write that never ends fails this.
        let key = read_key_settling(&path, 1500, Duration::from_millis(20)).expect("settled");
        assert_eq!(key.to_pem().expect("pem"), pem);
        writer.join().expect("writer");
        std::fs::write(&path, "").expect("empty again");
        assert!(read_key_settling(&path, 2, Duration::from_millis(5)).is_err(), "gives up in the end");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_keys_public_half_is_0644() {
        let dir = scratch("modes");
        let _ = AdbKey::load_or_create_with(&dir, || {}, || AdbKey::from_pem(PEM)).expect("make");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |f: &str| std::fs::metadata(dir.join(f)).expect("meta").permissions().mode() & 0o777;
            assert_eq!((mode("adbkey"), mode("adbkey.pub")), (0o600, 0o644));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
