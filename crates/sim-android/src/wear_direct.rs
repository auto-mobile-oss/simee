//! Account-free Wear OS pairing on a rooted `google_apis` phone (#1230, docs/design/device-links.md
//! "Wear OS without a companion"): what runs over adb. The commands, the SQL and what the
//! WearableService dump says are `sim_core::wear_direct`.
//!
//! The phone is made to serve the watch itself, once: the Phenotype override that lets Play
//! services run Wear without a companion app, Play services stopped, the server row written into
//! its connection table, and Play services started again until it listens on 5601. Each step looks
//! first and does nothing that is already done, so a second [`prepare`] (a second watch on the
//! phone, a retry after a failure) changes nothing. The bridge ([`crate::wear::bridge_with`]) and
//! the watch are as with the companion; [`verify`] reads both WearableService dumps.

use std::time::Duration;

use sim_core::wear::{self, COMPANION_PORT, PairingStatus};
use sim_core::wear_direct::{self as direct, Facts, Root};

use crate::apps::Adb;
use crate::clock::{self, Scope};

/// The Play Store: when it is there the image can't be rooted.
const PLAY_STORE: &str = "com.android.vending";

/// The app a `google_apis` image installs as `com.android.vending`: not the store.
const PLAY_STORE_STUB: &str = "/LicenseChecker/";

/// How long [`prepare`] and [`verify`] wait for Play services by default: a restart takes about 40 s.
pub const WAIT: Duration = Duration::from_secs(60);
/// How often they look.
const POLL: Duration = Duration::from_millis(500);

/// How long to wait and how often to look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pace {
    pub wait: Duration,
    pub poll: Duration,
}

impl Default for Pace {
    fn default() -> Pace {
        Pace { wait: WAIT, poll: POLL }
    }
}

impl Adb {
    /// What the phone has for the account-free pairing (`sim_core::wear_direct::preflight` decides).
    pub fn direct_facts(&self) -> Result<Facts, String> {
        let query = self.deadlines.query;
        let gms = self.package_version(wear::GMS_PACKAGE)?;
        let root = self.run(&["shell", direct::ROOT_COMMAND], query).is_ok_and(|(ok, text)| ok && text.trim() == "0");
        let sqlite = self.run(&["shell", direct::SQLITE_COMMAND], query).is_ok_and(|(ok, text)| ok && !text.trim().is_empty());
        // `grep -c` exits 1 on a count of 0, so the number is read, not the status.
        let module =
            self.run(&["shell", direct::MODULE_COMMAND], query).is_ok_and(|(_, text)| text.trim().parse::<u32>().is_ok_and(|n| n > 0));
        Ok(Facts { play_store: self.has_play_store()?, gms: gms.installed(), root, sqlite, wearable_module: module })
    }

    /// `dumpsys companiondevice`: the phone's companion associations (a Glasses app's pairing,
    /// `sim_core::link::glasses_associated`).
    pub fn companion_dump(&self) -> Result<String, String> {
        self.shell("dumpsys companiondevice", self.deadlines.query)
    }

    /// Whether the phone has the Play Store. A `google_apis` image carries a stub under the Play
    /// Store's package name (`LicenseChecker`), which is not the store and doesn't stop root.
    pub fn has_play_store(&self) -> Result<bool, String> {
        if !self.package_version(PLAY_STORE)?.installed() {
            return Ok(false);
        }
        let (ok, path) = self
            .run(&["shell", "pm path com.android.vending"], self.deadlines.query)
            .map_err(|e| format!("reading the Play Store's path on {}: {e}", self.serial))?;
        if !ok {
            return Err(format!("reading the Play Store's path on {}: `pm path` failed: {}", self.serial, path.trim()));
        }
        Ok(!path.contains(PLAY_STORE_STUB))
    }

    /// The number of server rows in the phone's connection table; an error when it can't be read
    /// (Play services hasn't made the table yet).
    fn server_rows(&self, tools: Tools) -> Result<u32, String> {
        let command = direct::sqlite_command_as(tools.root, tools.sqlite, &direct::count_sql());
        let (_, text) = self.run(&["shell", &command], self.deadlines.query)?;
        direct::parse_count(&text).ok_or_else(|| format!("the connection table can't be read: {}", text.trim()))
    }

    /// The Wearable service's dump, as the connections it lists.
    pub fn wearable_dump(&self) -> Result<direct::WearableDump, String> {
        Ok(direct::parse_dump(&self.shell(&direct::dump_command(), self.deadlines.query)?))
    }

    /// The pairing status the Wearable dump amounts to.
    pub fn wearable_status(&self) -> Result<PairingStatus, String> {
        Ok(self.wearable_dump()?.status())
    }
}

/// How [`prepare_as`] reaches root and `sqlite3` on the phone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tools<'a> {
    pub root: Root,
    /// A path, or a name the guest's PATH finds.
    pub sqlite: &'a str,
}

impl Tools<'static> {
    /// A google_apis (userdebug) phone: `su 0`, and its own `sqlite3`.
    pub const SU: Tools<'static> = Tools { root: Root::Su, sqlite: "sqlite3" };
    /// A Play phone during its debug boot (`crate::wear_debug`): adbd as root, and the userdebug
    /// image's `sqlite3` pushed beside it.
    pub const DEBUG_BOOT: Tools<'static> = Tools { root: Root::Adbd, sqlite: direct::PUSHED_SQLITE };
}

/// What [`prepare`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prepared {
    /// The phone already served: the row was there and Play services listened. Nothing was stopped.
    pub already: bool,
    /// The server row was added.
    pub row_added: bool,
    /// Play services was stopped and left to start again.
    pub restarted: bool,
}

/// Waits until `done` holds, nudging Play services between looks (a broadcast it receives starts
/// it). `what` says what was waited for, in the error.
fn wait_for(phone: &Adb, pace: Pace, what: &str, mut done: impl FnMut() -> bool) -> Result<(), String> {
    let deadline = clock::now(Scope::Wait).checked_add(pace.wait).ok_or_else(|| format!("a wait of {:?} is too long", pace.wait))?;
    loop {
        if done() {
            return Ok(());
        }
        if clock::now(Scope::Wait) >= deadline {
            clock::expired();
            return Err(format!("{} didn't {what} within {:?}", phone.serial, pace.wait));
        }
        let _ = phone.shell(wear::STATUS_COMMAND, phone.deadlines.query);
        std::thread::sleep(pace.poll);
    }
}

/// Whether Play services has finished upgrading its Phenotype database (see [`prepare_as`]).
fn phenotype_ready(phone: &Adb, tools: Tools) -> bool {
    let command = direct::phenotype_ready_command_as(tools.root, tools.sqlite);
    phone.shell(&command, phone.deadlines.query).is_ok_and(|out| direct::parse_count(&out).is_some_and(|n| n > 0))
}

fn listens(phone: &Adb) -> bool {
    phone.listening().is_ok_and(|ports| ports.contains(&COMPANION_PORT))
}

/// Makes the phone's Play services serve a watch on 5601: the flag, the row, a restart. The
/// caller has run the preflight. Idempotent: with the row in place and the port open it only
/// repeats the flag's override.
pub fn prepare(phone: &Adb, pace: Pace) -> Result<Prepared, String> {
    prepare_as(phone, pace, Tools::SU)
}

/// [`prepare`] with root and `sqlite3` reached through `tools`.
pub fn prepare_as(phone: &Adb, pace: Pace, tools: Tools) -> Result<Prepared, String> {
    let query = phone.deadlines.query;
    let mut done = Prepared::default();
    phone
        .shell(&direct::flag_command_as(tools.root, true), query)
        .map_err(|e| format!("setting the Wear flag on {}: {e}", phone.serial))?;
    // The table is Play services' own: until Wear has run once it may not exist, and Wear reads
    // the flag only when Play services starts. A phone that hasn't got it is restarted once, so
    // Play services starts with the flag in force and makes it; the wait for it takes half of
    // `pace.wait`, so a table that never comes leaves the other half for nothing and the error
    // names the table.
    let mut rows = 0;
    if phone.server_rows(tools).map(|n| rows = n).is_err() {
        // On a phone whose Phenotype database is new (a fresh Play image, GMS 25.08.34), the first
        // override makes Play services upgrade that database and is lost with it: the same
        // broadcast again, once the upgrade is done, is the one that holds (seen on a device).
        // The wait for the upgrade is a quarter of `pace.wait`, and a schema that never shows
        // (it is a GMS internal) doesn't fail the setup: the broadcast goes out when it ends.
        let quarter = Pace { wait: pace.wait / 4, ..pace };
        let _ = wait_for(phone, quarter, "finish upgrading its Phenotype database", || phenotype_ready(phone, tools));
        phone
            .shell(&direct::flag_command_as(tools.root, true), query)
            .map_err(|e| format!("setting the Wear flag on {}: {e}", phone.serial))?;
        phone.shell(&direct::stop_gms_command(), query)?;
        done.restarted = true;
        let half = Pace { wait: pace.wait / 2, ..pace };
        wait_for(phone, half, "make its connection table", || phone.server_rows(tools).map(|n| rows = n).is_ok())?;
    }
    if rows > 0 && listens(phone) {
        done.already = true;
        return Ok(done);
    }
    // Stopped while the row is written, so Play services reads it at its next start.
    phone.shell(&direct::stop_gms_command(), query)?;
    done.restarted = true;
    if rows == 0 {
        let out = phone.shell(&direct::sqlite_command_as(tools.root, tools.sqlite, &direct::insert_sql()), query)?;
        if !out.trim().is_empty() {
            return Err(format!("writing the server row on {}: {}", phone.serial, out.trim()));
        }
        done.row_added = true;
    }
    wait_for(phone, pace, &format!("listen on port {COMPANION_PORT}"), || listens(phone))?;
    Ok(done)
}

/// Waits for both guests' Wearable dumps to say they are connected, the phone listing a connected
/// peer that is the watch (`node`, or the address of `watch`'s serial) and the watch listing one:
/// what `link_status` reads afterwards. Another watch's connection on the phone doesn't count.
pub fn verify(phone: &Adb, phone_name: &str, watch: &Adb, watch_name: &str, node: &str, pace: Pace) -> Result<(), String> {
    let mut last = String::new();
    let result = wait_for(phone, pace, "connect", || {
        let (p, w) = (phone.wearable_dump(), watch.wearable_dump());
        last = match (&p, &w) {
            (Ok(p), Ok(w)) if p.has_connected(node, &watch.serial) && w.any_connected() => return true,
            (Ok(p), Ok(w)) => format!(
                "{phone_name} lists {} connection(s) (none to {watch_name} up), {watch_name} {} (connected: {})",
                p.len(),
                w.len(),
                w.any_connected()
            ),
            (Err(e), _) | (_, Err(e)) => e.clone(),
        };
        false
    });
    result.map_err(|e| format!("{e} ({last})"))
}

/// What [`remove`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Removed {
    pub row_removed: bool,
    pub flag_reset: bool,
}

/// Takes the phone's serving away: the server row, and with `reset_flag` the flag's override.
/// Only for the last account-free pair on the phone. The row is removed with Play services
/// stopped, as it was added; Play services is not started again, it starts by itself.
pub fn remove(phone: &Adb, reset_flag: bool) -> Result<Removed, String> {
    let query = phone.deadlines.query;
    let mut done = Removed::default();
    // A table that can't be read has no row of ours to remove.
    if phone.server_rows(Tools::SU).is_ok_and(|n| n > 0) {
        phone.shell(&direct::stop_gms_command(), query)?;
        let out = phone.shell(&direct::sqlite_command(&direct::delete_sql()), query)?;
        if !out.trim().is_empty() {
            return Err(format!("removing the server row on {}: {}", phone.serial, out.trim()));
        }
        done.row_removed = true;
    }
    if reset_flag {
        phone.shell(&direct::flag_command(false), query)?;
        done.flag_reset = true;
    }
    Ok(done)
}

/// Run against `testing`'s fake adb, which is unix only.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testing::AdbRig;

    const PHONE: &str = "emulator-5554";
    const WATCH: &str = "emulator-5556";
    const FAST: Pace = Pace { wait: Duration::from_secs(5), poll: Duration::from_millis(5) };

    /// A phone without the Play Store, as a google_apis image has it.
    fn rig(tag: &str) -> (AdbRig, Adb) {
        let rig = AdbRig::new(tag);
        let phone = rig.adb(PHONE);
        (rig, phone)
    }

    fn flag(rig: &AdbRig, what: &str, serial: &str) -> bool {
        rig.fake.wear_has(what, serial)
    }

    /// The calls after `from`, shell commands only.
    fn shell_calls(rig: &AdbRig, from: usize) -> Vec<String> {
        rig.fake.calls()[from..].iter().filter_map(|c| c.strip_prefix("shell ").map(str::to_owned)).collect()
    }

    #[test]
    fn a_rooted_google_apis_phone_has_what_the_pairing_needs() {
        let (rig, phone) = rig("direct-facts");
        // The fake's guests have no Play Store unless `wear.pkg` says so.
        let facts = phone.direct_facts().expect("facts");
        assert_eq!(facts, Facts { play_store: false, gms: true, root: true, sqlite: true, wearable_module: true });
        assert!(direct::preflight("Pixel", &facts).is_empty());
        drop(rig);
    }

    #[test]
    fn the_license_checker_stub_a_google_apis_image_installs_is_not_the_play_store() {
        let (rig, phone) = rig("direct-stub");
        rig.fake.wear("pkg.com.android.vending", PHONE, "    versionCode=1801 minSdk=34\n");
        assert!(phone.has_play_store().expect("store"), "Phonesky is the store");
        rig.fake.wear("stub", PHONE, "");
        assert!(!phone.has_play_store().expect("stub"), "LicenseChecker is not");
    }

    #[test]
    fn a_failed_pm_path_is_an_error_not_a_play_store() {
        let (rig, phone) = rig("direct-pmfail");
        rig.fake.wear("pkg.com.android.vending", PHONE, "    versionCode=1801 minSdk=34\n");
        rig.fake.wear("pmfail", PHONE, "");
        let e = phone.has_play_store().expect_err("pm path failed");
        assert!(e.contains("pm path") && e.contains(PHONE), "{e}");
        assert!(phone.direct_facts().is_err());
    }

    #[test]
    fn the_flag_is_broadcast_again_once_the_phenotype_upgrade_is_done() {
        let (rig, phone) = rig("direct-upgrade");
        rig.fake.wear("nodb", PHONE, "");
        rig.fake.wear("upgrade", PHONE, "");
        let done = prepare(&phone, FAST).expect("prepare");
        assert!(done.row_added);
        let calls = shell_calls(&rig, 0);
        let broadcasts: Vec<usize> = calls.iter().enumerate().filter(|(_, c)| c.contains("FLAG_OVERRIDE")).map(|(i, _)| i).collect();
        assert_eq!(broadcasts.len(), 2, "the flag is set, then set again: {calls:?}");
        let looks: Vec<usize> = calls.iter().enumerate().filter(|(_, c)| c.contains("pragma_table_info")).map(|(i, _)| i).collect();
        assert!(looks.len() >= 2, "it looked until the upgrade was done: {calls:?}");
        let last_look = *looks.last().expect("a look");
        let nudge = calls.iter().position(|c| c.contains("get-pairing-status")).expect("a nudge");
        assert!(broadcasts[0] < looks[0] && nudge < last_look, "{calls:?}");
        assert!(last_look < broadcasts[1], "the second broadcast waited for the upgrade: {calls:?}");
        assert!(broadcasts[1] < calls.iter().position(|c| c.contains("force-stop")).expect("a stop"), "{calls:?}");
    }

    #[test]
    fn an_upgrade_that_never_shows_does_not_stop_the_second_broadcast() {
        let (rig, phone) = rig("direct-noupgrade");
        rig.fake.wear("nodb", PHONE, "");
        rig.fake.wear("upgrade", PHONE, "");
        rig.fake.wear("upgrade.stuck", PHONE, "");
        let _ = prepare(&phone, Pace { wait: Duration::from_millis(200), poll: Duration::from_millis(5) });
        let calls = shell_calls(&rig, 0);
        assert_eq!(calls.iter().filter(|c| c.contains("FLAG_OVERRIDE")).count(), 2, "{calls:?}");
    }

    #[test]
    fn facts_report_each_piece_that_is_missing() {
        let (rig, phone) = rig("direct-nofacts");
        for what in ["noroot", "nosqlite", "nomodule"] {
            rig.fake.wear(what, PHONE, "");
        }
        rig.fake.wear("pkg.com.android.vending", PHONE, "    versionCode=1 minSdk=26\n");
        let facts = phone.direct_facts().expect("facts");
        assert_eq!(facts, Facts { play_store: true, gms: true, root: false, sqlite: false, wearable_module: false });
        assert_eq!(direct::preflight("Pixel", &facts).len(), 4);
    }

    #[test]
    fn prepare_sets_the_flag_stops_play_services_writes_the_row_and_waits_for_the_port() {
        let (rig, phone) = rig("direct-prepare");
        let done = prepare(&phone, FAST).expect("prepare");
        assert_eq!(done, Prepared { already: false, row_added: true, restarted: true });
        assert!(flag(&rig, "flag", PHONE) && flag(&rig, "row", PHONE) && flag(&rig, "gms.listen", PHONE));
        let calls = shell_calls(&rig, 0);
        let at = |needle: &str| calls.iter().position(|c| c.contains(needle)).unwrap_or_else(|| panic!("no {needle} in {calls:?}"));
        assert!(at("FLAG_OVERRIDE") < at("count(*)") && at("count(*)") < at("force-stop") && at("force-stop") < at("insert into"));
        assert!(at("insert into") < at("get-pairing-status"), "{calls:?}");
    }

    #[test]
    fn a_second_prepare_changes_nothing() {
        let (rig, phone) = rig("direct-again");
        prepare(&phone, FAST).expect("first");
        let before = rig.fake.calls().len();
        let done = prepare(&phone, FAST).expect("second");
        assert_eq!(done, Prepared { already: true, row_added: false, restarted: false });
        let calls = shell_calls(&rig, before);
        assert!(calls.iter().all(|c| !c.contains("force-stop") && !c.contains("insert into") && !c.contains("delete from")), "{calls:?}");
        assert!(flag(&rig, "row", PHONE) && flag(&rig, "gms.listen", PHONE));
    }

    #[test]
    fn a_row_without_a_listening_phone_restarts_play_services_but_adds_no_second_row() {
        let (rig, phone) = rig("direct-row");
        rig.fake.wear("row", PHONE, "");
        rig.fake.wear("flag", PHONE, "");
        let done = prepare(&phone, FAST).expect("prepare");
        assert_eq!(done, Prepared { already: false, row_added: false, restarted: true });
        assert!(shell_calls(&rig, 0).iter().all(|c| !c.contains("insert into")));
        assert!(flag(&rig, "gms.listen", PHONE));
    }

    #[test]
    fn prepare_waits_for_the_table_play_services_makes_when_wear_starts() {
        let (rig, phone) = rig("direct-nodb");
        rig.fake.wear("nodb", PHONE, "");
        let done = prepare(&phone, FAST).expect("prepare");
        assert!(done.row_added);
        let nudges = shell_calls(&rig, 0).iter().filter(|c| c.contains("get-pairing-status")).count();
        assert!(nudges >= 2, "the table's wait nudged Play services before the row went in");
    }

    #[test]
    fn a_table_that_never_comes_ends_the_wait_and_says_so() {
        let (rig, phone) = rig("direct-notable");
        // The fake ends `nodb` at the first nudge; a phone whose Play services never makes the
        // table is a count that never prints: the wait is the table's, not the port's.
        rig.fake.wear("nodb", PHONE, "");
        let e = prepare(&phone, Pace { wait: Duration::ZERO, poll: Duration::from_millis(1) }).expect_err("no table");
        assert!(e.contains("connection table"), "{e}");
        let calls = shell_calls(&rig, 0);
        let at = |needle: &str| calls.iter().position(|c| c.contains(needle)).unwrap_or_else(|| panic!("no {needle} in {calls:?}"));
        assert!(at("FLAG_OVERRIDE") < at("count(*)") && at("count(*)") < at("force-stop"), "{calls:?}");
        assert!(calls.iter().all(|c| !c.contains("insert into")));
    }

    #[test]
    fn a_play_services_that_reads_the_flag_only_at_start_is_restarted_for_the_table() {
        let (rig, phone) = rig("direct-restart");
        rig.fake.wear("nodb", PHONE, "");
        rig.fake.wear("needsrestart", PHONE, "");
        let done = prepare(&phone, Pace { wait: Duration::from_millis(300), poll: Duration::from_millis(5) }).expect("prepare");
        assert!(done.row_added && done.restarted);
        let calls = shell_calls(&rig, 0);
        let first_stop = calls.iter().position(|c| c.contains("force-stop")).expect("a stop");
        let first_count = calls.iter().position(|c| c.contains("count(*)")).expect("a count");
        assert!(first_count < first_stop, "it looked for the table before restarting: {calls:?}");
        assert!(calls.iter().filter(|c| c.contains("force-stop")).count() >= 2, "once for the flag, once for the row: {calls:?}");
    }

    #[test]
    fn prepare_says_what_it_waited_for_when_the_port_never_opens() {
        let (_rig, phone) = rig("direct-timeout");
        let e = prepare(&phone, Pace { wait: Duration::ZERO, poll: Duration::from_millis(1) }).expect_err("no time");
        assert!(e.contains("emulator-5554 didn't") && e.contains("within"), "{e}");
    }

    fn connected(rig: &AdbRig, serial: &str, peer: &str) {
        rig.fake.wear("dump", serial, &format!("WearableService\n  Connection[IsConnected=true, PeerNodeId={peer}]\n"));
    }

    #[test]
    fn verify_wants_both_dumps_connected_and_the_phone_to_list_the_watch() {
        let (rig, phone) = rig("direct-verify");
        let watch = rig.adb(WATCH);
        connected(&rig, PHONE, "watch-node");
        connected(&rig, WATCH, "phone-node");
        verify(&phone, "Pixel", &watch, "Wear", "watch-node", FAST).expect("both connected");
        let e = verify(&phone, "Pixel", &watch, "Wear", "other-node", Pace { wait: Duration::ZERO, ..FAST }).expect_err("not listed");
        assert!(e.contains("Pixel lists 1 connection(s) (none to Wear up)"), "{e}");
        rig.fake.wear("dump", WATCH, "IsConnected=false\n");
        assert!(verify(&phone, "Pixel", &watch, "Wear", "watch-node", Pace { wait: Duration::ZERO, ..FAST }).is_err());
    }

    #[test]
    fn verify_is_per_watch_not_any_connected_watch() {
        let (rig, phone) = rig("direct-two");
        let watch = rig.adb(WATCH);
        // The phone is connected to another watch only; the new one (`new-node`, emulator-5556) is not.
        rig.fake.wear(
            "dump",
            PHONE,
            "Connection[IsConnected=true, PeerNodeId=old-node, EmulatorAddr=emulator-5558]\n\
             Connection[IsConnected=false, PeerNodeId=new-node, EmulatorAddr=emulator-5556]\n",
        );
        connected(&rig, WATCH, "phone-node");
        let quick = Pace { wait: Duration::ZERO, ..FAST };
        assert!(verify(&phone, "Pixel", &watch, "Wear", "new-node", quick).is_err());
        rig.fake.wear(
            "dump",
            PHONE,
            "Connection[IsConnected=true, PeerNodeId=new-node]\nConnection[IsConnected=false, PeerNodeId=old-node]\n",
        );
        verify(&phone, "Pixel", &watch, "Wear", "new-node", quick).expect("the new watch is up");
        assert!(verify(&phone, "Pixel", &watch, "Wear", "old-node", quick).is_err(), "the dropped watch is not up");
    }

    #[test]
    fn remove_takes_the_row_once_and_resets_the_flag_on_request() {
        let (rig, phone) = rig("direct-remove");
        prepare(&phone, FAST).expect("prepare");
        let done = remove(&phone, false).expect("remove");
        assert_eq!(done, Removed { row_removed: true, flag_reset: false });
        assert!(!flag(&rig, "row", PHONE) && flag(&rig, "flag", PHONE));
        let before = rig.fake.calls().len();
        assert_eq!(remove(&phone, true).expect("again"), Removed { row_removed: false, flag_reset: true });
        assert!(!flag(&rig, "flag", PHONE));
        assert!(shell_calls(&rig, before).iter().all(|c| !c.contains("delete from") && !c.contains("force-stop")));
    }
}
