//! The files that say when something happens, for a thread's Looper and an input queue: glibc's own `epoll` and `eventfd`,
//! which are Android's too, with the types and the names the Mac's kqueue-made ones have (`bionic::events`).

use std::ffi::c_int;

/// `struct epoll_event`, which is packed on x86.
#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct Told {
    pub events: u32,
    pub data: u64,
}

mod host {
    use std::ffi::c_int;

    unsafe extern "C" {
        pub fn epoll_create1(flags: c_int) -> c_int;
        pub fn epoll_ctl(queue: c_int, how: c_int, file: c_int, event: *const super::Told) -> c_int;
        pub fn epoll_wait(queue: c_int, to: *mut super::Told, room: c_int, milliseconds: c_int) -> c_int;
        pub fn eventfd(n: u32, flags: c_int) -> c_int;
        pub fn eventfd_read(file: c_int, to: *mut u64) -> c_int;
        pub fn eventfd_write(file: c_int, n: u64) -> c_int;
    }
}

pub fn epoll_create1(flags: c_int) -> c_int {
    // SAFETY: takes no pointer.
    unsafe { host::epoll_create1(flags) }
}

/// # Safety
/// `event` is null or a place for one, as `epoll_ctl` asks.
pub unsafe fn epoll_ctl(queue: c_int, how: c_int, file: c_int, event: *const Told) -> c_int {
    // SAFETY: the caller's word.
    unsafe { host::epoll_ctl(queue, how, file, event) }
}

/// # Safety
/// `to` has room for `room` events.
pub unsafe fn epoll_wait(queue: c_int, to: *mut Told, room: c_int, milliseconds: c_int) -> c_int {
    // SAFETY: the caller's word.
    unsafe { host::epoll_wait(queue, to, room, milliseconds) }
}

pub fn eventfd(n: u32, flags: c_int) -> c_int {
    // SAFETY: takes no pointer.
    unsafe { host::eventfd(n, flags) }
}

/// # Safety
/// `to` is a place for one number.
pub unsafe fn eventfd_read(file: c_int, to: *mut u64) -> c_int {
    // SAFETY: the caller's word.
    unsafe { host::eventfd_read(file, to) }
}

/// # Safety
/// `file` is an eventfd.
pub unsafe fn eventfd_write(file: c_int, n: u64) -> c_int {
    // SAFETY: takes no pointer.
    unsafe { host::eventfd_write(file, n) }
}
