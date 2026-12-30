//! `libaaudio.so`: a phone whose speaker nobody hears. A stream takes sound at the pace a speaker would, so that an app
//! that times itself by its sound goes on, and throws it away. There is no microphone: a stream that records doesn't open.
//! What each call answers in each state is what an emulator of Android 16 answered (#5702).

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const OK: c_int = 0;
const ILLEGAL_ARGUMENT: c_int = -898;
const INVALID_STATE: c_int = -895;
const UNAVAILABLE: c_int = -889;
const NULL: c_int = -886;
const TIMEOUT: c_int = -885;
const UNIMPLEMENTED: c_int = -890;
const INVALID_FORMAT: c_int = -883;
const OUT_OF_RANGE: c_int = -882;
const INVALID_RATE: c_int = -880;

const OPEN: c_int = 2;
const STARTED: c_int = 4;
const PAUSED: c_int = 6;
const FLUSHED: c_int = 8;
const STOPPED: c_int = 10;
const CLOSING: c_int = 11;
const CLOSED: c_int = 12;

/// What a builder is told and a stream answers, by the places in [`Settings`].
pub const RATE: usize = 0;
pub const CHANNELS: usize = 1;
pub const FORMAT: usize = 2;
pub const SHARING: usize = 3;
pub const DIRECTION: usize = 4;
pub const CAPACITY: usize = 5;
pub const MODE: usize = 6;
pub const USAGE: usize = 7;
pub const CONTENT: usize = 8;
pub const PRESET: usize = 9;
pub const CAPTURE: usize = 10;
pub const SESSION: usize = 11;
pub const DEVICE: usize = 12;
pub const BEHAVIOR: usize = 13;
pub const SPATIALIZED: usize = 14;
pub const PRIVATE: usize = 15;
pub const PER_CALL: usize = 16;
pub const MASK: usize = 17;
type Settings = [c_int; 18];

/// `AAudioStream_dataCallback`.
type Fill = extern "C" fn(*const Stream, *mut c_void, *mut c_void, c_int) -> c_int;

/// `AAudioStreamBuilder`.
#[derive(Clone, Debug)]
pub struct Builder {
    settings: Settings,
    fill: Option<Fill>,
    /// The library's own pointer, only ever handed back to it.
    data: usize,
}

/// What a speaker has played of what it was given, at any time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Played {
    rate: i64,
    pub written: i64,
    pub read: i64,
    /// When `read` was right, in ns, while it plays.
    since: Option<i64>,
    /// It ran out of sound, and has been given none since.
    dry: bool,
    pub gaps: c_int,
}

impl Played {
    fn go(&mut self, now: i64) {
        (self.since, self.dry) = (Some(now), true);
    }

    fn rest(&mut self, now: i64) {
        self.at(now);
        self.since = None;
    }

    fn at(&mut self, now: i64) {
        let Some(since) = self.since else { return };
        let passed = i128::from(now.saturating_sub(since).max(0));
        let due = self.read.saturating_add(i64::try_from(passed * i128::from(self.rate) / 1_000_000_000).unwrap_or(i64::MAX));
        if due < self.written {
            // What is left of a frame's time counts for the next.
            self.since = Some(since.saturating_add(self.lasts(due - self.read)));
            self.read = due;
        } else {
            self.gaps += c_int::from(due > self.written && !self.dry);
            self.dry |= due > self.written;
            (self.read, self.since) = (self.written, Some(now));
        }
    }

    fn give(&mut self, frames: i64) {
        self.written += frames;
        self.dry &= frames == 0;
    }

    /// How long that many frames sound, in ns.
    fn lasts(&self, frames: i64) -> i64 {
        frames.saturating_mul(1_000_000_000) / self.rate.max(1)
    }
}

#[derive(Debug)]
struct Now {
    state: c_int,
    /// Counts the starts: the thread of an earlier one ends.
    starts: u64,
    size: c_int,
    played: Played,
}

/// `AAudioStream`.
#[derive(Debug)]
pub struct Stream {
    of: Builder,
    now: Mutex<Now>,
    changed: Condvar,
}

/// CLOCK_MONOTONIC as a library here gets it.
pub fn time() -> i64 {
    #[cfg(target_os = "linux")]
    use crate::sys::{TimeSpec, clock_gettime};
    #[cfg(target_os = "macos")]
    use crate::{bionic::threads::clock_gettime, sys::TimeSpec};
    let mut now = TimeSpec { seconds: 0, nanoseconds: 0 };
    // SAFETY: a place for the time.
    unsafe { clock_gettime(1, &mut now) };
    now.seconds * 1_000_000_000 + now.nanoseconds
}

pub unsafe extern "C" fn create(to: *mut *mut Builder) -> c_int {
    if to.is_null() {
        return NULL;
    }
    let mut settings = [0; 18];
    (settings[SHARING], settings[MODE], settings[SESSION]) = (1, 10, -1);
    // SAFETY: the library's place for one.
    unsafe { to.write(Box::into_raw(Box::new(Builder { settings, fill: None, data: 0 }))) };
    OK
}

pub unsafe extern "C" fn delete(b: *mut Builder) -> c_int {
    if b.is_null() {
        return NULL;
    }
    // SAFETY: one of `create`'s, which the library is done with.
    drop(unsafe { Box::from_raw(b) });
    OK
}

pub extern "C" fn set<const AT: usize>(b: &mut Builder, value: c_int) {
    b.settings[AT] = value;
    if AT == MASK {
        b.settings[CHANNELS] = value.count_ones() as c_int;
    } else if AT == CHANNELS {
        b.settings[MASK] = 0;
    }
}

/// For a C `bool`, whose other bits say nothing.
pub extern "C" fn set_whether<const AT: usize>(b: &mut Builder, value: u8) {
    b.settings[AT] = value.into();
}

/// The names an app gives for the phone's records, and calls that never come here: errors, and the end of offloaded sound.
pub extern "C" fn not_needed(_b: &mut Builder, _one: *const c_void, _two: *const c_void) {}

pub extern "C" fn set_fill(b: &mut Builder, fill: Option<Fill>, data: *mut c_void) {
    (b.fill, b.data) = (fill, data as usize);
}

/// A hundredth of a second.
fn burst(rate: c_int) -> c_int {
    (rate / 100).max(1)
}

/// What is asked for, with a phone's choice where nothing was.
fn chosen(mut s: Settings) -> Result<Settings, c_int> {
    fn or(n: &mut c_int, usual: c_int) {
        if *n == 0 {
            *n = usual;
        }
    }
    or(&mut s[RATE], 48_000);
    or(&mut s[CHANNELS], 2);
    or(&mut s[FORMAT], 2);
    or(&mut s[USAGE], 1);
    or(&mut s[CONTENT], 2);
    or(&mut s[PRESET], 6);
    or(&mut s[CAPTURE], 1);
    or(&mut s[BEHAVIOR], 1);
    if !(8_000..=1_600_000).contains(&s[RATE]) {
        return Err(INVALID_RATE);
    }
    if !(1..=24).contains(&s[CHANNELS]) || s[CAPACITY] < 0 || s[PER_CALL] < 0 {
        return Err(OUT_OF_RANGE);
    }
    if s[FORMAT] == -1 {
        return Err(INVALID_FORMAT);
    }
    if !(1..=4).contains(&s[FORMAT]) || !(10..=12).contains(&s[MODE]) {
        return Err(ILLEGAL_ARGUMENT);
    }
    match s[DIRECTION] {
        0 => {}
        1 => return Err(UNAVAILABLE),
        _ => return Err(ILLEGAL_ARGUMENT),
    }
    // Never for one app alone, as on a phone whose sound goes through its mixer.
    s[SHARING] = 1;
    s[CAPACITY] = s[CAPACITY].max(4 * burst(s[RATE])).min(1 << 20);
    if s[PER_CALL] > 1 << 20 {
        return Err(OUT_OF_RANGE);
    }
    if s[MASK] == 0 && s[CHANNELS] == 2 {
        s[MASK] = 3;
    }
    if s[SESSION] == 0 {
        static SESSIONS: AtomicI32 = AtomicI32::new(17);
        s[SESSION] = SESSIONS.fetch_add(8, Ordering::Relaxed);
    }
    Ok(s)
}

pub unsafe extern "C" fn open(b: &Builder, to: *mut *const Stream) -> c_int {
    if to.is_null() {
        return NULL;
    }
    let settings = match chosen(b.settings) {
        Ok(s) => s,
        Err(e) => return e,
    };
    say!("an app's sound plays, and nobody hears it: there is no speaker");
    let (rate, size) = (settings[RATE], settings[CAPACITY]);
    let now = Now { state: OPEN, starts: 0, size, played: Played { rate: rate.into(), ..Played::default() } };
    let made = Arc::new(Stream { of: Builder { settings, ..b.clone() }, now: Mutex::new(now), changed: Condvar::new() });
    // SAFETY: the library's place for one.
    unsafe { to.write(Arc::into_raw(made)) };
    OK
}

impl Stream {
    /// How it is at this moment.
    fn now(&self) -> MutexGuard<'_, Now> {
        let mut n = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        n.played.at(time());
        n
    }

    fn wait<'a>(&'a self, n: MutexGuard<'a, Now>, ns: i64) -> MutexGuard<'a, Now> {
        let ns = Duration::from_nanos(ns.max(1) as u64);
        let mut n = self.changed.wait_timeout(n, ns).unwrap_or_else(PoisonError::into_inner).0;
        n.played.at(time());
        n
    }

    fn becomes(&self, mut n: MutexGuard<'_, Now>, state: c_int) {
        n.state = state;
        if state != STARTED {
            n.played.rest(time());
        }
        drop(n);
        self.changed.notify_all();
    }

    fn frame(&self) -> usize {
        self.of.settings[CHANNELS] as usize * [2, 4, 3, 4][self.of.settings[FORMAT] as usize - 1]
    }

    /// Asks the library for sound as a speaker needs it, until this start of the stream ends.
    fn run(&self, start: u64, fill: Fill) {
        let frames = match self.of.settings[PER_CALL] {
            0 => burst(self.of.settings[RATE]),
            n => n,
        };
        let mut sound = vec![0u64; (frames as usize * self.frame()).div_ceil(8)];
        let mut n = self.now();
        while n.state == STARTED && n.starts == start {
            let ahead = n.played.written - n.played.read;
            // One is played while the next is made.
            if ahead > i64::from(frames) {
                let ns = n.played.lasts(ahead - i64::from(frames));
                n = self.wait(n, ns);
                continue;
            }
            drop(n);
            sound.fill(0);
            let more = fill(self, self.of.data as *mut c_void, sound.as_mut_ptr().cast(), frames);
            n = self.now();
            n.played.give(frames.into());
            if more != 0 && n.state == STARTED && n.starts == start {
                return self.becomes(n, STOPPED);
            }
        }
    }
}

/// The stream is the library's from [`open`] to here. A thread that still asks for sound has its own hold on it.
pub unsafe extern "C" fn close(s: *const Stream) -> c_int {
    if s.is_null() {
        return NULL;
    }
    // SAFETY: `open`'s, given back once.
    let s = unsafe { Arc::from_raw(s) };
    s.becomes(s.now(), CLOSED);
    OK
}

pub extern "C" fn release(s: &Stream) -> c_int {
    s.becomes(s.now(), CLOSING);
    OK
}

pub unsafe extern "C" fn start(s: *const Stream) -> c_int {
    if s.is_null() {
        return NULL;
    }
    // SAFETY: `open`'s, which the library hasn't given back; the thread's hold is its own.
    let own = unsafe {
        Arc::increment_strong_count(s);
        Arc::from_raw(s)
    };
    let mut n = own.now();
    if matches!(n.state, STARTED | CLOSING | CLOSED) {
        return INVALID_STATE;
    }
    n.starts += 1;
    n.played.go(time());
    let start = n.starts;
    own.becomes(n, STARTED);
    let Some(fill) = own.of.fill else { return OK };
    let thread = Arc::clone(&own);
    // The name of a phone's own.
    match std::thread::Builder::new().name("AudioTrack".into()).spawn(move || thread.run(start, fill)) {
        Ok(_) => OK,
        Err(_) => {
            own.becomes(own.now(), STOPPED);
            UNAVAILABLE
        }
    }
}

pub extern "C" fn pause(s: &Stream) -> c_int {
    let n = s.now();
    match n.state {
        CLOSING | CLOSED => return INVALID_STATE,
        _ => s.becomes(n, PAUSED),
    }
    OK
}

pub extern "C" fn stop(s: &Stream) -> c_int {
    let n = s.now();
    match n.state {
        FLUSHED | CLOSING | CLOSED => return INVALID_STATE,
        _ => s.becomes(n, STOPPED),
    }
    OK
}

/// What was given and not played yet is thrown away.
pub extern "C" fn flush(s: &Stream) -> c_int {
    let mut n = s.now();
    match n.state {
        STARTED | CLOSING | CLOSED => return INVALID_STATE,
        _ => n.played.read = n.played.written,
    }
    s.becomes(n, FLUSHED);
    OK
}

pub extern "C" fn state(s: &Stream) -> c_int {
    s.now().state
}

pub unsafe extern "C" fn wait_for_change(s: &Stream, from: c_int, to: *mut c_int, ns: i64) -> c_int {
    let end = time().saturating_add(ns.max(0));
    let mut n = s.now();
    while n.state == from {
        let left = end - time();
        if left <= 0 {
            break;
        }
        n = s.wait(n, left);
    }
    // SAFETY: the library's place for a state, or null.
    if let Some(to) = unsafe { to.as_mut() } {
        *to = n.state;
    }
    if n.state == from { TIMEOUT } else { OK }
}

pub extern "C" fn read(_s: &Stream, _to: *mut c_void, _frames: c_int, _ns: i64) -> c_int {
    // Only of one that records.
    UNIMPLEMENTED
}

pub extern "C" fn write(s: &Stream, from: *const c_void, frames: c_int, ns: i64) -> c_int {
    if from.is_null() {
        return NULL;
    }
    if frames < 0 {
        return ILLEGAL_ARGUMENT;
    }
    // The callback is what gives its sound.
    if s.of.fill.is_some() {
        return INVALID_STATE;
    }
    let end = time().saturating_add(ns.max(0));
    let mut done = 0;
    let mut n = s.now();
    loop {
        if n.state == CLOSED {
            return INVALID_STATE;
        }
        let ahead = n.played.written - n.played.read;
        let some = (i64::from(n.size) - ahead).clamp(0, (frames - done).into());
        n.played.give(some);
        done += some as c_int;
        let left = end - time();
        if done == frames || left <= 0 {
            return done;
        }
        let needed = n.played.lasts((frames - done).min(burst(s.of.settings[RATE])).into());
        let ns = if n.state == STARTED { needed.min(left) } else { left };
        n = s.wait(n, ns);
    }
}

pub extern "C" fn get<const AT: usize>(s: &Stream) -> c_int {
    s.of.settings[AT]
}
pub extern "C" fn whether<const AT: usize>(s: &Stream) -> bool {
    s.of.settings[AT] != 0
}
pub extern "C" fn per_burst(s: &Stream) -> c_int {
    burst(s.of.settings[RATE])
}
pub extern "C" fn size(s: &Stream) -> c_int {
    s.now().size
}
pub extern "C" fn set_size(s: &Stream, frames: c_int) -> c_int {
    let mut n = s.now();
    n.size = frames.clamp(burst(s.of.settings[RATE]), s.of.settings[CAPACITY]);
    n.size
}
pub extern "C" fn gaps(s: &Stream) -> c_int {
    s.now().played.gaps
}
pub extern "C" fn written(s: &Stream) -> i64 {
    s.now().played.written
}
pub extern "C" fn played(s: &Stream) -> i64 {
    s.now().played.read
}

/// A frame, and when it was heard. The clock is CLOCK_MONOTONIC or CLOCK_BOOTTIME, which are one here: nothing sleeps.
pub unsafe extern "C" fn timestamp(s: &Stream, _clock: c_int, frame: *mut i64, at: *mut i64) -> c_int {
    let n = s.now();
    if n.state != STARTED {
        return INVALID_STATE;
    }
    if frame.is_null() || at.is_null() {
        return NULL;
    }
    // SAFETY: the library's places for both.
    unsafe {
        frame.write(n.played.read);
        at.write(n.played.since.unwrap_or_default());
    }
    OK
}

pub extern "C" fn result_text(n: c_int) -> *const c_char {
    let text: &CStr = match n {
        0 => c"AAUDIO_OK",
        -899 => c"AAUDIO_ERROR_DISCONNECTED",
        -898 => c"AAUDIO_ERROR_ILLEGAL_ARGUMENT",
        -896 => c"AAUDIO_ERROR_INTERNAL",
        -895 => c"AAUDIO_ERROR_INVALID_STATE",
        -892 => c"AAUDIO_ERROR_INVALID_HANDLE",
        -890 => c"AAUDIO_ERROR_UNIMPLEMENTED",
        -889 => c"AAUDIO_ERROR_UNAVAILABLE",
        -888 => c"AAUDIO_ERROR_NO_FREE_HANDLES",
        -887 => c"AAUDIO_ERROR_NO_MEMORY",
        -886 => c"AAUDIO_ERROR_NULL",
        -885 => c"AAUDIO_ERROR_TIMEOUT",
        -884 => c"AAUDIO_ERROR_WOULD_BLOCK",
        -883 => c"AAUDIO_ERROR_INVALID_FORMAT",
        -882 => c"AAUDIO_ERROR_OUT_OF_RANGE",
        -881 => c"AAUDIO_ERROR_NO_SERVICE",
        -880 => c"AAUDIO_ERROR_INVALID_RATE",
        _ => c"Unrecognized",
    };
    text.as_ptr()
}

pub extern "C" fn state_text(n: c_int) -> *const c_char {
    let text: &CStr = match n {
        0 => c"AAUDIO_STREAM_STATE_UNINITIALIZED",
        1 => c"AAUDIO_STREAM_STATE_UNKNOWN",
        2 => c"AAUDIO_STREAM_STATE_OPEN",
        3 => c"AAUDIO_STREAM_STATE_STARTING",
        4 => c"AAUDIO_STREAM_STATE_STARTED",
        5 => c"AAUDIO_STREAM_STATE_PAUSING",
        6 => c"AAUDIO_STREAM_STATE_PAUSED",
        7 => c"AAUDIO_STREAM_STATE_FLUSHING",
        8 => c"AAUDIO_STREAM_STATE_FLUSHED",
        9 => c"AAUDIO_STREAM_STATE_STOPPING",
        10 => c"AAUDIO_STREAM_STATE_STOPPED",
        11 => c"AAUDIO_STREAM_STATE_CLOSING",
        12 => c"AAUDIO_STREAM_STATE_CLOSED",
        13 => c"AAUDIO_STREAM_STATE_DISCONNECTED",
        _ => c"Unrecognized",
    };
    text.as_ptr()
}

#[cfg(test)]
pub fn playing(rate: i64, now: i64) -> Played {
    let mut p = Played { rate, ..Played::default() };
    p.go(now);
    p
}
#[cfg(test)]
impl Played {
    pub fn given(&mut self, frames: i64, now: i64) -> (i64, i64, c_int) {
        self.at(now);
        self.give(frames);
        (self.written, self.read, self.gaps)
    }
}
