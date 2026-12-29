//! `AInputQueue` and `AInputEvent`: the touches and keys of a window that a library draws by itself. Java's InputQueue hands
//! each event over, and is told when the library is through with it.

use std::collections::VecDeque;
use std::ffi::{c_int, c_void};
use std::sync::{Mutex, PoisonError};

use crate::bionic::events;
use crate::calls::{ask, vm};
use crate::jni::{self, Env, Object};
use crate::looper::{self, Looper};
use crate::window::told;

/// `AInputQueue`. Never given back: a library may hold on to it, and an app has one or two.
pub struct Queue {
    /// Java's, a global reference to a WeakReference.
    java: usize,
    /// An eventfd that can be read while an event waits.
    waker: c_int,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    waiting: VecDeque<Box<Event>>,
    last: i64,
    looper: Option<&'static Looper>,
}

/// What a finger, or whatever else points, did at one time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sample {
    /// In ns.
    pub time: i64,
    /// Each pointer's axes, by Android's numbers for them, and then its place on the screen.
    pub axes: Vec<[f32; AXES + 2]>,
}
/// Up to AXIS_HSCROLL.
const AXES: usize = 11;

/// `AInputEvent`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    number: i64,
    /// 1 is a key, and 2 a motion.
    pub kind: c_int,
    pub source: c_int,
    pub device: c_int,
    pub action: c_int,
    pub flags: c_int,
    pub meta: c_int,
    /// In ns.
    pub down: i64,
    pub time: i64,
    /// A key's: its code, its scan code and how often it was repeated. A motion's: its buttons and the edges it touches.
    pub more: [c_int; 3],
    pub offset: [f32; 2],
    pub precision: [f32; 2],
    /// Each pointer's id and kind of tool.
    pub pointers: Vec<[c_int; 2]>,
    /// Those before the event's own, which is the last.
    pub samples: Vec<Sample>,
}

/// Set in a key's flags the first time it comes: the window's keyboard may take it before the library.
const FIRST_TO_THE_KEYBOARD: c_int = 0x2000_0000;

/// Reads what Java packed (`Natives.event`).
struct Packed<'a>(&'a [u8]);
impl Packed<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (one, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(*one)
    }
    fn int(&mut self) -> Option<c_int> {
        self.take().map(i32::from_le_bytes)
    }
    fn long(&mut self) -> Option<i64> {
        self.take().map(i64::from_le_bytes)
    }
    fn float(&mut self) -> Option<f32> {
        self.take().map(f32::from_le_bytes)
    }
}

pub fn read(bytes: &[u8]) -> Option<Event> {
    let mut p = Packed(bytes);
    let mut e = Event {
        number: 0,
        kind: p.int()?,
        source: p.int()?,
        device: p.int()?,
        action: p.int()?,
        flags: p.int()?,
        meta: p.int()?,
        down: p.long()?,
        time: p.long()?,
        more: [p.int()?, p.int()?, p.int()?],
        ..Event::default()
    };
    if e.kind == 1 {
        return Some(e);
    }
    e.offset = [p.float()?, p.float()?];
    e.precision = [p.float()?, p.float()?];
    let (pointers, samples) = (p.int()?, p.int()?);
    for _ in 0..pointers {
        e.pointers.push([p.int()?, p.int()?]);
    }
    for _ in 0..samples {
        let mut s = Sample { time: p.long()?, axes: Vec::new() };
        for _ in 0..pointers {
            let mut axes = [0.0; AXES + 2];
            for a in &mut axes {
                *a = p.float()?;
            }
            s.axes.push(axes);
        }
        e.samples.push(s);
    }
    (!e.samples.is_empty() && pointers > 0).then_some(e)
}

fn state(q: &Queue) -> std::sync::MutexGuard<'_, State> {
    q.state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `InputQueue`'s natives.
pub extern "C" fn java_make(e: Env, _class: Object, java: Object, _messages: Object) -> i64 {
    let waker = events::eventfd(0, 0x800);
    let q: &'static Queue = Box::leak(Box::new(Queue { java: e.global(java) as usize, waker, state: Mutex::default() }));
    std::ptr::from_ref(q) as i64
}
pub extern "C" fn java_drop(_e: Env, _class: Object, q: &'static Queue) {
    detach(q);
    state(q).waiting.clear();
}
fn send(e: Env, q: &'static Queue, event: Object, flags: c_int) -> i64 {
    let Some(mut one) = told(e, c"event", c"(Landroid/view/InputEvent;)[B", &[event as i64]).and_then(|b| read(&b)) else { return 0 };
    let mut s = state(q);
    s.last += 1;
    one.number = s.last;
    one.flags |= flags;
    s.waiting.push_back(Box::new(one));
    // SAFETY: the eventfd's number.
    unsafe { events::eventfd_write(q.waker, 1) };
    s.last
}
pub extern "C" fn java_key(e: Env, _class: Object, q: &'static Queue, event: Object, first: u8) -> i64 {
    send(e, q, event, if first != 0 { FIRST_TO_THE_KEYBOARD } else { 0 })
}
pub extern "C" fn java_motion(e: Env, _class: Object, q: &'static Queue, event: Object) -> i64 {
    send(e, q, event, 0)
}

pub extern "C" fn attach(q: &'static Queue, looper: &'static Looper, ident: c_int, call: Option<looper::Callback>, data: *mut c_void) {
    detach(q);
    looper::add(looper, q.waker, ident, 1, call, data);
    state(q).looper = Some(looper);
}
pub extern "C" fn detach(q: &'static Queue) {
    let was = state(q).looper.take();
    if let Some(l) = was {
        looper::remove(l, q.waker);
    }
}
pub extern "C" fn has_events(q: &Queue) -> c_int {
    c_int::from(!state(q).waiting.is_empty())
}

/// The next event, or EAGAIN's number.
pub unsafe extern "C" fn next(q: &Queue, to: *mut *mut Event) -> c_int {
    let mut s = state(q);
    let one = s.waiting.pop_front();
    if s.waiting.is_empty() {
        let mut count = 0;
        // SAFETY: the eventfd's number, and a place for its count.
        unsafe { events::eventfd_read(q.waker, &mut count) };
    }
    // SAFETY: the library's place for a pointer.
    unsafe { to.write(one.map_or(std::ptr::null_mut(), Box::into_raw)) };
    // SAFETY: just written.
    if unsafe { (*to).is_null() } { -11 } else { 0 }
}

/// Whether the keyboard took it. This phone's takes nothing: the event comes again, for the library.
pub unsafe extern "C" fn before(q: &Queue, event: *mut Event) -> c_int {
    // SAFETY: one of `next`'s that isn't finished.
    if unsafe { (*event).kind != 1 || (*event).flags & FIRST_TO_THE_KEYBOARD == 0 } {
        return 0;
    }
    // SAFETY: as above.
    unsafe { finish(q, event, 0) };
    1
}

pub unsafe extern "C" fn finish(q: &Queue, event: *mut Event, handled: c_int) {
    // SAFETY: one of `next`'s, which the library is done with.
    let one = unsafe { Box::from_raw(event) };
    if let Some(vm) = vm() {
        let what = [q.java as i64, one.number, i64::from(handled != 0)];
        jni::here(vm, |e| ask(e, c"finished", c"(Ljava/lang/ref/WeakReference;JZ)Ljava/lang/Object;", &what));
    }
}

pub extern "C" fn kind(e: &Event) -> c_int {
    e.kind
}
pub extern "C" fn source(e: &Event) -> c_int {
    e.source
}
pub extern "C" fn device(e: &Event) -> c_int {
    e.device
}
pub extern "C" fn action(e: &Event) -> c_int {
    e.action
}
pub extern "C" fn flags(e: &Event) -> c_int {
    e.flags & !FIRST_TO_THE_KEYBOARD
}
pub extern "C" fn meta(e: &Event) -> c_int {
    e.meta
}
pub extern "C" fn down(e: &Event) -> i64 {
    e.down
}
pub extern "C" fn time(e: &Event) -> i64 {
    e.time
}
/// A key's code, or a motion's buttons.
pub extern "C" fn first(e: &Event) -> c_int {
    e.more[0]
}
/// A key's scan code, or a motion's edges.
pub extern "C" fn second(e: &Event) -> c_int {
    e.more[1]
}
pub extern "C" fn repeats(e: &Event) -> c_int {
    e.more[2]
}
pub extern "C" fn offset_x(e: &Event) -> f32 {
    e.offset[0]
}
pub extern "C" fn offset_y(e: &Event) -> f32 {
    e.offset[1]
}
pub extern "C" fn precision_x(e: &Event) -> f32 {
    e.precision[0]
}
pub extern "C" fn precision_y(e: &Event) -> f32 {
    e.precision[1]
}
pub extern "C" fn pointers(e: &Event) -> usize {
    e.pointers.len()
}
pub extern "C" fn pointer_id(e: &Event, at: usize) -> c_int {
    e.pointers.get(at).map_or(-1, |p| p[0])
}
pub extern "C" fn tool(e: &Event, at: usize) -> c_int {
    e.pointers.get(at).map_or(0, |p| p[1])
}
pub extern "C" fn history(e: &Event) -> usize {
    e.samples.len().saturating_sub(1)
}
pub extern "C" fn history_time(e: &Event, at: usize) -> i64 {
    e.samples.get(at).map_or(0, |s| s.time)
}

fn at(e: &Event, sample: usize, pointer: usize, axis: usize) -> f32 {
    e.samples.get(sample).and_then(|s| s.axes.get(pointer)?.get(axis)).copied().unwrap_or(0.0)
}
/// One axis of a pointer, now and in the history.
pub extern "C" fn now<const AXIS: usize>(e: &Event, pointer: usize) -> f32 {
    at(e, history(e), pointer, AXIS)
}
pub extern "C" fn past<const AXIS: usize>(e: &Event, pointer: usize, sample: usize) -> f32 {
    at(e, sample, pointer, AXIS)
}
pub extern "C" fn axis(e: &Event, axis: c_int, pointer: usize) -> f32 {
    past_axis(e, axis, pointer, history(e))
}
pub extern "C" fn past_axis(e: &Event, axis: c_int, pointer: usize, sample: usize) -> f32 {
    usize::try_from(axis).ok().filter(|a| *a < AXES).map_or(0.0, |a| at(e, sample, pointer, a))
}
