//! Account-free Wear OS pairing on a Play Store phone (#424, docs/design/device-links.md "Play
//! Store phones"): a user build has no `su` and no `sqlite3`, so the account-free setup
//! (`crate::wear_direct`) runs during one boot simee makes debuggable (`emu -debug-boot`,
//! `emu_avd::debug_boot`), then the phone boots normally again. What the setup writes (the
//! Phenotype override and the connection row) lives in Play services' data and survives: later
//! boots are ordinary user-build boots that serve the watch.
//!
//! [`prepare_play`] is the sequence: nothing when the phone serves already; else a debug boot,
//! `adb root`, the userdebug image's `sqlite3` pushed, [`crate::wear_direct::prepare_as`] with
//! [`Tools::DEBUG_BOOT`], a `sync`, and a normal boot, which is attempted even when the debug boot
//! or a step fails. The
//! reboots go through [`Reboots`], so the sequence is tested with a fake.

use std::path::{Path, PathBuf};
use std::time::Duration;

use sim_guest::wear::COMPANION_PORT;
use sim_guest::wear_direct::{self as direct, PlayFacts};

use crate::apps::Adb;
use crate::wear_direct::{Pace, Prepared, Tools, prepare_as};
use crate::{Android, Device};

/// How long each of the setup's two boots may take.
pub const BOOT_WAIT: Duration = Duration::from_secs(240);
/// How long [`prepare_play`] looks for a phone that serves already.
const PROBE: Duration = Duration::from_secs(10);
/// How long a stopping emulator may take to go (it syncs its disks) and stay listed as running.
const GONE_WAIT: Duration = Duration::from_secs(90);

/// Restarts the phone: stops it and boots it again, debuggable or not.
pub trait Reboots {
    /// adb for the phone once it has booted again, with `emu -debug-boot` when `debug`.
    fn reboot(&mut self, debug: bool) -> Result<Adb, String>;
    /// Why the phone can't be set up across reboots, asked before the first one: `None` when it can.
    fn refusal(&self) -> Option<String> {
        None
    }
}

/// What [`prepare_play`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlayPrepared {
    /// The phone already served (an earlier setup): nothing was rebooted.
    pub already: bool,
    /// What the setup did during the debug boot.
    pub prepared: Prepared,
    /// The phone was booted twice: debuggable, then normally.
    pub rebooted: bool,
}

/// Whether Play services on the phone listens on 5601, nudged once (a broadcast it receives starts
/// it) when it doesn't yet: a phone set up before serves after any boot.
pub fn serving(phone: &Adb, pace: Pace) -> bool {
    let listens = || phone.listening().is_ok_and(|ports| ports.contains(&COMPANION_PORT));
    if listens() {
        return true;
    }
    let _ = phone.shell(sim_guest::wear::STATUS_COMMAND, phone.deadlines.query);
    let deadline = std::time::Instant::now() + pace.wait;
    while std::time::Instant::now() < deadline {
        std::thread::sleep(pace.poll);
        if listens() {
            return true;
        }
    }
    false
}

/// What a Play phone has for the account-free setup. `companion` is the package of the watch's
/// companion app; `sysdir` the phone's system image, whose userdebug sibling a debug boot needs.
pub fn play_facts(phone: &Adb, companion: &str, sysdir: Option<&Path>, pace: Pace) -> Result<PlayFacts, String> {
    let gms = phone.package_version(sim_guest::wear::GMS_PACKAGE)?.installed();
    let module = phone
        .run(&["shell", direct::MODULE_COMMAND], phone.deadlines.query)
        .is_ok_and(|(_, text)| text.trim().parse::<u32>().is_ok_and(|n| n > 0));
    let debug_boot = match sysdir {
        Some(dir) => emu_avd::debug_boot::userdebug_image(dir).map(|_| ()).map_err(|e| e.to_string()),
        None => Err("its system image can't be read".into()),
    };
    Ok(PlayFacts {
        companion_installed: phone.package_version(companion)?.installed(),
        gms,
        wearable_module: module,
        serving: gms && module && serving(phone, pace),
        debug_boot,
    })
}

/// The steps on the debug-booted phone: root, the pushed `sqlite3`, the setup, and its data
/// flushed to disk (Play services' databases commit without a sync, and the stop that follows
/// is not a guest shutdown).
fn on_debug_boot(phone: &Adb, sqlite: &Path, pace: Pace) -> Result<Prepared, String> {
    let query = phone.deadlines.query;
    let (_, text) = phone.run(&["root"], query)?;
    let _ = phone.run(&["wait-for-device"], pace.wait);
    let deadline = std::time::Instant::now() + pace.wait;
    while phone.shell(direct::Root::Adbd.check_command(), query).map(|t| t.trim().to_owned()).as_deref() != Ok("0") {
        if std::time::Instant::now() >= deadline {
            return Err(format!("`adb root` on {} didn't give root: {}", phone.serial, text.trim()));
        }
        std::thread::sleep(pace.poll);
    }
    let (ok, out) = phone.run(&["push", &sqlite.to_string_lossy(), direct::PUSHED_SQLITE], phone.deadlines.start)?;
    if !ok {
        return Err(format!("pushing sqlite3 to {}: {}", phone.serial, out.trim()));
    }
    phone.shell(&format!("chmod 755 {}", direct::PUSHED_SQLITE), query)?;
    let done = prepare_as(phone, pace, Tools::DEBUG_BOOT);
    let _ = phone.shell(&format!("rm -f {}; sync", direct::PUSHED_SQLITE), query);
    done
}

/// Sets a Play phone up to serve watches: see the module. `sqlite` is the userdebug image's
/// `sqlite3` on the host ([`sqlite_for`]). Once the phone has been stopped for its debug boot, a
/// normal boot is attempted whatever fails after that: the debug boot itself (it times out, or emu
/// exits), a step during it, or reaching the debug-booted phone. The error is the first failure,
/// and says whether the normal boot that followed it worked.
pub fn prepare_play(phone: &Adb, sqlite: &Path, reboots: &mut dyn Reboots, pace: Pace) -> Result<PlayPrepared, String> {
    // A phone set up before listens within seconds of a nudge.
    if serving(phone, Pace { wait: pace.wait.min(PROBE), ..pace }) {
        return Ok(PlayPrepared { already: true, ..PlayPrepared::default() });
    }
    if let Some(why) = reboots.refusal() {
        return Err(format!("{} can't be set up across a debug boot: {why}", phone.serial));
    }
    let done = match reboots.reboot(true) {
        Ok(debug) => on_debug_boot(&debug, sqlite, pace).map_err(|e| format!("setting {} up during its debug boot: {e}", phone.serial)),
        Err(e) => Err(format!("debug-booting {}: {e}", phone.serial)),
    };
    let back = reboots.reboot(false).map_err(|e| format!("booting {} normally again after its debug boot: {e}", phone.serial));
    match (done, back) {
        (Ok(prepared), Ok(_)) => Ok(PlayPrepared { already: false, prepared, rebooted: true }),
        (Err(e), Ok(_)) => Err(format!("{e} (it was booted normally again)")),
        (Err(e), Err(back)) => Err(format!("{e}; and {back}")),
        (Ok(_), Err(e)) => Err(e),
    }
}

/// The userdebug `sqlite3` for the Play image in `sysdir`, read from the matching google_apis
/// image and kept in the AVD's state directory `state`.
pub fn sqlite_for(sysdir: &Path, state: &Path) -> Result<PathBuf, String> {
    let source = emu_avd::debug_boot::userdebug_image(sysdir).map_err(|e| e.to_string())?;
    let bytes =
        emu_avd::debug_boot::system_file(&source.sysdir.join("system.img"), &[emu_avd::debug_boot::SQLITE3]).map_err(|e| e.to_string())?;
    emu_avd::private::private_dir(state).map_err(|e| format!("{}: {e}", state.display()))?;
    let path = state.join("userdebug-sqlite3");
    std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// [`Reboots`] for a running AVD: the console's `kill`, then emu again on the same console port,
/// so its adb serial stays the same, with the flags the phone was started with
/// ([`sim_guest::relaunch::carried_flags`] of its command line, #1265): a phone started with
/// `-memory`, `-cores` or `-gpu`, by simee, the stock emulator or by hand, comes back with them.
/// Before the first stop, [`Reboots::refusal`] runs that command line through emu's own parser
/// ([`Device::check_launch`]): a phone emu wouldn't start again is left running.
pub struct AvdReboots<'a> {
    pub android: &'a Android,
    pub avd: String,
    pub port: u16,
    pub timeout: Duration,
    /// What each boot adds to simee's own launch flags.
    pub flags: Vec<String>,
    /// Where [`AvdReboots::flags`] were read (`None`: nowhere, so none are carried).
    pub source: Option<sim_guest::relaunch::Source>,
}

impl<'a> AvdReboots<'a> {
    pub fn new(android: &'a Android, device: &Device) -> Result<AvdReboots<'a>, String> {
        let running = device.running()?;
        let line = android.instance_command_line(running);
        let flags = line.as_ref().map(|(argv, _)| sim_guest::relaunch::carried_flags(argv)).unwrap_or_default();
        let flags = sim_guest::relaunch::with_project_file(flags, android.pinned_in(running).as_deref());
        let source = line.map(|(_, source)| source);
        Ok(AvdReboots { android, avd: device.info.udid.clone(), port: running.console_port, timeout: BOOT_WAIT, flags, source })
    }

    /// The flags of one boot: simee's own first (`-debug-boot` when `debug`), then the phone's,
    /// so no carried flag can take simee's as its value.
    pub fn boot_flags(&self, debug: bool) -> Vec<&str> {
        debug.then_some("-debug-boot").into_iter().chain(self.flags.iter().map(String::as_str)).collect()
    }
}

impl Reboots for AvdReboots<'_> {
    fn refusal(&self) -> Option<String> {
        if sim_guest::relaunch::read_only(&self.flags) {
            return Some(format!(
                "{} runs with -read-only, which keeps every disk write in memory: what its debug boot sets up would be gone at \
                 the next boot. Start it without -read-only and link again",
                self.avd
            ));
        }
        // The debug boot's own command line, as `reboot` will run it: the normal boot after it
        // has the same words but `-debug-boot`, a switch.
        let checked = self.android.device(&self.avd).and_then(|d| d.check_launch(Some(self.port), &self.boot_flags(true)));
        let source = self.source.unwrap_or(sim_guest::relaunch::Source::Advertised);
        checked.err().map(|why| sim_guest::relaunch::unparsed(&self.avd, &self.flags, source, &why))
    }

    fn reboot(&mut self, debug: bool) -> Result<Adb, String> {
        let now = self.android.device(&self.avd)?;
        // `shutdown` waits 15 s; an emulator syncing a large user disk can take longer, which the
        // wait below covers.
        let stopping = if now.running.is_some() { now.shutdown().err() } else { None };
        // Booted while it still looks running, emu would wait on the old instance, not start one.
        let deadline = std::time::Instant::now() + GONE_WAIT;
        let stopped = loop {
            let d = self.android.device(&self.avd)?;
            if d.running.is_none() {
                break d;
            }
            if std::time::Instant::now() >= deadline {
                let why = stopping.as_deref().map_or(String::new(), |e| format!(" ({e})"));
                return Err(format!("{} still looks running {GONE_WAIT:?} after it was stopped{why}", self.avd));
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        stopped.boot_with_flags(self.android, self.timeout, Some(self.port), &self.boot_flags(debug))?;
        self.android.device(&self.avd)?.adb(self.android)
    }
}

/// Run against `testing`'s fake adb, which is unix only.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::AdbRig;

    const PHONE: &str = "emulator-5554";
    const FAST: Pace = Pace { wait: Duration::from_millis(300), poll: Duration::from_millis(5) };

    /// Reboots the fake phone: a debug boot leaves adbd unrooted (as a fresh boot does), a normal
    /// boot takes root away and stops Play services listening until nudged.
    struct FakeReboots<'a> {
        rig: &'a AdbRig,
        calls: Vec<bool>,
        fail_normal: bool,
        fail_debug: bool,
    }

    impl Reboots for FakeReboots<'_> {
        fn reboot(&mut self, debug: bool) -> Result<Adb, String> {
            self.calls.push(debug);
            self.rig.fake.wear_clear("root", PHONE);
            self.rig.fake.wear_clear("gms.listen", PHONE);
            if !debug && self.fail_normal {
                return Err("emu exited".into());
            }
            if debug && self.fail_debug {
                return Err("plat_sepolicy.cil is unreadable".into());
            }
            Ok(self.rig.adb(PHONE))
        }
    }

    fn sqlite(rig: &AdbRig) -> PathBuf {
        let p = rig.root.join("userdebug-sqlite3");
        std::fs::write(&p, b"\x7fELF").expect("sqlite");
        p
    }

    fn shells(rig: &AdbRig) -> Vec<String> {
        rig.fake.calls().iter().filter_map(|c| c.strip_prefix("shell ").map(str::to_owned)).collect()
    }

    #[test]
    fn a_play_phone_is_set_up_in_one_debug_boot_and_booted_normally_after() {
        let rig = AdbRig::new("play-prepare");
        let phone = rig.adb(PHONE);
        let mut reboots = FakeReboots { rig: &rig, calls: Vec::new(), fail_normal: false, fail_debug: false };
        let done = prepare_play(&phone, &sqlite(&rig), &mut reboots, FAST).expect("prepare");
        assert_eq!(
            done,
            PlayPrepared { already: false, prepared: Prepared { already: false, row_added: true, restarted: true }, rebooted: true }
        );
        assert_eq!(reboots.calls, [true, false], "debug boot, then a normal one");
        assert!(rig.fake.wear_has("flag", PHONE) && rig.fake.wear_has("row", PHONE) && rig.fake.wear_has("pushed", PHONE));
        let calls = shells(&rig);
        let at = |needle: &str| calls.iter().position(|c| c.contains(needle)).unwrap_or_else(|| panic!("no {needle} in {calls:?}"));
        // Root first, then the setup through adbd's root (no `su`) and the pushed sqlite3, then a sync.
        assert!(at("id -u") < at("chmod 755") && at("chmod 755") < at("FLAG_OVERRIDE"), "{calls:?}");
        assert!(
            at("FLAG_OVERRIDE") < at("simee-sqlite3 /data/data") && at("insert into") < at("rm -f /data/local/tmp/simee-sqlite3; sync")
        );
        assert!(calls.iter().all(|c| !c.starts_with("su 0")), "a Play image has no su: {calls:?}");
    }

    fn reboots_with<'a>(android: &'a Android, line: &str) -> AvdReboots<'a> {
        let argv: Vec<String> = line.split_whitespace().map(String::from).collect();
        let flags = sim_guest::relaunch::carried_flags(&argv);
        AvdReboots { android, avd: "pixel".into(), port: 5556, timeout: BOOT_WAIT, flags, source: None }
    }

    #[test]
    fn a_debug_boot_puts_its_own_flag_before_the_phones() {
        let android = Android::new(emu_avd::Env { sdk_root: None, avd_home: std::env::temp_dir().join("wd-flags-none") });
        // Started with a QEMU tail: emu would give QEMU every word after -qemu, -debug-boot too.
        let r = reboots_with(&android, "emu -avd pixel -memory 4096 -qemu -m 2048");
        assert_eq!(r.boot_flags(true), ["-debug-boot", "-memory", "4096"]);
        assert_eq!(r.boot_flags(false), ["-memory", "4096"]);
        let r = reboots_with(&android, "emu -avd pixel -cores 2 -grpc-use-token -idle-grpc-timeout 300");
        assert_eq!(r.boot_flags(true), ["-debug-boot", "-cores", "2", "-grpc-use-token", "-idle-grpc-timeout", "300"]);
    }

    #[test]
    fn a_phone_emu_would_not_start_again_is_refused_before_it_is_stopped() {
        // No such AVD here: the check fails before any reboot, and says why.
        let android = Android::new(emu_avd::Env { sdk_root: None, avd_home: std::env::temp_dir().join("wd-refuse-none") });
        let mut r = reboots_with(&android, "emu -avd pixel -cores 2");
        r.source = Some(sim_guest::relaunch::Source::ProcessTable);
        let why = r.refusal().expect("refused");
        assert!(why.starts_with("emu would not start pixel again") && why.contains("-cores 2"), "{why}");
        assert!(why.contains("process table") && why.contains("left running"), "{why}");
    }

    /// Reboots that refuse before the first one, as [`AvdReboots`] does for a `-read-only` phone.
    struct Refusing(Vec<bool>);

    impl Reboots for Refusing {
        fn reboot(&mut self, debug: bool) -> Result<Adb, String> {
            self.0.push(debug);
            Err("rebooted".into())
        }
        fn refusal(&self) -> Option<String> {
            Some("it runs with -read-only".into())
        }
    }

    #[test]
    fn a_phone_that_refuses_is_never_stopped() {
        let rig = AdbRig::new("play-refuse");
        let mut reboots = Refusing(Vec::new());
        let e = prepare_play(&rig.adb(PHONE), &sqlite(&rig), &mut reboots, FAST).expect_err("refused");
        assert!(e.contains("-read-only") && e.contains(PHONE), "{e}");
        assert!(reboots.0.is_empty(), "not even the normal boot: it was never stopped");
    }

    #[test]
    fn a_phone_that_serves_already_is_not_rebooted() {
        let rig = AdbRig::new("play-already");
        rig.fake.wear("flag", PHONE, "");
        rig.fake.wear("row", PHONE, "");
        let phone = rig.adb(PHONE);
        let mut reboots = FakeReboots { rig: &rig, calls: Vec::new(), fail_normal: false, fail_debug: false };
        let done = prepare_play(&phone, &sqlite(&rig), &mut reboots, FAST).expect("prepare");
        assert!(done.already && !done.rebooted);
        assert!(reboots.calls.is_empty());
    }

    #[test]
    fn a_failed_setup_still_boots_the_phone_normally_and_says_what_failed() {
        let rig = AdbRig::new("play-noroot");
        rig.fake.wear("noroot", PHONE, "");
        let phone = rig.adb(PHONE);
        let mut reboots = FakeReboots { rig: &rig, calls: Vec::new(), fail_normal: false, fail_debug: false };
        let err = prepare_play(&phone, &sqlite(&rig), &mut reboots, FAST).expect_err("no root");
        assert!(err.contains("during its debug boot") && err.contains("adb root"), "{err}");
        assert!(err.contains("(it was booted normally again)"), "says the normal boot worked: {err}");
        assert_eq!(reboots.calls, [true, false], "back to a normal boot after the failure");
        assert!(!rig.fake.wear_has("row", PHONE));
    }

    #[test]
    fn a_normal_boot_that_fails_after_the_setup_is_the_error() {
        let rig = AdbRig::new("play-noboot");
        let phone = rig.adb(PHONE);
        let mut reboots = FakeReboots { rig: &rig, calls: Vec::new(), fail_normal: true, fail_debug: false };
        let err = prepare_play(&phone, &sqlite(&rig), &mut reboots, FAST).expect_err("normal boot");
        assert!(err.contains("booting emulator-5554 normally again") && err.contains("emu exited"), "{err}");
    }

    #[test]
    fn a_failed_debug_boot_still_boots_the_phone_normally() {
        let rig = AdbRig::new("play-nodebug");
        let phone = rig.adb(PHONE);
        let mut reboots = FakeReboots { rig: &rig, calls: Vec::new(), fail_normal: false, fail_debug: true };
        let err = prepare_play(&phone, &sqlite(&rig), &mut reboots, FAST).expect_err("debug boot");
        assert_eq!(reboots.calls, [true, false], "the phone was stopped, so it is booted normally again");
        assert!(err.contains("debug-booting emulator-5554: plat_sepolicy.cil is unreadable"), "{err}");
        assert!(err.contains("booted normally again"), "says the normal boot worked: {err}");
        // Both boots failing: the first failure, then the second.
        let mut reboots = FakeReboots { rig: &rig, calls: Vec::new(), fail_normal: true, fail_debug: true };
        let err = prepare_play(&phone, &sqlite(&rig), &mut reboots, FAST).expect_err("both");
        assert_eq!(reboots.calls, [true, false]);
        assert!(
            err.contains("unreadable") && err.contains("; and booting emulator-5554 normally again") && err.contains("emu exited"),
            "{err}"
        );
    }

    #[test]
    fn play_facts_read_the_companion_play_services_and_the_debug_image() {
        let rig = AdbRig::new("play-facts");
        let phone = rig.adb(PHONE);
        let f = play_facts(&phone, sim_guest::wear::PIXEL_COMPANION, None, FAST).expect("facts");
        assert!(!f.companion_installed && f.gms && f.wearable_module && !f.serving);
        assert!(f.debug_boot.is_err(), "no image to debug-boot from");
        assert_eq!(direct::play_preflight("Pixel", &f).len(), 1);
        rig.fake.wear(&format!("pkg.{}", sim_guest::wear::PIXEL_COMPANION), PHONE, "    versionCode=1 minSdk=26\n");
        assert!(play_facts(&phone, sim_guest::wear::PIXEL_COMPANION, None, FAST).expect("facts").companion_installed);
    }
}
