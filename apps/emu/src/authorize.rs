//! The host's adb key on the first boot of an API 29/30 user image (#2295). Their adbd reads no
//! key property, so the key can't go in at boot the way `androidboot.qemu.adb.pubkey` does on
//! API 31 and newer (`emu_avd::debug_boot::first_boot_key` is the policy). Instead the first
//! boot is a debug boot (`-debug-boot`'s ramdisk, so `adb root` works and adbd checks no keys);
//! once it completes, a host thread pushes the key to `/data/misc/adb/adb_keys` as root, stores
//! `persist.sys.usb.config=adb` so the next boot starts adbd (#3554), and reboots the guest. emu's
//! reset loop then builds the next boot without the debug ramdisk, in the same process, and that
//! boot's adbd knows the key.
//!
//! adb is the SDK's binary, as `golden.rs` drives it; the key is the host's `adbkey.pub`, or the
//! pair `emu_avd::adbkey::AdbKey` makes in adb's format when there is none. Every step can run
//! again: an interrupted first boot leaves `authorize-pending` in `<avd>/simee/`, and the next
//! start debug-boots and authorizes once more (the push overwrites `adb_keys`, and its owner,
//! mode and label are set again before it is read back).

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use emu_avd::debug_boot::{ADB_KEYS, AUTHORIZE_PENDING, FirstBootKey, HostKey, authorize_pending};

/// How long the debug boot's adbd has to appear, and to come back as root after `adb root`.
const ADBD_LIMIT: Duration = Duration::from_secs(120);
/// One adb step (a push of one line, a shell, `root`, `reboot`).
const STEP_LIMIT: Duration = Duration::from_secs(30);
/// After `adb reboot` fails, how long the guest has to reset anyway before this boot is announced
/// as the completed one.
const RESET_GRACE: Duration = Duration::from_secs(10);

/// A first boot that authorizes the host's key: debug-booted until the key is in.
#[derive(Debug)]
pub struct FirstBoot {
    /// The boot being built is the debug one: cleared once the key is in (or the attempt
    /// failed), before the guest reboots.
    pending: AtomicBool,
    /// An authorization is running: a second debug boot's completion (the guest reset before the
    /// first finished) doesn't start another beside it.
    running: AtomicBool,
    /// Boots built so far ([`FirstBoot::boot_built`]): a rise after `adb reboot` is the reset.
    boots: AtomicU32,
    adb: PathBuf,
    /// The `adbkey.pub` line adbd is given.
    key: String,
    /// Where the line is staged for `adb push` (in `<avd>/simee/`).
    staged: PathBuf,
    /// [`AUTHORIZE_PENDING`]: removed once the key is read back from the device.
    marker: PathBuf,
}

/// What [`decide`] needs from the host, given so a test needs no SDK or home directory.
pub struct Host {
    /// The SDK's adb (`Env::sdk_adb`).
    pub adb: Option<PathBuf>,
    /// adb's key directory (`emu_avd::adbkey::android_dir`).
    pub android_dir: Option<PathBuf>,
}

/// Whether this boot authorizes the host's key ([`FirstBoot`]), from the policy for the image in
/// `sysdir`: on a `first_boot`, or on any boot of an AVD whose first boot didn't finish
/// ([`AUTHORIZE_PENDING`] in `state_dir`). Runs before the first boot creates user data, so the
/// marker is there before anything a retry depends on. Prints why not when the image needs it and
/// it can't be done; a read-only boot (user data thrown away at exit) and an explicit
/// `-debug-boot` are left as asked.
pub fn decide(sysdir: &Path, state_dir: &Path, first_boot: bool, read_only: bool, debug_boot: bool, host: Host) -> Option<Arc<FirstBoot>> {
    if read_only || debug_boot {
        return None;
    }
    let marker = state_dir.join(AUTHORIZE_PENDING);
    let owed = authorize_pending(state_dir);
    match emu_avd::debug_boot::first_boot_key(sysdir, first_boot || owed) {
        FirstBootKey::NotNeeded => {
            if owed {
                // The image no longer needs it (a different system image now): nothing is owed.
                let _ = std::fs::remove_file(&marker);
            }
            None
        }
        FirstBootKey::NoUserdebug(why) => {
            eprintln!("emu: warning: {why}");
            None
        }
        FirstBootKey::Authorize(_) => {
            let unauthorized = "this first boot can't authorize the host's adb key";
            let Some(adb) = host.adb else {
                eprintln!(
                    "emu: warning: {unauthorized}: the SDK has no adb (emu -provision installs platform-tools); it boots unauthorized"
                );
                return None;
            };
            let Some(dir) = host.android_dir else {
                eprintln!("emu: warning: {unauthorized}: no home directory for adb's key; it boots unauthorized");
                return None;
            };
            let key = match emu_avd::debug_boot::host_key(&dir) {
                HostKey::Public(line) => line,
                HostKey::Make => match emu_avd::adbkey::AdbKey::load_or_create(&dir) {
                    Ok(k) => {
                        eprintln!(
                            "emu: no {}: took the host's adb key from adbkey (made in adb's format if missing)",
                            dir.join("adbkey.pub").display()
                        );
                        k.public_line().to_owned()
                    }
                    Err(e) => {
                        eprintln!("emu: warning: {unauthorized}: {e}; it boots unauthorized");
                        return None;
                    }
                },
            };
            if let Err(e) = std::fs::create_dir_all(state_dir).and_then(|()| std::fs::write(&marker, b"")) {
                eprintln!("emu: warning: {}: {e}; an interrupted first boot won't authorize on the next start", marker.display());
            }
            let again = if first_boot { "" } else { " (again: the last start stopped before the key was in)" };
            eprintln!(
                "emu: first boot of an API 29/30 user image{again}: a debug boot authorizes the host's adb key in {ADB_KEYS}, then the guest reboots normally (#2295)"
            );
            Some(Arc::new(FirstBoot {
                pending: AtomicBool::new(true),
                running: AtomicBool::new(false),
                boots: AtomicU32::new(0),
                adb,
                key,
                staged: state_dir.join("adb_keys.pub"),
                marker,
            }))
        }
    }
}

/// How the authorization thread ended.
#[derive(Debug)]
enum Outcome {
    /// The key is in and `adb reboot` was accepted: the normal boot announces itself.
    Rebooted,
    /// The key is in but `adb reboot` failed or ran out of time, possibly after the guest began
    /// resetting.
    RebootFailed(String),
    /// Authorizing failed before any reboot was asked for: the debug boot is the one running.
    NotRebooted(String),
}

/// Whether the thread says `boot completed` for the debug boot: only when no reset is coming,
/// since the normal boot after a reset says it too and a launcher acts on the first one.
/// `reset_seen` says whether a boot was built after the debug one; after a failed `adb reboot` it
/// is given `grace` to happen.
fn announce_here(outcome: &Outcome, reset_seen: &dyn Fn() -> bool, grace: Duration) -> bool {
    match outcome {
        Outcome::Rebooted => false,
        Outcome::NotRebooted(_) => true,
        Outcome::RebootFailed(_) => {
            let until = Instant::now() + grace;
            loop {
                if reset_seen() {
                    return false;
                }
                if Instant::now() >= until {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(100).min(grace));
            }
        }
    }
}

impl FirstBoot {
    /// Whether the boot being built is the debug one.
    pub fn pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }

    /// A machine was built for a boot of this process (the first, or one after a guest reset).
    pub fn boot_built(&self) {
        self.boots.fetch_add(1, Ordering::SeqCst);
    }

    /// The debug boot completed after `took`: authorizes the key on device `serial` in a thread of
    /// its own, then reboots the guest. A failure says so, and says `boot completed` for the boot
    /// that is running when no reset is coming, so launchers waiting for it go on. Refused (None)
    /// while an earlier authorization still runs.
    pub fn on_boot_completed(self: &Arc<Self>, serial: String, took: Duration) -> Option<std::thread::JoinHandle<()>> {
        if self.running.swap(true, Ordering::SeqCst) {
            eprintln!("emu: the debug boot completed again while the host's adb key is still being authorized; that one goes on");
            return None;
        }
        println!("emu: debug first boot completed in {:.1}s; authorizing the host's adb key", took.as_secs_f64());
        let me = self.clone();
        let started = Instant::now().checked_sub(took).unwrap_or_else(Instant::now);
        let spawned = std::thread::Builder::new().name("adb-authorize".into()).spawn(move || {
            let t = Instant::now();
            let boot = me.boots.load(Ordering::SeqCst);
            let result = me.authorize(&serial);
            let _ = std::fs::remove_file(&me.staged);
            if result.is_ok() {
                // The key was read back: nothing is owed on the next start.
                let _ = std::fs::remove_file(&me.marker);
            }
            // Before the reboot: the next boot is built without the debug ramdisk.
            me.pending.store(false, Ordering::SeqCst);
            let outcome = match result {
                Err(e) => Outcome::NotRebooted(e),
                Ok(()) => match run(&me.adb, &["-s", &serial, "reboot"], STEP_LIMIT) {
                    Ok(_) => Outcome::Rebooted,
                    Err(e) => Outcome::RebootFailed(e),
                },
            };
            match &outcome {
                Outcome::Rebooted => eprintln!(
                    "emu: the host's adb key is in {ADB_KEYS} ({:.1}s after the debug boot completed); rebooting normally",
                    t.elapsed().as_secs_f64()
                ),
                Outcome::RebootFailed(e) => eprintln!(
                    "emu: warning: the host's adb key is in {ADB_KEYS}, but rebooting failed: {e}; this boot stays debuggable, and the next boot is authorized"
                ),
                Outcome::NotRebooted(e) => eprintln!(
                    "emu: warning: authorizing the host's adb key failed: {e}; this boot stays debuggable, and the next start tries again"
                ),
            }
            if announce_here(&outcome, &|| me.boots.load(Ordering::SeqCst) > boot, RESET_GRACE) {
                println!("emu: boot completed in {:.1}s", started.elapsed().as_secs_f64());
            }
            me.running.store(false, Ordering::SeqCst);
        });
        match spawned {
            Ok(h) => Some(h),
            Err(e) => {
                self.pending.store(false, Ordering::SeqCst);
                self.running.store(false, Ordering::SeqCst);
                eprintln!("emu: warning: authorizing the host's adb key failed: {e}; the next start tries again");
                println!("emu: boot completed in {:.1}s", took.as_secs_f64());
                None
            }
        }
    }

    /// `adb root`, the key pushed to [`ADB_KEYS`] with adbd's owner, mode and label, read back.
    fn authorize(&self, serial: &str) -> Result<(), String> {
        let adb = |args: &[&str], limit| {
            let mut all = vec!["-s", serial];
            all.extend_from_slice(args);
            run(&self.adb, &all, limit)
        };
        adb(&["wait-for-device"], ADBD_LIMIT)?;
        adb(&["root"], STEP_LIMIT)?;
        // adbd restarts as root: wait until a shell says so.
        let until = Instant::now() + ADBD_LIMIT;
        loop {
            if adb(&["shell", "id -u"], Duration::from_secs(10)).is_ok_and(|o| o.trim() == "0") {
                break;
            }
            if Instant::now() > until {
                return Err(format!("adbd didn't come back as root within {} s of `adb root`", ADBD_LIMIT.as_secs()));
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        std::fs::write(&self.staged, keys_file(&self.key)).map_err(|e| format!("{}: {e}", self.staged.display()))?;
        let staged = self.staged.to_string_lossy();
        adb(&["push", &staged, ADB_KEYS], STEP_LIMIT)?;
        let out = adb(&["shell", &install_script()], STEP_LIMIT)?;
        if !out.contains(key_blob(&self.key)) {
            return Err(format!("{ADB_KEYS} doesn't hold the key after the push"));
        }
        let out = adb(&["shell", &persist_adb_script()], STEP_LIMIT)?;
        if !persisted(&out) {
            return Err(format!("{USB_CONFIG} wasn't persisted as adb (the normal boot would start no adbd): {}", out.trim()));
        }
        Ok(())
    }
}

/// The property init turns into `sys.usb.config` at boot; adbd starts only when it holds `adb`.
const USB_CONFIG: &str = "persist.sys.usb.config";
/// Where init keeps the `persist.*` properties set at run time.
const PERSISTENT_PROPERTIES: &str = "/data/property/persistent_properties";

/// Keeps adb on for the boots after the debug one (#3554). A user image says `none` for
/// [`USB_CONFIG`], and the debuggable boot reads it as `adb` without storing it; on a plain first
/// boot system_server turns adb on near the end and init stores `adb`, but on the debug boot adb is
/// already on, so nothing is stored and the normal boot starts no adbd (`offline`). Setting it
/// stores it whatever its value; the script then prints the stored copy's name, if any.
fn persist_adb_script() -> String {
    format!("setprop {USB_CONFIG} adb && getprop {USB_CONFIG} && (grep -c {USB_CONFIG} {PERSISTENT_PROPERTIES} || true)")
}

/// Whether [`persist_adb_script`]'s output says the property is `adb` and stored.
fn persisted(out: &str) -> bool {
    let mut lines = out.lines().map(str::trim);
    lines.next() == Some("adb") && lines.next().and_then(|n| n.parse::<u32>().ok()).is_some_and(|n| n > 0)
}

/// What adbd reads: the key's line, newline-terminated.
fn keys_file(key: &str) -> String {
    format!("{}\n", key.trim())
}

/// The key itself, without its `user@host` comment.
fn key_blob(key: &str) -> &str {
    key.split_whitespace().next().unwrap_or_default()
}

/// Gives [`ADB_KEYS`] what adbd's own `adb_keys` has (`system:shell`, 0640, its SELinux label),
/// then prints it.
fn install_script() -> String {
    format!("chown system:shell {ADB_KEYS} && chmod 640 {ADB_KEYS} && restorecon {ADB_KEYS} && cat {ADB_KEYS}")
}

/// `adb ARGS`' stdout, or what went wrong: its stderr, its status, or that it ran past `limit`.
pub(crate) fn run(adb: &Path, args: &[&str], limit: Duration) -> Result<String, String> {
    let what = format!("adb {}", args.join(" "));
    let mut child = Command::new(adb)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{what}: {e}"))?;
    let drain = |r: Option<Box<dyn std::io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(mut r) = r {
                let _ = r.read_to_string(&mut s);
            }
            s
        })
    };
    let out = drain(child.stdout.take().map(|o| Box::new(o) as _));
    let err = drain(child.stderr.take().map(|e| Box::new(e) as _));
    let until = Instant::now() + limit;
    let pace = sim_core::child_wait::Pace::new(Duration::from_millis(100));
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() > until => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{what}: no answer within {} s", limit.as_secs()));
            }
            Ok(None) => pace.rest(),
            Err(e) => return Err(format!("{what}: {e}")),
        }
    };
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    if status.success() { Ok(out) } else { Err(format!("{what}: {status}: {}", err.trim())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("emu-authorize-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("scratch");
        d
    }

    /// `system-images/android-<api>/<tag>/arm64-v8a` with a `build.prop` and an empty system.img.
    fn image(sdk: &Path, api: u32, tag: &str, build_type: &str) -> PathBuf {
        let dir = sdk.join(format!("system-images/android-{api}")).join(tag).join("arm64-v8a");
        std::fs::create_dir_all(&dir).expect("image dir");
        std::fs::write(dir.join("build.prop"), format!("ro.build.type={build_type}\nro.build.version.sdk={api}\nro.build.id=X\n"))
            .expect("props");
        std::fs::write(dir.join("system.img"), b"").expect("system");
        dir
    }

    fn host(sdk: &Path, android: &Path) -> Host {
        Host { adb: Some(sdk.join("platform-tools/adb")), android_dir: Some(android.to_path_buf()) }
    }

    #[test]
    fn an_api_30_play_first_boot_authorizes_adbkey_pub() {
        let sdk = scratch("play");
        let play = image(&sdk, 30, "google_apis_playstore", "user");
        image(&sdk, 30, "google_apis", "userdebug");
        let android = sdk.join(".android");
        std::fs::create_dir_all(&android).expect("android dir");
        std::fs::write(android.join("adbkey.pub"), "QAAAAB== user@host\n").expect("pub");
        let fb = decide(&play, &sdk, true, false, false, host(&sdk, &android)).expect("authorizes");
        assert!(fb.pending(), "the first boot is the debug one");
        assert_eq!(fb.key, "QAAAAB== user@host");
        assert_eq!(fb.staged, sdk.join("adb_keys.pub"));
        assert!(sdk.join(AUTHORIZE_PENDING).exists(), "marked before the boot");
        // Not again once the key is in (the marker gone): a second boot, a read-only one, or
        // one the user debug-boots themselves.
        std::fs::remove_file(sdk.join(AUTHORIZE_PENDING)).expect("unmark");
        assert!(decide(&play, &sdk, false, false, false, host(&sdk, &android)).is_none());
        assert!(decide(&play, &sdk, true, true, false, host(&sdk, &android)).is_none());
        assert!(decide(&play, &sdk, true, false, true, host(&sdk, &android)).is_none());
        let _ = std::fs::remove_dir_all(sdk);
    }

    #[test]
    fn without_a_sibling_or_adb_the_first_boot_goes_on_unauthorized() {
        let sdk = scratch("missing");
        let play = image(&sdk, 30, "google_apis_playstore", "user");
        let android = sdk.join(".android");
        assert!(decide(&play, &sdk, true, false, false, host(&sdk, &android)).is_none(), "no google_apis sibling");
        image(&sdk, 30, "google_apis", "userdebug");
        let no_adb = Host { adb: None, android_dir: Some(android.clone()) };
        assert!(decide(&play, &sdk, true, false, false, no_adb).is_none(), "no adb to push with");
        let _ = std::fs::remove_dir_all(sdk);
    }

    #[test]
    fn with_no_adbkey_pub_the_pair_is_made_in_adbs_format() {
        let sdk = scratch("make");
        let play = image(&sdk, 29, "google_apis_playstore", "user");
        image(&sdk, 29, "google_apis", "userdebug");
        let android = sdk.join(".android");
        let fb = decide(&play, &sdk, true, false, false, host(&sdk, &android)).expect("authorizes");
        let private = std::fs::read_to_string(android.join("adbkey")).expect("adbkey made");
        assert!(private.starts_with("-----BEGIN PRIVATE KEY-----"), "PKCS#8 PEM, as adb writes it");
        let public = std::fs::read_to_string(android.join("adbkey.pub")).expect("adbkey.pub made");
        assert_eq!(public.trim(), fb.key, "the line pushed is the one adb will sign with");
        let _ = std::fs::remove_dir_all(sdk);
    }

    #[test]
    fn an_interrupted_first_boot_debug_boots_and_authorizes_on_the_next_start() {
        let sdk = scratch("retry");
        let play = image(&sdk, 30, "google_apis_playstore", "user");
        image(&sdk, 30, "google_apis", "userdebug");
        let android = sdk.join(".android");
        std::fs::create_dir_all(&android).expect("android dir");
        std::fs::write(android.join("adbkey.pub"), "QAAAAB== user@host\n").expect("pub");
        let state = sdk.join("avd/simee");
        drop(decide(&play, &state, true, false, false, host(&sdk, &android)).expect("first boot"));
        // emu died in the debug boot: user data exists now, so this start isn't a first boot.
        let retry = decide(&play, &state, false, false, false, host(&sdk, &android)).expect("retries");
        assert!(retry.pending(), "debug-booted again");
        assert!(state.join(AUTHORIZE_PENDING).exists(), "still owed until the key is read back");
        // A read-only start or -debug-boot leaves what is owed alone.
        assert!(decide(&play, &state, false, true, false, host(&sdk, &android)).is_none());
        assert!(decide(&play, &state, false, false, true, host(&sdk, &android)).is_none());
        assert!(state.join(AUTHORIZE_PENDING).exists());
        // An image that needs nothing clears a stale marker.
        let apis = sdk.join("system-images/android-30/google_apis/arm64-v8a");
        assert!(decide(&apis, &state, false, false, false, host(&sdk, &android)).is_none());
        assert!(!state.join(AUTHORIZE_PENDING).exists());
        let _ = std::fs::remove_dir_all(sdk);
    }

    #[test]
    fn boot_completed_comes_from_the_thread_only_when_no_reset_is_coming() {
        let never = || false;
        let reset = || true;
        let failed = || Outcome::RebootFailed("adb reboot: no answer within 30 s".into());
        assert!(!announce_here(&Outcome::Rebooted, &never, Duration::ZERO), "the normal boot says it");
        assert!(!announce_here(&failed(), &reset, Duration::ZERO), "the guest began resetting anyway");
        assert!(announce_here(&failed(), &never, Duration::from_millis(50)), "no reset within the grace");
        assert!(announce_here(&Outcome::NotRebooted("push".into()), &reset, Duration::ZERO), "nothing asked for a reboot");
        // A reset that lands within the grace still counts.
        let t = Instant::now();
        let soon = move || t.elapsed() > Duration::from_millis(100);
        assert!(!announce_here(&failed(), &soon, Duration::from_secs(5)));
    }

    #[cfg(unix)]
    #[test]
    fn a_second_authorize_is_refused_while_one_runs() {
        let sdk = scratch("once");
        let play = image(&sdk, 30, "google_apis_playstore", "user");
        image(&sdk, 30, "google_apis", "userdebug");
        let android = sdk.join(".android");
        std::fs::create_dir_all(&android).expect("android dir");
        std::fs::write(android.join("adbkey.pub"), "QAAAAB== user@host\n").expect("pub");
        // An adb that waits for the test's go-ahead (bounded, so a failed test can't hang it) and
        // then fails: no device, no root.
        let adb = sdk.join("adb");
        let release = sdk.join("release");
        let wait = format!("n=0\nwhile [ ! -e '{}' ] && [ $n -lt 1000 ]; do n=$((n+1)); sleep 0.01; done\nexit 1\n", release.display());
        sim_core::script::write_script(&adb, &wait);
        let fb = decide(&play, &sdk, true, false, false, Host { adb: Some(adb), android_dir: Some(android) }).expect("authorizes");
        let first = fb.on_boot_completed("emulator-5554".into(), Duration::ZERO).expect("starts");
        // The guest reset before the first finished: its next debug boot's completion is refused.
        assert!(fb.on_boot_completed("emulator-5554".into(), Duration::ZERO).is_none(), "one at a time");
        std::fs::write(&release, "").expect("release the fake adb");
        first.join().expect("thread");
        assert!(!fb.pending(), "the next boot is the normal one");
        assert!(sdk.join(AUTHORIZE_PENDING).exists(), "a failed authorization is still owed");
        let _ = std::fs::remove_dir_all(sdk);
    }

    #[test]
    fn the_pushed_file_is_the_line_and_the_check_looks_for_the_key_itself() {
        assert_eq!(keys_file("  QAAAAB== user@host \n"), "QAAAAB== user@host\n");
        assert_eq!(key_blob("QAAAAB== user@host"), "QAAAAB==");
        let script = install_script();
        for step in
            ["chown system:shell /data/misc/adb/adb_keys", "chmod 640 /data/misc/adb/adb_keys", "restorecon /data/misc/adb/adb_keys"]
        {
            assert!(script.contains(step), "{script}");
        }
    }

    #[test]
    fn adb_stays_on_for_the_normal_boot() {
        let script = persist_adb_script();
        assert!(script.starts_with("setprop persist.sys.usb.config adb && "), "{script}");
        assert!(script.contains("/data/property/persistent_properties"), "{script}");
        assert!(persisted("adb\n1\n"));
        assert!(persisted("adb\r\n2\r\n"), "a shell with a pty ends lines with CR LF");
        assert!(!persisted("adb\n0\n"), "set but not stored");
        assert!(!persisted("none\n1\n"), "stored as something else");
        assert!(!persisted("adb\n"), "no stored copy to count");
        assert!(!persisted(""));
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_or_slow_adb_step_is_an_error_naming_it() {
        let err = run(Path::new("/bin/sh"), &["-c", "echo nope >&2; exit 3"], Duration::from_secs(10)).expect_err("fails");
        assert!(err.contains("nope") && err.contains("adb -c"), "{err}");
        assert_eq!(run(Path::new("/bin/sh"), &["-c", "echo 0"], Duration::from_secs(10)).expect("runs").trim(), "0");
        let err = run(Path::new("/bin/sh"), &["-c", "sleep 5"], Duration::from_millis(200)).expect_err("slow");
        assert!(err.contains("no answer"), "{err}");
    }
}
