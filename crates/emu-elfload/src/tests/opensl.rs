//! OpenSL ES, called by name and through its tables of functions as a library's code would call them: the answers of each
//! state, the order and the time of the callbacks, a player destroyed while it plays, and what a bad argument gets.

use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

type P = *const c_void;

const OK: u32 = 0;
const PRECONDITIONS: u32 = 1;
const INVALID: u32 = 2;
const RESOURCE: u32 = 4;
const INSUFFICIENT: u32 = 7;
const CONTENT: u32 = 9;
const UNSUPPORTED: u32 = 12;

/// The players are few at a time (32), so the tests of them take turns.
fn alone() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn symbol(name: &CStr) -> Option<usize> {
    crate::bionic::find(name).map(|at| at as usize)
}

macro_rules! f {
    ($name:literal, fn($($t:ty),*) $(-> $r:ty)?) => {{
        let at = symbol($name).unwrap_or_else(|| panic!("{:?} isn't there", $name));
        std::mem::transmute::<usize, unsafe extern "C" fn($($t),*) $(-> $r)?>(at)
    }};
}

/// An interface identifier, as a library reads `SL_IID_<name>`: the pointer the symbol holds.
fn iid(name: &str) -> P {
    let at = symbol(&std::ffi::CString::new(format!("SL_IID_{name}")).unwrap()).unwrap_or_else(|| panic!("{name}"));
    // SAFETY: the symbol is a pointer.
    unsafe { *(at as *const P) }
}

/// The function at a place of a table of functions that a handle points to.
fn entry(handle: P, index: usize) -> usize {
    // SAFETY: a handle of this crate's: a word that holds the address of a table of functions.
    unsafe { *(*(handle as *const *const usize)).add(index) }
}

macro_rules! call {
    ($handle:expr, $index:expr, fn($($t:ty),*) $(-> $r:ty)? $(, $a:expr)*) => {{
        let h: P = $handle;
        // SAFETY: a function of the table of this interface, with the arguments of its type.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(P $(, $t)*) $(-> $r)?>(entry(h, $index))(h $(, $a)*) }
    }};
}

// Places in the tables.
const REALIZE: usize = 0;
const RESUME: usize = 1;
const GET_STATE: usize = 2;
const GET_INTERFACE: usize = 3;
const REGISTER: usize = 4;
const DESTROY: usize = 6;
const SET_PRIORITY: usize = 7;
const GET_PRIORITY: usize = 8;
const SET_LOSS: usize = 9;

fn engine_with(ids: &[P], required: &[u32]) -> Result<P, u32> {
    let mut engine: P = std::ptr::dangling();
    // SAFETY: the library's function and arrays of the counts it is given.
    let answer = unsafe {
        f!(c"slCreateEngine", fn(*mut P, u32, *const [u32; 2], u32, *const P, *const u32) -> u32)(
            &mut engine,
            0,
            std::ptr::null(),
            ids.len() as u32,
            ids.as_ptr(),
            required.as_ptr(),
        )
    };
    if answer == OK { Ok(engine) } else { Err(answer) }
}

/// A realized engine and its interface.
fn engine() -> (P, P) {
    let engine = engine_with(&[iid("ENGINE")], &[1]).unwrap();
    assert_eq!(call!(engine, REALIZE, fn(u32) -> u32, 0), OK);
    (engine, interface(engine, "ENGINE").unwrap())
}

fn interface(object: P, name: &str) -> Result<P, u32> {
    let mut to: P = std::ptr::dangling();
    let answer = call!(object, GET_INTERFACE, fn(P, *mut P) -> u32, iid(name), &mut to);
    if answer == OK {
        Ok(to)
    } else {
        assert!(to.is_null(), "{name}: nothing is written but a null");
        Err(answer)
    }
}

/// An output mix of an engine, realized.
fn mix(engine: P) -> P {
    let engine = interface(engine, "ENGINE").unwrap();
    let mut to: P = std::ptr::null();
    assert_eq!(call!(engine, 7, fn(*mut P, u32, *const P, *const u32) -> u32, &mut to, 0, std::ptr::null(), std::ptr::null()), OK);
    assert_eq!(call!(to, REALIZE, fn(u32) -> u32, 0), OK);
    to
}

#[repr(C)]
struct Queue {
    kind: u32,
    buffers: u32,
}
#[repr(C)]
struct Output {
    kind: u32,
    mix: P,
}
#[repr(C)]
struct Pcm {
    kind: u32,
    channels: u32,
    rate: u32,
    bits: u32,
    container: u32,
    mask: u32,
    endian: u32,
}
#[repr(C)]
struct Source {
    locator: *const c_void,
    format: *const c_void,
}

const SIMPLE_QUEUE: u32 = 0x8000_07bd;
const OUTPUT_MIX: u32 = 4;

fn mono16(rate: u32) -> Pcm {
    Pcm { kind: 2, channels: 1, rate, bits: 16, container: 16, mask: 0, endian: 2 }
}

fn make_player(engine: P, source: &Source, sink: &Source, ids: &[&str], required: &[u32]) -> Result<P, u32> {
    let ids: Vec<P> = ids.iter().map(|n| iid(n)).collect();
    let mut to: P = std::ptr::dangling();
    let answer = call!(
        engine,
        2,
        fn(*mut P, *const Source, *const Source, u32, *const P, *const u32) -> u32,
        &mut to,
        source,
        sink,
        ids.len() as u32,
        ids.as_ptr(),
        required.as_ptr()
    );
    if answer == OK {
        Ok(to)
    } else {
        assert!(to.is_null());
        Err(answer)
    }
}

/// A player of mono 16-bit sound with `buffers` places, its interfaces, not yet realized.
fn player_with(engine: P, mix: P, rate: u32, buffers: u32) -> P {
    let (queue, out, pcm) = (Queue { kind: SIMPLE_QUEUE, buffers }, Output { kind: OUTPUT_MIX, mix }, mono16(rate));
    let (source, sink) = (
        Source { locator: (&raw const queue).cast(), format: (&raw const pcm).cast() },
        Source { locator: (&raw const out).cast(), format: std::ptr::null() },
    );
    make_player(
        interface(engine, "ENGINE").unwrap(),
        &source,
        &sink,
        &["ANDROIDSIMPLEBUFFERQUEUE", "VOLUME", "ANDROIDCONFIGURATION", "EFFECTSEND"],
        &[1, 0, 0, 0],
    )
    .unwrap()
}

fn realized(engine: P, mix: P, rate: u32, buffers: u32) -> P {
    let player = player_with(engine, mix, rate, buffers);
    assert_eq!(call!(player, REALIZE, fn(u32) -> u32, 0), OK);
    player
}

// Play: 0 set state, 1 get state, 2 duration, 3 position, 4 register, 5 set mask, 6 get mask, 7 set marker, 8 clear marker,
// 9 get marker, 10 set period, 11 get period. Queue: 0 enqueue, 1 clear, 2 state, 3 register.
fn set_state(play: P, state: u32) -> u32 {
    call!(play, 0, fn(u32) -> u32, state)
}
fn play_state(play: P) -> u32 {
    let mut s = 99;
    assert_eq!(call!(play, 1, fn(*mut u32) -> u32, &mut s), OK);
    s
}
fn position(play: P) -> u32 {
    let mut s = 99;
    assert_eq!(call!(play, 3, fn(*mut u32) -> u32, &mut s), OK);
    s
}
fn enqueue(queue: P, frames: u32) -> u32 {
    // Sixteen-bit mono: two bytes a frame. What is in the buffer isn't read.
    static SOUND: [u8; 1 << 16] = [0; 1 << 16];
    call!(queue, 0, fn(*const c_void, u32) -> u32, SOUND.as_ptr().cast(), frames * 2)
}
fn queue_state(queue: P) -> [u32; 2] {
    let mut s = [99; 2];
    assert_eq!(call!(queue, 2, fn(*mut [u32; 2]) -> u32, &mut s), OK);
    s
}
fn destroy(object: P) {
    call!(object, DESTROY, fn());
}

/// What the library's callbacks saw.
#[derive(Default)]
struct Log {
    seen: Mutex<Vec<(&'static str, ThreadId, Instant)>>,
    destroy_me: Mutex<Option<usize>>,
    slow: AtomicBool,
    finished: AtomicU32,
}

impl Log {
    fn new() -> (Arc<Log>, *mut c_void) {
        let log = Arc::new(Log::default());
        let context = Arc::into_raw(Arc::clone(&log)) as *mut c_void;
        (log, context)
    }
    fn what(&self) -> Vec<&'static str> {
        self.seen.lock().unwrap().iter().map(|e| e.0).collect()
    }
    fn wait_for(&self, n: usize, long: Duration) {
        let end = Instant::now() + long;
        while self.seen.lock().unwrap().len() < n && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// The library's callback of a buffer queue: `context` is a `Log` that it records in.
extern "C" fn on_buffer(_queue: P, context: *mut c_void) {
    // SAFETY: the `Log` of `Log::new`, which is never freed.
    let log = unsafe { &*(context as *const Log) };
    log.seen.lock().unwrap().push(("buffer", std::thread::current().id(), Instant::now()));
    if log.slow.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(150));
        log.finished.fetch_add(1, Ordering::SeqCst);
    }
    let me = log.destroy_me.lock().unwrap().take();
    if let Some(player) = me {
        destroy(player as P);
        log.finished.fetch_add(1, Ordering::SeqCst);
    }
}

extern "C" fn on_play(_play: P, context: *mut c_void, event: u32) {
    // SAFETY: as above.
    let log = unsafe { &*(context as *const Log) };
    let name = match event {
        2 => "marker",
        4 => "position",
        _ => "other",
    };
    log.seen.lock().unwrap().push((name, std::thread::current().id(), Instant::now()));
}

#[test]
fn every_interface_identifier_of_the_headers_is_there_and_each_is_its_own() {
    let _alone = alone();
    let names = crate::opensl_ids::NAMES;
    assert_eq!(names.len(), 53);
    let mut seen = std::collections::HashSet::new();
    for name in names {
        let name = std::str::from_utf8(name).unwrap();
        assert!(seen.insert(iid(name) as usize), "{name}");
    }
    for name in [
        "OBJECT",
        "ENGINE",
        "PLAY",
        "ANDROIDSIMPLEBUFFERQUEUE",
        "VOLUME",
        "ANDROIDCONFIGURATION",
        "EFFECTSEND",
        "BUFFERQUEUE",
        "RECORD",
        "NULL",
    ] {
        assert!(!iid(name).is_null());
    }
    assert!(symbol(c"SL_IID_NOT_AN_INTERFACE").is_none());
}

#[test]
fn an_engine_is_made_realized_and_gives_its_interface() {
    let _alone = alone();
    let engine = engine_with(&[], &[]).unwrap();
    let mut state = 0;
    assert_eq!(call!(engine, GET_STATE, fn(*mut u32) -> u32, &mut state), OK);
    assert_eq!(state, 1);
    // An interface that comes with the engine is there before it is realized; it can't make anything yet.
    let itf = interface(engine, "ENGINE").unwrap();
    let mut to: P = std::ptr::dangling();
    assert_eq!(call!(itf, 7, fn(*mut P, u32, *const P, *const u32) -> u32, &mut to, 0, std::ptr::null(), std::ptr::null()), PRECONDITIONS);
    assert!(to.is_null(), "a place for an object is cleared whatever the answer");
    assert_eq!(call!(engine, REALIZE, fn(u32) -> u32, 0), OK);
    assert_eq!(call!(engine, GET_STATE, fn(*mut u32) -> u32, &mut state), OK);
    assert_eq!(state, 2);
    assert_eq!(call!(engine, REALIZE, fn(u32) -> u32, 0), PRECONDITIONS);
    assert_eq!(call!(engine, RESUME, fn(u32) -> u32, 0), PRECONDITIONS, "nothing is suspended");
    assert_eq!(interface(engine, "OBJECT").unwrap(), engine);
    // Not an engine's, and not given: null, `SL_RESULT_FEATURE_UNSUPPORTED`.
    assert_eq!(interface(engine, "PLAY"), Err(UNSUPPORTED));
    assert_eq!(interface(engine, "ENGINECAPABILITIES"), Err(UNSUPPORTED));
    destroy(engine);
}

#[test]
fn an_engine_asked_for_what_it_hasnt_says_so_only_when_it_is_required() {
    let _alone = alone();
    let (caps, threads) = (iid("ENGINECAPABILITIES"), iid("THREADSYNC"));
    assert_eq!(engine_with(&[caps, iid("ENGINE")], &[1, 1]).err(), Some(UNSUPPORTED));
    let engine = engine_with(&[caps, threads, iid("ENGINE")], &[0, 0, 1]).unwrap();
    assert_eq!(interface(engine, "THREADSYNC"), Err(UNSUPPORTED));
    assert!(interface(engine, "ENGINE").is_ok());
    // The same asked of a place that is null, a count with no array, and an option that isn't one.
    // SAFETY: the library's function: the nulls are the point.
    unsafe {
        let create = f!(c"slCreateEngine", fn(*mut P, u32, *const [u32; 2], u32, *const P, *const u32) -> u32);
        let mut e: P = std::ptr::null();
        assert_eq!(create(std::ptr::null_mut(), 0, std::ptr::null(), 0, std::ptr::null(), std::ptr::null()), INVALID);
        assert_eq!(create(&mut e, 1, std::ptr::null(), 0, std::ptr::null(), std::ptr::null()), INVALID);
        assert_eq!(create(&mut e, 0, std::ptr::null(), 1, std::ptr::null(), std::ptr::null()), INVALID);
        assert_eq!(create(&mut e, 1, &[9, 0], 0, std::ptr::null(), std::ptr::null()), INVALID);
        assert_eq!(
            create(&mut e, 2, [[1, 1], [2, 0]].as_ptr(), 0, std::ptr::null(), std::ptr::null()),
            OK,
            "thread-safe and loss of control"
        );
        destroy(e);
        let ids = [std::ptr::null()];
        assert_eq!(create(&mut e, 0, std::ptr::null(), 1, ids.as_ptr(), [0u32].as_ptr()), INVALID, "a null identifier");
        assert_eq!(create(&mut e, 0, std::ptr::null(), 1000, ids.as_ptr(), [0u32].as_ptr()), INVALID, "more than anyone asks for");
    }
    destroy(engine);
}

#[test]
fn what_is_not_an_object_or_is_destroyed_is_refused_not_followed() {
    let _alone = alone();
    let (engine, _) = engine();
    let realize = entry(engine, REALIZE);
    let get_state = entry(engine, GET_STATE);
    let destroy_fn = entry(engine, DESTROY);
    // A word of the library's own that holds some address.
    let fake = [0usize; 2];
    let fake_handle: P = fake.as_ptr().cast();
    // SAFETY: the functions of the table; the handles are what they refuse.
    unsafe {
        let realize = std::mem::transmute::<usize, unsafe extern "C" fn(P, u32) -> u32>(realize);
        let get_state = std::mem::transmute::<usize, unsafe extern "C" fn(P, *mut u32) -> u32>(get_state);
        assert_eq!(realize(fake_handle, 0), INVALID);
        assert_eq!(realize(std::ptr::null(), 0), INVALID);
        let mut s = 0;
        assert_eq!(get_state(engine, &mut s), OK);
        let itf = interface(engine, "ENGINE").unwrap();
        // An engine's interface isn't an object, and an object isn't an engine interface.
        assert_eq!(get_state(itf, &mut s), INVALID);
        let destroy_it = std::mem::transmute::<usize, unsafe extern "C" fn(P)>(destroy_fn);
        destroy_it(engine);
        assert_eq!(get_state(engine, &mut s), INVALID, "destroyed");
        assert_eq!(get_state(itf, &mut s), INVALID);
    }
    // Twice, and a null, are nothing.
    // SAFETY: `Destroy` of the table, which looks the handle up and finds none.
    unsafe {
        let destroy_it = std::mem::transmute::<usize, unsafe extern "C" fn(P)>(destroy_fn);
        destroy_it(engine);
        destroy_it(std::ptr::null());
    }
}

#[test]
fn an_object_keeps_its_priority_and_a_callback_for_an_asynchronous_realize_comes_on_a_thread() {
    let _alone = alone();
    let engine = engine_with(&[], &[]).unwrap();
    let (mut priority, mut preempt) = (7, 7);
    assert_eq!(call!(engine, SET_PRIORITY, fn(i32, u32) -> u32, -5, 1), OK);
    assert_eq!(call!(engine, GET_PRIORITY, fn(*mut i32, *mut u32) -> u32, &mut priority, &mut preempt), OK);
    assert_eq!((priority, preempt), (-5, 1));
    assert_eq!(call!(engine, GET_PRIORITY, fn(*mut i32, *mut u32) -> u32, std::ptr::null_mut(), &mut preempt), INVALID);
    assert_eq!(call!(engine, SET_LOSS, fn(i16, *mut c_void, u32) -> u32, 0, std::ptr::null_mut(), 1), OK);
    assert_eq!(call!(engine, SET_LOSS, fn(i16, *mut c_void, u32) -> u32, 1, std::ptr::null_mut(), 1), INVALID);
    assert_eq!(call!(engine, SET_LOSS, fn(i16, *mut c_void, u32) -> u32, 1, (&raw mut priority).cast(), 1), UNSUPPORTED);

    static EVENTS: Mutex<Vec<(u32, u32, u32, ThreadId)>> = Mutex::new(Vec::new());
    extern "C" fn told(_o: P, _context: *const c_void, event: u32, result: u32, param: u32, itf: *mut c_void) {
        assert!(itf.is_null());
        EVENTS.lock().unwrap().push((event, result, param, std::thread::current().id()));
    }
    let callback: extern "C" fn(P, *const c_void, u32, u32, u32, *mut c_void) = told;
    assert_eq!(call!(engine, REGISTER, fn(usize, *const c_void) -> u32, callback as usize, std::ptr::null()), OK);
    assert_eq!(call!(engine, REALIZE, fn(u32) -> u32, 1), OK);
    let end = Instant::now() + Duration::from_secs(5);
    while EVENTS.lock().unwrap().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(2));
    }
    let events = EVENTS.lock().unwrap().clone();
    // SL_OBJECT_EVENT_ASYNC_TERMINATION, success, and not the thread that realized.
    assert_eq!(events.len(), 1);
    assert_eq!((events[0].0, events[0].2), (2, 0), "event 2, param 0");
    assert_eq!(events[0].1, OK);
    assert_ne!(events[0].3, std::thread::current().id());
    destroy(engine);
}

#[test]
fn the_engine_lists_what_each_kind_of_object_has_and_refuses_what_there_is_none_of() {
    let _alone = alone();
    let (engine, itf) = engine();
    let count = |id: u32| {
        let mut n = 99;
        (call!(itf, 10, fn(u32, *mut u32) -> u32, id, &mut n), n)
    };
    assert_eq!(count(0x1001), (OK, 2));
    assert_eq!(count(0x1004), (OK, 6));
    assert_eq!(count(0x1009), (OK, 1));
    // A recorder, a LED and the rest are real kinds that this phone has none of; a number that is no kind is wrong.
    assert_eq!(count(0x1005).0, UNSUPPORTED);
    assert_eq!(count(0x1002).0, UNSUPPORTED);
    assert_eq!(count(0x2000).0, INVALID);
    let mut found = std::collections::HashSet::new();
    for index in 0..6 {
        let mut to: P = std::ptr::null();
        assert_eq!(call!(itf, 11, fn(u32, u32, *mut P) -> u32, 0x1004, index, &mut to), OK);
        found.insert(to as usize);
    }
    assert!(found.contains(&(iid("PLAY") as usize)) && found.contains(&(iid("OBJECT") as usize)) && found.len() == 6);
    let mut to: P = std::ptr::null();
    assert_eq!(call!(itf, 11, fn(u32, u32, *mut P) -> u32, 0x1004, 6, &mut to), INVALID);
    assert_eq!(call!(itf, 11, fn(u32, u32, *mut P) -> u32, 0x1005, 0, &mut to), UNSUPPORTED);
    // The engine's own list, as the library asks for it without an engine.
    // SAFETY: the library's functions.
    unsafe {
        let mut n = 0;
        assert_eq!(f!(c"slQueryNumSupportedEngineInterfaces", fn(*mut u32) -> u32)(&mut n), OK);
        assert_eq!(n, 2);
        assert_eq!(f!(c"slQuerySupportedEngineInterfaces", fn(u32, *mut P) -> u32)(1, &mut to), OK);
        assert_eq!(to, iid("ENGINE"));
        assert_eq!(f!(c"slQuerySupportedEngineInterfaces", fn(u32, *mut P) -> u32)(2, &mut to), INVALID);
    }
    let (mut n, mut supported) = (9, 9);
    assert_eq!(call!(itf, 12, fn(*mut u32) -> u32, &mut n), OK);
    assert_eq!(n, 0, "no extension is announced");
    assert_eq!(call!(itf, 14, fn(*const u8, *mut u32) -> u32, c"ANDROID_SDK_LEVEL_26".as_ptr().cast(), &mut supported), OK);
    assert_eq!(supported, 0);
    assert_eq!(call!(itf, 13, fn(u32, *mut u8, *mut i16) -> u32, 0, std::ptr::null_mut(), std::ptr::null_mut()), INVALID);
    // Devices, MIDI and the rest: not here, with the place cleared.
    let mut to: P = std::ptr::dangling();
    assert_eq!(
        call!(itf, 0, fn(*mut P, u32, u32, *const P, *const u32) -> u32, &mut to, 0xfffffffd, 0, std::ptr::null(), std::ptr::null()),
        UNSUPPORTED
    );
    assert!(to.is_null());
    to = std::ptr::dangling();
    assert_eq!(call!(itf, 5, fn(*mut P, u32, *const P, *const u32) -> u32, &mut to, 0, std::ptr::null(), std::ptr::null()), UNSUPPORTED);
    assert!(to.is_null());
    destroy(engine);
}

#[test]
fn a_player_that_isnt_made_for_a_data_source_and_a_sink_it_has_is_refused_with_the_reason() {
    let _alone = alone();
    let (engine, itf) = engine();
    let mix = mix(engine);
    let queue = Queue { kind: SIMPLE_QUEUE, buffers: 4 };
    let out = Output { kind: OUTPUT_MIX, mix };
    let (pcm, sink) = (mono16(44_100_000), Source { locator: (&raw const out).cast(), format: std::ptr::null() });
    let source = Source { locator: (&raw const queue).cast(), format: (&raw const pcm).cast() };
    let try_player = |source: &Source, sink: &Source| make_player(itf, source, sink, &[], &[]).map(destroy);
    assert!(try_player(&source, &sink).is_ok());

    // Formats: rates, sizes, channels, byte order, speakers.
    let with = |change: &dyn Fn(&mut Pcm)| {
        let mut p = mono16(44_100_000);
        change(&mut p);
        try_player(&Source { locator: source.locator, format: (&raw const p).cast() }, &sink)
    };
    assert!(with(&|p| p.rate = 44_056_000).is_ok(), "any rate in the range");
    assert_eq!(with(&|p| p.rate = 0), Err(INVALID));
    assert_eq!(with(&|p| p.rate = 7_999_000), Err(CONTENT));
    assert_eq!(with(&|p| p.rate = 192_000_001), Err(CONTENT));
    assert!(with(&|p| p.rate = 192_000_000).is_ok());
    assert_eq!(with(&|p| p.channels = 0), Err(INVALID));
    assert_eq!(with(&|p| p.channels = 9), Err(CONTENT));
    assert_eq!(with(&|p| p.bits = 0), Err(INVALID));
    assert_eq!(with(&|p| p.bits = 17), Err(INVALID), "larger than its place");
    assert_eq!(with(&|p| p.bits = 12), Err(CONTENT), "smaller than its place");
    assert_eq!(with(&|p| p.container = 32), Err(CONTENT));
    assert_eq!(with(&|p| p.container = 20), Err(INVALID));
    for bits in [8, 16, 24, 32] {
        assert!(with(&|p| (p.bits, p.container) = (bits, bits)).is_ok(), "{bits}");
    }
    assert_eq!(with(&|p| p.endian = 1), Err(CONTENT), "big endian");
    assert_eq!(with(&|p| p.endian = 3), Err(INVALID));
    assert_eq!(with(&|p| p.kind = 1), Err(CONTENT), "a MIME type");
    assert_eq!(with(&|p| p.kind = 77), Err(INVALID));
    // Speakers: as many as there are channels, and ones that a phone can play on two.
    let places = |channels: u32, mask: u32| with(&|p| (p.channels, p.mask) = (channels, mask));
    for (channels, mask) in [(1, 1), (1, 2), (1, 4), (2, 3), (3, 7), (4, 0x33), (6, 0x3f), (8, 0x63f), (3, 0x8000_0007)] {
        assert_eq!(places(channels, mask), Ok(()), "{channels} {mask:#x}");
        assert_eq!(places(channels, 0), Ok(()), "{channels}");
    }
    assert_eq!(places(1, 3), Err(INVALID), "two speakers for one channel");
    assert_eq!(places(2, 4), Err(INVALID), "one speaker for two channels");
    assert_eq!(places(2, 0x8000_0001), Err(INVALID));
    assert_eq!(places(2, 0x30), Err(CONTENT), "no front");
    assert_eq!(places(3, 0x13), Err(CONTENT), "half of the back");
    assert_eq!(places(3, 0x203), Err(CONTENT), "half of the sides");
    assert_eq!(places(1, 0x800), Err(CONTENT), "above");
    // PCM_EX: floating point and 32 bits, and a representation that doesn't fit its size.
    #[repr(C)]
    struct Ex(Pcm, u32);
    let ex = |bits: u32, container: u32, representation: u32| {
        let e = Ex(Pcm { kind: 4, bits, container, ..mono16(48_000_000) }, representation);
        try_player(&Source { locator: source.locator, format: (&raw const e).cast() }, &sink)
    };
    assert!(ex(32, 32, 3).is_ok());
    assert!(ex(16, 16, 1).is_ok());
    assert!(ex(24, 24, 1).is_ok());
    assert_eq!(ex(24, 32, 1), Err(CONTENT));
    assert!(ex(8, 8, 2).is_ok());
    assert_eq!(ex(16, 16, 3), Err(INVALID), "a float of 16 bits");
    assert_eq!(ex(8, 8, 1), Err(INVALID), "signed 8-bit");
    assert_eq!(ex(32, 32, 9), Err(INVALID));

    // Locators.
    let numbered = |kind: u32, buffers: u32| {
        let q = Queue { kind, buffers };
        try_player(&Source { locator: (&raw const q).cast(), format: source.format }, &sink)
    };
    assert_eq!(numbered(SIMPLE_QUEUE, 0), Err(INVALID));
    assert_eq!(numbered(SIMPLE_QUEUE, 255), Ok(()));
    assert_eq!(numbered(SIMPLE_QUEUE, 256), Err(INVALID));
    assert_eq!(numbered(6, 2), Ok(()), "the plain buffer queue is the same one");
    assert_eq!(numbered(6, 0), Err(INVALID));
    assert_eq!(numbered(1, 2), Err(UNSUPPORTED), "a URI");
    assert_eq!(numbered(0x8000_07bc, 2), Err(UNSUPPORTED), "a file descriptor");
    assert_eq!(numbered(0x1234, 2), Err(INVALID));
    let sunk = |kind: u32, mix: P| {
        let o = Output { kind, mix };
        try_player(&source, &Source { locator: (&raw const o).cast(), format: std::ptr::null() })
    };
    assert_eq!(sunk(OUTPUT_MIX, std::ptr::null()), Err(INVALID));
    assert_eq!(sunk(OUTPUT_MIX, engine), Err(INVALID), "an engine is no output mix");
    assert_eq!(sunk(OUTPUT_MIX, itf), Err(INVALID), "nor is an interface");
    assert_eq!(sunk(3, mix), Err(UNSUPPORTED), "an I/O device");
    // Nothing given.
    let nothing = Source { locator: std::ptr::null(), format: std::ptr::null() };
    assert_eq!(try_player(&nothing, &sink), Err(INVALID));
    assert_eq!(try_player(&source, &nothing), Err(INVALID));
    let mut to: P = std::ptr::dangling();
    assert_eq!(
        call!(
            itf,
            2,
            fn(*mut P, *const Source, *const Source, u32, *const P, *const u32) -> u32,
            &mut to,
            std::ptr::null(),
            &sink,
            0,
            std::ptr::null(),
            std::ptr::null()
        ),
        INVALID
    );
    // A destroyed mix isn't one.
    destroy(mix);
    assert_eq!(try_player(&source, &sink), Err(INVALID));
    // Interfaces: the queue that isn't asked for isn't there; one that is required and isn't a player's is an error.
    let mix = self::mix(engine);
    let out = Output { kind: OUTPUT_MIX, mix };
    let sink = Source { locator: (&raw const out).cast(), format: std::ptr::null() };
    assert_eq!(make_player(itf, &source, &sink, &["ENVIRONMENTALREVERB"], &[1]).err(), Some(UNSUPPORTED));
    assert_eq!(make_player(itf, &source, &sink, &["PLAYBACKRATE", "SEEK", "MUTESOLO"], &[0, 0, 0]).map(destroy), Ok(()));
    let bare = make_player(itf, &source, &sink, &[], &[]).unwrap();
    assert_eq!(interface(bare, "ANDROIDSIMPLEBUFFERQUEUE"), Err(UNSUPPORTED));
    assert_eq!(interface(bare, "VOLUME"), Err(UNSUPPORTED));
    assert!(interface(bare, "PLAY").is_ok(), "play comes with a player");
    destroy(bare);
    // The two names of the queue's interface are one, whichever was asked for.
    for name in ["BUFFERQUEUE", "ANDROIDSIMPLEBUFFERQUEUE"] {
        let player = make_player(itf, &source, &sink, &[name], &[1]).unwrap();
        let queue = interface(player, "BUFFERQUEUE").unwrap();
        assert_eq!(interface(player, "ANDROIDSIMPLEBUFFERQUEUE"), Ok(queue), "{name}");
        destroy(player);
    }
    destroy(engine);
}

#[test]
fn a_recorder_cant_be_made_because_there_is_no_microphone() {
    let _alone = alone();
    let (engine, itf) = engine();
    let device = [3u32, 1, 0xffff_ffff, 0, 0];
    let queue = Queue { kind: SIMPLE_QUEUE, buffers: 2 };
    let pcm = mono16(44_100_000);
    let source = Source { locator: device.as_ptr().cast(), format: std::ptr::null() };
    let sink = Source { locator: (&raw const queue).cast(), format: (&raw const pcm).cast() };
    let make = |source: *const Source, sink: *const Source| {
        let mut to: P = std::ptr::dangling();
        let answer = call!(
            itf,
            3,
            fn(*mut P, *const Source, *const Source, u32, *const P, *const u32) -> u32,
            &mut to,
            source,
            sink,
            0,
            std::ptr::null(),
            std::ptr::null()
        );
        (answer, to.is_null())
    };
    assert_eq!(make(&source, &sink), (CONTENT, true));
    assert_eq!(make(std::ptr::null(), &sink), (INVALID, true));
    destroy(engine);
}

#[test]
fn buffers_are_used_up_at_the_pace_of_a_speaker_and_each_says_so_in_order_on_a_thread_of_its_own() {
    let _alone = alone();
    let (engine, _) = engine();
    let mix = mix(engine);
    let player = realized(engine, mix, 44_100_000, 8);
    let (play, queue) = (interface(player, "PLAY").unwrap(), interface(player, "ANDROIDSIMPLEBUFFERQUEUE").unwrap());
    let (log, context) = Log::new();
    let callback: extern "C" fn(P, *mut c_void) = on_buffer;
    assert_eq!(call!(queue, 3, fn(usize, *mut c_void) -> u32, callback as usize, context), OK);
    assert_eq!(play_state(play), 1, "stopped");
    // Five buffers of ten milliseconds each. Nothing plays until it is told to.
    for _ in 0..5 {
        assert_eq!(enqueue(queue, 441), OK);
    }
    assert_eq!(queue_state(queue), [5, 0]);
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!((queue_state(queue), position(play), log.what().len()), ([5, 0], 0, 0));
    let started = Instant::now();
    assert_eq!(set_state(play, 3), OK);
    assert_eq!(play_state(play), 3);
    assert_eq!(call!(queue, 3, fn(usize, *mut c_void) -> u32, callback as usize, context), PRECONDITIONS, "only while stopped");
    log.wait_for(5, Duration::from_secs(10));
    let seen = log.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 5, "{:?}", log.what());
    for (i, (_, thread, at)) in seen.iter().enumerate() {
        assert_ne!(*thread, std::thread::current().id(), "a thread of its own");
        assert_eq!(*thread, seen[0].1, "one thread for all");
        // The nth buffer is used up when n tens of milliseconds have passed, and not before.
        let after = at.duration_since(started);
        assert!(after >= Duration::from_millis(10 * (i as u64 + 1)) - Duration::from_millis(1), "buffer {i} at {after:?}");
        assert!(after < Duration::from_millis(10 * (i as u64 + 1) + 400), "buffer {i} at {after:?}");
    }
    // Used up and none left: it plays on with nothing, and the count and the index say so.
    assert_eq!(queue_state(queue), [0, 5]);
    assert_eq!(position(play), 50);
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(position(play), 50, "nothing queued, nothing played");
    assert_eq!(log.what().len(), 5);
    // More, from the callback's side of the queue, goes on from there.
    assert_eq!(enqueue(queue, 441), OK);
    log.wait_for(6, Duration::from_secs(5));
    assert_eq!((log.what().len(), queue_state(queue)), (6, [0, 6]));
    destroy(player);
    destroy(mix);
    destroy(engine);
}

#[test]
fn pause_keeps_the_place_and_stop_goes_back_to_the_start_and_clear_drops_what_is_queued() {
    let _alone = alone();
    let (engine, _) = engine();
    let mix = mix(engine);
    let player = realized(engine, mix, 8_000_000, 2);
    let (play, queue) = (interface(player, "PLAY").unwrap(), interface(player, "ANDROIDSIMPLEBUFFERQUEUE").unwrap());
    let (log, context) = Log::new();
    let callback: extern "C" fn(P, *mut c_void) = on_buffer;
    assert_eq!(call!(queue, 3, fn(usize, *mut c_void) -> u32, callback as usize, context), OK);
    // 8 kHz: 800 frames are a tenth of a second.
    assert_eq!((enqueue(queue, 800), enqueue(queue, 800)), (OK, OK));
    assert_eq!(enqueue(queue, 800), INSUFFICIENT, "two places, both taken");
    assert_eq!(set_state(play, 3), OK);
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(set_state(play, 2), OK);
    let paused_at = position(play);
    assert!((30..=100).contains(&paused_at), "{paused_at}");
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!((position(play), play_state(play), log.what().len()), (paused_at, 2, 0), "paused");
    assert_eq!(set_state(play, 1), OK);
    assert_eq!((position(play), play_state(play), queue_state(queue)), (0, 1, [2, 0]), "stopped: the start, and the buffers kept");
    assert_eq!(set_state(play, 3), OK);
    log.wait_for(1, Duration::from_secs(5));
    assert_eq!(log.what().len(), 1);
    // Clear: the rest is thrown away, and so is the index; no callback comes for what was thrown away.
    assert_eq!(call!(queue, 1, fn()), ());
    assert_eq!(queue_state(queue), [0, 0]);
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(log.what().len(), 1);
    // Bad arguments.
    assert_eq!(set_state(play, 0), INVALID);
    assert_eq!(set_state(play, 4), INVALID);
    assert_eq!(call!(queue, 0, fn(*const c_void, u32) -> u32, std::ptr::null(), 100), INVALID);
    assert_eq!(call!(queue, 0, fn(*const c_void, u32) -> u32, (&raw const log).cast(), 0), INVALID);
    assert_eq!(call!(queue, 2, fn(*mut [u32; 2]) -> u32, std::ptr::null_mut()), INVALID);
    assert_eq!(call!(play, 1, fn(*mut u32) -> u32, std::ptr::null_mut()), INVALID);
    destroy(player);
    destroy(mix);
    destroy(engine);
}

#[test]
fn a_player_that_isnt_realized_plays_nothing_and_says_so() {
    let _alone = alone();
    let (engine, _) = engine();
    let mix = mix(engine);
    let player = player_with(engine, mix, 44_100_000, 2);
    let (play, queue) = (interface(player, "PLAY").unwrap(), interface(player, "ANDROIDSIMPLEBUFFERQUEUE").unwrap());
    assert_eq!(set_state(play, 3), PRECONDITIONS);
    assert_eq!(enqueue(queue, 100), PRECONDITIONS);
    let mut state = 0;
    assert_eq!(call!(play, 1, fn(*mut u32) -> u32, &mut state), OK);
    assert_eq!(state, 1);
    assert_eq!(call!(play, 3, fn(*mut u32) -> u32, &mut state), PRECONDITIONS);
    destroy(player);
    destroy(mix);
    destroy(engine);
}

#[test]
fn the_marker_and_the_period_are_told_in_order_with_the_buffers() {
    let _alone = alone();
    let (engine, _) = engine();
    let mix = mix(engine);
    let player = realized(engine, mix, 8_000_000, 8);
    let (play, queue) = (interface(player, "PLAY").unwrap(), interface(player, "ANDROIDSIMPLEBUFFERQUEUE").unwrap());
    let (log, context) = Log::new();
    let (on_b, on_p): (extern "C" fn(P, *mut c_void), extern "C" fn(P, *mut c_void, u32)) = (on_buffer, on_play);
    assert_eq!(call!(queue, 3, fn(usize, *mut c_void) -> u32, on_b as usize, context), OK);
    assert_eq!(call!(play, 4, fn(usize, *mut c_void) -> u32, on_p as usize, context), OK);
    // The defaults: no events, and a period of a second.
    let mut n = 0;
    assert_eq!((call!(play, 6, fn(*mut u32) -> u32, &mut n), n), (OK, 0));
    assert_eq!((call!(play, 11, fn(*mut u32) -> u32, &mut n), n), (OK, 1000));
    assert_eq!((call!(play, 9, fn(*mut u32) -> u32, &mut n), n), (OK, 0xffff_ffff), "no marker: unknown");
    assert_eq!((call!(play, 2, fn(*mut u32) -> u32, &mut n), n), (OK, 0xffff_ffff), "no duration for a queue");
    assert_eq!(call!(play, 5, fn(u32) -> u32, 0x20), INVALID);
    assert_eq!(call!(play, 10, fn(u32) -> u32, 0), INVALID);
    // The marker at 25 ms, and a tick every 20 ms; buffers of 10 ms (80 frames).
    assert_eq!(call!(play, 5, fn(u32) -> u32, 2 | 4), OK);
    assert_eq!((call!(play, 6, fn(*mut u32) -> u32, &mut n), n), (OK, 6));
    assert_eq!(call!(play, 7, fn(u32) -> u32, 25), OK);
    assert_eq!((call!(play, 9, fn(*mut u32) -> u32, &mut n), n), (OK, 25));
    assert_eq!(call!(play, 10, fn(u32) -> u32, 20), OK);
    for _ in 0..5 {
        assert_eq!(enqueue(queue, 80), OK);
    }
    assert_eq!(set_state(play, 3), OK);
    log.wait_for(8, Duration::from_secs(10));
    std::thread::sleep(Duration::from_millis(30));
    // 10: buffer; 20: buffer and a tick; 25: the marker; 30: buffer; 40: buffer and a tick; 50: buffer.
    let order = log.what();
    let at = |name: &str| order.iter().position(|n| *n == name);
    assert!(at("marker").unwrap() > 1, "the marker comes after the first two buffers: {order:?}");
    assert_eq!(order.iter().filter(|n| **n == "marker").count(), 1);
    assert_eq!(order.iter().filter(|n| **n == "buffer").count(), 5);
    assert_eq!(order.iter().filter(|n| **n == "position").count(), 2, "{order:?}");
    // Cleared: no more.
    assert_eq!(call!(play, 8, fn() -> u32), OK);
    assert_eq!((call!(play, 9, fn(*mut u32) -> u32, &mut n), n), (OK, 0xffff_ffff));
    destroy(player);
    destroy(mix);
    destroy(engine);
}

#[test]
fn a_player_destroyed_while_it_plays_stops_and_no_callback_comes_after() {
    let _alone = alone();
    let (engine, _) = engine();
    let mix = mix(engine);
    let player = realized(engine, mix, 8_000_000, 4);
    let (play, queue) = (interface(player, "PLAY").unwrap(), interface(player, "ANDROIDSIMPLEBUFFERQUEUE").unwrap());
    let (log, context) = Log::new();
    let callback: extern "C" fn(P, *mut c_void) = on_buffer;
    assert_eq!(call!(queue, 3, fn(usize, *mut c_void) -> u32, callback as usize, context), OK);
    for _ in 0..4 {
        assert_eq!(enqueue(queue, 400), OK);
    }
    assert_eq!(set_state(play, 3), OK);
    log.wait_for(1, Duration::from_secs(5));
    let (set_state_fn, enqueue_fn) = (entry(play, 0), entry(queue, 0));
    destroy(player);
    let seen = log.what().len();
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(log.what().len(), seen, "no callback after Destroy returned");
    // What was the player's is refused and not followed.
    // SAFETY: functions of the tables, called with handles that are gone: the library's mistake, answered.
    unsafe {
        let set = std::mem::transmute::<usize, unsafe extern "C" fn(P, u32) -> u32>(set_state_fn);
        let put = std::mem::transmute::<usize, unsafe extern "C" fn(P, *const c_void, u32) -> u32>(enqueue_fn);
        assert_eq!(set(play, 3), INVALID);
        assert_eq!(put(queue, (&raw const log).cast(), 4), INVALID);
    }
    destroy(mix);
    destroy(engine);
}

#[test]
fn destroy_waits_for_a_callback_that_is_running_and_a_callback_may_destroy_its_own_player() {
    let _alone = alone();
    let (engine, _) = engine();
    let mix = mix(engine);
    // A slow callback: Destroy comes while it sleeps, and returns after it is done.
    let player = realized(engine, mix, 8_000_000, 4);
    let (play, queue) = (interface(player, "PLAY").unwrap(), interface(player, "ANDROIDSIMPLEBUFFERQUEUE").unwrap());
    let (log, context) = Log::new();
    log.slow.store(true, Ordering::SeqCst);
    let callback: extern "C" fn(P, *mut c_void) = on_buffer;
    assert_eq!(call!(queue, 3, fn(usize, *mut c_void) -> u32, callback as usize, context), OK);
    assert_eq!(enqueue(queue, 80), OK);
    assert_eq!(set_state(play, 3), OK);
    log.wait_for(1, Duration::from_secs(5));
    assert_eq!(log.finished.load(Ordering::SeqCst), 0, "the callback is asleep");
    destroy(player);
    assert_eq!(log.finished.load(Ordering::SeqCst), 1, "Destroy came back after the callback did");

    // A callback that destroys the player that called it doesn't wait for itself.
    let player = realized(engine, mix, 8_000_000, 4);
    let queue = interface(player, "ANDROIDSIMPLEBUFFERQUEUE").unwrap();
    let play = interface(player, "PLAY").unwrap();
    let (log, context) = Log::new();
    *log.destroy_me.lock().unwrap() = Some(player as usize);
    assert_eq!(call!(queue, 3, fn(usize, *mut c_void) -> u32, callback as usize, context), OK);
    assert_eq!(enqueue(queue, 80), OK);
    assert_eq!(enqueue(queue, 80), OK);
    assert_eq!(set_state(play, 3), OK);
    let end = Instant::now() + Duration::from_secs(5);
    while log.finished.load(Ordering::SeqCst) == 0 && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(log.finished.load(Ordering::SeqCst), 1);
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(log.what().len(), 1, "the second buffer's callback never comes");
    destroy(mix);
    destroy(engine);
}

#[test]
fn volume_the_send_and_the_configuration_answer_what_they_hold() {
    let _alone = alone();
    let (engine, _) = engine();
    let mix = mix(engine);
    let player = player_with(engine, mix, 44_100_000, 2);
    let volume = interface(player, "VOLUME").unwrap();
    let (mut level, mut max, mut flag, mut position) = (1i16, 1i16, 9u32, 9i16);
    assert_eq!(call!(volume, 2, fn(*mut i16) -> u32, &mut max), OK);
    assert_eq!(max, 0x7fff);
    assert_eq!(call!(volume, 0, fn(i16) -> u32, -600), OK);
    assert_eq!((call!(volume, 1, fn(*mut i16) -> u32, &mut level), level), (OK, -600));
    assert_eq!(call!(volume, 3, fn(u32) -> u32, 1), OK);
    assert_eq!((call!(volume, 4, fn(*mut u32) -> u32, &mut flag), flag), (OK, 1));
    assert_eq!(call!(volume, 1, fn(*mut i16) -> u32, std::ptr::null_mut()), INVALID);
    // A position between the speakers is for one channel, once it is enabled.
    assert_eq!(call!(volume, 7, fn(i16) -> u32, 100), PRECONDITIONS);
    assert_eq!(call!(volume, 5, fn(u32) -> u32, 1), OK);
    assert_eq!((call!(volume, 6, fn(*mut u32) -> u32, &mut flag), flag), (OK, 1));
    assert_eq!(call!(volume, 7, fn(i16) -> u32, 1001), INVALID);
    assert_eq!(call!(volume, 7, fn(i16) -> u32, -250), OK);
    assert_eq!((call!(volume, 8, fn(*mut i16) -> u32, &mut position), position), (OK, -250));
    // Two channels can't be put between the speakers.
    let (queue, out, pcm) =
        (Queue { kind: SIMPLE_QUEUE, buffers: 2 }, Output { kind: OUTPUT_MIX, mix }, Pcm { channels: 2, mask: 3, ..mono16(44_100_000) });
    let (source, sink) = (
        Source { locator: (&raw const queue).cast(), format: (&raw const pcm).cast() },
        Source { locator: (&raw const out).cast(), format: std::ptr::null() },
    );
    let stereo = make_player(interface(engine, "ENGINE").unwrap(), &source, &sink, &["VOLUME"], &[1]).unwrap();
    let stereo_volume = interface(stereo, "VOLUME").unwrap();
    assert_eq!(call!(stereo_volume, 5, fn(u32) -> u32, 1), UNSUPPORTED);
    assert_eq!(call!(stereo_volume, 5, fn(u32) -> u32, 0), OK);
    destroy(stereo);

    // The send: a level for the sound itself, and no effect to send to.
    let send = interface(player, "EFFECTSEND").unwrap();
    let mut direct = 1i16;
    assert_eq!((call!(send, 3, fn(*mut i16) -> u32, &mut direct), direct), (OK, -32768));
    assert_eq!(call!(send, 2, fn(i16) -> u32, -100), OK);
    assert_eq!((call!(send, 3, fn(*mut i16) -> u32, &mut direct), direct), (OK, -100));
    assert_eq!(call!(send, 0, fn(P, u32, i16) -> u32, iid("ENVIRONMENTALREVERB"), 1, 0), INVALID);
    assert_eq!(call!(send, 1, fn(P, *mut u32) -> u32, iid("ENVIRONMENTALREVERB"), &mut flag), INVALID);
    assert_eq!(call!(send, 4, fn(P, i16) -> u32, iid("ENVIRONMENTALREVERB"), 0), INVALID);
    assert_eq!(call!(send, 5, fn(P, *mut i16) -> u32, iid("ENVIRONMENTALREVERB"), &mut direct), INVALID);

    // The configuration, before the player is realized.
    let config = interface(player, "ANDROIDCONFIGURATION").unwrap();
    let set = |key: &CStr, value: i32, size: u32| {
        call!(config, 0, fn(*const c_char, *const c_void, u32) -> u32, key.as_ptr(), (&raw const value).cast(), size)
    };
    let get = |key: &CStr| {
        let (mut size, mut value) = (4u32, -1i32);
        let answer = call!(config, 1, fn(*const c_char, *mut u32, *mut c_void) -> u32, key.as_ptr(), &mut size, (&raw mut value).cast());
        (answer, size, value)
    };
    assert_eq!(get(c"androidPlaybackStreamType"), (OK, 4, 3), "media");
    assert_eq!(get(c"androidPerformanceMode"), (OK, 4, 0));
    assert_eq!(set(c"androidPlaybackStreamType", 4, 4), OK);
    assert_eq!(set(c"androidPerformanceMode", 1, 4), OK);
    assert_eq!(get(c"androidPlaybackStreamType").2, 4);
    assert_eq!(set(c"androidPlaybackStreamType", 6, 4), INVALID);
    assert_eq!(set(c"androidPerformanceMode", 4, 4), INVALID);
    assert_eq!(set(c"androidPlaybackStreamType", 1, 2), INVALID, "a size that isn't a number's");
    assert_eq!(set(c"androidRecordingPreset", 1, 4), INVALID, "a key of a recorder");
    assert_eq!(get(c"nothing").0, INVALID);
    // The size alone, and a place that is too small.
    let mut size = 0u32;
    let answer = call!(
        config,
        1,
        fn(*const c_char, *mut u32, *mut c_void) -> u32,
        c"androidPerformanceMode".as_ptr(),
        &mut size,
        std::ptr::null_mut()
    );
    assert_eq!((answer, size), (OK, 4));
    let mut small = [0u8; 2];
    size = 2;
    assert_eq!(
        call!(
            config,
            1,
            fn(*const c_char, *mut u32, *mut c_void) -> u32,
            c"androidPerformanceMode".as_ptr(),
            &mut size,
            small.as_mut_ptr().cast()
        ),
        INSUFFICIENT
    );
    assert_eq!((size, small), (4, [0, 0]));
    assert_eq!(call!(config, 0, fn(*const c_char, *const c_void, u32) -> u32, std::ptr::null(), std::ptr::null(), 4), INVALID);
    // A Java proxy has no object to be of.
    assert_eq!(call!(config, 2, fn(u32, *mut P) -> u32, 1, std::ptr::null_mut()), UNSUPPORTED);
    assert_eq!(call!(config, 3, fn(u32) -> u32, 1), UNSUPPORTED);
    // After Realize it is too late.
    assert_eq!(call!(player, REALIZE, fn(u32) -> u32, 0), OK);
    assert_eq!(set(c"androidPlaybackStreamType", 3, 4), PRECONDITIONS);
    destroy(player);
    destroy(mix);
    destroy(engine);
}

#[test]
fn only_so_many_players_are_alive_at_once() {
    let _alone = alone();
    let (engine, _) = engine();
    let mix = mix(engine);
    let mut made = Vec::new();
    let mut refused = 0;
    for _ in 0..40 {
        let player = player_with(engine, mix, 44_100_000, 2);
        match call!(player, REALIZE, fn(u32) -> u32, 0) {
            OK => made.push(player),
            other => {
                assert_eq!(other, RESOURCE);
                refused += 1;
                destroy(player);
            }
        }
    }
    assert_eq!((made.len(), refused), (32, 8));
    // One that is destroyed leaves room.
    destroy(made.pop().unwrap());
    let player = player_with(engine, mix, 44_100_000, 2);
    assert_eq!(call!(player, REALIZE, fn(u32) -> u32, 0), OK);
    destroy(player);
    for p in made {
        destroy(p);
    }
    destroy(mix);
    destroy(engine);
}
