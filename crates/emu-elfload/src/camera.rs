//! `libcamera2ndk.so` on a phone with no camera: a manager that lists none. What needs one is not answered.

use std::ffi::{c_char, c_int, c_void};

const INVALID_PARAMETER: c_int = -10_001;

/// `ACameraManager`.
#[derive(Debug)]
pub struct Manager;

/// `ACameraIdList`.
#[repr(C)]
#[derive(Debug)]
pub struct List {
    count: c_int,
    names: *const *const c_char,
}

pub extern "C" fn create() -> *const Manager {
    &Manager
}
pub extern "C" fn delete(_m: *const Manager) {}

pub unsafe extern "C" fn list(m: *const Manager, to: *mut *mut List) -> c_int {
    if m.is_null() || to.is_null() {
        return INVALID_PARAMETER;
    }
    // SAFETY: the library's place for one.
    unsafe { to.write(Box::into_raw(Box::new(List { count: 0, names: std::ptr::null() }))) };
    0
}
pub unsafe extern "C" fn delete_list(l: *mut List) {
    if !l.is_null() {
        // SAFETY: one of `list`'s, which the library is done with.
        drop(unsafe { Box::from_raw(l) });
    }
}
/// None comes or goes.
pub extern "C" fn listen(m: *const Manager, call: *const c_void) -> c_int {
    if m.is_null() || call.is_null() { INVALID_PARAMETER } else { 0 }
}
/// There is none of any name.
pub extern "C" fn of_one(_m: *const Manager, _name: *const c_char, _one: *const c_void, _two: *const c_void) -> c_int {
    INVALID_PARAMETER
}
