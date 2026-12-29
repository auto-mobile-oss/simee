//! The libraries that are loaded, for `dl_iterate_phdr`: C++'s unwinder asks it where each library's exception tables
//! are, and glibc's own list doesn't have libraries that this loader mapped.

use std::ffi::{CString, c_char, c_int, c_void};
use std::sync::{Mutex, PoisonError};

/// One library: where it is, its name, and its program headers as the file has them (an `Elf64_Phdr` is 56 bytes, or
/// seven words).
struct Loaded {
    base: u64,
    name: CString,
    headers: Box<[[u64; 7]]>,
}

/// Never freed: nothing is unloaded, so what a callback is given stays valid and a call copies pointers alone.
static LOADED: Mutex<Vec<&'static Loaded>> = Mutex::new(Vec::new());

/// Adds a library that is mapped and relocated.
pub fn register(base: u64, name: &CString, headers: &[[u64; 7]]) {
    LOADED.lock().unwrap_or_else(PoisonError::into_inner).push(Box::leak(Box::new(Loaded {
        base,
        name: name.clone(),
        headers: headers.into(),
    })));
}

/// `struct dl_phdr_info` of Android's x86-64 C library.
#[repr(C)]
pub struct Info {
    addr: u64,
    name: *const c_char,
    headers: *const [u64; 7],
    count: u16,
    adds: u64,
    subs: u64,
    tls_module: usize,
    tls_data: *mut c_void,
}

/// `dl_iterate_phdr(callback, data)`: calls `callback(info, size, data)` for each library until one answers non-zero.
pub unsafe extern "C" fn iterate(callback: unsafe extern "C" fn(*const Info, usize, *mut c_void) -> c_int, data: *mut c_void) -> c_int {
    // The list of pointers is copied, so that a callback that loads another library doesn't wait for itself. The unwinder
    // calls this for each frame: the names and headers are not copied.
    let all: Vec<&'static Loaded> = LOADED.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let mut answer = 0;
    for Loaded { base, name, headers } in all.iter().copied() {
        let info = Info {
            addr: *base,
            name: name.as_ptr(),
            headers: headers.as_ptr(),
            count: headers.len() as u16,
            adds: all.len() as u64,
            subs: 0,
            tls_module: 0,
            tls_data: std::ptr::null_mut(),
        };
        // SAFETY: the library's function, with the structure it takes, which lives through the call.
        answer = unsafe { callback(&info, size_of::<Info>(), data) };
        if answer != 0 {
            break;
        }
    }
    answer
}
