//! A guest's trusted CAs (#685), over adb: what its stores hold, and its user store's CAs added
//! and removed. The system store's own changes are `inspect.rs`'s ([`Adb::trust_ca`]), which
//! HTTPS inspection shares.
//!
//! - **System CAs** are the files of the store apps read: `/apex/com.android.conscrypt/cacerts`
//!   on Android 14 and later, `/system/etc/security/cacerts` before, and on 14+ too when
//!   `dalvik.vm.extra-opts` sets `-Dsystem.certs.enabled=true` (as a CA declared through the
//!   image does, #713, #1812), or whenever simee's tmpfs covers it (it then holds the image's CAs
//!   and the ones simee added). [`sim_core::ca_trust::conscrypt_store`] chooses from what a probe
//!   reads first. Every app trusts them. The shell user can read them, so they list on any image.
//! - **User CAs** are `/data/misc/user/0/cacerts-added`: what Settings > Install a certificate
//!   adds, and what [`Adb::trust_user_ca`] writes there as root. Apps targeting API 24 and later
//!   trust them only when their network security config says `<certificates src="user"/>`.
//!   System CAs a person turned off are copies in `cacerts-removed`. Both directories are
//!   readable only by root, so without `su` (google_play images) the user store isn't listed.
//!
//! Each file comes back as base64 (`toybox base64`), so a DER file survives adb's text channel.

use base64::Engine as _;

use crate::apps::Adb;
use crate::inspect::{ADDED, ADDED_BOOT, APEX_STORE, BOOT_ID, MOUNT_SOURCE, NO_ROOT, OK, SYSTEM_STORE, as_root, valid_name, valid_pem};

pub use sim_core::ca_trust::USER_STORE;
use sim_core::ca_trust::{TRUST_STORE_CHANGED, conscrypt_store};
/// Copies of the system CAs a person turned off in Settings.
pub const DISABLED_STORE: &str = "/data/misc/user/0/cacerts-removed";

pub use sim_core::cert::Store;

/// One file of a CA store, as read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreFile {
    pub store: Store,
    /// Its file name (`<subject_hash_old>.<n>`).
    pub name: String,
    /// Its bytes: PEM (with text around it, as the image's are) or DER (as Settings writes them).
    pub bytes: Vec<u8>,
}

/// A guest's CA stores.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    /// The system store apps read now.
    pub system_dir: String,
    /// Whether simee's tmpfs covers the system store.
    pub overlay: bool,
    /// Every file of the system store and, when [`Listing::root`], the user store.
    pub files: Vec<StoreFile>,
    /// System-store files simee added (only while its tmpfs covers the store, and the list is
    /// from this boot).
    pub added: Vec<String>,
    /// The guest's boot id.
    pub boot_id: String,
    /// Whether simee's added list was from an earlier boot (cleared by this listing): any tmpfs
    /// over the store now isn't simee's.
    pub stale: bool,
    /// System CAs turned off in Settings, by file name.
    pub disabled: Vec<String>,
    /// Whether the listing ran as root (so the user store was read).
    pub root: bool,
}

const LIST: &str = "@simee-ca:list";
const PROBE: &str = "@simee-ca:probe";

/// What decides which store Conscrypt reads, as the shell user can see it: whether the guest has
/// the APEX store with files in it (Conscrypt's `TrustedCertificateStore` falls back to the
/// system store when the APEX directory is missing or empty, #1819), and `dalvik.vm.extra-opts`.
fn probe_command() -> String {
    format!(
        "echo {PROBE}; [ -n \"$(ls {APEX_STORE} 2>/dev/null)\" ] && echo @simee-ca:apex; echo \"@simee-ca:opts $(getprop dalvik.vm.extra-opts)\""
    )
}

/// Reads `probe_command`'s output: the store Conscrypt reads when simee's tmpfs doesn't cover
/// the system store ([`conscrypt_store`]). `None` when the probe didn't answer.
pub fn parse_probe(out: &str) -> Option<&'static str> {
    if !out.contains(PROBE) {
        return None;
    }
    let mut apex = false;
    let mut opts = None;
    for line in out.lines() {
        let line = line.trim_end_matches('\r');
        if line.trim() == "@simee-ca:apex" {
            apex = true;
        } else if let Some(o) = line.strip_prefix("@simee-ca:opts") {
            opts = Some(o.to_owned());
        }
    }
    Some(conscrypt_store(apex, &opts?))
}

/// The listing script: runs as root when it can (the user store is root's), else as the shell.
/// `store` is the one Conscrypt reads when simee's tmpfs doesn't cover the system store. An older
/// simee's tmpfs (source `tmpfs`, the top mount, with this boot's [`ADDED`]) counts as simee's
/// (#1837).
fn list_script(store: &str) -> String {
    let s = SYSTEM_STORE;
    format!(
        "S={s}; O=0; B=$(cat {BOOT_ID}); grep -q \"^{MOUNT_SOURCE} $S \" /proc/mounts && O=1; \
         [ $O = 0 ] && [ -s {ADDED} ] && [ \"$(cat {ADDED_BOOT} 2>/dev/null)\" = \"$B\" ] \
           && grep \" $S \" /proc/mounts | tail -n 1 | grep -q \"^tmpfs \" && O=1; \
         [ $O = 0 ] && S={store}; \
         echo \"@simee-ca:boot $B\"; \
         echo \"@simee-ca:store $O $S\"; \
         for f in $S/*; do [ -f \"$f\" ] && echo \"@simee-ca:file system ${{f##*/}}\" && base64 \"$f\" 2>/dev/null; done; \
         if [ -f {ADDED} ]; then \
           if [ \"$(cat {ADDED_BOOT} 2>/dev/null)\" = \"$B\" ]; then [ $O = 1 ] && sed \"s/^/@simee-ca:added /\" {ADDED}; \
           else echo @simee-ca:stale; rm -f {ADDED} {ADDED_BOOT}; fi; \
         fi; \
         for f in {USER_STORE}/*; do [ -f \"$f\" ] && echo \"@simee-ca:file user ${{f##*/}}\" && base64 \"$f\" 2>/dev/null; done; \
         for f in {DISABLED_STORE}/*; do [ -f \"$f\" ] && echo \"@simee-ca:disabled ${{f##*/}}\"; done; \
         echo {OK}"
    )
}

/// Reads the listing script's output. Lines between a file's mark and the next mark are its base64.
pub fn parse_listing(out: &str) -> Result<Listing, String> {
    if !out.contains(OK) {
        let detail: Vec<&str> = out.lines().filter(|l| !l.starts_with("@simee-ca:")).take(3).collect();
        return Err(format!("listing the CA stores: {}", if detail.is_empty() { "no answer".to_owned() } else { detail.join("; ") }));
    }
    let mut l = Listing { root: !out.contains(NO_ROOT), ..Listing::default() };
    let mut current: Option<(Store, String, String)> = None;
    let finish = |cur: &mut Option<(Store, String, String)>, l: &mut Listing| {
        if let Some((store, name, b64)) = cur.take()
            && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64.as_bytes())
        {
            l.files.push(StoreFile { store, name, bytes });
        }
    };
    for line in out.lines().map(str::trim) {
        let Some(mark) = line.strip_prefix("@simee-ca:") else {
            if let Some((_, _, b64)) = &mut current {
                b64.push_str(line);
            }
            continue;
        };
        finish(&mut current, &mut l);
        let mut words = mark.split_whitespace();
        match (words.next(), words.next(), words.next()) {
            (Some("boot"), Some(id), None) => l.boot_id = id.to_owned(),
            (Some("stale"), None, None) => l.stale = true,
            (Some("store"), Some(overlay), Some(dir)) => {
                l.overlay = overlay == "1";
                l.system_dir = dir.to_owned();
            }
            (Some("file"), Some(store), Some(name)) if valid_name(name) => {
                let store = if store == "user" { Store::User } else { Store::System };
                current = Some((store, name.to_owned(), String::new()));
            }
            (Some("added"), Some(name), None) if valid_name(name) => l.added.push(name.to_owned()),
            (Some("disabled"), Some(name), None) if valid_name(name) => l.disabled.push(name.to_owned()),
            _ => {}
        }
    }
    finish(&mut current, &mut l);
    Ok(l)
}

impl Adb {
    /// The store Conscrypt reads when simee's tmpfs doesn't cover the system store
    /// ([`SYSTEM_STORE`] or [`APEX_STORE`]), from what the guest says ([`parse_probe`]).
    pub fn conscrypt_store(&self) -> Result<&'static str, String> {
        let probe = self.run(&["shell", &probe_command()], self.deadlines.query)?.1;
        parse_probe(&probe).ok_or_else(|| {
            let detail: Vec<&str> = probe.lines().filter(|l| !l.starts_with("@simee-ca:")).take(3).collect();
            format!("reading which CA store apps use: {}", if detail.is_empty() { "no answer".to_owned() } else { detail.join("; ") })
        })
    }

    /// The guest's CA stores: the system store apps read, and the user store when it has `su`.
    pub fn ca_listing(&self) -> Result<Listing, String> {
        let store = self.conscrypt_store()?;
        let script = list_script(store);
        let command =
            format!("echo {LIST}; if su 0 true 2>/dev/null; then su 0 sh -c '{script}'; else echo {NO_ROOT}; sh -c '{script}'; fi");
        parse_listing(&self.run(&["shell", &command], self.deadlines.install)?.1)
    }

    /// Adds the CA `pem` to the guest's user store as the file `name`, owned by the system user
    /// as Settings leaves it, and sends [`TRUST_STORE_CHANGED`] (as Settings does) so a running
    /// Chrome reads the store again. Apps that trust user CAs see it from their next TLS session.
    pub fn trust_user_ca(&self, name: &str, pem: &str) -> Result<(), String> {
        if !valid_name(name) || !valid_pem(pem) {
            return Err("not a CA certificate simee can install".into());
        }
        let d = USER_STORE;
        let script = format!(
            "mkdir -p {d} && chown system:system {d} && chmod 755 {d} || exit 1; \
             printf \"%s\" \"{pem}\" > {d}/{name} && chown system:system {d}/{name} && chmod 644 {d}/{name} || exit 1; \
             restorecon -R {d} 2>/dev/null; \
             am broadcast -a {TRUST_STORE_CHANGED} >/dev/null 2>&1; \
             [ -e {d}/{name} ] && echo {OK}"
        );
        as_root(self, &format!("install user {name}"), &script).map(|_| ())
    }

    /// Removes the file `name` from the guest's user store, and sends [`TRUST_STORE_CHANGED`]
    /// when there was one.
    pub fn distrust_user_ca(&self, name: &str) -> Result<(), String> {
        if !valid_name(name) {
            return Err("not a CA file name".into());
        }
        let d = USER_STORE;
        let script = format!(
            "if [ -e {d}/{name} ]; then rm -f {d}/{name}; am broadcast -a {TRUST_STORE_CHANGED} >/dev/null 2>&1; fi; \
             [ ! -e {d}/{name} ] && echo {OK}"
        );
        as_root(self, &format!("remove user {name}"), &script).map(|_| ())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A CA (`CN=Example Root CA, O=Example Org, C=US`; its `subject_hash_old` is 0297e8ef).
    #[cfg(unix)]
    pub(crate) const ROOT: &str = "-----BEGIN CERTIFICATE-----
MIIBzzCCAXWgAwIBAgIUTaT0urOCi8atR22DvFjgH5zybtowCgYIKoZIzj0EAwIw
PTELMAkGA1UEBhMCVVMxFDASBgNVBAoMC0V4YW1wbGUgT3JnMRgwFgYDVQQDDA9F
eGFtcGxlIFJvb3QgQ0EwHhcNMjYxMTI5MTIyODIyWhcNMzYxMTI2MTIyODIyWjA9
MQswCQYDVQQGEwJVUzEUMBIGA1UECgwLRXhhbXBsZSBPcmcxGDAWBgNVBAMMD0V4
YW1wbGUgUm9vdCBDQTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABDkDjjlecB9L
LJiOKDXyMxqgazfeKYcjHvvYImQF2qcZGEdNOTun+mNyo0AhrKvXHTETMqucOdk/
YL9WXFS5NqGjUzBRMB0GA1UdDgQWBBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAfBgNV
HSMEGDAWgBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAPBgNVHRMBAf8EBTADAQH/MAoG
CCqGSM49BAMCA0gAMEUCIANDr9tNJg6HcC4LTAlyUQxw0ZxvE1h49DhDKF8Dv7D0
AiEAsUXBZ96DostfIXkvcT4odyy/zWRx/PbcgDlzGetbXTs=
-----END CERTIFICATE-----
";

    #[test]
    fn a_listing_reads_both_stores_and_what_simee_added() {
        let out = "@simee-ca:list\n@simee-ca:store 1 /system/etc/security/cacerts\n@simee-ca:file system 0297e8ef.0\nAAEC\nAwQ=\n\
                   @simee-ca:file system 1a2b3c4d.0\nBQY=\n@simee-ca:added 1a2b3c4d.0\n@simee-ca:file user de2cfb10.0\nBwg=\n\
                   @simee-ca:disabled 0297e8ef.0\n@simee-ca:file system ../etc\nAA==\n@simee-ca:ok\n";
        let l = parse_listing(out).expect("listing");
        assert!(l.overlay && l.root);
        assert_eq!(l.system_dir, "/system/etc/security/cacerts");
        let files: Vec<(Store, &str, &[u8])> = l.files.iter().map(|f| (f.store, f.name.as_str(), f.bytes.as_slice())).collect();
        assert_eq!(
            files,
            [
                (Store::System, "0297e8ef.0", &[0u8, 1, 2, 3, 4][..]),
                (Store::System, "1a2b3c4d.0", &[5, 6]),
                (Store::User, "de2cfb10.0", &[7, 8])
            ],
            "a name that isn't a store's is skipped"
        );
        assert_eq!((l.added, l.disabled), (vec!["1a2b3c4d.0".to_owned()], vec!["0297e8ef.0".to_owned()]));
    }

    #[test]
    fn a_listing_without_root_or_an_answer() {
        let l = parse_listing("@simee-ca:list\n@simee-ca:noroot\n@simee-ca:store 0 /apex/com.android.conscrypt/cacerts\n@simee-ca:ok\n")
            .expect("listing");
        assert!(!l.root && !l.overlay && l.files.is_empty());
        assert_eq!(l.system_dir, "/apex/com.android.conscrypt/cacerts");
        assert!(parse_listing("error: device offline").expect_err("no answer").contains("device offline"));
    }

    /// #1812: the probe's answer picks the store Conscrypt reads, and the listing script lists it.
    #[test]
    fn the_probe_picks_the_store_apps_read() {
        let enabled = "@simee-ca:probe\r\n@simee-ca:apex\r\n@simee-ca:opts   -Dsystem.certs.enabled=true\r\n";
        assert_eq!(parse_probe(enabled), Some(SYSTEM_STORE), "API 34+ with system.certs.enabled");
        assert_eq!(parse_probe("@simee-ca:probe\n@simee-ca:apex\n@simee-ca:opts \n"), Some(APEX_STORE), "API 34+ as shipped");
        assert_eq!(parse_probe("@simee-ca:probe\n@simee-ca:opts \n"), Some(SYSTEM_STORE), "API 33 and older");
        assert_eq!(parse_probe("error: device offline"), None);
        assert_eq!(parse_probe("@simee-ca:probe\n"), None, "cut short");
        assert!(list_script(SYSTEM_STORE).contains("[ $O = 0 ] && S=/system/etc/security/cacerts;"));
        assert!(list_script(APEX_STORE).contains("[ $O = 0 ] && S=/apex/com.android.conscrypt/cacerts;"));
        assert!(probe_command().contains("getprop dalvik.vm.extra-opts"));
        assert!(probe_command().contains("[ -n \"$(ls /apex/com.android.conscrypt/cacerts 2>/dev/null)\" ]"), "{}", probe_command());
    }

    /// #1819: an APEX directory with no files isn't the store Conscrypt reads: the listing shows
    /// the system store, as it does when the directory has files and `system.certs.enabled` is on.
    #[cfg(unix)]
    #[test]
    fn an_empty_apex_directory_lists_the_system_store() {
        let rig = crate::testing::AdbRig::new("certs-empty-apex");
        let adb = rig.adb("emulator-5584");
        rig.fake.ca_file("ca.img", "0297e8ef.0", ROOT.as_bytes());
        rig.fake.ca_empty_dir("ca.apex");
        assert_eq!(adb.conscrypt_store().expect("probe"), SYSTEM_STORE);
        let l = adb.ca_listing().expect("list");
        assert_eq!(l.system_dir, SYSTEM_STORE);
        assert_eq!(l.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["0297e8ef.0"]);
        // With a file in it, it is the store again.
        rig.fake.ca_file("ca.apex", "1a2b3c4d.0", ROOT.as_bytes());
        assert_eq!(adb.ca_listing().expect("list").system_dir, APEX_STORE);
    }

    #[test]
    fn store_names_are_checked() {
        assert!(valid_name("0297e8ef.0") && valid_name("0297e8ef.12"));
        assert!(!valid_name("0297e8ef") && !valid_name("0297e8eg.0") && !valid_name("0297e8ef.x") && !valid_name("../x.0"));
    }

    #[cfg(unix)]
    #[test]
    fn user_cas_go_in_and_come_out_and_list() {
        let rig = crate::testing::AdbRig::new("certs-user");
        let adb = rig.adb("emulator-5584");
        let pem = ROOT;
        adb.trust_user_ca("0297e8ef.0", pem).expect("trust");
        let l = adb.ca_listing().expect("list");
        assert!(l.root);
        let user: Vec<&str> = l.files.iter().filter(|f| f.store == Store::User).map(|f| f.name.as_str()).collect();
        assert_eq!(user, ["0297e8ef.0"]);
        let read = sim_core::cert::Cert::parse(&l.files.iter().find(|f| f.store == Store::User).expect("file").bytes).expect("cert");
        assert_eq!(read.subject_hash_old(), "0297e8ef");
        adb.distrust_user_ca("0297e8ef.0").expect("distrust");
        assert!(adb.ca_listing().expect("list").files.iter().all(|f| f.store != Store::User));
        // The log has a line per line of a command: the PEM spans several.
        let log = rig.fake.calls().join("\n");
        assert!(log.contains("@simee-ca:install user 0297e8ef.0"), "{log}");
        assert!(log.contains("chown system:system /data/misc/user/0/cacerts-added/0297e8ef.0"), "{log}");
        // Without su: the user store isn't listed, and nothing is written.
        rig.fake.no_root();
        assert!(!adb.ca_listing().expect("list").root);
        assert!(adb.trust_user_ca("0297e8ef.0", pem).expect_err("no su").contains("google_apis"));
    }
}
