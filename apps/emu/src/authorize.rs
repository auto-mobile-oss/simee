//! The host's adb key on the first boot of an API 29/30 user image (#2295). Their adbd reads no
//! key property, so the key can't go in at boot the way `androidboot.qemu.adb.pubkey` does on
//! API 31 and newer (`emu_avd::debug_boot::first_boot_key` is the policy). Instead the first
//! boot is a debug boot (`-debug-boot`'s ramdisk, so `adb root` works and adbd checks no keys);
//! once it completes, a host thread pushes the key to `/data/misc/adb/adb_keys` as root and
//! reboots the guest. emu's reset loop then builds the next boot without the debug ramdisk, in
//! the same process, and that boot's adbd knows the key.
//!
//! adb is the SDK's binary, as `golden.rs` drives it; the key is the host's `adbkey.pub`, or the
//! pair sim-android's `AdbKey` makes in adb's format when there is none.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use emu_avd::debug_boot::{ADB_KEYS, FirstBootKey, HostKey};

/// How long the debug boot's adbd has to appear, and to come back as root after `adb root`.
const ADBD_LIMIT: Duration = Duration::from_secs(120);
/// One adb step (a push of one line, a shell, `root`, `reboot`).
const STEP_LIMIT: Duration = Duration::from_secs(30);

/// A first boot that authorizes the host's key: debug-booted until the key is in.
#[derive(Debug)]
pub struct FirstBoot {
    /// The boot being built is the debug one: cleared once the key is in (or the attempt
    /// failed), before the guest reboots.
    pending: AtomicBool,
    adb: PathBuf,
    /// The `adbkey.pub` line adbd is given.
    key: String,
    /// Where the line is staged for `adb push` (in `<avd>/simee/`).
    staged: PathBuf,
}

/// What [`decide`] needs from the host, given so a test needs no SDK or home directory.
pub struct Host {
    /// The SDK's adb (`Env::sdk_adb`).
    pub adb: Option<PathBuf>,
    /// adb's key directory, `~/.android`.
    pub android_dir: Option<PathBuf>,
}

/// Whether this boot authorizes the host's key ([`FirstBoot`]), from the policy for the image in
/// `sysdir`. Prints why not when the image needs it and it can't be done; a read-only boot
/// (user data thrown away at exit) and an explicit `-debug-boot` are left as asked.
pub fn decide(sysdir: &Path, state_dir: &Path, first_boot: bool, read_only: bool, debug_boot: bool, host: Host) -> Option<Arc<FirstBoot>> {
    if read_only || debug_boot {
        return None;
    }
    match emu_avd::debug_boot::first_boot_key(sysdir, first_boot) {
        FirstBootKey::NotNeeded => None,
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
                HostKey::Make => match sim_android::adb::key::AdbKey::load_or_create(&dir) {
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
            eprintln!(
                "emu: first boot of an API 29/30 user image: a debug boot authorizes the host's adb key in {ADB_KEYS}, then the guest reboots normally (#2295)"
            );
            Some(Arc::new(FirstBoot { pending: AtomicBool::new(true), adb, key, staged: state_dir.join("adb_keys.pub") }))
        }
    }
}

impl FirstBoot {
    /// Whether the boot being built is the debug one.
    pub fn pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }

    /// The debug boot completed after `took`: authorizes the key on device `serial` in a thread of
    /// its own, then reboots the guest. A failure says so, and says `boot completed` for the boot
    /// that is running, so launchers waiting for it go on.
    pub fn on_boot_completed(self: &Arc<Self>, serial: String, took: Duration) {
        println!("emu: debug first boot completed in {:.1}s; authorizing the host's adb key", took.as_secs_f64());
        let me = self.clone();
        let started = Instant::now().checked_sub(took).unwrap_or_else(Instant::now);
        let spawned = std::thread::Builder::new().name("adb-authorize".into()).spawn(move || {
            let t = Instant::now();
            let result = me.authorize(&serial);
            let _ = std::fs::remove_file(&me.staged);
            // Before the reboot: the next boot is built without the debug ramdisk.
            me.pending.store(false, Ordering::SeqCst);
            match result.and_then(|()| run(&me.adb, &["-s", &serial, "reboot"], STEP_LIMIT).map(drop)) {
                Ok(()) => eprintln!(
                    "emu: the host's adb key is in {ADB_KEYS} ({:.1}s after the debug boot completed); rebooting normally",
                    t.elapsed().as_secs_f64()
                ),
                Err(e) => {
                    eprintln!("emu: warning: authorizing the host's adb key failed: {e}; this boot stays debuggable, and later boots are unauthorized (-wipe-data tries again)");
                    println!("emu: boot completed in {:.1}s", started.elapsed().as_secs_f64());
                }
            }
        });
        if let Err(e) = spawned {
            self.pending.store(false, Ordering::SeqCst);
            eprintln!("emu: warning: authorizing the host's adb key failed: {e}");
            println!("emu: boot completed in {:.1}s", took.as_secs_f64());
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
        Ok(())
    }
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
fn run(adb: &Path, args: &[&str], limit: Duration) -> Result<String, String> {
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
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() > until => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{what}: no answer within {} s", limit.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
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
        // Not again: a second boot, a read-only one, or one the user debug-boots themselves.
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
