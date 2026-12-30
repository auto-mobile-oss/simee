//! iOS's reader for `observe` and `watch` (#2180): the in-device accessibility helper
//! (`sim_coresim::AxServer`, #2118) read as wire format v1 frames (`sim_a11y::ios_wire`), and
//! its watch loop (`sim_coresim::Watch`, #2119) as the feed's stream of diffs.
//!
//! One helper per device ([`Helper`]) in a process that outlives each call
//! (`crate::holds_across_calls`), kept in [`IOS_CONNS`] as Android keeps its UiAutomation
//! connection: `observe` reads through it, and the device's watch feed watches through the same
//! one (each read holds its lock), so one process starts one helper per device and asserts
//! automation mode through one marker. A one-shot call starts a helper and stops it when the call
//! ends. `observe_stop` lets the feed go first, then drops the kept helper: the helper stops, and an
//! assert puts the switches back before the call answers.
//!
//! A read that fails on the kept helper restarts it in place ([`Helper::restart`]): the old helper
//! stops (an assert's switches and marker go back) before the new one starts, in the same shared
//! slot, so the feed reads through the replacement too and never a second helper beside it. The
//! restart is a new reader instance (a new `epoch`); the feed sees it and answers a reset with the
//! whole frame from the new helper ([`IosStream`]).
//!
//! A helper started (or turned) asserting (`automation` left out or `"assert"`, #2228) keeps
//! asserting until it stops; a call with `automation: "off"` uses it as it is. The default's assert
//! gives way: where another simee process holds the device's assert (automation mode is on then),
//! the runtime can't set it, or there is no state directory for its marker, the helper reports.
//! The default starts the helper reporting and asserts on it, so giving way is one helper launch,
//! not two; once the holder lets go, the next read that finds the mode off (a default `observe`
//! or the feed's), or an idle feed's probe, takes the mode (#2706). The helper is built for the device's simulator SDK on first use and
//! cached (`sim_netshape::objc_tool`).
//!
//! The same kept helper answers the device's `defaults` for `locale`, `accessibility`,
//! `keyboard_layout` and `defaults_read`/`defaults_write` ([`defaults`], #2744), started reporting
//! when no read started it, so a preference is a socket round trip instead of an in-device spawn.
//! It asks on a connection of its own ([`PREFS`]), so it doesn't queue behind a read.
//!
//! `act`'s node actions (#2429, `ios/act.rs`) go through the same helper: a fresh read, the node
//! found as that read's frame keys it (`ios_wire::locate`), `expect` checked, and the action
//! performed on the node's AX element from that read ([`act_on`]).

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;
use sim_a11y::A11yNode;
use sim_a11y::ios_act::{self, IosAct, Plan};
use sim_a11y::ios_ax::{AppOrder, Observation, Panel, Screen, Turn};
use sim_a11y::ios_wire::{self, Read};
use sim_a11y::screen_reader;
use sim_a11y::watch::pokes;
use sim_a11y::watch::{Cause, HeldCauses};
use sim_a11y::wire::Frame;
use sim_core::device::DeviceState;
use sim_core::ui_events::UiEvent;
use sim_coresim::{
    AXSERVER_ENTITLEMENTS, AXSERVER_SOURCE, AutomationMode, AxServer, Context, Device, Display, Error, Prefs, PrefsError, ScreenWatch,
    TurnReader, Watch, axserver,
};

use crate::observe::{Automation, Change, Conns, IosActed, Reader, Stream, code, coded};

/// One device's helper, its reader instance (`epoch`) and its read counter (`seq`), shared by the
/// device's `observe` calls and its watch feed. A restart replaces the helper in `server` and
/// moves `epoch`, under `server`'s lock.
#[derive(Clone)]
pub(crate) struct Helper {
    server: Arc<Mutex<AxServer>>,
    udid: Arc<str>,
    /// The device set the device is in (`None`: the default set), to read its interface orientation.
    set: Option<Arc<str>>,
    epoch: Arc<AtomicU64>,
    seq: Arc<AtomicU64>,
    /// The apps on screen front to back, as this device's reads have seen them come on screen
    /// (`observe` and the feed alike; a restart keeps it: it is the screen's, not the helper's).
    order: Arc<Mutex<AppOrder>>,
    /// Whether the default's assert gave way on this helper, and to what ([`Yield`]).
    yielded: Arc<Mutex<Yield>>,
    /// The interface rotation the last orientation read that worked gave (`None` before one did):
    /// what a failed read keeps (#2824). The screen's, so a restart keeps it.
    rotation: Arc<Mutex<Option<u8>>>,
    /// The device type's identifier, for its measured safe area (`None`: it couldn't be read).
    device_type: Option<Arc<str>>,
}

/// What a default's assert gave way to on a helper (#2706).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Yield {
    /// It didn't: the helper asserts, or nothing asked it to.
    No,
    /// Another simee process holds the device's assert: a read that finds the mode let go (no
    /// windows, automation not on) takes it ([`retakes`]).
    Held,
    /// The runtime can't set it, or there is no state directory for the marker: not asked again on
    /// this helper.
    Unsettable,
}

impl Helper {
    fn new((server, yielded): (AxServer, Yield), udid: &str, set: Option<&str>) -> Helper {
        Helper {
            server: Arc::new(Mutex::new(server)),
            udid: Arc::from(udid),
            set: set.map(Arc::from),
            epoch: Arc::new(AtomicU64::new(new_epoch())),
            seq: Arc::new(AtomicU64::new(0)),
            order: Arc::new(Mutex::new(AppOrder::default())),
            yielded: Arc::new(Mutex::new(yielded)),
            rotation: Arc::new(Mutex::new(None)),
            device_type: device_type(set, udid).map(Arc::from),
        }
    }

    fn lock(&self) -> MutexGuard<'_, AxServer> {
        self.server.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn yielded(&self) -> Yield {
        *self.yielded.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_yielded(&self, yielded: Yield) {
        *self.yielded.lock().unwrap_or_else(PoisonError::into_inner) = yielded;
    }

    /// Takes the automation mode the default gave way on to another simee process once that
    /// process let it go (#2706): after a read `read` that says so ([`retakes`]), or, with no read
    /// (the feed's idle probe), whenever it gave way to one. Answers whether it now asserts; a
    /// refusal (still held) keeps it reporting. While the holder holds it, the probe is a look at
    /// the device's marker, not a helper round trip (`AxServer::assert_automation` looks first); a
    /// marker no holder will let go of (its owner gone, and it can't be undone) is `unsettable`,
    /// and isn't asked about again. `server` is this helper's, locked.
    fn retake(&self, server: &mut AxServer, read: Option<&Observation>, method: &str) -> bool {
        let yielded = self.yielded();
        let let_go = read.is_none_or(|o| retakes(yielded, o.windows.is_empty(), o.automation));
        if server.automation_mode() == AutomationMode::Assert || yielded != Yield::Held || !let_go {
            return false;
        }
        let asserted = server.assert_automation();
        let asserts = server.automation_mode() == AutomationMode::Assert;
        match asserted {
            Err(e) if gives_way(&e) => self.set_yielded(refused(asserts, &e)),
            _ if asserts => self.set_yielded(Yield::No),
            _ => {}
        }
        if asserts && let Some(udid) = server.udid() {
            pokes::poke(udid, Cause::simee(method));
        }
        asserts
    }

    /// The interface's clockwise quarter turns from portrait now (`Orientation::wire_rotation`): the
    /// screen's own orientation through CoreSimulator, read at every frame (a rotation by anyone,
    /// the desktop or Simulator.app included, shows in the next one). `o`'s turn is that read, made
    /// as its windows had been ([`TurnLook`]); only without one, or on an iPhone Duo, whose panel
    /// it doesn't give, is the screen asked here ([`read_rotation`]). Where the
    /// device can't be opened, the last rotation read (0 before any, `ios_wire::kept_rotation`),
    /// with why (#2824): the frame's `errors` say it rather than a silent portrait. On an iPhone
    /// Duo showing its inner screen, that screen's panel and its turn instead (#2998).
    ///
    /// `o`'s own turn goes before the one now: its boxes are in that one's space (#4455).
    fn interface_rotation(&self, o: &Observation) -> Shown {
        let one_screen = self.device_type.as_deref().is_some_and(|t| !sim_core::duo::folds(t));
        let read = match o.turn {
            Some(turn) if one_screen => Ok((turn.now(), None)),
            _ => read_rotation(self.set.as_deref(), &self.udid),
        };
        let read = read.map(|(rotation, panel)| {
            let rotation = o.turn.map_or(rotation, Turn::now);
            (rotation, panel.map(|p| Panel { turn: rotation, ..p }))
        });
        let panel = read.as_ref().ok().and_then(|&(_, panel)| panel);
        let mut last = self.rotation.lock().unwrap_or_else(PoisonError::into_inner);
        let (rotation, error) = ios_wire::kept_rotation(read.map(|(rotation, _)| rotation), *last);
        if error.is_none() {
            *last = Some(rotation);
        }
        Shown { rotation, error, panel, turning: matches!(o.turn, Some(Turn::Turning(_))) }
    }

    /// Puts `o`, as the helper gave it, on the screen as `shown`: its apps front to back
    /// ([`AppOrder`]), their windows and SpringBoard's where they are.
    fn arrange(&self, o: &mut Observation, shown: &Shown) {
        let mut order = self.order.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(pid) = LAUNCHES.take_for(&self.udid, Instant::now(), |pid| o.windows.iter().any(|w| w.pid == pid)) {
            order.launched(pid);
        }
        order.apply_on(o, shown.rotation, shown.panel);
    }

    /// The helper's reader instance now.
    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    /// `o` as an observe frame: the next read of this helper's epoch, captured now, its apps front
    /// to back ([`AppOrder`]). `server` is this helper's, locked.
    fn frame(&self, server: &AxServer, o: &Observation) -> Value {
        let mut o = o.clone();
        let shown = self.interface_rotation(&o);
        self.arrange(&mut o, &shown);
        let o = &o;
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let now = sim_hostclock::mono_ns();
        let epoch = format!("{:016x}", self.epoch());
        let screen = shown.screen(server.screen());
        // A simulator's uptime is the host's: its processes read the host's mach clock.
        let read = Read {
            device: &self.udid,
            epoch: &epoch,
            seq,
            captured_ns: now,
            device_uptime_ms: now / 1_000_000,
            rotation: shown.rotation,
            rotation_error: shown.error.as_deref(),
            turning: shown.turning,
            safe_area: self
                .device_type
                .as_deref()
                .and_then(|t| sim_core::ios_display::wire_safe_area(t, (screen.width_px, screen.height_px), shown.rotation)),
        };
        ios_wire::observe_frame(o, screen, &read)
    }

    /// Replaces the helper in place, for every holder: the old one stops first (an assert's
    /// switches go back and its marker goes, so the new one's assert never meets this process's
    /// own marker), then `start` starts the new one, a new reader instance, told whether the old
    /// one asserted or its default gave way: a restart a reporting `observe` set off keeps a feed's
    /// assert. A `start` that fails leaves the stopped helper, whose requests fail: the next call
    /// restarts it again, and the feed ends.
    fn restart(&self, start: impl FnOnce(bool) -> Result<(AxServer, Yield), String>) -> Result<(), String> {
        let mut server = self.lock();
        let wanted = server.automation_mode() == AutomationMode::Assert || self.yielded() != Yield::No;
        server.stop();
        let (started, yielded) = start(wanted)?;
        *server = started;
        self.set_yielded(yielded);
        self.epoch.store(new_epoch(), Ordering::SeqCst);
        self.seq.store(0, Ordering::SeqCst);
        Ok(())
    }
}

/// What an observation is read on: the interface's turn, and on an iPhone Duo showing its inner
/// screen, that screen's panel (#2998), whose windows [`AppOrder::apply_on`] puts upright.
struct Shown {
    rotation: u8,
    /// Why the rotation couldn't be read now (it is then the last one read).
    error: Option<String>,
    panel: Option<Panel>,
    /// Whether the interface still turned under the read.
    turning: bool,
}

impl Shown {
    /// The screen the frame gives its display and boxes for: the inner panel, else `main` (the
    /// device type's, the helper's).
    fn screen(&self, main: Screen) -> Screen {
        self.panel.map_or(main, Panel::screen)
    }
}

/// `udid`'s interface rotation in the device set `set` now (`Orientation::wire_rotation`), with
/// an iPhone Duo's inner screen while it is the one in use (`crate::ios::inner_panel`, whose turn
/// is then the rotation), or why the device couldn't be opened
/// (`crate::ios::interface_orientation` itself always answers). Opens the device and finds its main
/// display among its ports at each call, all calls to the simulator service, which a busy host makes
/// slow (`tests::orientation_read_cost`): the looks around each read go through [`TurnLook`] instead.
fn read_rotation(set: Option<&str>, udid: &str) -> Result<(u8, Option<Panel>), String> {
    let device = Context::open(set).and_then(|ctx| ctx.device(udid)).map_err(|e| e.to_string())?;
    if let Some(panel) = crate::ios::inner_panel(&device) {
        return Ok((panel.turn, Some(panel)));
    }
    Ok((crate::ios::interface_orientation(&device).wire_rotation(), None))
}

/// A device's main display, kept open by the thread that opened it.
#[derive(Default)]
struct TurnLook {
    /// `None` before the first look, and where `unkept`.
    kept: Option<Display>,
    /// Keeping a display is no use on this device: it is an iPhone Duo, whose screen in use may
    /// change, or its display doesn't say how the interface is turned. Each look then opens it.
    unkept: bool,
}

impl TurnLook {
    /// `udid`'s interface rotation now, as [`read_rotation`] gives it: from the kept display where
    /// it answers, else from one opened now.
    fn look(&mut self, set: Option<&str>, udid: &str) -> Option<u8> {
        let ask = |kept: &Option<Display>| Some(crate::ios::interface_of(udid, kept.as_ref()?)?.wire_rotation());
        if let Some(turn) = ask(&self.kept) {
            return Some(turn);
        }
        self.kept = None;
        if !self.unkept {
            let device = Context::open(set).and_then(|ctx| ctx.device(udid)).ok()?;
            if sim_core::duo::folds(&device.info().device_type_id) {
                self.unkept = true;
            } else if let Ok(display) = device.display() {
                self.kept = Some(display);
                if let Some(turn) = ask(&self.kept) {
                    return Some(turn);
                }
                self.kept = None;
                self.unkept = true;
            }
        }
        read_rotation(set, udid).ok().map(|(turn, _)| turn)
    }

    /// The looks [`AxServer::observe`] makes around each read of `udid`. They run on a thread of
    /// their own, which keeps the display while the answer lives: reads come from any thread, and a
    /// service object stays on the one that made it. The answer goes with its helper, so a device
    /// that boots again gets a new one. Without the thread each look opens the display.
    fn reader(set: Option<String>, udid: String) -> TurnReader {
        let (ask, asked) = std::sync::mpsc::channel::<std::sync::mpsc::Sender<Option<u8>>>();
        let (of, within) = (udid.clone(), set.clone());
        let looks = move || {
            let mut look = TurnLook::default();
            while let Ok(answer) = asked.recv() {
                let turn = sim_coresim::autoreleasepool(|| look.look(within.as_deref(), &of));
                // Nobody waits for it any more: the next look is another's.
                let _ = answer.send(turn);
            }
        };
        let _ = std::thread::Builder::new().name("simee-turns".into()).spawn(looks);
        Box::new(move || {
            let (answer, answered) = std::sync::mpsc::channel();
            match ask.send(answer) {
                Ok(()) => answered.recv().ok().flatten(),
                Err(_) => read_rotation(set.as_deref(), &udid).ok().map(|(turn, _)| turn),
            }
        })
    }
}

/// Pokes `udid`'s watchers at each rotation of its main screen until the answer drops. `None` where
/// the screen can't be followed: a rotation is then seen when the app posts a notification.
fn watch_turns(set: Option<&str>, udid: &str) -> Option<ScreenWatch> {
    let of = udid.to_owned();
    let display = Context::open(set).and_then(|ctx| ctx.device(udid)).and_then(|d| d.display()).ok()?;
    display.watch_screen_with(move || pokes::poke(&of, Cause::Rotation)).ok()
}

/// `udid`'s device type identifier in the device set `set`.
fn device_type(set: Option<&str>, udid: &str) -> Option<String> {
    Some(Context::open(set).and_then(|ctx| ctx.device(udid)).ok()?.info().device_type_id)
}

/// The helpers `observe` and `watch` keep, one per device, while this process outlives each call.
static IOS_CONNS: Conns<Helper> = Conns::new(crate::holds_across_calls);

/// How long after a launch the app it replaced may still be on screen beside it: about 1 s on iOS
/// 27.2 (seven switches between three apps), and more on a busy host.
const SWITCHING: Duration = Duration::from_secs(3);

/// Each device's last launch by this process that no read has shown yet: the app and when.
struct Launches(Mutex<BTreeMap<String, (i32, Instant)>>);

static LAUNCHES: Launches = Launches(Mutex::new(BTreeMap::new()));

impl Launches {
    fn note(&self, udid: &str, pid: i32, now: Instant) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).insert(udid.to_owned(), (pid, now));
    }

    /// The app launched on `udid` within [`SWITCHING`], once `shown` says a read has it: given once.
    fn take_for(&self, udid: &str, now: Instant, shown: impl FnOnce(i32) -> bool) -> Option<i32> {
        let mut launches = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (pid, at) = *launches.get(udid)?;
        let recent = now.saturating_duration_since(at) < SWITCHING;
        if recent && !shown(pid) {
            return None;
        }
        launches.remove(udid);
        recent.then_some(pid)
    }
}

/// `pid` was just launched on `udid` and is in front: the next read that shows it says so (#4849), and
/// the first tap on an element waits for it to hold still (#5927).
pub(crate) fn launched(udid: &str, pid: i32) {
    LAUNCHES.note(udid, pid, Instant::now());
    crate::by_selector::launched(udid);
}

/// Stops every kept helper (a long-lived process's shutdown), each putting back what it asserted.
pub(crate) fn close_kept() {
    PREFS.lock().unwrap_or_else(PoisonError::into_inner).clear();
    IOS_CONNS.close_all();
}

/// A new reader instance's epoch (sent as 16 hex digits): it differs on every start.
fn new_epoch() -> u64 {
    static STARTS: AtomicU64 = AtomicU64::new(0);
    let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let seed = format!("{}-{}-{wall}-{}", std::process::id(), sim_hostclock::mono_ns(), STARTS.fetch_add(1, Ordering::Relaxed));
    sim_a11y::wire::fnv1a64(seed.as_bytes())
}

/// A helper failure as a coded error: a missing API is `unsupported`, an assert another simee
/// process holds `busy`, a device without a display `not_booted`, anything else `extract`.
fn ios_error(e: Error) -> String {
    match e {
        Error::Unavailable(why) | Error::Unsupported(why) | Error::Setup(why) => coded(code::UNSUPPORTED, why),
        Error::Service { message, .. } if message.starts_with("busy: ") => message,
        e @ Error::NoDisplay(_) => coded(code::NOT_BOOTED, e.to_string()),
        e => coded(code::EXTRACT, e.to_string()),
    }
}

/// The helper built for `device`'s simulator SDK (cached by its source): `not_built` when it can't
/// be, `unsupported` on a runtime it isn't built for.
fn program(device: &Device) -> Result<PathBuf, String> {
    crate::observe::check_ios_reader_runtime(&device.info().runtime_id)?;
    let sdk = sim_netshape::Sdk::for_helper(&device.info().runtime_id).map_err(|e| coded(code::UNSUPPORTED, e))?;
    built(sdk).map_err(|e| coded(code::NOT_BUILT, format!("the accessibility helper can't be built: {e}")))
}

pub(crate) fn built(sdk: sim_netshape::Sdk) -> Result<PathBuf, String> {
    sim_netshape::entitled_tool(sdk, "axserver", AXSERVER_SOURCE, AXSERVER_ENTITLEMENTS, &["-framework", "Foundation"])
}

/// The kept helper's answer when an op on it fails for its own reason (a refused assert), not
/// because the helper is gone: `Conns::with` keeps the helper then.
type Kept<T> = Result<T, String>;

/// iOS's reader.
#[derive(Default)]
pub struct IosReader {
    /// The device set of the call in hand (`None`: the default set).
    set: Option<String>,
}

impl IosReader {
    /// Starts `udid`'s helper, asserting automation mode as `automation` asks, and says what the
    /// default's assert gave way to. The default starts reporting and asserts on the running
    /// helper, so giving way costs no second helper launch (#2706).
    fn start(&self, udid: &str, automation: Automation) -> Result<(AxServer, Yield), String> {
        let device =
            Context::open(self.set.as_deref()).and_then(|ctx| ctx.device(udid)).map_err(|e| coded(code::NOT_BOOTED, e.to_string()))?;
        if device.state() != DeviceState::Booted {
            return Err(coded(code::NOT_BOOTED, format!("{} isn't booted; boot it first", device.info().name)));
        }
        let program = program(&device)?;
        let mode = if automation == Automation::Assert { AutomationMode::Assert } else { AutomationMode::Report };
        let mut server = AxServer::start_with(&device, &program, mode).map_err(ios_error)?;
        server.read_turns_with(TurnLook::reader(self.set.clone(), udid.to_owned()));
        if automation != Automation::Default {
            return Ok((server, Yield::No));
        }
        match server.assert_automation() {
            Ok(()) => Ok((server, Yield::No)),
            Err(e) if gives_way(&e) => {
                let yielded = refused(server.automation_mode() == AutomationMode::Assert, &e);
                Ok((server, yielded))
            }
            // The server drops here: the helper stops.
            Err(e) => Err(ios_error(e)),
        }
    }

    /// `op` on `udid`'s helper, kept or started (asserting as `automation` asks): a kept helper
    /// that fails is restarted in place ([`Helper::restart`], reporting unless it asserted or
    /// `automation` asserts), once; `op`'s own refusals ([`Kept`]) keep it as it is.
    fn with<T>(
        &self,
        udid: &str,
        automation: Automation,
        mut op: impl FnMut(&Helper, &mut AxServer) -> Result<Kept<T>, String>,
    ) -> Result<T, String> {
        IOS_CONNS.with_renew(
            udid,
            || self.start(udid, automation).map(|started| Helper::new(started, udid, self.set.as_deref())),
            |h| h.restart(|asserted| self.start(udid, restart_asserts(asserted, automation))),
            |h| {
                let mut server = h.lock();
                op(h, &mut server)
            },
        )?
    }
}

/// One read of `udid`'s apps on screen for `foreground` (#2447), through the device's helper (kept
/// or started, reporting) as `observe` reads: its windows front to back ([`AppOrder`]).
pub(crate) fn on_screen(set: Option<String>, udid: &str) -> Result<Observation, String> {
    IosReader { set }.with(udid, Automation::Off, |h, server| {
        let mut o = server.observe().map_err(ios_error)?;
        let shown = h.interface_rotation(&o);
        h.arrange(&mut o, &shown);
        Ok(Ok(o))
    })
}

/// Each device's connection of its own to its kept helper for preferences (#2744), apart from
/// [`IOS_CONNS`]'s slot, so a preference never waits for an `observe` (its settle), a watch setup
/// or a restart holding that slot or the helper's lock: the helper serves each connection on its
/// own thread and answers `defaults` without its request lock. The device's lock here only orders
/// preferences among themselves.
static PREFS: Mutex<BTreeMap<String, Arc<Mutex<Option<Prefs>>>>> = Mutex::new(BTreeMap::new());

/// Why the helper gave no answer to a `defaults` ([`defaults`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DefaultsFailure {
    /// The device's helper couldn't be had (a coded error, as `observe` gives it).
    Start(String),
    /// Nothing reached the helper, or it refused the request: nothing changed.
    Untouched(String),
    /// The request went out and no answer came within the budget: the helper may still carry it out.
    Unanswered(String),
}

/// What `udid`'s own `defaults` prints for `args` (#2744: `locale`, `accessibility`,
/// `keyboard_layout`, `defaults_read` and `defaults_write`), answered within `within` by the
/// device's helper through CFPreferences on a connection of its own ([`PREFS`]):
/// `Defaults::Stock` for a form it leaves to the device's `defaults`. The first call, or one whose
/// helper has gone, finds the kept helper (started reporting when no read started it, restarted
/// when it doesn't answer a ping) through [`IOS_CONNS`] as a read does; a request a cached
/// connection couldn't send tries a fresh one once.
pub(crate) fn defaults(
    set: Option<String>,
    udid: &str,
    args: &[String],
    within: Duration,
) -> Result<sim_a11y::ios_ax::Defaults, DefaultsFailure> {
    let slot = PREFS.lock().unwrap_or_else(PoisonError::into_inner).entry(udid.to_owned()).or_default().clone();
    let mut conn = slot.lock().unwrap_or_else(PoisonError::into_inner);
    let reader = IosReader { set };
    for fresh in [conn.is_none(), true] {
        if fresh {
            *conn = None;
            *conn = Some(connect_prefs(&reader, udid)?);
        }
        let Some(prefs) = conn.as_mut() else { continue };
        match prefs.defaults(args, within) {
            Ok(answer) => return Ok(answer),
            Err(e) => {
                *conn = None;
                match e {
                    PrefsError::Unanswered(e) => return Err(DefaultsFailure::Unanswered(e.to_string())),
                    PrefsError::Untouched(e) if fresh => return Err(DefaultsFailure::Untouched(e.to_string())),
                    PrefsError::Untouched(_) => {}
                }
            }
        }
    }
    Err(DefaultsFailure::Untouched("the helper's connection went".into()))
}

/// How long the pointer waits for the screen's size, and how long after a failure it goes without.
const SCREEN_WITHIN: Duration = Duration::from_secs(2);
const SCREEN_AGAIN: Duration = Duration::from_secs(60);

/// `udid`'s main display as it is now (#6017), from its helper on the preferences' connection
/// ([`PREFS`]; the helper is started when none runs): Display Zoom changes its size in points, which
/// nothing on the host says. `None` when the device doesn't say or its helper can't be had; that
/// isn't tried again for a minute, so each move of a pointer doesn't wait for it.
pub(crate) fn live_screen(set: Option<String>, udid: &str) -> Option<sim_a11y::ios_ax::LiveScreen> {
    static FAILED: Mutex<BTreeMap<String, Instant>> = Mutex::new(BTreeMap::new());
    let failed = || FAILED.lock().unwrap_or_else(PoisonError::into_inner);
    if failed().get(udid).is_some_and(|at| at.elapsed() < SCREEN_AGAIN) {
        return None;
    }
    let slot = PREFS.lock().unwrap_or_else(PoisonError::into_inner).entry(udid.to_owned()).or_default().clone();
    let mut conn = slot.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(Ok(screen)) = conn.as_mut().map(|c| c.screen(SCREEN_WITHIN)) {
        return screen;
    }
    *conn = None;
    let fresh = connect_prefs(&IosReader { set }, udid).ok().and_then(|mut c| c.screen(SCREEN_WITHIN).ok().map(|s| (c, s)));
    let Some((c, screen)) = fresh else {
        failed().insert(udid.to_owned(), Instant::now());
        return None;
    };
    *conn = Some(c);
    screen
}

/// A connection of its own to `udid`'s kept helper, started when no read started it.
fn connect_prefs(reader: &IosReader, udid: &str) -> Result<Prefs, DefaultsFailure> {
    let socket = reader
        .with(udid, Automation::Off, |_, server| {
            server.ping().map_err(ios_error)?;
            Ok(Ok(server.socket().to_path_buf()))
        })
        .map_err(DefaultsFailure::Start)?;
    Prefs::connect(&socket).map_err(|e| DefaultsFailure::Untouched(e.to_string()))
}

/// How a restarted helper asserts: as the one it replaces wanted to (a feed's assert outlives a
/// reporting call's restart), or as the call asks. Kept as the default's, which gives way: whether
/// it came from the default or from `assert` isn't kept, and a strict assert could fail `busy`.
fn restart_asserts(wanted_assert: bool, asked: Automation) -> Automation {
    if wanted_assert && asked == Automation::Off { Automation::Default } else { asked }
}

/// Whether the default's assert gives way to reporting on `e`: another simee process holds the
/// device's assert (`busy`), the runtime can't set automation mode, or there is no state directory
/// for its marker (no `HOME` and no `SIMEE_STATE_DIR`, [`axserver::needs_state_dir`]).
fn gives_way(e: &Error) -> bool {
    matches!(e, Error::Service { op: "automation", .. }) || axserver::needs_state_dir(e)
}

/// What a default's assert that failed on `e` ([`gives_way`]) left: `asserts`, whether the helper
/// asserts after it. One that claimed the device before it failed (the helper asserted, but the
/// device still said off) asserts and holds the marker until it stops, which puts the switches
/// back: it didn't give way. Otherwise what it gave way to ([`yielded_to`]).
fn refused(asserts: bool, e: &Error) -> Yield {
    if asserts { Yield::No } else { yielded_to(e) }
}

/// What a default's assert that gave way on `e` ([`gives_way`]) gave way to.
fn yielded_to(e: &Error) -> Yield {
    match e {
        Error::Service { op: "automation", message } if message.starts_with("busy: ") => Yield::Held,
        _ => Yield::Unsettable,
    }
}

/// Whether a read takes the mode the default gave way on: another process held it, and the read
/// says it let go: automation mode off, or (a helper that doesn't say) no windows. Seen on iOS
/// 27.2: a reporting helper still reads the windows once the holder's switches go back, so the
/// read's `automation` is what tells.
fn retakes(yielded: Yield, no_windows: bool, automation: Option<bool>) -> bool {
    yielded == Yield::Held && (automation == Some(false) || (automation.is_none() && no_windows))
}

/// How often an idle feed whose default gave way to another simee process asks for the mode again
/// (#2706): the holder's switches going back don't wake the device's watch.
const RETAKE_EVERY: Duration = Duration::from_secs(2);

/// Asserts on `h`'s `server` as `automation` asks. A helper that doesn't answer is the outer error
/// (it is restarted); a refused assert is the call's, and keeps the helper, except the default's,
/// which gives way ([`gives_way`]) and reads as the helper is. The default doesn't ask again on a
/// helper whose default already gave way: a read that finds the mode let go takes it
/// ([`Helper::retake`]). An assert that turned a reporting helper pokes the device's watch
/// (`method` its cause), so the feed's next diff carries `automation: true` without waiting for the
/// screen to change.
fn assert_on(h: &Helper, server: &mut AxServer, automation: Automation, method: &str) -> Result<Kept<()>, String> {
    if !automation.asserts() || server.automation_mode() == AutomationMode::Assert {
        return Ok(Ok(()));
    }
    if automation == Automation::Default && h.yielded() != Yield::No {
        return Ok(Ok(()));
    }
    server.ping().map_err(ios_error)?;
    let asserted = match server.assert_automation() {
        Err(e) if automation == Automation::Default && gives_way(&e) => {
            h.set_yielded(refused(server.automation_mode() == AutomationMode::Assert, &e));
            return Ok(Ok(()));
        }
        asserted => asserted.map_err(ios_error),
    };
    if asserted.is_ok() {
        h.set_yielded(Yield::No);
        if let Some(udid) = server.udid() {
            pokes::poke(udid, Cause::simee(method));
        }
    }
    Ok(asserted)
}

impl Reader for IosReader {
    fn use_set(&mut self, set: Option<String>) {
        self.set = set;
    }

    fn observe(&mut self, device: &str, automation: Automation) -> Result<Value, String> {
        self.with(device, automation, |h, server| {
            if let Err(e) = assert_on(h, server, automation, "observe")? {
                return Ok(Err(e));
            }
            let mut o = server.observe().map_err(ios_error)?;
            // The holder the default gave way to let go: read again with the mode taken.
            if automation.asserts() && h.retake(server, Some(&o), "observe") {
                o = server.observe().map_err(ios_error)?;
            }
            note_reader(o.voiceover);
            Ok(Ok(h.frame(server, &o)))
        })
    }

    fn observe_reader(&mut self, device: &str) -> Result<(Value, Option<String>), String> {
        self.with(device, Automation::Default, |h, server| {
            if let Err(e) = assert_on(h, server, Automation::Default, "observe")? {
                return Ok(Err(e));
            }
            let mut o = server.observe().map_err(ios_error)?;
            // Asked of the elements that read held: the next read lets go of them.
            let unread = match server.reader_focus() {
                Ok(focus) if focus.ax_id.is_some() && !screen_reader::mark_focus(&mut o, &focus) => {
                    Some(screen_reader::LEFT_OUT.to_owned())
                }
                Ok(focus) => focus.unread(&o),
                Err(e) => Some(ios_error(e)),
            };
            Ok(Ok((h.frame(server, &o), unread)))
        })
    }

    fn watch(&mut self, device: &str, automation: Automation) -> Result<Box<dyn Stream>, String> {
        let helper = self.with(device, automation, |h, server| {
            if let Err(e) = assert_on(h, server, automation, "watch")? {
                return Ok(Err(e));
            }
            // A kept helper that stopped answering is restarted.
            server.ping().map_err(ios_error)?;
            Ok(Ok(h.clone()))
        })?;
        Ok(Box::new(IosStream::start(helper)?))
    }

    fn assert_automation(&mut self, device: &str, automation: Automation) -> Result<(), String> {
        self.with(device, automation, |h, server| assert_on(h, server, automation, "watch"))
    }

    fn act_ios(&mut self, device: &str, act: &IosAct) -> Result<IosActed, String> {
        // The read before the action asserts as `observe` does: without automation mode iOS
        // answers no windows. Only that read is retried on a restarted helper; once the action is
        // sent, every failure is the call's ([`Kept`]), so it is never sent twice.
        self.with(device, Automation::Default, |h, server| {
            if let Err(e) = assert_on(h, server, Automation::Default, "act")? {
                return Ok(Err(e));
            }
            let mut o = server.observe().map_err(ios_error)?;
            // The interface's turn, read as `observe`'s frame reads it: the helper's boxes and
            // `input tap`'s pixels are both the turned display's.
            // A failed read keeps the last turn; the action's answer has no `errors` to say it in.
            let shown = h.interface_rotation(&o);
            if shown.turning {
                return Ok(Err(coded(code::STALE, "the interface turned while it was read; nothing was sent: observe again")));
            }
            // VoiceOver's press reads the node again after this, and needs it as it is now.
            let holds = matches!(act.plan, Plan::Hold(_)) && o.voiceover != Some(false);
            let frame = holds.then(|| h.frame(server, &o));
            h.arrange(&mut o, &shown);
            let (rotation, screen) = (shown.rotation, shown.screen(server.screen()));
            let mut acted = match act_on(server, &o, act, screen, rotation) {
                Ok(acted) => acted,
                Err(e) => return Ok(Err(e)),
            };
            let identity = |o: &Observation, acted: &IosActed| {
                let node = ios_wire::locate(o, act.window, act.press_key(acted.owner.as_ref())).map(|(_, n)| n);
                node.and_then(|n| Some(n.native.get("ax_id")?.as_str()?.to_owned()))
            };
            if matches!(act.plan, Plan::Hold(_)) {
                acted.voiceover = o.voiceover;
                acted.refused_in = frame.map(|f| (f, identity(&o, &acted)));
            }
            // A refused `click` or `focus` is tapped only where the node is still as it was and on
            // top, in a read after the refusal. A failed read is the answer's, never retried here:
            // the action was sent.
            if act.taps_when_refused() && !acted.accepted && acted.ax_error.is_some() {
                acted.press = Some(match server.observe() {
                    Ok(mut again) => {
                        acted.voiceover = again.voiceover;
                        let frame = (again.voiceover != Some(false)).then(|| h.frame(server, &again));
                        h.arrange(&mut again, &shown);
                        let key = act.press_key(acted.owner.as_ref());
                        let node = ios_wire::locate(&again, act.window, key).map(|(_, n)| n);
                        acted.refused_in = frame.map(|f| (f, identity(&again, &acted)));
                        let activation = node.and_then(|n| activation_point(server, n));
                        ios_act::fallback_point(&o, &again, act.window, key, activation, screen, rotation)
                    }
                    Err(e) => {
                        acted.may_have_run = true;
                        Err(format!("the read after the app refused the action failed, so no tap was sent: {}", ios_error(e)))
                    }
                });
                acted.may_have_run |= matches!(&acted.press, Some(Err(why)) if why == ios_act::CHANGED);
            }
            Ok(Ok(acted))
        })
    }

    fn running(&mut self, device: &str) -> Result<bool, String> {
        // The helper lives as long as the kept connection (a one-shot call's ends with the call).
        Ok(IOS_CONNS.holds(device))
    }

    fn stop(&mut self, device: &str) -> Result<bool, String> {
        // The helper stops as the last handle on it goes, here: the feed let go of it first.
        Ok(IOS_CONNS.close_with(device, || ()).0)
    }
}

/// What a read says of VoiceOver, for a tap that follows it.
fn note_reader(voiceover: Option<bool>) {
    use crate::reader_press::{Takes, note};
    note(match voiceover {
        Some(true) => Takes::Yes,
        Some(false) => Takes::No,
        None => Takes::Unknown,
    });
}

/// Where the app wants `node`, of `server`'s last read, pressed (`ios_act::press_point_at`).
fn activation_point(server: &mut AxServer, node: &A11yNode) -> Option<(f64, f64)> {
    server.activation_point(node.native.get("ax_id")?.as_str()?)
}

/// `act` on the node `act` names in the read `o`, through `server` (whose last read `o` is): the
/// node found as the frame keys it, checked against `expect`, and the action performed on its AX
/// identity (`activate_link`: on the link under it). A long press performs nothing here: the answer
/// says where simee's input presses, on `screen` turned `rotation` quarter turns.
fn act_on(server: &mut AxServer, o: &Observation, act: &IosAct, screen: Screen, rotation: u8) -> Result<IosActed, String> {
    let (w, node) = ios_wire::locate(o, act.window, &act.key).ok_or_else(|| {
        coded(code::STALE, format!("window {} has no node `{}` now: observe again and act on its key there", act.window, act.key))
    })?;
    if let Some(field) = act.mismatch(node) {
        return Err(coded(code::STALE, format!("the node's `{field}` isn't what `expect` names now: observe again")));
    }
    // A press on something that isn't a control goes to the one that owns it, and says so.
    let (node, owner) = act.target(&w.root, node);
    let offered = act.offered(node);
    let target = match &act.plan {
        Plan::Link { text, occurrence } => match ios_act::link_target(node, text.as_deref(), *occurrence) {
            Some(link) => link,
            None => return Ok(IosActed { offered: false, ..IosActed::default() }),
        },
        _ => node,
    };
    let link = matches!(act.plan, Plan::Link { .. }).then(|| target.label.clone()).flatten();
    if let Plan::Hold(_) = act.plan {
        // Where the press lands: a point of the node on the screen with nothing drawn over it.
        let activation = activation_point(server, target);
        let press = ios_act::press_point_at(o, act.window, target, activation, screen, rotation).map_err(|b| b.reason());
        return Ok(IosActed { offered, press: Some(press), owner, ..IosActed::default() });
    }
    let ax_id = target
        .native
        .get("ax_id")
        .and_then(Value::as_str)
        .ok_or_else(|| coded(code::EXTRACT, "the node has no accessibility identity in this read: observe again"))?;
    let mut send = |plan: &Plan| {
        let request = ios_act::request(ax_id, plan)?;
        server.act(request.to_string().as_bytes()).map_err(|e| match e {
            Error::Service { op: "act", message } => message,
            Error::Service { message, .. } if message.starts_with("ambiguous: ") => coded(code::AMBIGUOUS, message),
            e => ios_error(e),
        })
    };
    let mut acted = send(&act.plan)?;
    if let Plan::Custom(name) = &act.plan
        && let Some(listed) = ios_act::listed_as(name, &acted)
    {
        acted = send(&Plan::Custom(listed.to_owned()))?;
    }
    if let Some(udid) = server.udid() {
        pokes::poke(udid, Cause::simee("act"));
    }
    Ok(IosActed {
        accepted: acted.accepted,
        offered: acted.offered.unwrap_or(offered),
        ax_error: Some(acted.ax_error),
        custom_actions: acted.custom_actions.map(|names| names.iter().map(|n| ios_act::custom_name(n).to_owned()).collect()),
        press: None,
        voiceover: None,
        may_have_run: false,
        refused_in: None,
        link,
        owner,
    })
}

/// The device's watch as the feed's stream: each change the watch yields, as a diff from the frame
/// before it, and each transient UI event (#3048: an announcement) as it comes, ahead of any read.
/// When the helper was restarted in place (its epoch moved), the watch starts again on the new one
/// and the stream answers [`Change::Reset`] with its whole frame.
struct IosStream {
    // Dropped before `helper`: the trigger stream closes before the helper may stop.
    watch: Watch,
    helper: Helper,
    frame: Frame,
    /// `frame`'s `automation`.
    automation: Option<bool>,
    /// The helper's epoch the watch was started on.
    epoch: u64,
    /// The causes of changes the wire didn't see (only what isn't sent moved): the next diff
    /// carries them too, unless they are older than [`HeldCauses::WINDOW`] by then.
    held: HeldCauses,
    /// When an idle feed whose default gave way next asks for the mode ([`RETAKE_EVERY`]).
    next_retake: Instant,
    /// The transient UI events taken from the watch and not yet answered, oldest first.
    events: VecDeque<UiEvent>,
    /// Pokes the watch when the interface turns; `None` where the screen has no such callback.
    _turns: Option<ScreenWatch>,
}

impl IosStream {
    /// A watch on `helper` as it is now, and its first frame.
    fn start(helper: Helper) -> Result<IosStream, String> {
        // Read before the watch starts: a restart after it moves the epoch, and the next call
        // starts again.
        let epoch = helper.epoch();
        let turns = watch_turns(helper.set.as_deref(), &helper.udid);
        let watch = Watch::shared(helper.server.clone(), Default::default()).map_err(ios_error)?;
        let frame = {
            let server = helper.lock();
            Frame::new(&helper.frame(&server, watch.current())).map_err(|e| coded(code::EXTRACT, e))?
        };
        let automation = watch.current().automation;
        let next_retake = Instant::now() + RETAKE_EVERY;
        Ok(IosStream {
            watch,
            helper,
            frame,
            automation,
            epoch,
            held: HeldCauses::default(),
            next_retake,
            events: VecDeque::new(),
            _turns: turns,
        })
    }

    /// Whether the helper was restarted since the watch started.
    fn restarted(&self) -> bool {
        self.helper.epoch() != self.epoch
    }

    /// The watch started again on the restarted helper: the feed resets to its frame.
    fn resync(&mut self) -> Result<Option<Change>, String> {
        let mut fresh = IosStream::start(self.helper.clone())?;
        // The events the old watch held still happened: they come after the reset.
        self.events.extend(self.watch.take_events());
        fresh.events = std::mem::take(&mut self.events);
        // The old watch (its trigger stream on the old helper) goes as it is replaced.
        *self = fresh;
        Ok(Some(Change::Reset))
    }

    /// The oldest transient UI event not yet answered, if any came.
    fn event(&mut self) -> Option<Change> {
        if self.events.is_empty() {
            self.events.extend(self.watch.take_events());
        }
        self.events.pop_front().map(|e| Change::Event(Box::new(e)))
    }
}

impl Stream for IosStream {
    fn frame(&self) -> &Frame {
        &self.frame
    }

    fn next(&mut self, timeout: Duration) -> Result<Option<Change>, String> {
        if self.restarted() {
            return self.resync();
        }
        if let Some(event) = self.event() {
            return Ok(Some(event));
        }
        let got = self.watch.next(Instant::now() + timeout);
        if got.is_err() {
            // The old helper's trigger stream ends as a restart stops it, before the new one is
            // in place: wait out a restart under way (it holds the helper's lock) to tell a
            // restart from a helper that is gone.
            drop(self.helper.lock());
        }
        if self.restarted() {
            return self.resync();
        }
        let Some(change) = got.map_err(ios_error)? else {
            // The wait ended on a transient UI event: it leads to no read.
            if let Some(event) = self.event() {
                return Ok(Some(event));
            }
            // Idle: a default that gave way asks again now and then; the assert's poke brings the
            // change.
            let now = Instant::now();
            if self.helper.yielded() == Yield::Held && now >= self.next_retake {
                self.next_retake = now + RETAKE_EVERY;
                let mut server = self.helper.lock();
                if !self.restarted() {
                    self.helper.retake(&mut server, None, "watch");
                }
            }
            return Ok(None);
        };
        let value = {
            let mut server = self.helper.lock();
            // A restart that landed after the check above: this change is the old helper's.
            if self.restarted() {
                drop(server);
                return self.resync();
            }
            // The holder the default gave way to let go (#2706): the feed takes the mode, and the
            // assert's poke brings the windows in the next diff.
            self.helper.retake(&mut server, Some(&change.observation), "watch");
            self.helper.frame(&server, &change.observation)
        };
        let next = Frame::new(&value).map_err(|e| coded(code::EXTRACT, e))?;
        let mut diff = self.frame.diff(&next);
        let now = Instant::now();
        // A read the watch counts as a change but the wire doesn't (only what isn't sent moved):
        // the frame stays, and the next diff starts from it (a skipped `seq` is allowed).
        if diff.is_empty() && change.observation.automation == self.automation {
            self.held.hold(now, change.causes);
            return Ok(None);
        }
        // What led to the read (#2119): simee's own calls, the device's notifications, a retry.
        diff.causes = Some(self.held.take(now, change.causes).to_wire());
        let diff = serde_json::to_value(&diff).map_err(|e| coded(code::EXTRACT, e.to_string()))?;
        self.frame = next;
        self.automation = change.observation.automation;
        Ok(Some(Change::Diff(diff)))
    }
}

#[cfg(test)]
mod tests {
    use super::{Automation, Error, Yield, gives_way, refused, restart_asserts, retakes, yielded_to};

    #[test]
    fn a_restart_keeps_a_feeds_assert_and_takes_up_a_calls() {
        use Automation::{Assert, Default, Off};
        // The feed's assert came from the default (or gave way): asserting strictly could fail `busy`.
        assert_eq!(restart_asserts(true, Off), Default, "an `off` observe's restart keeps the feed's assert, giving way as it did");
        assert_eq!(restart_asserts(false, Assert), Assert);
        assert_eq!(restart_asserts(true, Assert), Assert);
        assert_eq!(restart_asserts(false, Default), Default);
        assert_eq!(restart_asserts(true, Default), Default);
        assert_eq!(restart_asserts(false, Off), Off);
    }

    #[test]
    fn the_default_assert_gives_way_only_to_automation_refusals() {
        let busy = Error::Service { op: "automation", message: "busy: automation mode on X is asserted by simee process 7".into() };
        assert!(gives_way(&busy), "another simee process holds it: automation mode is on, read it as it is");
        assert!(gives_way(&Error::Service { op: "automation", message: "this runtime's helper can't say".into() }));
        assert!(!gives_way(&Error::Service { op: "accessibility helper", message: "the helper exited".into() }));
        assert!(!gives_way(&Error::NoDisplay("X".into())));
    }

    #[test]
    fn the_default_gives_way_without_a_state_directory() {
        let no_dir = Error::Invalid(sim_coresim::axserver::NO_STATE_DIR.into());
        assert!(gives_way(&no_dir), "no HOME and no SIMEE_STATE_DIR: read as it is");
        assert_eq!(yielded_to(&no_dir), Yield::Unsettable);
        assert!(!gives_way(&Error::Invalid("thread: no".into())));
        // Told by its kind, not by words in some other invalid argument.
        assert!(!gives_way(&Error::Invalid("set SIMEE_STATE_DIR to a directory".into())));
    }

    #[test]
    fn an_assert_that_claimed_the_device_before_failing_did_not_give_way() {
        let still_off =
            Error::Service { op: "automation", message: "the helper asserted automation mode, but the device still says off".into() };
        assert!(gives_way(&still_off));
        // The helper asserts and holds the marker (put back at its stop): not `unsettable`.
        assert_eq!(refused(true, &still_off), Yield::No);
        assert_eq!(refused(false, &still_off), Yield::Unsettable);
        let busy = Error::Service { op: "automation", message: "busy: automation mode on X is asserted by simee process 7".into() };
        assert_eq!(refused(false, &busy), Yield::Held);
    }

    #[test]
    fn only_a_mode_another_process_holds_is_taken_again() {
        let busy = Error::Service { op: "automation", message: "busy: automation mode on X is asserted by simee process 7".into() };
        assert_eq!(yielded_to(&busy), Yield::Held);
        assert_eq!(yielded_to(&Error::Service { op: "automation", message: "this runtime's helper can't say".into() }), Yield::Unsettable);
        // The holder let go: automation mode went off (iOS 27.2 still reads the windows then).
        assert!(retakes(Yield::Held, false, Some(false)));
        assert!(retakes(Yield::Held, true, Some(false)));
        assert!(retakes(Yield::Held, true, None), "a helper that doesn't say: no windows tells");
        assert!(!retakes(Yield::Held, false, None));
        assert!(!retakes(Yield::Held, true, Some(true)), "the holder still holds it");
        assert!(!retakes(Yield::Unsettable, true, Some(false)), "a runtime that can't set it isn't asked again");
        assert!(!retakes(Yield::No, true, Some(false)), "a helper that never gave way (an `off` one) is left as it is");
    }

    /// The per-frame orientation read's cost beside a whole warm `observe` (#2824), on a booted
    /// simulator: `SIMEE_E2E_UDID=<udid> cargo test -p sim-api --lib observe_ios -- --ignored --nocapture`.
    /// `SIMEE_BENCH_N` reads (default 200).
    #[test]
    #[ignore = "needs a booted simulator"]
    fn orientation_read_cost() {
        use crate::observe::Reader;
        let udid = std::env::var("SIMEE_E2E_UDID").expect("SIMEE_E2E_UDID");
        let n: usize = std::env::var("SIMEE_BENCH_N").ok().and_then(|v| v.parse().ok()).unwrap_or(200);
        let median = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            (v[v.len() / 2], v[v.len() * 9 / 10])
        };
        let (mut reads, mut turns, mut last) = (Vec::with_capacity(n), 0, None);
        for _ in 0..n {
            let t = std::time::Instant::now();
            let r = super::read_rotation(None, &udid).expect("reads").0;
            reads.push(t.elapsed().as_secs_f64() * 1e3);
            turns += usize::from(last.is_some_and(|l| l != r));
            last = Some(r);
        }
        // The looks around each read, over the display they keep, say the same.
        let mut look = super::TurnLook::reader(None, udid.clone());
        assert_eq!(look(), last, "the first look opens the display");
        let mut looks = Vec::with_capacity(n);
        for _ in 0..n {
            let t = std::time::Instant::now();
            assert_eq!(look(), last);
            looks.push(t.elapsed().as_secs_f64() * 1e3);
        }
        let (look_p50, look_p90) = median(looks);
        println!("look at the kept display: p50 {look_p50:.3} ms p90 {look_p90:.3} ms");
        let mut reader = super::IosReader::default();
        reader.observe(&udid, Automation::Default).expect("first observe");
        let mut frames = Vec::with_capacity(n);
        for _ in 0..n {
            let t = std::time::Instant::now();
            reader.observe(&udid, Automation::Default).expect("observe");
            frames.push(t.elapsed().as_secs_f64() * 1e3);
        }
        let ((read_p50, read_p90), (frame_p50, frame_p90)) = (median(reads), median(frames));
        println!(
            "orientation read: p50 {read_p50:.3} ms p90 {read_p90:.3} ms; warm observe: p50 {frame_p50:.3} ms p90 {frame_p90:.3} ms; \
             share {:.1}%; changes {turns} in {n} reads",
            100.0 * read_p50 / frame_p50
        );
    }
}
