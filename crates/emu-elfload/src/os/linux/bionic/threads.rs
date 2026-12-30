//! `pthread`'s mutexes, condition variables and read-write locks: glibc's own, on objects of Android's layout.
//!
//! The objects are as large as glibc's (40, 48 and 56 bytes), and bionic aligns them to 4 where glibc says 8. A mutex and
//! a read-write lock keep only `int`s that glibc reads and writes with 32-bit operations (the lock at 0, the kind at 16,
//! the readers and writers), which the processor does on a 4-aligned address as on any other. A condition variable does not:
//! glibc counts waiters in two 64-bit words, at 0 and 8, with locked operations, and one that straddles a cache line is a
//! split lock (slow, and a bus error where the host sets `split_lock_detect=fatal`). So a condition variable's glibc object
//! is kept apart, 8-aligned, and reached from the library's by a number in its first word, which a zeroed object (bionic's
//! static initializer) has none of: it is made on first use.
//!
//! What differs for a mutex is what a static initializer means: bionic's recursive and error-checking mutexes begin with
//! their type in the object's first word, where glibc keeps its lock, so such a mutex is made glibc's on its first use
//! here, and only while the rest of the object is what the initializer leaves. Semaphores are in `sem.rs`: bionic's is 16
//! bytes and glibc's 32, so glibc's can't live in it.

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};

/// Where glibc keeps a mutex's kind: an `int` at 16.
const KIND: usize = 16;
/// The bits of bionic's first word that say what kind a statically initialized mutex is: 1 recursive, 2 error-checking
/// (`PTHREAD_RECURSIVE_MUTEX_INITIALIZER_NP` and its kin).
const TYPE: u32 = 3 << 14;

unsafe extern "C" {
    #[link_name = "pthread_mutex_lock"]
    fn glibc_mutex_lock(m: *mut c_void) -> c_int;
    #[link_name = "pthread_mutex_trylock"]
    fn glibc_mutex_trylock(m: *mut c_void) -> c_int;
    #[link_name = "pthread_mutex_unlock"]
    fn glibc_mutex_unlock(m: *mut c_void) -> c_int;
    #[link_name = "pthread_mutex_init"]
    fn glibc_mutex_init(m: *mut c_void, attr: *const c_void) -> c_int;
    #[link_name = "pthread_mutex_destroy"]
    fn glibc_mutex_destroy(m: *mut c_void) -> c_int;
    #[link_name = "pthread_cond_broadcast"]
    fn glibc_cond_broadcast(c: *mut c_void) -> c_int;
    #[link_name = "pthread_cond_destroy"]
    fn glibc_cond_destroy(c: *mut c_void) -> c_int;
    #[link_name = "pthread_cond_init"]
    fn glibc_cond_init(c: *mut c_void, attr: *const c_void) -> c_int;
    #[link_name = "pthread_cond_signal"]
    fn glibc_cond_signal(c: *mut c_void) -> c_int;
    #[link_name = "pthread_cond_timedwait"]
    fn glibc_cond_timedwait(c: *mut c_void, m: *mut c_void, until: *const c_void) -> c_int;
    #[link_name = "pthread_cond_wait"]
    fn glibc_cond_wait(c: *mut c_void, m: *mut c_void) -> c_int;
    #[link_name = "pthread_rwlock_destroy"]
    fn glibc_rwlock_destroy(l: *mut c_void) -> c_int;
    #[link_name = "pthread_rwlock_init"]
    fn glibc_rwlock_init(l: *mut c_void, attr: *const c_void) -> c_int;
    #[link_name = "pthread_rwlock_rdlock"]
    fn glibc_rwlock_rdlock(l: *mut c_void) -> c_int;
    #[link_name = "pthread_rwlock_tryrdlock"]
    fn glibc_rwlock_tryrdlock(l: *mut c_void) -> c_int;
    #[link_name = "pthread_rwlock_trywrlock"]
    fn glibc_rwlock_trywrlock(l: *mut c_void) -> c_int;
    #[link_name = "pthread_rwlock_unlock"]
    fn glibc_rwlock_unlock(l: *mut c_void) -> c_int;
    #[link_name = "pthread_rwlock_wrlock"]
    fn glibc_rwlock_wrlock(l: *mut c_void) -> c_int;
}

/// Whether the 40 bytes at `m` are what a static initializer of bionic's leaves, or what a thread converting it has written
/// since: its type in the first word, every other word zero, and the kind (at 16) 0, or 1 or 2 as the conversion writes it.
/// A priority-inheriting mutex of glibc's that a thread whose number is 16384, 32768 or 49152 holds has the same first
/// word, and a kind of 32 and up, an owner and a count.
///
/// # Safety
/// `m` is 40 readable bytes.
unsafe fn is_initializer(m: *const u8, first: u32) -> bool {
    if first != 1 << 14 && first != 2 << 14 {
        return false;
    }
    // SAFETY: 40 bytes, read as the 4-aligned `int`s they are.
    let word = |at: usize| unsafe { m.add(at).cast::<AtomicU32>().as_ref().map_or(1, |w| w.load(Ordering::Acquire)) };
    let rest_is_zero = (4..40).step_by(4).filter(|&at| at != KIND).all(|at| word(at) == 0);
    rest_is_zero && word(KIND) <= 2
}

/// Makes glibc's a mutex that a bionic initializer made, if it is one: the kind goes where glibc looks for it first, and
/// then the word is cleared, so that no thread sees a lock where there is a type. Two threads may both do it, and the
/// second finds the kind the first wrote.
///
/// # Safety
/// `m` is a mutex of Android's layout, or glibc's.
unsafe fn adopt(m: *mut c_void) {
    // SAFETY: a mutex is 40 bytes, and its first word is an `int` that is read and cleared as one.
    unsafe {
        let word = &*m.cast::<AtomicU32>();
        let first = word.load(Ordering::Acquire);
        if is_initializer(m.cast(), first) {
            m.cast::<u8>().add(KIND).cast::<c_int>().write_volatile(((first & TYPE) >> 14) as c_int);
            let _ = word.compare_exchange(first, 0, Ordering::AcqRel, Ordering::Acquire);
        }
    }
}

pub unsafe extern "C" fn mutex_lock(m: *mut c_void) -> c_int {
    unsafe {
        adopt(m);
        glibc_mutex_lock(m)
    }
}
pub unsafe extern "C" fn mutex_trylock(m: *mut c_void) -> c_int {
    unsafe {
        adopt(m);
        glibc_mutex_trylock(m)
    }
}
pub unsafe extern "C" fn mutex_unlock(m: *mut c_void) -> c_int {
    unsafe {
        adopt(m);
        glibc_mutex_unlock(m)
    }
}
pub unsafe extern "C" fn mutex_init(m: *mut c_void, attr: *const c_void) -> c_int {
    unsafe { glibc_mutex_init(m, attr) }
}
pub unsafe extern "C" fn mutex_destroy(m: *mut c_void) -> c_int {
    unsafe {
        adopt(m);
        glibc_mutex_destroy(m)
    }
}
/// How many condition variables are alive at once, at most: 8 MB of addresses that nothing touches until they are used.
const CONDITIONS: usize = 1 << 20;

/// The glibc object of each condition variable that has one, by the number in the library's: 48 bytes, 8-aligned.
static HOSTS: [AtomicPtr<[u64; 6]>; CONDITIONS] = [const { AtomicPtr::new(std::ptr::null_mut()) }; CONDITIONS];

/// The numbers that were given back, and the next never given.
static FREE: Mutex<(u32, Vec<u32>)> = Mutex::new((1, Vec::new()));

/// A new glibc condition variable under a number, made with `attr`.
unsafe fn make_condition(attr: *const c_void) -> Option<u32> {
    let n = {
        let mut free = FREE.lock().unwrap_or_else(PoisonError::into_inner);
        match free.1.pop() {
            Some(n) => n,
            None if (free.0 as usize) < CONDITIONS => {
                free.0 += 1;
                free.0 - 1
            }
            None => return None,
        }
    };
    let at = Box::into_raw(Box::new([0u64; 6]));
    // SAFETY: 48 bytes, 8-aligned, that nobody else has.
    if unsafe { glibc_cond_init(at.cast(), attr) } != 0 {
        // SAFETY: the box just made.
        drop(unsafe { Box::from_raw(at) });
        FREE.lock().unwrap_or_else(PoisonError::into_inner).1.push(n);
        return None;
    }
    HOSTS[n as usize].store(at, Ordering::Release);
    Some(n)
}

fn give_back(n: u32) {
    let at = HOSTS[n as usize].swap(std::ptr::null_mut(), Ordering::AcqRel);
    // SAFETY: the glibc object `make_condition` made for this number, destroyed and given back once.
    unsafe {
        glibc_cond_destroy(at.cast());
        drop(Box::from_raw(at));
    }
    FREE.lock().unwrap_or_else(PoisonError::into_inner).1.push(n);
}

/// The glibc condition variable for a library's: made on first use for a zeroed object, which is what bionic's static
/// initializer is. Two threads may both make one; the one that loses gives its own back.
///
/// # Safety
/// `c` is a condition variable of Android's layout.
unsafe fn condition(c: *mut c_void) -> *mut c_void {
    // SAFETY: the first word of the object, a 4-aligned `int`.
    let word = unsafe { &*c.cast::<AtomicU32>() };
    let mut n = word.load(Ordering::Acquire);
    if n == 0 {
        // SAFETY: the default attributes.
        let Some(made) = (unsafe { make_condition(std::ptr::null()) }) else {
            super::unsupported("pthread_cond", "more condition variables than", CONDITIONS as i64)
        };
        match word.compare_exchange(0, made, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => n = made,
            Err(other) => {
                give_back(made);
                n = other;
            }
        }
    }
    host(n)
}

/// The glibc object of number `n`, or the end of the run: memory that isn't a condition variable of ours, or one that was
/// destroyed, has no object.
fn host(n: u32) -> *mut c_void {
    let at = HOSTS.get(n as usize).map_or(std::ptr::null_mut(), |h| h.load(Ordering::Acquire));
    if at.is_null() {
        super::unsupported(
            "pthread_cond",
            "a condition variable that was not made by pthread_cond_init, or was destroyed, with the number",
            i64::from(n),
        );
    }
    at.cast()
}

pub unsafe extern "C" fn cond_broadcast(c: *mut c_void) -> c_int {
    unsafe { glibc_cond_broadcast(condition(c)) }
}
pub unsafe extern "C" fn cond_destroy(c: *mut c_void) -> c_int {
    // SAFETY: as above; the object goes back to zero, as one that was never used.
    let word = unsafe { &*c.cast::<AtomicU32>() };
    let n = word.swap(0, Ordering::AcqRel);
    if n != 0 {
        host(n);
        give_back(n);
    }
    0
}
/// `pthread_cond_init` is called on memory that was never set: a `malloc`ed structure, a slot of the stack. So it doesn't
/// read the object, and one that is initialized twice without a destroy leaves its first glibc object behind.
pub unsafe extern "C" fn cond_init(c: *mut c_void, attr: *const c_void) -> c_int {
    // SAFETY: as above.
    unsafe {
        let Some(n) = make_condition(attr) else { return 12 };
        (*c.cast::<AtomicU32>()).store(n, Ordering::Release);
    }
    0
}
pub unsafe extern "C" fn cond_signal(c: *mut c_void) -> c_int {
    unsafe { glibc_cond_signal(condition(c)) }
}
pub unsafe extern "C" fn cond_timedwait(c: *mut c_void, m: *mut c_void, until: *const c_void) -> c_int {
    unsafe {
        adopt(m);
        glibc_cond_timedwait(condition(c), m, until)
    }
}
pub unsafe extern "C" fn cond_wait(c: *mut c_void, m: *mut c_void) -> c_int {
    unsafe {
        adopt(m);
        glibc_cond_wait(condition(c), m)
    }
}
pub unsafe extern "C" fn rwlock_destroy(l: *mut c_void) -> c_int {
    unsafe { glibc_rwlock_destroy(l) }
}
pub unsafe extern "C" fn rwlock_init(l: *mut c_void, attr: *const c_void) -> c_int {
    unsafe { glibc_rwlock_init(l, attr) }
}
pub unsafe extern "C" fn rwlock_rdlock(l: *mut c_void) -> c_int {
    unsafe { glibc_rwlock_rdlock(l) }
}
pub unsafe extern "C" fn rwlock_tryrdlock(l: *mut c_void) -> c_int {
    unsafe { glibc_rwlock_tryrdlock(l) }
}
pub unsafe extern "C" fn rwlock_trywrlock(l: *mut c_void) -> c_int {
    unsafe { glibc_rwlock_trywrlock(l) }
}
pub unsafe extern "C" fn rwlock_unlock(l: *mut c_void) -> c_int {
    unsafe { glibc_rwlock_unlock(l) }
}
pub unsafe extern "C" fn rwlock_wrlock(l: *mut c_void) -> c_int {
    unsafe { glibc_rwlock_wrlock(l) }
}

/// What the Mac has to tell which thread is the app's main one: a Linux thread's number is the kernel's, and the main
/// thread's is the process's, as Android's is.
pub(crate) fn this_is_main() {}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    unsafe extern "C" {
        fn pthread_mutexattr_init(a: *mut c_void) -> c_int;
        fn pthread_mutexattr_setprotocol(a: *mut c_void, protocol: c_int) -> c_int;
    }

    /// A priority-inheriting mutex of glibc's, which has glibc's kind at 16 (32 and up).
    fn inheriting() -> [u64; 5] {
        let (mut attr, mut m) = ([0u64; 1], [0u64; 5]);
        // SAFETY: an attribute object and a mutex, as glibc has them; PTHREAD_PRIO_INHERIT is 1.
        unsafe {
            assert_eq!(pthread_mutexattr_init(attr.as_mut_ptr().cast()), 0);
            assert_eq!(pthread_mutexattr_setprotocol(attr.as_mut_ptr().cast(), 1), 0);
            assert_eq!(glibc_mutex_init(m.as_mut_ptr().cast(), attr.as_ptr().cast()), 0);
        }
        m
    }

    #[test]
    fn a_held_priority_inheriting_mutex_is_not_taken_for_an_initializer() {
        // Held by the threads whose numbers are 16384, 32768 and 49152: the first word is what an initializer's is.
        for owner in [1u64 << 14, 2 << 14, 3 << 14] {
            let mut m = inheriting();
            assert!(m[2] as u32 >= 32, "glibc's kind: {:#x}", m[2]);
            m[0] = (m[0] & !0xffff_ffff) | owner;
            let before = m;
            // SAFETY: a mutex of 40 bytes.
            unsafe { adopt(m.as_mut_ptr().cast()) };
            assert_eq!(m, before, "owner {owner:#x}: the lock and the kind stay");
        }
    }

    #[test]
    fn an_initializer_is_converted_only_while_the_rest_is_what_it_leaves() {
        let convert = |mut m: [u64; 5]| {
            // SAFETY: a mutex of 40 bytes.
            unsafe { adopt(m.as_mut_ptr().cast()) };
            m
        };
        // Recursive and error-checking: the kind goes to 16 and the first word is a free lock.
        assert_eq!(convert([1 << 14, 0, 0, 0, 0]), [0, 0, 1, 0, 0]);
        assert_eq!(convert([2 << 14, 0, 0, 0, 0]), [0, 0, 2, 0, 0]);
        // What a thread that converted just before has written: the kind is there and the word not yet cleared.
        assert_eq!(convert([1 << 14, 0, 1, 0, 0]), [0, 0, 1, 0, 0]);
        // Another kind, an owner, a count, or anything past it: not an initializer's.
        for m in [[1 << 14, 0, 32, 0, 0], [1 << 14, 5 << 32, 0, 0, 0], [1 << 14, 7, 0, 0, 0], [1 << 14, 0, 0, 0, 9], [3 << 14, 0, 0, 0, 0]]
        {
            assert_eq!(convert(m), m);
        }
    }

    #[test]
    fn a_condition_variable_that_is_not_8_aligned_is_not_written_to() {
        // A library's object at an address that is 4 and not 8 aligned, zeroed: bionic's static initializer.
        let mut room = [0u64; 8];
        // SAFETY: 48 bytes inside 64.
        let c = unsafe { room.as_mut_ptr().cast::<u8>().add(4) }.cast::<c_void>();
        // SAFETY: the object is 48 bytes, and the functions are the library's.
        unsafe {
            let host = condition(c);
            assert_eq!(host as usize % 8, 0, "glibc's object is aligned as it wants");
            assert_ne!(host as usize, c as usize);
            // Only the number is in the library's object.
            let bytes = std::slice::from_raw_parts(c.cast::<u8>(), 48);
            assert!(bytes[4..].iter().all(|&b| b == 0), "{bytes:x?}");
            assert_ne!(bytes[..4], [0; 4]);
            assert_eq!(condition(c), host, "the same one again");
            assert_eq!(cond_signal(c), 0);
            assert_eq!(cond_broadcast(c), 0);
            assert_eq!(cond_destroy(c), 0);
            assert!(std::slice::from_raw_parts(c.cast::<u8>(), 48).iter().all(|&b| b == 0), "given back, it is as new");
        }
    }

    #[test]
    fn initializing_a_condition_variable_does_not_read_the_memory_it_is_given() {
        let mut room = [0u64; 8];
        // SAFETY: 48 bytes inside 64, 4 and not 8 aligned.
        let live = unsafe { room.as_mut_ptr().cast::<u8>().add(4) }.cast::<c_void>();
        let mut other = [0u64; 8];
        // SAFETY: as above.
        let buffer = unsafe { other.as_mut_ptr().cast::<u8>().add(4) }.cast::<c_void>();
        // SAFETY: the library's objects.
        unsafe {
            assert_eq!(cond_init(live, std::ptr::null()), 0);
            let number = (*live.cast::<AtomicU32>()).load(Ordering::Acquire);
            let host_before = condition(live);
            // The new object's first word is another one's number: it is not given back.
            std::ptr::write_bytes(buffer.cast::<u8>(), 0, 48);
            (*buffer.cast::<AtomicU32>()).store(number, Ordering::Release);
            assert_eq!(cond_init(buffer, std::ptr::null()), 0);
            assert_ne!((*buffer.cast::<AtomicU32>()).load(Ordering::Acquire), number);
            assert_eq!(condition(live), host_before, "the other one is where it was");
            assert_eq!(cond_signal(live), 0);
            // Memory that is all ones: no number to index with.
            std::ptr::write_bytes(buffer.cast::<u8>(), 0xff, 48);
            assert_eq!(cond_init(buffer, std::ptr::null()), 0);
            assert_eq!(cond_broadcast(buffer), 0);
            assert_eq!(cond_destroy(buffer), 0);
            assert_eq!(cond_destroy(live), 0);
        }
    }

    #[test]
    fn a_number_with_no_condition_variable_is_none_for_the_run_to_end_on() {
        // What `host` reads: out of range, and not made.
        assert!(HOSTS.get(u32::MAX as usize).is_none());
        assert!(HOSTS.get(CONDITIONS - 1).is_some_and(|h| h.load(Ordering::Acquire).is_null()));
    }

    #[test]
    fn a_condition_variable_wakes_a_waiter_through_the_side_object() {
        let mut room = Box::new([0u64; 16]);
        let mut mutex = Box::new([0u64; 5]);
        // SAFETY: inside the box.
        let c = unsafe { room.as_mut_ptr().cast::<u8>().add(4) } as usize;
        let m = mutex.as_mut_ptr() as usize;
        let ready = std::sync::Arc::new(AtomicU32::new(0));
        let r = ready.clone();
        let waiter = std::thread::spawn(move || {
            // SAFETY: the library's objects, which outlive the thread.
            unsafe {
                mutex_lock(m as *mut c_void);
                while r.load(Ordering::Acquire) == 0 {
                    cond_wait(c as *mut c_void, m as *mut c_void);
                }
                mutex_unlock(m as *mut c_void);
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        // SAFETY: as above.
        unsafe {
            mutex_lock(m as *mut c_void);
            ready.store(1, Ordering::Release);
            cond_signal(c as *mut c_void);
            mutex_unlock(m as *mut c_void);
        }
        waiter.join().unwrap();
    }
}
