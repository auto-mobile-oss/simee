//! The host's adb key (#2237): `emu_avd::adbkey`, where emu reaches it too without linking this
//! crate. Re-exported here, where the native adb client signs adbd's tokens with it.

pub use emu_avd::adbkey::{AdbKey, android_dir};

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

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
