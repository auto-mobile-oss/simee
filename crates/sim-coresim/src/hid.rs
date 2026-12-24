//! HID input: touches, hardware buttons, keyboard keys, and each form factor's own inputs (the
//! Siri Remote and its touch surface, the Digital Crown, watch gestures, the CarPlay screen, the
//! iPad's pointer and Apple Pencil). Once the device's input switched to `dtuhidd`, touches and
//! keys go through it instead ([`Hid::use_dtuhidd`], #2741).

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

use block2::{Block, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{Message as _, msg_send, sel};
use objc2_foundation::NSError;
use sim_core::form_factor::FormFactor;
use sim_core::geometry::Point;
use sim_core::gesture::{Phase, ScreenEdge};
use sim_core::hid::{Button, Direction, WatchGesture, crown_steps};
use sim_core::indigo::{self, PointerButton};
use sim_core::scroll::WheelPhase;
use sim_core::vision::{self, Hand, Pose, Ray};

use crate::dtuhid;
use crate::error::{Error, Result};
use crate::rt::{self, CGPoint, Library, Obj};

/// The service's raw direction value for keys.
fn raw(direction: Direction) -> u32 {
    match direction {
        Direction::Down => 1,
        Direction::Up => 2,
    }
}

/// Opaque HID message allocated by the message builders and freed by the client after sending.
type Message = *mut c_void;

type MouseFn = unsafe extern "C" fn(*const CGPoint, *const CGPoint, u32, u64, u64, f64, f64) -> Message;
type ButtonFn = unsafe extern "C" fn(u32, u32, u32) -> Message;
type KeyboardFn = unsafe extern "C" fn(u32, u32) -> Message;
type CrownFn = unsafe extern "C" fn(f64) -> Message;
type GestureFn = unsafe extern "C" fn(u32) -> Message;
type TrackpadFn = unsafe extern "C" fn(CGPoint, u32) -> Message;
type CreateCarPlayFn = unsafe extern "C" fn(bool) -> Message;
type RemoveCarPlayFn = unsafe extern "C" fn() -> Message;
type ServiceFn = unsafe extern "C" fn() -> Message;
type ScrollFromEventFn = unsafe extern "C" fn(*mut c_void, u32) -> Message;
type SendFn = unsafe extern "C" fn(*const AnyObject, Sel, Message, bool, *const AnyObject, *const Block<dyn Fn(*mut NSError)>);

/// Touch digitizer target.
const TARGET_TOUCH: u32 = 0x32;
/// The CarPlay screen's digitizer (Simulator.app's target for TVOut screens). Never compute a
/// per-screen target for it: those abort backboardd.
const TARGET_CARPLAY: u32 = 1;
/// The Siri Remote's touch surface.
const TARGET_REMOTE_TOUCH: u32 = 0x16;

/// The touch-surface message's layout (Xcode 26.6 and 27.x), checked before any field is patched:
/// its builder makes a "moved" contact, and a swipe needs began and ended ones too.
mod trackpad {
    pub const SIZE: usize = 0x160;
    pub const EVENT_SIZE_OFFSET: usize = 0x18;
    pub const EVENT_SIZE: u32 = 0xa0;
    pub const EVENT_COUNT_OFFSET: usize = 0x1c;
    pub const EVENT_COUNT: u8 = 2;
    /// The first and second event's masks; the builder sets both to "position".
    pub const MASKS: [usize; 2] = [0x38, 0xd8];
    pub const POSITION_MASK: u32 = 4;
    /// Both events' touch flags; the builder sets each to 1.
    pub const TOUCH_FLAGS: [usize; 4] = [0x64, 0x68, 0x104, 0x108];
    pub const BEGAN_MASKS: [u32; 2] = [0x23, 3];
    pub const ENDED_MASKS: [u32; 2] = [0x21, 1];
}

unsafe extern "C" {
    fn malloc_size(ptr: *const c_void) -> usize;
    #[link_name = "malloc"]
    fn libc_malloc(size: usize) -> *mut c_void;
    #[link_name = "free"]
    fn libc_free(ptr: *mut c_void);
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn mach_absolute_time() -> u64;
}

/// `CLOCK_UPTIME_RAW`: the clock SimulatorKit stamps its messages with, in nanoseconds.
const CLOCK_UPTIME_RAW: u32 = 8;

/// HID sends the client has yet to finish, counted once a process asks ([`track_sends`]).
struct Pending {
    on: AtomicBool,
    /// (sent, finished).
    counts: Mutex<(u64, u64)>,
    finished: Condvar,
}

impl Pending {
    const fn new() -> Self {
        Self { on: AtomicBool::new(false), counts: Mutex::new((0, 0)), finished: Condvar::new() }
    }

    fn sent(&self) {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner).0 += 1;
    }

    fn finish(&self) {
        self.counts.lock().unwrap_or_else(PoisonError::into_inner).1 += 1;
        self.finished.notify_all();
    }

    /// Waits up to `timeout` for every send made so far to finish; whether they all did.
    fn wait(&self, timeout: Duration) -> bool {
        let counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        let sent = counts.0;
        let (counts, _) = self.finished.wait_timeout_while(counts, timeout, |c| c.1 < sent).unwrap_or_else(PoisonError::into_inner);
        counts.1 >= sent
    }
}

static PENDING: Pending = Pending::new();

/// From now on, every HID send in this process carries a completion handler, so [`wait_sent`]
/// can tell when the last message has left. For a process that exits right after its input (an
/// in-process CLI command); a long-lived server never calls it and sends without one.
pub fn track_sends() {
    PENDING.on.store(true, Ordering::Relaxed);
}

/// Waits up to `timeout` for every HID send made since [`track_sends`] to finish: true when they
/// all did (at once when there are none).
pub fn wait_sent(timeout: Duration) -> bool {
    PENDING.wait(timeout)
}

/// A HID session with one booted device.
pub struct Hid {
    client: Obj,
    kit: Library,
    form_factor: Option<FormFactor>,
    /// The device's runtime identifier (`com.apple.CoreSimulator.SimRuntime.xrOS-27-2`).
    runtime_id: String,
    /// The main screen's pixels per point (2 on an iPad): pointer motion is in points.
    scale: f64,
    mouse: MouseFn,
    button: ButtonFn,
    keyboard: KeyboardFn,
    /// The pointer (mouse) service's target, once this session has created it.
    pointer: Cell<Option<u32>>,
    /// The device, for the `dtuhidd` connection.
    device: Obj,
    /// The connection to the device's `dtuhidd` digitizer service, made on first use.
    dtuhidd: RefCell<Option<dtuhid::Connection>>,
    /// Whether the device's input switched to `dtuhidd` ([`Hid::use_dtuhidd`]).
    via_dtuhidd: Cell<bool>,
    /// Why the last input was refused under the switch ([`Hid::take_refusal`]).
    refusal: RefCell<Option<Refusal>>,
}

/// Why an input was refused while the device's input is switched to `dtuhidd`: the caller turns it
/// into `sim_core::dtuhidd::blocked`, which says how to repair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// `dtuhidd` has no message for the input, and the legacy way would drop it
    /// (`sim_core::dtuhidd::route`).
    NotCarried(String),
    /// `dtuhidd` couldn't be reached.
    Unreachable(String),
}

impl Hid {
    pub(crate) fn connect(
        device: &AnyObject,
        kit: Library,
        form_factor: Option<FormFactor>,
        runtime_id: String,
        scale: f64,
    ) -> Result<Self> {
        let cls = rt::class(c"SimulatorKit.SimDeviceLegacyHIDClient")?;
        if cls.instance_method(sel!(initWithDevice:error:)).is_none()
            || cls.instance_method(sel!(sendWithMessage:freeWhenDone:completionQueue:completion:)).is_none()
        {
            return Err(Error::Unavailable("HID client methods".into()));
        }
        // SAFETY: `alloc` returns an uninitialized instance which the init call below consumes.
        let alloc: objc2::rc::Allocated<AnyObject> = unsafe { msg_send![cls, alloc] };
        // SAFETY: the initializer exists (checked) and takes (SimDevice, NSError**).
        let client: std::result::Result<Obj, Retained<NSError>> = unsafe { msg_send![alloc, initWithDevice: device, error: _] };
        let client = client.map_err(|e| rt::service_error("connect HID", &e))?;
        // SAFETY: the symbol is a C function whose signature was established from the framework's
        // exported builder: (point*, point*, target, type, edge, width, height) -> malloc'd message.
        // The button and keyboard builders below are (source, direction, target) and (usage, direction).
        let mouse = unsafe { std::mem::transmute::<*mut c_void, MouseFn>(kit.symbol(c"IndigoHIDMessageForMouseNSEvent")?.as_ptr()) };
        // SAFETY: see above.
        let button = unsafe { std::mem::transmute::<*mut c_void, ButtonFn>(kit.symbol(c"IndigoHIDMessageForButton")?.as_ptr()) };
        // SAFETY: see above.
        let keyboard =
            unsafe { std::mem::transmute::<*mut c_void, KeyboardFn>(kit.symbol(c"IndigoHIDMessageForKeyboardArbitrary")?.as_ptr()) };
        Ok(Self {
            client,
            kit,
            form_factor,
            runtime_id,
            scale,
            mouse,
            button,
            keyboard,
            pointer: Cell::new(None),
            device: device.retain(),
            dtuhidd: RefCell::new(None),
            via_dtuhidd: Cell::new(false),
            refusal: RefCell::new(None),
        })
    }

    /// Whether the device's input switch (`sim_core::dtuhidd::ACTIVE`) is set: from now on each
    /// input goes where `sim_core::dtuhidd::route` says. On an iPhone, iPad or Apple Watch the main
    /// screen's touches (one or two fingers), keys and buttons with a HID usage go through the
    /// device's `dtuhidd` (connected on the first of them, never before a legacy send); on an Apple
    /// TV its keys and the Siri Remote's arrows do, and its other remote buttons keep their own
    /// service. Everything else is refused ([`Hid::take_refusal`] says why), since the legacy path
    /// would drop it while reporting success. CarPlay and Vision never use `dtuhidd`: only their
    /// buttons are sent.
    /// Clears the last refusal.
    pub fn use_dtuhidd(&self, on: bool) {
        self.via_dtuhidd.set(on);
        self.refusal.take();
    }

    /// Why the last input was refused under the switch, taken (`None` once read, or when nothing
    /// was refused since [`Hid::use_dtuhidd`]).
    pub fn take_refusal(&self) -> Option<Refusal> {
        self.refusal.take()
    }

    /// Where `input` goes now: `Ok(true)` through `dtuhidd`, `Ok(false)` the legacy way, or the
    /// refusal ([`Refusal::NotCarried`]).
    fn route(&self, input: sim_core::dtuhidd::Input) -> Result<bool> {
        use sim_core::dtuhidd::Route;
        match sim_core::dtuhidd::route(self.via_dtuhidd.get(), self.form_factor, input) {
            Route::Legacy => Ok(false),
            Route::Dtuhidd => Ok(true),
            Route::Refuse(why) => Err(self.refuse(why)),
        }
    }

    /// Input the legacy path alone carries (`what` names it): refused while the switch is set.
    fn legacy_only(&self, what: &'static str) -> Result<()> {
        self.route(sim_core::dtuhidd::Input::Other(what)).map(|_| ())
    }

    fn refuse(&self, why: String) -> Error {
        let message = format!(
            "{why}, and this device's input switched to dtuhidd, which drops it the legacy way: run `simee repair-input` \
             (API: repair_input) or pass repair: true"
        );
        *self.refusal.borrow_mut() = Some(Refusal::NotCarried(why));
        Error::Unsupported(message)
    }

    /// Whether touches and keys go through `dtuhidd` ([`Hid::use_dtuhidd`]).
    pub fn uses_dtuhidd(&self) -> bool {
        self.via_dtuhidd.get()
    }

    /// Runs `f` with the `dtuhidd` connection, made (again) when there is none or the daemon
    /// dropped the last one. A gesture can't go on over a new connection (the daemon forgot its
    /// contact), so only a call that `starts` one may reconnect.
    fn with_dtuhidd(&self, starts: bool, f: impl FnOnce(&mut dtuhid::Connection) -> Result<()>) -> Result<()> {
        let mut slot = self.dtuhidd.borrow_mut();
        if slot.as_ref().is_some_and(dtuhid::Connection::broken) {
            *slot = None;
            if !starts {
                return Err(Error::Service { op: "dtuhidd", message: "the daemon dropped the connection during the gesture".into() });
            }
        }
        let connection = match &mut *slot {
            Some(c) => c,
            None => match dtuhid::Connection::open(&self.device) {
                Ok(c) => slot.insert(c),
                Err(e) => {
                    *self.refusal.borrow_mut() = Some(Refusal::Unreachable(e.to_string()));
                    return Err(e);
                }
            },
        };
        f(connection)
    }

    /// Sends one `dtuhidd` message, counted for [`wait_sent`] like the legacy sends.
    fn send_dtuhidd(&self, wire: &sim_core::dtuhidd::Wire, starts: bool) -> Result<()> {
        self.with_dtuhidd(starts, |connection| {
            if !PENDING.on.load(Ordering::Relaxed) {
                return connection.send(wire, None);
            }
            PENDING.sent();
            let result = connection.send(wire, Some(Box::new(|| PENDING.finish())));
            if result.is_err() {
                PENDING.finish();
            }
            result
        })
    }

    /// A main-screen touch through `dtuhidd`.
    fn dtuhidd_touch(&self, points: &[(f64, f64)], phase: Phase, edge: Option<ScreenEdge>) -> Result<()> {
        let edge = edge.map_or(0, ScreenEdge::apple_edge);
        let wire = sim_core::dtuhidd::touch(points, phase, edge)
            .ok_or_else(|| Error::Unsupported(format!("dtuhidd takes one or two fingers, not {}", points.len())))?;
        self.send_dtuhidd(&wire, phase == Phase::Down)
    }

    /// An optional message builder, looked up when first needed: a runtime without it fails that
    /// one input with [`Error::Unavailable`].
    fn builder(&self, name: &CStr) -> Result<*mut c_void> {
        self.kit.symbol(name).map(|p| p.as_ptr())
    }

    /// Sends a legacy message, unless the device's input switched to `dtuhidd`, which disconnects
    /// the legacy services: then the message is freed and the input refused, never dropped while
    /// reporting success. Each input routes first ([`Hid::route`]); this is the backstop.
    fn send(&self, message: Message) -> Result<()> {
        if self.via_dtuhidd.get() {
            if !message.is_null() {
                // SAFETY: the message is malloc'd and wasn't handed to the client.
                unsafe { libc_free(message) };
            }
            return Err(self.refuse("dtuhidd has no message for this input".into()));
        }
        self.send_legacy(message)
    }

    /// Sends a legacy message whatever the switch says: for input [`Hid::route`] sent the legacy way.
    fn send_legacy(&self, message: Message) -> Result<()> {
        if message.is_null() {
            return Err(Error::Service { op: "HID", message: "message builder returned nothing".into() });
        }
        // SAFETY: `objc_msgSend` is called through the method's real signature
        // (message*, BOOL, dispatch queue, void (^)(NSError *)); nil queue and completion are accepted.
        let send: SendFn = unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as unsafe extern "C-unwind" fn()) };
        let sel = sel!(sendWithMessage:freeWhenDone:completionQueue:completion:);
        if !PENDING.on.load(Ordering::Relaxed) {
            // SAFETY: the client responds to the selector (checked at connect); `message` is a
            // valid malloc'd message whose ownership passes to the client (`freeWhenDone`).
            unsafe { send(&*self.client, sel, message, true, ptr::null(), ptr::null()) };
            return Ok(());
        }
        PENDING.sent();
        // The client calls it once the message has left (with nil, or the error that stopped it).
        let done = RcBlock::with_encoding::<_, _, _, rt::ErrorBlock>(|_error: *mut NSError| PENDING.finish());
        // SAFETY: as above; the queue is a global one, and the client copies the block, which
        // outlives the call.
        unsafe { send(&*self.client, sel, message, true, rt::global_queue(), &*done) };
        Ok(())
    }

    /// The main screen's pixels per point.
    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// The device's form factor, when its device type says.
    pub fn form_factor(&self) -> Option<FormFactor> {
        self.form_factor
    }

    /// Sends a message simee wrote itself: copied into a malloc'd block the client frees.
    fn send_bytes(&self, bytes: &[u8]) -> Result<()> {
        // SAFETY: malloc has no preconditions; a null result is checked.
        let block = unsafe { libc_malloc(bytes.len()) };
        if block.is_null() {
            return Err(Error::Service { op: "HID", message: "out of memory".into() });
        }
        // SAFETY: `block` holds `bytes.len()` writable bytes and doesn't overlap `bytes`.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), block.cast::<u8>(), bytes.len()) };
        self.send(block)
    }

    fn touch_target(&self, target: u32, at: Point, phase: Phase, edge: Option<ScreenEdge>) -> Result<()> {
        let message = self.touch_message(target, at, phase, edge);
        if message.is_null() && phase == Phase::Move {
            return Ok(());
        }
        self.send(message)
    }

    /// The builder's one-finger touch message (null for a move it coalesced).
    fn touch_message(&self, target: u32, at: Point, phase: Phase, edge: Option<ScreenEdge>) -> Message {
        // NSEventType: left mouse down / up / dragged.
        let event_type = match phase {
            Phase::Down => 1,
            Phase::Up => 2,
            Phase::Move => 6,
        };
        let point = CGPoint { x: at.x.clamp(0.0, 1.0), y: at.y.clamp(0.0, 1.0) };
        let edge = edge.map_or(0, ScreenEdge::apple_edge);
        // SAFETY: `point` outlives the call; a null second point means a single touch; size (1, 1)
        // makes the builder treat the point as already normalized; the edge is 0 (none) or 1-4.
        unsafe { (self.mouse)(&point, ptr::null(), target, event_type, u64::from(edge), 1.0, 1.0) }
    }

    /// Two fingers at once (a pinch, a two-finger tap or swipe; #1176), each normalized like
    /// [`Hid::touch`]: the builder's second point, which it turns into a second contact in the
    /// same digitizer message (AutoMobile's simulator HID helper pinches through it). On the main
    /// digitizer, or the screen `screen_id` names (an iPhone Duo's inner one). A move the
    /// service coalesced (null) is dropped as one finger's is. More fingers: [`Hid::touch_fingers`].
    pub fn touch_pair(&self, screen_id: Option<u32>, a: Point, b: Point, phase: Phase) -> Result<()> {
        if self.route(sim_core::dtuhidd::Input::Touch { fingers: 2, inner_screen: screen_id.is_some() })? {
            return self.dtuhidd_touch(&[(a.x, a.y), (b.x, b.y)], phase, None);
        }
        let message = self.pair_message(screen_id, a, b, phase);
        if message.is_null() && phase == Phase::Move {
            return Ok(());
        }
        self.send(message)
    }

    /// The builder's two-finger message (null for a move it coalesced).
    fn pair_message(&self, screen_id: Option<u32>, a: Point, b: Point, phase: Phase) -> Message {
        let target = screen_id.map_or(TARGET_TOUCH, sim_core::duo::digitizer_target);
        let event_type = match phase {
            Phase::Down => 1,
            Phase::Up => 2,
            Phase::Move => 6,
        };
        let first = CGPoint { x: a.x.clamp(0.0, 1.0), y: a.y.clamp(0.0, 1.0) };
        let second = CGPoint { x: b.x.clamp(0.0, 1.0), y: b.y.clamp(0.0, 1.0) };
        // SAFETY: both points outlive the call; a non-null second point makes the builder add a
        // second contact; size (1, 1) makes it treat both as normalized; edge 0 (none).
        unsafe { (self.mouse)(&first, &second, target, event_type, 0, 1.0, 1.0) }
    }

    /// Two to five fingers at once, each normalized like [`Hid::touch`], on the main digitizer or
    /// the screen `screen_id` names. Two go as [`Hid::touch_pair`]; for more, the builder's
    /// two-finger message (a hand and two finger events) gets one finger event per extra point
    /// ([`indigo::add_fingers`]), which the guest turns into one digitizer collection of N
    /// contacts. A move the service coalesced is dropped, as one finger's is.
    pub fn touch_fingers(&self, screen_id: Option<u32>, points: &[Point], phase: Phase) -> Result<()> {
        let ([a, b, rest @ ..], true) = (points, points.len() <= indigo::MAX_FINGERS) else {
            return Err(Error::Invalid(format!("touch_fingers takes 2 to {} points", indigo::MAX_FINGERS)));
        };
        if rest.is_empty() {
            return self.touch_pair(screen_id, *a, *b, phase);
        }
        // Never `true`: dtuhidd's touches have two fingers at most.
        self.route(sim_core::dtuhidd::Input::Touch { fingers: points.len(), inner_screen: screen_id.is_some() })?;
        let message = self.pair_message(screen_id, *a, *b, phase);
        if message.is_null() {
            return if phase == Phase::Move { Ok(()) } else { self.send(message) };
        }
        let extra: Vec<(f64, f64)> = rest.iter().map(|p| (p.x, p.y)).collect();
        let more = message_bytes(message).and_then(|bytes| indigo::add_fingers(bytes, &extra));
        // SAFETY: the message is malloc'd and wasn't handed to the client; its bytes were copied.
        unsafe { libc_free(message) };
        let more =
            more.ok_or_else(|| Error::Unavailable("IndigoHIDMessageForMouseNSEvent builds a touch this version doesn't know".into()))?;
        self.send_bytes(&more)
    }

    /// Sends one touch sample. `at` is normalized to `0..=1` on both axes, origin top-left.
    /// Moves sent less than ~16 ms apart are coalesced by the service and silently dropped.
    pub fn touch(&self, at: Point, phase: Phase) -> Result<()> {
        if self.route(sim_core::dtuhidd::Input::Touch { fingers: 1, inner_screen: false })? {
            return self.dtuhidd_touch(&[(at.x, at.y)], phase, None);
        }
        self.touch_target(TARGET_TOUCH, at, phase, None)
    }

    /// One sample of a touch that comes in from a screen edge, as Simulator.app sends a drag that
    /// starts on the bezel: what the system's edge gestures (home, Control Center, Notification
    /// Center, the iPad's menu bar) take. Every sample of the contact carries the edge.
    pub fn edge_touch(&self, at: Point, phase: Phase, edge: ScreenEdge) -> Result<()> {
        if self.route(sim_core::dtuhidd::Input::Touch { fingers: 1, inner_screen: false })? {
            return self.dtuhidd_touch(&[(at.x, at.y)], phase, Some(edge));
        }
        self.touch_target(TARGET_TOUCH, at, phase, Some(edge))
    }

    /// One touch sample (normalized like [`Hid::touch`]) on the digitizer of the screen whose
    /// screen ID is `screen_id` ([`crate::Display::screen_id`]), from `edge` if given: the iPhone
    /// Duo's inner screen, which the main digitizer doesn't reach.
    pub fn screen_touch(&self, screen_id: u32, at: Point, phase: Phase, edge: Option<ScreenEdge>) -> Result<()> {
        self.route(sim_core::dtuhidd::Input::Touch { fingers: 1, inner_screen: true })?;
        self.touch_target(sim_core::duo::digitizer_target(screen_id), at, phase, edge)
    }

    /// One Apple Pencil sample on the screen (normalized like [`Hid::touch`]): a touch whose
    /// transducer is a stylus, which apps see as a `UITouch` of type `.pencil`. The simulator's
    /// touch screen reports no force, tilt or hover for it (`docs/form-factors.md`). iPad only.
    pub fn pencil(&self, at: Point, phase: Phase) -> Result<()> {
        self.require(FormFactor::Tablet, "Apple Pencil")?;
        self.legacy_only("Apple Pencil")?;
        let message = self.touch_message(TARGET_TOUCH, at, phase, None);
        if message.is_null() {
            return if phase == Phase::Move { Ok(()) } else { self.send(message) };
        }
        if !message_bytes(message).is_some_and(indigo::make_pencil) {
            // SAFETY: the message is malloc'd and wasn't handed to the client.
            unsafe { libc_free(message) };
            return Err(Error::Unavailable("IndigoHIDMessageForMouseNSEvent builds a touch this version doesn't know".into()));
        }
        self.send(message)
    }

    /// The pointer service's target, creating the service (a mouse) the first time: iPadOS then
    /// shows its pointer and the Trackpad & Mouse settings. iPad only.
    fn pointer_target(&self) -> Result<u32> {
        if let Some(target) = self.pointer.get() {
            return Ok(target);
        }
        self.require(FormFactor::Tablet, "the pointer")?;
        self.legacy_only("pointer")?;
        // SAFETY: the builder takes nothing and returns a malloc'd message.
        let create = unsafe { std::mem::transmute::<*mut c_void, ServiceFn>(self.builder(c"IndigoHIDMessageToCreateMouseService")?) };
        // SAFETY: no arguments; returns a message or null.
        let message = unsafe { create() };
        if message.is_null() {
            return Err(Error::Service { op: "HID", message: "pointer service builder returned nothing".into() });
        }
        let Some(target) = message_bytes(message).and_then(|bytes| indigo::service_target(bytes)) else {
            // SAFETY: the message is malloc'd and wasn't handed to the client.
            unsafe { libc_free(message) };
            return Err(Error::Unavailable("IndigoHIDMessageToCreateMouseService builds a message this version doesn't know".into()));
        };
        self.send(message)?;
        self.pointer.set(Some(target));
        Ok(target)
    }

    /// Moves the pointer by `(dx, dy)` points with `buttons` (a mask of [`PointerButton::mask`])
    /// held: relative motion, as a mouse reports it. iPad only.
    pub fn pointer_motion(&self, dx: f64, dy: f64, buttons: u32) -> Result<()> {
        let target = self.pointer_target()?;
        // SAFETY: plain argument; the clock always exists.
        let now = unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) };
        self.send_bytes(&indigo::pointer_motion(dx, dy, buttons, target, now))
    }

    /// Presses or releases a pointer button where the pointer is; `buttons` is the mask of the
    /// buttons held after the change. iPad only.
    pub fn pointer_button(&self, button: PointerButton, pressed: bool, buttons: u32) -> Result<()> {
        let target = self.pointer_target()?;
        // SAFETY: plain argument; the clock always exists.
        let now = unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) };
        self.send_bytes(&indigo::pointer_button(button, pressed, buttons, target, now))
    }

    /// Whether [`Hid::pointer_scroll`] can scroll here: an iPad whose runtime has the scroll
    /// builder, IOKit's scroll events and the pointer service. [`Error::Unavailable`] (or
    /// [`Error::Invalid`] on anything but an iPad) when it can't, before anything is sent but the
    /// pointer service's creation, so a caller can scroll another way without moving the pointer.
    pub fn can_pointer_scroll(&self) -> Result<()> {
        self.scroller().map(|_| ())
    }

    /// What [`Hid::pointer_scroll`] needs, each looked up (the pointer service made) once.
    fn scroller(&self) -> Result<(Scroll, ScrollFromEventFn, u32)> {
        self.require(FormFactor::Tablet, "pointer scrolling")?;
        let scroll = Scroll::get()?;
        // SAFETY: SimulatorKit's builder: (IOHIDEventRef, target) -> malloc'd message.
        let build = unsafe {
            std::mem::transmute::<*mut c_void, ScrollFromEventFn>(self.builder(c"IndigoHIDMessageForScrollEventFromHIDEventRef")?)
        };
        Ok((scroll, build, self.pointer_target()?))
    }

    /// Scrolls what is under the pointer by `(dx, dy)` points (dy > 0 scrolls down), one event of a
    /// trackpad scroll ([`sim_core::scroll::wheel`] plans them): an `IOHIDEvent` scroll made by
    /// IOKit, turned into the message Simulator.app sends by
    /// `IndigoHIDMessageForScrollEventFromHIDEventRef` (a pointer event with the scroll as its
    /// child) and sent to the pointer service. iPad only: an iPhone takes the message and scrolls
    /// nothing (iOS 26.5 and 27.2, #1243).
    pub fn pointer_scroll(&self, dx: f64, dy: f64, phase: WheelPhase) -> Result<()> {
        let (scroll, build, target) = self.scroller()?;
        // SAFETY: plain argument; the clock always exists.
        let now = unsafe { mach_absolute_time() };
        // SAFETY: IOKit's `IOHIDEventCreateScrollEvent(allocator, timestamp, x, y, z, options)`;
        // a null allocator is the default one.
        let event = unsafe { (scroll.create)(ptr::null(), now, dx, dy, 0.0, 0) };
        if event.is_null() {
            return Err(Error::Service { op: "HID", message: "IOHIDEventCreateScrollEvent returned nothing".into() });
        }
        // SAFETY: `event` is a live IOHIDEvent this function owns; the phase bits fit in 16 bits.
        unsafe { (scroll.set_phase)(event, phase.bits() as u16) };
        // SAFETY: as above; the builder reads the event and copies what it needs into the message.
        let message = unsafe { build(event, target) };
        // SAFETY: `event` came from a Create function, so this releases its one reference.
        unsafe { (scroll.release)(event) };
        self.send(message)
    }

    /// One touch sample on the CarPlay screen (normalized like [`Hid::touch`]). The CarPlay HID
    /// service must exist first ([`Hid::carplay_service`]).
    pub fn carplay_touch(&self, at: Point, phase: Phase) -> Result<()> {
        self.legacy_only("CarPlay screen")?;
        self.touch_target(TARGET_CARPLAY, at, phase, None)
    }

    /// Creates (or removes) the guest's CarPlay HID service, which the CarPlay screen's touches go
    /// to. Once per boot, after the CarPlay display is attached.
    pub fn carplay_service(&self, on: bool) -> Result<()> {
        self.legacy_only("CarPlay screen")?;
        let message = if on {
            // SAFETY: the builder takes BOOL (has a touch screen) and returns a malloc'd message.
            let create =
                unsafe { std::mem::transmute::<*mut c_void, CreateCarPlayFn>(self.builder(c"IndigoHIDMessageToCreateCarPlayService")?) };
            // SAFETY: plain argument; returns a message or null.
            unsafe { create(true) }
        } else {
            // SAFETY: the builder takes nothing and returns a malloc'd message.
            let remove =
                unsafe { std::mem::transmute::<*mut c_void, RemoveCarPlayFn>(self.builder(c"IndigoHIDMessageToRemoveCarPlayService")?) };
            // SAFETY: no arguments; returns a message or null.
            unsafe { remove() }
        };
        self.send(message)
    }

    /// Presses or releases a hardware button, the way this device's form factor has it: the Siri
    /// Remote's buttons on Apple TV (whose arrows are keyboard arrows), the crown's press on a watch.
    pub fn button(&self, button: Button, direction: Direction) -> Result<()> {
        if self.route(sim_core::dtuhidd::Input::Button(button))?
            && let Some(usage) = sim_core::dtuhidd::button_usage(button)
        {
            return self.send_dtuhidd(&sim_core::dtuhidd::button(usage, direction), true);
        }
        if let Some(press) = button.apple_press(self.form_factor) {
            // The route sent it the legacy way: the flag is clear, or this is a TV remote's
            // button, whose service the switch leaves connected (tvOS 27.0, even after a dtuhidd
            // client connected), or a button of a device that never connects a dtuhidd client.
            // A press that crashes backboardd there (Siri, #3081) is refused instead.
            if let Some(why) = sim_core::hid::apple_legacy_refusal(button, self.form_factor, &self.runtime_id) {
                return Err(Error::Unsupported(why));
            }
            // SAFETY: plain integer arguments; returns a malloc'd message or null.
            return self.send_legacy(unsafe { (self.button)(press.source, press.value(direction), press.target) });
        }
        if self.form_factor == Some(FormFactor::Tv)
            && let Some(usage) = button.apple_remote_key()
        {
            return self.key(usage, direction);
        }
        let device = self.form_factor.map_or("this device", FormFactor::as_str);
        Err(Error::Invalid(format!("the {} button doesn't exist on an Apple {device}", button.as_str())))
    }

    /// Presses or releases a keyboard key by HID usage. A modifier's release goes out twice
    /// ([`sim_core::hid::apple_key_reports`]).
    pub fn key(&self, usage: u32, direction: Direction) -> Result<()> {
        if self.route(sim_core::dtuhidd::Input::Key)? {
            return self.send_dtuhidd(&sim_core::dtuhidd::key(usage, direction), true);
        }
        for _ in 0..sim_core::hid::apple_key_reports(usage, direction) {
            // SAFETY: plain integer arguments; returns a malloc'd message or null.
            self.send(unsafe { (self.keyboard)(usage, raw(direction)) })?;
        }
        Ok(())
    }

    /// Turns the Digital Crown by `delta` crown units (Simulator.app's scroll-wheel delta; positive
    /// scrolls content up), split into bounded steps. Apple Watch only.
    pub fn crown(&self, delta: f64) -> Result<()> {
        self.require(FormFactor::Watch, "the Digital Crown")?;
        self.legacy_only("Digital Crown")?;
        // Not IndigoHIDMessageForScrollEvent: sent to the digitizer, it aborts backboardd.
        // SAFETY: the builder takes the rotational delta (double) and returns a malloc'd message.
        let crown = unsafe { std::mem::transmute::<*mut c_void, CrownFn>(self.builder(c"IndigoHIDMessageForDigitalCrownEvent")?) };
        // One step per 16 ms against deadlines from the first, ending 16 ms after the last as before.
        let steps = crown_steps(delta);
        let mut delays = vec![Duration::from_millis(16); steps.len() + 1];
        delays[0] = Duration::ZERO;
        let started = std::time::Instant::now();
        sim_core::gesture::pace(
            &delays,
            || started.elapsed(),
            std::thread::sleep,
            |i| match steps.get(i) {
                // SAFETY: plain argument; returns a message or null.
                Some(&step) => self.send(unsafe { crown(step) }),
                None => Ok(()),
            },
        )
    }

    /// Performs a watch gesture (one message, no down/up). Apple Watch only.
    pub fn watch_gesture(&self, gesture: WatchGesture) -> Result<()> {
        self.require(FormFactor::Watch, "watch gestures")?;
        self.legacy_only("watch gesture")?;
        // SAFETY: the builder takes the gesture code and returns a malloc'd message.
        let build = unsafe { std::mem::transmute::<*mut c_void, GestureFn>(self.builder(c"IndigoHIDMessageForWatchGesture")?) };
        // SAFETY: plain argument; returns a message or null.
        self.send(unsafe { build(gesture.apple_code()) })
    }

    /// One contact sample on the Siri Remote's touch surface (`at` normalized to `0..=1`). The
    /// focus engine moves only for a whole began → moved… → ended sequence. Apple TV only.
    pub fn remote_touch(&self, at: Point, phase: Phase) -> Result<()> {
        self.require(FormFactor::Tv, "the Siri Remote's touch surface")?;
        self.legacy_only("Siri Remote touch surface")?;
        // SAFETY: the builder takes (CGPoint by value, target) and returns a malloc'd message.
        let build = unsafe { std::mem::transmute::<*mut c_void, TrackpadFn>(self.builder(c"IndigoHIDMessageForTrackpadMoveEvent")?) };
        let point = CGPoint { x: at.x.clamp(0.0, 1.0), y: at.y.clamp(0.0, 1.0) };
        // SAFETY: plain arguments; returns a message or null.
        let message = unsafe { build(point, TARGET_REMOTE_TOUCH) };
        if message.is_null() {
            return Err(Error::Service { op: "HID", message: "touch-surface builder returned nothing".into() });
        }
        if let Err(e) = patch_trackpad(message, phase) {
            // SAFETY: the message is malloc'd and wasn't handed to the client.
            unsafe { libc_free(message) };
            return Err(e);
        }
        self.send(message)
    }

    /// Moves the head of an Apple Vision Pro to `pose` (world meters): the camera message
    /// Simulator.app's visionOS plugin sends for look-around, pan and orbit. Vision only, on a
    /// runtime in [`vision::VERIFIED_RUNTIMES`] ([`Error::Unsupported`] otherwise).
    pub fn vision_camera(&self, pose: Pose) -> Result<()> {
        self.require(FormFactor::Vision, "the visionOS camera")?;
        self.require_vision_runtime()?;
        self.legacy_only("visionOS")?;
        // SAFETY: no arguments or preconditions; the plugin stamps its messages with this clock.
        let stamp = unsafe { mach_absolute_time() };
        self.send_bytes(&vision::camera_message(pose, stamp))
    }

    /// Sends the gaze ray and both hands (world space) of an Apple Vision Pro: a hand that
    /// pinches selects what the gaze rests on. Vision only, on a verified runtime (as
    /// [`Hid::vision_camera`]).
    pub fn vision_manipulator(&self, gaze: Ray, left: Hand, right: Hand) -> Result<()> {
        self.require(FormFactor::Vision, "visionOS gaze and pinch")?;
        self.require_vision_runtime()?;
        self.legacy_only("visionOS")?;
        // SAFETY: as in `vision_camera`.
        let stamp = unsafe { mach_absolute_time() };
        self.send_bytes(&vision::manipulator_message(gaze, left, right, stamp))
    }

    /// The Paloma messages are written by simee, with no builder to compare against: a runtime
    /// they weren't checked on could parse them differently, so it is refused.
    fn require_vision_runtime(&self) -> Result<()> {
        vision::refusal(&self.runtime_id).map_or(Ok(()), |why| Err(Error::Unsupported(why)))
    }

    fn require(&self, form_factor: FormFactor, what: &str) -> Result<()> {
        match self.form_factor {
            Some(f) if f == form_factor => Ok(()),
            Some(f) => Err(Error::Invalid(format!(
                "{what} needs {}; this device is {}",
                form_factor.needed_device(sim_core::platform::Platform::Ios),
                f.needed_device(sim_core::platform::Platform::Ios)
            ))),
            None => Err(Error::Invalid(format!(
                "{what} needs {}; this device's form factor is unknown",
                form_factor.needed_device(sim_core::platform::Platform::Ios)
            ))),
        }
    }
}

/// The bytes a SimulatorKit builder wrote in `message`: its header and the events the header
/// counts, never the block's slack past them (which malloc leaves uninitialized). `None` for a
/// block too short for its header, or one whose header has a layout [`indigo::message_len`]
/// doesn't know. The slice is valid until the message is sent or freed.
fn message_bytes<'a>(message: Message) -> Option<&'a mut [u8]> {
    let base = message.cast::<u8>();
    // SAFETY: `message` is a live block from malloc (a builder's `calloc`); `malloc_size` reports
    // its usable size.
    let size = unsafe { malloc_size(message) };
    if size < indigo::HEADER_SIZE {
        return None;
    }
    let mut header = [0u8; indigo::HEADER_SIZE];
    // SAFETY: the block has at least HEADER_SIZE bytes (checked above), and they're initialized:
    // the builders `calloc` the header and their events together (0xc0 bytes for one event, 0x160
    // for two, 0x200 for three, in Xcode 26.6's SimulatorKit). `header` is a separate local array.
    unsafe { ptr::copy_nonoverlapping(base, header.as_mut_ptr(), indigo::HEADER_SIZE) };
    let len = indigo::message_len(&header).filter(|&len| len <= size)?;
    // SAFETY: `len` bytes lie inside the block (`len <= size`) and are the header and the events it
    // counts, all of them zeroed by `calloc` and then written by the builder; the block is ours until
    // sent, and nothing else reads or writes it while the slice lives.
    Some(unsafe { std::slice::from_raw_parts_mut(base, len) })
}

/// Turns the builder's "moved" contact into the phase wanted, after checking the message has the
/// layout the fields are patched for (else [`Error::Unavailable`], never a blind write).
fn patch_trackpad(message: Message, phase: Phase) -> Result<()> {
    use trackpad::*;
    let base = message.cast::<u8>();
    // SAFETY: `message` is a live malloc'd block; `malloc_size` reports its usable size.
    let size = unsafe { malloc_size(message) };
    let read32 = |offset: usize| {
        // SAFETY: callers only read offsets below SIZE, which `size >= SIZE` (checked first) covers.
        unsafe { base.add(offset).cast::<u32>().read_unaligned() }
    };
    let known = size >= SIZE
        && read32(EVENT_SIZE_OFFSET) == EVENT_SIZE
        // SAFETY: in bounds, as above.
        && unsafe { base.add(EVENT_COUNT_OFFSET).read() } == EVENT_COUNT
        && MASKS.iter().all(|&o| read32(o) == POSITION_MASK)
        && TOUCH_FLAGS.iter().all(|&o| read32(o) == 1);
    if !known {
        return Err(Error::Unavailable("IndigoHIDMessageForTrackpadMoveEvent builds a message this version doesn't know".into()));
    }
    let write32 = |offset: usize, value: u32| {
        // SAFETY: offsets are below SIZE, inside the block (checked above); the block is ours until sent.
        unsafe { base.add(offset).cast::<u32>().write_unaligned(value) }
    };
    match phase {
        Phase::Move => {}
        Phase::Down => MASKS.iter().zip(BEGAN_MASKS).for_each(|(&o, v)| write32(o, v)),
        Phase::Up => {
            MASKS.iter().zip(ENDED_MASKS).for_each(|(&o, v)| write32(o, v));
            TOUCH_FLAGS.iter().for_each(|&o| write32(o, 0));
        }
    }
    Ok(())
}

/// The functions [`Hid::pointer_scroll`] makes its scroll events with: IOKit's
/// `IOHIDEventCreateScrollEvent` and `IOHIDEventSetPhase` (SPI) and CoreFoundation's `CFRelease`,
/// looked up once per process ([`Scroll::get`]); a missing one is [`Error::Unavailable`].
#[derive(Clone, Copy)]
struct Scroll {
    create: CreateScrollFn,
    set_phase: SetPhaseFn,
    release: ReleaseFn,
}

type CreateScrollFn = unsafe extern "C" fn(*const c_void, u64, f64, f64, f64, u32) -> *mut c_void;
type SetPhaseFn = unsafe extern "C" fn(*mut c_void, u16);
type ReleaseFn = unsafe extern "C" fn(*const c_void);

impl Scroll {
    fn get() -> Result<Self> {
        static SCROLL: std::sync::OnceLock<std::result::Result<Scroll, String>> = std::sync::OnceLock::new();
        let found = SCROLL.get_or_init(|| {
            let lookup = || -> Result<Scroll> {
                let iokit = Library::open("/System/Library/Frameworks/IOKit.framework/IOKit")?;
                let cf = Library::open("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")?;
                // SAFETY: the symbols are C functions with these signatures in IOKit's
                // `IOHIDEvent` SPI (`IOHIDFloat` is a double on 64-bit) and CoreFoundation.
                unsafe {
                    Ok(Scroll {
                        create: std::mem::transmute::<*mut c_void, CreateScrollFn>(iokit.symbol(c"IOHIDEventCreateScrollEvent")?.as_ptr()),
                        set_phase: std::mem::transmute::<*mut c_void, SetPhaseFn>(iokit.symbol(c"IOHIDEventSetPhase")?.as_ptr()),
                        release: std::mem::transmute::<*mut c_void, ReleaseFn>(cf.symbol(c"CFRelease")?.as_ptr()),
                    })
                }
            };
            lookup().map_err(|e| match e {
                Error::Unavailable(what) => what,
                other => other.to_string(),
            })
        });
        found.clone().map_err(Error::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use super::*;

    #[test]
    fn a_wait_with_nothing_sent_returns_at_once() {
        let pending = Pending::new();
        let start = Instant::now();
        assert!(pending.wait(Duration::from_secs(1)));
        assert!(start.elapsed() < Duration::from_millis(50), "{:?}", start.elapsed());
    }

    #[test]
    fn a_wait_ends_when_the_last_send_finishes() {
        let pending = Arc::new(Pending::new());
        pending.sent();
        pending.sent();
        pending.finish();
        let finisher = Arc::clone(&pending);
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            finisher.finish();
        });
        let start = Instant::now();
        assert!(pending.wait(Duration::from_secs(1)), "both sends finished");
        let waited = start.elapsed();
        assert!(waited >= Duration::from_millis(25) && waited < Duration::from_millis(500), "{waited:?}");
        thread.join().expect("finisher");
    }

    #[test]
    fn a_send_that_never_finishes_gives_up_at_the_timeout() {
        let pending = Pending::new();
        pending.sent();
        let start = Instant::now();
        assert!(!pending.wait(Duration::from_millis(40)));
        assert!(start.elapsed() >= Duration::from_millis(40), "{:?}", start.elapsed());
    }

    #[test]
    fn a_send_made_after_a_wait_is_waited_for_by_the_next() {
        let pending = Pending::new();
        pending.sent();
        pending.finish();
        assert!(pending.wait(Duration::ZERO), "finished before the wait");
        pending.sent();
        assert!(!pending.wait(Duration::ZERO), "a new send is pending");
    }

    #[test]
    fn tracking_is_off_until_asked_for() {
        assert!(!Pending::new().on.load(Ordering::Relaxed), "a server sends without completion handlers");
    }
}
