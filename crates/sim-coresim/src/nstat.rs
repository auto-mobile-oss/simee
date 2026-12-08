//! The kernel's per-flow network statistics, through NetworkStatistics.framework (private; what
//! `nettop` reads), loaded at runtime. Read here for when each TCP flow was opened (#649), which
//! neither libproc's socket info nor `nettop`'s columns report: a source's `startAbsoluteTime` is
//! the `mach_continuous_time` at which the kernel created the flow.
//!
//! One read costs a few milliseconds in this process (no spawn): a manager is created, every TCP
//! source is added and described once, and the manager is destroyed.

use std::collections::HashSet;
use std::ffi::{CStr, c_char, c_void};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use block2::{Block, RcBlock};

use crate::error::{Error, Result};
use crate::rt::Library;

const FRAMEWORK: &str = "/System/Library/PrivateFrameworks/NetworkStatistics.framework/NetworkStatistics";

/// One TCP flow of a process, as the network statistics describe it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub pid: i32,
    /// The ends as BSD `sockaddr_in` / `sockaddr_in6` bytes.
    pub local: Vec<u8>,
    pub remote: Vec<u8>,
    /// `startAbsoluteTime`, in `mach_continuous_time` ticks.
    pub start: u64,
}

/// The host's clocks, read together right after the sources.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    /// `mach_continuous_time`.
    pub ticks: u64,
    /// Unix nanoseconds at continuous-clock zero, fixed for the process (see `clock`), so a
    /// flow's wall-clock time is the same on every call.
    pub epoch_ns: i128,
    /// Nanoseconds are ticks × numer / denom.
    pub numer: u64,
    pub denom: u64,
}

type CFTypeRef = *const c_void;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDictionaryGetValue(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(number: CFTypeRef, kind: isize, value: *mut c_void) -> u8;
    fn CFDataGetTypeID() -> usize;
    fn CFDataGetLength(data: CFTypeRef) -> isize;
    fn CFDataGetBytePtr(data: CFTypeRef) -> *const u8;
}

unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
    fn mach_continuous_time() -> u64;
}

const CF_NUMBER_SINT64: isize = 4;

type SourceAdded = Block<dyn Fn(*mut c_void, *mut c_void)>;
type Described = Block<dyn Fn(*mut c_void)>;
type Done = Block<dyn Fn()>;

type CreateFn = unsafe extern "C" fn(CFTypeRef, *mut c_void, *const SourceAdded) -> *mut c_void;
type AddAllFn = unsafe extern "C" fn(*mut c_void, u64, u64);
type SetDescriptionFn = unsafe extern "C" fn(*mut c_void, *const Described);
type QueryAllFn = unsafe extern "C" fn(*mut c_void, *const Done);
type DestroyFn = unsafe extern "C" fn(*mut c_void);

/// The framework's entry points and the description keys this module reads.
#[derive(Clone, Copy)]
struct Api {
    create: CreateFn,
    add_all_tcp: AddAllFn,
    set_description_block: SetDescriptionFn,
    query_all_descriptions: QueryAllFn,
    destroy: DestroyFn,
    key_pid: CFTypeRef,
    key_local: CFTypeRef,
    key_remote: CFTypeRef,
    key_start: CFTypeRef,
}

// SAFETY: the function pointers are plain code addresses and the keys are immutable constant
// CFStrings the framework never frees; both may be used from any thread.
unsafe impl Send for Api {}
// SAFETY: as above: nothing in `Api` is mutated after it is loaded.
unsafe impl Sync for Api {}

fn api() -> Result<Api> {
    static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
    // The cached text is the missing API alone, so wrapping it again doesn't repeat the advice.
    let found = API.get_or_init(|| {
        load().map_err(|e| match e {
            Error::Unavailable(what) => what,
            other => other.to_string(),
        })
    });
    found.clone().map_err(Error::Unavailable)
}

fn load() -> Result<Api> {
    let lib = Library::open(FRAMEWORK)?;
    let f = |name: &CStr| lib.symbol(name).map(|p| p.as_ptr());
    // A key symbol is the address of a `CFStringRef` constant.
    let key = |name: &CStr| -> Result<CFTypeRef> {
        let p = f(name)?.cast::<CFTypeRef>();
        // SAFETY: the symbol is an exported `const CFStringRef`; reading it yields the string.
        let value = unsafe { p.read() };
        if value.is_null() { Err(Error::Unavailable(format!("{} is null", name.to_string_lossy()))) } else { Ok(value) }
    };
    // Each transmute below turns the framework's function of that name into the pointer type of
    // its C signature, as nettop calls it.
    Ok(Api {
        // SAFETY: as above.
        create: unsafe { std::mem::transmute::<*mut c_void, CreateFn>(f(c"NStatManagerCreate")?) },
        // SAFETY: as above.
        add_all_tcp: unsafe { std::mem::transmute::<*mut c_void, AddAllFn>(f(c"NStatManagerAddAllTCPWithFilter")?) },
        // SAFETY: as above.
        set_description_block: unsafe { std::mem::transmute::<*mut c_void, SetDescriptionFn>(f(c"NStatSourceSetDescriptionBlock")?) },
        // SAFETY: as above.
        query_all_descriptions: unsafe { std::mem::transmute::<*mut c_void, QueryAllFn>(f(c"NStatManagerQueryAllSourcesDescriptions")?) },
        // SAFETY: as above.
        destroy: unsafe { std::mem::transmute::<*mut c_void, DestroyFn>(f(c"NStatManagerDestroy")?) },
        key_pid: key(c"kNStatSrcKeyPID")?,
        key_local: key(c"kNStatSrcKeyLocal")?,
        key_remote: key(c"kNStatSrcKeyRemote")?,
        key_start: key(c"kNStatSrcKeyStartAbsoluteTime")?,
    })
}

/// The serial queue every callback runs on, so the completion comes after the descriptions.
fn queue() -> *mut c_void {
    static QUEUE: OnceLock<usize> = OnceLock::new();
    // SAFETY: the label is NUL-terminated and a null attribute makes a serial queue; the queue is
    // never released, so the address stays valid for the process's life.
    *QUEUE.get_or_init(|| unsafe { dispatch_queue_create(c"simee.nstat".as_ptr(), std::ptr::null()) } as usize) as *mut c_void
}

/// The TCP flows of `pids` (all of them, loopback included) with the time each was opened, and
/// the clock to read those times on. Waits up to `timeout` for the framework to describe them.
pub fn tcp_sources(pids: &[i32], timeout: Duration) -> Result<(Vec<Source>, Clock)> {
    let api = api()?;
    let wanted: Arc<HashSet<i32>> = Arc::new(pids.iter().copied().collect());
    let found: Arc<Mutex<Vec<Source>>> = Arc::default();

    let described = {
        let (wanted, found) = (wanted.clone(), found.clone());
        RcBlock::new(move |dict: *mut c_void| {
            if let Some(source) = describe(&api, dict.cast_const()).filter(|s| wanted.contains(&s.pid)) {
                found.lock().unwrap_or_else(|e| e.into_inner()).push(source);
            }
        })
    };
    let added = {
        let described = described.clone();
        RcBlock::new(move |source: *mut c_void, _context: *mut c_void| {
            // SAFETY: `source` is the source the framework just added; the block is copied by
            // the framework and outlives the call.
            unsafe { (api.set_description_block)(source, &*described) };
        })
    };
    let (tx, rx) = mpsc::channel::<()>();
    let done = RcBlock::new(move || {
        let _ = tx.send(());
    });

    // SAFETY: a null allocator is the default one, the queue is a live serial queue and the block
    // has the signature the framework calls (source, context).
    let manager = unsafe { (api.create)(std::ptr::null(), queue(), &*added) };
    if manager.is_null() {
        return Err(Error::Service { op: "NStatManagerCreate", message: "returned null".into() });
    }
    // SAFETY: `manager` is live; filter 0 and 0 ask for no interface filter and no events.
    unsafe { (api.add_all_tcp)(manager, 0, 0) };
    // SAFETY: `manager` is live and `done` takes no arguments.
    unsafe { (api.query_all_descriptions)(manager, &*done) };
    let answered = rx.recv_timeout(timeout);
    let clock = clock();
    // SAFETY: `manager` is live and not used after this; a callback still queued holds its own
    // copy of the blocks, whose captures are reference-counted.
    unsafe { (api.destroy)(manager) };
    if answered.is_err() {
        return Err(Error::Service { op: "network statistics", message: format!("no descriptions within {timeout:?}") });
    }
    let sources = std::mem::take(&mut *found.lock().unwrap_or_else(|e| e.into_inner()));
    Ok((sources, clock))
}

fn clock() -> Clock {
    let (numer, denom) = crate::procs::timebase();
    // SAFETY: mach_continuous_time takes nothing and reads a clock.
    let ticks = unsafe { mach_continuous_time() };
    // The wall clock is read once, so a later reading or a clock adjustment can't move a flow's
    // time: callers compare it between polls to tell one socket from another.
    static EPOCH_NS: OnceLock<i128> = OnceLock::new();
    let epoch_ns = *EPOCH_NS.get_or_init(|| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i128);
        now - i128::from(ticks) * i128::from(numer) / i128::from(denom.max(1))
    });
    Clock { ticks, epoch_ns, numer, denom }
}

/// The fields of one source's description this module uses; none when one is missing.
fn describe(api: &Api, dict: CFTypeRef) -> Option<Source> {
    if dict.is_null() {
        return None;
    }
    let value = |key: CFTypeRef| {
        // SAFETY: `dict` is the CFDictionary the framework passed to the description block, alive
        // for the call; a missing key reads as null.
        let v = unsafe { CFDictionaryGetValue(dict, key) };
        (!v.is_null()).then_some(v)
    };
    let number = |key: CFTypeRef| -> Option<i64> {
        let v = value(key)?;
        // SAFETY: `v` is a live CF object of the dictionary.
        if unsafe { CFGetTypeID(v) != CFNumberGetTypeID() } {
            return None;
        }
        let mut out: i64 = 0;
        // SAFETY: `v` is a CFNumber and `out` is the SInt64 the kind asks for.
        let exact = unsafe { CFNumberGetValue(v, CF_NUMBER_SINT64, (&raw mut out).cast()) };
        (exact != 0).then_some(out)
    };
    let data = |key: CFTypeRef| -> Option<Vec<u8>> {
        let v = value(key)?;
        // SAFETY: `v` is a live CF object of the dictionary.
        if unsafe { CFGetTypeID(v) != CFDataGetTypeID() } {
            return None;
        }
        // SAFETY: `v` is a CFData; its bytes are valid for its length while the dictionary lives.
        let bytes = unsafe { std::slice::from_raw_parts(CFDataGetBytePtr(v), usize::try_from(CFDataGetLength(v)).ok()?) };
        Some(bytes.to_vec())
    };
    Some(Source {
        pid: i32::try_from(number(api.key_pid)?).ok()?,
        local: data(api.key_local)?,
        remote: data(api.key_remote)?,
        start: u64::try_from(number(api.key_start)?).ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This process's own TCP connection is described, with an open time between the moments
    /// before and after it connected.
    #[test]
    fn a_connection_this_process_opens_is_described_with_its_open_time() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
        let before = clock();
        let stream = std::net::TcpStream::connect(listener.local_addr().expect("addr")).expect("connect");
        let after = clock();
        let local = stream.local_addr().expect("local");
        let (sources, now) = tcp_sources(&[std::process::id() as i32], Duration::from_secs(5)).expect("sources");
        let port = |b: &[u8]| Some(u16::from_be_bytes([*b.get(2)?, *b.get(3)?]));
        let mine = sources.iter().find(|s| port(&s.local) == Some(local.port()) && s.local.get(1) == Some(&2)).expect("our flow");
        assert!(before.ticks <= mine.start && mine.start <= after.ticks, "{before:?} {mine:?} {after:?}");
        assert!(now.ticks >= after.ticks && now.numer > 0 && now.denom > 0);
    }
}
