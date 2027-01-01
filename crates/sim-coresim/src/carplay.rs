//! CarPlay: an iPhone simulator's external (TVOut) screen as the car display, attached the way
//! Simulator.app's I/O > External Displays > CarPlay does it, without its UI.
//!
//! 1. Write the StarkConfig (`extended_display.plist`) into the device's data directory, and turn
//!    CarPlay on with `-[SimDevice enableCarPlay:error:]` (it starts CarPlayApp).
//! 2. Find the TVOut screen through the framebuffer server's screen adapter (the I/O port whose
//!    descriptor enumerates screens) and, if it's already on as a plain display, turn it off first:
//!    otherwise the guest keeps it as an AirPlay display.
//! 3. Set its mode at the plan's size ([`carplay::plan`]: 800×480, or TVOut's 720×480 on iOS 27)
//!    with CarPlay properties, which powers it on; the guest re-reads the StarkConfig and makes it
//!    the car display.
//!
//! iOS 27's CarPlayApp also needs a shim injected (an Apple bug, #831); `sim-api` does that.
//!
//! The screen objects are remote proxies, so every message goes through `objc_msgSend` with its
//! real signature, after a `respondsToSelector:` check.

use std::ffi::CStr;
use std::sync::mpsc;
use std::time::Duration;

use block2::{Block, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::sel;
use objc2_foundation::NSError;
use sim_core::carplay;

use crate::error::{Error, Result};
use crate::rt::{self, CGSize, Obj};

/// The screen type CarPlay uses: TVOut (not the wireless screen, 3).
const SCREEN_TYPE_TVOUT: u64 = 1;
/// How long CarPlayApp gets to start after `enableCarPlay:` before the screen's mode is set (#831;
/// AutoMobile's carplay-power waits the same).
const ENABLE_SETTLE: Duration = Duration::from_secs(3);
/// How long a completion handler gets to answer.
const WAIT: Duration = Duration::from_secs(20);
/// How long the list of screens gets to come, each time it is looked up. Just after a recording of the external screen
/// ends, an adapter now and then never answers, asked again or not, while the one a new lookup finds does (#6423).
const ENUMERATE_TRIES: [Duration; 3] = [Duration::from_secs(2), Duration::from_secs(5), Duration::from_secs(13)];
/// How long the screen stays off before CarPlay reconnects (less and iOS 26.5 may keep the old
/// display and never render CarPlay).
const RECONNECT_DELAY: Duration = Duration::from_secs(1);
/// How long the guest gets to add the car display after the mode's completion handler answers,
/// before the caller creates the CarPlay HID service (#1024). The service reads its display from
/// backboardd's display list (the second `CADisplay`) once, as it attaches: created first (the
/// handler answers ~10 ms before backboardd adds `PurpleTVOut`), it has no display, and backboardd
/// sends its touches to the main screen, which ignores them as from an unsupported service.
const DISPLAY_SETTLE: Duration = Duration::from_secs(1);

type ErrorBlock = Block<dyn Fn(*mut NSError)>;

/// A completion handler that reports its error (or `None`) on `tx`.
fn error_block(tx: mpsc::Sender<Option<String>>) -> RcBlock<dyn Fn(*mut NSError)> {
    RcBlock::with_encoding::<_, _, _, rt::ErrorBlock>(move |error: *mut NSError| {
        // SAFETY: the service passes nil or a valid NSError for the duration of the call.
        let message = unsafe { error.as_ref() }.map(|e| e.localizedDescription().to_string());
        let _ = tx.send(message);
    })
}

fn wait(rx: &mpsc::Receiver<Option<String>>, op: &'static str) -> Result<()> {
    match rx.recv_timeout(WAIT) {
        Ok(None) => Ok(()),
        Ok(Some(message)) => Err(Error::Service { op, message }),
        Err(_) => Err(Error::Service { op, message: format!("no answer within {}s", WAIT.as_secs()) }),
    }
}

/// The TVOut screen: its `SimScreen` proxy, and whether it is on and already a CarPlay screen.
pub(crate) struct Screen {
    pub(crate) obj: Obj,
    pub(crate) powered: bool,
    pub(crate) carplay: bool,
}

/// The screens of `adapter`; `None` when it doesn't answer within `patience`.
fn screens_of(adapter: &AnyObject, patience: Duration) -> Result<Option<Vec<Obj>>> {
    let enumerate = sel!(enumerateScreensWithCompletionQueue:completionHandler:);
    let (tx, rx) = mpsc::channel::<std::result::Result<Vec<usize>, String>>();
    let block = RcBlock::with_encoding::<_, _, _, rt::ObjErrorBlock>(move |screens: *mut AnyObject, error: *mut NSError| {
        // SAFETY: the service passes nil or valid objects for the duration of the call.
        let result = match unsafe { error.as_ref() } {
            Some(e) => Err(e.localizedDescription().to_string()),
            // Each screen is retained here and handed over as an address: `Retained` isn't `Send`.
            // SAFETY: as above; `screens` is nil or an NSArray.
            None => Ok(unsafe { screens.as_ref() }
                .map(|a| rt::array_items(a).into_iter().map(|s| Retained::into_raw(s) as usize).collect())
                .unwrap_or_default()),
        };
        let _ = tx.send(result);
    });
    type EnumerateFn = unsafe extern "C" fn(*const AnyObject, Sel, *const AnyObject, *const Block<dyn Fn(*mut AnyObject, *mut NSError)>);
    // SAFETY: the method's signature is (dispatch_queue_t, void (^)(NSArray *, NSError *)).
    let send: EnumerateFn = unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as unsafe extern "C-unwind" fn()) };
    // SAFETY: `adapter` responds to the selector (callers check); the block outlives the call and
    // the service copies it.
    unsafe { send(adapter, enumerate, rt::global_queue(), &*block) };
    let raw = match rx.recv_timeout(patience) {
        Ok(Ok(raw)) => raw,
        Ok(Err(message)) => return Err(Error::Service { op: "enumerate screens", message }),
        Err(_) => return Ok(None),
    };
    // SAFETY: each address is a +1 reference created by `Retained::into_raw` above.
    Ok(Some(raw.into_iter().filter_map(|p| unsafe { Retained::from_raw(p as *mut AnyObject) }).collect()))
}

pub(crate) fn tvout(device: &AnyObject) -> Result<Screen> {
    for patience in ENUMERATE_TRIES {
        if let Some(screen) = tvout_within(device, patience)? {
            return Ok(screen);
        }
    }
    Err(Error::Service { op: "enumerate screens", message: "no answer".into() })
}

/// [`tvout`] by a lookup of its own; `None` when an adapter doesn't answer within `patience`.
fn tvout_within(device: &AnyObject, patience: Duration) -> Result<Option<Screen>> {
    let io = rt::object_prop(device, sel!(io))?;
    if rt::responds(&io, sel!(updateIOPorts)) {
        // SAFETY: `updateIOPorts` takes no arguments and returns void (checked to exist).
        unsafe { objc2::msg_send![&*io, updateIOPorts] }
    }
    let ports = rt::object_prop(&io, sel!(ioPorts))?;
    let enumerate = sel!(enumerateScreensWithCompletionQueue:completionHandler:);
    let adapters: Vec<Obj> = rt::array_items(&ports)
        .iter()
        .filter_map(|p| rt::object_prop(p, sel!(descriptor)).ok())
        .filter(|d| rt::responds(d, enumerate))
        .collect();
    if adapters.is_empty() {
        return Err(Error::Unavailable("screen adapter (enumerateScreensWithCompletionQueue:completionHandler:)".into()));
    }
    for adapter in adapters {
        let Some(screens) = screens_of(&adapter, patience)? else { return Ok(None) };
        for screen in screens {
            let Ok(props) = rt::object_prop(&screen, sel!(screenProperties)) else { continue };
            // SAFETY: `screenType` returns an unsigned 64-bit integer.
            let ty: Option<u64> = unsafe { rt::send_scalar(&props, sel!(screenType)) };
            if ty != Some(SCREEN_TYPE_TVOUT) {
                continue;
            }
            // SAFETY: `powerState` returns a 32-bit integer (1 = on).
            let power: Option<i32> = unsafe { rt::send_scalar(&props, sel!(powerState)) };
            let carplay = rt::optional_prop(&props, sel!(carPlayProperties)).is_some();
            return Ok(Some(Screen { obj: screen, powered: power == Some(1), carplay }));
        }
    }
    Err(Error::NoDisplay("the device has no external (TVOut) screen: an iPhone or iPad has one, and CarPlay needs an iPhone".into()))
}

pub(crate) fn set_power(screen: &AnyObject, on: bool) -> Result<()> {
    let sel = sel!(setPowerState:completionQueue:completionHandler:);
    rt::require(screen, sel)?;
    let (tx, rx) = mpsc::channel();
    let block = error_block(tx);
    type PowerFn = unsafe extern "C" fn(*const AnyObject, Sel, i32, *const AnyObject, *const ErrorBlock);
    // SAFETY: the method's signature is (int, dispatch_queue_t, void (^)(NSError *)).
    let send: PowerFn = unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as unsafe extern "C-unwind" fn()) };
    // SAFETY: `screen` responds (checked); the block outlives the call and the service copies it.
    unsafe { send(screen, sel, i32::from(on), rt::global_queue(), &*block) };
    wait(&rx, "set the external screen's power")
}

/// The NSString behind one of CoreSimDeviceIO's exported CarPlay property keys.
fn property_key(name: &CStr) -> Result<Obj> {
    rt::string_symbol(name)
}

fn set_carplay_mode(screen: &AnyObject, plan: carplay::Plan) -> Result<()> {
    let props = rt::object_prop(screen, sel!(screenProperties))?;
    let mode = match rt::optional_prop(&props, sel!(currentMode)) {
        Some(mode) => mode,
        None => rt::optional_prop(&props, sel!(supportedScreenModes))
            .and_then(|modes| rt::array_items(&modes).into_iter().next())
            .ok_or_else(|| Error::NoDisplay("the external screen advertises no mode".into()))?,
    };
    let properties = rt::mutable_dictionary();
    for key in [c"SimCarPlayPropertyKeyStark", c"SimCarPlayPropertyKeyHasTouchScreen"] {
        let key = property_key(key)?;
        // SAFETY: `setObject:forKey:` takes a non-nil object and a copyable key (NSString).
        let _: () = unsafe { objc2::msg_send![&*properties, setObject: &*rt::nsbool(true), forKey: &*key] };
    }
    set_mode(screen, &mode, (plan.width, plan.height), Some(&properties))
}

/// Sets the screen's mode at `size`: the car's with CarPlay properties, a plain display's with none.
pub(crate) fn set_mode(screen: &AnyObject, mode: &AnyObject, size: (u32, u32), properties: Option<&AnyObject>) -> Result<()> {
    let sel = sel!(setCurrentMode:pixelSize:carPlayProperties:completionQueue:completionHandler:);
    rt::require(screen, sel)?;
    let (tx, rx) = mpsc::channel();
    let block = error_block(tx);
    type ModeFn =
        unsafe extern "C" fn(*const AnyObject, Sel, *const AnyObject, CGSize, *const AnyObject, *const AnyObject, *const ErrorBlock);
    // SAFETY: the method's signature is (SimScreenMode, CGSize, NSDictionary, dispatch_queue_t,
    // void (^)(NSError *)).
    let send: ModeFn = unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as unsafe extern "C-unwind" fn()) };
    let size = CGSize { width: f64::from(size.0), height: f64::from(size.1) };
    let properties = properties.map_or(std::ptr::null(), std::ptr::from_ref);
    // SAFETY: `screen` responds (checked); every object argument is live for the call and the
    // block is copied by the service.
    unsafe { send(screen, sel, mode, size, properties, rt::global_queue(), &*block) };
    wait(&rx, "set the external screen's mode")
}

fn write_config(data_path: &str, plan: Option<carplay::Plan>) -> Result<()> {
    let path = std::path::Path::new(data_path).join(carplay::CONFIG_PATH);
    let io = |e: std::io::Error| Error::Service { op: "write the CarPlay configuration", message: format!("{}: {e}", path.display()) };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    std::fs::write(&path, carplay::config_plist(plan.map(|p| (p.width, p.height)))).map_err(io)
}

/// `-[SimDevice enableCarPlay:error:]`: CoreSimulator's own CarPlay switch for a booted device. It
/// starts CarPlayApp; without it the car display is tagged but stays black (#831). A shut-down
/// device refuses it ("Unable to lookup in current state: Shutdown"). The device counts the
/// switches instead of keeping a state, so it is driven through [`carplay::set_session`]: `off`
/// with CarPlay already off is a no-op, and a count an earlier `off` left below zero recovers.
fn enable_carplay(device: &AnyObject, on: bool) -> Result<()> {
    let sel = sel!(enableCarPlay:error:);
    rt::require(device, sel)?;
    let op = if on { "enable CarPlay" } else { "disable CarPlay" };
    carplay::set_session(on, |to| {
        let mut error: *mut NSError = std::ptr::null_mut();
        // SAFETY: the device responds to the selector (checked above), which takes (BOOL, NSError **)
        // and returns BOOL; `error` outlives the call.
        let ok: bool = unsafe { objc2::msg_send![device, enableCarPlay: to, error: &mut error] };
        if ok {
            return Ok(());
        }
        match rt::raw_error(op, error) {
            Error::Service { message, .. } => Err(message),
            other => Err(other.to_string()),
        }
    })
    .map_err(|message| Error::Service { op, message })
}

/// Attaches (or detaches) the car display. The HID service for its touches is the caller's
/// ([`crate::Hid::carplay_service`]), created after this (which returns once the guest has the
/// display) and removed before detaching. `plan` is `None` to detach.
pub(crate) fn set_display(device: &AnyObject, data_path: &str, plan: Option<carplay::Plan>) -> Result<()> {
    let Some(plan) = plan else {
        return detach(device, data_path);
    };
    write_config(data_path, Some(plan))?;
    let attached = (|| {
        enable(device, true)?;
        std::thread::sleep(ENABLE_SETTLE);
        let screen = tvout(device)?;
        if screen.powered && !screen.carplay {
            set_power(&screen.obj, false)?;
            std::thread::sleep(RECONNECT_DELAY);
        }
        set_carplay_mode(&screen.obj, plan)?;
        std::thread::sleep(DISPLAY_SETTLE);
        Ok(())
    })();
    if attached.is_err() {
        // Undo what attach changed: the configuration survives a reboot, so a half attach
        // would leave CarPlay set up.
        let _ = detach(device, data_path);
    }
    attached
}

/// Every detach step runs, even after one fails (the configuration file outlives a reboot, so it
/// must always be cleared); the first error is returned.
fn detach(device: &AnyObject, data_path: &str) -> Result<()> {
    let power = tvout(device).and_then(|screen| set_power(&screen.obj, false));
    let enabled = enable(device, false);
    let config = write_config(data_path, None);
    power.and(enabled).and(config)
}

/// `enable_carplay`, except that a host whose CoreSimulator lacks the selector attaches as it did
/// before #831 (tagged, but black) instead of failing.
fn enable(device: &AnyObject, on: bool) -> Result<()> {
    match enable_carplay(device, on) {
        Err(Error::Unavailable(_)) => Ok(()),
        other => other,
    }
}
