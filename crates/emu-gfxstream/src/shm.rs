//! The renderer's shared memory on macOS (#5219): each piece without a name from the start.
//!
//! With [`crate::flags::USE_SYSTEM_BLOB`] the renderer makes the memory a software Vulkan driver works in
//! with `shm_open`, under a name it removes when the memory goes. On macOS a name, and the memory with it,
//! stays after the process until something removes it: what an emulator still had when it was killed would
//! be gone only at the next restart of the Mac. The names of the renderer's ring buffers are also the same
//! in every emulator.
//!
//! [`install`] has the loaded renderer call [`nameless`] in place of `shm_open`. Linux needs none of this:
//! the renderer uses `memfd_create` there.
use std::ffi::{CStr, c_char, c_int, c_ulong, c_void};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use crate::{Error, Result};

/// Where a library keeps the addresses of the functions it calls in others.
const POINTERS: [(&CStr, &CStr); 4] =
    [(c"__DATA", c"__la_symbol_ptr"), (c"__DATA", c"__got"), (c"__DATA_CONST", c"__got"), (c"__DATA_CONST", c"__la_symbol_ptr")];

/// `shm_open` as the renderer calls it. The mode is a variadic argument, which this doesn't read.
type ShmOpen = unsafe extern "C" fn(*const c_char, c_int) -> c_int;

unsafe extern "C" {
    fn getsectiondata(header: *const c_void, segment: *const c_char, section: *const c_char, size: *mut c_ulong) -> *mut u8;
}

/// New shared memory for this user alone, whose name is gone already. Anything but making memory fails:
/// there is nothing to open by name.
unsafe extern "C" fn nameless(_name: *const c_char, flags: c_int) -> c_int {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    if flags & libc::O_CREAT == 0 {
        // SAFETY: errno of this thread.
        unsafe { *libc::__error() = libc::ENOENT };
        return -1;
    }
    // A process that had this one's number may have been killed between the two calls below.
    for _ in 0..16 {
        let name = format!("/simee-gpu-{}-{}\0", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        // SAFETY: a NUL-terminated name, and the mode `O_CREAT` asks for.
        let fd = unsafe { libc::shm_open(name.as_ptr().cast(), libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600 as libc::c_uint) };
        if fd >= 0 {
            // SAFETY: the same name, which this call made.
            unsafe { libc::shm_unlink(name.as_ptr().cast()) };
            return fd;
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EEXIST) {
            break;
        }
    }
    -1
}

/// Has the library that `symbol` is in call [`nameless`] in place of `shm_open`. An error when it doesn't
/// call `shm_open`: then it can't make shared memory at all (Google's 37.2.13 asks for Linux's
/// `memfd_create`).
///
/// # Safety
/// `symbol` is an address in a library that was loaded with `RTLD_NOW` and stays loaded, none of whose code
/// is making shared memory now.
pub unsafe fn install(symbol: *const c_void) -> Result<()> {
    let ours: ShmOpen = nameless;
    // SAFETY: the caller's promise, and `nameless` takes what `shm_open` does.
    unsafe { replace(symbol, libc::shm_open as *const () as usize, ours as *const () as usize) }
}

/// Has the library that `symbol` is in call `ours` where it calls the function `theirs` of another. An
/// error when it doesn't call that.
///
/// # Safety
/// As for [`install`], and `ours` can be called as `theirs`.
unsafe fn replace(symbol: *const c_void, theirs: usize, ours: usize) -> Result<()> {
    let missing = || Error::Unavailable("it can't make shared memory on macOS".into());
    // SAFETY: an all-zero Dl_info is a valid out-parameter; dladdr fills it for an address inside a loaded image.
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    // SAFETY: any address may be asked about, and `info` is a live out-pointer.
    if symbol.is_null() || unsafe { libc::dladdr(symbol, &mut info) } == 0 || info.dli_fbase.is_null() {
        return Err(missing());
    }
    let mut found = false;
    for (segment, section) in POINTERS {
        let mut size: c_ulong = 0;
        // SAFETY: `dli_fbase` is the header of a loaded image, the names are NUL-terminated, `size` is live.
        let at = unsafe { getsectiondata(info.dli_fbase, segment.as_ptr(), section.as_ptr(), &mut size) };
        if at.is_null() || size == 0 {
            continue;
        }
        // SAFETY: the section is mapped, readable and an array of aligned pointers, which dyld may still
        // write one of whole.
        let pointers = unsafe { std::slice::from_raw_parts(at.cast::<AtomicUsize>(), size as usize / size_of::<usize>()) };
        for p in pointers {
            let was = p.load(Ordering::Relaxed);
            if was == theirs {
                writable(p)?;
                p.store(ours, Ordering::Relaxed);
            }
            found |= was == theirs || was == ours;
        }
    }
    if found { Ok(()) } else { Err(missing()) }
}

/// Makes the page `p` is in writable: dyld may have made it read-only once it had filled it in.
fn writable(p: &AtomicUsize) -> Result<()> {
    // SAFETY: sysconf has no preconditions.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
    let at = (p.as_ptr() as usize) & !(page - 1);
    // SAFETY: a whole page of a library's data, which stays readable; nobody relies on it being read-only.
    let rc = unsafe { libc::mprotect(at as *mut c_void, page, libc::PROT_READ | libc::PROT_WRITE) };
    if rc == 0 { Ok(()) } else { Err(Error::Call("mprotect", rc)) }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::fd::{AsFd, FromRawFd};

    use emu_hvf::GuestRam;

    use super::*;

    #[test]
    fn shared_memory_is_new_each_time_and_has_no_name() {
        // SAFETY: a NUL-terminated name.
        let make = |flags| unsafe { nameless(c"/simee-test-of-shm".as_ptr(), flags) };
        let (a, b) = (make(libc::O_CREAT | libc::O_RDWR), make(libc::O_CREAT | libc::O_RDWR));
        assert!(a >= 0 && b >= 0, "{}", std::io::Error::last_os_error());
        // SAFETY: both were just made for this test.
        let (a, b) = unsafe { (File::from_raw_fd(a), File::from_raw_fd(b)) };
        let map = |f: &File| {
            f.set_len(0x4000).expect("room");
            GuestRam::map_shared(0, 0x4000, f.as_fd(), 0).expect("mapped")
        };
        let (a, b) = (map(&a), map(&b));
        let first = |m: &GuestRam| {
            let mut byte = [0];
            m.read(0, &mut byte).expect("read");
            byte[0]
        };
        a.write(0, &[7]).expect("written");
        assert_eq!([first(&a), first(&b)], [7, 0]);
        // SAFETY: NUL-terminated names.
        let open = |name: &str| unsafe { libc::shm_open(name.as_ptr().cast(), libc::O_RDWR, 0 as libc::c_uint) };
        assert_eq!(open("/simee-test-of-shm\0"), -1, "the name asked for");
        for n in 0..64 {
            assert_eq!(open(&format!("/simee-gpu-{}-{n}\0", std::process::id())), -1, "the name it had");
        }
        assert_eq!(make(libc::O_RDWR), -1, "nothing to open");
    }

    /// On the test program itself, whose table dyld has made read-only, with a function no other test calls.
    #[test]
    fn a_library_calls_what_takes_the_place_of_its_function() {
        unsafe extern "C" fn ours(_pid: libc::pid_t) -> libc::pid_t {
            -5219
        }
        // Read once: the compiler may otherwise look it up in the table again when it has been replaced.
        let theirs = std::hint::black_box(libc::getsid as *const () as usize);
        assert!(ask() >= 0, "libc's");
        let here = ask as *const c_void;
        for _ in 0..2 {
            // SAFETY: this program stays, and `ours` is called as `getsid` is.
            unsafe { replace(here, theirs, ours as *const () as usize) }.expect("it calls getsid");
            assert_eq!(ask(), -5219);
        }
        // SAFETY: as above, with what was there.
        unsafe { replace(here, ours as *const () as usize, theirs) }.expect("put back");
        assert!(ask() >= 0, "libc's again");
    }

    /// Reads the function's address from the table again for each call, which it wouldn't inlined.
    #[inline(never)]
    fn ask() -> libc::pid_t {
        // SAFETY: no preconditions.
        unsafe { libc::getsid(std::hint::black_box(0)) }
    }

    #[test]
    fn a_library_that_never_asks_for_shared_memory_is_refused() {
        // SAFETY: libobjc is loaded for good, and calls no shm_open.
        let other = unsafe { libc::dlsym(libc::dlopen(c"/usr/lib/libobjc.A.dylib".as_ptr(), libc::RTLD_NOW), c"objc_getClass".as_ptr()) };
        assert!(!other.is_null());
        // SAFETY: as above.
        unsafe { install(other) }.expect_err("no shm_open");
        // SAFETY: refused before anything is looked at.
        unsafe { install(std::ptr::null()) }.expect_err("nothing");
    }
}
