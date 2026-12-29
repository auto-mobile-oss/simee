//! `pthread`'s mutexes, condition variables and read-write locks: glibc's own, on objects of Android's layout. The
//! objects are as large as glibc's (40, 48 and 56 bytes) and bionic aligns them to 4 where glibc says 8, which an x86-64
//! processor reads and writes all the same. What differs is what a static initializer means: bionic's recursive and
//! error-checking mutexes begin with their type in the object's first word, where glibc keeps its lock, so a mutex that
//! was never initialized by a call is made glibc's on its first use here. Semaphores are not here: bionic's is 16 bytes
//! and glibc's 32, so glibc's can't live in it.

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicU32, Ordering};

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

/// Makes glibc's a mutex that a bionic initializer made, if it is one: the kind goes where glibc looks for it first, and
/// then the word is cleared, so that no thread sees a lock where there is a type. Two threads may both do it.
///
/// # Safety
/// `m` is a mutex of Android's layout, or glibc's.
unsafe fn adopt(m: *mut c_void) {
    // SAFETY: a mutex is 40 bytes, and its first word is an `int` that is read and cleared as one.
    unsafe {
        let word = &*m.cast::<AtomicU32>();
        let first = word.load(Ordering::Acquire);
        // glibc's lock is 0, 1 or 2, or an owner's number with flags up high: never this, for the mutexes that are here.
        if first & TYPE != 0 && first & !TYPE == 0 {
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
pub unsafe extern "C" fn cond_broadcast(c: *mut c_void) -> c_int {
    unsafe { glibc_cond_broadcast(c) }
}
pub unsafe extern "C" fn cond_destroy(c: *mut c_void) -> c_int {
    unsafe { glibc_cond_destroy(c) }
}
pub unsafe extern "C" fn cond_init(c: *mut c_void, attr: *const c_void) -> c_int {
    unsafe { glibc_cond_init(c, attr) }
}
pub unsafe extern "C" fn cond_signal(c: *mut c_void) -> c_int {
    unsafe { glibc_cond_signal(c) }
}
pub unsafe extern "C" fn cond_timedwait(c: *mut c_void, m: *mut c_void, until: *const c_void) -> c_int {
    unsafe {
        adopt(m);
        glibc_cond_timedwait(c, m, until)
    }
}
pub unsafe extern "C" fn cond_wait(c: *mut c_void, m: *mut c_void) -> c_int {
    unsafe {
        adopt(m);
        glibc_cond_wait(c, m)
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
