//! `ALooper`, `libandroid.so`'s name for a thread's Looper, with the files a library has it watch.
//!
//! The framework's own message queue on this host waits for messages alone. So a Java Looper's files are watched by a
//! thread of this module's, which has the Looper call the library back in its own thread; and a thread that has no Java
//! Looper waits in `ALooper_pollOnce` itself, as on Android.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use crate::bionic::events::{self, Told};
use crate::jni::{self, Env, Object};

pub type Callback = extern "C" fn(c_int, c_int, *mut c_void) -> c_int;

/// A file that is watched.
#[derive(Clone, Copy)]
struct Watched {
    file: c_int,
    /// What pollOnce answers for it, or its callback.
    ident: c_int,
    call: Option<Callback>,
    data: *mut c_void,
}
// SAFETY: the library's own pointer, only ever handed back to it.
unsafe impl Send for Watched {}

/// `ALooper`. Never given back: the library counts, and a Java Looper keeps its own.
pub struct Looper {
    /// An epoll, whose data is a key of `files`.
    queue: c_int,
    /// An eventfd that `ALooper_wake` writes, key 0.
    waker: c_int,
    files: Mutex<BTreeMap<u64, Watched>>,
    /// The thread's `android.os.Looper`, a global reference; null when it has none.
    java: AtomicPtr<c_void>,
    count: AtomicU32,
}

const WAKE: c_int = -1;
const CALLED: c_int = -2;
const TIMEOUT: c_int = -3;
const FAILED: c_int = -4;
/// EPOLLONESHOT: a file says nothing more until its callback is through.
const ONCE: u32 = 1 << 30;

static KEYS: AtomicU64 = AtomicU64::new(1);
/// Which Looper a key's file belongs to.
static ALL: Mutex<BTreeMap<u64, &'static Looper>> = Mutex::new(BTreeMap::new());

thread_local!(static HERE: Cell<Option<&'static Looper>> = const { Cell::new(None) });

fn held<T>(m: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn made(java: Object) -> Option<&'static Looper> {
    let (queue, waker) = (events::epoll_create1(0), events::eventfd(0, 0x800));
    if queue < 0 || waker < 0 {
        return None;
    }
    // SAFETY: an event of this function's.
    unsafe { events::epoll_ctl(queue, 1, waker, &Told { events: 1, data: 0 }) };
    let looper: &'static Looper =
        Box::leak(Box::new(Looper { queue, waker, files: Mutex::default(), java: AtomicPtr::new(java), count: AtomicU32::new(1) }));
    if !java.is_null() {
        let run = move || looper.watch();
        std::thread::Builder::new().name("ALooper".into()).spawn(run).ok()?;
    }
    Some(looper)
}

/// This thread's, made for its Java Looper when it has one.
fn here() -> Option<&'static Looper> {
    if let Some(l) = HERE.get() {
        return Some(l);
    }
    let java = crate::calls::vm().and_then(|vm| {
        jni::here(vm, |e| {
            let one = crate::calls::ask(e, c"looper", c"()Landroid/os/Looper;", &[])?;
            let kept = e.global(one);
            e.drop_local(one);
            Some(kept as usize)
        })?
    })?;
    let looper = made(java as Object);
    HERE.set(looper);
    looper
}

fn pointer(l: Option<&'static Looper>) -> *const Looper {
    l.map_or(std::ptr::null(), std::ptr::from_ref)
}

pub extern "C" fn for_thread() -> *const Looper {
    pointer(here())
}
/// Its one option allows files with no callback, which `add` takes in any case.
pub extern "C" fn prepare(_options: c_int) -> *const Looper {
    if let Some(l) = here() {
        return l;
    }
    let looper = made(std::ptr::null_mut());
    HERE.set(looper);
    pointer(looper)
}
pub extern "C" fn acquire(l: &'static Looper) {
    l.count.fetch_add(1, Ordering::Relaxed);
}
pub extern "C" fn release(l: &'static Looper) {
    l.count.fetch_sub(1, Ordering::Relaxed);
}
pub extern "C" fn wake(l: &'static Looper) {
    // SAFETY: the eventfd's number.
    unsafe { events::eventfd_write(l.waker, 1) };
}

/// ALOOPER_EVENT_INPUT and OUTPUT as epoll's, and what epoll said as Android's.
fn asked(events: c_int) -> u32 {
    u32::from(events & 1 != 0) | if events & 2 != 0 { 4 } else { 0 }
}
fn told(events: u32) -> c_int {
    [(1, 1), (4, 2), (8, 4), (0x10, 8)].iter().filter(|t| events & t.0 != 0).fold(0, |all, t| all | t.1)
}

pub extern "C" fn add(l: &'static Looper, file: c_int, ident: c_int, events: c_int, call: Option<Callback>, data: *mut c_void) -> c_int {
    // Java's keep the bits they don't know to themselves too.
    if call.is_none() && ident < 0 {
        return -1;
    }
    remove(l, file);
    let key = KEYS.fetch_add(1, Ordering::Relaxed);
    held(&ALL).insert(key, l);
    held(&l.files).insert(key, Watched { file, ident: if call.is_some() { CALLED } else { ident }, call, data });
    // SAFETY: an event of this function's.
    if unsafe { events::epoll_ctl(l.queue, 1, file, &Told { events: asked(events) | l.once(), data: key }) } == 0 {
        // Kept to be said again, after its callback.
        held(&ASKED).insert(key, asked(events));
        return 1;
    }
    forget(l, key);
    -1
}
static ASKED: Mutex<BTreeMap<u64, u32>> = Mutex::new(BTreeMap::new());

fn forget(l: &'static Looper, key: u64) -> Option<Watched> {
    held(&ALL).remove(&key);
    held(&ASKED).remove(&key);
    held(&l.files).remove(&key)
}

/// 1 when the file was watched, 0 when not. Its callback is not called once this is through, but by this very call.
pub extern "C" fn remove(l: &'static Looper, file: c_int) -> c_int {
    let key = held(&l.files).iter().find(|(_, w)| w.file == file).map(|(k, _)| *k);
    let Some(key) = key else { return 0 };
    forget(l, key);
    // SAFETY: takes no event. That the file is closed already is no failure.
    unsafe { events::epoll_ctl(l.queue, 2, file, std::ptr::null()) };
    1
}

impl Looper {
    fn once(&self) -> u32 {
        if self.java.load(Ordering::Relaxed).is_null() { 0 } else { ONCE }
    }

    /// Calls a file's callback, in the Looper's thread: one that answers 0 is through with the file.
    fn call(&'static self, key: u64, events: u32) {
        let Some(w) = held(&self.files).get(&key).copied() else { return };
        let Some(call) = w.call else { return };
        if call(w.file, told(events), w.data) == 0 {
            if held(&self.files).contains_key(&key) {
                remove(self, w.file);
            }
            return;
        }
        if self.once() != 0
            && let Some(asked) = held(&ASKED).get(&key).copied()
        {
            // SAFETY: an event of this function's.
            unsafe { events::epoll_ctl(self.queue, 3, w.file, &Told { events: asked | ONCE, data: key }) };
        }
    }

    /// The thread that watches a Java Looper's files.
    fn watch(&'static self) {
        let mut came = [Told::default(); 16];
        loop {
            // SAFETY: room for as many as is said.
            let n = unsafe { events::epoll_wait(self.queue, came.as_mut_ptr(), 16, -1) };
            // EINTR alone: the queue is never closed.
            for t in came.iter().take(n.max(0) as usize) {
                if t.data == 0 {
                    self.woken();
                    continue;
                }
                let (looper, key, events) = (self.java.load(Ordering::Relaxed), t.data as i64, i64::from(t.events));
                let Some(vm) = crate::calls::vm() else { return };
                jni::here(vm, |e| {
                    crate::calls::ask(e, c"post", c"(Landroid/os/Looper;JJ)Ljava/lang/Object;", &[looper as i64, key, events]);
                });
            }
        }
    }

    fn woken(&self) {
        let mut n = 0;
        // SAFETY: room for one.
        unsafe { events::eventfd_read(self.waker, &mut n) };
    }

    /// One wait, as `pollOnce`; `out` is where the file, its events and its data go.
    fn poll(&'static self, milliseconds: c_int, out: [*mut c_void; 3]) -> c_int {
        let mut came = [Told::default(); 16];
        // SAFETY: room for as many as is said.
        let n = unsafe { events::epoll_wait(self.queue, came.as_mut_ptr(), 16, milliseconds) };
        let mut answer = match n {
            ..0 => return FAILED,
            0 => return TIMEOUT,
            _ => WAKE,
        };
        for t in &came[..n as usize] {
            if t.data == 0 {
                self.woken();
                continue;
            }
            let Some(w) = held(&self.files).get(&{ t.data }).copied() else { continue };
            if w.call.is_some() {
                self.call(t.data, t.events);
                answer = CALLED;
            } else {
                // The others with none are still there for the next.
                // SAFETY: places of the caller's, or null.
                unsafe {
                    if !out[0].is_null() {
                        out[0].cast::<c_int>().write(w.file);
                    }
                    if !out[1].is_null() {
                        out[1].cast::<c_int>().write(told(t.events));
                    }
                    if !out[2].is_null() {
                        out[2].cast::<*mut c_void>().write(w.data);
                    }
                }
                return w.ident;
            }
        }
        answer
    }
}

pub extern "C" fn poll_once(milliseconds: c_int, file: *mut c_void, events: *mut c_void, data: *mut c_void) -> c_int {
    here().map_or(FAILED, |l| l.poll(milliseconds, [file, events, data]))
}
/// Until something but a callback ends the wait.
pub extern "C" fn poll_all(milliseconds: c_int, file: *mut c_void, events: *mut c_void, data: *mut c_void) -> c_int {
    let end = (milliseconds >= 0).then(|| std::time::Instant::now() + std::time::Duration::from_millis(milliseconds as u64));
    loop {
        let left = end.map_or(-1, |e| e.saturating_duration_since(std::time::Instant::now()).as_millis() as c_int);
        let answer = poll_once(left, file, events, data);
        if answer != CALLED {
            return answer;
        }
        if left == 0 {
            return TIMEOUT;
        }
    }
}

/// What `post` had the Looper run.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[cfg_attr(
    not(all(target_os = "macos", target_arch = "aarch64")),
    allow(dead_code, reason = "ART calls it by its name; the tests that call it are the Mac's")
)]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_ready(_e: Env, _class: Object, key: i64, events: i64) {
    let looper = held(&ALL).get(&(key as u64)).copied();
    if let Some(l) = looper {
        l.call(key as u64, events as u32);
    }
}
