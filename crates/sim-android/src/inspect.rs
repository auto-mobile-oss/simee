//! What a guest's CA stores take from simee, over adb, as root (`su 0`, which google_apis images
//! have): HTTPS inspection's CA (#182) and any CA `cert_install` adds (#685).
//!
//! - **Its global HTTP proxy** (`settings put global http_proxy`): the host's shaping proxy, which
//!   the guest reaches at 10.0.2.2 (the host's loopback, on simee's emu and the stock emulator).
//!   Proxy-aware clients (OkHttp, Cronet, WebView, `HttpURLConnection`) use it.
//! - **Its system CA store.** Apps targeting API 24 and later ignore user CAs, so a CA goes in the
//!   system store: a tmpfs is mounted over `/system/etc/security/cacerts` holding its
//!   certificates and the added CA, and on Android 14 and later (where Conscrypt reads
//!   `/apex/com.android.conscrypt/cacerts`) that tmpfs is bind-mounted over the APEX store in
//!   zygote's mount namespace and each app's. Nothing on the image's disks changes: a reboot
//!   drops them. The names simee added are listed in [`ADDED`]; removing one deletes its file,
//!   and the mounts go when the last one does.
//! - **Its user CA store** (`certs.rs`): `/data/misc/user/0/cacerts-added`, which only apps that
//!   opt in through their network security config trust.

use crate::apps::Adb;

/// The marks the scripts print, so a run is judged by what it says rather than its exit status
/// (`su` and adb disagree on those across versions).
pub(crate) const OK: &str = "@simee-ca:ok";
pub(crate) const NO_ROOT: &str = "@simee-ca:noroot";

/// The system store as the image has it before Android 14 (and as simee's tmpfs covers it).
pub const SYSTEM_STORE: &str = "/system/etc/security/cacerts";
/// Conscrypt's own store, which Android 14 and later read.
pub const APEX_STORE: &str = "/apex/com.android.conscrypt/cacerts";
/// The system-store names simee added to its tmpfs, one per line. It means something only while
/// that tmpfs is mounted: a reboot drops the tmpfs, and the next install starts the list afresh.
///
/// It lives in `/data/local/tmp`, which the shell user owns, so anything running as shell (adb, or
/// an app granted shell's access) can edit it. The worst that does: simee lists one of the image's
/// own CAs as added, so `cert_remove` (which MCP confirms) may take it out of the tmpfs copy until
/// reboot, or the tmpfs stays mounted after the last added CA goes. It can't add trust: the store
/// files only root writes. A root-only location would need its own SELinux label on every image,
/// so the list stays here (a low risk on an emulator whose shell user can already do more).
pub const ADDED: &str = "/data/local/tmp/simee-ca.added";

/// A CA file name as Android's stores spell it: eight hex digits, `.` and a number.
pub(crate) fn valid_name(name: &str) -> bool {
    name.split_once('.').is_some_and(|(hash, n)| {
        hash.len() == 8
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && (1..=3).contains(&n.len())
            && n.bytes().all(|b| b.is_ascii_digit())
    })
}

/// A PEM certificate with nothing a shell could read as more than text.
pub(crate) fn valid_pem(pem: &str) -> bool {
    pem.starts_with("-----BEGIN CERTIFICATE-----")
        && pem.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b' ' | b'\n' | b'\r'))
}

/// Runs `script` as root in one shell, after `mark` (`install system 1a2b3c4d.0`); succeeds when
/// it prints [`OK`].
pub(crate) fn as_root(adb: &Adb, mark: &str, script: &str) -> Result<String, String> {
    let command = format!("echo @simee-ca:{mark}; if su 0 true 2>/dev/null; then su 0 sh -c '{script}'; else echo {NO_ROOT}; fi");
    let out = adb.run(&["shell", &command], adb.deadlines.install)?.1;
    if out.contains(NO_ROOT) {
        return Err("this image has no root shell (`su`): changing its CA stores (and so HTTPS inspection) needs a google_apis system \
                    image, not google_play"
            .into());
    }
    if !out.contains(OK) {
        let detail: Vec<&str> = out.lines().filter(|l| !l.starts_with("@simee-ca:")).take(3).collect();
        return Err(format!("CA {mark}: {}", if detail.is_empty() { "no answer".to_owned() } else { detail.join("; ") }));
    }
    Ok(out)
}

/// The shell lines that run `what` (a command taking a mount namespace path as `$NS`) in zygote's
/// mount namespace and every one of its children's, on Android 14 and later.
fn in_app_namespaces(what: &str) -> String {
    format!(
        "if [ -d {APEX_STORE} ]; then \
           for Z in $(pidof zygote zygote64); do \
             NS=/proc/$Z/ns/mnt; {what}; \
             for C in /proc/[0-9]*; do \
               [ \"$(grep -m1 PPid $C/status 2>/dev/null | cut -f2)\" = \"$Z\" ] || continue; \
               NS=$C/ns/mnt; {what}; \
             done; \
           done; \
         fi"
    )
}

impl Adb {
    /// Points the guest's global HTTP proxy at `host:port`, or clears it (`None`).
    pub fn set_http_proxy(&self, to: Option<(&str, u16)>) -> Result<(), String> {
        match to {
            Some((host, port)) => self.shell(&format!("settings put global http_proxy {host}:{port}"), self.deadlines.query).map(|_| ()),
            None => {
                // `:0` is what clears a proxy apps already read; then the setting goes.
                self.shell("settings put global http_proxy :0", self.deadlines.query)?;
                self.shell("settings delete global http_proxy", self.deadlines.query).map(|_| ())
            }
        }
    }

    /// The guest's global HTTP proxy, if one is set.
    pub fn http_proxy(&self) -> Result<Option<String>, String> {
        let out = self.shell("settings get global http_proxy", self.deadlines.query)?;
        let v = out.trim();
        Ok((!v.is_empty() && v != "null" && v != ":0").then(|| v.to_owned()))
    }

    /// Adds the CA `pem`, as the file `name` (`<subject_hash_old>.<n>`), to the guest's system CA
    /// stores until reboot or [`Adb::distrust_ca`], and lists it in [`ADDED`].
    pub fn trust_ca(&self, name: &str, pem: &str) -> Result<(), String> {
        if !valid_name(name) || !valid_pem(pem) {
            return Err("not a CA certificate simee can install".into());
        }
        let (store, apex) = (SYSTEM_STORE, APEX_STORE);
        let bind = in_app_namespaces(&format!(
            "nsenter --mount=$NS -- sh -c \"grep -q \\\" {apex} \\\" /proc/self/mounts || mount --bind {store} {apex}\""
        ));
        let script = format!(
            "T=/data/local/tmp/simee-ca; rm -rf $T; mkdir -p $T; \
             grep -q \" {store} \" /proc/mounts || rm -f {ADDED}; \
             cp {store}/* $T/ 2>/dev/null; \
             [ -d {apex} ] && cp {apex}/* $T/ 2>/dev/null; \
             printf \"%s\" \"{pem}\" > $T/{name}; \
             grep -q \" {store} \" /proc/mounts || mount -t tmpfs tmpfs {store} || exit 1; \
             cp $T/* {store}/ && chown root:root {store}/* && chmod 644 {store}/* && chcon u:object_r:system_file:s0 {store} {store}/* || exit 1; \
             rm -rf $T; {bind}; \
             grep -qx {name} {ADDED} 2>/dev/null || echo {name} >> {ADDED}; chmod 644 {ADDED}; \
             [ -e {store}/{name} ] && echo {OK}"
        );
        as_root(self, &format!("install system {name}"), &script).map(|_| ())
    }

    /// Removes the CA file `name` that [`Adb::trust_ca`] added. When it was the last one simee
    /// added (or [`ADDED`] is gone: an install from before the list existed), the mounts go too:
    /// the APEX bind mounts in every process's mount namespace that has one (not only zygote's
    /// children: an app_zygote's or webview_zygote's child copied the bind when it forked), then
    /// the tmpfs over the system store, so the guest's stores are the image's again. It succeeds
    /// only when the CA file is gone from the system store and, once the mounts went, no process
    /// still sees a bind over the APEX store.
    pub fn distrust_ca(&self, name: &str) -> Result<(), String> {
        if !valid_name(name) {
            return Err("not a CA file name simee made".into());
        }
        let (store, apex) = (SYSTEM_STORE, APEX_STORE);
        let unbind = format!(
            "for C in /proc/[0-9]*; do \
               grep -q \" {apex} \" $C/mounts 2>/dev/null || continue; \
               nsenter --mount=$C/ns/mnt -- sh -c \"while grep -q \\\" {apex} \\\" /proc/self/mounts; do umount {apex} || break; done\"; \
             done"
        );
        let check = format!("for C in /proc/[0-9]*; do grep -q \" {apex} \" $C/mounts 2>/dev/null && left=1; done");
        let script = format!(
            "left=0; \
             grep -q \" {store} \" /proc/mounts && rm -f {store}/{name}; \
             if [ -f {ADDED} ]; then grep -vx {name} {ADDED} > {ADDED}.n; mv {ADDED}.n {ADDED}; fi; \
             if [ ! -s {ADDED} ]; then \
               {unbind}; \
               n=0; while grep -q \" {store} \" /proc/mounts && [ $n -lt 8 ]; do umount {store} || break; n=$((n+1)); done; \
               rm -rf /data/local/tmp/simee-ca {ADDED}; \
               {check}; \
             fi; \
             [ ! -e {store}/{name} ] && [ $left = 0 ] && echo {OK}"
        );
        as_root(self, &format!("remove system {name}"), &script).map(|_| ())
    }

    /// Whether the guest's system store has the CA file `name` now.
    pub fn trusts_ca(&self, name: &str) -> Result<bool, String> {
        if !valid_name(name) {
            return Err("not a CA file name simee made".into());
        }
        let out = self.shell(&format!("ls {SYSTEM_STORE}/{name} 2>/dev/null"), self.deadlines.query).unwrap_or_default();
        Ok(out.contains(name))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use crate::testing::AdbRig;

    const PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIBszCCAVmgAwIBAgIU\n-----END CERTIFICATE-----\n";

    #[test]
    fn the_ca_goes_in_and_comes_out_and_the_proxy_is_set_and_cleared() {
        let rig = AdbRig::new("inspect");
        let adb = rig.adb("emulator-5584");
        adb.trust_ca("1a2b3c4d.0", PEM).expect("trust");
        assert!(adb.trusts_ca("1a2b3c4d.0").expect("trusts"));
        adb.set_http_proxy(Some(("10.0.2.2", 41_234))).expect("proxy");
        assert_eq!(adb.http_proxy().expect("read").as_deref(), Some("10.0.2.2:41234"));
        adb.set_http_proxy(None).expect("clear");
        assert_eq!(adb.http_proxy().expect("read"), None);
        adb.distrust_ca("1a2b3c4d.0").expect("distrust");
        assert!(!adb.trusts_ca("1a2b3c4d.0").expect("trusts"));
        let calls = rig.fake.calls();
        assert!(calls.iter().any(|c| c.contains("mount -t tmpfs tmpfs /system/etc/security/cacerts")), "{calls:?}");
        assert!(calls.iter().any(|c| c.contains("/apex/com.android.conscrypt/cacerts")), "Android 14's store too");
        assert!(calls.contains(&"shell settings put global http_proxy :0".to_owned()), "{calls:?}");
        // Removal reaches every process's namespace and checks the APEX store too.
        let remove = calls.iter().find(|c| c.contains("@simee-ca:remove")).expect("remove");
        assert!(remove.contains("for C in /proc/[0-9]*; do grep -q \" /apex/com.android.conscrypt/cacerts \" $C/mounts"), "{remove}");
        assert!(remove.contains("[ $left = 0 ] && echo @simee-ca:ok"), "{remove}");
        assert!(!remove.contains("PPid"), "not only zygote's direct children: {remove}");
    }

    /// Two CAs added to the system store (inspection's and one `cert_install` added): removing
    /// one leaves the other trusted and the tmpfs mounted; removing the last takes the mounts
    /// away, so the store is the image's again.
    #[test]
    fn added_cas_share_the_tmpfs_until_the_last_goes() {
        let rig = AdbRig::new("inspect-two");
        let adb = rig.adb("emulator-5584");
        rig.fake.ca_file("ca.img", "0a0b0c0d.0", PEM.as_bytes());
        adb.trust_ca("1a2b3c4d.0", PEM).expect("trust");
        adb.trust_ca("2b3c4d5e.0", PEM).expect("trust another");
        assert_eq!(rig.fake.ca_names("ca.ovl"), ["0a0b0c0d.0", "1a2b3c4d.0", "2b3c4d5e.0"], "the image's CAs and both added");
        adb.distrust_ca("1a2b3c4d.0").expect("distrust one");
        assert!(!adb.trusts_ca("1a2b3c4d.0").expect("trusts") && adb.trusts_ca("2b3c4d5e.0").expect("trusts"));
        assert!(rig.fake.ca_trusted(), "the other is still there");
        adb.distrust_ca("2b3c4d5e.0").expect("distrust the last");
        assert!(rig.fake.ca_names("ca.ovl").is_empty() && !rig.fake.ca_trusted(), "the tmpfs is gone");
        assert!(adb.trusts_ca("0a0b0c0d.0").expect("trusts"), "the image's own CA, as it was");
        let calls = rig.fake.calls();
        let remove = calls.iter().find(|c| c.contains("@simee-ca:remove system 1a2b3c4d.0")).expect("remove");
        assert!(remove.contains("grep -vx 1a2b3c4d.0 /data/local/tmp/simee-ca.added"), "{remove}");
        assert!(remove.contains("if [ ! -s /data/local/tmp/simee-ca.added ]; then"), "the mounts go only with the last: {remove}");
    }

    #[test]
    fn no_root_and_bad_input_are_refused_before_anything_runs_as_root() {
        let rig = AdbRig::new("inspect-noroot");
        let adb = rig.adb("emulator-5584");
        rig.fake.no_root();
        assert!(adb.trust_ca("1a2b3c4d.0", PEM).expect_err("no su").contains("google_apis"));
        assert!(adb.trust_ca("../../x", PEM).is_err());
        assert!(adb.trust_ca("1a2b3c4d.0", "-----BEGIN CERTIFICATE-----\n'; reboot; '").is_err());
        assert!(adb.distrust_ca("nope").is_err());
        assert!(!rig.fake.calls().iter().any(|c| c.contains("reboot")));
    }
}
