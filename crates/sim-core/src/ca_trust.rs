//! Where a device keeps the CAs it trusts, and which of those stores HTTPS inspection (#182,
//! #873) puts the simee CA in on each platform and Android API level. The research, with what was
//! measured on which image, is in `docs/research/ca-trust.md`.
//!
//! Android has three stores, and no client reads all of them:
//!
//! - the **system store**, [`SYSTEM_STORE`]: what Conscrypt (and so every app's
//!   `HttpsURLConnection`, OkHttp, Cronet and WebView) trusts through API 33;
//! - the **APEX store**, [`APEX_STORE`]: what Conscrypt reads instead from API 34 on (Android 14
//!   moved the system roots into the updatable Conscrypt module);
//! - the **user store**, [`USER_STORE`] (user 0's): what Settings' "Install a certificate"
//!   writes. Apps targeting API 24 and later ignore it unless their network security config opts
//!   in, but **Chrome reads only this one** beside its own root store: since Chrome 115 it
//!   verifies with the Chrome Root Store and takes locally added roots from the user store alone
//!   (Chromium's `trust_store_android.cc`, `GetUserAddedRoots`), so a CA in the system or APEX
//!   store is refused there with `NET::ERR_CERT_AUTHORITY_INVALID`.
//!
//! So with root the CA goes in all three (the system and APEX stores through a tmpfs and bind
//! mounts that a reboot drops, the user store as a file that off removes). Without root (a Play
//! Store image) nothing can be written: inspection is refused, unless the caller asks for the
//! manual path, where the certificate is left on the device's storage for the person to install
//! from Settings, which Chrome then trusts.

/// The system CA store (Conscrypt's through API 33, and what simee's tmpfs covers).
pub const SYSTEM_STORE: &str = "/system/etc/security/cacerts";

/// The Conscrypt module's CA store, read instead of [`SYSTEM_STORE`] from [`APEX_STORE_SINCE`].
pub const APEX_STORE: &str = "/apex/com.android.conscrypt/cacerts";

/// The first API level whose Conscrypt reads [`APEX_STORE`] (Android 14).
pub const APEX_STORE_SINCE: u32 = 34;

/// The Java property that sends Conscrypt back to [`SYSTEM_STORE`] on API 34+
/// (`TrustedCertificateStore.shouldUseApex`), set through `dalvik.vm.extra-opts`.
pub const CERTS_ENABLED: &str = "system.certs.enabled";

/// Whether `dalvik.vm.extra-opts` (as `getprop` prints it) gives every app process
/// `-Dsystem.certs.enabled=true`. Conscrypt compares the property with `"true"` exactly, and of
/// several `-D`s for it the runtime keeps the last; `AndroidRuntime::parseExtraOpts` splits the
/// options on spaces.
pub fn system_certs_enabled(extra_opts: &str) -> bool {
    let prefix = format!("-D{CERTS_ENABLED}=");
    extra_opts.split_ascii_whitespace().filter_map(|o| o.strip_prefix(prefix.as_str())).next_back() == Some("true")
}

/// The store Conscrypt reads, and so the CAs every app trusts, when simee's tmpfs doesn't cover
/// [`SYSTEM_STORE`] (with it, that store is the answer: the tmpfs is bound over [`APEX_STORE`]
/// too): [`APEX_STORE`] when the guest has one (API 34+), unless `dalvik.vm.extra-opts` sets
/// [`CERTS_ENABLED`] (a CA declared through the image does, `ca_image::rc_file`); else
/// [`SYSTEM_STORE`].
pub fn conscrypt_store(apex_present: bool, extra_opts: &str) -> &'static str {
    if apex_present && !system_certs_enabled(extra_opts) { APEX_STORE } else { SYSTEM_STORE }
}

/// User 0's CA store: what Settings installs into, and Chrome reads.
pub const USER_STORE: &str = "/data/misc/user/0/cacerts-added";

/// The broadcast that tells running apps (Chrome among them) the user store changed, so they read
/// it again without a restart. It is protected: only root or the system may send it.
pub const TRUST_STORE_CHANGED: &str = "android.security.action.TRUST_STORE_CHANGED";

/// Where the certificate is left for a person to install by hand on the manual path.
pub const MANUAL_CERT_PATH: &str = "/sdcard/Download/simee-inspection-ca.crt";

/// Where the person removes a CA they installed from Settings.
pub const MANUAL_REMOVE: &str = "Settings > Security > More security settings > Encryption & credentials > Trusted credentials > User";

/// One place an Android guest's trust of a CA comes from, as inspection writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// [`SYSTEM_STORE`], covered by a tmpfs holding the image's CAs and simee's.
    System,
    /// [`APEX_STORE`], with that tmpfs bind-mounted over it in zygote's and each app's mount
    /// namespace (a mount target: `certs` lists what it shows as the system store).
    Apex,
    /// [`USER_STORE`], one file, and [`TRUST_STORE_CHANGED`] sent.
    User,
}

impl Target {
    /// Which clients trust a CA put here.
    pub fn read_by(self) -> &'static str {
        match self {
            Target::System => "apps (through API 33)",
            Target::Apex => "apps (API 34 and later)",
            Target::User => "Chrome, and apps whose network security config trusts user CAs",
        }
    }
}

/// How the simee CA reaches an Android guest's trust.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AndroidPlan {
    /// simee writes these targets as root (`su 0`, which google_apis images have).
    Root(Vec<Target>),
    /// No root (a Play Store image), and the caller asked for `trust: "manual"`: nothing can be
    /// written, so the certificate is left at [`MANUAL_CERT_PATH`] and the person installs it
    /// from Settings (the user store).
    Manual,
}

/// What inspection does on a guest of API level `api`, with or without a root shell.
pub fn android_plan(api: u32, root: bool) -> AndroidPlan {
    if !root {
        return AndroidPlan::Manual;
    }
    let mut targets = vec![Target::System];
    if api >= APEX_STORE_SINCE {
        targets.push(Target::Apex);
    }
    targets.push(Target::User);
    AndroidPlan::Root(targets)
}

/// The refusal a guest without root gets unless the caller asked for the manual path.
pub fn no_root_refusal() -> String {
    format!(
        "this image has no root shell (`su`; a Play Store image), so simee can't add its CA to the device's stores. Use a \
         google_apis system image, or pass trust: \"manual\" to install the CA yourself from Settings (it is left at \
         {MANUAL_CERT_PATH}; Chrome trusts it then, other apps only when their network security config trusts user CAs)"
    )
}

/// What `network_inspect {on: false}` says after the manual path: simee can't take back a CA the
/// person installed.
pub fn manual_off_note() -> String {
    format!(
        "simee removed only the certificate it left at {MANUAL_CERT_PATH}. A CA you installed from Settings stays trusted \
         until you remove it: {MANUAL_REMOVE}, then the simee inspection CA"
    )
}

impl AndroidPlan {
    /// Whether the plan writes `target`.
    pub fn writes(&self, target: Target) -> bool {
        matches!(self, AndroidPlan::Root(t) if t.contains(&target))
    }

    /// `network_inspect`'s `trust`: where the CA went, or that it is the person's to install.
    pub fn summary(&self) -> String {
        match self {
            AndroidPlan::Root(targets) => {
                let names: Vec<&str> = targets
                    .iter()
                    .map(|s| match s {
                        Target::System => "system store",
                        Target::Apex => "Conscrypt APEX store",
                        Target::User => "user store",
                    })
                    .collect();
                format!("{} (until inspection is turned off; a reboot drops all but the user store)", names.join(", "))
            }
            AndroidPlan::Manual => "manual: install the simee CA from Settings".into(),
        }
    }

    /// What the person needs to know, when there is something: on the manual path, how to trust
    /// the CA by hand, and that it outlives inspection.
    pub fn note(&self) -> Option<String> {
        match self {
            AndroidPlan::Root(_) => None,
            AndroidPlan::Manual => Some(format!(
                "this image has no root shell (a Play Store image), so simee can't add its CA or see whether you did. The \
                 certificate is at {MANUAL_CERT_PATH}: in Settings, search \"CA certificate\", choose it there and confirm. \
                 The device trusts the simee CA only if you installed it from Settings; Chrome then does, other apps only \
                 when their network security config trusts user CAs (an app's own debug build can). A host that refuses \
                 the CA is tunneled undecrypted: turn inspection off and on again after installing. Turning inspection \
                 off doesn't remove a CA installed this way: remove it from {MANUAL_REMOVE}. A google_apis image needs \
                 none of this"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_api_level_gets_the_stores_its_clients_read() {
        // Before Android 14: the system store for apps, the user store for Chrome.
        for api in [24, 29, 30, 33] {
            assert_eq!(android_plan(api, true), AndroidPlan::Root(vec![Target::System, Target::User]), "API {api}");
        }
        // Android 14 on: the APEX store as well.
        for api in [34, 35, 36, 37] {
            assert_eq!(android_plan(api, true), AndroidPlan::Root(vec![Target::System, Target::Apex, Target::User]), "API {api}");
        }
        let p = android_plan(36, true);
        assert!(p.writes(Target::User) && p.writes(Target::Apex));
        assert!(!android_plan(33, true).writes(Target::Apex));
        assert_eq!(p.note(), None);
        assert!(p.summary().starts_with("system store, Conscrypt APEX store, user store"), "{}", p.summary());
    }

    #[test]
    fn without_root_the_person_installs_it_and_is_told_how_and_how_to_undo_it() {
        for api in [30, 34, 36] {
            let p = android_plan(api, false);
            assert_eq!(p, AndroidPlan::Manual);
            assert!(!p.writes(Target::User));
            let note = p.note().expect("a note");
            assert!(note.contains(MANUAL_CERT_PATH) && note.contains("CA certificate") && note.contains("Chrome"), "{note}");
            assert!(note.contains("doesn't remove") && note.contains(MANUAL_REMOVE), "off leaves it: {note}");
            assert!(note.contains("only if you installed it from Settings"), "conditional: {note}");
            assert!(!note.contains("doesn't trust the simee CA yet") && !note.contains("nothing is decrypted"), "{note}");
            assert!(p.summary().starts_with("manual"));
        }
        let refusal = no_root_refusal();
        assert!(refusal.contains("google_apis") && refusal.contains("trust: \"manual\""), "{refusal}");
        assert!(manual_off_note().contains("stays trusted") && manual_off_note().contains(MANUAL_REMOVE));
    }

    /// #1812: on API 34+ a CA declared through the image is trusted because `system.certs.enabled`
    /// sends Conscrypt back to the system store, so that is the store `certs` must list.
    #[test]
    fn conscrypt_reads_the_system_store_when_system_certs_is_enabled() {
        // What the guest's `getprop dalvik.vm.extra-opts` printed under simee-ca.rc (#1812's evidence).
        assert_eq!(conscrypt_store(true, "  -Dsystem.certs.enabled=true"), SYSTEM_STORE);
        assert_eq!(conscrypt_store(true, "-Xfoo -Dsystem.certs.enabled=true -Xbar"), SYSTEM_STORE);
        // Unset, another option, or a value Conscrypt doesn't take: the APEX store.
        for opts in ["", "-Xjitthreshold:0", "-Dsystem.certs.enabled=false", "-Dsystem.certs.enabled=TRUE", "-Dsystem.certs.enabled"] {
            assert_eq!(conscrypt_store(true, opts), APEX_STORE, "{opts:?}");
        }
        assert!(!system_certs_enabled("-Dsystem.certs.enabled=true -Dsystem.certs.enabled=false"), "the last one wins");
        assert!(system_certs_enabled("-Dsystem.certs.enabled=false -Dsystem.certs.enabled=true"));
        assert!(!system_certs_enabled("-Dxsystem.certs.enabled=true"));
        // No APEX store (API 33 and older): the system store, whatever the options.
        assert_eq!(conscrypt_store(false, ""), SYSTEM_STORE);
        assert_eq!(crate::ca_image::CERTS_ENABLED, CERTS_ENABLED);
    }

    #[test]
    fn stores_are_spelled_as_android_does() {
        assert_eq!(USER_STORE, "/data/misc/user/0/cacerts-added");
        assert!(Target::User.read_by().contains("Chrome"));
    }
}
