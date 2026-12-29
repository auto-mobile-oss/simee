//! Android's C library, as far as C++'s runtime library uses it, over the Mac's.
//!
//! macOS has functions of the same names as many of bionic's, and no import is bound to one by its name alone: their
//! structures, constants and error numbers differ. [`find`] lists each name after a look at both sides' headers and
//! documentation: `sys::` for functions whose arguments, results, errors and meaning are the same, an adapter for the
//! rest. A name that isn't listed stays missing, and a call to it ends the run ([`crate::android::stop`]).
//!
//! # Safety
//!
//! A library's compiled code calls these, never Rust. Each asks of its caller what bionic's documentation asks: that a
//! string ends, that a pointer is to a structure of Android's layout, that a buffer has the size it says. That can't be
//! checked here any more than it can on Android, so it is said once, for every function of these modules.

use std::ffi::{CStr, c_char, c_int, c_long, c_void};
use std::sync::Mutex;

use crate::sys;

mod checked;
mod data;
pub(crate) mod events;
mod files;
pub(crate) mod fonts;
pub(crate) mod kernel;
pub(crate) mod maps;
mod print;
pub(crate) mod proc;
mod process;
pub(crate) mod signals;
pub(crate) mod sockets;
mod streams;
pub(crate) mod text;
pub(crate) mod threads;
pub(crate) mod users;
mod zlib;

/// Ends the process: a function was asked for something that it doesn't do here.
pub(crate) fn unsupported(function: &str, what: &str, value: i64) -> ! {
    say!("{function}: {what} {value} is not supported on the host");
    sys::end()
}

/// `errno`, which a library reads by the address `__errno` answers: the host's own variable. So a function that fails
/// with a number that means something else on Android has it put right there.
pub(crate) fn errno() -> c_int {
    // SAFETY: the address of this thread's errno.
    unsafe { *sys::__error() }
}

pub(crate) fn set_errno(android: c_int) {
    // SAFETY: the address of this thread's errno.
    unsafe { *sys::__error() = android };
}

/// Android's number for the Mac's.
pub(crate) fn error(mac: c_int) -> c_int {
    crate::errno::androids(mac).unwrap_or_else(|| unsupported("errno", "the Mac's number", i64::from(mac)))
}

/// What says that a function failed, and that `errno` has the reason.
pub(crate) trait Result: Copy {
    fn failed(self) -> bool;
}
impl Result for c_int {
    fn failed(self) -> bool {
        self == -1
    }
}
impl Result for i64 {
    fn failed(self) -> bool {
        self == -1
    }
}
impl Result for isize {
    fn failed(self) -> bool {
        self == -1
    }
}
impl<T> Result for *mut T {
    fn failed(self) -> bool {
        self.is_null()
    }
}

/// A host function's result, with `errno` as Android has it.
pub(crate) fn put<R: Result>(r: R) -> R {
    if r.failed() {
        set_errno(error(errno()));
    }
    r
}

/// Functions with the same arguments and results on both sides, but for `errno`.
macro_rules! same_but_errno {
    ($($name:ident($($a:ident: $t:ty),*) -> $r:ty;)*) => { $(
        pub unsafe extern "C" fn $name($($a: $t),*) -> $r {
            unsafe extern "C" { fn $name($($a: $t),*) -> $r; }
            $crate::bionic::put(unsafe { $name($($a),*) })
        }
    )* };
}
pub(crate) use same_but_errno;

pub(crate) use crate::arch::variadic;

/// The host's function for a name of Android's C library, or the place of its variable.
#[rustfmt::skip]
pub fn find(name: &CStr) -> Option<u64> {
    macro_rules! names {
        ($($name:literal => $what:expr,)*) => {
            match name.to_bytes() { $($name => $what as *const () as u64,)* _ => return None }
        };
    }
    let bytes = name.to_bytes();
    let of = |start: &[u8], table: fn(&[u8]) -> Option<u64>| bytes.strip_prefix(start).and_then(table);
    if let Some(at) = of(b"AMEDIAFORMAT_KEY_", data::media).or_else(|| of(b"SL_IID_", data::sound)).or_else(|| zlib::find(bytes)).or_else(|| crate::gl::find(name)) {
        return Some(at);
    }
    use {checked as c, events as v, sockets as k, crate::looper as l, crate::assets as a, crate::activity as aa, crate::configuration as ac, crate::input as ai, crate::window as aw, data as w, crate::dl as d, files as f, maps as m, process as o, signals as g, streams as s, text as t, threads as p, users as u};
    Some(names! {
        // The same arguments, results, errno values and meaning.
        b"atoi" => sys::atoi, b"calloc" => sys::calloc, b"close" => v::close, b"free" => sys::free, b"getenv" => o::getenv,
        b"isatty" => sys::isatty, b"malloc" => sys::malloc, b"memchr" => sys::memchr, b"memcmp" => sys::memcmp,
        b"memcpy" => sys::memcpy, b"memmove" => sys::memmove, b"memset" => sys::memset, b"nanosleep" => sys::nanosleep,
        b"posix_memalign" => sys::posix_memalign, b"pthread_detach" => sys::pthread_detach, b"pthread_self" => sys::pthread_self,
        b"strcmp" => sys::strcmp, b"strlen" => sys::strlen, b"strncmp" => sys::strncmp, b"wcslen" => sys::wcslen,
        b"wmemchr" => sys::wmemchr,
        b"dl_iterate_phdr" => d::iterate, b"dladdr" => d::address, b"dlclose" => d::close, b"dlerror" => d::error,
        b"android_dlopen_ext" => d::open_more, b"dlopen" => d::open, b"dlsym" => d::symbol,
        // The dynamic linker's, which Android's libdl calls with who asks.
        b"__loader_dlopen" => d::open_from, b"__loader_dlsym" => d::symbol_from, b"__loader_android_dlopen_ext" => d::open_more_from,
        b"__loader_dlclose" => d::close, b"__loader_dlerror" => d::error, b"__loader_dladdr" => d::address,
        b"__loader_dl_iterate_phdr" => d::iterate,
        // Not among C++'s own imports: the test library's.
        b"atan2" => sys::atan2, b"cbrt" => sys::cbrt, b"cos" => sys::cos, b"erf" => sys::erf, b"exp" => sys::exp,
        b"fmod" => sys::fmod, b"getuid" => sys::getuid, b"gmtime" => sys::gmtime, b"hypot" => sys::hypot, b"log" => sys::log,
        b"log1p" => sys::log1p, b"pow" => sys::pow, b"sin" => sys::sin, b"sinh" => sys::sinh, b"strstr" => sys::strstr,
        b"tan" => sys::tan, b"tgamma" => sys::tgamma, b"time" => sys::time, b"usleep" => sys::usleep,

        // What apps' libraries ask for besides: numbers, text, and who and when.
        b"acos" => sys::acos, b"acosh" => sys::acosh, b"asin" => sys::asin, b"asinh" => sys::asinh, b"atan" => sys::atan,
        b"atanh" => sys::atanh, b"ceil" => sys::ceil, b"cosh" => sys::cosh, b"erfc" => sys::erfc, b"exp2" => sys::exp2,
        b"expm1" => sys::expm1, b"fabs" => sys::fabs, b"floor" => sys::floor, b"lgamma" => sys::lgamma, b"log10" => sys::log10,
        b"log2" => sys::log2, b"rint" => sys::rint, b"round" => sys::round, b"sqrt" => sys::sqrt, b"tanh" => sys::tanh,
        b"trunc" => sys::trunc, b"erff" => sys::erff, b"frexp" => sys::frexp, b"frexpf" => sys::frexpf, b"ldexp" => sys::ldexp,
        b"ldexpf" => sys::ldexpf, b"lrint" => sys::lrint, b"lrintf" => sys::lrintf, b"nan" => sys::nan, b"nanf" => sys::nanf,
        b"nextafterf" => sys::nextafterf, b"sincos" => sys::__sincos, b"sincosf" => sys::__sincosf, b"tanhf" => sys::tanhf,
        b"acosf" => sys::acosf, b"asinf" => sys::asinf, b"atanf" => sys::atanf, b"ceilf" => sys::ceilf,
        b"cosf" => sys::cosf, b"exp2f" => sys::exp2f, b"expf" => sys::expf, b"expm1f" => sys::expm1f, b"fabsf" => sys::fabsf,
        b"floorf" => sys::floorf, b"log10f" => sys::log10f, b"log2f" => sys::log2f, b"logf" => sys::logf,
        b"roundf" => sys::roundf, b"sinf" => sys::sinf, b"sqrtf" => sys::sqrtf, b"tanf" => sys::tanf, b"truncf" => sys::truncf,
        b"atan2f" => sys::atan2f, b"fmodf" => sys::fmodf, b"hypotf" => sys::hypotf, b"powf" => sys::powf,
        b"bsearch" => sys::bsearch, b"qsort" => sys::qsort, b"lfind" => sys::lfind,
        b"tsearch" => sys::tsearch, b"tfind" => sys::tfind, b"tdelete" => sys::tdelete, b"twalk" => sys::twalk,
        b"strtok" => sys::strtok, b"stpcpy" => sys::stpcpy, b"wcschr" => sys::wcschr, b"scalbn" => sys::scalbn,
        b"scalbnf" => sys::scalbnf, b"ilogb" => t::ilogb, b"ilogbf" => t::ilogbf, b"ffs" => sys::ffs, b"sleep" => sys::sleep,
        b"strcasecmp" => sys::strcasecmp, b"strcat" => sys::strcat,
        b"strchr" => sys::strchr, b"strcpy" => sys::strcpy, b"strcspn" => sys::strcspn, b"strncasecmp" => sys::strncasecmp,
        b"strncat" => sys::strncat, b"strncpy" => sys::strncpy, b"strnlen" => sys::strnlen, b"strpbrk" => sys::strpbrk,
        b"strrchr" => sys::strrchr, b"strspn" => sys::strspn, b"strtok_r" => sys::strtok_r, b"strdup" => sys::strdup,
        b"strndup" => sys::strndup, b"memmem" => sys::memmem,
        b"getpid" => sys::getpid, b"getppid" => sys::getppid, b"geteuid" => sys::geteuid, b"getgid" => sys::getgid,
        b"getegid" => sys::getegid, b"sched_yield" => sys::sched_yield, b"mktime" => sys::mktime, b"timegm" => sys::timegm,
        b"localtime" => sys::localtime, b"localtime_r" => sys::localtime_r, b"gmtime_r" => sys::gmtime_r,
        b"tzset" => sys::tzset, b"difftime" => sys::difftime,
        b"isalnum" => t::isalnum, b"isalpha" => t::isalpha, b"isdigit" => t::isdigit, b"islower" => t::islower,
        b"isprint" => t::isprint, b"ispunct" => t::ispunct, b"isspace" => t::isspace, b"isupper" => t::isupper,
        b"isxdigit" => t::isxdigit, b"isdigit_l" => t::isdigit, b"islower_l" => t::islower, b"isupper_l" => t::isupper, b"isxdigit_l" => t::isxdigit,
        b"tolower" => t::lower, b"toupper" => t::upper,
        // The same, told how large a buffer is.
        b"__memcpy_chk" => c::memcpy, b"__poll_chk" => c::poll, b"__memmove_chk" => c::memmove, b"__memset_chk" => c::memset, b"__read_chk" => c::read,
        b"__readlink_chk" => c::readlink, b"__strcat_chk" => c::strcat, b"__strchr_chk" => c::strchr,
        b"__strcpy_chk" => c::strcpy, b"__strlcpy_chk" => c::strlcpy, b"__strlen_chk" => c::strlen,
        b"__strncpy_chk" => c::strncpy, b"__strrchr_chk" => c::strrchr, b"__vsnprintf_chk" => c::vsnprintf,
        b"__strncpy_chk2" => c::strncpy2, b"__open_2" => c::open, b"__assert2" => c::assert2,
        b"__fread_chk" => c::fread, b"__fwrite_chk" => c::fwrite, b"__memchr_chk" => c::memchr, b"__openat_2" => c::openat,
        b"__pread_chk" => c::pread, b"__pread64_chk" => c::pread, b"__pwrite_chk" => c::pwrite, b"__pwrite64_chk" => c::pwrite,
        b"__vsprintf_chk" => c::vsprintf, b"__write_chk" => c::write,
        // Memory and a file's locks and settings.
        b"dup" => m::dup, b"dup2" => m::dup2, b"fcntl" => m::fcntl, b"fsync" => m::fsync, b"getpagesize" => m::getpagesize,
        b"madvise" => m::madvise, b"mmap" => m::mmap, b"mprotect" => m::mprotect, b"mremap" => m::mremap,
        b"munmap" => m::munmap, b"poll" => m::poll, b"pread" => m::pread, b"pwrite" => m::pwrite, b"rand" => m::rand, b"srand" => sys::srand,
        b"fdatasync" => m::fsync, b"mmap64" => m::mmap, b"pread64" => m::pread, b"pwrite64" => m::pwrite,
        b"readv" => kernel::readv, b"writev" => kernel::writev,

        // The C++ runtime's and the process's own.
        b"__cxa_atexit" => cxa_atexit, b"__cxa_finalize" => cxa_finalize, b"__cxa_thread_atexit_impl" => p::thread_atexit,
        b"__errno" => sys::__error, b"__register_atfork" => register_atfork, b"__stack_chk_fail" => stack_chk_fail,
        b"__system_property_get" => system_property_get, b"abort" => abort, b"android_set_abort_message" => set_abort_message,
        b"exit" => exit, b"_exit" => exit, b"_Exit" => exit, b"getauxval" => getauxval, b"ioctl" => f::ioctl, b"realloc" => realloc, b"syscall" => kernel::syscall,
        b"sysconf" => sysconf, b"clock_gettime" => p::clock_gettime, b"clock_getres" => p::clock_getres, b"gettid" => p::gettid,
        // The log.
        b"__android_log_print" => s::log_print, b"__android_log_vprint" => s::log_vprint, b"__android_log_write" => s::log_write,
        b"closelog" => s::closelog, b"openlog" => s::openlog, b"syslog" => s::syslog,
        // errno's texts.
        b"__gnu_strerror_r" => t::gnu_strerror_r, b"strerror" => t::strerror, b"strerror_r" => t::strerror_r,
        // Threads.
        b"pthread_attr_destroy" => p::attr_destroy, b"pthread_attr_init" => p::attr_init,
        b"pthread_attr_setdetachstate" => p::attr_setdetachstate, b"pthread_attr_setstacksize" => p::attr_setstacksize,
        b"pthread_cond_broadcast" => p::cond_broadcast, b"pthread_cond_clockwait" => p::cond_clockwait,
        b"pthread_cond_destroy" => p::cond_destroy, b"pthread_cond_init" => p::cond_init, b"pthread_cond_signal" => p::cond_signal,
        b"pthread_cond_timedwait" => p::cond_timedwait, b"pthread_cond_wait" => p::cond_wait,
        b"pthread_condattr_destroy" => p::pair_destroy, b"pthread_condattr_init" => p::pair_init,
        b"pthread_condattr_setclock" => p::condattr_setclock, b"pthread_create" => p::create,
        b"pthread_getspecific" => p::getspecific, b"pthread_join" => p::join, b"pthread_key_create" => p::key_create,
        b"pthread_key_delete" => p::key_delete, b"pthread_mutex_destroy" => p::mutex_destroy, b"pthread_mutex_init" => p::mutex_init,
        b"pthread_mutex_lock" => p::mutex_lock, b"pthread_mutex_trylock" => p::mutex_trylock,
        b"pthread_mutex_unlock" => p::mutex_unlock, b"pthread_mutexattr_destroy" => p::pair_destroy,
        b"pthread_mutexattr_init" => p::pair_init, b"pthread_mutexattr_setpshared" => p::mutexattr_setpshared,
        b"pthread_mutexattr_settype" => p::mutexattr_settype, b"pthread_once" => p::once,
        b"pthread_rwlock_destroy" => p::rwlock_destroy, b"pthread_rwlock_init" => p::rwlock_init,
        b"pthread_rwlock_rdlock" => p::rwlock_rdlock, b"pthread_rwlock_tryrdlock" => p::rwlock_tryrdlock,
        b"pthread_rwlock_trywrlock" => p::rwlock_trywrlock, b"pthread_rwlock_unlock" => p::rwlock_unlock,
        b"pthread_rwlock_wrlock" => p::rwlock_wrlock, b"pthread_setname_np" => p::setname, b"pthread_setspecific" => p::setspecific,
        b"pthread_equal" => p::equal, b"sem_destroy" => p::sem_destroy, b"sem_getvalue" => p::sem_getvalue, b"sem_init" => p::sem_init,
        b"sem_post" => p::sem_post, b"sem_timedwait" => p::sem_timedwait, b"sem_trywait" => p::sem_trywait, b"sem_wait" => p::sem_wait,
        // The process and its memory.
        b"__system_property_find" => o::property_find, b"__system_property_read_callback" => o::property_read,
        b"__system_property_read" => o::property_copy,
        b"aligned_alloc" => o::aligned_alloc, b"basename" => o::basename, b"dirname" => o::dirname, b"fallocate" => o::fallocate,
        b"fallocate64" => o::fallocate, b"flock" => o::flock, b"getrlimit" => o::getrlimit, b"getrlimit64" => o::getrlimit,
        b"getrusage" => o::getrusage, b"memalign" => o::memalign, b"mincore" => o::mincore, b"msync" => o::msync,
        b"posix_fadvise" => o::posix_fadvise, b"posix_fadvise64" => o::posix_fadvise, b"posix_fallocate" => o::posix_fallocate,
        b"posix_fallocate64" => o::posix_fallocate, b"prctl" => o::prctl, b"readahead" => o::readahead,
        b"setrlimit" => o::setrlimit, b"setrlimit64" => o::setrlimit,
        b"fnmatch" => o::fnmatch, b"malloc_usable_size" => o::usable, b"memrchr" => o::memrchr, b"perror" => o::perror,
        b"pthread_attr_getstack" => p::attr_getstack, b"pthread_attr_getstacksize" => p::attr_getstacksize,
        b"pthread_getattr_np" => p::getattr, b"sched_setaffinity" => o::setaffinity,
        b"getpriority" => o::getpriority, b"setpriority" => o::setpriority, b"pthread_getschedparam" => o::getschedparam,
        b"pthread_setschedparam" => o::setschedparam, b"sched_get_priority_max" => o::priority_most,
        b"sched_get_priority_min" => o::priority_least, b"sched_getscheduler" => o::getscheduler,
        // Marks for a system trace, of which there is none.
        b"ATrace_beginAsyncSection" => o::trace, b"ATrace_beginSection" => o::trace, b"ATrace_endAsyncSection" => o::trace,
        b"ATrace_endSection" => o::trace, b"ATrace_isEnabled" => o::trace, b"ATrace_setCounter" => o::trace,
        // Signals, and the kernel's name.
        b"__pthread_cleanup_push" => p::cleanup_push, b"__pthread_cleanup_pop" => p::cleanup_pop,
        b"kill" => g::kill, b"pthread_kill" => g::pthread_kill, b"pthread_sigmask" => g::pthread_sigmask, b"raise" => g::raise,
        b"sigaction" => g::sigaction, b"sigaddset" => g::sigaddset, b"sigaltstack" => g::sigaltstack, b"sigdelset" => g::sigdelset,
        b"sigemptyset" => g::sigemptyset, b"sigfillset" => g::sigfillset, b"sigismember" => g::sigismember, b"signal" => g::signal,
        b"sigprocmask" => g::sigprocmask, b"sigwait" => g::sigwait, b"tgkill" => g::tgkill, b"uname" => g::uname,
        b"inotify_add_watch" => g::inotify_none, b"inotify_init" => g::inotify_init, b"inotify_init1" => g::inotify_init,
        b"inotify_rm_watch" => g::inotify_none,
        // What the libraries of the largest apps ask for besides.
        b"getnameinfo" => k::getnameinfo, b"nice" => o::nice, b"readdir_r" => f::readdir_r, b"strlcat" => sys::strlcat,
        b"strtoumax" => t::strtoull, b"strtoimax" => t::strtoll, b"__strncat_chk" => c::strncat, b"__strlcat_chk" => c::strlcat,
        b"sysinfo" => o::sysinfo, b"pthread_rwlockattr_init" => p::rwlockattr_init, b"pthread_rwlockattr_destroy" => p::rwlockattr_init,
        b"pthread_getcpuclockid" => p::getcpuclockid, b"fscanf" => s::fscanf, b"vfscanf" => s::vfscanf, b"vprintf" => s::vprintf,
        b"freopen" => s::freopen, b"vsyslog" => s::vsyslog, b"lutimes" => f::lutimes, b"execve" => o::execve, b"execv" => o::execv, b"execvp" => o::execv,
        b"mallinfo" => o::mallinfo, b"sched_getcpu" => o::getcpu, b"ASharedMemory_setProt" => o::shared_set_protection,
        b"imaxdiv" => sys::ldiv, b"lldiv" => sys::ldiv, b"nexttoward" => t::nexttoward, b"nexttowardf" => t::nexttowardf,
        b"inet_ntoa" => sys::inet_ntoa, b"gethostbyname" => k::gethostbyname, b"gethostbyname2" => k::gethostbyname2,
        b"gethostbyaddr" => k::gethostbyaddr, b"__get_h_errno" => k::host_error, b"getprotobyname" => k::no_protocol,
        b"getprotobynumber" => k::no_protocol,
        b"nextafter" => sys::nextafter, b"modf" => sys::modf, b"modff" => sys::modff, b"remainder" => sys::remainder,
        b"remainderf" => sys::remainderf, b"cbrtf" => sys::cbrtf, b"asinhf" => sys::asinhf, b"acoshf" => sys::acoshf,
        b"atanhf" => sys::atanhf, b"sinhf" => sys::sinhf, b"coshf" => sys::coshf, b"erfcf" => sys::erfcf,
        b"log1pf" => sys::log1pf, b"lgammaf" => sys::lgammaf, b"tgammaf" => sys::tgammaf, b"atol" => sys::atol,
        b"atoll" => sys::atoll, b"atof" => sys::atof, b"div" => sys::div, b"ldiv" => sys::ldiv, b"imaxabs" => sys::imaxabs,
        b"arc4random" => sys::arc4random, b"arc4random_buf" => sys::arc4random_buf,
        b"arc4random_uniform" => sys::arc4random_uniform, b"random" => sys::random, b"srandom" => sys::srandom,
        b"ctime_r" => sys::ctime_r, b"strptime" => sys::strptime, b"getprogname" => sys::getprogname, b"clock" => sys::clock,
        b"setjmp" => sys::setjmp, b"_setjmp" => sys::_setjmp, b"sigsetjmp" => sys::sigsetjmp, b"longjmp" => sys::longjmp,
        b"_longjmp" => sys::_longjmp, b"siglongjmp" => sys::siglongjmp, b"strlcpy" => sys::strlcpy,
        b"timezone" => &raw const sys::timezone, b"daylight" => &raw const sys::daylight, b"tzname" => &raw const sys::tzname,
        b"optarg" => &raw const sys::optarg, b"optind" => &raw const sys::optind, b"in6addr_any" => &raw const w::ANY,
        b"in6addr_loopback" => &raw const w::LOOPBACK, b"__fe_dfl_env" => &raw const w::FLOATING,
        b"AndroidBitmap_getInfo" => crate::bitmap::get_info, b"AndroidBitmap_lockPixels" => crate::bitmap::lock,
        b"AndroidBitmap_unlockPixels" => crate::bitmap::unlock, b"fgetc" => s::getc, b"rewind" => s::rewind,
        b"clearerr" => s::clearerr, b"getline" => s::getline, b"fopen64" => s::fopen, b"fseeko64" => s::fseeko,
        b"ftello64" => s::ftello, b"putchar" => s::putchar, b"setenv" => o::setenv, b"unsetenv" => o::unsetenv,
        b"putenv" => o::putenv, b"ctime" => sys::ctime, b"strsep" => sys::strsep, b"strcasestr" => sys::strcasestr,
        b"wcscmp" => sys::wcscmp, b"flockfile" => s::flockfile, b"funlockfile" => s::funlockfile,
        b"getc_unlocked" => s::getc, b"putc_unlocked" => s::fputc,
        b"mkdtemp" => o::mkdtemp, b"mlock" => o::mlock, b"munlock" => o::munlock, b"alarm" => o::alarm,
        b"fork" => o::fork, b"vfork" => o::fork, b"ptrace" => o::ptrace, b"waitpid" => o::waitpid, b"wait" => o::wait, b"sched_getaffinity" => o::getaffinity,
        b"__sched_cpucount" => o::cpu_count, b"sched_getparam" => o::getparam, b"sched_setscheduler" => o::setscheduler,
        b"clock_nanosleep" => o::clock_nanosleep, b"posix_madvise" => o::posix_madvise,
        b"android_get_device_api_level" => o::api_level, b"getrandom" => o::getrandom, b"getentropy" => o::getentropy,
        b"ASharedMemory_create" => o::shared_create, b"ASharedMemory_getSize" => o::shared_size,
        b"memfd_create" => o::memfd_create, b"tcgetattr" => o::no_terminal, b"tcsetattr" => o::no_terminal,
        b"__FD_SET_chk" => c::fd_set, b"__FD_CLR_chk" => c::fd_clear, b"__FD_ISSET_chk" => c::fd_is_set,
        b"__umask_chk" => f::umask, b"__sendto_chk" => c::sendto, b"__assert" => c::assert, b"select" => v::select,
        b"pthread_gettid_np" => p::gettid_of, b"pthread_attr_getguardsize" => p::attr_getguardsize,
        b"pthread_mutexattr_setprotocol" => p::mutexattr_setprotocol, b"__android_log_assert" => s::log_assert,
        b"__android_log_buf_write" => s::log_buf_write,
        // The phone's fonts.
        b"ASystemFontIterator_open" => fonts::iterator_open, b"ASystemFontIterator_next" => fonts::iterator_next,
        b"ASystemFontIterator_close" => fonts::iterator_close, b"AFont_close" => fonts::close, b"AFont_getFontFilePath" => fonts::path,
        b"AFont_getWeight" => fonts::weight, b"AFont_isItalic" => fonts::is_italic, b"AFont_getLocale" => fonts::locale,
        b"AFont_getCollectionIndex" => fonts::collection, b"AFont_getAxisCount" => fonts::axis_count,
        b"AFont_getAxisTag" => fonts::axis_tag, b"AFont_getAxisValue" => fonts::axis_value,
        // How long a frame may take, which a phone's kernel plans by and this one doesn't.
        b"APerformanceHint_getManager" => o::hints, b"APerformanceHint_createSession" => o::hint_session,
        b"APerformanceHint_getPreferredUpdateRateNanos" => o::hint_rate, b"APerformanceHint_updateTargetWorkDuration" => o::hinted,
        b"APerformanceHint_reportActualWorkDuration" => o::hinted, b"APerformanceHint_closeSession" => o::hint_over,
        b"android_res_nquery" => k::name_query, b"android_res_nresult" => k::name_result,
        // Floating point's flags have the same numbers, rounding hasn't.
        b"feclearexcept" => sys::feclearexcept, b"fetestexcept" => sys::fetestexcept, b"feraiseexcept" => sys::feraiseexcept,
        b"fegetround" => o::fegetround, b"fesetround" => o::fesetround,
        // Files that say when something happens, and a thread's Looper, which watches files.
        b"epoll_create" => v::epoll_create, b"epoll_create1" => v::epoll_create1, b"epoll_ctl" => v::epoll_ctl,
        b"epoll_pwait" => v::epoll_pwait, b"epoll_wait" => v::epoll_wait, b"eventfd" => v::eventfd,
        b"eventfd_read" => v::eventfd_read, b"eventfd_write" => v::eventfd_write, b"timerfd_create" => v::timerfd_create,
        b"timerfd_gettime" => v::timerfd_gettime, b"timerfd_settime" => v::timerfd_settime,
        b"ALooper_acquire" => l::acquire, b"ALooper_addFd" => l::add, b"ALooper_forThread" => l::for_thread,
        b"ALooper_pollAll" => l::poll_all, b"ALooper_pollOnce" => l::poll_once, b"ALooper_prepare" => l::prepare,
        b"ALooper_release" => l::release, b"ALooper_removeFd" => l::remove, b"ALooper_wake" => l::wake,
        // Sockets.
        b"__cmsg_nxthdr" => k::next_control, b"accept" => k::accept, b"accept4" => k::accept4, b"bind" => k::bind,
        b"connect" => k::connect, b"freeaddrinfo" => k::freeaddrinfo, b"gai_strerror" => k::gai_strerror,
        b"getaddrinfo" => k::getaddrinfo, b"getifaddrs" => k::getifaddrs, b"freeifaddrs" => k::freeifaddrs, b"gethostname" => k::gethostname, b"getpeername" => k::getpeername,
        b"getsockname" => k::getsockname, b"getsockopt" => k::getsockopt, b"if_indextoname" => k::if_indextoname,
        b"if_nametoindex" => k::if_nametoindex, b"inet_addr" => k::inet_addr, b"inet_ntop" => k::inet_ntop,
        b"inet_aton" => k::inet_aton, b"inet_pton" => k::inet_pton, b"listen" => k::listen, b"recv" => k::recv, b"recvfrom" => k::recvfrom,
        b"recvmmsg" => k::recvmmsg, b"recvmsg" => k::recvmsg, b"send" => k::send, b"sendmmsg" => k::sendmmsg,
        b"sendmsg" => k::sendmsg, b"sendto" => k::sendto, b"setsockopt" => k::setsockopt, b"shutdown" => k::shutdown,
        b"socket" => k::socket, b"socketpair" => k::socketpair,
        // What a library that draws its own screen uses: its window, its input, its activity and the phone's configuration.
        b"AConfiguration_copy" => ac::copy, b"AConfiguration_delete" => ac::delete,
        b"AConfiguration_fromAssetManager" => ac::from_assets, b"AConfiguration_getCountry" => ac::country,
        b"AConfiguration_getDensity" => ac::number::<4>, b"AConfiguration_getKeyboard" => ac::number::<5>,
        b"AConfiguration_getKeysHidden" => ac::number::<7>, b"AConfiguration_getLanguage" => ac::language,
        b"AConfiguration_getLayoutDirection" => ac::number::<18>, b"AConfiguration_getMcc" => ac::number::<0>,
        b"AConfiguration_getMnc" => ac::number::<1>, b"AConfiguration_getNavHidden" => ac::number::<8>,
        b"AConfiguration_getNavigation" => ac::number::<6>, b"AConfiguration_getOrientation" => ac::number::<2>,
        b"AConfiguration_getScreenHeightDp" => ac::number::<16>, b"AConfiguration_getScreenLong" => ac::number::<11>,
        b"AConfiguration_getScreenRound" => ac::number::<12>, b"AConfiguration_getScreenSize" => ac::number::<10>,
        b"AConfiguration_getScreenWidthDp" => ac::number::<15>, b"AConfiguration_getSdkVersion" => ac::number::<9>,
        b"AConfiguration_getSmallestScreenWidthDp" => ac::number::<17>, b"AConfiguration_getTouchscreen" => ac::number::<3>,
        b"AConfiguration_getUiModeNight" => ac::number::<14>, b"AConfiguration_getUiModeType" => ac::number::<13>,
        b"AConfiguration_new" => ac::new, b"AInputEvent_getDeviceId" => ai::device, b"AInputEvent_getSource" => ai::source,
        b"AInputEvent_getType" => ai::kind, b"AInputQueue_attachLooper" => ai::attach,
        b"AInputQueue_detachLooper" => ai::detach, b"AInputQueue_finishEvent" => ai::finish,
        b"AInputQueue_getEvent" => ai::next, b"AInputQueue_hasEvents" => ai::has_events,
        b"AInputQueue_preDispatchEvent" => ai::before, b"AKeyEvent_getAction" => ai::action,
        b"AKeyEvent_getDownTime" => ai::down, b"AKeyEvent_getEventTime" => ai::time, b"AKeyEvent_getFlags" => ai::flags,
        b"AKeyEvent_getKeyCode" => ai::first, b"AKeyEvent_getMetaState" => ai::meta, b"AKeyEvent_getRepeatCount" => ai::repeats,
        b"AKeyEvent_getScanCode" => ai::second, b"AMotionEvent_getAction" => ai::action,
        b"AMotionEvent_getAxisValue" => ai::axis, b"AMotionEvent_getButtonState" => ai::first,
        b"AMotionEvent_getDownTime" => ai::down, b"AMotionEvent_getEdgeFlags" => ai::second,
        b"AMotionEvent_getEventTime" => ai::time, b"AMotionEvent_getFlags" => ai::flags,
        b"AMotionEvent_getHistoricalAxisValue" => ai::past_axis, b"AMotionEvent_getHistoricalEventTime" => ai::history_time,
        b"AMotionEvent_getHistoricalOrientation" => ai::past::<8>, b"AMotionEvent_getHistoricalPressure" => ai::past::<2>,
        b"AMotionEvent_getHistoricalRawX" => ai::past::<11>, b"AMotionEvent_getHistoricalRawY" => ai::past::<12>,
        b"AMotionEvent_getHistoricalSize" => ai::past::<3>, b"AMotionEvent_getHistoricalToolMajor" => ai::past::<6>,
        b"AMotionEvent_getHistoricalToolMinor" => ai::past::<7>, b"AMotionEvent_getHistoricalTouchMajor" => ai::past::<4>,
        b"AMotionEvent_getHistoricalTouchMinor" => ai::past::<5>, b"AMotionEvent_getHistoricalX" => ai::past::<0>,
        b"AMotionEvent_getHistoricalY" => ai::past::<1>, b"AMotionEvent_getHistorySize" => ai::history,
        b"AMotionEvent_getMetaState" => ai::meta, b"AMotionEvent_getOrientation" => ai::now::<8>,
        b"AMotionEvent_getPointerCount" => ai::pointers, b"AMotionEvent_getPointerId" => ai::pointer_id,
        b"AMotionEvent_getPressure" => ai::now::<2>, b"AMotionEvent_getRawX" => ai::now::<11>,
        b"AMotionEvent_getRawY" => ai::now::<12>, b"AMotionEvent_getSize" => ai::now::<3>,
        b"AMotionEvent_getToolMajor" => ai::now::<6>, b"AMotionEvent_getToolMinor" => ai::now::<7>,
        b"AMotionEvent_getToolType" => ai::tool, b"AMotionEvent_getTouchMajor" => ai::now::<4>,
        b"AMotionEvent_getTouchMinor" => ai::now::<5>, b"AMotionEvent_getX" => ai::now::<0>,
        b"AMotionEvent_getXOffset" => ai::offset_x, b"AMotionEvent_getXPrecision" => ai::precision_x,
        b"AMotionEvent_getY" => ai::now::<1>, b"AMotionEvent_getYOffset" => ai::offset_y,
        b"AMotionEvent_getYPrecision" => ai::precision_y, b"ANativeActivity_finish" => aa::finish,
        b"ANativeActivity_hideSoftInput" => aa::hide_keyboard, b"ANativeActivity_setWindowFlags" => aa::set_window_flags,
        b"ANativeActivity_setWindowFormat" => aa::set_window_format, b"ANativeActivity_showSoftInput" => aa::show_keyboard,
        b"ANativeWindow_acquire" => aw::acquire, b"ANativeWindow_fromSurface" => aw::from_surface,
        b"ANativeWindow_getBuffersDataSpace" => aw::colors, b"ANativeWindow_getFormat" => aw::format,
        b"ANativeWindow_getHeight" => aw::height, b"ANativeWindow_getWidth" => aw::width, b"ANativeWindow_lock" => aw::lock,
        b"ANativeWindow_release" => aw::release, b"ANativeWindow_setBuffersDataSpace" => aw::set_colors,
        b"ANativeWindow_setBuffersGeometry" => aw::set_geometry, b"ANativeWindow_setBuffersTransform" => aw::set_transform,
        b"ANativeWindow_setFrameRate" => aw::set_rate, b"ANativeWindow_setFrameRateWithChangeStrategy" => aw::set_rate_when,
        b"ANativeWindow_toSurface" => aw::to_surface, b"ANativeWindow_tryAllocateBuffers" => aw::nothing_to_do,
        b"ANativeWindow_unlockAndPost" => aw::post,
        // The app's assets.
        b"AAssetManager_fromJava" => a::from_java, b"AAssetManager_open" => a::open, b"AAsset_close" => a::close,
        b"AAsset_getBuffer" => a::buffer, b"AAsset_getLength" => a::length, b"AAsset_getLength64" => a::length,
        b"AAsset_getRemainingLength" => a::remaining, b"AAsset_getRemainingLength64" => a::remaining,
        b"AAsset_isAllocated" => a::is_allocated, b"AAsset_openFileDescriptor" => a::descriptor,
        b"AAsset_openFileDescriptor64" => a::descriptor, b"AAsset_read" => a::read, b"AAsset_seek" => a::seek,
        b"AAsset_seek64" => a::seek,
        // Files.
        b"chdir" => f::chdir, b"chmod" => f::chmod, b"closedir" => f::closedir, b"dirfd" => f::dirfd, b"fchmod" => f::fchmod,
        b"fchmodat" => f::fchmodat, b"fdopendir" => f::fdopendir, b"fstat" => f::fstat, b"fstatat" => f::fstatat,
        b"ftruncate" => f::ftruncate, b"getcwd" => f::getcwd, b"link" => f::link, b"lseek" => f::lseek, b"lstat" => f::lstat,
        b"mkdir" => f::mkdir, b"mkstemp" => f::mkstemp, b"mkstemp64" => f::mkstemp, b"readlinkat" => f::readlinkat, b"open" => f::open, b"openat" => f::openat, b"opendir" => f::opendir, b"pathconf" => f::pathconf,
        b"pipe2" => f::pipe2, b"read" => f::read, b"readdir" => f::readdir, b"readlink" => f::readlink, b"realpath" => f::realpath,
        b"remove" => f::remove, b"rename" => f::rename, b"rmdir" => f::rmdir, b"sendfile" => f::sendfile, b"stat" => f::stat,
        b"statvfs" => f::statvfs, b"statvfs64" => f::statvfs, b"symlink" => f::symlink, b"truncate" => f::truncate, b"umask" => f::umask,
        b"access" => f::access, b"faccessat" => f::faccessat, b"fchdir" => f::fchdir, b"fstatat64" => f::fstatat, b"sendfile64" => f::sendfile, b"symlinkat" => f::symlinkat, b"fchown" => f::fchown, b"fstat64" => f::fstat, b"ftruncate64" => f::ftruncate,
        b"gettimeofday" => f::gettimeofday, b"lseek64" => f::lseek, b"lstat64" => f::lstat, b"open64" => f::open,
        b"openat64" => f::openat, b"pipe" => f::pipe, b"readdir64" => f::readdir, b"stat64" => f::stat, b"unlink" => f::unlink,
        b"utimes" => f::utimes, b"utime" => f::utime, b"linkat" => f::linkat, b"mkdirat" => f::mkdirat, b"mkfifo" => f::mkfifo, b"renameat" => f::renameat,
        b"unlinkat" => f::unlinkat, b"utimensat" => f::utimensat, b"write" => f::write,
        b"getxattr" => f::getxattr, b"lgetxattr" => f::lgetxattr, b"listxattr" => f::listxattr, b"llistxattr" => f::llistxattr,
        b"fgetxattr" => f::fgetxattr, b"fsetxattr" => f::fsetxattr, b"fstatfs" => f::fstatfs, b"fstatfs64" => f::fstatfs, b"rewinddir" => f::rewinddir, b"statfs" => f::statfs, b"statfs64" => f::statfs,
        b"lsetxattr" => f::lsetxattr, b"setxattr" => f::setxattr,
        b"chown" => f::chown, b"lchown" => f::lchown,
        // Users and groups.
        b"getgrgid" => u::getgrgid, b"getgrnam" => u::getgrnam, b"getpwnam" => u::getpwnam, b"getpwnam_r" => u::getpwnam_r,
        b"getpwuid" => u::getpwuid, b"getpwuid_r" => u::getpwuid_r,
        // Streams, which may be one of __sF's.
        b"__sF" => &raw const s::FIRST, b"stderr" => &raw const s::STDERR, b"stdin" => &raw const s::STDIN, b"_ctype_" => &raw const t::CTYPE,
        b"environ" => o::environ(), b"__progname" => o::name(), b"stdout" => &raw const s::STDOUT,
        b"fclose" => s::fclose, b"fdopen" => s::fdopen, b"feof" => s::feof, b"ferror" => s::ferror, b"fflush" => s::fflush,
        b"fgets" => s::fgets, b"fileno" => s::fileno, b"fopen" => s::fopen, b"fputc" => s::fputc, b"putc" => s::fputc, b"fputs" => s::fputs,
        b"fputwc" => s::fputwc, b"fread" => s::fread, b"fseek" => s::fseeko, b"fseeko" => s::fseeko, b"ftell" => s::ftello,
        b"ftello" => s::ftello, b"fwrite" => s::fwrite, b"getc" => s::getc, b"getwc" => s::getwc, b"puts" => s::puts,
        b"funopen" => s::funopen, b"setbuf" => s::setbuf, b"setvbuf" => s::setvbuf, b"ungetc" => s::ungetc, b"ungetwc" => s::ungetwc,
        // Variable arguments.
        b"asprintf" => s::asprintf, b"fprintf" => s::fprintf, b"printf" => s::printf, b"snprintf" => s::snprintf,
        b"sprintf" => s::sprintf, b"sscanf" => s::sscanf, b"swprintf" => s::swprintf, b"vasprintf" => s::vasprintf,
        b"vfprintf" => s::vfprintf, b"vsnprintf" => s::vsnprintf, b"vsprintf" => s::vsprintf, b"vsscanf" => print::vsscanf, b"vswprintf" => s::vswprintf,
        // Numbers.
        b"strtod_l" => t::strtod, b"strtof_l" => t::strtof, b"strtod" => t::strtod, b"strtof" => t::strtof, b"strtol" => t::strtoll, b"strtold" => t::strtold, b"strtold_l" => t::strtold,
        b"strtoll" => t::strtoll, b"strtoll_l" => t::strtoll, b"strtoul" => t::strtoull, b"strtoull" => t::strtoull,
        b"strtoull_l" => t::strtoull, b"wcstod" => t::wcstod, b"wcstof" => t::wcstof, b"wcstol" => t::wcstoll,
        b"wcstold" => t::wcstold, b"wcstoll" => t::wcstoll, b"wcstoul" => t::wcstoull, b"wcstoull" => t::wcstoull,
        // Locales and wide characters.
        b"__ctype_get_mb_cur_max" => t::mb_cur_max, b"btowc" => t::btowc, b"freelocale" => t::freelocale,
        b"localeconv" => t::localeconv, b"newlocale" => t::newlocale, b"setlocale" => t::setlocale, b"uselocale" => t::uselocale,
        b"iswalpha_l" => t::iswalpha, b"iswblank_l" => t::iswblank, b"iswcntrl_l" => t::iswcntrl, b"iswdigit_l" => t::iswdigit,
        b"iswlower_l" => t::iswlower, b"iswprint_l" => t::iswprint, b"iswpunct_l" => t::iswpunct, b"iswspace_l" => t::iswspace,
        b"iswupper_l" => t::iswupper, b"iswxdigit_l" => t::iswxdigit, b"mbrlen" => t::mbrlen, b"mbrtowc" => t::mbrtowc,
        b"mbsinit" => t::mbsinit, b"mbsnrtowcs" => t::mbsnrtowcs, b"mbsrtowcs" => t::mbsrtowcs, b"mbtowc" => t::mbtowc,
        b"strcoll_l" => sys::strcmp, b"strftime_l" => t::strftime, b"strxfrm_l" => t::strxfrm, b"tolower_l" => t::tolower,
        b"toupper_l" => t::toupper, b"towlower_l" => t::towlower, b"towupper_l" => t::towupper, b"wcrtomb" => t::wcrtomb,
        b"wcscoll_l" => t::wcscoll, b"wcsnrtombs" => t::wcsnrtombs, b"wcsrtombs" => t::wcsrtombs, b"wcsxfrm_l" => t::wcsxfrm,
        b"wctob" => t::wctob, b"wmemcmp" => t::wmemcmp,
        // Without a locale, which all of Android's are alike anyway.
        b"iswalpha" => t::iswalpha, b"iswblank" => t::iswblank, b"iswcntrl" => t::iswcntrl, b"iswdigit" => t::iswdigit,
        b"iswlower" => t::iswlower, b"iswprint" => t::iswprint, b"iswpunct" => t::iswpunct, b"iswspace" => t::iswspace,
        b"iswupper" => t::iswupper, b"iswxdigit" => t::iswxdigit, b"strcoll" => sys::strcmp, b"strftime" => t::strftime,
        b"strxfrm" => t::strxfrm, b"towlower" => t::towlower, b"towupper" => t::towupper, b"wcscoll" => t::wcscoll,
        b"wcsxfrm" => t::wcsxfrm, b"wmemcpy" => sys::wmemcpy, b"wmemmove" => sys::wmemmove, b"wmemset" => sys::wmemset,
    })
}

pub(crate) const SDK_NAME: &CStr = c"ro.build.version.sdk";
pub(crate) const SDK_VALUE: &CStr = c"36";

/// The SDK version, and nothing for every other property. `value` has PROP_VALUE_MAX bytes, 92.
unsafe extern "C" fn system_property_get(name: *const c_char, value: *mut c_char) -> c_int {
    let known = unsafe { CStr::from_ptr(name) } == SDK_NAME;
    let answer = if known { SDK_VALUE } else { c"" };
    unsafe { std::ptr::copy_nonoverlapping(answer.as_ptr(), value, answer.count_bytes() + 1) };
    answer.count_bytes() as c_int
}

/// Nothing is ever unloaded, and ART ends without running what is registered.
extern "C" fn cxa_atexit(_f: *const c_void, _argument: *const c_void, _library: *const c_void) -> c_int {
    0
}

extern "C" fn cxa_finalize(_library: *const c_void) {}

unsafe extern "C" fn register_atfork(before: sys::AtFork, parent: sys::AtFork, child: sys::AtFork, _library: *const c_void) -> c_int {
    // A library stays loaded, and so its functions do.
    error(unsafe { sys::pthread_atfork(before, parent, child) })
}

extern "C" fn stack_chk_fail() -> ! {
    say!("a library's stack guard was overwritten");
    sys::end()
}

static ABORT_MESSAGE: Mutex<Option<String>> = Mutex::new(None);

unsafe extern "C" fn set_abort_message(message: *const c_char) {
    if !message.is_null() {
        let message = unsafe { CStr::from_ptr(message) }.to_string_lossy().into_owned();
        *ABORT_MESSAGE.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(message);
    }
}

extern "C" fn abort() -> ! {
    // It may be called while the message is being set.
    let message = ABORT_MESSAGE.try_lock().ok().and_then(|mut m| m.take());
    say!("a library called abort: {}", message.as_deref().unwrap_or("it gave no reason"));
    sys::end()
}

extern "C" fn exit(code: c_int) -> ! {
    say!("a library called exit({code})");
    sys::end()
}

unsafe extern "C" fn realloc(at: *mut c_void, size: usize) -> *mut c_void {
    if !at.is_null() && size == 0 {
        unsafe { sys::free(at) };
        return std::ptr::null_mut();
    }
    unsafe { sys::realloc(at, size) }
}

/// The page size and what the processor can do, as Linux says it.
extern "C" fn getauxval(kind: u64) -> u64 {
    const FEATURES: [(&CStr, u32); 10] = [
        (c"hw.optional.AdvSIMD", 0),
        (c"hw.optional.AdvSIMD", 1),
        (c"hw.optional.arm.FEAT_AES", 3),
        (c"hw.optional.arm.FEAT_PMULL", 4),
        (c"hw.optional.arm.FEAT_SHA1", 5),
        (c"hw.optional.arm.FEAT_SHA256", 6),
        (c"hw.optional.armv8_crc32", 7),
        (c"hw.optional.arm.FEAT_LSE", 8),
        (c"hw.optional.arm.FEAT_FP16", 9),
        (c"hw.optional.arm.FEAT_FP16", 10),
    ];
    match kind {
        6 => emu_elfmath::PAGE,
        16 => FEATURES.iter().filter(|f| sys::feature(f.0)).fold(0, |bits, f| bits | 1 << f.1),
        _ => {
            set_errno(2);
            0
        }
    }
}

extern "C" fn sysconf(name: c_int) -> c_long {
    let host = match name {
        // The longest line, the parts of one writev, room for a group's or a user's entry, a thread's smallest stack,
        // and the POSIX version: bionic's own constants.
        0x09 => return 2048,
        0x26 | 0x47 | 0x48 => return 1024,
        0x4c => return 16384,
        0x64 => return 200_809,
        0x06 => 3,
        0x0b => 5,
        0x27 | 0x28 => 29,
        0x60 => 57,
        0x61 => 58,
        0x62 => 200,
        _ => unsupported("sysconf", "the name", i64::from(name)),
    };
    unsafe { sys::sysconf(host) }
}
