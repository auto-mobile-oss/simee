//! iOS's reader for `observe` and `watch` (#2180): the in-device accessibility helper
//! (`sim_coresim::AxServer`, #2118) read as wire format v1 frames (`sim_core::a11y::ios_wire`), and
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
//! A helper started (or turned) asserting (`automation: "assert"`) keeps asserting until it stops;
//! a call that doesn't ask uses it as it is. The helper is built for the device's simulator SDK on
//! first use and cached (`sim_netshape::objc_tool`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;
use sim_core::a11y::ios_ax::Observation;
use sim_core::a11y::ios_wire::{self, Read};
use sim_core::a11y::wire::Frame;
use sim_core::device::DeviceState;
use sim_coresim::{AXSERVER_ENTITLEMENTS, AXSERVER_SOURCE, AutomationMode, AxServer, Context, Device, Error, Watch};

use crate::observe::{Change, Conns, Reader, Stream, code, coded};

/// One device's helper, its reader instance (`epoch`) and its read counter (`seq`), shared by the
/// device's `observe` calls and its watch feed.
#[derive(Clone)]
pub(crate) struct Helper {
    server: Arc<Mutex<AxServer>>,
    udid: Arc<str>,
    epoch: Arc<str>,
    seq: Arc<AtomicU64>,
}

impl Helper {
    fn lock(&self) -> MutexGuard<'_, AxServer> {
        self.server.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `o` as an observe frame: the next read of this helper's epoch, captured now.
    fn frame(&self, server: &AxServer, o: &Observation) -> Value {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let now = sim_hostclock::mono_ns();
        // A simulator's uptime is the host's: its processes read the host's mach clock.
        let read = Read { device: &self.udid, epoch: &self.epoch, seq, captured_ns: now, device_uptime_ms: now / 1_000_000 };
        ios_wire::observe_frame(o, server.screen(), &read)
    }
}

/// The helpers `observe` and `watch` keep, one per device, while this process outlives each call.
static IOS_CONNS: Conns<Helper> = Conns::new(crate::holds_across_calls);

/// Stops every kept helper (a long-lived process's shutdown), each putting back what it asserted.
pub(crate) fn close_kept() {
    IOS_CONNS.close_all();
}

/// A new reader instance's epoch: 16 hex digits that differ on every start.
fn new_epoch() -> String {
    static STARTS: AtomicU64 = AtomicU64::new(0);
    let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let seed = format!("{}-{}-{wall}-{}", std::process::id(), sim_hostclock::mono_ns(), STARTS.fetch_add(1, Ordering::Relaxed));
    format!("{:016x}", sim_core::a11y::wire::fnv1a64(seed.as_bytes()))
}

/// A helper failure as a coded error: a missing API is `unsupported`, an assert another simee
/// process holds `busy`, a device without a display `not_booted`, anything else `extract`.
fn ios_error(e: Error) -> String {
    match e {
        Error::Unavailable(why) => coded(code::UNSUPPORTED, why),
        Error::Service { message, .. } if message.starts_with("busy: ") => message,
        e @ Error::NoDisplay(_) => coded(code::NOT_BOOTED, e.to_string()),
        e => coded(code::EXTRACT, e.to_string()),
    }
}

/// The helper built for `device`'s simulator SDK (cached by its source): `not_built` when it can't
/// be, `unsupported` on a runtime it isn't built for.
fn program(device: &Device) -> Result<PathBuf, String> {
    let sdk = sim_netshape::Sdk::for_runtime(&device.info().runtime_id).map_err(|e| coded(code::UNSUPPORTED, e))?;
    let built = || {
        let dir = sim_netshape::cache_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let plist = dir.join("axserver.entitlements");
        std::fs::write(&plist, AXSERVER_ENTITLEMENTS).map_err(|e| format!("{}: {e}", plist.display()))?;
        let section = format!("-Wl,-sectcreate,__TEXT,__entitlements,{}", plist.display());
        // The entitlements are part of the build: other ones make another helper.
        let source = format!("{AXSERVER_SOURCE}\n/* entitlements:\n{AXSERVER_ENTITLEMENTS}*/\n");
        sim_netshape::objc_tool(sdk, "axserver", &source, &["-framework", "Foundation", &section])
    };
    built().map_err(|e| coded(code::NOT_BUILT, format!("the accessibility helper can't be built: {e}")))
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
    /// Starts `udid`'s helper, asserting automation mode when `assert`.
    fn start(&self, udid: &str, assert: bool) -> Result<Helper, String> {
        let device =
            Context::open(self.set.as_deref()).and_then(|ctx| ctx.device(udid)).map_err(|e| coded(code::NOT_BOOTED, e.to_string()))?;
        if device.state() != DeviceState::Booted {
            return Err(coded(code::NOT_BOOTED, format!("{} isn't booted; boot it first", device.info().name)));
        }
        let program = program(&device)?;
        let mode = if assert { AutomationMode::Assert } else { AutomationMode::Report };
        let server = AxServer::start_with(&device, &program, mode).map_err(ios_error)?;
        Ok(Helper {
            server: Arc::new(Mutex::new(server)),
            udid: Arc::from(udid),
            epoch: Arc::from(new_epoch()),
            seq: Arc::new(AtomicU64::new(0)),
        })
    }

    /// `op` on `udid`'s helper, kept or started (asserting when `assert`): a helper that fails is
    /// dropped and started anew, once; `op`'s own refusals ([`Kept`]) keep it.
    fn with<T>(
        &self,
        udid: &str,
        assert: bool,
        mut op: impl FnMut(&Helper, &mut AxServer) -> Result<Kept<T>, String>,
    ) -> Result<T, String> {
        IOS_CONNS.with(
            udid,
            || self.start(udid, assert),
            |h| {
                let mut server = h.lock();
                op(h, &mut server)
            },
        )?
    }
}

/// Asserts on `server` when `assert`. A helper that doesn't answer is the outer error (it is
/// started anew); a refused assert is the call's, and keeps the helper.
fn assert_on(server: &mut AxServer, assert: bool) -> Result<Kept<()>, String> {
    if !assert {
        return Ok(Ok(()));
    }
    server.ping().map_err(ios_error)?;
    Ok(server.assert_automation().map_err(ios_error))
}

impl Reader for IosReader {
    fn use_set(&mut self, set: Option<String>) {
        self.set = set;
    }

    fn observe(&mut self, device: &str, assert: bool) -> Result<Value, String> {
        self.with(device, assert, |h, server| {
            if let Err(e) = assert_on(server, assert)? {
                return Ok(Err(e));
            }
            let o = server.observe().map_err(ios_error)?;
            Ok(Ok(h.frame(server, &o)))
        })
    }

    fn watch(&mut self, device: &str, assert: bool) -> Result<Box<dyn Stream>, String> {
        let helper = self.with(device, assert, |h, server| {
            if let Err(e) = assert_on(server, assert)? {
                return Ok(Err(e));
            }
            // A kept helper that stopped answering is started anew.
            server.ping().map_err(ios_error)?;
            Ok(Ok(h.clone()))
        })?;
        let watch = Watch::shared(helper.server.clone(), Default::default()).map_err(ios_error)?;
        let frame = {
            let server = helper.lock();
            Frame::new(&helper.frame(&server, watch.current())).map_err(|e| coded(code::EXTRACT, e))?
        };
        let automation = watch.current().automation;
        Ok(Box::new(IosStream { watch, helper, frame, automation }))
    }

    fn assert_automation(&mut self, device: &str) -> Result<(), String> {
        self.with(device, true, |_, server| assert_on(server, true))
    }

    fn stop(&mut self, device: &str) -> Result<bool, String> {
        // The helper stops as the last handle on it goes, here: the feed let go of it first.
        Ok(IOS_CONNS.close_with(device, || ()).0)
    }
}

/// The device's watch as the feed's stream: each change the watch yields, as a diff from the frame
/// before it.
struct IosStream {
    // Dropped before `helper`: the trigger stream closes before the helper may stop.
    watch: Watch,
    helper: Helper,
    frame: Frame,
    /// `frame`'s `automation`.
    automation: Option<bool>,
}

impl Stream for IosStream {
    fn frame(&self) -> &Frame {
        &self.frame
    }

    fn next(&mut self, timeout: Duration) -> Result<Option<Change>, String> {
        let Some(change) = self.watch.next(Instant::now() + timeout).map_err(ios_error)? else { return Ok(None) };
        let value = {
            let server = self.helper.lock();
            self.helper.frame(&server, &change.observation)
        };
        let next = Frame::new(&value).map_err(|e| coded(code::EXTRACT, e))?;
        let diff = self.frame.diff(&next);
        // A read the watch counts as a change but the wire doesn't (only what isn't sent moved):
        // the frame stays, and the next diff starts from it (a skipped `seq` is allowed).
        if diff.is_empty() && change.observation.automation == self.automation {
            return Ok(None);
        }
        let diff = serde_json::to_value(&diff).map_err(|e| coded(code::EXTRACT, e.to_string()))?;
        self.frame = next;
        self.automation = change.observation.automation;
        Ok(Some(Change::Diff(diff)))
    }
}
