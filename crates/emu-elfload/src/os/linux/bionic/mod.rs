//! Android's C library on x86-64 Linux, over glibc.
//!
//! `abi/names.tsv` says for each name what it is there (`docs/research/elfload-abi.md`), and this module does what it
//! says: a `same` name is glibc's own function, found by name in the process (never a list of addresses copied here),
//! and a `struct`, `shim` or `ours` name is a function written in this directory and listed in [`written`]. A name that
//! has none, or that the table calls `missing` or doesn't have, stays missing, and a call to it ends the run with its
//! name ([`crate::android::stop`]); nothing answers 0 in its place.
//!
//! # Safety
//!
//! A library's compiled code calls these, never Rust. Each asks of its caller what bionic's documentation asks: that a
//! string ends, that a pointer is to a structure of Android's layout, that a buffer has the size it says. That can't be
//! checked here any more than it can on Android, so it is said once, for every function of these modules.

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::sys;

mod checked;
pub(crate) mod events;
mod files;
pub(crate) mod java;
mod jump;
mod log;
mod net;
mod printf;
mod regex;
mod scan;
mod sem;
mod signal;
mod stdio;
mod sysconf;
mod text;
pub(crate) mod threads;

/// What a name is on this host, as `abi/names.tsv` says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// glibc's function, as it is.
    Same,
    /// glibc's function, with a structure through it that differs: a function written here converts it.
    Struct,
    /// glibc has no such function, or its meaning differs: written here.
    Shim,
    /// Nothing of the host's is used: written here.
    Ours,
    /// No answer yet.
    Missing,
}

/// The table, the file itself: it is the one source of what each name is.
const TABLE: &str = include_str!("../../../../abi/names.tsv");

/// Each name's class. `None` for a name the table doesn't have.
pub fn class(name: &str) -> Option<Class> {
    static CLASSES: OnceLock<HashMap<&'static str, Class>> = OnceLock::new();
    CLASSES.get_or_init(|| parse(TABLE)).get(name).copied()
}

/// The rows of a table: name, class, and what the rest of the line says. A row that isn't one is left out.
fn parse(table: &'static str) -> HashMap<&'static str, Class> {
    table
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let mut fields = l.split('\t');
            let (name, class) = (fields.next()?, fields.next()?);
            let class = match class {
                "same" => Class::Same,
                "struct" => Class::Struct,
                "shim" => Class::Shim,
                "ours" => Class::Ours,
                "missing" => Class::Missing,
                _ => return None,
            };
            Some((name, class))
        })
        .collect()
}

/// A function was asked for something that it doesn't do here: ends the process, and says what.
pub(crate) fn unsupported(function: &str, what: &str, value: i64) -> ! {
    say!("{function}: {what} {value} is not supported on the host");
    sys::end()
}

/// The host's function or variable for a name of Android's C library.
pub fn find(name: &CStr) -> Option<u64> {
    let text = name.to_str().ok()?;
    // EGL and OpenGL ES are ANGLE's, where the run was given its folder: no table names them.
    if let Some(at) = crate::gl::find(name) {
        return Some(at);
    }
    // OpenSL ES's interface identifiers: data, which no table row names one by one.
    if let Some(at) = name.to_bytes().strip_prefix(b"SL_IID_").and_then(crate::opensl_ids::symbol) {
        return Some(at);
    }
    match class(text)? {
        Class::Same => sys::symbol(name).map(|at| at as u64),
        Class::Missing => None,
        Class::Struct | Class::Shim | Class::Ours => written(name.to_bytes()),
    }
}

/// The functions written here, by name.
#[rustfmt::skip]
fn written(name: &[u8]) -> Option<u64> {
    macro_rules! names {
        ($($name:literal => $what:expr,)*) => {
            match name { $($name => $what as *const () as u64,)* _ => return crate::ndk::find(name) }
        };
    }
    use {regex as r, text as x, checked as k, crate::dl as d, files as o, jump as j, log as l, net as w, printf as f, scan as n, sem as m, signal as g, stdio as s, sysconf as c, threads as p};
    // glibc's `__errno_location` answers what `__errno` does: the address of the thread's `errno`.
    if name == b"__errno" {
        return sys::symbol(c"__errno_location").map(|at| at as u64);
    }
    // bionic's `strerror_r` is the XSI one (an `int`), which glibc has as `__xpg_strerror_r`; Linux's error numbers are Android's.
    if name == b"strerror_r" {
        return sys::symbol(c"__xpg_strerror_r").map(|at| at as u64);
    }
    // Data: the place that older libraries take standard input, output and error from.
    if name == b"__sF" {
        return Some(&raw const stdio::FIRST as u64);
    }
    Some(names! {
        b"__assert2" => assert2, b"__cxa_atexit" => cxa_atexit, b"__cxa_finalize" => cxa_finalize,
        b"__register_atfork" => register_atfork, b"__stack_chk_fail" => stack_chk_fail, b"__tls_get_addr" => crate::os::host::thread::tls_get_addr,
        b"abort" => abort, b"android_set_abort_message" => set_abort_message,
        b"asprintf" => f::asprintf, b"fprintf" => f::fprintf, b"printf" => f::printf, b"snprintf" => f::snprintf, b"sprintf" => f::sprintf,
        b"vasprintf" => f::vasprintf, b"vfprintf" => f::vfprintf, b"vsnprintf" => f::vsnprintf, b"vsprintf" => f::vsprintf,
        b"__vsnprintf_chk" => f::vsnprintf_chk, b"__vsprintf_chk" => f::vsprintf_chk,
        b"swprintf" => f::swprintf, b"vswprintf" => f::vswprintf, b"vprintf" => f::vprintf,
        b"sscanf" => n::sscanf, b"fscanf" => n::fscanf, b"vsscanf" => n::vsscanf, b"vfscanf" => n::vfscanf,
        b"strtold" => f::strtold, b"strtold_l" => f::strtold_l, b"wcstold" => f::wcstold,
        b"dl_iterate_phdr" => d::iterate, b"dladdr" => d::address, b"dlclose" => d::close, b"dlerror" => d::error,
        b"android_dlopen_ext" => d::open_more, b"dlopen" => d::open, b"dlsym" => d::symbol,
        // The dynamic linker's, which Android's libdl calls with who asks.
        b"__loader_dlopen" => d::open_from, b"__loader_dlsym" => d::symbol_from, b"__loader_android_dlopen_ext" => d::open_more_from,
        b"__loader_dlclose" => d::close, b"__loader_dlerror" => d::error, b"__loader_dladdr" => d::address,
        b"__loader_dl_iterate_phdr" => d::iterate,
        b"__android_log_assert" => l::assert, b"__android_log_buf_write" => l::buf_write, b"__android_log_print" => l::print,
        b"__android_log_vprint" => l::vprint, b"__android_log_write" => l::write,
        b"fclose" => s::fclose, b"fflush" => s::fflush, b"fileno" => s::fileno, b"ferror" => s::ferror, b"feof" => s::feof,
        b"clearerr" => s::clearerr, b"rewind" => s::rewind, b"fseek" => s::fseek, b"fseeko" => s::fseeko, b"fseeko64" => s::fseeko64,
        b"ftell" => s::ftell, b"ftello" => s::ftello, b"ftello64" => s::ftello64, b"fgets" => s::fgets, b"fgetc" => s::fgetc,
        b"getc" => s::getc, b"getc_unlocked" => s::getc_unlocked, b"fputc" => s::fputc, b"putc" => s::putc,
        b"putc_unlocked" => s::putc_unlocked,
        b"fputs" => s::fputs, b"fread" => s::fread, b"fwrite" => s::fwrite, b"ungetc" => s::ungetc, b"getline" => s::getline,
        b"setbuf" => s::setbuf, b"setvbuf" => s::setvbuf, b"flockfile" => s::flockfile, b"funlockfile" => s::funlockfile,
        // Files: those that answer a phone's font paths themselves.
        b"open" => o::open, b"open64" => o::open, b"openat" => o::openat, b"openat64" => o::openat,
        b"__open_2" => o::open_2, b"__openat_2" => o::openat_2, b"fopen" => o::fopen, b"fopen64" => o::fopen, b"freopen" => o::freopen,
        b"stat" => o::stat, b"stat64" => o::stat, b"lstat" => o::lstat, b"lstat64" => o::lstat,
        b"fstatat" => o::fstatat, b"fstatat64" => o::fstatat, b"access" => o::access, b"faccessat" => o::faccessat,
        b"opendir" => o::opendir, b"socket" => w::socket, b"connect" => w::connect, b"sendto" => w::sendto,
        b"pthread_mutex_destroy" => p::mutex_destroy, b"pthread_mutex_init" => p::mutex_init, b"pthread_mutex_lock" => p::mutex_lock,
        b"pthread_mutex_trylock" => p::mutex_trylock, b"pthread_mutex_unlock" => p::mutex_unlock,
        b"pthread_cond_broadcast" => p::cond_broadcast, b"pthread_cond_destroy" => p::cond_destroy, b"pthread_cond_init" => p::cond_init,
        b"pthread_cond_signal" => p::cond_signal, b"pthread_cond_timedwait" => p::cond_timedwait, b"pthread_cond_wait" => p::cond_wait,
        b"pthread_rwlock_destroy" => p::rwlock_destroy, b"pthread_rwlock_init" => p::rwlock_init, b"pthread_rwlock_rdlock" => p::rwlock_rdlock,
        b"pthread_rwlock_tryrdlock" => p::rwlock_tryrdlock, b"pthread_rwlock_trywrlock" => p::rwlock_trywrlock,
        b"pthread_rwlock_unlock" => p::rwlock_unlock, b"pthread_rwlock_wrlock" => p::rwlock_wrlock,
        b"sysconf" => c::sysconf,
        b"__strlen_chk" => k::strlen_chk, b"__strchr_chk" => k::strchr_chk, b"__strrchr_chk" => k::strrchr_chk, b"__memchr_chk" => k::memchr_chk,
        b"__strlcpy_chk" => k::strlcpy_chk, b"__strlcat_chk" => k::strlcat_chk, b"__strncpy_chk2" => k::strncpy_chk2,
        b"__write_chk" => k::write_chk, b"__pwrite_chk" => k::pwrite_chk, b"__pwrite64_chk" => k::pwrite64_chk, b"__sendto_chk" => k::sendto_chk,
        b"__fread_chk" => k::fread_chk, b"__fwrite_chk" => k::fwrite_chk, b"__umask_chk" => k::umask_chk,
        b"__FD_SET_chk" => k::fd_set_chk, b"__FD_CLR_chk" => k::fd_clr_chk, b"__FD_ISSET_chk" => k::fd_isset_chk,
        b"getaddrinfo" => w::getaddrinfo, b"freeaddrinfo" => w::freeaddrinfo, b"gai_strerror" => w::gai_strerror,
        b"getnameinfo" => w::getnameinfo, b"gethostbyname_r" => w::gethostbyname_r,
        b"regcomp" => r::regcomp, b"regerror" => r::regerror, b"regexec" => r::regexec, b"regfree" => r::regfree,
        b"iswgraph" => x::iswgraph, b"iswgraph_l" => x::iswgraph, b"wcstombs" => x::wcstombs,
        b"creat" => o::creat, b"tmpnam" => o::tmpnam,
        b"sigsetjmp" => j::sigsetjmp, b"siglongjmp" => j::siglongjmp, b"setjmp" => j::setjmp, b"_setjmp" => j::_setjmp,
        b"longjmp" => j::longjmp, b"_longjmp" => j::longjmp,
        b"sigaction" => g::sigaction, b"signal" => g::signal, b"sigprocmask" => g::sigprocmask, b"pthread_sigmask" => g::pthread_sigmask,
        b"sigaddset" => g::sigaddset, b"sigdelset" => g::sigdelset, b"sigemptyset" => g::sigemptyset, b"sigfillset" => g::sigfillset,
        b"sigismember" => g::sigismember, b"sigwait" => g::sigwait,
        b"sem_destroy" => m::sem_destroy, b"sem_getvalue" => m::sem_getvalue, b"sem_init" => m::sem_init, b"sem_post" => m::sem_post,
        b"sem_timedwait" => m::sem_timedwait, b"sem_trywait" => m::sem_trywait, b"sem_wait" => m::sem_wait,
    })
}

/// Nothing is ever unloaded, and the process ends without running what is registered.
extern "C" fn cxa_atexit(_f: *const c_void, _argument: *const c_void, _library: *const c_void) -> c_int {
    0
}

extern "C" fn cxa_finalize(_library: *const c_void) {}

/// `__register_atfork(prepare, parent, child, library)`: the library stays loaded, and so its functions do.
unsafe extern "C" fn register_atfork(prepare: sys::AtFork, parent: sys::AtFork, child: sys::AtFork, _library: *const c_void) -> c_int {
    // SAFETY: functions of the library that take nothing, or none.
    unsafe { sys::pthread_atfork(prepare, parent, child) }
}

extern "C" fn stack_chk_fail() -> ! {
    say!("a library's stack guard was overwritten");
    sys::end()
}

static ABORT_MESSAGE: Mutex<Option<String>> = Mutex::new(None);

unsafe extern "C" fn set_abort_message(message: *const c_char) {
    if !message.is_null() {
        // SAFETY: a string that ends.
        let message = unsafe { CStr::from_ptr(message) }.to_string_lossy().into_owned();
        *ABORT_MESSAGE.lock().unwrap_or_else(PoisonError::into_inner) = Some(message);
    }
}

extern "C" fn abort() -> ! {
    // It may be called while the message is being set.
    let message = ABORT_MESSAGE.try_lock().ok().and_then(|mut m| m.take());
    say!("a library called abort: {}", message.as_deref().unwrap_or("it gave no reason"));
    sys::end()
}

/// `__assert2(file, line, function, message)`: a library's `assert` failed.
unsafe extern "C" fn assert2(file: *const c_char, line: c_int, function: *const c_char, message: *const c_char) -> ! {
    // SAFETY: strings that end, as `assert` passes them.
    let [file, function, message] = [file, function, message].map(|s| unsafe { CStr::from_ptr(s) }.to_string_lossy());
    say!("{file}:{line}: {function}: assertion \"{message}\" failed");
    abort()
}

/// What `is_code` is for on a Mac, where a signal's handler has to tell a library's code from the host's: here the
/// host's own handlers see what they would.
pub(crate) mod signals {
    pub fn is_code(_start: u64, _end: u64) {}
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_read() {
        assert_eq!(class("malloc"), Some(Class::Same));
        assert_eq!(class("snprintf"), Some(Class::Shim));
        assert_eq!(class("pthread_mutex_lock"), Some(Class::Struct));
        assert_eq!(class("__cxa_atexit"), Some(Class::Ours));
        assert_eq!(class("__sF"), Some(Class::Ours));
        assert_eq!(class("__gnu_h_errno_location"), None);
        assert_eq!(class("no_such_function"), None);
    }

    #[test]
    fn a_same_name_is_glibcs_own_by_its_name() {
        let malloc = find(c"malloc").unwrap();
        assert_eq!(malloc, sys::symbol(c"malloc").unwrap() as u64);
        assert_eq!(find(c"strlen"), sys::symbol(c"strlen").map(|a| a as u64));
    }

    #[test]
    fn what_glibc_has_in_its_math_library_is_found_when_the_process_has_that() {
        // `dlsym` finds what the process has loaded and no more: nothing here asks the system to map another library,
        // which a sandbox that allows no executable file mapping would refuse.
        let sin = find(c"sin").expect("this process has libm");
        assert_eq!(Some(sin), sys::symbol(c"sin").map(|at| at as u64));
    }

    #[test]
    fn a_missing_name_stays_missing() {
        assert_eq!(find(c"no_such_function"), None, "the table doesn't have it");
        // A `shim` that nothing here writes yet is missing too, and does not answer 0.
        assert_eq!(find(c"ilogb"), None);
    }

    #[test]
    fn every_written_name_is_in_the_table_as_one_that_is_written() {
        // The names `written` lists, read from this file.
        let source = include_str!("mod.rs");
        let listed = source.split("Some(names! {").nth(1).and_then(|t| t.split("\n    })").next()).unwrap();
        let mut n = 0;
        for name in listed.split("b\"").skip(1).filter_map(|s| s.split('"').next()) {
            n += 1;
            assert!(matches!(class(name), Some(Class::Struct | Class::Shim | Class::Ours)), "{name}");
            assert!(find(&std::ffi::CString::new(name).unwrap()).is_some(), "{name}");
        }
        assert!(n > 30);
    }
}
