//! `libOpenSLES.so`: a phone whose speaker nobody hears, as `audio.rs` has for AAudio. An audio player with an Android
//! simple buffer queue and PCM data takes its buffers at the pace a speaker would, and throws them away; a callback says
//! when each is used up, on a thread of the player's own. There is no microphone: a recorder isn't made. The layouts of
//! every structure and table of functions here are the NDK's public `OpenSLES.h` and `OpenSLES_Android.h`; the answers of
//! what is in them are Android's where the documentation and the header say, and `docs/host-app.md` lists the rest.
//!
//! An object (`SLObjectItf`) and each of its interfaces is the address of a word that holds the address of a table of
//! functions. All of them are in one allocation, the object's, which every call looks up by address among the live ones
//! before it reads anything: an address that isn't there (never made, or destroyed) answers `SL_RESULT_PARAMETER_INVALID`.
//!
//! Not the same as Android: `SetPlayState(SL_PLAYSTATE_STOPPED)` keeps the queued buffers (and starts the first again);
//! `SL_PLAYEVENT_HEADATEND` is never sent (a buffer queue has no end); an interface that a player doesn't list isn't
//! there, and none of the effects (reverb, equalizer, bass boost, virtualizer, presets) are.

use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::Duration;

use crate::opensl_ids::{self as ids, id};

type Result = u32;
type Itf = *const c_void;

const OK: Result = 0;
const PRECONDITIONS_VIOLATED: Result = 1;
const PARAMETER_INVALID: Result = 2;
const RESOURCE_ERROR: Result = 4;
const BUFFER_INSUFFICIENT: Result = 7;
const CONTENT_UNSUPPORTED: Result = 9;
const FEATURE_UNSUPPORTED: Result = 12;

const UNREALIZED: u32 = 1;
const REALIZED: u32 = 2;

const STOPPED: u32 = 1;
const PAUSED: u32 = 2;
const PLAYING: u32 = 3;
const AT_MARKER: u32 = 2;
const AT_NEW_POSITION: u32 = 4;
const ALL_EVENTS: u32 = 0x1f;
const TIME_UNKNOWN: u32 = 0xffff_ffff;

const OBJECTID_ENGINE: u32 = 0x1001;
const OBJECTID_AUDIOPLAYER: u32 = 0x1004;
const OBJECTID_OUTPUTMIX: u32 = 0x1009;

const LOCATOR_OUTPUTMIX: u32 = 4;
const LOCATOR_SIMPLE_QUEUE: u32 = 0x8000_07bd;
/// OpenSL ES's own buffer queue: on Android another name of the simple one, as its interface is.
const LOCATOR_QUEUE: u32 = 6;
/// What `SL_DATALOCATOR_*` of the headers number, and a data source or sink that is one of them is real but not here.
const LOCATORS_NOT_HERE: [u32; 7] = [1, 2, 3, 5, 7, 0x8000_07bc, 0x8000_07be];
/// Most buffers a queue can have.
const MOST_BUFFERS: u32 = 255;
const FORMAT_PCM: u32 = 2;
const FORMAT_PCM_EX: u32 = 4;
/// The rates there are, in thousandths of a frame a second: any between these.
const RATES: std::ops::RangeInclusive<u32> = 8_000_000..=192_000_000;
const MOST_CHANNELS: u32 = 8;
/// A mask of speakers that says how many channels there are and not where each sounds.
const NO_PLACES: u32 = 0x8000_0000;
/// Most interfaces a creation can ask for, and most players that are alive at once.
const MOST_INTERFACES: u32 = 64;
const MOST_PLAYERS: usize = 32;

/// What an object has an interface for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Object,
    Engine,
    Play,
    Queue,
    Volume,
    Send,
    Config,
}
const KINDS: [Kind; 7] = [Kind::Object, Kind::Engine, Kind::Play, Kind::Queue, Kind::Volume, Kind::Send, Kind::Config];

impl Kind {
    /// The kind an identifier's number names: the plain buffer queue is Android's simple one.
    fn named(number: usize) -> Option<Kind> {
        let number = if number == ids::BUFFERQUEUE { id::ANDROIDSIMPLEBUFFERQUEUE } else { number };
        KINDS.into_iter().find(|k| k.number() == number)
    }

    fn number(self) -> usize {
        match self {
            Kind::Object => id::OBJECT,
            Kind::Engine => id::ENGINE,
            Kind::Play => id::PLAY,
            Kind::Queue => id::ANDROIDSIMPLEBUFFERQUEUE,
            Kind::Volume => id::VOLUME,
            Kind::Send => id::EFFECTSEND,
            Kind::Config => id::ANDROIDCONFIGURATION,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    Engine,
    Mix,
    Player,
}

impl What {
    /// The interfaces that are there without being asked for, and those that are there when asked for.
    fn offers(self) -> (&'static [Kind], &'static [Kind]) {
        match self {
            What::Engine => (&[Kind::Object, Kind::Engine], &[]),
            What::Mix => (&[Kind::Object], &[]),
            What::Player => (&[Kind::Object, Kind::Play], &[Kind::Queue, Kind::Volume, Kind::Send, Kind::Config]),
        }
    }
}

/// The words that are the handles: each holds the address of a table.
#[repr(C)]
struct Slots([*const c_void; 7]);
// SAFETY: tables of functions that are never changed.
unsafe impl Send for Slots {}
// SAFETY: as above.
unsafe impl Sync for Slots {}

#[derive(Clone, Copy, Debug)]
enum Event {
    Buffer,
    Play(u32),
}

/// A function of the library and what it asked to be given back.
type Callback = Option<(usize, usize)>;

/// An audio player.
#[derive(Debug)]
struct Player {
    state: u32,
    rate: i64,
    channels: u32,
    /// Bytes of a frame.
    frame: u32,
    most: u32,
    /// The frames of each buffer that is queued, and how many of the first are played.
    queue: VecDeque<i64>,
    head: i64,
    index: u32,
    /// The frames played since the last stop, and the time (ns) at which that was right, while it plays.
    position: i64,
    since: Option<i64>,
    mask: u32,
    marker: Option<u32>,
    period: u32,
    pending: VecDeque<Event>,
    on_buffer: Callback,
    on_play: Callback,
    muted: bool,
    level: i16,
    stereo_on: bool,
    stereo: i16,
    direct: i16,
    stream: i32,
    performance: u32,
}

#[derive(Debug)]
struct Core {
    state: u32,
    on_object: Callback,
    priority: i32,
    preemptible: u32,
    destroyed: bool,
    /// A player that is counted among the alive.
    counted: bool,
    /// The threads that are in a callback of the library.
    running: Vec<ThreadId>,
    player: Option<Player>,
}

struct Object {
    slots: Slots,
    what: What,
    /// The interfaces it gave: a bit for each [`Kind`].
    exposed: u8,
    core: Mutex<Core>,
    changed: Condvar,
}

type Registry = HashMap<usize, (Arc<Object>, Kind)>;
static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);
static PLAYERS: AtomicUsize = AtomicUsize::new(0);

fn registry<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    f(REGISTRY.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(HashMap::new))
}

/// The object an interface of the library's is of, if it is a live one of this kind.
fn find(at: Itf, kind: Kind) -> Option<Arc<Object>> {
    registry(|r| r.get(&(at as usize)).filter(|(_, k)| *k == kind).map(|(o, _)| Arc::clone(o)))
}

impl Object {
    fn handle(&self, kind: Kind) -> Itf {
        &raw const self.slots.0[kind as usize] as Itf
    }

    fn core(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn has(&self, kind: Kind) -> bool {
        self.exposed & 1 << kind as u8 != 0
    }
}

/// CLOCK_MONOTONIC as a library here gets it.
fn time() -> i64 {
    crate::audio::time()
}

fn milliseconds(frames: i64, rate: i64) -> i64 {
    frames.saturating_mul(1000) / rate.max(1)
}

impl Player {
    /// How long that many frames sound, in ns.
    fn lasts(&self, frames: i64) -> i64 {
        frames.saturating_mul(1_000_000_000) / self.rate.max(1)
    }

    /// Plays what has been played since `since`: a buffer that is used up leaves the queue and an event says so.
    fn advance(&mut self, now: i64) {
        let Some(since) = self.since.filter(|_| self.state == PLAYING) else { return };
        let passed = i128::from(now.saturating_sub(since).max(0));
        let due = i64::try_from(passed * i128::from(self.rate) / 1_000_000_000).unwrap_or(i64::MAX);
        let mut left = due;
        loop {
            while self.queue.front().is_some_and(|&f| self.head >= f) {
                self.queue.pop_front();
                (self.head, self.index) = (0, self.index.wrapping_add(1));
                self.pending.push_back(Event::Buffer);
            }
            let Some(&frames) = self.queue.front() else { break };
            if left == 0 {
                break;
            }
            let n = left.min(frames - self.head);
            self.move_on(n);
            self.head += n;
            left -= n;
        }
        // What is left of a frame's time counts for the next; time that nothing was queued for doesn't.
        self.since = if self.queue.is_empty() { None } else { Some(since.saturating_add(self.lasts(due - left))) };
    }

    /// The position moves, and says when it passes the marker and a period.
    fn move_on(&mut self, frames: i64) {
        let (before, after) = (milliseconds(self.position, self.rate), milliseconds(self.position + frames, self.rate));
        self.position += frames;
        if self.marker.is_some_and(|m| self.mask & AT_MARKER != 0 && before < i64::from(m) && after >= i64::from(m)) {
            self.pending.push_back(Event::Play(AT_MARKER));
        }
        if self.mask & AT_NEW_POSITION != 0 && self.period > 0 {
            let periods = after / i64::from(self.period) - before / i64::from(self.period);
            for _ in 0..periods.min(64) {
                self.pending.push_back(Event::Play(AT_NEW_POSITION));
            }
        }
    }

    /// How long until something happens while it plays: a buffer is used up, or the marker or a period is reached.
    fn next(&self, now: i64) -> Option<i64> {
        let since = self.since.filter(|_| self.state == PLAYING)?;
        let mut ahead = *self.queue.front()? - self.head;
        let frame_of = |ms: i64| (ms.saturating_mul(self.rate) + 999) / 1000;
        if let Some(m) = self.marker.filter(|_| self.mask & AT_MARKER != 0) {
            let to = frame_of(i64::from(m)) - self.position;
            if to > 0 {
                ahead = ahead.min(to);
            }
        }
        if self.mask & AT_NEW_POSITION != 0 && self.period > 0 {
            let period = i64::from(self.period);
            let next = (milliseconds(self.position, self.rate) / period + 1) * period;
            ahead = ahead.min((frame_of(next) - self.position).max(1));
        }
        let ns = (ahead.saturating_mul(1_000_000_000) + self.rate - 1) / self.rate.max(1);
        Some((ns - now.saturating_sub(since)).max(1))
    }
}

/// Runs a function of the library with the lock let go, and `Destroy` waits for it: it is counted as running before the lock
/// is, so a `Destroy` that comes after sees it, and one that came before never lets it start.
fn call<'a>(object: &'a Object, mut core: MutexGuard<'a, Core>, run: impl FnOnce()) -> MutexGuard<'a, Core> {
    let me = std::thread::current().id();
    core.running.push(me);
    drop(core);
    run();
    let mut core = object.core();
    if let Some(at) = core.running.iter().position(|t| *t == me) {
        core.running.swap_remove(at);
    }
    object.changed.notify_all();
    core
}

type ObjectCallback = unsafe extern "C" fn(Itf, *const c_void, u32, Result, u32, *mut c_void);
type PlayCallback = unsafe extern "C" fn(Itf, *mut c_void, u32);
type QueueCallback = unsafe extern "C" fn(Itf, *mut c_void);

/// A player's thread: it asks for the library's callbacks in the order things happened, at the time they did.
fn run(object: Arc<Object>) {
    let mut core = object.core();
    while !core.destroyed {
        let now = time();
        let Some(p) = core.player.as_mut() else { return };
        p.advance(now);
        if let Some(event) = p.pending.pop_front() {
            let (handle, cb) = match event {
                Event::Buffer => (object.handle(Kind::Queue), p.on_buffer),
                Event::Play(_) => (object.handle(Kind::Play), p.on_play),
            };
            let Some((function, context)) = cb else { continue };
            core = call(&object, core, || {
                // SAFETY: the function and the context that the library gave; it is called with no lock held, and `Destroy` waits for it.
                unsafe {
                    match event {
                        Event::Buffer => std::mem::transmute::<usize, QueueCallback>(function)(handle, context as *mut c_void),
                        Event::Play(flag) => std::mem::transmute::<usize, PlayCallback>(function)(handle, context as *mut c_void, flag),
                    }
                }
            });
            continue;
        }
        core = match p.next(now) {
            Some(ns) => object.changed.wait_timeout(core, Duration::from_nanos(ns as u64)).unwrap_or_else(PoisonError::into_inner).0,
            None => object.changed.wait(core).unwrap_or_else(PoisonError::into_inner),
        };
    }
}

fn make(what: What, exposed: u8, player: Option<Player>, tables: [*const c_void; 7]) -> Arc<Object> {
    let object = Arc::new(Object {
        slots: Slots(tables),
        what,
        exposed,
        core: Mutex::new(Core {
            state: UNREALIZED,
            on_object: None,
            priority: 0,
            preemptible: 0,
            destroyed: false,
            counted: false,
            running: Vec::new(),
            player,
        }),
        changed: Condvar::new(),
    });
    registry(|r| {
        for kind in KINDS {
            if exposed & 1 << kind as u8 != 0 {
                r.insert(object.handle(kind) as usize, (Arc::clone(&object), kind));
            }
        }
    });
    object
}

/// What an object is told it has: the interfaces it is asked for, with those that come without being asked. `Err` for one that
/// is required and isn't there.
///
/// SAFETY: `ids` and `required` are arrays of `count` that the library made, or null with a count of 0.
unsafe fn chosen(what: What, count: u32, ids: *const *const c_void, required: *const u32) -> std::result::Result<u8, Result> {
    let (implicit, explicit) = what.offers();
    let mut mask = implicit.iter().fold(0u8, |m, k| m | 1 << *k as u8);
    if count == 0 {
        return Ok(mask);
    }
    if count > MOST_INTERFACES || ids.is_null() || required.is_null() {
        return Err(PARAMETER_INVALID);
    }
    let mut missing = false;
    for i in 0..count as usize {
        // SAFETY: the library's arrays, of `count`.
        let (iid, must) = unsafe { (ids.add(i).read(), required.add(i).read()) };
        if iid.is_null() {
            return Err(PARAMETER_INVALID);
        }
        let found = ids::number(iid).and_then(Kind::named).filter(|k| implicit.contains(k) || explicit.contains(k));
        match found {
            Some(k) => mask |= 1 << k as u8,
            None => missing |= must != 0,
        }
    }
    if missing { Err(FEATURE_UNSUPPORTED) } else { Ok(mask) }
}

macro_rules! tables {
    ($($kind:ident: $table:expr),* $(,)?) => {{
        let mut t = [std::ptr::null(); 7];
        $(t[Kind::$kind as usize] = std::ptr::from_ref(&$table).cast();)*
        t
    }};
}

/// The words of one object's interfaces, all of them, so that `GetInterface` has an address for each that is asked.
fn tables_of(what: What) -> [*const c_void; 7] {
    match what {
        What::Engine => tables!(Object: OBJECT, Engine: ENGINE),
        What::Mix => tables!(Object: OBJECT),
        What::Player => tables!(Object: OBJECT, Play: PLAY, Queue: QUEUE, Volume: VOLUME, Send: SEND, Config: CONFIG),
    }
}

/// Writes a handle where the library asked for one.
unsafe fn give(to: *mut *const c_void, object: Option<&Arc<Object>>) {
    // SAFETY: the library's place for it, checked not to be null by the caller.
    unsafe { to.write(object.map_or(std::ptr::null(), |o| o.handle(Kind::Object))) };
}

pub unsafe extern "C" fn create_engine(
    to: *mut *const c_void,
    count_options: u32,
    options: *const [u32; 2],
    count: u32,
    ids: *const *const c_void,
    required: *const u32,
) -> Result {
    if to.is_null() || count_options > 0 && options.is_null() {
        return PARAMETER_INVALID;
    }
    for i in 0..count_options as usize {
        // SAFETY: the library's array of `SLEngineOption`.
        let [feature, _] = unsafe { options.add(i).read() };
        // SL_ENGINEOPTION_THREADSAFE and SL_ENGINEOPTION_LOSSOFCONTROL; every call here is thread-safe, and nothing is ever lost.
        if !matches!(feature, 1 | 2) {
            return PARAMETER_INVALID;
        }
    }
    // SAFETY: the library's arrays.
    let exposed = match unsafe { chosen(What::Engine, count, ids, required) } {
        Ok(m) => m,
        Err(e) => {
            // SAFETY: the library's place.
            unsafe { give(to, None) };
            return e;
        }
    };
    let engine = make(What::Engine, exposed, None, tables_of(What::Engine));
    // SAFETY: as above.
    unsafe { give(to, Some(&engine)) };
    OK
}

pub unsafe extern "C" fn query_engine_count(to: *mut u32) -> Result {
    if to.is_null() {
        return PARAMETER_INVALID;
    }
    // SAFETY: the library's place.
    unsafe { to.write(supported(OBJECTID_ENGINE).map_or(0, |s| s.len() as u32)) };
    OK
}

pub unsafe extern "C" fn query_engine(index: u32, to: *mut *const c_void) -> Result {
    // SAFETY: the library's place.
    unsafe { interface_at(OBJECTID_ENGINE, index, to) }
}

/// The interfaces of an object ID, or `None`.
fn supported(object_id: u32) -> Option<Vec<usize>> {
    let what = match object_id {
        OBJECTID_ENGINE => What::Engine,
        OBJECTID_OUTPUTMIX => What::Mix,
        OBJECTID_AUDIOPLAYER => What::Player,
        _ => return None,
    };
    let (implicit, explicit) = what.offers();
    Some(implicit.iter().chain(explicit).map(|k| k.number()).collect())
}

unsafe fn interface_at(object_id: u32, index: u32, to: *mut *const c_void) -> Result {
    if to.is_null() {
        return PARAMETER_INVALID;
    }
    let Some(list) = supported(object_id) else { return FEATURE_UNSUPPORTED };
    let Some(&number) = list.get(index as usize) else { return PARAMETER_INVALID };
    // SAFETY: the library's place.
    unsafe { to.write(ids::pointer(number)) };
    OK
}

// The interfaces of an object, each a table of functions of the NDK's order.

#[repr(C)]
struct ObjectTable {
    realize: unsafe extern "C" fn(Itf, u32) -> Result,
    resume: unsafe extern "C" fn(Itf, u32) -> Result,
    get_state: unsafe extern "C" fn(Itf, *mut u32) -> Result,
    get_interface: unsafe extern "C" fn(Itf, *const c_void, *mut *const c_void) -> Result,
    register_callback: unsafe extern "C" fn(Itf, Option<ObjectCallback>, *const c_void) -> Result,
    abort: unsafe extern "C" fn(Itf),
    destroy: unsafe extern "C" fn(Itf),
    set_priority: unsafe extern "C" fn(Itf, i32, u32) -> Result,
    get_priority: unsafe extern "C" fn(Itf, *mut i32, *mut u32) -> Result,
    set_loss: unsafe extern "C" fn(Itf, i16, *mut c_void, u32) -> Result,
}
static OBJECT: ObjectTable =
    ObjectTable { realize, resume, get_state, get_interface, register_callback, abort, destroy, set_priority, get_priority, set_loss };

unsafe extern "C" fn realize(this: Itf, asynchronous: u32) -> Result {
    let Some(o) = find(this, Kind::Object) else { return PARAMETER_INVALID };
    let mut core = o.core();
    if core.state != UNREALIZED {
        return PRECONDITIONS_VIOLATED;
    }
    if o.what == What::Player {
        if PLAYERS.fetch_add(1, Ordering::SeqCst) >= MOST_PLAYERS {
            PLAYERS.fetch_sub(1, Ordering::SeqCst);
            return RESOURCE_ERROR;
        }
        let thread = Arc::clone(&o);
        // The name of a phone's own.
        if std::thread::Builder::new().name("AudioTrack".into()).spawn(move || run(thread)).is_err() {
            PLAYERS.fetch_sub(1, Ordering::SeqCst);
            return RESOURCE_ERROR;
        }
        core.counted = true;
    }
    core.state = REALIZED;
    let on_object = core.on_object;
    drop(core);
    if let Some((function, context)) = on_object.filter(|_| asynchronous != 0) {
        let object = Arc::clone(&o);
        // Done already; the library hears of it on a thread of its own, as it would of one that took time.
        let _ = std::thread::Builder::new().name("OpenSLES".into()).spawn(move || {
            let core = object.core();
            if core.destroyed {
                return;
            }
            drop(call(&object, core, || {
                // SAFETY: the function and the context that the library gave, called with no lock held.
                unsafe {
                    std::mem::transmute::<usize, ObjectCallback>(function)(
                        object.handle(Kind::Object),
                        context as *const c_void,
                        2,
                        OK,
                        0,
                        std::ptr::null_mut(),
                    );
                }
            }));
        });
    }
    OK
}

/// Nothing is ever suspended.
unsafe extern "C" fn abort(_this: Itf) {}

unsafe extern "C" fn resume(this: Itf, _asynchronous: u32) -> Result {
    if find(this, Kind::Object).is_none() { PARAMETER_INVALID } else { PRECONDITIONS_VIOLATED }
}

unsafe extern "C" fn get_state(this: Itf, to: *mut u32) -> Result {
    let Some(o) = find(this, Kind::Object) else { return PARAMETER_INVALID };
    if to.is_null() {
        return PARAMETER_INVALID;
    }
    // SAFETY: the library's place.
    unsafe { to.write(o.core().state) };
    OK
}

unsafe extern "C" fn get_interface(this: Itf, iid: *const c_void, to: *mut *const c_void) -> Result {
    let Some(o) = find(this, Kind::Object) else { return PARAMETER_INVALID };
    if to.is_null() || iid.is_null() {
        return PARAMETER_INVALID;
    }
    let found = ids::number(iid).and_then(Kind::named).filter(|k| o.has(*k));
    // SAFETY: the library's place; null for an interface that isn't there.
    unsafe { to.write(found.map_or(std::ptr::null(), |k| o.handle(k))) };
    if found.is_some() { OK } else { FEATURE_UNSUPPORTED }
}

unsafe extern "C" fn register_callback(this: Itf, callback: Option<ObjectCallback>, context: *const c_void) -> Result {
    let Some(o) = find(this, Kind::Object) else { return PARAMETER_INVALID };
    o.core().on_object = callback.map(|f| (f as usize, context as usize));
    OK
}

/// What is destroyed stops: its interfaces are no longer anyone's, its thread ends, and no callback is running when this
/// returns, unless it is the one that asked (a callback may destroy its own player).
unsafe extern "C" fn destroy(this: Itf) {
    let Some(o) = find(this, Kind::Object) else { return };
    registry(|r| r.retain(|_, (other, _)| !Arc::ptr_eq(other, &o)));
    let me = std::thread::current().id();
    let mut core = o.core();
    core.destroyed = true;
    core.state = UNREALIZED;
    if let Some(p) = core.player.as_mut() {
        p.pending.clear();
        p.queue.clear();
        p.since = None;
    }
    if std::mem::take(&mut core.counted) {
        PLAYERS.fetch_sub(1, Ordering::SeqCst);
    }
    o.changed.notify_all();
    while core.running.iter().any(|t| *t != me) {
        core = o.changed.wait(core).unwrap_or_else(PoisonError::into_inner);
    }
}

unsafe extern "C" fn set_priority(this: Itf, priority: i32, preemptible: u32) -> Result {
    let Some(o) = find(this, Kind::Object) else { return PARAMETER_INVALID };
    let mut core = o.core();
    (core.priority, core.preemptible) = (priority, u32::from(preemptible != 0));
    OK
}

unsafe extern "C" fn get_priority(this: Itf, priority: *mut i32, preemptible: *mut u32) -> Result {
    let Some(o) = find(this, Kind::Object) else { return PARAMETER_INVALID };
    if priority.is_null() || preemptible.is_null() {
        return PARAMETER_INVALID;
    }
    let core = o.core();
    // SAFETY: the library's places.
    unsafe {
        priority.write(core.priority);
        preemptible.write(core.preemptible);
    }
    OK
}

/// Nothing is ever lost, so no interface is registered to be told of it.
unsafe extern "C" fn set_loss(this: Itf, count: i16, ids: *mut c_void, _enabled: u32) -> Result {
    if find(this, Kind::Object).is_none() || count < 0 || count > 0 && ids.is_null() {
        return PARAMETER_INVALID;
    }
    if count == 0 { OK } else { FEATURE_UNSUPPORTED }
}

// The engine.

#[repr(C)]
struct EngineTable {
    led: unsafe extern "C" fn(Itf, *mut *const c_void, u32, u32, *const *const c_void, *const u32) -> Result,
    vibra: unsafe extern "C" fn(Itf, *mut *const c_void, u32, u32, *const *const c_void, *const u32) -> Result,
    player: unsafe extern "C" fn(
        Itf,
        *mut *const c_void,
        *const [*const c_void; 2],
        *const [*const c_void; 2],
        u32,
        *const *const c_void,
        *const u32,
    ) -> Result,
    recorder: unsafe extern "C" fn(
        Itf,
        *mut *const c_void,
        *const [*const c_void; 2],
        *const [*const c_void; 2],
        u32,
        *const *const c_void,
        *const u32,
    ) -> Result,
    midi: unsafe extern "C" fn(
        Itf,
        *mut *const c_void,
        *const c_void,
        *const c_void,
        *const c_void,
        *const c_void,
        *const c_void,
        u32,
        *const *const c_void,
        *const u32,
    ) -> Result,
    listener: unsafe extern "C" fn(Itf, *mut *const c_void, u32, *const *const c_void, *const u32) -> Result,
    group: unsafe extern "C" fn(Itf, *mut *const c_void, u32, *const *const c_void, *const u32) -> Result,
    mix: unsafe extern "C" fn(Itf, *mut *const c_void, u32, *const *const c_void, *const u32) -> Result,
    metadata: unsafe extern "C" fn(Itf, *mut *const c_void, *const c_void, u32, *const *const c_void, *const u32) -> Result,
    extension: unsafe extern "C" fn(Itf, *mut *const c_void, *const c_void, u32, u32, *const *const c_void, *const u32) -> Result,
    count_interfaces: unsafe extern "C" fn(Itf, u32, *mut u32) -> Result,
    interface: unsafe extern "C" fn(Itf, u32, u32, *mut *const c_void) -> Result,
    count_extensions: unsafe extern "C" fn(Itf, *mut u32) -> Result,
    extension_name: unsafe extern "C" fn(Itf, u32, *mut u8, *mut i16) -> Result,
    is_extension: unsafe extern "C" fn(Itf, *const u8, *mut u32) -> Result,
}
static ENGINE: EngineTable = EngineTable {
    led: unsupported_device,
    vibra: unsupported_device,
    player: create_player,
    recorder: create_recorder,
    midi: unsupported_midi,
    listener: unsupported_other,
    group: unsupported_other,
    mix: create_mix,
    metadata: unsupported_metadata,
    extension: unsupported_extension,
    count_interfaces: engine_count,
    interface: engine_interface,
    count_extensions: engine_extensions,
    extension_name: engine_extension_name,
    is_extension: engine_is_extension,
};

/// The engine that a call is made on, which is realized: none otherwise, with the result to give. A place for the new object
/// is cleared on the way.
unsafe fn engine_of(this: Itf, to: *mut *const c_void) -> std::result::Result<Arc<Object>, Result> {
    let Some(engine) = find(this, Kind::Engine) else { return Err(PARAMETER_INVALID) };
    if to.is_null() {
        return Err(PARAMETER_INVALID);
    }
    // SAFETY: the library's place.
    unsafe { give(to, None) };
    if engine.core().state != REALIZED {
        return Err(PRECONDITIONS_VIOLATED);
    }
    Ok(engine)
}

/// A kind of object that there is none of on this phone: LEDs and vibrators, MIDI, 3D, metadata and extensions.
unsafe extern "C" fn unsupported_device(
    this: Itf,
    to: *mut *const c_void,
    _id: u32,
    _n: u32,
    _ids: *const *const c_void,
    _r: *const u32,
) -> Result {
    // SAFETY: the library's place.
    unsafe { engine_of(this, to) }.map_or_else(|e| e, |_| FEATURE_UNSUPPORTED)
}
unsafe extern "C" fn unsupported_other(this: Itf, to: *mut *const c_void, _n: u32, _ids: *const *const c_void, _r: *const u32) -> Result {
    // SAFETY: as above.
    unsafe { engine_of(this, to) }.map_or_else(|e| e, |_| FEATURE_UNSUPPORTED)
}
#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn unsupported_midi(
    this: Itf,
    to: *mut *const c_void,
    _a: *const c_void,
    _b: *const c_void,
    _c: *const c_void,
    _d: *const c_void,
    _e: *const c_void,
    _n: u32,
    _ids: *const *const c_void,
    _r: *const u32,
) -> Result {
    // SAFETY: as above.
    unsafe { engine_of(this, to) }.map_or_else(|e| e, |_| FEATURE_UNSUPPORTED)
}
unsafe extern "C" fn unsupported_metadata(
    this: Itf,
    to: *mut *const c_void,
    _s: *const c_void,
    _n: u32,
    _ids: *const *const c_void,
    _r: *const u32,
) -> Result {
    // SAFETY: as above.
    unsafe { engine_of(this, to) }.map_or_else(|e| e, |_| FEATURE_UNSUPPORTED)
}
unsafe extern "C" fn unsupported_extension(
    this: Itf,
    to: *mut *const c_void,
    _p: *const c_void,
    _id: u32,
    _n: u32,
    _ids: *const *const c_void,
    _r: *const u32,
) -> Result {
    // SAFETY: as above.
    unsafe { engine_of(this, to) }.map_or_else(|e| e, |_| FEATURE_UNSUPPORTED)
}

unsafe extern "C" fn create_mix(this: Itf, to: *mut *const c_void, count: u32, ids: *const *const c_void, required: *const u32) -> Result {
    // SAFETY: the library's places and arrays.
    unsafe {
        if let Err(e) = engine_of(this, to) {
            return e;
        }
        let exposed = match chosen(What::Mix, count, ids, required) {
            Ok(m) => m,
            Err(e) => return e,
        };
        give(to, Some(&make(What::Mix, exposed, None, tables_of(What::Mix))));
    }
    OK
}

/// A microphone isn't there. What a phone without one answers: the content can't be recorded.
unsafe extern "C" fn create_recorder(
    this: Itf,
    to: *mut *const c_void,
    source: *const [*const c_void; 2],
    sink: *const [*const c_void; 2],
    _count: u32,
    _ids: *const *const c_void,
    _required: *const u32,
) -> Result {
    // SAFETY: the library's place.
    if let Err(e) = unsafe { engine_of(this, to) } {
        return e;
    }
    if source.is_null() || sink.is_null() {
        return PARAMETER_INVALID;
    }
    CONTENT_UNSUPPORTED
}

/// How many channels a mask of speakers is for.
fn speakers(mask: u32) -> u32 {
    (mask & if mask & NO_PLACES != 0 { 0xff } else { 0x3_ffff }).count_ones()
}

/// Whether a phone can play a mask on two speakers: with front left and right when there is more than one channel, the
/// side and the back ones in pairs, and none above or between. No mask is the usual places of that many channels.
fn downmixes(mask: u32, channels: u32) -> bool {
    const FRONT: u32 = 3;
    const BACK: u32 = 0x30;
    const SIDE: u32 = 0x600;
    const NEVER: u32 = 0x3_f8c0;
    let whole = |pair: u32| mask & pair == 0 || mask & pair == pair;
    mask == 0 || mask & NO_PLACES != 0 || mask & NEVER == 0 && (channels == 1 || mask & FRONT == FRONT) && whole(BACK) && whole(SIDE)
}

/// The settings of a PCM format that is played here, or the result for one that isn't.
///
/// SAFETY: `format` is the library's `SLDataFormat_PCM` or `SLAndroidDataFormat_PCM_EX`, as its first word says.
unsafe fn pcm(format: *const u32) -> std::result::Result<(u32, i64, u32), Result> {
    if format.is_null() {
        return Err(PARAMETER_INVALID);
    }
    // SAFETY: the first word says what the rest is; `SLDataFormat_PCM` has seven words and the other eight.
    let (kind, words) = unsafe {
        let kind = format.read();
        (
            kind,
            match kind {
                FORMAT_PCM => format.cast::<[u32; 7]>().read().to_vec(),
                FORMAT_PCM_EX => format.cast::<[u32; 8]>().read().to_vec(),
                // MIME, and what the headers keep for later, are other content than sound as numbers.
                1 | 3 => return Err(CONTENT_UNSUPPORTED),
                _ => return Err(PARAMETER_INVALID),
            },
        )
    };
    let [_, channels, rate, bits, container, mask, endian] = words[..7] else { return Err(PARAMETER_INVALID) };
    let representation = words.get(7).copied().unwrap_or(1);
    if channels == 0 || rate == 0 {
        return Err(PARAMETER_INVALID);
    }
    if channels > MOST_CHANNELS || !RATES.contains(&rate) {
        return Err(CONTENT_UNSUPPORTED);
    }
    // Numbers without a sign are for 8 bits, with one for the rest, and a float has 32.
    let known = match container {
        8 => kind == FORMAT_PCM || representation == 2,
        16 | 24 => representation == 1,
        32 => matches!(representation, 1 | 3),
        _ => false,
    };
    if !known || bits == 0 || bits > container || mask != 0 && speakers(mask) != channels || !matches!(endian, 1 | 2) {
        return Err(PARAMETER_INVALID);
    }
    // The big end first, and a sample in a larger place, are formats that Android's players don't take.
    if endian != 2 || bits != container || !downmixes(mask, channels) {
        return Err(CONTENT_UNSUPPORTED);
    }
    Ok((channels, i64::from(rate / 1000), channels * container / 8))
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn create_player(
    this: Itf,
    to: *mut *const c_void,
    source: *const [*const c_void; 2],
    sink: *const [*const c_void; 2],
    count: u32,
    ids: *const *const c_void,
    required: *const u32,
) -> Result {
    // SAFETY: the library's places and structures, read as the headers say.
    unsafe {
        if let Err(e) = engine_of(this, to) {
            return e;
        }
        if source.is_null() || sink.is_null() {
            return PARAMETER_INVALID;
        }
        let [source_locator, source_format] = source.read();
        let [sink_locator, _] = sink.read();
        if source_locator.is_null() || sink_locator.is_null() {
            return PARAMETER_INVALID;
        }
        // The source: a queue that Android's functions fill, and sound as numbers.
        let [kind, buffers] = source_locator.cast::<[u32; 2]>().read();
        match kind {
            LOCATOR_SIMPLE_QUEUE | LOCATOR_QUEUE if !(1..=MOST_BUFFERS).contains(&buffers) => return PARAMETER_INVALID,
            LOCATOR_SIMPLE_QUEUE | LOCATOR_QUEUE => {}
            k if LOCATORS_NOT_HERE.contains(&k) => return FEATURE_UNSUPPORTED,
            _ => return PARAMETER_INVALID,
        }
        let (channels, rate, frame) = match pcm(source_format.cast()) {
            Ok(p) => p,
            Err(e) => return e,
        };
        // The sink: an output mix that is alive.
        let sink_kind = sink_locator.cast::<u32>().read();
        if sink_kind != LOCATOR_OUTPUTMIX {
            return if LOCATORS_NOT_HERE.contains(&sink_kind) || [LOCATOR_SIMPLE_QUEUE, LOCATOR_QUEUE].contains(&sink_kind) {
                FEATURE_UNSUPPORTED
            } else {
                PARAMETER_INVALID
            };
        }
        let mix = sink_locator.cast::<[*const c_void; 2]>().read()[1];
        if mix.is_null() || find(mix, Kind::Object).is_none_or(|m| m.what != What::Mix) {
            return PARAMETER_INVALID;
        }
        let exposed = match chosen(What::Player, count, ids, required) {
            Ok(m) => m,
            Err(e) => return e,
        };
        let player = Player {
            state: STOPPED,
            rate,
            channels,
            frame,
            most: buffers,
            queue: VecDeque::new(),
            head: 0,
            index: 0,
            position: 0,
            since: None,
            mask: 0,
            marker: None,
            period: 1000,
            pending: VecDeque::new(),
            on_buffer: None,
            on_play: None,
            muted: false,
            level: 0,
            stereo_on: false,
            stereo: 0,
            direct: -32768,
            stream: 3,
            performance: 0,
        };
        give(to, Some(&make(What::Player, exposed, Some(player), tables_of(What::Player))));
    }
    OK
}

unsafe extern "C" fn engine_count(this: Itf, object_id: u32, to: *mut u32) -> Result {
    if find(this, Kind::Engine).is_none() || to.is_null() {
        return PARAMETER_INVALID;
    }
    match supported(object_id) {
        // SAFETY: the library's place.
        Some(list) => unsafe { to.write(list.len() as u32) },
        None if is_object_id(object_id) => return FEATURE_UNSUPPORTED,
        None => return PARAMETER_INVALID,
    }
    OK
}

fn is_object_id(id: u32) -> bool {
    (0x1001..=0x100a).contains(&id)
}

unsafe extern "C" fn engine_interface(this: Itf, object_id: u32, index: u32, to: *mut *const c_void) -> Result {
    if find(this, Kind::Engine).is_none() {
        return PARAMETER_INVALID;
    }
    if supported(object_id).is_none() && !is_object_id(object_id) {
        return PARAMETER_INVALID;
    }
    // SAFETY: the library's place.
    unsafe { interface_at(object_id, index, to) }
}

/// There are none: no extension of Android's is announced.
unsafe extern "C" fn engine_extensions(this: Itf, to: *mut u32) -> Result {
    if find(this, Kind::Engine).is_none() || to.is_null() {
        return PARAMETER_INVALID;
    }
    // SAFETY: the library's place.
    unsafe { to.write(0) };
    OK
}

unsafe extern "C" fn engine_extension_name(this: Itf, _index: u32, _name: *mut u8, _length: *mut i16) -> Result {
    let _ = this;
    PARAMETER_INVALID
}

unsafe extern "C" fn engine_is_extension(this: Itf, name: *const u8, to: *mut u32) -> Result {
    if find(this, Kind::Engine).is_none() || name.is_null() || to.is_null() {
        return PARAMETER_INVALID;
    }
    // SAFETY: the library's place; no extension is there.
    unsafe { to.write(0) };
    OK
}

// The player's interfaces.

/// The player of an interface of a kind, and its state: `Err` with the result for an address that isn't one. With `ready`,
/// one that isn't realized is `SL_RESULT_PRECONDITIONS_VIOLATED`.
fn player_of(this: Itf, kind: Kind, ready: bool) -> std::result::Result<Arc<Object>, Result> {
    let o = find(this, kind).ok_or(PARAMETER_INVALID)?;
    if ready && o.core().state != REALIZED {
        return Err(PRECONDITIONS_VIOLATED);
    }
    Ok(o)
}

/// Runs `f` on a ready player, after the time that passed is played.
fn with_player(this: Itf, kind: Kind, ready: bool, f: impl FnOnce(&mut Player) -> Result) -> Result {
    let o = match player_of(this, kind, ready) {
        Ok(o) => o,
        Err(e) => return e,
    };
    let mut core = o.core();
    let Some(p) = core.player.as_mut() else { return PARAMETER_INVALID };
    p.advance(time());
    let answer = f(p);
    drop(core);
    o.changed.notify_all();
    answer
}

/// Writes a number where the library asked, or says it didn't.
unsafe fn put<T>(to: *mut T, value: T) -> Result {
    if to.is_null() {
        return PARAMETER_INVALID;
    }
    // SAFETY: the library's place.
    unsafe { to.write(value) };
    OK
}

#[repr(C)]
struct PlayTable {
    set_state: unsafe extern "C" fn(Itf, u32) -> Result,
    get_state: unsafe extern "C" fn(Itf, *mut u32) -> Result,
    duration: unsafe extern "C" fn(Itf, *mut u32) -> Result,
    position: unsafe extern "C" fn(Itf, *mut u32) -> Result,
    register_callback: unsafe extern "C" fn(Itf, Option<PlayCallback>, *mut c_void) -> Result,
    set_mask: unsafe extern "C" fn(Itf, u32) -> Result,
    get_mask: unsafe extern "C" fn(Itf, *mut u32) -> Result,
    set_marker: unsafe extern "C" fn(Itf, u32) -> Result,
    clear_marker: unsafe extern "C" fn(Itf) -> Result,
    get_marker: unsafe extern "C" fn(Itf, *mut u32) -> Result,
    set_period: unsafe extern "C" fn(Itf, u32) -> Result,
    get_period: unsafe extern "C" fn(Itf, *mut u32) -> Result,
}
static PLAY: PlayTable = PlayTable {
    set_state: play_set_state,
    get_state: play_get_state,
    duration: play_duration,
    position: play_position,
    register_callback: play_register,
    set_mask: play_set_mask,
    get_mask: play_get_mask,
    set_marker: play_set_marker,
    clear_marker: play_clear_marker,
    get_marker: play_get_marker,
    set_period: play_set_period,
    get_period: play_get_period,
};

unsafe extern "C" fn play_set_state(this: Itf, state: u32) -> Result {
    if !(STOPPED..=PLAYING).contains(&state) {
        return PARAMETER_INVALID;
    }
    with_player(this, Kind::Play, true, |p| {
        let now = time();
        match state {
            PLAYING if p.state != PLAYING => {
                p.state = PLAYING;
                p.since = (!p.queue.is_empty()).then_some(now);
            }
            PAUSED => (p.state, p.since) = (PAUSED, None),
            STOPPED => {
                // The first buffer starts again, and the position is the start.
                (p.state, p.since, p.position, p.head) = (STOPPED, None, 0, 0);
            }
            _ => {}
        }
        OK
    })
}

unsafe extern "C" fn play_get_state(this: Itf, to: *mut u32) -> Result {
    // SAFETY: the library's place.
    with_player(this, Kind::Play, false, |p| unsafe { put(to, p.state) })
}

/// A queue of buffers has no length that is known.
unsafe extern "C" fn play_duration(this: Itf, to: *mut u32) -> Result {
    // SAFETY: the library's place.
    with_player(this, Kind::Play, true, |_| unsafe { put(to, TIME_UNKNOWN) })
}

unsafe extern "C" fn play_position(this: Itf, to: *mut u32) -> Result {
    // SAFETY: the library's place.
    with_player(this, Kind::Play, true, |p| unsafe { put(to, milliseconds(p.position, p.rate) as u32) })
}

unsafe extern "C" fn play_register(this: Itf, callback: Option<PlayCallback>, context: *mut c_void) -> Result {
    with_player(this, Kind::Play, false, |p| {
        p.on_play = callback.map(|f| (f as usize, context as usize));
        OK
    })
}

unsafe extern "C" fn play_set_mask(this: Itf, mask: u32) -> Result {
    with_player(this, Kind::Play, false, |p| {
        if mask & !ALL_EVENTS != 0 {
            return PARAMETER_INVALID;
        }
        p.mask = mask;
        OK
    })
}

unsafe extern "C" fn play_get_mask(this: Itf, to: *mut u32) -> Result {
    // SAFETY: the library's place.
    with_player(this, Kind::Play, false, |p| unsafe { put(to, p.mask) })
}

unsafe extern "C" fn play_set_marker(this: Itf, ms: u32) -> Result {
    with_player(this, Kind::Play, false, |p| {
        p.marker = Some(ms);
        OK
    })
}

unsafe extern "C" fn play_clear_marker(this: Itf) -> Result {
    with_player(this, Kind::Play, false, |p| {
        p.marker = None;
        OK
    })
}

unsafe extern "C" fn play_get_marker(this: Itf, to: *mut u32) -> Result {
    // SAFETY: the library's place.
    with_player(this, Kind::Play, false, |p| unsafe { put(to, p.marker.unwrap_or(TIME_UNKNOWN)) })
}

unsafe extern "C" fn play_set_period(this: Itf, ms: u32) -> Result {
    with_player(this, Kind::Play, false, |p| {
        if ms == 0 {
            return PARAMETER_INVALID;
        }
        p.period = ms;
        OK
    })
}

unsafe extern "C" fn play_get_period(this: Itf, to: *mut u32) -> Result {
    // SAFETY: the library's place.
    with_player(this, Kind::Play, false, |p| unsafe { put(to, p.period) })
}

#[repr(C)]
struct QueueTable {
    enqueue: unsafe extern "C" fn(Itf, *const c_void, u32) -> Result,
    clear: unsafe extern "C" fn(Itf) -> Result,
    get_state: unsafe extern "C" fn(Itf, *mut [u32; 2]) -> Result,
    register_callback: unsafe extern "C" fn(Itf, Option<QueueCallback>, *mut c_void) -> Result,
}
static QUEUE: QueueTable =
    QueueTable { enqueue: queue_enqueue, clear: queue_clear, get_state: queue_state, register_callback: queue_register };

unsafe extern "C" fn queue_enqueue(this: Itf, buffer: *const c_void, size: u32) -> Result {
    with_player(this, Kind::Queue, true, |p| {
        // The sound isn't read: nobody hears it. What the library wrote stays its own.
        if buffer.is_null() || size == 0 {
            return PARAMETER_INVALID;
        }
        if p.queue.len() >= p.most as usize {
            return BUFFER_INSUFFICIENT;
        }
        if p.queue.is_empty() && p.state == PLAYING {
            p.since = Some(time());
        }
        p.queue.push_back(i64::from(size / p.frame.max(1)));
        OK
    })
}

/// What was queued is thrown away, and so is the count of what was used up; callbacks for what was already used up still come.
unsafe extern "C" fn queue_clear(this: Itf) -> Result {
    with_player(this, Kind::Queue, true, |p| {
        p.queue.clear();
        (p.head, p.index, p.since) = (0, 0, None);
        p.pending.retain(|e| !matches!(e, Event::Buffer));
        OK
    })
}

unsafe extern "C" fn queue_state(this: Itf, to: *mut [u32; 2]) -> Result {
    // SAFETY: the library's place for `SLAndroidSimpleBufferQueueState`.
    with_player(this, Kind::Queue, true, |p| unsafe { put(to, [p.queue.len() as u32, p.index]) })
}

unsafe extern "C" fn queue_register(this: Itf, callback: Option<QueueCallback>, context: *mut c_void) -> Result {
    with_player(this, Kind::Queue, true, |p| {
        // As Android has it: only a player that is stopped takes another.
        if p.state != STOPPED {
            return PRECONDITIONS_VIOLATED;
        }
        p.on_buffer = callback.map(|f| (f as usize, context as usize));
        OK
    })
}

#[repr(C)]
struct VolumeTable {
    set_level: unsafe extern "C" fn(Itf, i16) -> Result,
    get_level: unsafe extern "C" fn(Itf, *mut i16) -> Result,
    get_max: unsafe extern "C" fn(Itf, *mut i16) -> Result,
    set_mute: unsafe extern "C" fn(Itf, u32) -> Result,
    get_mute: unsafe extern "C" fn(Itf, *mut u32) -> Result,
    enable_stereo: unsafe extern "C" fn(Itf, u32) -> Result,
    is_stereo: unsafe extern "C" fn(Itf, *mut u32) -> Result,
    set_stereo: unsafe extern "C" fn(Itf, i16) -> Result,
    get_stereo: unsafe extern "C" fn(Itf, *mut i16) -> Result,
}
static VOLUME: VolumeTable = VolumeTable {
    set_level: volume_set,
    get_level: volume_get,
    get_max: volume_max,
    set_mute: mute_set,
    get_mute: mute_get,
    enable_stereo,
    is_stereo: stereo_is_on,
    set_stereo,
    get_stereo: stereo_get,
};

unsafe extern "C" fn volume_set(this: Itf, level: i16) -> Result {
    with_player(this, Kind::Volume, false, |p| {
        p.level = level;
        OK
    })
}
unsafe extern "C" fn volume_get(this: Itf, to: *mut i16) -> Result {
    // SAFETY: the library's place.
    with_player(this, Kind::Volume, false, |p| unsafe { put(to, p.level) })
}
/// `SL_MILLIBEL_MAX`.
unsafe extern "C" fn volume_max(this: Itf, to: *mut i16) -> Result {
    // SAFETY: the library's place.
    with_player(this, Kind::Volume, false, |_| unsafe { put(to, i16::MAX) })
}
unsafe extern "C" fn mute_set(this: Itf, mute: u32) -> Result {
    with_player(this, Kind::Volume, false, |p| {
        p.muted = mute != 0;
        OK
    })
}
unsafe extern "C" fn mute_get(this: Itf, to: *mut u32) -> Result {
    // SAFETY: the library's place.
    with_player(this, Kind::Volume, false, |p| unsafe { put(to, u32::from(p.muted)) })
}
unsafe extern "C" fn stereo_is_on(this: Itf, to: *mut u32) -> Result {
    // SAFETY: the library's place.
    with_player(this, Kind::Volume, false, |p| unsafe { put(to, u32::from(p.stereo_on)) })
}
unsafe extern "C" fn stereo_get(this: Itf, to: *mut i16) -> Result {
    // SAFETY: the library's place.
    with_player(this, Kind::Volume, false, |p| unsafe { put(to, p.stereo) })
}

/// A position between the speakers is for a source of one channel.
unsafe extern "C" fn enable_stereo(this: Itf, enable: u32) -> Result {
    with_player(this, Kind::Volume, false, |p| {
        if enable != 0 && p.channels != 1 {
            return FEATURE_UNSUPPORTED;
        }
        p.stereo_on = enable != 0;
        OK
    })
}

unsafe extern "C" fn set_stereo(this: Itf, position: i16) -> Result {
    with_player(this, Kind::Volume, false, |p| {
        if !(-1000..=1000).contains(&position) {
            return PARAMETER_INVALID;
        }
        if !p.stereo_on {
            return PRECONDITIONS_VIOLATED;
        }
        p.stereo = position;
        OK
    })
}

#[repr(C)]
struct SendTable {
    enable: unsafe extern "C" fn(Itf, *const c_void, u32, i16) -> Result,
    is_enabled: unsafe extern "C" fn(Itf, *const c_void, *mut u32) -> Result,
    set_direct: unsafe extern "C" fn(Itf, i16) -> Result,
    get_direct: unsafe extern "C" fn(Itf, *mut i16) -> Result,
    set_send: unsafe extern "C" fn(Itf, *const c_void, i16) -> Result,
    get_send: unsafe extern "C" fn(Itf, *const c_void, *mut i16) -> Result,
}
/// There is no effect on the output mix, so none can be sent to: its identifier names nothing there.
static SEND: SendTable = SendTable {
    enable: send_enable,
    is_enabled: send_is_enabled,
    set_direct: send_set_direct,
    get_direct: send_get_direct,
    set_send: send_set,
    get_send: send_get,
};

unsafe extern "C" fn send_enable(this: Itf, _effect: *const c_void, _enable: u32, _level: i16) -> Result {
    no_effect(this)
}
unsafe extern "C" fn send_is_enabled(this: Itf, _effect: *const c_void, _to: *mut u32) -> Result {
    no_effect(this)
}
unsafe extern "C" fn send_set(this: Itf, _effect: *const c_void, _level: i16) -> Result {
    no_effect(this)
}
unsafe extern "C" fn send_get(this: Itf, _effect: *const c_void, _to: *mut i16) -> Result {
    no_effect(this)
}
unsafe extern "C" fn send_set_direct(this: Itf, level: i16) -> Result {
    with_player(this, Kind::Send, false, |p| {
        p.direct = level;
        OK
    })
}
unsafe extern "C" fn send_get_direct(this: Itf, to: *mut i16) -> Result {
    // SAFETY: the library's place.
    with_player(this, Kind::Send, false, |p| unsafe { put(to, p.direct) })
}

fn no_effect(this: Itf) -> Result {
    with_player(this, Kind::Send, false, |_| PARAMETER_INVALID)
}

#[repr(C)]
struct ConfigTable {
    set: unsafe extern "C" fn(Itf, *const c_char, *const c_void, u32) -> Result,
    get: unsafe extern "C" fn(Itf, *const c_char, *mut u32, *mut c_void) -> Result,
    acquire_proxy: unsafe extern "C" fn(Itf, u32, *mut *const c_void) -> Result,
    release_proxy: unsafe extern "C" fn(Itf, u32) -> Result,
}
static CONFIG: ConfigTable = ConfigTable {
    set: config_set,
    get: config_get,
    // There is no Java object for a native player here.
    acquire_proxy: config_acquire,
    release_proxy: config_release,
};

unsafe extern "C" fn config_acquire(this: Itf, _kind: u32, _to: *mut *const c_void) -> Result {
    with_player(this, Kind::Config, false, |_| FEATURE_UNSUPPORTED)
}
unsafe extern "C" fn config_release(this: Itf, _kind: u32) -> Result {
    with_player(this, Kind::Config, false, |_| FEATURE_UNSUPPORTED)
}

const KEY_STREAM_TYPE: &[u8] = b"androidPlaybackStreamType";
const KEY_PERFORMANCE_MODE: &[u8] = b"androidPerformanceMode";

/// A setting before the player is realized: its stream type (`SL_ANDROID_STREAM_VOICE` to `NOTIFICATION`, 0 to 5) and its
/// performance mode (`NONE` to `POWER_SAVING`, 0 to 3), a number of four bytes each.
unsafe extern "C" fn config_set(this: Itf, key: *const c_char, value: *const c_void, size: u32) -> Result {
    if key.is_null() || value.is_null() {
        return PARAMETER_INVALID;
    }
    // SAFETY: a string that ends.
    let key = unsafe { CStr::from_ptr(key) }.to_bytes();
    let o = match player_of(this, Kind::Config, false) {
        Ok(o) => o,
        Err(e) => return e,
    };
    let mut core = o.core();
    if core.state != UNREALIZED {
        return PRECONDITIONS_VIOLATED;
    }
    let Some(p) = core.player.as_mut() else { return PARAMETER_INVALID };
    if size != 4 || ![KEY_STREAM_TYPE, KEY_PERFORMANCE_MODE].contains(&key) {
        return PARAMETER_INVALID;
    }
    // SAFETY: four bytes, as `size` says.
    let number = unsafe { value.cast::<i32>().read_unaligned() };
    if key == KEY_STREAM_TYPE {
        if !(0..=5).contains(&number) {
            return PARAMETER_INVALID;
        }
        p.stream = number;
    } else {
        if !(0..=3).contains(&number) {
            return PARAMETER_INVALID;
        }
        p.performance = number as u32;
    }
    OK
}

/// A setting: the size is answered, and the value too when the place the library gives for it is large enough.
unsafe extern "C" fn config_get(this: Itf, key: *const c_char, size: *mut u32, value: *mut c_void) -> Result {
    if key.is_null() || size.is_null() {
        return PARAMETER_INVALID;
    }
    // SAFETY: a string that ends.
    let key = unsafe { CStr::from_ptr(key) }.to_bytes();
    let mut number = 0;
    let result = with_player(this, Kind::Config, false, |p| {
        match key {
            k if k == KEY_STREAM_TYPE => number = p.stream,
            k if k == KEY_PERFORMANCE_MODE => number = p.performance as i32,
            _ => return PARAMETER_INVALID,
        }
        OK
    });
    if result != OK {
        return result;
    }
    // SAFETY: the library's places: the size, and the value if there is room for four bytes where it says.
    unsafe {
        let room = size.read();
        size.write(4);
        if value.is_null() {
            return OK;
        }
        if room < 4 {
            return BUFFER_INSUFFICIENT;
        }
        value.cast::<i32>().write_unaligned(number);
    }
    OK
}
