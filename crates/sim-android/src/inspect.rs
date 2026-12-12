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
//!   and simee's mounts (source [`MOUNT_SOURCE`]; another tool's stay) go when the last one does.
//! - **Its user CA store** (`certs.rs`): `/data/misc/user/0/cacerts-added`, which only apps that
//!   opt in through their network security config trust, and Chrome, which reads no other local
//!   roots (#873).
//!
//! HTTPS inspection's CA goes in every store the guest's API level has
//! ([`sim_core::ca_trust::android_plan`]) through [`Adb::trust_inspection_ca`], which writes only
//! a store that doesn't already hold it, under a name no other CA there has, and says which files
//! it wrote; [`Adb::distrust_inspection_ca`] removes exactly those, and only while they are still
//! the simee CA's. So a CA `cert_install` (or a person, from Settings) put there stays. Without
//! root nothing can be written: inspection is refused, unless the caller asks for the manual path
//! (the certificate left in Download for the person to install).

use sim_core::ca_trust::{AndroidPlan, MANUAL_CERT_PATH, Target, android_plan, no_root_refusal};
use sim_core::cert::{Cert, Store};

use crate::apps::Adb;
use crate::certs::Listing;

/// The marks the scripts print, so a run is judged by what it says rather than its exit status
/// (`su` and adb disagree on those across versions).
pub(crate) const OK: &str = "@simee-ca:ok";
pub(crate) const NO_ROOT: &str = "@simee-ca:noroot";

pub use sim_core::ca_trust::{APEX_STORE, SYSTEM_STORE};

/// The system-store names simee added to its tmpfs, one per line. It means something only while
/// that tmpfs is mounted: a reboot drops the tmpfs but not this file, so `ADDED_BOOT` holds the
/// guest's boot id from when the list was last written. A list whose stamp isn't this boot's (or
/// has none) is stale: the listing clears it and says so, and nothing is unmounted on its say-so,
/// because whatever covers the store now (another tool's tmpfs) isn't simee's.
///
/// It lives in `/data/local/tmp`, which the shell user owns, so anything running as shell (adb, or
/// an app granted shell's access) can edit it. The worst that does: simee lists one of the image's
/// own CAs as added, so `cert_remove` (which MCP confirms) may take it out of the tmpfs copy until
/// reboot, or the tmpfs stays mounted after the last added CA goes. It can't add trust: the store
/// files only root writes. A root-only location would need its own SELinux label on every image,
/// so the list stays here (a low risk on an emulator whose shell user can already do more).
pub const ADDED: &str = "/data/local/tmp/simee-ca.added";

/// The guest's boot id (`/proc/sys/kernel/random/boot_id`) when [`ADDED`] was last written.
pub(crate) const ADDED_BOOT: &str = "/data/local/tmp/simee-ca.added.boot";

/// The source name simee mounts its tmpfs under (`mount -t tmpfs simee-ca ...`), so `/proc/mounts`
/// tells its mounts from another tool's: the tmpfs over the system store shows it, and so does
/// each APEX bind of that tmpfs (a bind keeps its source's name). Removal unmounts only mounts
/// with this source (#1837).
pub const MOUNT_SOURCE: &str = "simee-ca";

/// What the remove script prints when it left mounts over a store that aren't simee's.
pub(crate) const FOREIGN: &str = "@simee-ca:foreign";
/// What it prints when simee's own mount stayed because another covers it.
pub(crate) const COVERED: &str = "@simee-ca:covered";

/// What it prints, followed by the pids (and `store` for the system store), when simee's own mount
/// was still there after it unmounted everything it found: a process that forked from one still
/// holding the bind, or one that kept the mount busy, while the script walked `/proc` (#3188).
/// Nothing covers it: a second pass takes it.
pub(crate) const STUCK: &str = "@simee-ca:stuck";

/// What it prints when the top mount over the system store isn't simee's and still holds the CA.
pub(crate) const BLOCKED: &str = "@simee-ca:blocked";

/// The mount sources the scripts take as simee's when [`legacy_test`] holds: its own, and plain
/// `tmpfs`, the source an older simee mounted under before [`MOUNT_SOURCE`] (#1837).
const LEGACY_SOURCES: &str = "simee-ca|tmpfs";

/// A shell test (needs `$B`, the boot id) that holds when the top mount over the system store is
/// an older simee's: its source is plain `tmpfs`, no mount there is [`MOUNT_SOURCE`]'s, and
/// [`ADDED`], written this boot, names `name` (or any CA, for an install). An older simee
/// mounted its tmpfs and its APEX binds that way, so those count as simee's too (#1837).
fn legacy_test(name: Option<&str>) -> String {
    let store = SYSTEM_STORE;
    let names = match name {
        Some(n) => format!("grep -qx {n} {ADDED} 2>/dev/null"),
        None => format!("[ -s {ADDED} ]"),
    };
    format!(
        "{names} && [ \"$(cat {ADDED_BOOT} 2>/dev/null)\" = \"$B\" ] && ! grep -q \"^{MOUNT_SOURCE} {store} \" /proc/mounts \
         && grep \" {store} \" /proc/mounts | tail -n 1 | grep -q \"^tmpfs \""
    )
}

/// A shell line (needs `$R`, simee's sources) that sets `left=1` when the mounts over `path` in
/// the mounts file `mounts` hold one of simee's under another's: `$L` is the stack's sources,
/// bottom to top, and with simee's at the top stripped none of simee's may remain (#1846).
fn stack_check(mounts: &str, path: &str) -> String {
    format!(
        "L=\" $(echo $(grep \" {path} \" {mounts} 2>/dev/null | cut -d\" \" -f1)) \"; \
         echo \"$L\" | sed -E \"s/( ($R))+ $/ /\" | grep -Eq \" ($R) \" && left=1"
    )
}

/// What `cert_remove` says when [`Adb::distrust_ca`] left another tool's mount in place.
pub const FOREIGN_NOTE: &str = "another mount over the system CA store (not simee's) was left in place: simee unmounts only its own";

/// Where a guest keeps its boot id: new on every boot.
pub(crate) const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";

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
    if out.contains(BLOCKED) {
        return Err(format!(
            "CA {mark}: the top mount over {SYSTEM_STORE} isn't simee's (mounted by an older simee for a CA it no longer \
             lists, or by another tool), so simee leaves it and the CA stays trusted; reboot the device to clear it"
        ));
    }
    if let Some(line) = out.lines().find(|l| l.starts_with(STUCK)) {
        let left = line[STUCK.len()..].trim();
        return Err(format!(
            "CA {mark}: simee's own mount over {SYSTEM_STORE} or {APEX_STORE} was still there after it unmounted, in: {left} \
             (a process forked or held it during the unmount); calling again usually takes it, and if a mount stays busy, \
             rebooting the device does"
        ));
    }
    if out.contains(COVERED) {
        return Err(format!(
            "CA {mark}: another mount covers simee's over {SYSTEM_STORE} or {APEX_STORE}; simee leaves that one in place, so its own \
             stays until the other goes or the device reboots"
        ));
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

/// The order [`Adb::trust_ca`] copies the two stores into its tmpfs: the store Conscrypt reads
/// (`read`, [`sim_core::ca_trust::conscrypt_store`]) last, so its file wins a name both have.
fn merge_order(read: &str) -> (&'static str, &'static str) {
    if read == APEX_STORE { (SYSTEM_STORE, APEX_STORE) } else { (APEX_STORE, SYSTEM_STORE) }
}

/// What HTTPS inspection gives an Android guest (#873), decided before anything on it changes, so
/// the caller can record the files before they are written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InspectionTrust {
    /// The stores, or the manual path.
    pub plan: AndroidPlan,
    /// The system-store file inspection writes: `None` when a file there already holds this CA
    /// (one `cert_install` added), or on the manual path.
    pub system: Option<String>,
    /// The user-store file inspection writes: `None` when the user store already holds this CA
    /// (Settings' or `cert_install`'s), or on the manual path.
    pub user: Option<String>,
}

/// The files of `store` in `l` as (name, SHA-256); empty for one that doesn't read as a
/// certificate, so its name is still taken.
fn store_shas(l: &Listing, store: Store) -> Vec<(String, String)> {
    l.files
        .iter()
        .filter(|f| f.store == store)
        .map(|f| (f.name.clone(), Cert::parse(&f.bytes).map(|c| c.sha256).unwrap_or_default()))
        .collect()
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
    ///
    /// The tmpfs holds both stores' files. Where a name is in both, the copy from the store
    /// Conscrypt reads ([`Adb::conscrypt_store`]) wins: it goes in last, so with
    /// `system.certs.enabled` on (a CA declared through the image, #713) an APEX file with the
    /// declared CA's `<hash>.N` name never shadows it (#1819), and on a stock API 34+ image the
    /// APEX store's copy still beats the system store's older one.
    pub fn trust_ca(&self, name: &str, pem: &str) -> Result<(), String> {
        if !valid_name(name) || !valid_pem(pem) {
            return Err("not a CA certificate simee can install".into());
        }
        let (store, apex) = (SYSTEM_STORE, APEX_STORE);
        let (first, last) = merge_order(self.conscrypt_store()?);
        let src = MOUNT_SOURCE;
        // `$R`: the sources that are simee's here, an older simee's `tmpfs` too when the tmpfs
        // over the system store is one of its (#1837): the CA joins that tmpfs, and its binds
        // (which show `tmpfs`) count as simee's. A bind goes on top of whatever covers the APEX
        // store unless simee's is already the top one there (a namespace that forked after the
        // bind has it).
        let bind = in_app_namespaces(&format!(
            "nsenter --mount=$NS -- sh -c \"grep \\\" {apex} \\\" /proc/self/mounts | tail -n 1 | grep -Eq \\\"^($R) \\\" || mount --bind {store} {apex}\""
        ));
        let legacy = legacy_test(None);
        let script = format!(
            "T=/data/local/tmp/simee-ca; rm -rf $T; mkdir -p $T; \
             B=$(cat {BOOT_ID}); [ \"$(cat {ADDED_BOOT} 2>/dev/null)\" = \"$B\" ] || rm -f {ADDED}; \
             R={src}; {legacy} && R=\"{LEGACY_SOURCES}\"; \
             grep -Eq \"^($R) {store} \" /proc/mounts || rm -f {ADDED}; \
             for D in {first} {last}; do [ -d $D ] && cp $D/* $T/ 2>/dev/null; done; \
             printf \"%s\" \"{pem}\" > $T/{name}; \
             grep \" {store} \" /proc/mounts | tail -n 1 | grep -Eq \"^($R) \" || mount -t tmpfs {src} {store} || exit 1; \
             cp $T/* {store}/ && chown root:root {store}/* && chmod 644 {store}/* && chcon u:object_r:system_file:s0 {store} {store}/* || exit 1; \
             rm -rf $T; {bind}; \
             grep -qx {name} {ADDED} 2>/dev/null || echo {name} >> {ADDED}; chmod 644 {ADDED}; \
             echo $B > {ADDED_BOOT}; chmod 644 {ADDED_BOOT}; \
             [ -e {store}/{name} ] && echo {OK}"
        );
        as_root(self, &format!("install system {name}"), &script).map(|_| ())
    }

    /// Removes the CA file `name` that [`Adb::trust_ca`] added. When it was the last one simee
    /// added (or [`ADDED`] is gone: an install from before the list existed), simee's mounts go
    /// too: the APEX bind mounts in every process's mount namespace that has one (not only
    /// zygote's children: an app_zygote's or webview_zygote's child copied the bind when it
    /// forked), then the tmpfs over the system store, so the guest's stores are what they were.
    /// Only mounts named [`MOUNT_SOURCE`] go, and only from the top of a store's stack: another
    /// tool's mount stays, and the answer is [`FOREIGN_NOTE`] when one does (#1837). An older
    /// simee's tmpfs (source `tmpfs`) counts as simee's when it is the top one and [`ADDED`]
    /// names the CA; any other top mount still holding the CA is an error that says to reboot,
    /// and [`ADDED`] keeps the name. It succeeds only when the CA file is gone from the system
    /// store and, once the mounts went, no process still sees one of simee's; simee's own mount
    /// under another tool's is an error that says so.
    /// A list from an earlier boot is cleared and nothing is unmounted: the mounts it described
    /// went with that boot.
    pub fn distrust_ca(&self, name: &str) -> Result<Option<&'static str>, String> {
        if !valid_name(name) {
            return Err("not a CA file name simee made".into());
        }
        let (store, apex, src) = (SYSTEM_STORE, APEX_STORE, MOUNT_SOURCE);
        // `$R`: the sources that are simee's here, an older simee's plain `tmpfs` too when its
        // tmpfs is the top one over the system store and its list names the CA (#1837). In each
        // namespace that has a simee bind, unmount from the top while the top is simee's.
        let unbind = format!(
            "for C in /proc/[0-9]*; do \
               grep -Eq \"^($R) {apex} \" $C/mounts 2>/dev/null || continue; \
               nsenter --mount=$C/ns/mnt -- sh -c \"while grep \\\" {apex} \\\" /proc/self/mounts | tail -n 1 | grep -Eq \\\"^($R) \\\"; do umount {apex} || break; done\"; \
             done"
        );
        // What still has one of simee's mounts after the unmounts: `$S`, pids and `store`. Nothing
        // covered those (that was checked first), so they are stragglers, not another's (#3188).
        let check = format!(
            "for C in /proc/[0-9]*; do \
               grep -q \"^{src} {apex} \" $C/mounts 2>/dev/null && S=\"$S ${{C#/proc/}}\"; \
               grep \" {apex} \" $C/mounts 2>/dev/null | grep -vq \"^{src} \" && foreign=1; \
             done; \
             grep -q \"^{src} {store} \" /proc/mounts && S=\"$S store\"; \
             grep \" {store} \" /proc/mounts | grep -vq \"^{src} \" && foreign=1"
        );
        // Before anything changes, when this removal would take the mounts (the last CA): a
        // store whose stack holds one of simee's mounts under another's (in any namespace, for
        // the APEX store) can't be cleared from the top, so nothing is touched (#1846). `$L` is
        // a stack's sources, bottom to top; with simee's at the top stripped, none may remain.
        let cover = format!(
            "for C in /proc/[0-9]*; do \
               grep -Eq \"^($R) {apex} \" $C/mounts 2>/dev/null || continue; \
               {}; \
             done; \
             {}",
            stack_check("$C/mounts", apex),
            stack_check("/proc/mounts", store)
        );
        let legacy = legacy_test(Some(name));
        // The list and the store change only once every check passed: a CA simee can't take
        // out stays listed and in place, so a retry still knows it as simee's.
        let script = format!(
            "left=0; foreign=0; stale=0; top=0; blocked=0; last=0; S=; R={src}; B=$(cat {BOOT_ID}); \
             if [ -f {ADDED} ] && [ \"$(cat {ADDED_BOOT} 2>/dev/null)\" != \"$B\" ]; then stale=1; rm -f {ADDED} {ADDED_BOOT}; fi; \
             {legacy} && R=\"{LEGACY_SOURCES}\"; \
             grep \" {store} \" /proc/mounts | tail -n 1 | grep -Eq \"^($R) \" && top=1; \
             if [ $stale = 0 ] && [ $top = 0 ] && grep -q \" {store} \" /proc/mounts; then \
               if grep -q \"^{src} {store} \" /proc/mounts; then left=1; elif [ -e {store}/{name} ]; then blocked=1; fi; \
             fi; \
             if [ $stale = 0 ] && {{ [ ! -s {ADDED} ] || ! grep -vqx {name} {ADDED}; }}; then last=1; fi; \
             if [ $last = 1 ] && [ $left = 0 ] && [ $blocked = 0 ]; then {cover}; fi; \
             [ $stale = 0 ] && [ $top = 1 ] && [ $left = 0 ] && rm -f {store}/{name}; \
             if [ -f {ADDED} ] && [ $left = 0 ] && [ $blocked = 0 ]; then grep -vx {name} {ADDED} > {ADDED}.n; mv {ADDED}.n {ADDED}; fi; \
             if [ $last = 1 ] && [ $left = 0 ] && [ $blocked = 0 ]; then \
               {unbind}; \
               n=0; while [ $n -lt 8 ] && grep \" {store} \" /proc/mounts | tail -n 1 | grep -Eq \"^($R) \"; do \
                 umount {store} || break; n=$((n+1)); \
               done; \
               rm -rf /data/local/tmp/simee-ca {ADDED} {ADDED_BOOT}; \
               {check}; \
               [ $foreign = 1 ] && echo {FOREIGN}; \
               [ -n \"$S\" ] && echo \"{STUCK}$S\"; \
             fi; \
             [ $left = 1 ] && echo {COVERED}; \
             [ $blocked = 1 ] && echo {BLOCKED}; \
             [ ! -e {store}/{name} ] && [ $left = 0 ] && [ -z \"$S\" ] && echo {OK}"
        );
        let mark = format!("remove system {name}");
        // A straggler (`STUCK`) is a race with a fork or a busy mount, not a cover: one more pass,
        // which finds the list gone and so takes simee's mounts again, finishes it.
        let out = match as_root(self, &mark, &script) {
            Err(e) if e.contains("was still there after it unmounted") => {
                std::thread::sleep(std::time::Duration::from_millis(500));
                as_root(self, &mark, &script)?
            }
            other => other?,
        };
        Ok(out.contains(FOREIGN).then_some(FOREIGN_NOTE))
    }

    /// The guest's boot id: new on every boot, so a record made under another one is stale.
    pub fn boot_id(&self) -> Result<String, String> {
        let out = self.shell(&format!("cat {BOOT_ID}"), self.deadlines.query)?;
        let id = out.trim();
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return Err(format!("the guest's boot id can't be read: {}", id.lines().next().unwrap_or("no answer")));
        }
        Ok(id.to_owned())
    }

    /// Whether the guest's system store has the CA file `name` now.
    pub fn trusts_ca(&self, name: &str) -> Result<bool, String> {
        if !valid_name(name) {
            return Err("not a CA file name simee made".into());
        }
        let out = self.shell(&format!("ls {SYSTEM_STORE}/{name} 2>/dev/null"), self.deadlines.query).unwrap_or_default();
        Ok(out.contains(name))
    }

    /// Where HTTPS inspection's CA `pem` goes on this guest: the stores its API level has, each
    /// under a free name (`<subject_hash_old>.<n>`, [`sim_core::cert::store_name`]) unless it is
    /// already there. Without root it is refused with what to do instead, unless `manual`.
    pub fn plan_inspection_ca(&self, pem: &str, manual: bool) -> Result<InspectionTrust, String> {
        if !valid_pem(pem) {
            return Err("not a CA certificate simee can install".into());
        }
        let cert = Cert::parse(pem.as_bytes())?;
        let l = self.ca_listing()?;
        if l.root && manual {
            return Err(
                "this image has a root shell; simee installs the CA itself; omit trust (trust: \"manual\" is for an image without root)"
                    .into(),
            );
        }
        if !l.root {
            if !manual {
                return Err(no_root_refusal());
            }
            return Ok(InspectionTrust { plan: AndroidPlan::Manual, system: None, user: None });
        }
        let plan = android_plan(self.api_level()?, true);
        let hash = cert.subject_hash_old();
        let free = |store: Store| {
            let (name, already) = sim_core::cert::store_name(&hash, &cert.sha256, &store_shas(&l, store));
            (!already).then_some(name)
        };
        let system = if plan.writes(Target::System) { free(Store::System) } else { None };
        let user = if plan.writes(Target::User) { free(Store::User) } else { None };
        Ok(InspectionTrust { plan, system, user })
    }

    /// Writes what [`Adb::plan_inspection_ca`] decided: the system store (and on Android 14 the
    /// APEX binds) through [`Adb::trust_ca`], the user store through [`Adb::trust_user_ca`]
    /// (which tells a running Chrome), or, on the manual path, the certificate at
    /// [`MANUAL_CERT_PATH`] for the person to install.
    pub fn trust_inspection_ca(&self, t: &InspectionTrust, pem: &str) -> Result<(), String> {
        if !valid_pem(pem) {
            return Err("not a CA certificate simee can install".into());
        }
        if t.plan == AndroidPlan::Manual {
            let out = self.shell(&format!("printf '%s' '{pem}' > {MANUAL_CERT_PATH} && echo {OK}"), self.deadlines.query)?;
            if !out.contains(OK) {
                return Err(format!("the simee CA couldn't be left at {MANUAL_CERT_PATH}: {}", out.trim()));
            }
            return Ok(());
        }
        if let Some(name) = &t.system {
            self.trust_ca(name, pem)?;
        }
        if let Some(name) = &t.user {
            self.trust_user_ca(name, pem)?;
        }
        Ok(())
    }

    /// Removes what [`Adb::trust_inspection_ca`] wrote: the system-store files `system` and the
    /// user-store files `user`, each only while it still holds a CA whose SHA-256 is one of
    /// `shas` (and, in the system store, while simee's list says simee added it), so a file
    /// someone replaced stays. `boot` is the guest's boot id when the files were written
    /// ([`Adb::boot_id`]; empty when unknown): under any other boot the system store's tmpfs and
    /// APEX binds are not simee's to unmount (a reboot dropped them, and what covers the store
    /// now is another tool's), so only the user store, which a reboot keeps, is touched. `manual`: the certificate left at [`MANUAL_CERT_PATH`] goes; a CA
    /// the person installed from it is theirs to remove. Answers whether a store file went.
    pub fn distrust_inspection_ca(
        &self,
        system: &[String],
        user: &[String],
        shas: &[String],
        boot: &str,
        manual: bool,
    ) -> Result<bool, String> {
        if manual {
            self.shell(&format!("rm -f {MANUAL_CERT_PATH}"), self.deadlines.query)?;
        }
        if system.is_empty() && user.is_empty() {
            return Ok(false);
        }
        let l = self.ca_listing()?;
        if !l.root {
            return Err(format!("{}: the simee CA's files can't be removed", no_root_refusal()));
        }
        let ours = |store: Store, name: &str| {
            store_shas(&l, store).into_iter().find(|(n, _)| n == name).map(|(_, sha)| shas.iter().any(|s| s.eq_ignore_ascii_case(&sha)))
        };
        let mut removed = false;
        let same_boot = !l.stale && !boot.is_empty() && l.boot_id == boot;
        for name in system.iter().filter(|_| same_boot) {
            let listed = l.added.contains(name);
            // A tmpfs over the store with no list holding the file that is still simee's CA is
            // simee's too: an install from before the list existed (what `distrust_ca` also
            // assumes). Without the file, nothing proves whose mount it is.
            let pre_list = l.overlay && l.added.is_empty();
            match ours(Store::System, name) {
                // Still the simee CA, in simee's tmpfs.
                Some(true) if listed || pre_list => {
                    let _ = self.distrust_ca(name)?;
                    removed = true;
                }
                // Gone already (cert_remove): only simee's list may still name it. Never a
                // tmpfs or APEX bind simee can't prove is its own.
                None if listed => {
                    let _ = self.distrust_ca(name)?;
                }
                // Replaced, the image's own, or gone with the tmpfs (a reboot).
                _ => {}
            }
        }
        for name in user {
            if ours(Store::User, name) == Some(true) {
                self.distrust_user_ca(name)?;
                removed = true;
            }
        }
        Ok(removed)
    }

    /// Whether the guest still trusts one of inspection's files: the system-store files `system`
    /// or user-store files `user` holding a CA whose SHA-256 is one of `shas`. The user store is
    /// read only as root.
    pub fn trusts_inspection_ca(&self, system: &[String], user: &[String], shas: &[String]) -> Result<bool, String> {
        if system.is_empty() && user.is_empty() {
            return Ok(false);
        }
        let l = self.ca_listing()?;
        let held = |store: Store, names: &[String]| {
            store_shas(&l, store).iter().any(|(n, sha)| names.contains(n) && shas.iter().any(|s| s.eq_ignore_ascii_case(sha)))
        };
        Ok(held(Store::System, system) || held(Store::User, user))
    }
}

/// HTTPS inspection's CA through emu's system image (#713), for an AVD emu runs: no root, so a
/// Play Store image takes it, and every boot while it is declared has it (a guest reboot
/// included), until [`distrust_through_image`]. emu lays it over its in-memory copy of the system
/// partition at boot (`emu_avd::system_ca`), so the guest trusts it from its next boot on; the
/// stock emulator never reads the declaration. What the guest gets per API level is
/// [`sim_core::ca_image`]'s: the system store, and from API 34 the init script that has Conscrypt
/// read it. (Chrome reads only the user store, which this doesn't reach.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageTrust {
    /// The CA's SHA-256: what [`distrust_through_image`] takes back.
    pub sha256: String,
    /// Whether this call declared it (false: it already was).
    pub declared: bool,
}

/// What the answer says of a CA declared through the image: when the guest trusts it, and what
/// else the boot changes while it is declared.
pub const IMAGE_TRUST_NOTE: &str = "the simee CA is added to the image's system store at each boot of emu, without root: \
    the guest trusts it from its next boot (reboot it to start now) until inspection is turned off. \
    While it is declared, dm-verity is off and the device reports an unlocked boot \
    (ro.boot.verifiedbootstate=orange), which attestation and Play Integrity see; \
    on API 34 and later apps read the image's own system store instead of the updatable APEX store";

/// Declares HTTPS inspection's CA `pem` for the AVD in `avd_dir` ([`ImageTrust`]).
pub fn trust_through_image(avd_dir: &std::path::Path, pem: &str) -> Result<ImageTrust, String> {
    if !valid_pem(pem) {
        return Err("not a CA certificate simee can install".into());
    }
    let (sha256, declared) = emu_avd::system_ca::declare(avd_dir, pem)?;
    Ok(ImageTrust { sha256, declared })
}

/// Takes back the declarations of the CAs whose SHA-256s are `shas`: whether one went. The guest
/// stops trusting it at its next boot. Each must be a SHA-256 (64 hex digits, either case), checked
/// before any declaration goes, so a bad one refuses the call and takes nothing back.
pub fn distrust_through_image(avd_dir: &std::path::Path, shas: &[String]) -> Result<bool, String> {
    if shas.iter().any(|s| sim_core::ca_image::declared_sha(&sim_core::ca_image::declared_name(s)).is_none()) {
        return Err("not a CA's SHA-256 (64 hex digits)".into());
    }
    let mut removed = false;
    for sha in shas {
        removed |= emu_avd::system_ca::withdraw(avd_dir, &sha.to_ascii_lowercase())?;
    }
    Ok(removed)
}

/// Whether the AVD in `avd_dir` has one of the CAs `shas` declared for its image.
pub fn image_trusts(avd_dir: &std::path::Path, shas: &[String]) -> bool {
    emu_avd::system_ca::declared(avd_dir).0.iter().any(|c| shas.iter().any(|s| s.eq_ignore_ascii_case(&c.sha256)))
}

#[cfg(all(test, unix))]
mod tests {
    use sim_core::ca_trust::{AndroidPlan, android_plan};

    use crate::certs::tests::ROOT;
    use crate::testing::AdbRig;

    /// [`ROOT`]'s file name.
    const NAME: &str = "0297e8ef.0";

    fn sha() -> String {
        sim_core::cert::Cert::parse(ROOT.as_bytes()).expect("cert").sha256
    }

    /// The guest's boot id as the record would hold it.
    fn boot(adb: &crate::apps::Adb) -> String {
        adb.boot_id().expect("boot id")
    }

    /// Every one-line CA script the fake guest was sent parses as shell (the fake doesn't run them).
    fn assert_scripts_parse(rig: &AdbRig) {
        for c in rig.fake.calls().iter().filter(|c| c.starts_with("shell echo @simee-ca:") && !c.contains("BEGIN CERT")) {
            let c = c.strip_prefix("shell ").unwrap_or(c);
            let ok = std::process::Command::new("/bin/sh").args(["-n", "-c", c]).status().expect("sh").success();
            assert!(ok, "does not parse: {c}");
        }
    }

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
        assert!(calls.iter().any(|c| c.contains("mount -t tmpfs simee-ca /system/etc/security/cacerts")), "{calls:?}");
        assert!(calls.iter().any(|c| c.contains("/apex/com.android.conscrypt/cacerts")), "Android 14's store too");
        assert!(calls.contains(&"shell settings put global http_proxy :0".to_owned()), "{calls:?}");
        // Removal reaches every process's namespace and checks the APEX store too.
        let remove = calls.iter().find(|c| c.contains("@simee-ca:remove")).expect("remove");
        assert!(remove.contains("for C in /proc/[0-9]*; do grep -Eq \"^($R) /apex/com.android.conscrypt/cacerts \" $C/mounts"), "{remove}");
        assert!(remove.contains("[ $left = 0 ] && [ -z \"$S\" ] && echo @simee-ca:ok"), "{remove}");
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
        assert!(
            remove.contains("if [ $stale = 0 ] && { [ ! -s /data/local/tmp/simee-ca.added ] || ! grep -vqx 1a2b3c4d.0 /data/local/tmp/simee-ca.added; }; then last=1; fi"),
            "the mounts go only with the last: {remove}"
        );
    }

    /// #1819: with `system.certs.enabled` on (a CA declared through the image), the tmpfs keeps
    /// the system store's file where the APEX store has one of the same name, so an APEX
    /// `<hash>.0` never shadows the declared CA; on a stock API 34+ image the APEX store's copy
    /// wins instead, as Conscrypt read it.
    #[test]
    fn the_store_apps_read_wins_a_name_both_stores_have() {
        let rig = AdbRig::new("inspect-merge");
        let adb = rig.adb("emulator-5584");
        let other = b"-----BEGIN CERTIFICATE-----\nAPEX\n-----END CERTIFICATE-----\n";
        let installs =
            |rig: &AdbRig| -> Vec<String> { rig.fake.calls().into_iter().filter(|c| c.contains("@simee-ca:install system")).collect() };
        rig.fake.ca_file("ca.img", NAME, ROOT.as_bytes());
        rig.fake.ca_file("ca.apex", NAME, other);
        rig.fake.ca_file("ca.apex", "0a0b0c0d.0", other);
        rig.fake.put("extra-opts", b"-Dsystem.certs.enabled=true");
        adb.trust_ca("1a2b3c4d.0", PEM).expect("trust");
        assert_eq!(rig.fake.ca_names("ca.ovl"), ["0297e8ef.0", "0a0b0c0d.0", "1a2b3c4d.0"], "both stores' files and simee's");
        assert_eq!(rig.fake.ca_read("ca.ovl", NAME), ROOT.as_bytes(), "the declared CA stays");
        // A second CA copies the tmpfs (already merged) and the APEX store again: still the declared CA.
        adb.trust_ca("2b3c4d5e.0", PEM).expect("trust another");
        assert_eq!(rig.fake.ca_read("ca.ovl", NAME), ROOT.as_bytes());
        let apex_first = "for D in /apex/com.android.conscrypt/cacerts /system/etc/security/cacerts;";
        assert!(installs(&rig).iter().all(|c| c.contains(apex_first)), "{:?}", installs(&rig));
        adb.distrust_ca("1a2b3c4d.0").expect("distrust");
        adb.distrust_ca("2b3c4d5e.0").expect("distrust");
        assert!(rig.fake.ca_names("ca.ovl").is_empty());
        // As shipped: Conscrypt reads the APEX store, whose copy goes in last.
        rig.fake.put("extra-opts", b"");
        adb.trust_ca("1a2b3c4d.0", PEM).expect("trust");
        assert_eq!(rig.fake.ca_read("ca.ovl", NAME), other);
        let last = installs(&rig).pop().expect("install");
        assert!(last.contains("for D in /system/etc/security/cacerts /apex/com.android.conscrypt/cacerts;"), "{last}");
        assert_scripts_parse(&rig);
    }

    /// #1837: another tool's mount over the APEX store under simee's bind: removing the last CA
    /// takes only simee's bind and says what it left; removing again changes nothing; a foreign
    /// mount alone (no simee install) is left and reported too.
    #[test]
    fn removal_unmounts_only_simees_mounts() {
        let rig = AdbRig::new("inspect-stacked");
        let adb = rig.adb("emulator-5584");
        rig.fake.ca_mount_apex("tmpfs");
        adb.trust_ca("1a2b3c4d.0", PEM).expect("trust");
        assert_eq!(rig.fake.ca_apex_mounts(), ["tmpfs", "simee-ca"], "simee's bind goes on top of the other");
        adb.trust_ca("2b3c4d5e.0", PEM).expect("trust another");
        assert_eq!(rig.fake.ca_apex_mounts(), ["tmpfs", "simee-ca"], "once");
        assert_eq!(adb.distrust_ca("1a2b3c4d.0").expect("distrust one"), None, "the mounts stay with a CA left");
        assert_eq!(adb.distrust_ca("2b3c4d5e.0").expect("distrust the last"), Some(super::FOREIGN_NOTE));
        assert_eq!(rig.fake.ca_apex_mounts(), ["tmpfs"], "the other tool's mount stays");
        assert!(rig.fake.ca_names("ca.ovl").is_empty() && !rig.fake.ca_trusted(), "simee's tmpfs is gone");
        // Again: nothing of simee's is left to take.
        assert_eq!(adb.distrust_ca("2b3c4d5e.0").expect("again"), Some(super::FOREIGN_NOTE));
        assert_eq!(rig.fake.ca_apex_mounts(), ["tmpfs"]);
        let remove = rig.fake.calls().into_iter().rfind(|c| c.contains("@simee-ca:remove system")).expect("remove");
        assert!(
            remove.contains(
                "while grep \\\" /apex/com.android.conscrypt/cacerts \\\" /proc/self/mounts | tail -n 1 | grep -Eq \\\"^($R) \\\"; do umount"
            ),
            "only while the top mount is simee's: {remove}"
        );
        assert!(
            remove.contains("grep \" /system/etc/security/cacerts \" /proc/mounts | tail -n 1 | grep -Eq \"^($R) \"; do umount"),
            "{remove}"
        );
        assert!(!remove.contains("while grep -q \\\" /apex"), "never every mount: {remove}");
        assert_scripts_parse(&rig);

        // A foreign mount alone, no simee list: left, and the answer says so.
        let rig = AdbRig::new("inspect-foreign-alone");
        let adb = rig.adb("emulator-5584");
        rig.fake.ca_mount_apex("tmpfs");
        assert_eq!(adb.distrust_ca("1a2b3c4d.0").expect("nothing of simee's"), Some(super::FOREIGN_NOTE));
        assert_eq!(rig.fake.ca_apex_mounts(), ["tmpfs"]);
        // With no mount at all there is nothing to report.
        let rig = AdbRig::new("inspect-no-mounts");
        let adb = rig.adb("emulator-5584");
        adb.trust_ca("1a2b3c4d.0", PEM).expect("trust");
        assert_eq!(adb.distrust_ca("1a2b3c4d.0").expect("distrust"), None);
        assert!(rig.fake.ca_apex_mounts().is_empty());
    }

    /// #1837: another tool mounted over simee's bind: simee leaves both and says why it can't
    /// finish, rather than unmounting the other tool's to reach its own.
    #[test]
    fn simees_mount_under_another_is_left_with_an_error() {
        let rig = AdbRig::new("inspect-covered");
        let adb = rig.adb("emulator-5584");
        adb.trust_ca("1a2b3c4d.0", PEM).expect("trust");
        rig.fake.ca_mount_apex("tmpfs");
        let err = adb.distrust_ca("1a2b3c4d.0").expect_err("covered");
        assert!(err.contains("another mount covers simee's"), "{err}");
        assert_eq!(rig.fake.ca_apex_mounts(), ["simee-ca", "tmpfs"], "both stay");
        assert_scripts_parse(&rig);
    }

    /// #3188: a process forked while the removal walked `/proc` still has simee's bind after the
    /// unmounts. That is no other tool's cover: one more pass takes it, and when that one finds
    /// another straggler too, the error names the processes and says to call again.
    #[test]
    fn a_straggling_bind_takes_one_more_pass_and_is_named_when_it_stays() {
        let rig = AdbRig::new("inspect-stuck");
        let adb = rig.adb("emulator-5584");
        adb.trust_ca("1a2b3c4d.0", PEM).expect("trust");
        rig.fake.ca_stuck(&["4321"]);
        assert_eq!(adb.distrust_ca("1a2b3c4d.0"), Ok(None), "the second pass finishes");
        let removes = rig.fake.calls().into_iter().filter(|c| c.contains("@simee-ca:remove system")).count();
        assert_eq!(removes, 2, "one pass more");
        assert!(rig.fake.ca_apex_mounts().is_empty() && !rig.fake.ca_trusted(), "everything went");

        adb.trust_ca("1a2b3c4d.0", PEM).expect("trust again");
        rig.fake.ca_stuck(&["4321", "4322 store"]);
        let err = adb.distrust_ca("1a2b3c4d.0").expect_err("stuck twice");
        assert!(
            err.contains("simee's own mount") && err.contains("4322 store") && err.contains("calling again") && err.contains("rebooting"),
            "{err}"
        );
        assert!(!err.contains("another mount covers"), "no other mount is blamed: {err}");
        assert_eq!(adb.distrust_ca("1a2b3c4d.0"), Ok(None), "a later call finishes");
        assert_scripts_parse(&rig);
    }

    /// #1846: a foreign mount over simee's APEX bind is found before anything changes: the
    /// tmpfs over the system store, its copy of the CA and the list all stay, and once the
    /// other mount goes a retry takes everything.
    #[test]
    fn a_refusal_over_the_apex_store_changes_nothing_and_a_retry_finishes() {
        let rig = AdbRig::new("inspect-covered-apex");
        let adb = rig.adb("emulator-5584");
        adb.trust_ca("1a2b3c4d.0", PEM).expect("trust");
        rig.fake.ca_mount_apex("tmpfs");
        let err = adb.distrust_ca("1a2b3c4d.0").expect_err("covered");
        assert!(err.contains("another mount covers simee's") && err.contains(super::APEX_STORE), "{err}");
        assert_eq!(rig.fake.ca_added(), ["1a2b3c4d.0"], "the list is unchanged");
        assert!(rig.fake.ca_names("ca.ovl").contains(&"1a2b3c4d.0".to_owned()), "the system-store tmpfs and the CA stay");
        assert!(adb.trusts_ca("1a2b3c4d.0").expect("trusts"));
        assert_eq!(rig.fake.ca_apex_mounts(), ["simee-ca", "tmpfs"], "both stay");
        let remove = rig.fake.calls().into_iter().rfind(|c| c.contains("@simee-ca:remove system")).expect("remove");
        let (check, unmount) = (remove.find("sed -E").expect("the stack check"), remove.find("umount").expect("an unmount"));
        assert!(check < unmount && check < remove.find("grep -vx").expect("the list edit"), "checks come first: {remove}");
        assert!(
            remove.contains("[ $stale = 0 ] && [ $top = 1 ] && [ $left = 0 ] && rm -f /system/etc/security/cacerts/1a2b3c4d.0"),
            "the CA file goes only after the checks: {remove}"
        );
        // The other mount goes: a retry finds the CA still listed and removes everything.
        rig.fake.ca_unmount_apex();
        assert_eq!(adb.distrust_ca("1a2b3c4d.0").expect("retry"), None);
        assert!(rig.fake.ca_apex_mounts().is_empty(), "the bind went");
        assert!(rig.fake.ca_names("ca.ovl").is_empty() && !rig.fake.ca_trusted(), "and the tmpfs and the list");
        assert!(!adb.trusts_ca("1a2b3c4d.0").expect("trusts"));
        assert_scripts_parse(&rig);
    }

    /// #1846: with a CA left after this one, the mounts stay, so a foreign mount over the APEX
    /// bind doesn't stop removing the file.
    #[test]
    fn a_covered_bind_does_not_stop_a_remove_that_keeps_the_mounts() {
        let rig = AdbRig::new("inspect-covered-apex-not-last");
        let adb = rig.adb("emulator-5584");
        adb.trust_ca("1a2b3c4d.0", PEM).expect("trust");
        adb.trust_ca("2b3c4d5e.0", PEM).expect("trust another");
        rig.fake.ca_mount_apex("tmpfs");
        assert_eq!(adb.distrust_ca("1a2b3c4d.0").expect("distrust one"), None);
        assert_eq!(rig.fake.ca_added(), ["2b3c4d5e.0"]);
        assert!(!adb.trusts_ca("1a2b3c4d.0").expect("trusts") && adb.trusts_ca("2b3c4d5e.0").expect("trusts"));
        assert_eq!(rig.fake.ca_apex_mounts(), ["simee-ca", "tmpfs"]);
    }

    /// The stack check, run by a real shell over `/proc/mounts`-shaped lines: simee's mounts at
    /// the top of a stack pass (another's beneath is fine); one of simee's under another's fails.
    #[cfg(unix)]
    #[test]
    fn the_stack_check_finds_simees_mount_under_another() {
        let dir = std::env::temp_dir().join(format!("simee-stack-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let mounts = dir.join("mounts");
        let path = super::APEX_STORE;
        let check = |r: &str, sources: &[&str]| -> bool {
            let lines: String = sources.iter().map(|s| format!("{s} {path} tmpfs rw 0 0\n")).collect();
            std::fs::write(&mounts, format!("/dev/root / ext4 ro 0 0\n{lines}")).expect("mounts");
            let script = format!("left=0; R=\"{r}\"; {}; echo $left", super::stack_check(&mounts.display().to_string(), path));
            let out = std::process::Command::new("/bin/sh").args(["-c", &script]).output().expect("sh");
            String::from_utf8_lossy(&out.stdout).trim() == "1"
        };
        assert!(!check("simee-ca", &["simee-ca"]));
        assert!(!check("simee-ca", &["tmpfs", "simee-ca"]), "another beneath");
        assert!(!check("simee-ca", &["simee-ca", "simee-ca"]));
        assert!(!check("simee-ca", &[]));
        assert!(check("simee-ca", &["simee-ca", "tmpfs"]), "covered");
        assert!(check("simee-ca", &["simee-ca", "tmpfs", "simee-ca"]), "covered beneath the top");
        assert!(!check("simee-ca|tmpfs", &["tmpfs", "simee-ca"]), "an older simee's beneath its own");
        assert!(check("simee-ca|tmpfs", &["tmpfs", "other", "simee-ca"]));
        assert!(!check("simee-ca", &["simee-cab", "simee-ca"]), "whole names only");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #1837: what an older simee installed this boot (its tmpfs and binds under the source
    /// `tmpfs`, its list naming the CAs) is still simee's: an install joins that tmpfs without
    /// stacking another or forgetting the list, and removing the last CA takes it and its binds.
    #[test]
    fn an_older_simees_tmpfs_is_still_simees() {
        let rig = AdbRig::new("inspect-legacy");
        let adb = rig.adb("emulator-5584");
        adb.trust_ca("1a2b3c4d.0", PEM).expect("trust");
        rig.fake.ca_as_older_simee();
        assert_eq!(rig.fake.ca_apex_mounts(), ["tmpfs"]);
        adb.trust_ca("2b3c4d5e.0", PEM).expect("trust over the older tmpfs");
        assert_eq!(rig.fake.ca_added(), ["1a2b3c4d.0", "2b3c4d5e.0"], "the older list is kept");
        assert_eq!(rig.fake.ca_apex_mounts(), ["tmpfs"], "no second bind");
        let install = rig.fake.calls().into_iter().rfind(|c| c.contains("@simee-ca:install system")).expect("install");
        assert!(
            install.contains("R=\"simee-ca|tmpfs\"") && install.contains("grep -Eq \"^($R) /system/etc/security/cacerts \""),
            "{install}"
        );
        assert_eq!(adb.distrust_ca("1a2b3c4d.0").expect("distrust one"), None);
        assert_eq!(rig.fake.ca_added(), ["2b3c4d5e.0"]);
        assert_eq!(adb.distrust_ca("2b3c4d5e.0").expect("distrust the last"), None, "nothing foreign left");
        assert!(rig.fake.ca_apex_mounts().is_empty(), "the older binds went");
        assert!(rig.fake.ca_names("ca.ovl").is_empty() && !rig.fake.ca_trusted(), "and its tmpfs");
        let remove = rig.fake.calls().into_iter().rfind(|c| c.contains("@simee-ca:remove system")).expect("remove");
        assert!(remove.contains("grep -qx 2b3c4d5e.0 /data/local/tmp/simee-ca.added"), "only a CA the list names: {remove}");
        assert_scripts_parse(&rig);
    }

    /// #1837: a `tmpfs` over the system store that simee's list doesn't name the CA for (an
    /// install from before the list, or another tool's) is left, with a reboot hint, and the
    /// list is unchanged.
    #[test]
    fn a_tmpfs_simee_cannot_prove_is_its_own_is_left_with_a_reboot_hint() {
        let rig = AdbRig::new("inspect-legacy-unlisted");
        let adb = rig.adb("emulator-5584");
        adb.trust_ca("1a2b3c4d.0", PEM).expect("trust");
        rig.fake.ca_as_older_simee();
        rig.fake.ca_file("ca.ovl", "2b3c4d5e.0", PEM.as_bytes());
        let err = adb.distrust_ca("2b3c4d5e.0").expect_err("not listed");
        assert!(err.contains("older simee") && err.contains("reboot"), "{err}");
        assert_eq!(rig.fake.ca_added(), ["1a2b3c4d.0"], "the list is unchanged");
        assert!(rig.fake.ca_names("ca.ovl").contains(&"2b3c4d5e.0".to_owned()), "the CA stays");
        assert_eq!(rig.fake.ca_apex_mounts(), ["tmpfs"]);
        // From before the list: no list at all.
        rig.fake.forget_ca_added();
        let err = adb.distrust_ca("1a2b3c4d.0").expect_err("pre-list");
        assert!(err.contains("reboot"), "{err}");
        assert!(rig.fake.ca_names("ca.ovl").contains(&"1a2b3c4d.0".to_owned()));
        assert_scripts_parse(&rig);
    }

    /// #1837: another tool's mount over simee's tmpfs on the system store: the remove changes
    /// nothing, the list included, so a retry still knows the CA as simee's.
    #[test]
    fn a_covered_remove_keeps_the_list() {
        let rig = AdbRig::new("inspect-covered-system");
        let adb = rig.adb("emulator-5584");
        adb.trust_ca("1a2b3c4d.0", PEM).expect("trust");
        rig.fake.ca_mount_system("tmpfs");
        let err = adb.distrust_ca("1a2b3c4d.0").expect_err("covered");
        assert!(err.contains("another mount covers simee's"), "{err}");
        assert_eq!(rig.fake.ca_added(), ["1a2b3c4d.0"], "the list is unchanged");
        assert!(rig.fake.ca_names("ca.ovl").contains(&"1a2b3c4d.0".to_owned()));
        assert_eq!(rig.fake.ca_apex_mounts(), ["simee-ca"], "the bind stays");
        let remove = rig.fake.calls().into_iter().rfind(|c| c.contains("@simee-ca:remove system")).expect("remove");
        assert!(
            remove.contains("if [ -f /data/local/tmp/simee-ca.added ] && [ $left = 0 ] && [ $blocked = 0 ]; then grep -vx"),
            "the list changes after the top check: {remove}"
        );
        assert_scripts_parse(&rig);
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

    /// Inspection on API 36 (#873): the system store with the APEX binds, and the user store,
    /// which Chrome reads, told it changed. Off takes back both files.
    #[test]
    fn inspection_writes_every_store_and_takes_back_what_it_wrote() {
        let rig = AdbRig::new("inspect-stores");
        let adb = rig.adb("emulator-5584");
        let t = adb.plan_inspection_ca(ROOT, false).expect("plan");
        assert_eq!(t.plan, android_plan(36, true));
        assert_eq!((t.system.as_deref(), t.user.as_deref()), (Some("0297e8ef.0"), Some("0297e8ef.0")));
        adb.trust_inspection_ca(&t, ROOT).expect("trust");
        assert_eq!((rig.fake.ca_names("ca.ovl"), rig.fake.ca_names("ca.user")), (vec![NAME.to_owned()], vec![NAME.to_owned()]));
        let log = rig.fake.calls().join("\n");
        assert!(log.contains("@simee-ca:install system 0297e8ef.0") && log.contains("@simee-ca:install user 0297e8ef.0"), "{log}");
        assert!(log.contains("am broadcast -a android.security.action.TRUST_STORE_CHANGED"), "Chrome is told: {log}");
        let (sys, user) = (vec![NAME.to_owned()], vec![NAME.to_owned()]);
        assert!(adb.trusts_inspection_ca(&sys, &user, &[sha()]).expect("trusts"));
        assert!(!adb.trusts_inspection_ca(&sys, &user, &["00".repeat(32)]).expect("trusts"), "another CA's SHA");
        assert!(adb.distrust_inspection_ca(&sys, &user, &[sha()], &boot(&adb), false).expect("distrust"));
        assert!(rig.fake.ca_names("ca.ovl").is_empty() && rig.fake.ca_names("ca.user").is_empty() && !rig.fake.ca_trusted());
        // Before Android 14 nothing is bound over the APEX store.
        rig.fake.put("sdk", b"33\n");
        assert_eq!(adb.plan_inspection_ca(ROOT, false).expect("plan").plan, android_plan(33, true));
    }

    /// A tmpfs over the system store with no added list (a build from before #769 crashed): it
    /// is simee's, so off removes the CA and the mounts rather than answering "nothing removed".
    #[test]
    fn off_removes_what_a_build_from_before_the_added_list_left() {
        let rig = AdbRig::new("inspect-nolist");
        let adb = rig.adb("emulator-5584");
        adb.trust_ca(NAME, ROOT).expect("trust");
        rig.fake.forget_ca_added();
        assert!(rig.fake.ca_names("ca.ovl") == [NAME]);
        let sys = vec![NAME.to_owned()];
        assert!(adb.distrust_inspection_ca(&sys, &[], &[sha()], &boot(&adb), false).expect("off"), "answers truthfully");
        assert!(rig.fake.ca_names("ca.ovl").is_empty(), "the tmpfs is gone");
        // A tmpfs with a list that doesn't name the file still leaves it (someone else's).
        adb.trust_ca("1a2b3c4d.0", PEM).expect("another");
        rig.fake.ca_file("ca.ovl", NAME, ROOT.as_bytes());
        assert!(!adb.distrust_inspection_ca(&sys, &[], &[sha()], &boot(&adb), false).expect("off"), "not in a non-empty list");
        assert!(rig.fake.ca_names("ca.ovl").contains(&NAME.to_owned()));
    }

    /// Inspection on, `cert_remove` takes the files, then another tool mounts its own tmpfs over
    /// the store (no list): off leaves that mount alone, and so does `inspect_on`'s undo.
    #[test]
    fn off_never_unmounts_a_tmpfs_simee_cannot_prove_its_own() {
        let rig = AdbRig::new("inspect-foreign");
        let adb = rig.adb("emulator-5584");
        adb.trust_ca(NAME, ROOT).expect("trust");
        // cert_remove: the file and the last list entry go (and with them simee's mount).
        adb.distrust_ca(NAME).expect("cert_remove");
        // A foreign tool's tmpfs, holding its own CA, no simee list.
        rig.fake.ca_file("ca.ovl", "aaaaaaaa.0", PEM.as_bytes());
        let sys = vec![NAME.to_owned()];
        assert!(!adb.distrust_inspection_ca(&sys, &[], &[sha()], &boot(&adb), false).expect("off"));
        assert_eq!(rig.fake.ca_names("ca.ovl"), ["aaaaaaaa.0"], "the foreign mount stays");
        // inspect_on's undo is the same call.
        assert!(!adb.distrust_inspection_ca(&sys, &[], &[sha()], &boot(&adb), false).expect("undo"));
        assert_eq!(rig.fake.ca_names("ca.ovl"), ["aaaaaaaa.0"]);
    }

    /// Inspection on, the guest reboots (its tmpfs goes, simee's list in /data stays, the boot id
    /// changes), another tool mounts its own tmpfs (holding the simee CA too, as a tool that copies
    /// the user CAs does): off, from the boot the record names, leaves that mount alone, clears the
    /// stale list and still takes the user store's file back.
    #[test]
    fn off_after_a_reboot_never_unmounts_a_tmpfs_another_tool_mounted() {
        let rig = AdbRig::new("inspect-reboot");
        let adb = rig.adb("emulator-5584");
        let t = adb.plan_inspection_ca(ROOT, false).expect("plan");
        adb.trust_inspection_ca(&t, ROOT).expect("on");
        let recorded = boot(&adb);
        let (sys, user) = (vec![NAME.to_owned()], vec![NAME.to_owned()]);
        rig.fake.drop_ca_tmpfs();
        assert_ne!(boot(&adb), recorded, "the guest booted again");
        rig.fake.ca_file("ca.ovl", NAME, ROOT.as_bytes());
        rig.fake.ca_file("ca.ovl", "aaaaaaaa.0", PEM.as_bytes());
        assert!(adb.distrust_inspection_ca(&sys, &user, &[sha()], &recorded, false).expect("off"), "the user store's file went");
        assert_eq!(rig.fake.ca_names("ca.ovl"), [NAME, "aaaaaaaa.0"], "the other tool's mount stays");
        assert!(rig.fake.ca_names("ca.user").is_empty());
        assert!(!rig.fake.ca_trusted(), "the stale list is cleared");
        // Again, now the list is gone: still not simee's to unmount.
        assert!(!adb.distrust_inspection_ca(&sys, &[], &[sha()], &recorded, false).expect("off again"));
        assert_eq!(rig.fake.ca_names("ca.ovl"), [NAME, "aaaaaaaa.0"]);
        // An unknown boot (a record from before the stamp) is not proof either.
        assert!(!adb.distrust_inspection_ca(&sys, &[], &[sha()], "", false).expect("unstamped"));
        assert_eq!(rig.fake.ca_names("ca.ovl"), [NAME, "aaaaaaaa.0"]);
        let calls = rig.fake.calls();
        assert!(!calls.iter().any(|c| c.contains("@simee-ca:remove system")), "no system removal ran: {calls:?}");
        assert_scripts_parse(&rig);
    }

    /// `cert_remove` itself (`distrust_ca`) after a reboot clears the stale list and leaves
    /// another tool's mount; and a list from this boot is still honored.
    #[test]
    fn removing_a_ca_after_a_reboot_leaves_another_tools_mount() {
        let rig = AdbRig::new("inspect-reboot-remove");
        let adb = rig.adb("emulator-5584");
        adb.trust_ca(NAME, ROOT).expect("trust");
        rig.fake.drop_ca_tmpfs();
        rig.fake.ca_file("ca.ovl", "aaaaaaaa.0", PEM.as_bytes());
        adb.distrust_ca(NAME).expect("nothing of simee's to remove");
        assert_eq!(rig.fake.ca_names("ca.ovl"), ["aaaaaaaa.0"], "the other tool's mount stays");
        assert!(!rig.fake.ca_trusted());
        let remove = rig.fake.calls().into_iter().find(|c| c.contains("@simee-ca:remove system")).expect("remove");
        assert!(remove.contains("/proc/sys/kernel/random/boot_id") && remove.contains("simee-ca.added.boot"), "{remove}");
        assert_scripts_parse(&rig);
    }

    /// A CA `cert_install` put in both stores (or a person put in the user store) is inspection's
    /// already: inspection writes nothing, and off removes nothing. A different CA holding the
    /// name inspection would take keeps it: inspection takes the next, and off removes only that.
    #[test]
    fn inspection_never_takes_a_ca_someone_else_installed() {
        let rig = AdbRig::new("inspect-owned");
        let adb = rig.adb("emulator-5584");
        adb.trust_ca(NAME, ROOT).expect("cert_install system");
        adb.trust_user_ca(NAME, ROOT).expect("cert_install user");
        let t = adb.plan_inspection_ca(ROOT, false).expect("plan");
        assert_eq!((t.system.as_deref(), t.user.as_deref()), (None, None), "both stores have it");
        adb.trust_inspection_ca(&t, ROOT).expect("nothing to write");
        assert!(!adb.distrust_inspection_ca(&[], &[], &[sha()], &boot(&adb), false).expect("off"));
        assert_eq!((rig.fake.ca_names("ca.ovl"), rig.fake.ca_names("ca.user")), (vec![NAME.to_owned()], vec![NAME.to_owned()]));
        // A recorded name whose file someone replaced stays too.
        adb.distrust_user_ca(NAME).expect("clear");
        rig.fake.ca_file("ca.user", NAME, b"not the simee CA");
        let t = adb.plan_inspection_ca(ROOT, false).expect("plan");
        assert_eq!(t.user.as_deref(), Some("0297e8ef.1"), "the next free name");
        adb.trust_inspection_ca(&t, ROOT).expect("trust");
        assert!(adb.distrust_inspection_ca(&[], &["0297e8ef.0".into(), "0297e8ef.1".into()], &[sha()], &boot(&adb), false).expect("off"));
        assert_eq!(rig.fake.ca_names("ca.user"), [NAME], "only inspection's file went");
        assert_eq!(rig.fake.ca_names("ca.ovl"), [NAME], "cert_install's system CA stays");
    }

    /// Through the image (#713): declared once, listed while declared, taken back by SHA-256 in
    /// any case; a PEM a shell could read as more than text, or a non-CA, is refused.
    #[test]
    fn the_image_path_declares_and_takes_back_the_ca() {
        let avd = std::env::temp_dir().join(format!("sim-android-image-ca-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&avd);
        let t = super::trust_through_image(&avd, ROOT).expect("declare");
        assert_eq!(t, super::ImageTrust { sha256: sha(), declared: true });
        assert!(!super::trust_through_image(&avd, ROOT).expect("again").declared);
        assert!(super::image_trusts(&avd, &[sha().to_uppercase()]));
        assert!(avd.join("simee/system-ca").join(format!("{}.pem", sha())).is_file());
        assert!(super::trust_through_image(&avd, "-----BEGIN CERTIFICATE-----\n'; reboot; '").is_err());
        assert!(super::trust_through_image(&avd, PEM).is_err(), "not a certificate");
        assert!(super::distrust_through_image(&avd, &[sha().to_uppercase()]).expect("withdraw"));
        assert!(!super::distrust_through_image(&avd, &[sha()]).expect("gone"));
        assert!(!super::image_trusts(&avd, &[sha()]));
        let _ = std::fs::remove_dir_all(avd);
    }

    /// A string that isn't a SHA-256 (a path climbing out of `system-ca`) is refused before any
    /// declaration goes, even after a valid one in the same call.
    #[test]
    fn the_image_path_takes_back_only_by_sha256() {
        let avd = std::env::temp_dir().join(format!("sim-android-image-ca-shape-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&avd);
        super::trust_through_image(&avd, ROOT).expect("declare");
        std::fs::write(avd.join("x.pem"), "keep").expect("outside");
        for bad in ["../../x", "x", ""] {
            let err = super::distrust_through_image(&avd, &[sha(), bad.into()]).expect_err(bad);
            assert!(err.contains("SHA-256"), "{bad}: {err}");
        }
        assert!(avd.join("x.pem").is_file(), "nothing outside the directory is touched");
        assert!(super::image_trusts(&avd, &[sha()]), "the valid one in the refused call stays");
        assert!(super::distrust_through_image(&avd, &[sha()]).expect("valid"));
        let _ = std::fs::remove_dir_all(avd);
    }

    /// `trust: "manual"` on an image with a root shell is refused: simee would install the CA
    /// itself, which is not what the caller (or the person confirming) was told.
    #[test]
    fn manual_trust_is_refused_on_a_root_image() {
        let rig = AdbRig::new("inspect-manual-root");
        let adb = rig.adb("emulator-5584");
        let err = adb.plan_inspection_ca(ROOT, true).expect_err("refused");
        assert!(err.contains("has a root shell") && err.contains("omit trust"), "{err}");
        assert!(adb.plan_inspection_ca(ROOT, false).is_ok());
    }

    /// Without root inspection is refused with what to do, unless the caller asks for the manual
    /// path: the certificate is left in Download, and off removes only that file.
    #[test]
    fn without_root_inspection_is_refused_unless_manual() {
        let rig = AdbRig::new("inspect-manual");
        let adb = rig.adb("emulator-5584");
        rig.fake.no_root();
        let err = adb.plan_inspection_ca(ROOT, false).expect_err("refused");
        assert!(err.contains("google_apis") && err.contains("trust: \"manual\""), "{err}");
        let t = adb.plan_inspection_ca(ROOT, true).expect("manual");
        assert_eq!((t.plan, t.system, t.user), (AndroidPlan::Manual, None, None));
        adb.trust_inspection_ca(&adb.plan_inspection_ca(ROOT, true).expect("manual"), ROOT).expect("offered");
        assert!(rig.fake.ca_offered() && !rig.fake.ca_trusted());
        assert!(!adb.distrust_inspection_ca(&[], &[], &[sha()], &boot(&adb), true).expect("withdrawn"), "no store file was simee's");
        assert!(!rig.fake.ca_offered());
    }
}
