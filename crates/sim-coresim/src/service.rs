//! Service context, device sets and devices.

use std::ptr;
use std::time::Duration;

use block2::{Block, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{msg_send, sel};
use objc2_foundation::{NSError, NSNumber, NSString};
use sim_core::boot_watch::{IfStuck, Overran, SERVICE, WATCHDOG, Watchdog, boot_call};
use sim_core::device::{DeviceInfo, DeviceState, DeviceTypeInfo, RuntimeInfo, Selection, select};
use sim_core::form_factor::{apple_kind, apple_type_form_factor};
use sim_core::hid::Orientation;
use sim_core::ios_status_bar::StatusBar;
use sim_core::platform::Platform;

use crate::display::Display;
use crate::error::{Error, Result};
use crate::hid::Hid;
use crate::rt::{self, CGSize, Library, Obj, SendObj};

use sim_apple_tooling::xcode_host::CORE_SIMULATOR;

/// The developer directory to use: `DEVELOPER_DIR`, else the first Xcode that has SimulatorKit
/// (the selection link, `xcode-select -p`, an installed Xcode; `sim_apple_tooling::xcode`), resolved once per
/// process. The error names what was tried.
pub fn developer_dir() -> Result<String> {
    sim_apple_tooling::xcode_host::developer_dir().map_err(Error::Setup)
}

/// Where SimulatorKit may be for a developer directory, in the order to try.
fn simulator_kit_candidates(developer_dir: &str) -> Vec<String> {
    sim_apple_tooling::xcode::simulator_kit_paths(developer_dir)
}

/// Loads the first SimulatorKit of [`simulator_kit_candidates`] that opens, else
/// [`Error::Setup`] naming every path tried and the cause (a `DEVELOPER_DIR` on the Command Line
/// Tools is named as such, with an installed Xcode that would work).
fn open_simulator_kit(developer_dir: &str) -> Result<Library> {
    let candidates = simulator_kit_candidates(developer_dir);
    candidates
        .iter()
        .find_map(|path| Library::open(path).ok())
        .ok_or_else(|| Error::Setup(sim_apple_tooling::xcode_host::no_simulator_kit(developer_dir, &candidates)))
}

/// What a boot hands the service besides the device ([`Device::boot_with`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct BootOptions<'a> {
    /// Extra environment for the device's launchd (the `env` option).
    pub env: &'a [(String, String)],
    /// launchd labels to disable (`true`) or enable (`false`) for this boot (`disabled_jobs`, what
    /// `simctl boot --disabledJob=`/`--enabledJob=` pass). CoreSimulator writes them, as they are,
    /// to [`sim_core::launchd::boot_plist_path`], replacing that file (and deletes it on a boot
    /// without them); only a runtime whose launchd_sim reads that directory (iOS 18.0) applies them.
    pub jobs: &'a [(String, bool)],
}

/// The options dictionary for `bootWithOptions:`, its `disabled_jobs` under `jobs_key`.
fn boot_options(opts: &BootOptions<'_>, jobs_key: &str) -> Obj {
    let options = rt::mutable_dictionary();
    if !opts.env.is_empty() {
        rt::dict_set(&options, "env", &rt::string_dictionary(opts.env));
    }
    if !opts.jobs.is_empty() {
        rt::dict_set(&options, jobs_key, &rt::bool_dictionary(opts.jobs));
    }
    options
}

/// CoreSimulator's key for the disabled jobs (its exported `SimDeviceBootKeyDisabledJobs`).
fn disabled_jobs_key() -> String {
    jobs_key_or_default(
        rt::string_symbol(c"SimDeviceBootKeyDisabledJobs").ok().and_then(|k| k.downcast::<NSString>().ok()).map(|s| s.to_string()),
    )
}

/// The exported key, else the literal CoreSimulator 1174 uses (a service that doesn't know the key
/// ignores it).
fn jobs_key_or_default(exported: Option<String>) -> String {
    exported.filter(|k| !k.is_empty()).unwrap_or_else(|| "disabled_jobs".to_owned())
}

#[cfg(test)]
mod boot_options_tests {
    use objc2::class;

    use super::*;

    /// `obj` as an XML property list, as CoreSimulator writes the jobs to disk.
    fn xml_plist(obj: &AnyObject) -> String {
        let mut error: *mut NSError = ptr::null_mut();
        // SAFETY: takes a property-list object, a format (100: XML), options (0) and an NSError**;
        // returns nil on failure.
        let data: Option<Obj> = unsafe {
            msg_send![class!(NSPropertyListSerialization), dataWithPropertyList: obj, format: 100usize, options: 0usize, error: &mut error]
        };
        let data = data.expect("serialized");
        // SAFETY: `length` returns NSUInteger and `bytes` a pointer to that many bytes, alive while `data` is.
        let bytes = unsafe {
            let len: usize = msg_send![&*data, length];
            let ptr: *const std::ffi::c_void = msg_send![&*data, bytes];
            std::slice::from_raw_parts(ptr.cast::<u8>(), len).to_vec()
        };
        String::from_utf8(bytes).expect("utf-8")
    }

    #[test]
    fn the_jobs_go_in_as_a_dictionary_of_booleans_beside_the_environment() {
        let env = [("SIMEE".to_owned(), "1".to_owned())];
        let jobs = [("com.apple.PosterBoard".to_owned(), true), ("com.apple.example".to_owned(), false)];
        let xml = xml_plist(&boot_options(&BootOptions { env: &env, jobs: &jobs }, "disabled_jobs"));
        let compact: String = xml.split_whitespace().collect();
        assert!(
            compact.contains(
                "<key>disabled_jobs</key><dict><key>com.apple.PosterBoard</key><true/><key>com.apple.example</key><false/></dict>"
            ),
            "{xml}"
        );
        assert!(compact.contains("<key>env</key><dict><key>SIMEE</key><string>1</string></dict>"), "{xml}");
    }

    #[test]
    fn without_jobs_or_environment_the_options_are_empty() {
        let compact: String = xml_plist(&boot_options(&BootOptions::default(), "disabled_jobs")).split_whitespace().collect();
        assert!(compact.contains("<dict/>"), "{compact}");
        let env = [("A".to_owned(), "b".to_owned())];
        let compact: String = xml_plist(&boot_options(&BootOptions { env: &env, jobs: &[] }, "k")).split_whitespace().collect();
        assert!(!compact.contains("<key>k</key>"), "no jobs key without jobs: {compact}");
    }

    #[test]
    fn the_jobs_key_is_coresimulators_export_or_its_literal() {
        assert_eq!(jobs_key_or_default(Some("disabled_jobs_v2".into())), "disabled_jobs_v2");
        assert_eq!(jobs_key_or_default(None), "disabled_jobs", "the symbol is missing");
        assert_eq!(jobs_key_or_default(Some(String::new())), "disabled_jobs");
        // With CoreSimulator loaded the export is the literal (1174.21).
        if Library::open(CORE_SIMULATOR).is_ok() {
            assert_eq!(disabled_jobs_key(), "disabled_jobs");
        }
    }
}

#[cfg(test)]
mod set_call_tests {
    use std::sync::mpsc;
    use std::time::Instant;

    use super::*;

    /// Waits (up to 5 s) until `w` has no abandoned call named `op` left.
    fn until_answered(w: &Watchdog, op: &str) {
        let end = Instant::now() + Duration::from_secs(5);
        while w.outstanding(op) {
            assert!(Instant::now() < end, "{op} still blocked");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_set_read_the_service_never_answers_is_an_error_within_the_limit_naming_the_call_and_the_wait() {
        static W: Watchdog = Watchdog::new();
        let (release, never) = mpsc::channel::<()>();
        let within = Duration::from_millis(50);
        let started = Instant::now();
        let r: Result<Vec<u8>> = set_call(&W, "devicesByUDID allValues", within, move || {
            never.recv().ok();
            Ok(vec![])
        });
        let took = started.elapsed();
        let Err(e @ Error::TimedOut { op: "devicesByUDID allValues", after }) = r else { panic!("expected TimedOut: {r:?}") };
        assert_eq!(after, within);
        assert!(took >= within && took < Duration::from_secs(5), "{took:?}");
        let msg = e.to_string();
        assert!(msg.contains("devicesByUDID allValues") && msg.contains("50ms"), "{msg}");

        // The same read again while the first is still blocked: refused at once, no new thread.
        let started = Instant::now();
        let r: Result<()> = set_call(&W, "devicesByUDID allValues", Duration::from_secs(60), || unreachable!("never started"));
        assert!(
            matches!(&r, Err(Error::Stuck { op: "devicesByUDID allValues", pending }) if pending == &["devicesByUDID allValues"]),
            "{r:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(5));

        // Another kind of read still runs: a stuck listing doesn't stop a UDID lookup.
        let r: Result<u8> = set_call(&W, "devicesByUDID objectForKey:", Duration::from_secs(5), || Ok(7));
        assert_eq!(r.ok(), Some(7));

        // Once the service answers the abandoned call, the read runs again.
        release.send(()).ok();
        until_answered(&W, "devicesByUDID allValues");
        let r: Result<u8> = set_call(&W, "devicesByUDID allValues", Duration::from_secs(5), || Ok(1));
        assert_eq!(r.ok(), Some(1));
    }

    #[test]
    fn a_set_read_that_answers_returns_its_answer_or_its_error() {
        static W: Watchdog = Watchdog::new();
        let r: Result<u8> = set_call(&W, "defaultDeviceSetWithError:", SET_CALL_WITHIN, || Ok(3));
        assert_eq!(r.ok(), Some(3));
        let r: Result<u8> = set_call(&W, "defaultDeviceSetWithError:", SET_CALL_WITHIN, || Err(Error::Unusable("nil".into())));
        assert!(matches!(r, Err(Error::Unusable(_))), "{r:?}");
        assert!(W.stuck(SERVICE).is_empty(), "nothing left behind");
        assert_eq!(SET_CALL_WITHIN, CONNECT_WITHIN, "a set read gets the connect's limit");
    }
}

#[cfg(test)]
mod developer_dir_tests {
    use super::*;

    #[test]
    fn simulator_kit_is_looked_for_where_xcode_27_moved_it_then_where_it_was() {
        let kit = "SimulatorKit.framework/SimulatorKit";
        assert_eq!(
            simulator_kit_candidates("/Applications/Xcode-27.2.0.app/Contents/Developer"),
            [
                format!("/Applications/Xcode-27.2.0.app/Contents/SharedFrameworks/{kit}"),
                format!("/Applications/Xcode-27.2.0.app/Contents/Developer/Library/PrivateFrameworks/{kit}"),
            ]
        );
        assert_eq!(
            simulator_kit_candidates("/Applications/Xcode.app/Contents/Developer/"),
            [
                format!("/Applications/Xcode.app/Contents/SharedFrameworks/{kit}"),
                format!("/Applications/Xcode.app/Contents/Developer/Library/PrivateFrameworks/{kit}"),
            ],
            "a trailing slash"
        );
        assert_eq!(
            simulator_kit_candidates("/Library/Developer/CommandLineTools"),
            [format!("/Library/Developer/CommandLineTools/Library/PrivateFrameworks/{kit}")],
            "not inside an app's Contents: only the developer directory's own"
        );
        assert_eq!(simulator_kit_candidates("/"), [format!("/Library/PrivateFrameworks/{kit}")]);
    }

    #[test]
    fn a_missing_simulator_kit_is_a_setup_error_and_names_every_path_tried() {
        let Err(Error::Setup(msg)) = open_simulator_kit("/nonexistent/Xcode.app/Contents/Developer") else {
            panic!("expected Error::Setup");
        };
        assert!(msg.contains("/nonexistent/Xcode.app/Contents/SharedFrameworks/"), "{msg}");
        assert!(msg.contains("/nonexistent/Xcode.app/Contents/Developer/Library/PrivateFrameworks/"), "{msg}");
    }
}

/// Output of a process run inside the device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecOutput {
    pub pid: i32,
    pub stdout: String,
    pub stderr: String,
    /// The program's wait status as the service's termination handler reported it (a `waitpid`
    /// status: 256 for exit code 1; decode it with `sim_core::signal::decode_wait_status`); `None`
    /// when the handler didn't answer in time.
    pub status: Option<i32>,
}

/// A program started inside the device by [`Device::exec_start`], not yet waited for. Holds
/// only its pid and output pipes, so it may be waited for on any thread.
#[derive(Debug)]
pub struct Running {
    pub pid: i32,
    path: String,
    out: std::io::PipeReader,
    err: std::io::PipeReader,
    status: std::sync::mpsc::Receiver<i32>,
}

impl Running {
    /// Reads the program's output to EOF; one still running after `timeout` (none: no limit) is
    /// killed and the call is an error.
    pub fn wait(self, timeout: Option<std::time::Duration>) -> Result<ExecOutput> {
        let Running { pid, path, out, err, status } = self;
        let Some(read) = sim_core::bounded::read_both(out, err, timeout) else {
            crate::procs::signal(pid, libc::SIGKILL).ok();
            let secs = timeout.unwrap_or_default().as_secs_f64();
            return Err(Error::Service { op: "exec", message: format!("{path} didn't finish in {secs}s, so it was killed") });
        };
        let (stdout, stderr) = read.map_err(|e| Error::Invalid(format!("read: {e}")))?;
        // The pipes close when the program does, and the handler runs just after, on a queue of
        // the service's own (no run loop needed: it answers in a CLI that has none). Measured on
        // iOS 27.2 it can still be pending when the pipes close (6 in 10 `defaults` runs read
        // nothing without waiting), so wait briefly; it arrives within milliseconds (#4195).
        let status = status.recv_timeout(Duration::from_secs(2)).ok();
        Ok(ExecOutput {
            pid,
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            status,
        })
    }
}

/// Light or dark UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Appearance {
    Light,
    Dark,
}

/// How long connecting to the simulator service may take ([`Context::open`]) before it is
/// abandoned as wedged.
pub const CONNECT_WITHIN: Duration = Duration::from_secs(120);

/// Runs `call`, a blocking service call named `name`, on a watchdog thread bounded by `within`
/// ([`sim_core::boot_watch::Watchdog::within`]); `op` names it in [`Error::TimedOut`]. With
/// [`IfStuck::Refuse`] it answers [`Error::Stuck`] at once while a call abandoned earlier is still
/// blocked in the service (#2380), instead of leaking another thread.
///
/// A call still blocked in the service at the deadline is abandoned: its thread is leaked and
/// runs on until the service answers (or the process exits). That is safe because the thread owns
/// everything it touches: its own retains of the objects it messages ([`SendObj`] clones, so the
/// device and its options outlive every caller's handle and nothing is freed under it), no Rust
/// lock or borrow of the caller's, and the frameworks it calls into are never unloaded
/// ([`Library`] never `dlclose`s). When the service does answer, the thread drops the answer (the
/// caller is gone), drains its own autorelease pool and releases its objects.
fn watched<T: Send + 'static>(
    op: &'static str,
    name: String,
    if_stuck: IfStuck,
    within: Duration,
    call: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    watched_by(&WATCHDOG, op, name, if_stuck, within, call)
}

/// [`watched`] on `watchdog`: the process's [`WATCHDOG`] in use, a test's own in unit tests.
fn watched_by<T: Send + 'static>(
    watchdog: &'static Watchdog,
    op: &'static str,
    name: String,
    if_stuck: IfStuck,
    within: Duration,
    call: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    match watchdog.within(SERVICE, &name, if_stuck, within, move || crate::autoreleasepool(call)) {
        Ok(answer) => answer,
        Err(Overran::Deadline) => Err(Error::TimedOut { op, after: within }),
        Err(Overran::Stuck(pending)) => Err(Error::Stuck { op, pending }),
        Err(Overran::Lost(why)) => Err(Error::Service { op, message: why }),
    }
}

/// How long a call that reads the device set may take (opening the default set, listing its
/// devices, looking a UDID up in it) before it is abandoned as wedged (#4171). Each is one round
/// trip to the same service the connect waits on, so it gets the connect's limit
/// ([`CONNECT_WITHIN`]): long enough for a loaded host, short enough that a wedged service is an
/// error instead of a `devices` or `resolve` that never returns.
const SET_CALL_WITHIN: Duration = CONNECT_WITHIN;

/// Runs `call`, a device-set read named `op` (the selectors it sends), bounded by `within` on
/// `watchdog` (see [`watched`]): one that doesn't return is [`Error::TimedOut`] naming `op` and the
/// wait. Unlike a connect or a boot it still starts while an unrelated call (a boot, say) is stuck
/// in the service, since a read often answers then; but while an earlier `op` abandoned at its
/// deadline is still blocked it answers [`Error::Stuck`] at once, so a wedged service leaks at most
/// one thread per kind of read, not one per call. An abandoned read counts as stuck for the whole
/// service: every later connect and boot in the process answers [`Error::Stuck`] until it returns
/// (#2380's fail-fast), not only reads of its own kind.
fn set_call<T: Send + 'static>(
    watchdog: &'static Watchdog,
    op: &'static str,
    within: Duration,
    call: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    if watchdog.outstanding(op) {
        return Err(Error::Stuck { op, pending: vec![op.to_owned()] });
    }
    watched_by(watchdog, op, op.to_owned(), IfStuck::Proceed, within, call)
}

/// Connects to the simulator service for the developer directory within `within`: the shared
/// service context and the SimulatorKit it loaded.
fn connect(within: Duration) -> Result<(Obj, Library)> {
    let dir = developer_dir()?;
    Library::open(CORE_SIMULATOR).map_err(|_| Error::Setup(sim_apple_tooling::xcode::framework_missing(CORE_SIMULATOR, Some(&dir))))?;
    let kit = open_simulator_kit(&dir)?;
    let cls = rt::class(c"SimServiceContext")?;
    if cls.class_method(sel!(sharedServiceContextForDeveloperDir:error:)).is_none() {
        return Err(Error::Unavailable("method +[SimServiceContext sharedServiceContextForDeveloperDir:error:]".into()));
    }
    let at = dir.clone();
    let context = watched("connect", "connect".into(), IfStuck::Refuse, within, move || {
        // SAFETY: the class method exists (checked) and takes (NSString, NSError**), returning an object.
        let context: std::result::Result<Obj, Retained<NSError>> =
            unsafe { msg_send![cls, sharedServiceContextForDeveloperDir: &*rt::nsstring(&dir), error: _] };
        context.map(SendObj).map_err(|e| rt::service_error("connect", &e))
    })
    // The service's own text says it failed; the fix is first launch and a service restart.
    .map_err(|e| match e {
        Error::Service { op: "connect", message } => {
            Error::Service { op: "connect", message: sim_apple_tooling::xcode::connect_failed(&message, Some(&at)) }
        }
        other => other,
    })?;
    Ok((context.0, kit))
}

/// Whether the simulator service answers within `within` (#2380): connects as [`Context::open`]
/// does, without opening a device set. The service context is shared, so once this returns `Ok`
/// the next [`Context::open`] connects at once.
pub fn connect_within(within: Duration) -> Result<()> {
    connect(within).map(drop)
}

/// A connection to the simulator service and one device set: the default set, or another
/// directory of devices ([`Context::open`]).
pub struct Context {
    context: Obj,
    pub(crate) set: Obj,
    kit: Library,
}

impl Context {
    /// Connects to the service for the active developer directory, on the default device set.
    pub fn new() -> Result<Self> {
        Self::open(None)
    }

    /// Connects to the service on the device set at `set` (an absolute directory that exists), or
    /// on the default set (`~/Library/Developer/CoreSimulator/Devices`) for `None` (#409).
    /// Simulator.app opens a window for each device of the default set that boots; a device of
    /// another set (as `simctl --set` makes) boots with no window.
    pub fn open(set: Option<&str>) -> Result<Self> {
        Self::open_within(set, CONNECT_WITHIN)
    }

    /// [`Context::open`], with connecting to the service and then opening the set each bounded by
    /// `within` (#2380, #4171): a wedged service is [`Error::TimedOut`] instead of a call that
    /// never returns.
    pub fn open_within(set: Option<&str>, within: Duration) -> Result<Self> {
        if let Some(path) = set {
            if !path.starts_with('/') {
                return Err(Error::Invalid(format!("a device set is an absolute path, not `{path}`")));
            }
            // Opening a set makes nothing: a caller that creates devices makes its directory first.
            if !std::path::Path::new(path).is_dir() {
                return Err(Error::Invalid(sim_core::device::missing_device_set(path)));
            }
        }
        let (context, kit) = connect(within)?;
        let service = SendObj(context.clone());
        let set = match set {
            None => {
                rt::require(&context, sel!(defaultDeviceSetWithError:))?;
                set_call(&WATCHDOG, "defaultDeviceSetWithError:", within, move || {
                    // Moved whole, so the thread owns the retain (not a capture of the field).
                    let service = service;
                    // SAFETY: the method exists (checked) and takes NSError**, returning the device set.
                    let set: std::result::Result<Obj, Retained<NSError>> = unsafe { msg_send![&*service.0, defaultDeviceSetWithError: _] };
                    set.map(SendObj).map_err(|e| rt::service_error("open device set", &e))
                })?
            }
            Some(path) => {
                rt::require(&context, sel!(deviceSetWithPath:error:))?;
                let path = path.to_owned();
                set_call(&WATCHDOG, "deviceSetWithPath:error:", within, move || {
                    let service = service;
                    // SAFETY: the method exists (checked) and takes (NSString, NSError**), returning the
                    // device set at that path (nil with the error set on failure).
                    let set: std::result::Result<Obj, Retained<NSError>> =
                        unsafe { msg_send![&*service.0, deviceSetWithPath: &*rt::nsstring(&path), error: _] };
                    set.map(SendObj).map_err(|e| rt::service_error("open device set", &e))
                })?
            }
        };
        Ok(Self { context, set: set.0, kit })
    }

    /// The directory of this connection's device set.
    pub fn set_path(&self) -> String {
        rt::string_prop(&self.set, sel!(setPath))
    }

    /// All devices in the set, sorted by runtime then name.
    pub fn devices(&self) -> Result<Vec<Device>> {
        let mut devices = self.unsorted_devices()?;
        devices.sort_by_cached_key(|d| {
            let i = d.info();
            (i.runtime_id, i.name, i.udid)
        });
        Ok(devices)
    }

    /// Resolves a UDID, a name, or `booted`.
    pub fn device(&self, query: &str) -> Result<Device> {
        match self.by_udid(query)? {
            Some(device) => Ok(device),
            None => self.resolve(query).map(|(device, _)| device),
        }
    }

    /// The device whose UDID `query` is (in any case), looked up in the set's UDID-keyed
    /// dictionary: one hash lookup however many simulators the host has. The dictionary is the
    /// service's live one (`-devicesByUDID` copies it per call; the copy is lazy), so a deleted
    /// device misses and a renamed one reads its new name. `None` when `query` isn't a UDID, no
    /// device has it, or the service has no such dictionary: the caller then selects.
    /// Bounded by [`SET_CALL_WITHIN`] (#4171): a service that doesn't answer is [`Error::TimedOut`].
    fn by_udid(&self, query: &str) -> Result<Option<Device>> {
        if !sim_core::device::is_udid(query) {
            return Ok(None);
        }
        let set = SendObj(self.set.clone());
        let query = query.to_owned();
        let found = set_call(&WATCHDOG, "devicesByUDID objectForKey:", SET_CALL_WITHIN, move || {
            // Moved whole, so the thread owns the retain (not a capture of the field).
            let set = set;
            let Some(devices) = rt::optional_prop(&set.0, sel!(devicesByUDID)) else { return Ok(None) };
            let Ok(cls) = rt::class(c"NSUUID") else { return Ok(None) };
            // SAFETY: `alloc` returns an uninitialized instance, consumed by the init call below.
            let alloc: objc2::rc::Allocated<AnyObject> = unsafe { msg_send![cls, alloc] };
            // SAFETY: `-[NSUUID initWithUUIDString:]` takes an NSString and returns nil unless it is
            // a UUID (any case).
            let key: Option<Obj> = unsafe { msg_send![alloc, initWithUUIDString: &*rt::nsstring(&query)] };
            let Some(key) = key else { return Ok(None) };
            // SAFETY: the dictionary maps NSUUIDs to SimDevices; `objectForKey:` returns nil or the
            // value.
            let obj: Option<Obj> = unsafe { msg_send![&*devices, objectForKey: &*key] };
            Ok(obj.map(SendObj))
        })?;
        Ok(found.map(|obj| Device { obj: obj.0, kit: self.kit }))
    }

    /// Resolves a UDID, a name, or `booted`, with the device's info (read while selecting).
    pub fn resolve(&self, query: &str) -> Result<(Device, DeviceInfo)> {
        if let Some(device) = self.by_udid(query)? {
            let info = device.info();
            return Ok((device, info));
        }
        let mut devices = self.unsorted_devices()?;
        // `select` reads only the UDID, name and state, and doesn't depend on order: read just
        // those of every device (the UDID alone when it names one), then the full info of the
        // match.
        let mut udids: Vec<String> = Vec::with_capacity(devices.len());
        let by_udid = devices.iter().position(|d| {
            udids.push(d.udid());
            udids.last().is_some_and(|u| u.eq_ignore_ascii_case(query))
        });
        let i = match by_udid {
            Some(i) => i,
            None => {
                let keys: Vec<DeviceInfo> = devices.iter().zip(udids).map(|(d, udid)| d.selection_info_with(udid)).collect();
                match select(&keys, query) {
                    Selection::One(i) => i,
                    Selection::None => return Err(Error::NotFound(query.to_owned())),
                    Selection::Ambiguous => return Err(Error::Ambiguous(sim_core::device::ambiguous(&keys, query, "a UDID"))),
                }
            }
        };
        let device = devices.swap_remove(i);
        let info = device.info();
        Ok((device, info))
    }

    /// The devices to select from: [`select`] keys (UDID, name and state) only, unsorted; the
    /// API resolves a query across platforms with these.
    pub fn selection_infos(&self) -> Result<Vec<DeviceInfo>> {
        Ok(self.unsorted_devices()?.iter().map(Device::selection_info).collect())
    }

    /// Every device in the set, in no order: the UDID-keyed dictionary's values where the service
    /// has one, as `-[SimDeviceSet devices]` sorts them all (`-[SimDevice compare:]`, which reads
    /// each runtime) on every call, ~0.9 ms with 89 simulators against microseconds. Bounded by
    /// [`SET_CALL_WITHIN`] (#4171): a service that doesn't answer is [`Error::TimedOut`].
    fn unsorted_devices(&self) -> Result<Vec<Device>> {
        let set = SendObj(self.set.clone());
        let op = if rt::responds(&self.set, sel!(devicesByUDID)) { "devicesByUDID allValues" } else { "devices" };
        let list = set_call(&WATCHDOG, op, SET_CALL_WITHIN, move || {
            // Moved whole, so the thread owns the retain (not a capture of the field).
            let set = set;
            let list: Obj = match rt::optional_prop(&set.0, sel!(devicesByUDID)) {
                // SAFETY: `allValues` on an NSDictionary returns a non-nil NSArray.
                Some(by_udid) => unsafe { msg_send![&*by_udid, allValues] },
                None => rt::object_prop(&set.0, sel!(devices))?,
            };
            Ok(rt::array_items(&list).into_iter().map(SendObj).collect::<Vec<_>>())
        })?;
        Ok(list.into_iter().map(|obj| Device { obj: obj.0, kit: self.kit }).collect())
    }

    /// Installed runtimes.
    pub fn runtimes(&self) -> Result<Vec<RuntimeInfo>> {
        let types = self.device_type_objects().unwrap_or_default();
        Ok(self.runtime_objects()?.iter().map(|r| runtime_info(r, &types)).collect())
    }

    /// Known device types.
    pub fn device_types(&self) -> Result<Vec<DeviceTypeInfo>> {
        Ok(self.device_type_objects()?.iter().map(|t| device_type_info(t)).collect())
    }

    fn runtime_objects(&self) -> Result<Vec<Obj>> {
        Ok(rt::array_items(&*rt::object_prop(&self.context, sel!(supportedRuntimes))?))
    }

    fn device_type_objects(&self) -> Result<Vec<Obj>> {
        Ok(rt::array_items(&*rt::object_prop(&self.context, sel!(supportedDeviceTypes))?))
    }

    /// Creates a device. `device_type` and `runtime` match by identifier or name.
    pub fn create(&self, name: &str, device_type: &str, runtime: &str) -> Result<Device> {
        self.create_where(name, device_type, runtime, |r| matches(r, runtime))
    }

    /// Creates a device on the runtime with identifier `runtime` and build `build` exactly (a
    /// bundle's), never another build listed under the same identifier.
    pub fn create_on_build(&self, name: &str, device_type: &str, runtime: &str, build: &str) -> Result<Device> {
        self.create_where(name, device_type, &format!("{runtime} ({build})"), |r| {
            rt::string_prop(r, sel!(identifier)).eq_ignore_ascii_case(runtime) && rt::string_prop(r, sel!(buildVersionString)) == build
        })
    }

    /// Creates a device of `device_type` (identifier or name) on the first runtime `pick` takes
    /// (`wanted` names it in the error when none does).
    fn create_where(&self, name: &str, device_type: &str, wanted: &str, pick: impl Fn(&AnyObject) -> bool) -> Result<Device> {
        let rt_obj = self.runtime_objects()?.into_iter().find(|r| pick(r)).ok_or_else(|| Error::NotFound(wanted.into()))?;
        // The runtime's own device types when it lists them, else every known one; the service
        // lists every family, so keep those the runtime's OS runs.
        // A device-specific runtime (`iOS-27-2-iPhone19-4`) says which it runs with
        // `supportsDeviceType:`; the service refuses the rest with "Incompatible device" (#2854).
        let listed: Vec<Obj> = match rt::optional_prop(&rt_obj, sel!(supportedDeviceTypes)) {
            Some(list) => rt::array_items(&list),
            None => self.device_type_objects()?,
        };
        let listed: Vec<Obj> = listed.into_iter().filter(|t| supports(&rt_obj, t) != Some(false)).collect();
        let infos: Vec<_> = listed.iter().map(|t| device_type_info(t)).collect();
        let runtime_id = rt::string_prop(&rt_obj, sel!(identifier));
        let fits: Vec<bool> =
            infos.iter().map(|i| sim_core::device::device_types_for_runtime(std::slice::from_ref(i), &runtime_id).len() == 1).collect();
        let Some(ty) = listed.iter().zip(&fits).find(|(t, fit)| **fit && matches(t, device_type)).map(|(t, _)| t) else {
            let offered: Vec<_> = infos.into_iter().zip(&fits).filter(|(_, fit)| **fit).map(|(i, _)| i).collect();
            return Err(Error::Invalid(sim_core::device::device_type_unavailable(
                &offered,
                device_type,
                &rt::string_prop(&rt_obj, sel!(name)),
            )));
        };
        rt::require(&self.set, sel!(createDeviceWithType:runtime:name:error:))?;
        // SAFETY: the method exists (checked) and takes (SimDeviceType, SimRuntime, NSString, NSError**).
        let created: std::result::Result<Obj, Retained<NSError>> =
            unsafe { msg_send![&*self.set, createDeviceWithType: &**ty, runtime: &*rt_obj, name: &*rt::nsstring(name), error: _] };
        Ok(Device { obj: created.map_err(|e| rt::service_error("create", &e))?, kit: self.kit })
    }

    /// Creates a device named `name` as a copy of `device` (shut down): its type, runtime and the
    /// whole data directory, settings and installed apps included. The service copies the data
    /// with APFS clones (`simctl clone`), so a copy costs little disk until either device writes.
    pub fn clone_device(&self, device: &Device, name: &str) -> Result<Device> {
        rt::require(&self.set, sel!(cloneDevice:name:error:))?;
        // SAFETY: the method exists (checked) and takes (SimDevice, NSString, NSError**), returning
        // the new SimDevice (nil with the error set on failure).
        let cloned: std::result::Result<Obj, Retained<NSError>> =
            unsafe { msg_send![&*self.set, cloneDevice: &*device.obj, name: &*rt::nsstring(name), error: _] };
        Ok(Device { obj: cloned.map_err(|e| rt::service_error("clone", &e))?, kit: self.kit })
    }

    /// [`Context::clone_device`] into another set, on any volume (`simctl clone <device> <name> <set>`).
    pub fn clone_device_into(&self, device: &Device, name: &str, to: &Context) -> Result<Device> {
        self.can_clone_into()?;
        // SAFETY: the method exists (checked) and takes (SimDevice, NSString, SimDeviceSet, NSError**),
        // returning the new SimDevice (nil with the error set on failure).
        let cloned: std::result::Result<Obj, Retained<NSError>> =
            unsafe { msg_send![&*self.set, cloneDevice: &*device.obj, name: &*rt::nsstring(name), toSet: &*to.set, error: _] };
        Ok(Device { obj: cloned.map_err(|e| rt::service_error("clone", &e))?, kit: self.kit })
    }

    /// Renames a device (`simctl rename`): the service writes the new name into the device's
    /// `device.plist`, so a rescan, `simctl list` and Simulator.app read it. A running device can
    /// be renamed.
    pub fn rename(&self, device: &Device, name: &str) -> Result<()> {
        rt::require(&device.obj, sel!(rename:error:))?;
        // SAFETY: the method exists (checked) and takes (NSString, NSError**), returning BOOL.
        let done: std::result::Result<(), Retained<NSError>> = unsafe { msg_send![&*device.obj, rename: &*rt::nsstring(name), error: _] };
        done.map_err(|e| rt::service_error("rename", &e))
    }

    /// Whether this CoreSimulator has what [`Context::create`] calls.
    pub fn can_create(&self) -> Result<()> {
        rt::require(&self.set, sel!(createDeviceWithType:runtime:name:error:))
    }

    /// Whether this CoreSimulator has what [`Context::clone_device`] calls.
    pub fn can_clone(&self) -> Result<()> {
        rt::require(&self.set, sel!(cloneDevice:name:error:))
    }

    /// Whether this CoreSimulator has what [`Context::clone_device_into`] calls.
    pub fn can_clone_into(&self) -> Result<()> {
        rt::require(&self.set, sel!(cloneDevice:name:toSet:error:))
    }

    /// Whether this CoreSimulator has what [`Context::delete`] calls.
    pub fn can_delete(&self) -> Result<()> {
        rt::require(&self.set, sel!(deleteDevice:error:))
    }

    /// Deletes a device and its data.
    pub fn delete(&self, device: &Device) -> Result<()> {
        rt::require(&self.set, sel!(deleteDevice:error:))?;
        // SAFETY: the method exists (checked) and takes (SimDevice, NSError**), returning BOOL.
        let done: std::result::Result<(), Retained<NSError>> = unsafe { msg_send![&*self.set, deleteDevice: &*device.obj, error: _] };
        done.map_err(|e| rt::service_error("delete", &e))
    }
}

/// Whether a device type or runtime is `q`, by identifier or name.
fn matches(obj: &AnyObject, q: &str) -> bool {
    rt::string_prop(obj, sel!(identifier)).eq_ignore_ascii_case(q) || rt::string_prop(obj, sel!(name)).eq_ignore_ascii_case(q)
}

/// Whether runtime `r` runs device type `t` (`-[SimRuntime supportsDeviceType:]`); `None` when
/// the selector is missing.
fn supports(r: &AnyObject, t: &AnyObject) -> Option<bool> {
    if !rt::responds(r, sel!(supportsDeviceType:)) {
        return None;
    }
    // SAFETY: the method exists (checked) and takes a SimDeviceType, returning BOOL.
    Some(unsafe { msg_send![r, supportsDeviceType: t] })
}

/// Runtime `r`, with the identifiers of the device `types` it runs (none when it can't say).
fn runtime_info(r: &AnyObject, types: &[Obj]) -> RuntimeInfo {
    // SAFETY: `available` is a BOOL getter on SimRuntime (guarded by the responds check).
    let available = rt::responds(r, sel!(available)) && unsafe { msg_send![r, available] };
    RuntimeInfo {
        identifier: rt::string_prop(r, sel!(identifier)),
        name: rt::string_prop(r, sel!(name)),
        version: rt::string_prop(r, sel!(versionString)),
        build: rt::string_prop(r, sel!(buildVersionString)),
        available,
        platform: Platform::Ios,
        availability_error: if available { None } else { availability_error(r) },
        availability_fix: None,
        supported_device_types: types
            .iter()
            .filter(|t| supports(r, t) == Some(true))
            .map(|t| rt::string_prop(t, sel!(identifier)))
            .collect(),
    }
}

/// Why CoreSimulator can't use runtime `r` (`isAvailableWithError:`, what simctl prints as
/// `availabilityError`); `None` when the selector is missing or it gives no error.
fn availability_error(r: &AnyObject) -> Option<String> {
    if !rt::responds(r, sel!(isAvailableWithError:)) {
        return None;
    }
    // SAFETY: the method exists (checked) and takes (NSError**), returning BOOL.
    let checked: std::result::Result<(), Retained<NSError>> = unsafe { msg_send![r, isAvailableWithError: _] };
    checked.err().map(|e| e.localizedDescription().to_string()).filter(|s| !s.trim().is_empty())
}

fn device_type_info(t: &AnyObject) -> DeviceTypeInfo {
    let size: CGSize = if rt::responds(t, sel!(mainScreenSize)) {
        // SAFETY: `mainScreenSize` returns CGSize by value (checked to exist).
        unsafe { msg_send![t, mainScreenSize] }
    } else {
        CGSize::default()
    };
    let scale: f32 = if rt::responds(t, sel!(mainScreenScale)) {
        // SAFETY: `mainScreenScale` returns float (checked to exist).
        unsafe { msg_send![t, mainScreenScale] }
    } else {
        0.0
    };
    let product_family = rt::string_prop(t, sel!(productFamily));
    let identifier = rt::string_prop(t, sel!(identifier));
    DeviceTypeInfo {
        identifier: identifier.clone(),
        name: rt::string_prop(t, sel!(name)),
        model: rt::string_prop(t, sel!(modelIdentifier)),
        product_family: product_family.clone(),
        screen_width: size.width,
        screen_height: size.height,
        screen_scale: f64::from(scale),
        platform: Platform::Ios,
        form_factor: apple_type_form_factor(&identifier, &product_family),
    }
}

/// One simulated device.
pub struct Device {
    pub(crate) obj: Obj,
    kit: Library,
}

/// A device handed to another thread ([`Device::sendable`]), to run a call there that may not
/// return, such as `shutdown --force`'s steps before its sweep (#2800).
pub struct SendDevice {
    obj: SendObj,
    kit: Library,
}

// SAFETY: the device object is a `SendObj` (retained and messaged from any thread, see its note);
// `kit` is a `dlopen` handle that is never closed, and `dlsym` on it is thread-safe.
unsafe impl Send for SendDevice {}

impl SendDevice {
    /// The device again, on the thread that received it.
    pub fn into_device(self) -> Device {
        Device { obj: self.obj.0, kit: self.kit }
    }
}

/// A registered state handler ([`Device::watch_state`]); dropping it unregisters the handler.
pub struct StateWatch {
    device: Obj,
    handle: u64,
    _block: RcBlock<dyn Fn(*mut AnyObject)>,
}

impl Drop for StateWatch {
    fn drop(&mut self) {
        // SAFETY: the device responds to the selector (checked at registration), which takes
        // (unsigned long long, NSError **) and returns BOOL; the handle is the registration's.
        let done: std::result::Result<(), Retained<NSError>> =
            unsafe { msg_send![&*self.device, unregisterNotificationHandler: self.handle, error: _] };
        done.ok();
    }
}

/// A failed launch's error. One that SpringBoard refused because it still holds the app as being
/// updated (`LaunchServicesDataMismatch`, #123) says so and what clears it; any other is the
/// service's own.
fn launch_error(bundle_id: &str, error: *mut NSError) -> Error {
    // SAFETY: the service wrote either nil or a valid autoreleased NSError into the out-parameter.
    if let Some(e) = unsafe { error.as_ref() } {
        let mut chain = Vec::new();
        error_chain(e, &mut chain);
        if being_updated(&chain) {
            return Error::Service { op: "launch", message: being_updated_message(bundle_id) };
        }
    }
    rt::raw_error("launch", error)
}

/// Each error's `BSErrorCodeDescription` (FrontBoard's name for its code) and
/// `NSLocalizedFailureReason`, outermost first, following `NSUnderlyingError` at most 8 deep.
/// SpringBoard's reason is the innermost error's: CoreSimulator wraps it twice.
fn error_chain(error: &AnyObject, out: &mut Vec<(String, String)>) {
    let Some(info) = rt::optional_prop(error, sel!(userInfo)) else { return };
    if !rt::responds(&info, sel!(objectForKey:)) {
        return;
    }
    let field = |key| rt::dict_string(&info, key).unwrap_or_default();
    out.push((field("BSErrorCodeDescription"), field("NSLocalizedFailureReason")));
    // SAFETY: `objectForKey:` takes a key object and returns nil or the value (checked to exist).
    let underlying: Option<Obj> = unsafe { msg_send![&*info, objectForKey: &*rt::nsstring("NSUnderlyingError")] };
    if let Some(underlying) = underlying.filter(|u| rt::responds(u, sel!(userInfo)))
        && out.len() < 8
    {
        error_chain(&underlying, out);
    }
}

/// Whether a launch error's chain (each error's code name and failure reason, see
/// [`error_chain`]) is SpringBoard holding the app as being updated: its code
/// `LaunchServicesDataMismatch`, or a reason that says the app "is being updated".
fn being_updated(chain: &[(String, String)]) -> bool {
    chain.iter().any(|(code, reason)| code == "LaunchServicesDataMismatch" || reason.to_lowercase().contains("is being updated"))
}

/// What a launch SpringBoard refused as being updated says: what happened and what clears it. It
/// names `LaunchServicesDataMismatch`, which callers match to remember the state.
fn being_updated_message(bundle_id: &str) -> String {
    format!(
        "SpringBoard holds {bundle_id} as being updated (LaunchServicesDataMismatch), which back-to-back installs can \
         leave behind (#123). Reboot the device (`simee shutdown <udid>`, then `simee boot <udid>`): only a reboot is \
         known to clear it"
    )
}

#[cfg(test)]
mod launch_error_tests {
    use objc2::class;

    use super::*;

    /// An NSError in `domain` whose userInfo holds `fields` and, when given, `underlying`.
    fn error(domain: &str, code: isize, fields: &[(&str, &str)], underlying: Option<&NSError>) -> Retained<NSError> {
        let info = rt::mutable_dictionary();
        for (k, v) in fields {
            rt::dict_set(&info, k, &rt::nsstring(v));
        }
        if let Some(u) = underlying {
            rt::dict_set(&info, "NSUnderlyingError", u);
        }
        // SAFETY: `+errorWithDomain:code:userInfo:` takes (NSString, NSInteger, NSDictionary) and
        // returns an autoreleased NSError.
        unsafe { msg_send![class!(NSError), errorWithDomain: &*rt::nsstring(domain), code: code, userInfo: &*info] }
    }

    /// What CoreSimulator returns when SpringBoard refuses a launch, as the service built it for a
    /// missing app on iOS 27.2: two FBSOpenApplicationService errors around FrontBoard's own.
    fn wrapped(code_name: &str, reason: &str) -> Retained<NSError> {
        let inner =
            error("FBSOpenApplicationErrorDomain", 4, &[("BSErrorCodeDescription", code_name), ("NSLocalizedFailureReason", reason)], None);
        let request = error(
            "FBSOpenApplicationServiceErrorDomain",
            4,
            &[("BSErrorCodeDescription", "InvalidRequest"), ("NSLocalizedDescription", "The request to open \"dev.simee.tiny\" failed.")],
            Some(&inner),
        );
        error(
            "FBSOpenApplicationServiceErrorDomain",
            4,
            &[
                ("BSErrorCodeDescription", "InvalidRequest"),
                ("NSLocalizedDescription", "Simulator device failed to launch dev.simee.tiny."),
            ],
            Some(&request),
        )
    }

    fn message(e: &Retained<NSError>) -> String {
        launch_error("dev.simee.tiny", Retained::as_ptr(e).cast_mut()).to_string()
    }

    #[test]
    fn a_launch_springboard_holds_as_being_updated_says_to_reboot() {
        let e = wrapped("LaunchServicesDataMismatch", "dev.simee.tiny is being updated");
        let m = message(&e);
        assert!(m.starts_with("launch failed: SpringBoard holds dev.simee.tiny as being updated (LaunchServicesDataMismatch)"), "{m}");
        assert!(m.contains("simee shutdown <udid>") && m.contains("simee boot <udid>"), "{m}");
    }

    #[test]
    fn the_reason_alone_or_the_code_alone_is_enough() {
        assert!(message(&wrapped("Unspecified", "The application \"Tiny\" is being updated.")).contains("LaunchServicesDataMismatch"));
        assert!(message(&wrapped("LaunchServicesDataMismatch", "")).contains("Reboot the device"));
    }

    #[test]
    fn any_other_refusal_keeps_the_services_own_message_and_its_reason() {
        let e = wrapped("NotFound", "Application info provider (FBSApplicationLibrary) returned nil for \"dev.simee.tiny\"");
        assert_eq!(
            message(&e),
            "launch failed: Simulator device failed to launch dev.simee.tiny. (The request to open \"dev.simee.tiny\" failed.; \
             The operation couldn’t be completed. Application info provider (FBSApplicationLibrary) returned nil for \"dev.simee.tiny\")"
        );
        assert_eq!(
            launch_error("dev.simee.tiny", ptr::null_mut()).to_string(),
            "launch failed: the service reported failure without an error"
        );
    }

    #[test]
    fn the_chain_is_read_outermost_first_and_stops_at_8_deep() {
        let mut chain = Vec::new();
        error_chain(&wrapped("NotFound", "gone"), &mut chain);
        let codes: Vec<&str> = chain.iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(codes, ["InvalidRequest", "InvalidRequest", "NotFound"]);
        assert_eq!(chain[2].1, "gone");
        let mut deep = error("D", 0, &[("BSErrorCodeDescription", "0")], None);
        for i in 1..20 {
            deep = error("D", i, &[("BSErrorCodeDescription", &i.to_string())], Some(&deep));
        }
        let mut chain = Vec::new();
        error_chain(&deep, &mut chain);
        assert_eq!(chain.len(), 8);
        assert!(!being_updated(&chain));
    }
}

const MACH_SEND_MSG: i32 = 0x1;
const MACH_SEND_TIMEOUT: i32 = 0x10;

unsafe extern "C" {
    static mach_task_self_: u32;
    fn mach_msg(msg: *mut std::ffi::c_void, option: i32, send_size: u32, rcv_size: u32, rcv_name: u32, timeout: u32, notify: u32) -> i32;
    fn mach_port_deallocate(task: u32, name: u32) -> i32;
}

/// Runs a `BOOL`-returning, `NSError**`-taking device method by name.
/// A CoreSimulator call behind a method that also has a `simctl` path, for [`Device::offers`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimCall {
    Location,
    ClearLocation,
    Appearance,
    ContentSize,
    ReadContentSize,
    Push,
    OpenUrl,
    StatusBar,
    ReadStatusBar,
    ClearStatusBar,
    Install,
    Uninstall,
    Terminate,
    Launch,
    Boot,
    Shutdown,
    Erase,
}

impl SimCall {
    fn selector(self) -> Sel {
        match self {
            SimCall::Location => sel!(setLocationWithLatitude:andLongitude:error:),
            SimCall::ClearLocation => sel!(clearSimulatedLocationWithError:),
            SimCall::Appearance => sel!(setUIInterfaceStyle:error:),
            SimCall::ContentSize => sel!(setContentSizeCategory:error:),
            SimCall::ReadContentSize => sel!(currentContentSizeCategory),
            SimCall::Push => sel!(sendPushNotificationForBundleID:jsonPayload:error:),
            SimCall::OpenUrl => sel!(openURL:error:),
            // One of five that came together.
            SimCall::StatusBar => sel!(overrideStatusBarTimeString:error:),
            SimCall::ReadStatusBar => {
                sel!(currentStatusBarOverridesForTimeString:dataNetworkType:wiFiMode:wiFiBars:cellularMode:operatorName:cellularBars:batteryState:batteryLevel:showNotCharging:error:)
            }
            SimCall::ClearStatusBar => sel!(clearStatusBarOverrides:error:),
            SimCall::Install => sel!(installApplication:withOptions:error:),
            SimCall::Uninstall => sel!(uninstallApplication:withOptions:error:),
            SimCall::Terminate => sel!(terminateApplicationWithID:error:),
            SimCall::Launch => sel!(launchApplicationWithID:options:error:),
            SimCall::Boot => sel!(bootWithOptions:error:),
            SimCall::Shutdown => sel!(shutdownWithError:),
            SimCall::Erase => sel!(eraseContentsAndSettingsWithError:),
        }
    }
}

macro_rules! device_call {
    ($self:ident, $op:literal, $($sel:ident : $arg:expr),+) => {{
        rt::require(&$self.obj, sel!($($sel:)+ error:))?;
        // SAFETY: the method exists (checked); argument types match the selector's signature, which
        // objc2 additionally verifies against the runtime encoding in debug builds.
        let done: std::result::Result<(), Retained<NSError>> = unsafe { msg_send![&*$self.obj, $($sel: $arg,)+ error: _] };
        done.map_err(|e| rt::service_error($op, &e))
    }};
}

impl Device {
    /// This device, to hand to another thread ([`SendDevice`]): its own retain of the device.
    pub fn sendable(&self) -> SendDevice {
        SendDevice { obj: SendObj(self.obj.clone()), kit: self.kit }
    }

    /// The device's UDID.
    pub fn udid(&self) -> String {
        rt::object_prop(&self.obj, sel!(UDID)).map(|u| rt::string_prop(&u, sel!(UUIDString))).unwrap_or_default()
    }

    /// What [`select`] reads, the UDID, name and state, read as [`Device::info`] reads them; the
    /// rest left empty (an iOS device of no known kind).
    pub fn selection_info(&self) -> DeviceInfo {
        self.selection_info_with(self.udid())
    }

    fn selection_info_with(&self, udid: String) -> DeviceInfo {
        DeviceInfo {
            udid,
            name: rt::string_prop(&self.obj, sel!(name)),
            state: self.state(),
            runtime_id: String::new(),
            device_type_id: String::new(),
            available: false,
            platform: Platform::Ios,
            form_factor: None,
            sub_platform: None,
            runner: None,
            physical: false,
        }
    }

    /// A snapshot of the device's identity and state.
    pub fn info(&self) -> DeviceInfo {
        let d = &*self.obj;
        let udid = self.udid();
        let runtime_id = rt::string_prop(d, sel!(runtimeIdentifier));
        let device_type_id = rt::string_prop(d, sel!(deviceTypeIdentifier));
        let kind = apple_kind(&device_type_id, &runtime_id);
        DeviceInfo {
            udid,
            name: rt::string_prop(d, sel!(name)),
            state: self.state(),
            runtime_id,
            device_type_id,
            // SAFETY: `available` is a BOOL getter on SimDevice (guarded by the responds check).
            available: rt::responds(d, sel!(available)) && unsafe { msg_send![d, available] },
            platform: Platform::Ios,
            form_factor: None,
            sub_platform: None,
            runner: None,
            physical: false,
        }
        .with_kind(kind)
    }

    /// Current lifecycle state.
    pub fn state(&self) -> DeviceState {
        if !rt::responds(&self.obj, sel!(state)) {
            return DeviceState::Unknown;
        }
        // SAFETY: `state` returns an unsigned long long (checked to exist).
        DeviceState::from_raw(unsafe { msg_send![&*self.obj, state] })
    }

    /// The device launchd's environment variable `name` (what `launchctl getenv` prints), read
    /// through the service with no spawn: about 1 ms where an in-device `launchctl` takes
    /// hundreds. [`Error::Unavailable`] when the service lacks `getenv:error:`, so the caller
    /// can fall back to a spawn; a name that isn't set is `Read::Unset`.
    pub fn getenv(&self, name: &str) -> Result<sim_core::device_getenv::Read> {
        rt::require(&self.obj, sel!(getenv:error:))?;
        // SAFETY: the method exists (checked) and takes (NSString, NSError**), returning an
        // NSString, nil meaning the error is set (an unset name is ENOENT). `SimDevice` is a real object, not an I/O proxy.
        let value: std::result::Result<Retained<NSString>, Retained<NSError>> =
            unsafe { msg_send![&*self.obj, getenv: &*rt::nsstring(name), error: _] };
        Ok(match value {
            Ok(v) => sim_core::device_getenv::interpret(Some(v.to_string()), None),
            Err(e) => {
                let domain = e.domain().to_string();
                sim_core::device_getenv::interpret(None, Some((&domain, e.code(), &e.localizedDescription().to_string())))
            }
        })
    }

    /// When the device's current (or last) boot began, in seconds since the reference date; `None`
    /// when the service doesn't say. A reboot changes it.
    pub fn last_booted_at(&self) -> Option<f64> {
        let date = rt::optional_prop(&self.obj, sel!(lastBootedAt))?;
        // SAFETY: an NSDate's `timeIntervalSinceReferenceDate` takes no arguments and returns a double.
        unsafe { rt::send_scalar(&date, sel!(timeIntervalSinceReferenceDate)) }
    }

    /// Calls `on_change` whenever the device's state changes (booting, booted, shutting down,
    /// shut down), until the returned watch drops: the device's `device_state` notifications, the
    /// signal idb drops its HID connection on. `on_change` runs on a service queue: keep it short.
    pub fn watch_state(&self, on_change: impl Fn() + Send + Sync + 'static) -> Result<StateWatch> {
        let register = sel!(registerNotificationHandler:);
        rt::require(&self.obj, register)?;
        rt::require(&self.obj, sel!(unregisterNotificationHandler:error:))?;
        let block = RcBlock::with_encoding::<_, _, _, rt::ObjBlock>(move |info: *mut AnyObject| {
            // A notification that can't be read counts as a change: reconnecting is always safe.
            let state = crate::autoreleasepool(|| {
                // SAFETY: the service passes nil or a valid NSDictionary for the duration of the call.
                unsafe { info.as_ref() }.and_then(|d| rt::dict_string(d, "notification")).is_none_or(|n| n == "device_state")
            });
            if state {
                on_change();
            }
        });
        type RegisterFn = unsafe extern "C" fn(*const AnyObject, Sel, *const Block<dyn Fn(*mut AnyObject)>) -> u64;
        // SAFETY: the method's signature is (void (^)(NSDictionary *)) -> unsigned long long.
        let send: RegisterFn = unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as unsafe extern "C-unwind" fn()) };
        // SAFETY: the device responds to the selector (checked); the service copies the block, and
        // the watch keeps ours alive until it unregisters.
        let handle = unsafe { send(&*self.obj, register, &*block) };
        Ok(StateWatch { device: self.obj.clone(), handle, _block: block })
    }

    /// Whether the device reports its boot sequence finished (data migration done, SpringBoard up).
    /// `None` when the service does not expose boot status.
    pub fn boot_finished(&self) -> Option<bool> {
        let info = rt::object_prop(&self.obj, sel!(bootStatus)).ok()?;
        if !rt::responds(&info, sel!(isTerminalStatus)) {
            return None;
        }
        type Getter = unsafe extern "C" fn(*const AnyObject, objc2::runtime::Sel) -> bool;
        // SAFETY: `isTerminalStatus` takes no arguments and returns BOOL (checked to exist).
        let send: Getter = unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as unsafe extern "C-unwind" fn()) };
        // SAFETY: `info` is a valid object that responds to the selector.
        Some(unsafe { send(&*info, sel!(isTerminalStatus)) })
    }

    /// What the boot waits for (`simctl bootstatus`'s number) and how long it has been going. `None` when the
    /// service doesn't say.
    pub fn boot_progress(&self) -> Option<(u32, std::time::Duration)> {
        let info = rt::object_prop(&self.obj, sel!(bootStatus)).ok()?;
        // SAFETY: `status` takes no arguments and returns an unsigned int.
        let status: u32 = unsafe { rt::send_scalar(&info, sel!(status)) }?;
        // SAFETY: `bootElapsedTime` takes no arguments and returns a double.
        let elapsed: f64 = unsafe { rt::send_scalar(&info, sel!(bootElapsedTime)) }?;
        Some((status, std::time::Duration::try_from_secs_f64(elapsed).ok()?))
    }

    /// The device type's main screen size in pixels and its scale factor.
    pub fn device_type(&self) -> Result<DeviceTypeInfo> {
        Ok(device_type_info(&*rt::object_prop(&self.obj, sel!(deviceType))?))
    }

    /// Boots the device; returns once the service reports it booted.
    pub fn boot(&self) -> Result<()> {
        self.boot_with_env(&[])
    }

    /// Boots the device with extra environment for its launchd (`env` boot option).
    pub fn boot_with_env(&self, env: &[(String, String)]) -> Result<()> {
        self.boot_with(&BootOptions { env, jobs: &[] })
    }

    /// Boots the device with `opts` (see [`BootOptions`]).
    pub fn boot_with(&self, opts: &BootOptions<'_>) -> Result<()> {
        let options = boot_options(opts, &disabled_jobs_key());
        device_call!(self, "boot", bootWithOptions: &*options)
    }

    /// [`Device::boot_with`], bounded by `within` (#2380): `bootWithOptions:` runs on a watchdog
    /// thread with its own retains of the device and the options, and one still blocked at the
    /// deadline is abandoned there (see `watched`) and answers [`Error::TimedOut`]. While an
    /// abandoned connect or boot is still blocked in the service it answers [`Error::Stuck`] at
    /// once.
    pub fn boot_within(&self, opts: &BootOptions<'_>, within: Duration) -> Result<()> {
        rt::require(&self.obj, sel!(bootWithOptions:error:))?;
        let options = SendObj(boot_options(opts, &disabled_jobs_key()));
        let device = SendObj(self.obj.clone());
        watched("boot", boot_call(&self.udid()), IfStuck::Refuse, within, move || {
            // Moved whole, so the thread owns both retains (not a capture of the fields).
            let (device, options) = (device, options);
            // SAFETY: the method exists (checked) and takes (NSDictionary, NSError**), returning
            // BOOL; both objects are retained by this thread for the call.
            let done: std::result::Result<(), Retained<NSError>> = unsafe { msg_send![&*device.0, bootWithOptions: &*options.0, error: _] };
            done.map_err(|e| rt::service_error("boot", &e))
        })
    }

    /// [`Device::shutdown`], bounded by `within` (#2380): for stopping a device whose boot call was
    /// abandoned, so it runs even while that call is still blocked in the service; one still
    /// blocked itself at the deadline answers [`Error::TimedOut`].
    pub fn shutdown_within(&self, within: Duration) -> Result<()> {
        rt::require(&self.obj, sel!(shutdownWithError:))?;
        let device = SendObj(self.obj.clone());
        watched("shutdown", format!("shutdown {}", self.udid()), IfStuck::Proceed, within, move || {
            let device = device;
            // SAFETY: the method exists (checked) and takes NSError**, returning BOOL; the device
            // is retained by this thread for the call.
            let done: std::result::Result<(), Retained<NSError>> = unsafe { msg_send![&*device.0, shutdownWithError: _] };
            done.map_err(|e| rt::service_error("shutdown", &e))
        })
    }

    /// Shuts the device down.
    pub fn shutdown(&self) -> Result<()> {
        rt::require(&self.obj, sel!(shutdownWithError:))?;
        // SAFETY: the method exists (checked) and takes NSError**, returning BOOL.
        let done: std::result::Result<(), Retained<NSError>> = unsafe { msg_send![&*self.obj, shutdownWithError: _] };
        done.map_err(|e| rt::service_error("shutdown", &e))
    }

    /// Erases all content and settings. The device must be shut down.
    pub fn erase(&self) -> Result<()> {
        rt::require(&self.obj, sel!(eraseContentsAndSettingsWithError:))?;
        // SAFETY: the method exists (checked) and takes NSError**, returning BOOL.
        let done: std::result::Result<(), Retained<NSError>> = unsafe { msg_send![&*self.obj, eraseContentsAndSettingsWithError: _] };
        done.map_err(|e| rt::service_error("erase", &e))
    }

    /// Opens a URL on the device.
    pub fn open_url(&self, url: &str) -> Result<()> {
        // SAFETY: `+[NSURL URLWithString:]` takes an NSString and returns nil for malformed input.
        let parsed: Option<Obj> = unsafe { msg_send![objc2::class!(NSURL), URLWithString: &*rt::nsstring(url)] };
        let parsed = parsed.ok_or_else(|| Error::Invalid(format!("malformed URL: {url}")))?;
        device_call!(self, "open URL", openURL: &*parsed)
    }

    /// Installs the `.app` bundle at `path`.
    pub fn install(&self, path: &str) -> Result<()> {
        let absolute = std::path::absolute(path).map_err(|e| Error::Invalid(format!("{path}: {e}")))?;
        if !absolute.exists() {
            return Err(Error::Invalid(format!("no such app bundle: {}", absolute.display())));
        }
        device_call!(self, "install", installApplication: &*rt::file_url(&absolute.to_string_lossy()), withOptions: &*rt::empty_dictionary())
    }

    /// Uninstalls an app by bundle identifier.
    pub fn uninstall(&self, bundle_id: &str) -> Result<()> {
        device_call!(self, "uninstall", uninstallApplication: &*rt::nsstring(bundle_id), withOptions: &*rt::empty_dictionary())
    }

    /// Launches an app; returns its process id.
    pub fn launch(&self, bundle_id: &str) -> Result<i32> {
        rt::require(&self.obj, sel!(launchApplicationWithID:options:error:))?;
        let mut error: *mut NSError = ptr::null_mut();
        // SAFETY: the method exists (checked) and takes (NSString, NSDictionary, NSError**), returning int.
        let pid: i32 = unsafe {
            msg_send![&*self.obj, launchApplicationWithID: &*rt::nsstring(bundle_id), options: &*rt::empty_dictionary(), error: &mut error]
        };
        if pid > 0 { Ok(pid) } else { Err(launch_error(bundle_id, error)) }
    }

    /// Terminates an app by bundle identifier.
    pub fn terminate(&self, bundle_id: &str) -> Result<()> {
        device_call!(self, "terminate", terminateApplicationWithID: &*rt::nsstring(bundle_id))
    }

    /// Adds photos and videos to a booted device's Photos library (what `simctl addmedia` calls).
    pub fn add_media(&self, paths: &[String]) -> Result<()> {
        let urls: Vec<Obj> = paths.iter().map(|p| rt::file_url(p)).collect();
        let urls = rt::object_array(&urls);
        // It throws, making an error with no domain, for a video the device can't read: a damaged
        // one, or a valid one in a codec it lacks (VP9). The other files are added all the same.
        rt::catching("add media", || device_call!(self, "add media", addMedia: &*urls))
    }

    /// Adds the certificate file at `path` to a booted device's trusted roots (what `simctl
    /// keychain add-root-cert` calls).
    pub fn add_root_certificate(&self, path: &str) -> Result<()> {
        device_call!(self, "add a root certificate", addCertificateAtURL: &*rt::file_url(path), trustAsRoot: true)
    }

    /// Whether this CoreSimulator has what [`Device::add_media`] calls.
    pub fn can_add_media(&self) -> Result<()> {
        rt::require(&self.obj, sel!(addMedia:error:))
    }

    /// Whether this CoreSimulator has what [`Device::add_root_certificate`] calls.
    pub fn can_add_root_certificate(&self) -> Result<()> {
        rt::require(&self.obj, sel!(addCertificateAtURL:trustAsRoot:error:))
    }

    /// Bundle identifiers of installed apps.
    pub fn installed_apps(&self) -> Result<Vec<String>> {
        rt::require(&self.obj, sel!(installedAppsWithError:))?;
        // SAFETY: the method exists (checked) and takes NSError**, returning an NSDictionary keyed by bundle id.
        let apps: std::result::Result<Obj, Retained<NSError>> = unsafe { msg_send![&*self.obj, installedAppsWithError: _] };
        let apps = apps.map_err(|e| rt::service_error("list apps", &e))?;
        // SAFETY: NSDictionary responds to `allKeys`, returning an NSArray.
        let keys: Obj = unsafe { msg_send![&*apps, allKeys] };
        let mut ids: Vec<String> = rt::array_items(&keys).iter().map(|k| rt::string_prop(k, sel!(description))).collect();
        ids.sort();
        Ok(ids)
    }

    /// The installed apps as the service records them: each one's ids, names, versions, `ApplicationType` and `Path`.
    pub fn installed_app_records(&self) -> Result<Vec<std::collections::BTreeMap<String, String>>> {
        rt::require(&self.obj, sel!(installedAppsWithError:))?;
        // SAFETY: the method exists (checked) and takes NSError**, returning an NSDictionary keyed by bundle id.
        let apps: std::result::Result<Obj, Retained<NSError>> = unsafe { msg_send![&*self.obj, installedAppsWithError: _] };
        let apps = apps.map_err(|e| rt::service_error("list apps", &e))?;
        // SAFETY: NSDictionary responds to `allValues`, returning an NSArray.
        let values: Obj = unsafe { msg_send![&*apps, allValues] };
        let texts = [
            "CFBundleIdentifier",
            "CFBundleDisplayName",
            "CFBundleName",
            "CFBundleShortVersionString",
            "CFBundleVersion",
            "ApplicationType",
            "Path",
        ];
        Ok(rt::array_items(&values)
            .iter()
            .filter(|app| rt::responds(app, sel!(objectForKey:)))
            .map(|app| texts.iter().filter_map(|k| rt::dict_string(app, k).map(|v| ((*k).to_owned(), v))).collect())
            .collect())
    }

    /// Switches between light and dark UI.
    pub fn set_appearance(&self, appearance: Appearance) -> Result<()> {
        let style: isize = match appearance {
            Appearance::Light => 1,
            Appearance::Dark => 2,
        };
        device_call!(self, "set appearance", setUIInterfaceStyle: style)
    }

    /// Whether the CoreSimulator in use has `call`: [`Error::Unavailable`], naming it, when it doesn't.
    /// Nothing reaches the device.
    pub fn offers(&self, call: SimCall) -> Result<()> {
        rt::require(&self.obj, call.selector())
    }

    /// Sets the simulated location.
    pub fn set_location(&self, latitude: f64, longitude: f64) -> Result<()> {
        device_call!(self, "set location", setLocationWithLatitude: latitude, andLongitude: longitude)
    }

    /// Takes the simulated location away (`simctl location clear`).
    pub fn clear_location(&self) -> Result<()> {
        rt::require(&self.obj, sel!(clearSimulatedLocationWithError:))?;
        // SAFETY: the method exists (checked) and takes NSError**, returning BOOL.
        let done: std::result::Result<(), Retained<NSError>> = unsafe { msg_send![&*self.obj, clearSimulatedLocationWithError: _] };
        done.map_err(|e| rt::service_error("clear location", &e))
    }

    /// Grants or revokes a privacy permission (`all`, `photos`, `camera`, ...) for an app.
    pub fn set_privacy(&self, service: &str, bundle_id: &str, granted: bool) -> Result<()> {
        device_call!(self, "set privacy", setPrivacyAccessForService: &*rt::nsstring(service), bundleID: &*rt::nsstring(bundle_id), granted: granted)
    }

    /// Returns a privacy permission to not determined for an app (`simctl privacy reset`), so its
    /// next request prompts.
    pub fn reset_privacy(&self, service: &str, bundle_id: &str) -> Result<()> {
        device_call!(self, "reset privacy", resetPrivacyAccessForService: &*rt::nsstring(service), bundleID: &*rt::nsstring(bundle_id))
    }

    /// Posts a Darwin notification inside the device.
    pub fn post_notification(&self, name: &str) -> Result<()> {
        device_call!(self, "post notification", postDarwinNotification: &*rt::nsstring(name))
    }

    /// Triggers a simulated memory warning.
    pub fn memory_warning(&self) -> Result<()> {
        rt::require(&self.obj, sel!(simulateMemoryWarningWithError:))?;
        // SAFETY: the method exists (checked) and takes NSError**, returning BOOL.
        let done: std::result::Result<(), Retained<NSError>> = unsafe { msg_send![&*self.obj, simulateMemoryWarningWithError: _] };
        done.map_err(|e| rt::service_error("memory warning", &e))
    }

    /// The device's data directory on the host (its whole filesystem lives under it).
    pub fn data_path(&self) -> String {
        rt::string_prop(&self.obj, sel!(dataPath))
    }

    /// The host path of the device's OS runtime root (the `/` that in-device programs see).
    pub fn runtime_root(&self) -> Result<String> {
        let runtime = rt::object_prop(&self.obj, sel!(runtime))?;
        let root = rt::string_prop(&runtime, sel!(root));
        if root.is_empty() { Err(Error::Unusable("the device's runtime reports an empty root directory".into())) } else { Ok(root) }
    }

    /// Overrides status bar items. `None` leaves an item alone.
    pub fn override_status_bar(&self, o: &StatusBar) -> Result<()> {
        if let Some(time) = &o.time {
            device_call!(self, "status bar time", overrideStatusBarTimeString: &*rt::nsstring(time))?;
        }
        if let Some(net) = o.data_network {
            device_call!(self, "status bar network", overrideStatusBarDataNetworkType: net)?;
        }
        if let Some((mode, bars)) = o.wifi {
            device_call!(self, "status bar wifi", overrideStatusBarWiFiMode: mode, bars: bars)?;
        }
        if let Some((mode, bars)) = o.cellular {
            let operator = o.operator.clone().unwrap_or_default();
            device_call!(self, "status bar cellular", overrideStatusBarCellularMode: mode, operatorName: &*rt::nsstring(&operator), bars: bars)?;
        }
        if let Some((state, level)) = o.battery {
            device_call!(self, "status bar battery", overrideStatusBarBatteryState: state, batteryLevel: level, showNotCharging: false)?;
        }
        Ok(())
    }

    /// The status bar overrides in force; an item `None` isn't overridden. The service answers each
    /// as an object, nil when it has no override.
    pub fn status_bar(&self) -> Result<StatusBar> {
        rt::require(
            &self.obj,
            sel!(currentStatusBarOverridesForTimeString:dataNetworkType:wiFiMode:wiFiBars:cellularMode:operatorName:cellularBars:batteryState:batteryLevel:showNotCharging:error:),
        )?;
        let mut out: [*mut AnyObject; 10] = [ptr::null_mut(); 10];
        let [time, network, wifi, wifi_bars, cellular, operator, cellular_bars, battery, level, not_charging] = &mut out;
        // SAFETY: the method exists (checked) and takes ten `id *` out-parameters and an
        // NSError**, returning BOOL; each points at a slot of `out`, which outlives the call.
        let done: std::result::Result<(), Retained<NSError>> = unsafe {
            msg_send![
                &*self.obj,
                currentStatusBarOverridesForTimeString: &raw mut *time,
                dataNetworkType: &raw mut *network,
                wiFiMode: &raw mut *wifi,
                wiFiBars: &raw mut *wifi_bars,
                cellularMode: &raw mut *cellular,
                operatorName: &raw mut *operator,
                cellularBars: &raw mut *cellular_bars,
                batteryState: &raw mut *battery,
                batteryLevel: &raw mut *level,
                showNotCharging: &raw mut *not_charging,
                error: _
            ]
        };
        done.map_err(|e| rt::service_error("read status bar", &e))?;
        // SAFETY: each slot is nil or an autoreleased object the call stored; retained here.
        let objects = out.map(|o| unsafe { Retained::retain(o) });
        let text = |i: usize| objects[i].as_ref().and_then(|o| o.downcast_ref::<NSString>()).map(|s| s.to_string());
        let num = |i: usize| objects[i].as_ref().and_then(|o| o.downcast_ref::<NSNumber>()).map(|n| n.unsignedLongLongValue());
        let pair = |mode: usize, value: usize| num(mode).map(|m| (m, num(value).unwrap_or(0)));
        Ok(StatusBar {
            // Where clocks have 12 hours, the service keeps "9:41" with the space that comes before AM.
            time: text(0).map(|t| t.trim_end_matches('\u{202f}').to_owned()),
            data_network: num(1),
            wifi: pair(2, 3),
            cellular: pair(4, 6),
            operator: text(5),
            battery: pair(7, 8),
        })
    }

    /// Removes every status bar override.
    pub fn clear_status_bar(&self) -> Result<()> {
        device_call!(self, "clear status bar", clearStatusBarOverrides: u64::MAX)
    }

    /// Delivers a push notification payload (APNs JSON) to an app.
    pub fn push(&self, bundle_id: &str, json: &str) -> Result<()> {
        let payload = rt::json_object(json)?;
        device_call!(self, "push", sendPushNotificationForBundleID: &*rt::nsstring(bundle_id), jsonPayload: &*payload)
    }

    /// Deletes every keychain item.
    pub fn reset_keychain(&self) -> Result<()> {
        rt::require(&self.obj, sel!(resetKeychainWithError:))?;
        // SAFETY: the method exists (checked) and takes NSError**, returning BOOL.
        let done: std::result::Result<(), Retained<NSError>> = unsafe { msg_send![&*self.obj, resetKeychainWithError: _] };
        done.map_err(|e| rt::service_error("reset keychain", &e))
    }

    /// Sets the Dynamic Type size (0 = extra small … 6 = XXXL, 7… = accessibility sizes). The
    /// service counts from 1, 0 being no size (Xcode 27.2: `simctl ui content_size` agrees).
    pub fn set_content_size(&self, category: i64) -> Result<()> {
        device_call!(self, "content size", setContentSizeCategory: category as isize + 1)
    }

    /// The Dynamic Type size in force, as [`Device::set_content_size`] takes it; `None` when the
    /// device has none (it is off, or a kind without text sizes).
    pub fn content_size(&self) -> Result<Option<i64>> {
        rt::require(&self.obj, sel!(currentContentSizeCategory))?;
        // SAFETY: the method exists (checked), takes nothing and returns NSInteger.
        let category: isize = unsafe { msg_send![&*self.obj, currentContentSizeCategory] };
        Ok((category > 0).then(|| category as i64 - 1))
    }

    /// Whether Increase Contrast is on; `None` when the device can't say.
    pub fn increase_contrast(&self) -> Result<Option<bool>> {
        rt::require(&self.obj, sel!(currentIncreaseContrastMode))?;
        // SAFETY: the method exists (checked), takes nothing and returns NSInteger.
        let mode: isize = unsafe { msg_send![&*self.obj, currentIncreaseContrastMode] };
        Ok(match mode {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        })
    }

    /// Turns Increase Contrast on or off.
    pub fn set_increase_contrast(&self, on: bool) -> Result<()> {
        device_call!(self, "increase contrast", setIncreaseContrastEnabled: on)
    }

    /// Hides or shows the Dynamic Island.
    pub fn set_dynamic_island_suppressed(&self, on: bool) -> Result<()> {
        device_call!(self, "dynamic island", setDynamicIslandSuppressed: on)
    }

    /// Turns the display backlight on or off.
    pub fn set_backlight(&self, on: bool) -> Result<()> {
        device_call!(self, "backlight", setDisplayBacklightActive: on)
    }

    /// Sets the software keyboard language (e.g. `en_US`).
    pub fn set_keyboard_language(&self, language: &str) -> Result<()> {
        device_call!(self, "keyboard language", setKeyboardLanguage: &*rt::nsstring(language))
    }

    /// Connects or disconnects the hardware keyboard (when disconnected the software keyboard shows).
    pub fn set_hardware_keyboard(&self, on: bool) -> Result<()> {
        device_call!(self, "hardware keyboard", setHardwareKeyboardEnabled: on, keyboardType: 0u8)
    }

    /// Reads a Core Animation render-server debug option.
    pub fn ca_debug(&self, option: u32) -> bool {
        if !rt::responds(&self.obj, sel!(getCADebugOption:)) {
            return false;
        }
        // SAFETY: `getCADebugOption:` takes an unsigned int and returns BOOL (checked to exist).
        unsafe { msg_send![&*self.obj, getCADebugOption: option] }
    }

    /// Sets a Core Animation render-server debug option (see `sim_core::debug::CA_OPTIONS`).
    pub fn set_ca_debug(&self, option: u32, on: bool) -> Result<()> {
        rt::require(&self.obj, sel!(setCADebugOption:enabled:))?;
        // SAFETY: the method exists (checked) and takes (unsigned int, BOOL), returning void.
        let _: () = unsafe { msg_send![&*self.obj, setCADebugOption: option, enabled: on] };
        Ok(())
    }

    /// Sets a Darwin notification's state value inside the device.
    pub fn set_notification_state(&self, name: &str, state: u64) -> Result<()> {
        device_call!(self, "set notification state", darwinNotificationSetState: state, name: &*rt::nsstring(name))
    }

    /// Reads a Darwin notification's state value inside the device.
    pub fn notification_state(&self, name: &str) -> Result<u64> {
        rt::require(&self.obj, sel!(darwinNotificationGetState:name:error:))?;
        let mut state: u64 = 0;
        let state_ptr: *mut u64 = &mut state;
        // SAFETY: the method exists (checked) and takes (uint64_t *, NSString *, NSError **),
        // returning BOOL; `state` outlives the call.
        let done: std::result::Result<(), Retained<NSError>> =
            unsafe { msg_send![&*self.obj, darwinNotificationGetState: state_ptr, name: &*rt::nsstring(name), error: _] };
        done.map_err(|e| rt::service_error("get notification state", &e)).map(|()| state)
    }

    /// Spawns `path` inside the device with `args` (argv\[1..]) and `env`, wiring stdout/stderr to
    /// host file descriptors. Returns the pid. The child is not waited for: read its output pipe to EOF.
    pub fn spawn(&self, path: &str, args: &[String], env: &[(String, String)], stdout: Option<i32>, stderr: Option<i32>) -> Result<i32> {
        self.spawn_io(path, args, env, [None, stdout, stderr])
    }

    /// [`Device::spawn`] with the child's stdin, stdout and stderr each wired to a host file
    /// descriptor (or left unset).
    pub fn spawn_io(&self, path: &str, args: &[String], env: &[(String, String)], fds: [Option<i32>; 3]) -> Result<i32> {
        self.spawn_notify(path, args, env, fds, None)
    }

    /// [`Device::spawn_io`] that also sends the program's wait status to `done` when the service
    /// reports it terminated.
    pub fn spawn_notify(
        &self,
        path: &str,
        args: &[String],
        env: &[(String, String)],
        fds: [Option<i32>; 3],
        done: Option<std::sync::mpsc::Sender<i32>>,
    ) -> Result<i32> {
        let [stdin, stdout, stderr] = fds;
        rt::require(&self.obj, sel!(spawnWithPath:options:terminationHandler:error:))?;
        let options = rt::mutable_dictionary();
        let mut argv = vec![path.to_owned()];
        argv.extend_from_slice(args);
        rt::dict_set(&options, "arguments", &rt::string_array(&argv));
        rt::dict_set(&options, "environment", &rt::string_dictionary(env));
        if let Some(fd) = stdin {
            rt::dict_set(&options, "stdin", &rt::nsnumber(i64::from(fd)));
        }
        if let Some(fd) = stdout {
            rt::dict_set(&options, "stdout", &rt::nsnumber(i64::from(fd)));
        }
        if let Some(fd) = stderr {
            rt::dict_set(&options, "stderr", &rt::nsnumber(i64::from(fd)));
        }
        type Spawn = unsafe extern "C" fn(
            *const AnyObject,
            objc2::runtime::Sel,
            *const AnyObject,
            *const AnyObject,
            *const std::ffi::c_void,
            *mut *mut NSError,
        ) -> i32;
        let block = done.map(|tx| {
            let tx = std::sync::Mutex::new(tx);
            block2::RcBlock::with_encoding::<_, _, _, rt::IntBlock>(move |status: i32| {
                if let Ok(tx) = tx.lock() {
                    tx.send(status).ok();
                }
            })
        });
        let handler = block.as_ref().map_or(ptr::null(), |b| (&**b as *const block2::Block<dyn Fn(i32)>).cast());
        // SAFETY: `objc_msgSend` is called through the method's signature
        // (NSString, NSDictionary, block, NSError**) -> int; the termination block, when given, is
        // an `int` block that `block` keeps alive past the call (the service copies it), else nil.
        let send: Spawn = unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as unsafe extern "C-unwind" fn()) };
        let mut error: *mut NSError = ptr::null_mut();
        let path = rt::nsstring(path);
        // SAFETY: all object arguments are live; `error` is a valid out-pointer.
        let pid = unsafe {
            send(
                &*self.obj,
                sel!(spawnWithPath:options:terminationHandler:error:),
                (&*path as &NSString as *const NSString).cast(),
                &*options,
                handler,
                &mut error,
            )
        };
        if pid > 0 { Ok(pid) } else { Err(rt::raw_error("spawn", error)) }
    }

    /// Runs `path` inside the device and collects its output. Resolves bare names against the
    /// runtime's `/usr/bin`, `/bin` and `/usr/sbin`.
    pub fn exec(&self, path: &str, args: &[String], env: &[(String, String)]) -> Result<ExecOutput> {
        self.exec_with(path, args, env, None)
    }

    /// [`Device::exec`], bounded: a program still running after `timeout` is killed and the call
    /// is an error (a wedged device's program can hang forever).
    pub fn exec_within(&self, path: &str, args: &[String], env: &[(String, String)], timeout: std::time::Duration) -> Result<ExecOutput> {
        self.exec_with(path, args, env, Some(timeout))
    }

    fn exec_with(&self, path: &str, args: &[String], env: &[(String, String)], timeout: Option<std::time::Duration>) -> Result<ExecOutput> {
        self.exec_start(path, args, env)?.wait(timeout)
    }

    /// Starts `path` inside the device, resolved as [`Device::exec`] does, without waiting for
    /// it: [`Running::wait`] collects its output. Several started before any is waited for run
    /// at once (each spawn returns as soon as the device's launchd has started the program).
    pub fn exec_start(&self, path: &str, args: &[String], env: &[(String, String)]) -> Result<Running> {
        use std::os::fd::AsRawFd;
        let candidates = self.program(path)?;
        let (out_r, out_w) = std::io::pipe().map_err(|e| Error::Invalid(format!("pipe: {e}")))?;
        let (err_r, err_w) = std::io::pipe().map_err(|e| Error::Invalid(format!("pipe: {e}")))?;
        let (status_tx, status) = std::sync::mpsc::channel();
        let mut result = Err(Error::NotFound(path.to_owned()));
        for candidate in &candidates {
            result =
                self.spawn_notify(candidate, args, env, [None, Some(out_w.as_raw_fd()), Some(err_w.as_raw_fd())], Some(status_tx.clone()));
            if result.is_ok() {
                break;
            }
        }
        drop((out_w, err_w));
        Ok(Running { pid: result?, path: path.to_owned(), out: out_r, err: err_r, status })
    }

    /// Starts `path` inside the device, resolved as [`Device::exec`] does, and returns its pid and
    /// the read end of its stdout (its stderr isn't kept). The program runs until it exits or is
    /// signaled; the reader sees EOF then.
    pub fn exec_stream(&self, path: &str, args: &[String], env: &[(String, String)]) -> Result<(i32, std::io::PipeReader)> {
        use std::os::fd::AsRawFd;
        let candidates = self.program(path)?;
        let (out_r, out_w) = std::io::pipe().map_err(|e| Error::Invalid(format!("pipe: {e}")))?;
        let mut result = Err(Error::NotFound(path.to_owned()));
        for candidate in &candidates {
            result = self.spawn(candidate, args, env, Some(out_w.as_raw_fd()), None);
            if result.is_ok() {
                break;
            }
        }
        drop(out_w);
        Ok((result?, out_r))
    }

    /// [`Device::exec_stream`] with a pipe to the program's stdin too: its pid, the write end of
    /// its stdin (it sees EOF once that is dropped) and the read end of its stdout.
    pub fn exec_piped(
        &self,
        path: &str,
        args: &[String],
        env: &[(String, String)],
    ) -> Result<(i32, std::io::PipeWriter, std::io::PipeReader)> {
        use std::os::fd::AsRawFd;
        let candidates = self.program(path)?;
        let (in_r, in_w) = std::io::pipe().map_err(|e| Error::Invalid(format!("pipe: {e}")))?;
        let (out_r, out_w) = std::io::pipe().map_err(|e| Error::Invalid(format!("pipe: {e}")))?;
        let mut result = Err(Error::NotFound(path.to_owned()));
        for candidate in &candidates {
            result = self.spawn_io(candidate, args, env, [Some(in_r.as_raw_fd()), Some(out_w.as_raw_fd()), None]);
            if result.is_ok() {
                break;
            }
        }
        drop((in_r, out_w));
        Ok((result?, in_w, out_r))
    }

    /// The host paths `path` may run from, best first: under the runtime root (bare names resolve
    /// against the runtime's `/usr/bin`, `/bin`, `/usr/sbin`, `/sbin` and `/usr/libexec`), or a
    /// simulator binary built on the host from its own path.
    fn program(&self, path: &str) -> Result<Vec<String>> {
        // Spawned programs resolve paths on the host: prefix the runtime root, as the device sees it.
        let root = self.runtime_root()?;
        let inside: Vec<String> = if path.starts_with('/') {
            vec![path.to_owned()]
        } else {
            ["/usr/bin", "/bin", "/usr/sbin", "/sbin", "/usr/libexec"].iter().map(|d| format!("{d}/{path}")).collect()
        };
        let mut candidates: Vec<String> =
            inside.iter().map(|p| format!("{root}{p}")).filter(|p| std::path::Path::new(p).exists()).collect();
        // A simulator binary built on the host (e.g. a test tool) runs from its host path; the
        // host's own system programs don't (they fail in dyld and leave a host crash report, #4195).
        if candidates.is_empty() && sim_core::device_proc::host_program_allowed(path) && std::path::Path::new(path).is_file() {
            candidates.push(path.to_owned());
        }
        if candidates.is_empty() {
            return Err(Error::Invalid(format!("no such program in the device runtime: {path}")));
        }
        Ok(candidates)
    }

    /// Launches an app with launch arguments and environment variables. Returns its pid.
    /// `restart`: a running instance is terminated first and the app cold-starts; otherwise
    /// the service's `terminate_running_process` is false and a running app is left as it is.
    pub fn launch_with(&self, bundle_id: &str, args: &[String], env: &[(String, String)], restart: bool) -> Result<i32> {
        rt::require(&self.obj, sel!(launchApplicationWithID:options:error:))?;
        let options = rt::mutable_dictionary();
        rt::dict_set(&options, "arguments", &rt::string_array(args));
        rt::dict_set(&options, "environment", &rt::string_dictionary(env));
        rt::dict_set(&options, "terminate_running_process", &rt::nsbool(restart));
        let mut error: *mut NSError = ptr::null_mut();
        // SAFETY: the method exists (checked) and takes (NSString, NSDictionary, NSError**), returning int.
        let pid: i32 =
            unsafe { msg_send![&*self.obj, launchApplicationWithID: &*rt::nsstring(bundle_id), options: &*options, error: &mut error] };
        if pid > 0 { Ok(pid) } else { Err(launch_error(bundle_id, error)) }
    }

    /// The frontmost application's accessibility tree, in points and the device's own order
    /// (#671), read through the host's accessibility translator with no agent in the device.
    /// The first read in a process takes about 3 s (the framework and the device's accessibility
    /// service load); later ones about 10 ms. The device must be booted;
    /// [`Error::Unavailable`] when the host lacks the translator.
    pub fn accessibility_tree(&self) -> Result<sim_core::a11y::ax::AxElement> {
        crate::ax::read_tree(&self.obj, &self.udid(), 0)
    }

    /// The device's main display. The device must be booted.
    pub fn display(&self) -> Result<Display> {
        Display::main(&self.obj, self.main_screen())
    }

    /// The device's built-in displays: the main one and, on a device with two built-in screens
    /// (the iPhone Duo), the other (inner) one. The device must be booted.
    pub fn builtin_displays(&self) -> Result<(Display, Option<Display>)> {
        Display::builtins(&self.obj, self.main_screen())
    }

    /// The device type's main screen in pixels, when the service says.
    fn main_screen(&self) -> Option<(u32, u32)> {
        let ty = rt::optional_prop(&self.obj, sel!(deviceType))?;
        let info = device_type_info(&ty);
        let (w, h) = (info.screen_width.round(), info.screen_height.round());
        (w >= 1.0 && h >= 1.0).then_some((w as u32, h as u32))
    }

    /// [`Device::display`] and [`Device::external_display`], if there is one, for the price of one of
    /// them. The device must be booted.
    pub fn main_and_external_displays(&self) -> Result<(Display, Option<Display>)> {
        Display::main_and_external(&self.obj, self.main_screen())
    }

    /// The external display (an iPhone's CarPlay screen once attached), not the main one.
    pub fn external_display(&self) -> Result<Display> {
        Display::external(&self.obj)
    }

    /// The external screen's state and sizes (#6423).
    pub fn external_screen(&self) -> Result<crate::ExternalScreen> {
        crate::external::read(&self.obj, &self.info().runtime_id)
    }

    /// Turns the external screen on as a plain display, at a size or the default one (`Some(None)`), or off (`None`).
    pub fn set_external(&self, want: Option<Option<sim_core::external_display::Mode>>) -> Result<crate::ExternalScreen> {
        crate::external::set(&self.obj, &self.info().runtime_id, want)
    }

    /// Whether CoreSimulator has the calls [`Device::set_external`] needs.
    pub fn offers_external(&self) -> Result<()> {
        crate::external::available(&self.obj)
    }

    /// A HID input session. The device must be booted. Buttons and form-factor inputs follow the
    /// device's form factor (the Siri Remote on Apple TV, the crown on Apple Watch).
    pub fn hid(&self) -> Result<Hid> {
        // The scale turns the pointer's pixels into the points it moves in; 0 where unknown.
        let scale = self.device_type().map_or(0.0, |t| t.screen_scale);
        let info = self.info();
        Hid::connect(&self.obj, self.kit, info.form_factor, info.runtime_id, scale)
    }

    /// Attaches (or detaches) the CarPlay display to this iPhone and creates (or removes) the
    /// CarPlay HID service its touches go to, as the runtime's [`sim_core::carplay::plan`] says;
    /// returns that plan. An iOS 27 runtime's CarPlayApp also needs its shim, which the caller
    /// injects (`sim-api`).
    pub fn set_carplay(&self, on: bool) -> Result<sim_core::carplay::Plan> {
        let plan = sim_core::carplay::device_plan(&self.info()).map_err(Error::Invalid)?;
        let hid = self.hid()?;
        if on {
            crate::carplay::set_display(&self.obj, &self.data_path(), Some(plan))?;
            hid.carplay_service(true)?;
        } else {
            // The service may already be gone (a reboot removes it); detaching goes on regardless.
            let removed = hid.carplay_service(false);
            crate::carplay::set_display(&self.obj, &self.data_path(), None)?;
            removed?;
        }
        Ok(plan)
    }

    /// A send right to the Mach service `name` in the device's launchd_sim namespace
    /// (`-[SimDevice lookup:error:]`): a name the device's own processes registered or checked in,
    /// which the host's bootstrap can't see. The caller owns the right (release it, or hand it to
    /// [`crate::SurfaceOutbox::from_send_right`]).
    pub fn look_up_port(&self, name: &str) -> Result<u32> {
        let sel = sel!(lookup:error:);
        rt::require(&self.obj, sel)?;
        let mut error: *mut NSError = std::ptr::null_mut();
        // SAFETY: `lookup:error:` takes (NSString, NSError**) and returns a mach_port_t (0 on failure).
        let port: u32 = unsafe { msg_send![&*self.obj, lookup: &*rt::nsstring(name), error: &mut error] };
        if port == 0 {
            return Err(rt::raw_error("look up a device service", error));
        }
        Ok(port)
    }

    /// The device's orientation as backboardd holds it: whatever last rotated it (simee, another
    /// simee process, Simulator.app), read from the `com.apple.backboardd.orientation` Darwin
    /// notification state in the device. One call to the service, no process in the device.
    /// None while the device lies face up or down.
    pub fn orientation(&self) -> Result<Option<Orientation>> {
        let sel = sel!(darwinNotificationGetState:name:error:);
        rt::require(&self.obj, sel)?;
        let name = rt::nsstring("com.apple.backboardd.orientation");
        let mut state: u64 = 0;
        let mut error: *mut NSError = std::ptr::null_mut();
        // SAFETY: the device responds to the selector (checked above), which takes
        // (unsigned long long *, NSString *, NSError **) and returns BOOL; `state` and `error`
        // outlive the call.
        let ok: bool = unsafe { msg_send![&*self.obj, darwinNotificationGetState: &mut state, name: &*name, error: &mut error] };
        if !ok {
            return Err(rt::raw_error("read the orientation", error));
        }
        Ok(Orientation::from_backboard(state))
    }

    /// Rotates the device's interface to `orientation`: a GSEvent to SpringBoard's
    /// PurpleWorkspacePort, what Simulator.app's Rotate Left/Right send.
    pub fn set_orientation(&self, orientation: Orientation) -> Result<()> {
        use sim_core::form_factor::FormFactor;
        let info = self.info();
        // Only SpringBoard takes the message; elsewhere (Apple TV's PineBoard) it's silently dropped.
        if !matches!(info.form_factor, Some(FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable) | None) {
            return Err(Error::Invalid(format!("only an iPhone or iPad rotates; {} is {}", info.name, info.label())));
        }
        let port = self.look_up_port("PurpleWorkspacePort")?;
        let mut message = orientation.purple_message(port);
        // SAFETY: `message` is a complete 108-byte mach message (header included) in a 112-byte
        // buffer; a send-only call with a timeout doesn't touch receive arguments.
        let kr = unsafe { mach_msg(message.as_mut_ptr().cast(), MACH_SEND_MSG | MACH_SEND_TIMEOUT, 108, 0, 0, 2000, 0) };
        // SAFETY: the lookup gave this task a send right to `port`; release it.
        unsafe { mach_port_deallocate(mach_task_self_, port) };
        if kr != 0 {
            return Err(Error::Service { op: "rotate", message: format!("mach_msg to PurpleWorkspacePort failed ({kr:#x})") });
        }
        Ok(())
    }
}
