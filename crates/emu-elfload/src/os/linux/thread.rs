//! Thread-local variables of Android's libraries on x86-64 Linux.
//!
//! The thread pointer stays glibc's. A library's code is x86-64 and reads `%fs` for the same few things on both sides
//! (the pointer to the block at `%fs:0`, the stack guard at `%fs:0x28`), and for nothing else the loader lets it:
//! `memory`'s scan of its code refuses a library that reads or writes another of bionic's slots, which here are
//! glibc's (its descriptor, its list of dynamic vectors, its pointer guard). So no thread is changed and no store of
//! a library can reach what glibc keeps.
//!
//! A thread-local variable is reached the way a shared object's code asks for it, `__tls_get_addr` on an index that
//! `DTPMOD64` and `DTPOFF64` write: the module is the number of the library's block (one more than its place here,
//! as 0 is no module), the offset the variable's place in it. `TPOFF64`, for an initial-exec variable, would need a
//! place at a fixed distance below the thread pointer in every thread, which glibc made for the ones that exist, so a
//! library with one is refused when it is loaded.
//!
//! What a thread has is one block under one key of glibc's: the address of its copy of each library's variables,
//! made when it first asks. The key's destructor waits a round before it frees them (glibc calls each destructor again
//! while a value is left), so that the destructors that libraries' thread-local objects have, which come from keys
//! made after this one, run on variables that are still there.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};

use crate::sys::{self, Key};

/// How many libraries can have thread-local variables.
pub const BLOCKS: usize = 63;

/// What a library's code passes to `__tls_get_addr`: the two words that `DTPMOD64` and `DTPOFF64` write.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Index {
    pub module: u64,
    pub offset: u64,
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

    /// How many bytes a copy has.
    pub fn size(&self) -> usize {
        self.layout.size()
    }

    fn copy(&self) -> *mut u8 {
        // SAFETY: the layout has a size, and what is copied is no longer than that (`new`).
        unsafe {
            let at = alloc_zeroed(self.layout);
            if at.is_null() {
                std::alloc::handle_alloc_error(self.layout);
            }
            std::ptr::copy_nonoverlapping(self.first.as_ptr(), at, self.first.len());
            at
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

/// A thread's copies: the address of each block's, or null before it asks.
struct Own {
    copies: [*mut u8; BLOCKS],
    /// How many times the destructor was called with this block: it frees on the second.
    rounds: u8,
}

/// The key, or `None` when the process has no key left.
fn key() -> Option<Key> {
    static KEY: OnceLock<Option<Key>> = OnceLock::new();
    *KEY.get_or_init(|| {
        let mut key = 0;
        // SAFETY: `end` takes what `own` put under this key, and the key is a place for one.
        (unsafe { sys::pthread_key_create(&mut key, Some(end)) } == 0).then_some(key)
    })
}

/// Whether the key for each thread's copies could be made, which the first call tries.
pub fn ready() -> bool {
    key().is_some()
}

/// This thread's block, made when it is first asked for, and again for a library's code that runs after it was given
/// back at the thread's end.
fn own() -> *mut Own {
    let Some(key) = key() else { sys::end() };
    // SAFETY: what is under the key is null or the block `Box::into_raw` made below.
    unsafe {
        let at = sys::pthread_getspecific(key).cast::<Own>();
        if !at.is_null() {
            return at;
        }
        let new = Box::into_raw(Box::new(Own { copies: [std::ptr::null_mut(); BLOCKS], rounds: 0 }));
        sys::pthread_setspecific(key, new.cast());
        new
    }
}

/// `__tls_get_addr`: where the variable of this index is in this thread.
///
/// # Safety
/// `index` is what a library's code holds: written by `DTPMOD64` and `DTPOFF64` of this loader.
pub unsafe extern "C" fn tls_get_addr(index: *const Index) -> *mut u8 {
    // SAFETY: the library's own words, as the convention has them.
    let Index { module, offset } = unsafe { index.read() };
    let Some(n) = usize::try_from(module).ok().and_then(|m| m.checked_sub(1)).filter(|&n| n < BLOCKS) else {
        say!("a library asked for the thread-local variables of module {module}, which is none");
        sys::end()
    };
    // SAFETY: null, or what `publish` put there, which is never freed.
    let Some(block) = (unsafe { VARIABLES[n].load(Ordering::Acquire).as_ref() }) else {
        say!("a library asked for the thread-local variables of module {module} before they were published");
        sys::end()
    };
    let own = own();
    // SAFETY: this thread's block, which only this thread touches.
    unsafe {
        let copy = &mut (*own).copies[n];
        if copy.is_null() {
            *copy = block.copy();
        }
        copy.wrapping_add(offset as usize)
    }
}

/// The thread ends: the first round leaves everything, the second gives it back.
unsafe extern "C" fn end(pointer: *mut c_void) {
    let own = pointer.cast::<Own>();
    // SAFETY: the block `own` made, which pthread emptied from the key before it called; its copies were made with the
    // layouts of the blocks, which are never freed.
    unsafe {
        (*own).rounds += 1;
        if (*own).rounds < 2 {
            if let Some(key) = key() {
                sys::pthread_setspecific(key, pointer);
            }
            return;
        }
        let own = Box::from_raw(own);
        for (copy, v) in own.copies.iter().zip(all()) {
            if !copy.is_null() {
                dealloc(*copy, v.layout);
            }
        }
    }
}
