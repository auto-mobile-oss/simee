//! `Runtime.nativeLoad`, which `System.loadLibrary` ends in: this loader's for an ELF file, ART's own for the rest.
//! Which libraries there are, who waits for whom and what a second request gets is `emu-libset`'s to say: here its
//! answers are carried out, under one lock that is never held while a library's code runs.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, OsStr, c_char, c_void};
use std::io::Read as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use emu_libset::{Answer, Asked, Facts, Failed, FileId, LibId, Libraries, LoaderId, OnLoad, Placed, Step, ThreadId, Why};

use crate::exports::Exports;
use crate::jni::{self, Env, Loaded, Method, Object, Vm};
use crate::library::{self, File, Library, Source};
use crate::memory::Entry;
use crate::{bionic, calls, sys, thread};

/// Android's own libraries, which this loader stands in for.
const SYSTEM: [&str; 19] = [
    "libc.so",
    "libm.so",
    "libdl.so",
    "libstdc++.so",
    "liblog.so",
    "libandroid.so",
    "libz.so",
    "libjnigraphics.so",
    "libEGL.so",
    "libGLESv1_CM.so",
    "libGLESv2.so",
    "libGLESv3.so",
    "libvulkan.so",
    "libOpenSLES.so",
    "libaaudio.so",
    "libmediandk.so",
    "libcamera2ndk.so",
    "libnativewindow.so",
    "libsync.so",
];

struct Loads {
    libraries: Libraries,
    /// Android's own, by name.
    system: BTreeMap<&'static str, LibId>,
    loaded: BTreeMap<LibId, &'static Loaded>,
    /// A global reference to each class loader, by its `LoaderId`.
    class_loaders: Vec<ClassLoader>,
}

#[derive(Clone, Copy)]
struct ClassLoader(Object);
// SAFETY: a global reference is good in every thread.
unsafe impl Send for ClassLoader {}

static LOADS: Mutex<Option<Loads>> = Mutex::new(None);
/// Something ended that another thread may wait for.
static CHANGED: Condvar = Condvar::new();
/// What nativeLoad was.
static ART: AtomicUsize = AtomicUsize::new(0);

type NativeLoad = unsafe extern "C" fn(Env, Object, Object, Object, Object) -> Object;

type Held = MutexGuard<'static, Option<Loads>>;

fn lock() -> Held {
    LOADS.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Default for Loads {
    fn default() -> Loads {
        let (mut libraries, mut system) = (Libraries::new(), BTreeMap::new());
        for name in SYSTEM {
            system.insert(name, libraries.provide(name));
        }
        Loads { libraries, system, loaded: BTreeMap::new(), class_loaders: Vec::new() }
    }
}

impl Loads {
    /// Where these libraries' names are looked for.
    fn sources(&self, of: impl IntoIterator<Item = LibId>, new: &BTreeMap<LibId, Arc<Exports>>) -> Vec<Source> {
        let of = of.into_iter();
        of.filter_map(|id| {
            if self.libraries.linker().loader(id).is_none() {
                return Some(Source::System);
            }
            let exports = new.get(&id).or_else(|| self.loaded.get(&id).map(|l| &l.library.exports));
            exports.cloned().map(Source::Library)
        })
        .collect()
    }

    /// A library and what it needs, nearest first.
    fn group(&self, lib: LibId) -> Vec<&'static Loaded> {
        self.libraries.linker().handle_scope(lib).iter().filter_map(|l| self.loaded.get(l).copied()).collect()
    }

    fn class_loader(&mut self, e: Env, object: Object) -> LoaderId {
        let at = self.class_loaders.iter().position(|l| e.same(l.0, object)).unwrap_or_else(|| {
            self.class_loaders.push(ClassLoader(e.global(object)));
            self.class_loaders.len() - 1
        });
        LoaderId(at as u32)
    }
}

/// Runs `f` on what is loaded.
fn with<T>(f: impl FnOnce(&mut Loads) -> T) -> T {
    f(lock().get_or_insert_default())
}

fn me() -> ThreadId {
    // SAFETY: takes nothing and can't fail.
    ThreadId(unsafe { sys::pthread_self() } as u64)
}

/// The class loader of the library whose `JNI_OnLoad` this thread runs, if it runs one.
pub fn loading() -> Option<Object> {
    with(|l| {
        let LoaderId(n) = l.libraries.class_loader(me(), Asked::WhileLoading)?;
        l.class_loaders.get(n as usize).map(|c| c.0)
    })
}

/// Takes `Runtime.nativeLoad` over; `original` is ART's function for it.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_loader(e: Env, class: Object, runtime: Object, system: Object, original: i64) -> u8 {
    ART.store(original as usize, Ordering::Release);
    // It is called on the main thread, before anything of the app's runs.
    crate::said::keep();
    crate::bionic::threads::this_is_main();
    calls::ready(e, class);
    if !thread::ready() || !jni::ready(e) {
        return 0;
    }
    let method = Method {
        name: c"nativeLoad".as_ptr(),
        signature: c"(Ljava/lang/String;Ljava/lang/ClassLoader;Ljava/lang/Class;)Ljava/lang/String;".as_ptr(),
        function: native_load as *const c_void,
    };
    let named = Method {
        name: c"mapLibraryName".as_ptr(),
        signature: c"(Ljava/lang/String;)Ljava/lang/String;".as_ptr(),
        function: map_library_name as *const c_void,
    };
    u8::from(e.register(runtime, &[method]) == 0 && e.register(system, &[named]) == 0 && !e.thrown())
}

/// `System.mapLibraryName` as on Android: an app looks for its libraries' files by the answer.
extern "C" fn map_library_name(e: Env, _class: Object, name: Object) -> Object {
    // A null name leaves its exception to the caller.
    let Some(name) = e.text(name) else { return std::ptr::null_mut() };
    let file = [b"lib", name.to_bytes(), b".so"].concat();
    e.string(&CString::new(file).unwrap_or_default())
}

/// The framework's own library of that name, which it has no path for, as this host has it.
fn hosts(e: Env, path: &CStr) -> Option<Object> {
    let name = path.to_bytes().strip_suffix(b".so").filter(|n| !n.contains(&b'/'))?;
    // A Mac's libraries end in `.dylib`; on Linux they keep their `.so`.
    let suffix: &[u8] = if cfg!(target_os = "macos") { b".dylib" } else { b".so" };
    Some(e.string(&CString::new([name, suffix].concat()).ok()?))
}

/// Answers null, or a string that says what went wrong.
pub unsafe extern "C" fn native_load(e: Env, class: Object, file: Object, class_loader: Object, caller: Object) -> Object {
    let Some(path) = e.text(file) else { return std::ptr::null_mut() };
    let mut magic = [0; 4];
    let read = std::fs::File::open(OsStr::from_bytes(path.to_bytes())).and_then(|mut f| f.read_exact(&mut magic));
    if read.is_err() || magic != *b"\x7fELF" {
        let framework = hosts(e, &path);
        let file = framework.unwrap_or(file);
        // SAFETY: the address `Java_simee_host_Natives_loader` was given, of ART's own function for this method, with
        // the arguments ART made for it.
        let failed = unsafe { std::mem::transmute::<usize, NativeLoad>(ART.load(Ordering::Acquire))(e, class, file, class_loader, caller) };
        // One of the framework's that this host lacks: its natives are among those that stand-ins answer, which are listed.
        if framework.is_some() && !failed.is_null() && !e.thrown() {
            say!("the framework's {} isn't on this host: stand-ins answer for it", path.to_string_lossy());
            return std::ptr::null_mut();
        }
        return failed;
    }
    let Err(why) = load(e, &path, class_loader) else { return std::ptr::null_mut() };
    say!("{}: not loaded: {why}", path.to_string_lossy());
    // What JNI_OnLoad threw goes on to the caller of System.loadLibrary.
    if e.thrown() {
        return std::ptr::null_mut();
    }
    e.string(&CString::new(why.replace('\0', "")).unwrap_or_default())
}

fn load(e: Env, path: &CStr, class_loader: Object) -> Result<(), String> {
    let text = path.to_str().map_err(|_| "its path isn't UTF-8")?;
    let me = me();
    let mut held = lock();
    let loader = held.get_or_insert_default().class_loader(e, class_loader);
    let first = loop {
        let l = held.get_or_insert_default();
        let answer = match l.libraries.request(me, text, loader) {
            Answer::Open => match l.libraries.open(me, text, loader) {
                Ok(step) => break step,
                Err(Failed { why: Why::Busy(answer), .. }) => answer,
                Err(failed) => return Err(said(&failed.why)),
            },
            answer => answer,
        };
        match done(answer) {
            Some(end) => return end,
            None => held = CHANGED.wait(held).unwrap_or_else(PoisonError::into_inner),
        }
    };
    drop(held);
    let opened = open(me, first, directory(text));
    CHANGED.notify_all();
    let lib = opened?;
    let group = match with(|l| match l.libraries.opened(me, text, loader, lib) {
        OnLoad::Run => Ok(l.group(lib)),
        OnLoad::Not(answer) => Err(answer),
    }) {
        Ok(group) => group,
        // The same path was loaded meanwhile, by one of its own initializers.
        Err(answer) => return done(answer).unwrap_or(Ok(())),
    };
    // ART asks `dlsym` for the functions of native methods and for JNI_OnLoad: it finds the nearest library's.
    for l in group.iter().rev() {
        jni::register_named(e, l, class_loader);
    }
    let library = group.into_iter().find(|l| l.library.on_load.is_some());
    let version = library.and_then(|l| l.library.on_load.map(|f| on_load(f, l.vm())));
    let end = with(|l| l.libraries.finished(me, text, version));
    CHANGED.notify_all();
    end.map_err(|_| format!("JNI_OnLoad failed: it answered {}", version.unwrap_or_default()))?;
    say!("{text}: loaded, JNI version {:#x}", version.unwrap_or(0x1_0006));
    Ok(())
}

/// What an answer comes to, or `None` for waiting.
fn done(answer: Answer) -> Option<Result<(), String>> {
    Some(match answer {
        Answer::Wait(_) => return None,
        Answer::Loaded => Ok(()),
        Answer::Deadlock(_) => Err("it waits for a thread that waits for this one".into()),
        Answer::OtherLoader(_) => Err("another class loader already loaded it".into()),
        Answer::FailedBefore => Err("its JNI_OnLoad failed before".into()),
        Answer::Open => Err("it was to be opened twice".into()),
    })
}

fn said(why: &Why) -> String {
    match why {
        Why::NotFound { name, needed_by: Some(by) } => format!("library \"{name}\" not found: needed by {by}"),
        Why::NotFound { name, needed_by: None } => format!("library \"{name}\" not found"),
        other => format!("{other:?}"),
    }
}

/// The directory of a path, without its last `/`.
fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or(".", |p| p.0)
}

/// Opens a library with all it needs, step by step. What it needs lies in `beside`: an app's libraries are all in one
/// directory. Nothing is left of an opening that fails.
fn open(me: ThreadId, first: Step, beside: &str) -> Result<LibId, String> {
    let failed = |why: Option<String>| move |f: Failed| why.unwrap_or_else(|| said(&f.why));
    let mut step = first;
    let mut files: Vec<(FileId, File)> = Vec::new();
    while let Step::Read { name, needed_by } = &step {
        let path = if name.contains('/') { name.clone() } else { format!("{beside}/{name}") };
        let (facts, why) = match read(&path, &mut files) {
            Ok(facts) => (facts, None),
            Err(e) if needed_by.is_some() => (None, Some(format!("{name}: {e}"))),
            Err(e) => (None, Some(e)),
        };
        step = with(|l| l.libraries.read(me, facts)).map_err(failed(why))?;
    }
    // The next free block stays that: whoever opens has the linker to itself until initializers run.
    let mut block = thread::free_block();
    let (mut parts, mut exports) = (BTreeMap::new(), BTreeMap::new());
    while let Step::Map(id) = step {
        let of = with(|l| l.libraries.linker().facts(id).map(|f| f.file));
        let file = files.iter().find(|f| Some(f.0) == of).ok_or("it wasn't read")?;
        let (placed, why) = match file.1.map(block) {
            Ok(part) => {
                block += usize::from(part.exports.block.is_some());
                let segments = part.segments.clone();
                exports.insert(id, part.exports.clone());
                parts.insert(id, part);
                (Some(Placed { segments }), None)
            }
            Err(e) => (None, Some(e)),
        };
        step = with(|l| l.libraries.mapped(me, placed)).map_err(failed(why))?;
    }
    let mut ready: Vec<(LibId, Library)> = Vec::new();
    while let Step::Link(id) = step {
        let scope = with(|l| l.sources(l.libraries.linker().scope(id), &exports));
        let why = match parts.remove(&id).ok_or_else(|| "it wasn't mapped".to_owned()).and_then(|p| p.link(&scope)) {
            Ok(library) => {
                tell(&library);
                ready.push((id, library));
                None
            }
            Err(e) => Some(e),
        };
        step = with(|l| {
            let next = l.libraries.linked(me, why.is_none())?;
            // The last of them: from here on other threads can find them all, and their code can run.
            if !matches!(next, Step::Link(_)) {
                for (id, mut library) in ready.drain(..) {
                    if let Some((v, b)) = library.variables.take().zip(library.exports.block) {
                        thread::publish(b.slot, v);
                    }
                    l.loaded.insert(id, Loaded::new(library));
                }
            }
            Ok(next)
        })
        .map_err(failed(why))?;
    }
    while let Step::Init(id) = step {
        let library = with(|l| l.loaded.get(&id).copied());
        for &f in library.iter().flat_map(|l| &l.library.init) {
            initialize(f);
        }
        step = with(|l| l.libraries.initialized(me)).map_err(failed(None))?;
    }
    if let Step::Open(id) = step { Ok(id) } else { Err("it was opened out of step".into()) }
}

/// What `emu-libset` wants to know of a file; `files` keeps it, unless it is there, or loaded, already. `None` when
/// there is no such file.
fn read(path: &str, files: &mut Vec<(FileId, File)>) -> Result<Option<Facts>, String> {
    let m = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("can't open it: {e}")),
    };
    let id = FileId { dev: m.dev(), ino: m.ino(), offset: 0 };
    let mut facts = Facts { file: id, soname: None, needed: Vec::new(), global: false, symbolic: false };
    if files.iter().any(|f| f.0 == id) || with(|l| l.loaded.keys().any(|&k| l.libraries.linker().facts(k).is_some_and(|f| f.file == id))) {
        return Ok(Some(facts));
    }
    // Read, not mapped: another process may change the file while it is looked at.
    let bytes = std::fs::read(path).map_err(|e| format!("can't open it: {e}"))?;
    // Android too names a library by its real path, to whoever asks `dladdr` or `dl_iterate_phdr`.
    let real = std::fs::canonicalize(path).map_err(|e| format!("can't open it: {e}"))?;
    let file = File::read(&CString::new(real.as_os_str().as_bytes()).unwrap_or_default(), bytes)?;
    (facts.soname, facts.needed, facts.global, facts.symbolic) = (file.soname.clone(), file.needed.clone(), file.global, file.symbolic);
    files.push((id, file));
    Ok(Some(facts))
}

fn tell(l: &Library) {
    let name = l.name.to_string_lossy();
    say!(
        "{name}: {} libraries needed, {} relocations, {} imports answered, {} missing, {} reads of the thread pointer moved",
        l.needed,
        l.relocations,
        l.bound,
        l.missing().count(),
        l.reads
    );
    for m in l.missing() {
        say!("{name}: missing {}", m.to_string_lossy());
    }
}

/// `dlopen` from code at `from`. A name without a `/` is looked for beside the library that asks.
pub fn dlopen(name: &str, only_loaded: bool, from: u64) -> Result<LibId, String> {
    let me = me();
    let base = name.rsplit('/').next().unwrap_or(name);
    let name = if SYSTEM.contains(&base) { base } else { name };
    let mut held = lock();
    let caller = held.get_or_insert_default();
    let owner = caller.libraries.linker().owner(from);
    let Some(loader) = owner.and_then(|o| caller.libraries.linker().loader(o)) else {
        // One of Android's own asks, or an app in its name (`__loader_dlopen`): it sees Android's own.
        return caller.system.get(base).copied().ok_or_else(|| format!("library \"{name}\" not found: no library of an app asks for it"));
    };
    let beside = owner.and_then(|o| caller.loaded.get(&o)).map_or_else(String::new, |l| l.library.path.to_string_lossy().into_owned());
    open_in(me, held, name, only_loaded, loader, directory(&beside))
}

/// Opens the library of a NativeActivity, for its app's class loader.
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code, reason = "the Mac's NativeActivity opens its library"))]
pub fn open_for(e: Env, path: &str, class_loader: Object) -> Result<LibId, String> {
    let mut held = lock();
    let loader = held.get_or_insert_default().class_loader(e, class_loader);
    open_in(me(), held, path, false, loader, directory(path))
}

fn open_in(me: ThreadId, mut held: Held, name: &str, only_loaded: bool, loader: LoaderId, beside: &str) -> Result<LibId, String> {
    let first = loop {
        let l = held.get_or_insert_default();
        if only_loaded {
            let file = std::fs::metadata(name).ok().map(|m| FileId { dev: m.dev(), ino: m.ino(), offset: 0 });
            return l.libraries.linker().loaded(name, file, loader).ok_or_else(|| "it isn't loaded".into());
        }
        let answer = match l.libraries.open(me, name, loader) {
            Ok(step) => break step,
            Err(Failed { why: Why::Busy(answer), .. }) => answer,
            Err(failed) => return Err(said(&failed.why)),
        };
        if let Some(end) = done(answer) {
            return Err(end.err().unwrap_or_default());
        }
        held = CHANGED.wait(held).unwrap_or_else(PoisonError::into_inner);
    };
    drop(held);
    let opened = open(me, first, beside);
    CHANGED.notify_all();
    opened
}

/// The address of `name` as `dlsym` looks for it: in a library and what it needs, or, for `RTLD_DEFAULT`, in Android's
/// own and then as the library that asks sees it.
pub fn find(lib: Option<LibId>, name: &CStr, from: u64) -> Option<u64> {
    let scope = with(|l| {
        let linker = l.libraries.linker();
        match lib {
            Some(lib) => l.sources(linker.handle_scope(lib), &BTreeMap::new()),
            None => {
                let own = linker.owner(from).map(|o| linker.handle_scope(o)).unwrap_or_default();
                [Source::System].into_iter().chain(l.sources(own, &BTreeMap::new())).collect()
            }
        }
    });
    library::address(&scope, name).or_else(|| bionic::find(name))
}

/// The address of `name` for `RTLD_NEXT`: in what the library that asks needs, not in itself. A library that stands in
/// for a function of Android's finds that one so. (Android begins after it among all that were opened with it, which
/// can only leave out what it needs and find more in what its neighbors do.)
pub fn next(name: &CStr, from: u64) -> Option<u64> {
    let scope = with(|l| {
        let linker = l.libraries.linker();
        let me = linker.owner(from)?;
        Some(l.sources(linker.handle_scope(me).into_iter().filter(|&l| l != me), &BTreeMap::new()))
    });
    library::address(&scope?, name)
}

/// The library that has this address in one of its segments.
pub fn owner(address: u64) -> Option<&'static Loaded> {
    with(|l| l.libraries.linker().owner(address).and_then(|o| l.loaded.get(&o).copied()))
}

/// As `owner`, for a handler of signals: none when a thread is at work here, which may be the very one it interrupted.
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code, reason = "the Mac's handler of signals asks"))]
pub fn owner_if_free(address: u64) -> Option<&'static Loaded> {
    let l = LOADS.try_lock().ok()?;
    let l = l.as_ref()?;
    l.libraries.linker().owner(address).and_then(|o| l.loaded.get(&o).copied())
}

/// Every library, in the order they were loaded, and how many there ever were.
pub fn every() -> (Vec<&'static Loaded>, u64) {
    with(|l| (l.libraries.linker().each().filter_map(|(id, ..)| l.loaded.get(&id).copied()).collect(), l.libraries.linker().adds()))
}

fn initialize(f: Entry) {
    let none: [*const c_char; 1] = [std::ptr::null()];
    // SAFETY: an address in the library's code, which its DT_INIT or DT_INIT_ARRAY calls a function of these arguments.
    unsafe {
        let f = std::mem::transmute::<usize, unsafe extern "C" fn(i32, *const *const c_char, *const *const c_char)>(f.address());
        f(0, none.as_ptr(), none.as_ptr());
    }
}

fn on_load(f: Entry, vm: *const Vm) -> i32 {
    // SAFETY: an address in the library's code, which its symbols call JNI_OnLoad.
    unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*const Vm, *const c_void) -> i32>(f.address())(vm, std::ptr::null()) }
}
