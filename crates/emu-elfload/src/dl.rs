//! Android's `dlopen` and its kin, over the libraries this loader has loaded. A handle is a library's number, never an
//! address, so one that was made up leads nowhere.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};

use emu_libset::LibId;

use crate::bionic::unsupported;
use crate::{loads, sys};

/// What `dlopen` answers for no name: the process, in which only Android's own libraries are looked for.
const PROCESS: u64 = 8;
const NEXT: u64 = u64::MAX;
const NO_LOAD: c_int = 4;

fn handle(l: LibId) -> u64 {
    16 * (u64::from(l.0) + 1)
}

fn library(handle: u64) -> Option<LibId> {
    let n = u32::try_from((handle / 16).checked_sub(1)?).ok()?;
    handle.is_multiple_of(16).then_some(LibId(n))
}

#[derive(Default)]
struct Said {
    /// What went wrong since `dlerror` was last asked.
    new: Option<CString>,
    /// What it answered, which stays until it is asked again.
    given: CString,
}

thread_local!(static SAID: RefCell<Said> = RefCell::default());

fn say(what: String) {
    // A thread that ends has none any more.
    let _ = SAID.try_with(|s| s.borrow_mut().new = CString::new(what.replace('\0', "")).ok());
}

pub extern "C" fn error() -> *const c_char {
    let answer = SAID.try_with(|s| {
        let mut s = s.borrow_mut();
        let new = s.new.take()?;
        s.given = new;
        Some(s.given.as_ptr())
    });
    answer.ok().flatten().unwrap_or(std::ptr::null())
}

/// `dlopen`: who asks is told by where it returns to, as on Android.
#[unsafe(naked)]
pub extern "C" fn open() {
    std::arch::naked_asm!("mov x2, x30", "b {f}", f = sym open_from)
}

/// `dlsym`, in the same way.
#[unsafe(naked)]
pub extern "C" fn symbol() {
    std::arch::naked_asm!("mov x2, x30", "b {f}", f = sym symbol_from)
}

/// `android_dlopen_ext`, in the same way.
#[unsafe(naked)]
pub extern "C" fn open_more() {
    std::arch::naked_asm!("mov x3, x30", "b {f}", f = sym open_more_from)
}

/// `android_dlextinfo`.
#[repr(C)]
pub struct More {
    flags: u64,
    reserved: [u64; 2],
    relro_file: c_int,
    file: c_int,
    offset: i64,
    namespace: usize,
}

pub unsafe extern "C" fn open_more_from(name: *const c_char, flags: c_int, more: *const More, from: u64) -> u64 {
    // SAFETY: null, or what its caller filled in.
    let Some(more) = (unsafe { more.as_ref() }) else { return unsafe { open_from(name, flags, from) } };
    // A library that is open already, under any name.
    const FILE: u64 = 0x10;
    if more.flags & !FILE != 0 {
        unsupported("android_dlopen_ext", "the flags", more.flags as i64);
    }
    if more.flags & FILE == 0 {
        // SAFETY: as `open`'s.
        return unsafe { open_from(name, flags, from) };
    }
    let mut path = [0 as c_char; 1024];
    // SAFETY: F_GETPATH writes at most that many bytes, with their end.
    if unsafe { sys::fcntl(more.file, 50, path.as_mut_ptr()) } != 0 {
        say(format!("dlopen failed: {} is no open file", more.file));
        return 0;
    }
    // SAFETY: the path just written.
    unsafe { open_from(path.as_ptr(), flags, from) }
}

/// `__loader_dlopen`, by which Android's own `dlopen` says who asks. An app that finds it can name another's address,
/// and then sees what that one would.
pub unsafe extern "C" fn open_from(name: *const c_char, flags: c_int, from: u64) -> u64 {
    if name.is_null() {
        return PROCESS;
    }
    // SAFETY: `dlopen` asks its caller for a string.
    let name = unsafe { CStr::from_ptr(name) }.to_string_lossy();
    match loads::dlopen(&name, flags & NO_LOAD != 0, from) {
        Ok(l) => handle(l),
        Err(why) => {
            say(format!("dlopen failed: {why}"));
            0
        }
    }
}

pub unsafe extern "C" fn symbol_from(from_library: u64, name: *const c_char, from: u64) -> u64 {
    // SAFETY: `dlsym` asks its caller for a string.
    let name = unsafe { CStr::from_ptr(name) };
    let found = match (from_library, library(from_library)) {
        (NEXT, _) => unsupported("dlsym", "RTLD_NEXT", -1),
        (PROCESS, _) => crate::bionic::find(name),
        (0, _) => loads::find(None, name, from),
        (_, Some(l)) => loads::find(Some(l), name, from),
        (_, None) => {
            say(format!("dlsym failed: {from_library:#x} is no library"));
            return 0;
        }
    };
    found.unwrap_or_else(|| {
        say(format!("undefined symbol: {}", name.to_string_lossy()));
        0
    })
}

/// Nothing is unloaded, as with a library that Android keeps.
pub extern "C" fn close(_library: u64) -> c_int {
    0
}

/// `Dl_info`, the same on both sides.
#[repr(C)]
pub struct Info {
    path: *const c_char,
    base: u64,
    name: *const c_char,
    start: u64,
}

pub unsafe extern "C" fn address(address: u64, to: *mut Info) -> c_int {
    let Some(l) = loads::owner(address) else {
        // SAFETY: the caller's place for what the host's function writes, and no address is refused.
        return unsafe { sys::dladdr(address as *const c_void, to.cast()) };
    };
    let l = &l.library;
    let (name, start) = l.exports.at(address).map_or((std::ptr::null(), 0), |(n, at)| (n.as_ptr(), at));
    // SAFETY: `dladdr` asks its caller for a place for one.
    unsafe { to.write(Info { path: l.path.as_ptr(), base: l.exports.base, name, start }) };
    1
}

/// `struct dl_phdr_info`.
#[repr(C)]
pub struct Headers {
    base: u64,
    path: *const c_char,
    headers: *const [u64; 7],
    count: u16,
    added: u64,
    removed: u64,
    block: usize,
    variables: *const c_void,
}

/// `dl_iterate_phdr`, by which C++'s runtime finds how to unwind. No lock is held while `each` runs: it may ask for
/// more, and a library that is loaded stays.
pub unsafe extern "C" fn iterate(each: unsafe extern "C" fn(*const Headers, usize, *mut c_void) -> c_int, data: *mut c_void) -> c_int {
    let (all, added) = loads::every();
    for l in all {
        let l = &l.library;
        let headers = Headers {
            base: l.exports.base,
            path: l.path.as_ptr(),
            headers: l.headers.as_ptr(),
            count: l.headers.len() as u16,
            added,
            removed: 0,
            // Android counts them from 1.
            block: l.exports.block.map_or(0, |b| b.slot + 1),
            variables: std::ptr::null(),
        };
        // SAFETY: the caller's function, with the structure it takes, that structure's size and the caller's data.
        let answer = unsafe { each(&headers, size_of::<Headers>(), data) };
        if answer != 0 {
            return answer;
        }
    }
    0
}
