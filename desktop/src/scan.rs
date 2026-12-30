//! Device discovery off the UI thread. Listing iOS devices is several Objective-C calls per
//! device and listing AVDs reads every AVD's config, so a scanner thread does both (with its own
//! simulator service connection: service objects stay on the thread that made them), every two
//! seconds and whenever the window asks, and hands `poll` the result through the waker. A scan
//! that finds nothing new isn't posted, so a still window isn't woken.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::Thread;
use std::time::Duration;

use sim_core::device::{DeviceInfo, DeviceState};
use sim_core::platform::Platform;

use crate::device::{self, Context};
use crate::scope;
use crate::service_link::Link;

/// What one scan found.
#[derive(Clone, Debug, Default)]
pub struct Scan {
    /// Every available device, iOS first, booted first.
    pub devices: Vec<DeviceInfo>,
    /// The device the window had selected when the scan started.
    pub selected: Option<String>,
    /// That device, resolved, when it's an AVD (its config, profile and running instance), or
    /// why it couldn't be.
    pub android: Option<Result<sim_android::Device, String>>,
    /// Each running emulator's AVD name and adb serial, for resolving `SIMEE_DEVICE=emulator-5554`.
    pub running: Vec<(String, String)>,
    /// Why each listed AVD this host can't boot can't ([`sim_android::Device::boot_blocker`]),
    /// by UDID; an AVD that can boot isn't here.
    pub blockers: std::collections::BTreeMap<String, String>,
    /// Why there's nothing to list, or that the simulators aren't listed yet ([`ScanCause::Waiting`]).
    pub error: Option<ScanError>,
    /// The simulators couldn't be asked for, so one that isn't listed may exist (#5898).
    pub ios_unknown: bool,
    /// No Android SDK root resolved, so no image or AVD could be found.
    pub sdk_missing: bool,
    /// The SDK this scan used, for Settings to show.
    pub sdk_root: Option<std::path::PathBuf>,
    /// When the scan began (`None` for one not taken): a finished stop yields to a scan that
    /// began after it.
    pub began: Option<std::time::Instant>,
}

impl Scan {
    /// Whether `other` shows the window anything this one doesn't.
    fn same_as(&self, other: &Scan) -> bool {
        let running = |s: &Scan| s.android.as_ref().map(|a| a.as_ref().map(|d| d.running.is_some()).map_err(String::clone));
        self.devices == other.devices
            && self.selected == other.selected
            && self.error == other.error
            && self.ios_unknown == other.ios_unknown
            && self.sdk_missing == other.sdk_missing
            && self.sdk_root == other.sdk_root
            && self.running == other.running
            && self.blockers == other.blockers
            && running(self) == running(other)
    }
}

/// Why a scan found nothing to list, so the empty list picks its button from the cause and never
/// from the words in the message (#3864).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanCause {
    /// Xcode is missing, not selected, or too old for the simulator service.
    Xcode,
    /// The simulator service answered that an API it needs is unavailable.
    Service,
    /// The simulator service hasn't answered yet, and is still being asked (#5898).
    Waiting,
    /// This host has no iOS simulators at all (not a Mac): a platform it lacks, not a failure.
    NoIos,
    /// Nothing has made the device set the window is scoped to yet: no simulators, not a failure (#6071).
    NoSet,
    /// Anything else.
    Other,
}

/// A scan's error: its cause and the text the list shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanError {
    pub cause: ScanCause,
    pub message: String,
}

impl ScanError {
    pub fn new(cause: ScanCause, message: impl Into<String>) -> Self {
        ScanError { cause, message: message.into() }
    }

    /// An error with no known cause.
    pub fn other(message: impl Into<String>) -> Self {
        ScanError::new(ScanCause::Other, message)
    }

    /// That nothing has made the device set `set` yet, `None` when something is there. Looking makes
    /// nothing; creating a simulator in it does.
    pub fn unmade_set(set: Option<&str>) -> Option<Self> {
        let set = set.filter(|set| !std::path::Path::new(set).exists())?;
        let message = format!("Nothing has made the device set {set} yet. Creating a simulator makes it.");
        Some(ScanError::new(ScanCause::NoSet, message))
    }
}

impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// With no SDK found yet, or after a pick replaced the one in use (`stale`), resolves again
/// through `resolve`: a folder chosen on the empty state or in Settings (`tooling_sdk`) takes
/// effect without a restart (#2385). Returns whether it looked.
fn refresh_sdk(android: &mut sim_android::Android, stale: bool, resolve: impl FnOnce() -> sim_android::Android) -> bool {
    let missing = stale || android.env.sdk_root.is_none();
    if missing {
        *android = resolve();
    }
    missing
}

/// Scans every iOS device and AVD; resolves `selected` when it's an AVD.
fn scan(ctx: Result<&Context, &ScanError>, android: &sim_android::Android, scope: &mut scope::Scope, selected: Option<&str>) -> Scan {
    let mut out = Scan { selected: selected.map(str::to_owned), began: Some(std::time::Instant::now()), ..Scan::default() };
    match ctx {
        Ok(ctx) => match device::list(ctx) {
            Ok(l) => out.devices.extend(l),
            Err(e) => out.error = Some(e),
        },
        Err(e) => out.error = Some(e.clone()),
    }
    out.ios_unknown = out.error.as_ref().is_some_and(|e| !matches!(e.cause, ScanCause::NoIos | ScanCause::NoSet));
    out.sdk_missing = android.env.sdk_root.is_none();
    out.sdk_root = android.env.sdk_root.clone();
    let listed = android.listed_devices();
    out.blockers = listed.iter().filter_map(|d| Some((d.info.udid.clone(), d.boot_blocker()?))).collect();
    let mut avds: Vec<DeviceInfo> = listed.into_iter().map(|d| d.info).collect();
    out.running = android.running_serials();
    if scope.limits_android() {
        scope.retain_android(&mut avds, &out.running);
    }
    // No simulator service is only worth saying when there's nothing else to show, one still to
    // answer always: more devices are on their way.
    if ctx.is_err_and(|e| e.cause != ScanCause::Waiting) && !avds.is_empty() {
        out.error = None;
    }
    out.devices.extend(avds.into_iter().filter(|d| d.available));
    out.devices.sort_by_key(|d| (d.platform != Platform::Ios, d.state != DeviceState::Booted, d.runtime_id.clone(), d.name.clone()));
    if let Some(udid) = selected
        && out.devices.iter().any(|d| d.udid == udid && d.platform == Platform::Android)
    {
        out.android = Some(android.device(udid));
    }
    out
}

/// One scan over `service`'s connection, or without it while it has none. A connection that can't
/// list the simulators is let go of, so a later scan makes another.
fn scan_linked<C>(service: &mut Link<C>, asked: bool, scan: impl FnOnce(Result<&C, &ScanError>) -> Scan) -> Scan {
    let now = std::time::Instant::now();
    match service.get(now, asked) {
        Ok(ctx) => {
            let out = scan(Ok(ctx));
            if let Some(e) = out.error.clone().filter(|_| out.ios_unknown) {
                service.lost(e, now);
            }
            out
        }
        Err(e) => scan(Err(&e)),
    }
}

/// One scan with no scope and nothing selected, for tests elsewhere. Its one caller is compiled
/// off macOS only, so on macOS this would be dead code (`-D warnings` in clippy).
#[cfg(all(test, not(target_os = "macos")))]
pub fn scan_for_test(ctx: Result<&Context, &ScanError>, android: &sim_android::Android) -> Scan {
    scan(ctx, android, &mut scope::Scope::default(), None)
}

/// What the window wants from the next scan. One lock covers both fields, so a scan that takes
/// `asked` also sees the `selected` that came with it: an ask landing between two separate reads
/// would post the asked scan, then a second one for the same ask.
#[derive(Default)]
struct Wanted {
    selected: Option<String>,
    asked: bool,
}

struct Shared {
    wanted: Mutex<Wanted>,
    stop: AtomicBool,
    latest: Mutex<Option<Scan>>,
}

/// The main window's scanner and what its scans decide about the selected device
/// ([`crate::State::scan`]): the AVD as resolved, and the selection or connection waiting on the
/// next scan.
#[derive(Default)]
pub struct Main {
    /// Lists devices off the UI thread.
    pub scanner: Option<Scanner>,
    /// The selected AVD as the last scan resolved it, and the UDID that scan was for.
    pub android: Option<sim_android::Device>,
    pub android_for: Option<String>,
    /// Why each AVD the last scan listed can't boot on this host, by UDID (#2615).
    pub blockers: std::collections::BTreeMap<String, String>,
    /// The last scan's error, and whether it found no Android SDK: what the empty list says (#2385).
    pub error: Option<ScanError>,
    pub sdk_missing: bool,
    pub sdk_root: Option<std::path::PathBuf>,
    /// A refresh asked to resolve `selected` (`booted`, a name) against the next scan.
    pub resolve_pending: bool,
    /// A `SIMEE_DEVICE` name no scan has listed yet (a lane emulator still booting), selected
    /// once a scan lists it unless something else is selected first.
    pub pending_device: Option<String>,
    /// The next scan should (re)connect the selected device.
    pub connect_pending: bool,
}

/// The scanner thread's handle. Dropping it stops the thread after its current scan.
pub struct Scanner {
    shared: Arc<Shared>,
    thread: Thread,
    /// Set when a pick saved a new SDK folder: the next scan resolves the SDK again.
    sdk_stale: Arc<AtomicBool>,
}

impl Scanner {
    /// Scans every `every` and on [`Scanner::ask`]; `waker` wakes the window for each posted scan.
    pub fn start(every: Duration, waker: rune::Waker) -> Result<Scanner, String> {
        let stale = Arc::new(AtomicBool::new(false));
        let flag = stale.clone();
        let mut scanner = Scanner::start_with(every, waker, move || {
            let mut service = Link::new(device::probe_service, device::open_context);
            let mut android = sim_android::Android::from_env();
            // A scope that can't be read lists nothing: never the owner's devices instead. It
            // remembers the AVDs it saw on its serials from one scan to the next (#659).
            let mut scope = scope::Scope::from_env();
            move |selected: Option<&str>, asked: bool| {
                // No SDK yet, or a pick replaced it: look again, so a folder chosen on the empty
                // state or in Settings (`tooling_sdk`) takes effect without a restart (#2385).
                refresh_sdk(&mut android, flag.swap(false, Ordering::AcqRel), sim_android::Android::from_env);
                match &mut scope {
                    Ok(scope) => scan_linked(&mut service, asked, |ctx| scan(ctx, &android, scope, selected)),
                    Err(e) => Scan { selected: selected.map(str::to_owned), error: Some(ScanError::other(e.clone())), ..Scan::default() },
                }
            }
        })?;
        scanner.sdk_stale = stale;
        Ok(scanner)
    }

    /// [`Scanner::start`] with the scan made by `make`, on the scanner thread.
    fn start_with<S, F>(every: Duration, waker: rune::Waker, make: F) -> Result<Scanner, String>
    where
        S: FnMut(Option<&str>, bool) -> Scan,
        F: FnOnce() -> S + Send + 'static,
    {
        let shared = Arc::new(Shared {
            wanted: Mutex::new(Wanted { selected: None, asked: true }),
            stop: AtomicBool::new(false),
            latest: Mutex::new(None),
        });
        let s = shared.clone();
        let handle = std::thread::Builder::new()
            .name("simee-scan".into())
            .spawn(move || {
                let mut scan = make();
                let mut last: Option<Scan> = None;
                while !s.stop.load(Ordering::Acquire) {
                    let (asked, selected) = match s.wanted.lock() {
                        Ok(mut w) => (std::mem::take(&mut w.asked), w.selected.clone()),
                        Err(_) => (false, None),
                    };
                    let found = scan(selected.as_deref(), asked);
                    if asked || last.as_ref().is_none_or(|l| !l.same_as(&found)) {
                        last = Some(found.clone());
                        if let Ok(mut slot) = s.latest.lock() {
                            *slot = Some(found);
                        }
                        waker();
                    }
                    std::thread::park_timeout(every);
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Scanner { shared, thread: handle.thread().clone(), sdk_stale: Arc::default() })
    }

    /// Follows `selected` from the next scan on, without asking for one.
    pub fn follow(&self, selected: Option<&str>) {
        if let Ok(mut w) = self.shared.wanted.lock() {
            w.selected = selected.map(str::to_owned);
        }
    }

    /// Asks for a scan now (posted even if nothing changed), resolving `selected`.
    pub fn ask(&self, selected: Option<&str>) {
        if let Ok(mut w) = self.shared.wanted.lock() {
            w.selected = selected.map(str::to_owned);
            w.asked = true;
        }
        self.thread.unpark();
    }

    /// Asks for a scan that resolves the SDK again, even if one is in use: a pick replaced it.
    pub fn resolve_sdk_again(&self, selected: Option<&str>) {
        self.sdk_stale.store(true, Ordering::Release);
        self.ask(selected);
    }

    /// The newest posted scan not taken yet.
    pub fn take(&self) -> Option<Scan> {
        self.shared.latest.lock().ok().and_then(|mut l| l.take())
    }
}

impl Drop for Scanner {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.thread.unpark();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    /// Waits on a condition; the limit only bounds a real hang, never a slow runner.
    fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed() < Duration::from_secs(60), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// What one scan of this host's devices costs: the work the UI thread did every two seconds
    /// before the scanner. Lists devices only (read-only; boots nothing).
    /// `cd desktop && cargo test --release scan_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "bench; reads this host's simulator set and AVDs"]
    fn scan_bench() {
        let ctx = device::open_context();
        let android = sim_android::Android::from_env();
        let mut times: Vec<Duration> = (0..9)
            .map(|_| {
                let start = Instant::now();
                let found = scan(ctx.as_ref(), &android, &mut scope::Scope::default(), None);
                assert!(found.devices.len() < 100_000);
                start.elapsed()
            })
            .collect();
        times.sort();
        let n = scan(ctx.as_ref(), &android, &mut scope::Scope::default(), None).devices.len();
        println!("scan of {n} devices: median {:?} (min {:?}, max {:?})", times[4], times[0], times[8]);
    }

    /// `SIMEE_ANDROID_SERIALS` lists only the AVDs running on those serials, `SIMEE_ANDROID_AVDS`
    /// the AVDs it names, and a custom AVD home lists only its AVDs; iOS comes from the set the
    /// service opened.
    /// A scan with no SDK says so; after the SDK appears the next scan uses it, and one that has
    /// an SDK never resolves again.
    #[test]
    fn a_scan_after_an_sdk_is_chosen_uses_it() {
        let root = std::env::temp_dir().join(format!("scan-refresh-{}", std::process::id()));
        let with =
            |sdk: Option<std::path::PathBuf>| sim_android::Android::new(sim_android::Env { sdk_root: sdk, avd_home: root.join("avds") });
        let mut android = with(None);
        let ctx = Err(ScanError::other("no simulator service"));
        let first = scan(ctx.as_ref(), &android, &mut scope::Scope::default(), None);
        assert!(first.sdk_missing);
        assert!(refresh_sdk(&mut android, false, || with(Some(root.join("sdk")))));
        let after = scan(ctx.as_ref(), &android, &mut scope::Scope::default(), None);
        assert!(!after.sdk_missing, "the picked SDK is in use");
        assert_eq!(after.sdk_root, Some(root.join("sdk")), "and the scan says which");
        assert!(!refresh_sdk(&mut android, false, || panic!("an SDK is known: no second lookup")));
        // A pick replaced the SDK in use: the next scan looks again and lists the new one's AVDs.
        assert!(refresh_sdk(&mut android, true, || with(Some(root.join("sdk2")))));
        assert_eq!(android.env.sdk_root, Some(root.join("sdk2")), "the replaced SDK is the one in use");
    }

    #[test]
    fn the_scope_limits_the_android_list() {
        let root = std::env::temp_dir().join(format!("desktop-scan-scope-{}", std::process::id()));
        let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nPkg.Revision=7\nSystemImage.TagId=google_apis\n")
            .expect("props");
        let mut android =
            sim_android::Android::new(sim_android::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("lane-avds") });
        android.running_dir = Some(root.join("running"));
        for name in ["lane", "idle"] {
            android.create(name, "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        }
        std::fs::create_dir_all(root.join("running")).expect("running dir");
        let ad = "port.serial=5700\navd.name=lane\nemulator=simee\n";
        std::fs::write(root.join(format!("running/pid_{}.ini", std::process::id())), ad).expect("advertisement");
        let names = |mut scope: scope::Scope| -> Vec<String> {
            scan(Err(&ScanError::other("no simulator service")), &android, &mut scope, None).devices.into_iter().map(|d| d.udid).collect()
        };
        assert_eq!(names(scope::Scope::default()), ["lane", "idle"], "no serials: the AVD home's AVDs, the running one first");
        let only = |serials: &str| scope::Scope::parse(None, None, Some(serials)).expect("parses");
        assert_eq!(names(only("emulator-5700")), ["lane"]);
        assert!(names(only("emulator-5554")).is_empty(), "the owner's serial isn't listed, nor a shut-down AVD");
        // #659: an AVD named by `SIMEE_ANDROID_AVDS` is listed running or not.
        let named = |avds: &str| scope::Scope::parse(None, None, None).expect("parses").with_avds(Some(avds));
        assert_eq!(names(named("idle")), ["idle"], "shut down, and named");
        assert_eq!(names(named("idle,lane")), ["lane", "idle"]);
        assert_eq!(names(only("emulator-5554").with_avds(Some("idle"))), ["idle"], "a serial or a name");
        let _ = std::fs::remove_dir_all(root);
    }

    /// #659: a window scoped by serial keeps its AVD's row through a shutdown, a restart on
    /// another port and a boot: an AVD seen running on a listed serial stays the window's. An AVD
    /// it never saw on one, or one only the owner runs, is never listed.
    #[test]
    fn a_scoped_avd_keeps_its_row_through_shutdown_restart_and_boot() {
        let root = std::env::temp_dir().join(format!("desktop-scan-lifecycle-{}", std::process::id()));
        let image = root.join("sdk/system-images/android-36/google_apis/arm64-v8a");
        std::fs::create_dir_all(&image).expect("image dir");
        std::fs::write(image.join("system.img"), b"s").expect("system.img");
        std::fs::write(image.join("source.properties"), "AndroidVersion.ApiLevel=36\nPkg.Revision=7\nSystemImage.TagId=google_apis\n")
            .expect("props");
        let mut android =
            sim_android::Android::new(sim_android::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("lane-avds") });
        android.running_dir = Some(root.join("running"));
        for name in ["lane", "owners"] {
            android.create(name, "system-images;android-36;google_apis;arm64-v8a", None).expect("create");
        }
        std::fs::create_dir_all(root.join("running")).expect("running dir");
        let ad = root.join(format!("running/pid_{}.ini", std::process::id()));
        // The owner's emulator: an advertisement counts only while its process lives, and init does.
        let owners = root.join("running/pid_1.ini");
        let run = |at: &std::path::Path, name: &str, port: u16| {
            std::fs::write(at, format!("port.serial={port}\navd.name={name}\nemulator=simee\n")).expect("advertisement")
        };
        let mut scope = scope::Scope::parse(None, None, Some("emulator-5700,emulator-5702")).expect("parses");
        let rows = |scope: &mut scope::Scope| -> Vec<(String, DeviceState)> {
            scan(Err(&ScanError::other("no simulator service")), &android, scope, None)
                .devices
                .into_iter()
                .map(|d| (d.udid, d.state))
                .collect()
        };
        run(&owners, "owners", 5554);
        assert!(rows(&mut scope).is_empty(), "nothing on a listed serial yet: the owner's AVD isn't listed");
        run(&ad, "lane", 5700);
        assert_eq!(rows(&mut scope), [("lane".to_owned(), DeviceState::Booted)]);
        std::fs::remove_file(&ad).expect("shut down");
        assert_eq!(rows(&mut scope), [("lane".to_owned(), DeviceState::Shutdown)], "shut down, still the window's");
        run(&ad, "lane", 5702);
        assert_eq!(rows(&mut scope), [("lane".to_owned(), DeviceState::Booted)], "restarted on the next port");
        std::fs::remove_file(&ad).expect("shut down");
        assert_eq!(rows(&mut scope), [("lane".to_owned(), DeviceState::Shutdown)]);
        run(&ad, "lane", 5700);
        assert_eq!(rows(&mut scope), [("lane".to_owned(), DeviceState::Booted)], "booted again");
        let _ = std::fs::remove_dir_all(root);
    }

    /// Scans run on the scanner's thread; one that finds nothing new isn't posted and doesn't
    /// wake the window, an asked-for one is, and it resolves what the window selected.
    #[test]
    fn scans_run_off_the_ui_thread_and_post_only_news() {
        let (woken, scans) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let w = woken.clone();
        let n = scans.clone();
        let ui = std::thread::current().id();
        let scanner = Scanner::start_with(
            Duration::from_millis(5),
            Arc::new(move || {
                w.fetch_add(1, Ordering::Relaxed);
            }),
            move || {
                move |selected: Option<&str>, _: bool| {
                    assert_ne!(std::thread::current().id(), ui);
                    n.fetch_add(1, Ordering::Relaxed);
                    Scan { selected: selected.map(str::to_owned), ..Scan::default() }
                }
            },
        )
        .expect("start");
        wait_for("first scan posted", || woken.load(Ordering::Relaxed) == 1);
        assert!(scanner.take().is_some_and(|s| s.selected.is_none()));
        // Periodic scans that find the same thing: not posted.
        let seen = scans.load(Ordering::Relaxed);
        wait_for("more scans", || scans.load(Ordering::Relaxed) >= seen + 5);
        assert_eq!(woken.load(Ordering::Relaxed), 1, "unchanged scans don't wake the window");
        assert!(scanner.take().is_none());
        scanner.ask(Some("pixel_9"));
        // Wait for the asked scan itself, not a wake count: a wake can carry an older scan.
        let mut asked = None;
        wait_for("asked scan posted", || {
            asked = scanner.take().and_then(|s| s.selected);
            asked.is_some()
        });
        assert_eq!(asked.as_deref(), Some("pixel_9"));
        drop(scanner);
        let stopped = scans.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(30));
        assert!(scans.load(Ordering::Relaxed) <= stopped + 1, "the thread stops");
    }

    /// The scanner as the window starts it, on this host's own service: the first scan has the
    /// simulators when the service answers in time. Read-only; boots nothing.
    /// `cd desktop && cargo test first_scan_of_this_host -- --ignored --nocapture`
    #[test]
    #[ignore = "reads this host's simulator set and AVDs"]
    fn first_scan_of_this_host() {
        let start = Instant::now();
        let scanner = Scanner::start(Duration::from_secs(2), Arc::new(|| {})).expect("start");
        let mut first = None;
        wait_for("the first scan", || {
            first = scanner.take();
            first.is_some()
        });
        let first = first.expect("a scan");
        let ios = first.devices.iter().filter(|d| d.platform == Platform::Ios).count();
        println!("first scan after {:?}: {ios} simulators of {} devices, error {:?}", start.elapsed(), first.devices.len(), first.error);
    }

    /// A service that is slow at launch (#5898): the Android devices are listed meanwhile, the scan
    /// says what it waits for, and the simulators are listed as soon as it answers, unasked.
    #[test]
    fn a_slow_service_holds_up_only_its_own_devices() {
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (wait, connects) = (Mutex::new(wait), Arc::new(AtomicUsize::new(0)));
        let n = connects.clone();
        let avd = sim_android::Android::new(sim_android::Env { sdk_root: None, avd_home: "/no/such/avds".into() });
        let mut scanner = Scanner::start_with(Duration::from_millis(5), Arc::new(|| {}), move || {
            let probe = move || {
                n.fetch_add(1, Ordering::SeqCst);
                wait.lock().expect("one").recv().map_err(|e| ScanError::other(e.to_string()))
            };
            let mut service = Link::new(probe, || Ok(())).first(Duration::ZERO);
            move |selected: Option<&str>, asked: bool| {
                scan_linked(&mut service, asked, |ctx| match ctx {
                    Ok(()) => Scan { running: vec![("iPhone".into(), "sim".into())], ..Scan::default() },
                    Err(e) => scan(Err(e), &avd, &mut scope::Scope::default(), selected),
                })
            }
        })
        .expect("start");
        let mut got = None;
        let mut next = |s: &mut Scanner, what: &str| {
            wait_for(what, || {
                got = s.take();
                got.is_some()
            });
            got.take().expect("a scan")
        };
        let first = next(&mut scanner, "a scan while the service is silent");
        assert_eq!(first.error, Some(crate::service_link::waiting()));
        assert!(first.ios_unknown && first.sdk_missing, "the Android side was scanned");
        // Refresh while it hangs starts no second connect.
        scanner.ask(None);
        assert!(next(&mut scanner, "the asked scan").ios_unknown);
        // The connect counts itself on its own thread, which may start after both scans.
        wait_for("the connect", || connects.load(Ordering::SeqCst) > 0);
        assert_eq!(connects.load(Ordering::SeqCst), 1);
        go.send(()).expect("the service answers");
        let listed = next(&mut scanner, "the simulators, unasked");
        assert_eq!((listed.running.len(), listed.error, listed.ios_unknown), (1, None, false));
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }
}
