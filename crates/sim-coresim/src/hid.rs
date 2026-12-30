//! HID input: touches, hardware buttons, keyboard keys, and each form factor's own inputs (the
//! Siri Remote and its touch surface, the Digital Crown, watch gestures, the CarPlay screen, the
//! iPad's pointer and Apple Pencil). Once the device's input switched to `dtuhidd`, touches and
//! keys go through it instead ([`Hid::use_dtuhidd`], #2741). The messages are
//! [`sim_core::indigo`]'s; with `SIMEE_HID_BUILDERS=1` SimulatorKit's builders write them
//! ([`crate::hid_builders`]), to tell a fault of ours from one of Apple's (#2745).

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, PoisonError};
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
use sim_core::indigo::{self, Message, PointerButton, TARGET_CARPLAY, TARGET_MOUSE, TARGET_TOUCH};
use sim_core::scroll::WheelPhase;
use sim_core::vision::{self, Hand, Pose, Ray};

use crate::dtuhid;
use crate::error::{Error, Result};
use crate::hid_builders::{self, Built};
use crate::rt::{self, Library, Obj};

type SendFn = unsafe extern "C" fn(*const AnyObject, Sel, *mut c_void, bool, *const AnyObject, *const Block<dyn Fn(*mut NSError)>);

unsafe extern "C" {
    #[link_name = "malloc"]
    fn libc_malloc(size: usize) -> *mut c_void;
    fn clock_gettime_nsec_np(clock: u32) -> u64;
    fn mach_absolute_time() -> u64;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceCreate(state: i32) -> *mut c_void;
    fn CGEventSourceGetKeyboardType(source: *mut c_void) -> u32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
}

/// `CLOCK_UPTIME_RAW`: the clock SimulatorKit stamps its messages with, in nanoseconds.
const CLOCK_UPTIME_RAW: u32 = 8;

/// The time a message is stamped with.
fn now_ns() -> u64 {
    // SAFETY: plain argument; the clock always exists.
    unsafe { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) }
}

/// The type of the Mac's keyboard as a key message carries it.
pub(crate) fn keyboard_type() -> u32 {
    /// `kCGEventSourceStateHIDSystemState`: what the hardware says, whatever apps post.
    const HID_SYSTEM: i32 = 1;
    // SAFETY: plain argument; returns an event source this function owns, or null.
    let source = unsafe { CGEventSourceCreate(HID_SYSTEM) };
    if source.is_null() {
        return indigo::keyboard_type(0);
    }
    // SAFETY: a live event source.
    let mac = unsafe { CGEventSourceGetKeyboardType(source) };
    // SAFETY: `source` came from a Create function, so this releases its one reference.
    unsafe { CFRelease(source) };
    indigo::keyboard_type(mac)
}

/// Whether SimulatorKit's builders are to write the messages.
static BUILDERS: LazyLock<bool> = LazyLock::new(|| std::env::var_os("SIMEE_HID_BUILDERS").is_some_and(|v| v == "1"));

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
    /// Whether this session has created the pointer (mouse) service.
    pointer: Cell<bool>,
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
        Ok(Self {
            client,
            kit,
            form_factor,
            runtime_id,
            scale,
            pointer: Cell::new(false),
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
                return Err(Error::Disconnected { op: "dtuhidd", message: "the daemon dropped the connection during the gesture".into() });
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

    /// Sends one input, unless the device's input switched to `dtuhidd`, which disconnects the
    /// legacy services: then it is refused, never dropped while reporting success. Each input
    /// routes first ([`Hid::route`]); this is the backstop.
    fn input(&self, message: &Message<'_>) -> Result<()> {
        self.encoded(message)?.map_or(Ok(()), |bytes| self.send(&bytes))
    }

    /// The bytes to send for `message`; `None` for a move SimulatorKit's builder dropped.
    fn encoded(&self, message: &Message<'_>) -> Result<Option<Vec<u8>>> {
        let built = if *BUILDERS { hid_builders::build(self.kit, message)? } else { Built::NoBuilder };
        Ok(match built {
            Built::Message(bytes) => Some(bytes),
            Built::Dropped => None,
            Built::NoBuilder => Some(message.bytes(now_ns())),
        })
    }

    /// Sends a message's bytes, with [`Hid::input`]'s backstop.
    fn send(&self, bytes: &[u8]) -> Result<()> {
        if self.via_dtuhidd.get() {
            return Err(self.refuse("dtuhidd has no message for this input".into()));
        }
        self.send_legacy(bytes)
    }

    /// Sends a message's bytes whatever the switch says: for input [`Hid::route`] sent the legacy
    /// way. They are copied into a malloc'd block the client frees.
    fn send_legacy(&self, bytes: &[u8]) -> Result<()> {
        // SAFETY: malloc has no preconditions; a null result is checked.
        let message = unsafe { libc_malloc(bytes.len()) };
        if message.is_null() {
            return Err(Error::Service { op: "HID", message: "out of memory".into() });
        }
        // SAFETY: `message` holds `bytes.len()` writable bytes and doesn't overlap `bytes`.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), message.cast::<u8>(), bytes.len()) };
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

    fn touch_target(&self, target: u32, at: Point, phase: Phase, edge: Option<ScreenEdge>) -> Result<()> {
        self.input(&Message::Touch { points: &[(at.x, at.y)], target, phase, edge, pencil: false })
    }

    /// Two fingers at once (a pinch, a two-finger tap or swipe; #1176), each normalized like
    /// [`Hid::touch`]: [`Hid::touch_fingers`] with two.
    pub fn touch_pair(&self, screen_id: Option<u32>, a: Point, b: Point, phase: Phase) -> Result<()> {
        self.touch_fingers(screen_id, &[a, b], phase)
    }

    /// Two to five fingers at once, each normalized like [`Hid::touch`], on the main digitizer or
    /// the screen `screen_id` names (an iPhone Duo's inner one): one message of a hand and a finger
    /// event a contact, which the guest turns into one digitizer collection.
    pub fn touch_fingers(&self, screen_id: Option<u32>, points: &[Point], phase: Phase) -> Result<()> {
        if !(2..=indigo::MAX_FINGERS).contains(&points.len()) {
            return Err(Error::Invalid(format!("touch_fingers takes 2 to {} points", indigo::MAX_FINGERS)));
        }
        let points: Vec<(f64, f64)> = points.iter().map(|p| (p.x, p.y)).collect();
        // `true` for two fingers at most: dtuhidd's touches have no more.
        if self.route(sim_core::dtuhidd::Input::Touch { fingers: points.len(), inner_screen: screen_id.is_some() })? {
            return self.dtuhidd_touch(&points, phase, None);
        }
        let target = screen_id.map_or(TARGET_TOUCH, sim_core::duo::digitizer_target);
        self.input(&Message::Touch { points: &points, target, phase, edge: None, pencil: false })
    }

    /// Sends one touch sample. `at` is normalized to `0..=1` on both axes, origin top-left.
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
        self.input(&Message::Touch { points: &[(at.x, at.y)], target: TARGET_TOUCH, phase, edge: None, pencil: true })
    }

    /// Creates the pointer service (a mouse) the first time: iPadOS then shows its pointer and the
    /// Trackpad & Mouse settings. iPad only.
    fn need_pointer(&self) -> Result<()> {
        if !self.pointer.get() {
            self.require(FormFactor::Tablet, "the pointer")?;
            self.legacy_only("pointer")?;
            self.input(&Message::CreateMouse)?;
            self.pointer.set(true);
        }
        Ok(())
    }

    /// Moves the pointer by `(dx, dy)` points with `buttons` (a mask of [`PointerButton::mask`])
    /// held: relative motion, as a mouse reports it. iPad only.
    pub fn pointer_motion(&self, dx: f64, dy: f64, buttons: u32) -> Result<()> {
        self.need_pointer()?;
        self.send(&indigo::pointer_motion(dx, dy, buttons, TARGET_MOUSE, now_ns()))
    }

    /// Presses or releases a pointer button where the pointer is; `buttons` is the mask of the
    /// buttons held after the change. iPad only.
    pub fn pointer_button(&self, button: PointerButton, pressed: bool, buttons: u32) -> Result<()> {
        self.need_pointer()?;
        self.send(&indigo::pointer_button(button, pressed, buttons, TARGET_MOUSE, now_ns()))
    }

    /// Whether [`Hid::pointer_scroll`] can scroll here: an iPad with the pointer service, which this
    /// creates. An error says why not before anything else is sent, so a caller can scroll another
    /// way without moving the pointer.
    pub fn can_pointer_scroll(&self) -> Result<()> {
        self.require(FormFactor::Tablet, "pointer scrolling")?;
        self.need_pointer()
    }

    /// Scrolls what is under the pointer by `(dx, dy)` points (dy > 0 scrolls down), one event of a
    /// trackpad scroll ([`sim_core::scroll::wheel`] plans them), as Simulator.app sends it: a
    /// pointer event with the scroll as its child, to the pointer service. iPad only: an iPhone
    /// takes the message and scrolls nothing (iOS 26.5 and 27.2, #1243).
    pub fn pointer_scroll(&self, dx: f64, dy: f64, phase: WheelPhase) -> Result<()> {
        self.can_pointer_scroll()?;
        self.input(&Message::Scroll { dx, dy, phase })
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
        self.input(if on { &Message::CreateCarPlay } else { &Message::RemoveCarPlay })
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
            let message = Message::Button { source: press.source, value: press.value(direction), target: press.target };
            return self.encoded(&message)?.map_or(Ok(()), |bytes| self.send_legacy(&bytes));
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
        let keyboard = keyboard_type();
        for _ in 0..sim_core::hid::apple_key_reports(usage, direction) {
            self.input(&Message::Key { usage, direction, keyboard })?;
        }
        Ok(())
    }

    /// Turns the Digital Crown by `delta` crown units (Simulator.app's scroll-wheel delta; positive
    /// scrolls content up), split into bounded steps. Apple Watch only.
    pub fn crown(&self, delta: f64) -> Result<()> {
        self.require(FormFactor::Watch, "the Digital Crown")?;
        self.legacy_only("Digital Crown")?;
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
                // Not a scroll to the digitizer: that aborts backboardd.
                Some(&delta) => self.input(&Message::Crown { delta }),
                None => Ok(()),
            },
        )
    }

    /// Performs a watch gesture (one message, no down/up). Apple Watch only.
    pub fn watch_gesture(&self, gesture: WatchGesture) -> Result<()> {
        self.require(FormFactor::Watch, "watch gestures")?;
        self.legacy_only("watch gesture")?;
        self.input(&Message::WatchGesture { code: gesture.apple_code() })
    }

    /// One contact sample on the Siri Remote's touch surface (`at` normalized to `0..=1`). The
    /// focus engine moves only for a whole began → moved… → ended sequence. Apple TV only.
    pub fn remote_touch(&self, at: Point, phase: Phase) -> Result<()> {
        self.require(FormFactor::Tv, "the Siri Remote's touch surface")?;
        self.legacy_only("Siri Remote touch surface")?;
        self.input(&Message::RemoteTouch { point: (at.x, at.y), phase })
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
        self.send(&vision::camera_message(pose, stamp))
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
        self.send(&vision::manipulator_message(gaze, left, right, stamp))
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
