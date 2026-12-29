//! Android's thread pointer. macOS keeps its own meaning in TPIDR_EL0 and rewrites it at each context switch, so each
//! `mrs xN, TPIDR_EL0` of a library becomes a branch to code that reads a pthread key's slot instead (`thunk::read`).
//!
//! What a thread has of Android's is one block under one key of the Mac's: the words around its thread pointer, its
//! copies of the libraries' thread-local variables, and what it set under Android's keys. In which order all that ends
//! with the thread is `emu-libset`'s to say.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock, PoisonError};

use emu_libset::{Keys, Thread, ThreadEnd};

use crate::memory::{Area, Thunks};
use crate::sys::{self, Key};
use crate::thunk;

/// The words on each side of the thread pointer. bionic's own slots are the first few above it, and a library's
/// compiler asks for the stack guard, the fifth. Below it are the addresses of the thread's copies of the libraries'
/// thread-local variables.
const SLOTS: usize = 64;
/// How many libraries can have thread-local variables.
pub const BLOCKS: usize = SLOTS - 1;

#[repr(C)]
struct Own {
    words: [u64; 2 * SLOTS],
    thread: Thread,
}

struct State {
    key: Key,
    guard: u64,
    /// `thunk::variable_place`, or `None` where the key is out of its reach: then `thunk::read` refuses it too.
    place: Option<Area>,
}

// SAFETY: numbers, and code that nothing writes any more.
unsafe impl Send for State {}
// SAFETY: as above.
unsafe impl Sync for State {}

/// `None` when the process has no key left.
fn state() -> Option<&'static State> {
    static STATE: OnceLock<Option<State>> = OnceLock::new();
    STATE
        .get_or_init(|| {
            let (mut key, mut guard) = (0, 0u64);
            // SAFETY: `end` takes what `own` put under this key, and the key is a place for one.
            let done = unsafe { sys::pthread_key_create(&mut key, Some(end)) };
            // SAFETY: a place for eight bytes.
            unsafe { sys::arc4random_buf((&raw mut guard).cast(), 8) };
            let place = thunk::variable_place(key, slow()).and_then(|code| {
                let mut t = Thunks::for_all(std::slice::from_ref(&code))?;
                t.push(&code)?;
                t.finish().ok()
            });
            (done == 0).then_some(State { key, guard, place })
        })
        .as_ref()
}

/// Whether libraries can have a thread pointer at all.
pub fn ready() -> bool {
    state().is_some_and(|s| s.place.is_some())
}

/// The key, or one that `thunk::read` refuses.
pub fn key() -> u64 {
    state().map_or(u64::MAX, |s| s.key)
}

/// The value a library compares its stack with.
#[cfg(test)]
pub fn guard() -> u64 {
    state().map_or(0, |s| s.guard)
}

/// The code that says where a thread-local variable is.
pub fn variable_place() -> u64 {
    let Some(place) = state().and_then(|s| s.place.as_ref()) else { sys::end() };
    place.address()
}

/// Where block `n`'s address is kept, in bytes from the thread pointer.
pub fn slot(n: usize) -> u64 {
    (8 * n as u64).wrapping_sub(8 * SLOTS as u64)
}

/// Where a thread's first read goes.
pub fn slow() -> u64 {
    make_keeping_registers as *const () as u64
}

/// What each thread's copy of a library's thread-local variables is made from.
#[derive(Debug)]
pub struct Variables {
    first: Box<[u8]>,
    layout: Layout,
}

impl Variables {
    /// `size` bytes that start with `first`; the rest is zero. `None` for an alignment that isn't a power of two.
    pub fn new(first: Box<[u8]>, size: usize, align: usize) -> Option<Variables> {
        let layout = Layout::from_size_align(size.max(1), align.max(16)).ok()?;
        (first.len() <= size).then_some(Variables { first, layout })
    }

    fn copy(&self) -> u64 {
        // SAFETY: the layout has a size, and what is copied is no longer than that (`new`).
        unsafe {
            let at = alloc_zeroed(self.layout);
            if at.is_null() {
                std::alloc::handle_alloc_error(self.layout);
            }
            std::ptr::copy_nonoverlapping(self.first.as_ptr(), at, self.first.len());
            at as u64
        }
    }
}

/// Block by block, and never changed: a library stays.
static VARIABLES: [AtomicPtr<Variables>; BLOCKS] = [const { AtomicPtr::new(std::ptr::null_mut()) }; BLOCKS];

/// The blocks in use, in order.
fn all() -> impl Iterator<Item = &'static Variables> {
    // SAFETY: null, or what `publish` put there, which is never freed.
    VARIABLES.iter().map_while(|v| unsafe { v.load(Ordering::Acquire).as_ref() })
}

/// The next free one. It stays that until `publish`, as only one thread at a time links libraries.
pub fn free_block() -> usize {
    all().count()
}

/// From here on each thread makes a copy of block `n` when it first asks for a variable there.
pub fn publish(n: usize, variables: Variables) {
    VARIABLES[n].store(Box::into_raw(Box::new(variables)), Ordering::Release);
}

static KEYS: LazyLock<Mutex<Keys>> = LazyLock::new(Mutex::default);

/// Android's keys (`pthread_key_create`).
pub fn keys<T>(f: impl FnOnce(&mut Keys) -> T) -> T {
    f(&mut KEYS.lock().unwrap_or_else(PoisonError::into_inner))
}

/// What this thread set under them, and what it does when it ends.
pub fn with<T>(f: impl FnOnce(&mut Thread, &Keys) -> T) -> T {
    let own = own();
    // SAFETY: this thread's own block, whose `thread` only this function touches; every `f` is one of `emu-libset`'s
    // functions, which call nothing that comes back here.
    keys(|k| f(unsafe { &mut (*own).thread }, k))
}

/// This thread's block, made when it is first asked for, and again for a library's code that runs after the block was
/// given back at the thread's end.
fn own() -> *mut Own {
    let Some(s) = state() else { sys::end() };
    // SAFETY: what is under the key is null or the middle of the words that a block starts with.
    unsafe {
        let pointer = sys::pthread_getspecific(s.key).cast::<u64>();
        if !pointer.is_null() {
            return pointer.sub(SLOTS).cast();
        }
        let mut new = Box::new(Own { words: [0; 2 * SLOTS], thread: Thread::default() });
        new.words[SLOTS + 1] = sys::pthread_self() as u64;
        new.words[SLOTS + 5] = s.guard;
        new.thread.touch();
        let new = Box::into_raw(new);
        sys::pthread_setspecific(s.key, new.cast::<u64>().add(SLOTS).cast());
        new
    }
}

/// Makes this thread's block, and its copies of the variables of each library that is there by now.
extern "C" fn make() {
    let own = own();
    for (n, v) in all().enumerate() {
        // SAFETY: a word of this thread's block below its thread pointer, which is for this alone.
        unsafe {
            let word = (&raw mut (*own).words).cast::<u64>().add(n);
            if word.read() == 0 {
                word.write(v.copy());
            }
        }
    }
}

/// The thread ends: Android's destructors run first, and find their block still there.
unsafe extern "C" fn end(pointer: *mut c_void) {
    // SAFETY: the key this value was under, which pthread emptied before it called.
    unsafe { sys::pthread_setspecific(key(), pointer) };
    while let ThreadEnd::Call(f, argument) = with(|t, k| t.end(k)) {
        // SAFETY: a library gave this address as a function's that takes one pointer, and this argument for it.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut c_void)>(f.0 as usize)(argument as *mut c_void) };
    }
    // SAFETY: the block `own` made, which nothing has any more once it isn't under the key, and the copies that `make`
    // made with these layouts.
    unsafe {
        sys::pthread_setspecific(key(), std::ptr::null());
        let own = Box::from_raw(pointer.cast::<u64>().sub(SLOTS).cast::<Own>());
        for (v, &at) in all().zip(&own.words).filter(|(_, at)| **at != 0) {
            dealloc(at as *mut u8, v.layout);
        }
    }
}

pub(crate) use crate::arch::keeping_registers;

keeping_registers! {
    /// Calls [`make`] with every register live: a read of the thread pointer is one instruction to compiled code, which
    /// keeps values in every other register over it. Only x30, which the caller saved, is lost.
    make_keeping_registers, make
}
