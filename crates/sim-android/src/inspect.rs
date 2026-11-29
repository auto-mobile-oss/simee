//! What HTTPS inspection (#182) changes in a guest, over adb, as root (`su 0`, which google_apis
//! images have):
//!
//! - **Its global HTTP proxy** (`settings put global http_proxy`): the host's shaping proxy, which
//!   the guest reaches at 10.0.2.2 (the host's loopback, on simee's emu and the stock emulator).
//!   Proxy-aware clients (OkHttp, Cronet, WebView, `HttpURLConnection`) use it.
//! - **Its system CA store.** Apps targeting API 24 and later ignore user CAs, so the simee CA
//!   goes in the system store: a tmpfs is mounted over `/system/etc/security/cacerts` holding its
//!   certificates and the simee CA, and on Android 14 and later (where Conscrypt reads
//!   `/apex/com.android.conscrypt/cacerts`) that tmpfs is bind-mounted over the APEX store in
//!   zygote's mount namespace and each app's. Nothing on the image's disks changes: removing it
//!   unmounts them, and a reboot drops them.

use crate::apps::Adb;

/// The marks the scripts print, so a run is judged by what it says rather than its exit status
/// (`su` and adb disagree on those across versions).
const OK: &str = "@simee-ca:ok";
const NO_ROOT: &str = "@simee-ca:noroot";

/// A CA file name as Android's stores spell it: eight hex digits and `.0`.
fn valid_name(name: &str) -> bool {
    name.len() == 10 && name.ends_with(".0") && name[..8].bytes().all(|b| b.is_ascii_hexdigit())
}

/// A PEM certificate with nothing a shell could read as more than text.
fn valid_pem(pem: &str) -> bool {
    pem.starts_with("-----BEGIN CERTIFICATE-----")
        && pem.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b' ' | b'\n' | b'\r'))
}

/// Runs `script` as root in one shell, after `mark`; succeeds when it prints [`OK`].
fn as_root(adb: &Adb, mark: &str, script: &str) -> Result<String, String> {
    let command = format!("echo @simee-ca:{mark}; if su 0 true 2>/dev/null; then su 0 sh -c '{script}'; else echo {NO_ROOT}; fi");
    let out = adb.run(&["shell", &command], adb.deadlines.install)?.1;
    if out.contains(NO_ROOT) {
        return Err("this image has no root shell (`su`): HTTPS inspection needs a google_apis system image, not google_play".into());
    }
    if !out.contains(OK) {
        let detail: Vec<&str> = out.lines().filter(|l| !l.starts_with("@simee-ca:")).take(3).collect();
        return Err(format!("{mark} the simee CA: {}", if detail.is_empty() { "no answer".to_owned() } else { detail.join("; ") }));
    }
    Ok(out)
}

/// The shell lines that run `what` (a command taking a mount namespace path as `$NS`) in zygote's
/// mount namespace and every one of its children's, on Android 14 and later.
fn in_app_namespaces(what: &str) -> String {
    format!(
        "if [ -d /apex/com.android.conscrypt/cacerts ]; then \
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

    /// Adds the CA `pem`, as the file `name` (`<subject_hash_old>.0`), to the guest's system CA
    /// stores until reboot or [`Adb::distrust_ca`].
    pub fn trust_ca(&self, name: &str, pem: &str) -> Result<(), String> {
        if !valid_name(name) || !valid_pem(pem) {
            return Err("not a CA certificate simee made".into());
        }
        let store = "/system/etc/security/cacerts";
        let bind = in_app_namespaces(&format!(
            "nsenter --mount=$NS -- sh -c \"grep -q \\\" /apex/com.android.conscrypt/cacerts \\\" /proc/self/mounts || mount --bind {store} /apex/com.android.conscrypt/cacerts\""
        ));
        let script = format!(
            "T=/data/local/tmp/simee-ca; rm -rf $T; mkdir -p $T; \
             cp {store}/* $T/ 2>/dev/null; \
             [ -d /apex/com.android.conscrypt/cacerts ] && cp /apex/com.android.conscrypt/cacerts/* $T/ 2>/dev/null; \
             printf \"%s\" \"{pem}\" > $T/{name}; \
             grep -q \" {store} \" /proc/mounts || mount -t tmpfs tmpfs {store} || exit 1; \
             cp $T/* {store}/ && chown root:root {store}/* && chmod 644 {store}/* && chcon u:object_r:system_file:s0 {store} {store}/* || exit 1; \
             rm -rf $T; {bind}; \
             [ -e {store}/{name} ] && echo {OK}"
        );
        as_root(self, "install", &script).map(|_| ())
    }

    /// Removes what [`Adb::trust_ca`] added: the APEX bind mounts in every process's mount
    /// namespace that has one (not only zygote's children: an app_zygote's or webview_zygote's
    /// child copied the bind when it forked), then the tmpfs over the system store, so the
    /// guest's stores are the image's again. It succeeds only when the CA file is gone from the
    /// system store and no process still sees a bind over the APEX store.
    pub fn distrust_ca(&self, name: &str) -> Result<(), String> {
        if !valid_name(name) {
            return Err("not a CA file name simee made".into());
        }
        let store = "/system/etc/security/cacerts";
        let apex = "/apex/com.android.conscrypt/cacerts";
        let unbind = format!(
            "for C in /proc/[0-9]*; do \
               grep -q \" {apex} \" $C/mounts 2>/dev/null || continue; \
               nsenter --mount=$C/ns/mnt -- sh -c \"while grep -q \\\" {apex} \\\" /proc/self/mounts; do umount {apex} || break; done\"; \
             done"
        );
        let check = format!("left=0; for C in /proc/[0-9]*; do grep -q \" {apex} \" $C/mounts 2>/dev/null && left=1; done");
        let script = format!(
            "{unbind}; \
             n=0; while grep -q \" {store} \" /proc/mounts && [ $n -lt 8 ]; do umount {store} || break; n=$((n+1)); done; \
             rm -rf /data/local/tmp/simee-ca; \
             {check}; \
             [ ! -e {store}/{name} ] && [ $left = 0 ] && echo {OK}"
        );
        as_root(self, "remove", &script).map(|_| ())
    }

    /// Whether the guest's system store has the CA file `name` now.
    pub fn trusts_ca(&self, name: &str) -> Result<bool, String> {
        if !valid_name(name) {
            return Err("not a CA file name simee made".into());
        }
        let out = self.shell(&format!("ls /system/etc/security/cacerts/{name} 2>/dev/null"), self.deadlines.query).unwrap_or_default();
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
