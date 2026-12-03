//! A CA as an Android system image carries it (#713): what emu writes into its copy of a guest's
//! system partition so the CA is trusted without root and on every boot, while simee says so.
//!
//! simee declares a CA for an AVD by leaving its PEM in `<avd>/simee/`[`DECLARED_DIR`] (as
//! `<sha256>.pem`); emu reads the declarations at each boot (a guest reboot included) and lays the
//! files [`image_files`] names over the read-only system image, in memory: the SDK's files and
//! the stock emulator's never change, and a boot after the declaration goes is the image's own.
//!
//! - **The system store**, [`SYSTEM_STORE`]: the CA as `<subject_hash_old>.<n>`, the name
//!   Conscrypt looks a certificate's issuer up by, holding the PEM and then the text form
//!   ([`store_file`]) as AOSP's `system/ca-certificates` files do. Conscrypt reads the first
//!   PEM block and ignores the text. Through API 33 that is every app's trust.
//! - **From API 34**, Conscrypt reads the APEX store instead ([`APEX_STORE`]), whose payload is
//!   signed, unless the Java property `system.certs.enabled` is `true`
//!   (`TrustedCertificateStore.shouldUseApex`): then it reads the system store again. The image
//!   gets [`RC_NAME`] in `/system/etc/init` ([`rc_file`]), which adds
//!   `-Dsystem.certs.enabled=true` to `dalvik.vm.extra-opts` before zygote starts, so every app
//!   process has the property. Init can't bind-mount over the APEX store itself: its SELinux
//!   policy allows `mounton` on `system_file`, not on the store's label.
//!
//! The design, with the options compared and the sources, is in `docs/research/ca-system-image.md`.

use crate::ca_trust::{APEX_STORE_SINCE, SYSTEM_STORE};
use crate::cert::Cert;

pub use crate::ca_trust::APEX_STORE;

/// The directory under an AVD's `simee/` state holding the CAs its image is to trust, one
/// `<sha256>.pem` each.
pub const DECLARED_DIR: &str = "system-ca";

/// Where init reads the system partition's `.rc` files.
pub const INIT_DIR: &str = "/system/etc/init";

/// The init script an API 34+ image gets ([`rc_file`]).
pub const RC_NAME: &str = "simee-ca.rc";

/// The Java property that sends Conscrypt back to the system store on API 34+.
pub const CERTS_ENABLED: &str = "system.certs.enabled";

/// A declaration's file name: the CA's SHA-256 (lowercase hex) and `.pem`.
pub fn declared_name(sha256: &str) -> String {
    format!("{}.pem", sha256.to_ascii_lowercase())
}

/// The SHA-256 a declaration's file name holds, if it is one.
pub fn declared_sha(file_name: &str) -> Option<&str> {
    file_name.strip_suffix(".pem").filter(|s| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// What a system store file holds: the PEM, then the certificate's text form, as AOSP's
/// `system/ca-certificates/files/*.0` (`openssl x509 -text -fingerprint` after the PEM). The text
/// is for a person reading the file; nothing on the device parses it.
pub fn store_file(cert: &Cert) -> String {
    let mut out = cert.pem();
    out.push_str("Certificate:\n    Data:\n");
    out.push_str(&format!("        Issuer: {}\n", cert.issuer));
    out.push_str("        Validity\n");
    out.push_str(&format!("            Not Before: {}\n", openssl_time(cert.not_before)));
    out.push_str(&format!("            Not After : {}\n", openssl_time(cert.not_after)));
    out.push_str(&format!("        Subject: {}\n", cert.subject));
    let sha = crate::cert::unhex(&cert.sha256).unwrap_or_default();
    let colons: Vec<String> = sha.iter().map(|b| format!("{b:02X}")).collect();
    out.push_str(&format!("SHA256 Fingerprint={}\n", colons.join(":")));
    out
}

/// A time as `openssl x509 -text` prints it: `Nov 29 12:28:22 2026 GMT`.
fn openssl_time(unix: i64) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let (y, m, d) = crate::cert::civil(unix.div_euclid(86_400));
    let s = unix.rem_euclid(86_400);
    format!("{} {d:2} {:02}:{:02}:{:02} {y} GMT", MONTHS[(m - 1) as usize], s / 3600, s % 3600 / 60, s % 60)
}

/// The init script an API 34+ image gets: `system.certs.enabled` added to the options zygote
/// starts the runtime with (and so to every app's), keeping any the image sets. `early-init`
/// runs after the build's properties are loaded and before zygote starts.
///
/// The default in `${dalvik.vm.extra-opts:- }` is one space, not empty (#1787): init's
/// `expand_props` (AOSP `system/core/init/util.cpp`, android14-release) takes the text after `:-`
/// as the default and, when the property is unset or empty and that default is empty too, fails
/// the command ("property '…' doesn't exist while expanding"); stock images leave the property
/// unset. The space is harmless: `AndroidRuntime::parseExtraOpts`
/// (`frameworks/base/core/jni/AndroidRuntime.cpp`) skips leading spaces between options.
pub fn rc_file() -> String {
    format!(
        "# simee (#713): Conscrypt reads {SYSTEM_STORE}, where simee's CA is, instead of\n\
         # {APEX_STORE}. Only in emu's copy of this boot's system partition.\n\
         on early-init\n    \
         setprop dalvik.vm.extra-opts \"${{dalvik.vm.extra-opts:- }} -D{CERTS_ENABLED}=true\"\n"
    )
}

/// One file the image gets: directory (absolute in the system partition), name and contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageFile {
    pub dir: &'static str,
    pub name: String,
    pub data: Vec<u8>,
}

/// The files an image of API level `api` gets for `certs`, given the system store's files as
/// (name, SHA-256): each CA under the first `<subject_hash_old>.<n>` free there (none for one the
/// image already has), and on API 34+ the init script whenever a CA is declared, even one the
/// store holds already: without it Conscrypt reads the APEX store and the CA isn't trusted. The
/// same CA twice is added once.
pub fn image_files(certs: &[Cert], api: u32, store: &[(String, String)]) -> Vec<ImageFile> {
    let mut taken: Vec<(String, String)> = store.to_vec();
    let mut out = Vec::new();
    for cert in certs {
        let (name, already) = crate::cert::store_name(&cert.subject_hash_old(), &cert.sha256, &taken);
        if already {
            continue;
        }
        taken.push((name.clone(), cert.sha256.clone()));
        out.push(ImageFile { dir: SYSTEM_STORE, name, data: store_file(cert).into_bytes() });
    }
    if !certs.is_empty() && api >= APEX_STORE_SINCE {
        out.push(ImageFile { dir: INIT_DIR, name: RC_NAME.into(), data: rc_file().into_bytes() });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cert::tests::{LEAF, ROOT, ROOT_SHA256};

    fn root() -> Cert {
        Cert::parse(ROOT.as_bytes()).expect("root")
    }

    #[test]
    fn a_store_file_is_the_pem_then_its_text_and_reads_back_as_the_same_ca() {
        let text = store_file(&root());
        assert!(text.starts_with("-----BEGIN CERTIFICATE-----\nMIIBzzCC"), "{text}");
        let (pem, rest) = text.split_once("-----END CERTIFICATE-----\n").expect("pem first");
        assert!(pem.lines().skip(1).all(|l| l.len() <= 64));
        assert_eq!(
            rest,
            "Certificate:\n    Data:\n        Issuer: CN=Example Root CA, O=Example Org, C=US\n        Validity\n            \
             Not Before: Nov 29 12:28:22 2026 GMT\n            Not After : Nov 26 12:28:22 2036 GMT\n        \
             Subject: CN=Example Root CA, O=Example Org, C=US\n\
             SHA256 Fingerprint=F1:7C:96:5E:96:13:2E:56:9F:89:73:DA:92:9C:0C:14:38:0C:63:75:3A:5C:57:9D:C1:F9:D0:B0:3C:61:4B:F0\n"
        );
        assert_eq!(Cert::parse(text.as_bytes()).expect("parse").sha256, ROOT_SHA256);
    }

    #[test]
    fn single_digit_days_are_padded_as_openssl_pads_them() {
        assert_eq!(openssl_time(0), "Jan  1 00:00:00 1970 GMT");
        assert_eq!(openssl_time(951_782_400), "Feb 29 00:00:00 2000 GMT");
    }

    #[test]
    fn an_image_gets_the_ca_under_a_free_name_and_from_api_34_the_init_script() {
        let files = image_files(&[root()], 33, &[]);
        assert_eq!(files.len(), 1);
        assert_eq!((files[0].dir, files[0].name.as_str()), (SYSTEM_STORE, "0297e8ef.0"));
        let files = image_files(&[root()], 34, &[("0297e8ef.0".into(), "00".repeat(32))]);
        let names: Vec<_> = files.iter().map(|f| (f.dir, f.name.as_str())).collect();
        assert_eq!(names, [(SYSTEM_STORE, "0297e8ef.1"), (INIT_DIR, RC_NAME)], "another CA with the same hash keeps its name");
        assert_eq!(files[1].data, rc_file().into_bytes());
    }

    #[test]
    fn the_init_script_is_the_text_init_accepts_when_the_property_is_unset() {
        assert_eq!(
            rc_file(),
            "# simee (#713): Conscrypt reads /system/etc/security/cacerts, where simee's CA is, instead of\n\
             # /apex/com.android.conscrypt/cacerts. Only in emu's copy of this boot's system partition.\n\
             on early-init\n    \
             setprop dalvik.vm.extra-opts \"${dalvik.vm.extra-opts:- } -Dsystem.certs.enabled=true\"\n"
        );
    }

    #[test]
    fn the_init_script_never_has_an_empty_default_init_rejects() {
        // #1787: init's expand_props fails `${name:-}` when `name` is unset.
        let rc = rc_file();
        assert!(!rc.contains(":-}"), "{rc}");
        assert!(!rc.contains("${dalvik.vm.extra-opts}"), "no default at all fails the same way: {rc}");
    }

    #[test]
    fn a_ca_the_image_has_or_given_twice_is_added_once_and_nothing_means_no_script() {
        let held = [("0297e8ef.0".to_owned(), ROOT_SHA256.to_uppercase())];
        assert!(image_files(&[root()], 33, &held).is_empty());
        // API 34+: the store has the CA, but Conscrypt reads it only with the script.
        let files = image_files(&[root()], 36, &held);
        assert_eq!(files.iter().map(|f| (f.dir, f.name.as_str())).collect::<Vec<_>>(), [(INIT_DIR, RC_NAME)]);
        assert!(image_files(&[], 36, &[]).is_empty());
        let leaf = Cert::parse(LEAF.as_bytes()).expect("leaf");
        let files = image_files(&[root(), root(), leaf.clone()], 30, &[]);
        assert_eq!(
            files.iter().map(|f| f.name.clone()).collect::<Vec<_>>(),
            ["0297e8ef.0".to_owned(), format!("{}.0", leaf.subject_hash_old())]
        );
    }

    #[test]
    fn declarations_are_named_by_sha256() {
        assert_eq!(declared_name(&ROOT_SHA256.to_uppercase()), format!("{ROOT_SHA256}.pem"));
        assert_eq!(declared_sha(&declared_name(ROOT_SHA256)), Some(ROOT_SHA256));
        for bad in ["x.pem", "f17c.pem", &format!("{ROOT_SHA256}.crt"), &format!("{}.pem", ROOT_SHA256.to_uppercase())] {
            assert_eq!(declared_sha(bad), None, "{bad}");
        }
    }
}
