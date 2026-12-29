//! Libraries made by hand, loaded through `Runtime.nativeLoad`'s stand-in with a Java environment that has just what
//! the loader asks of one. Class loaders are the numbers 0x1000 and 0x2000, and a string is its own characters.

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use super::guard;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use super::made::*;
use crate::jni::{Env, FUNCTIONS, Method, Object, Vm};
use crate::loads::{Java_simee_host_Natives_loader, native_load};

#[derive(Default)]
struct Java {
    registered: Vec<(String, usize)>,
    pending: bool,
    /// What `Class.forName` was asked for, and of which class loader.
    asked: Option<(String, usize)>,
    /// What ART's own FindClass was asked for.
    arts: Vec<String>,
    thrown: String,
    /// The methods GetMethodID was asked for, which starts their class.
    started: Vec<String>,
}

static JAVA: Mutex<Option<Java>> = Mutex::new(None);
/// The method every name is found as: an ArtMethod's class and access flags.
static METHOD: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// `Natives.declared`, which is found as itself.
static DECLARED: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// `Natives.exported`, which answers none: no class has a native by the name of a library's symbol.
static EXPORTED: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// `Natives.looper`, which answers none: no thread has a Java Looper here.
static LOOPER: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

fn java<T>(f: impl FnOnce(&mut Java) -> T) -> T {
    f(JAVA.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_default())
}

fn text(s: *const c_char) -> String {
    // SAFETY: the loader gives JNI strings, and each stays while it is asked with.
    unsafe { CStr::from_ptr(s) }.to_str().unwrap().to_owned()
}

fn at(n: usize) -> Object {
    std::ptr::without_provenance_mut(n)
}

extern "C" fn find(_: Env, name: *const c_char) -> Object {
    let name = text(name);
    java(|j| {
        if !name.starts_with("java/") {
            j.arts.push(name)
        }
    });
    at(0x79)
}
extern "C" fn throw(_: Env, _: Object, s: *const c_char) -> i32 {
    java(|j| (j.pending, j.thrown) = (true, text(s)));
    0
}
extern "C" fn clear(_: Env) {
    java(|j| j.pending = false);
}
extern "C" fn same_object(_: Env, o: Object) -> Object {
    o
}
extern "C" fn drop_object(_: Env, _: Object) {}
extern "C" fn is_same(_: Env, a: Object, b: Object) -> u8 {
    u8::from(a == b)
}
extern "C" fn method(_: Env, _: Object, name: *const c_char, _: *const c_char) -> *const AtomicU32 {
    let name = text(name);
    if name == "declared" {
        return DECLARED.as_ptr();
    }
    if name == "exported" {
        return EXPORTED.as_ptr();
    }
    if name == "looper" {
        return LOOPER.as_ptr();
    }
    java(|j| j.started.push(name));
    METHOD.as_ptr()
}
extern "C" fn for_name(_: Env, _: Object, method: *const c_void, arguments: *const i64) -> Object {
    if method == EXPORTED.as_ptr().cast() || method == LOOPER.as_ptr().cast() {
        return at(0);
    }
    if method == DECLARED.as_ptr().cast() {
        // SAFETY: its two arguments, the second a string of `string`.
        let wanted = unsafe { text(*arguments.add(1) as *const c_char) };
        let ids: Vec<String> = wanted.lines().map(|_| METHOD.as_ptr().addr().to_string()).collect();
        return if wanted.contains("nowhere") { at(0) } else { CString::new(ids.join(" ")).unwrap().into_raw().cast() };
    }
    // SAFETY: Class.forName's three arguments, the first a string of `string`.
    let (name, loader) = unsafe { (text(*arguments as *const c_char), *arguments.add(2) as usize) };
    java(|j| {
        j.pending = name == "not.There";
        j.asked = Some((name, loader));
        if j.pending { at(0) } else { at(0x78) }
    })
}
extern "C" fn string(_: Env, s: *const c_char) -> Object {
    assert!(!java(|j| j.pending), "NewStringUTF with an exception pending");
    CString::new(text(s)).unwrap().into_raw().cast()
}
extern "C" fn chars(_: Env, s: Object, _: *mut u8) -> *const c_char {
    s.cast()
}
extern "C" fn release(_: Env, _: Object, _: *const c_char) {}
extern "C" fn register(_: Env, _: Object, methods: *const Method, n: i32) -> i32 {
    // SAFETY: that many methods, as JNI asks.
    let methods = unsafe { std::slice::from_raw_parts(methods, n as usize) };
    java(|j| j.registered.extend(methods.iter().map(|m| (text(m.name), m.function as usize))));
    0
}
extern "C" fn get_vm(_: Env, out: *mut *const c_void) -> i32 {
    // SAFETY: a place for one, as JNI asks.
    unsafe { out.write(std::ptr::from_ref(vm()).cast()) };
    0
}
extern "C" fn pending(_: Env) -> u8 {
    u8::from(java(|j| j.pending))
}
extern "C" fn vm_env(_: *const c_void, out: *mut Env, _: i32) -> i32 {
    // SAFETY: a place for one, as JNI asks.
    unsafe { out.write(env()) };
    0
}
extern "C" fn arts_load(_: Env, _: Object, _: Object, _: Object, _: Object) -> Object {
    at(0xa87)
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn java_opens_what_a_mac_has_none_of() {
    use crate::bionic::proc::Java_simee_host_Natives_proc as proc;
    let of = |path: &CStr| proc(env(), at(0), path.as_ptr().cast_mut().cast());
    assert_eq!((of(c"/proc/1/maps"), of(c"/etc/hosts")), (-1, -1));
    let file = of(c"/proc/self/smaps");
    // SAFETY: a file of this test's own, open.
    let file = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(file) };
    assert!(std::io::read_to_string(file).unwrap().contains("KernelPageSize:"));
}

/// What the last `Call<Type>MethodA` was given: its function's number, the object, the class and the values.
type Call = (usize, usize, usize, Vec<u64>);
pub static CALLED: Mutex<Option<Call>> = Mutex::new(None);
/// How many values the functions below take note of.
pub const VALUES: usize = 14;

fn called(n: usize, object: Object, class: Object, values: *const u64) {
    // SAFETY: the tests' calls have this many.
    let values = unsafe { std::slice::from_raw_parts(values, VALUES) }.to_vec();
    *CALLED.lock().unwrap_or_else(PoisonError::into_inner) = Some((n, object as usize, class as usize, values));
}
extern "C" fn new_object(_: Env, class: Object, _: *const c_void, values: *const u64) -> Object {
    called(30, at(0), class, values);
    at(0x30)
}
extern "C" fn call_int(_: Env, object: Object, _: *const c_void, values: *const u64) -> i32 {
    called(51, object, at(0), values);
    -51
}
extern "C" fn call_as_float(_: Env, object: Object, class: Object, _: *const c_void, values: *const u64) -> f32 {
    called(87, object, class, values);
    0.5
}
extern "C" fn call_static_double(_: Env, class: Object, _: *const c_void, values: *const u64) -> f64 {
    called(140, at(0), class, values);
    -0.25
}
extern "C" fn set_static_byte(_: Env, _: Object, _: *const c_void, value: i32) {
    called(156, at(value as usize), at(0), [0; VALUES].as_ptr());
}
extern "C" fn unexpected() -> ! {
    panic!("a JNI function the tests don't have")
}

/// A pointer to a table: what an environment and a JavaVM both are.
struct Table(&'static [usize]);
impl Table {
    fn make(cell: &'static OnceLock<(&'static [usize], usize)>, size: usize, entries: &[(usize, usize)]) -> &'static usize {
        &cell
            .get_or_init(|| {
                let mut table = vec![unexpected as *const () as usize; size];
                entries.iter().for_each(|&(n, f)| table[n] = f);
                let table = Table(table.leak());
                (table.0, table.0.as_ptr() as usize)
            })
            .1
    }
}

fn vm() -> &'static usize {
    static VM: OnceLock<(&[usize], usize)> = OnceLock::new();
    Table::make(&VM, 8, &[(6, vm_env as *const () as usize)])
}

pub fn env() -> Env {
    static ENV: OnceLock<(&[usize], usize)> = OnceLock::new();
    let entries = [
        (6, find as *const ()),
        (14, throw as *const ()),
        (17, clear as *const ()),
        (21, same_object as *const ()),
        (23, drop_object as *const ()),
        (24, is_same as *const ()),
        (30, new_object as *const ()),
        (33, method as *const ()),
        (51, call_int as *const ()),
        (87, call_as_float as *const ()),
        (140, call_static_double as *const ()),
        (156, set_static_byte as *const ()),
        (113, method as *const ()),
        (116, for_name as *const ()),
        (167, string as *const ()),
        (169, chars as *const ()),
        (170, release as *const ()),
        (215, register as *const ()),
        (219, get_vm as *const ()),
        (228, pending as *const ()),
    ];
    Env::new(std::ptr::from_ref(Table::make(&ENV, FUNCTIONS, &entries.map(|(n, f)| (n, f as usize)))).cast())
}

/// The entry of the method that was registered by this name.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn registered(name: &str) -> usize {
    java(|j| j.registered.iter().find(|r| r.0 == name).unwrap_or_else(|| panic!("{name} was not registered")).1)
}

/// What the last exception that a library threw said, and whether one is pending.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn thrown() -> (bool, String) {
    java(|j| (j.pending, j.thrown.clone()))
}

/// The entry of the first method that was registered.
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code, reason = "the Mac's tests"))]
pub fn first_registered() -> usize {
    java(|j| j.registered[0].1)
}

/// One test at a time has the Java of this process, and the next block of thread-local variables.
pub static ONE: Mutex<()> = Mutex::new(());

/// A file for a library, one test at a time: they share the Java of this process.
pub struct Case {
    path: PathBuf,
    _one: MutexGuard<'static, ()>,
}

impl Case {
    pub fn new() -> Case {
        static FILES: AtomicUsize = AtomicUsize::new(0);
        let one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        METHOD[1].store(0x108, Ordering::Relaxed);
        // What the last test left pending would fail the loader's own registering.
        java(|j| *j = Java::default());
        assert_eq!(Java_simee_host_Natives_loader(env(), at(0), at(0), at(0), arts_load as *const () as i64), 1);
        java(|j| *j = Java::default());
        let n = FILES.fetch_add(1, Ordering::Relaxed);
        Case { path: std::env::temp_dir().join(format!("simee-elfload-{}-{n}.so", std::process::id())), _one: one }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn write(&self, m: &Made) {
        std::fs::write(&self.path, &m.bytes).unwrap();
    }

    /// The file the next load reads, with these bytes.
    #[cfg(target_os = "linux")]
    pub fn file(&self, bytes: &[u8]) -> &std::path::Path {
        std::fs::write(&self.path, bytes).unwrap();
        &self.path
    }

    /// What `Runtime.nativeLoad` answers: `None` when the library is loaded.
    #[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
    fn load(&self, class_loader: usize) -> Option<String> {
        load(&self.path, class_loader)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    /// Loads a library whose JNI_OnLoad is `f`.
    pub fn on_load(&self, f: extern "C" fn(&Vm, *const c_void) -> i32) -> Option<String> {
        self.write(&with_on_load(f));
        self.load(0x1000)
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn load(path: &std::path::Path, class_loader: usize) -> Option<String> {
    let path = CString::new(path.to_str().unwrap()).unwrap();
    // SAFETY: the arguments of nativeLoad, as this Java has them.
    let said = unsafe { native_load(env(), at(0), path.as_ptr().cast_mut().cast(), at(class_loader), at(0)) };
    (!said.is_null()).then(|| if said == at(0xa87) { "ART's".into() } else { text(said.cast()) })
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn with_on_load(f: extern "C" fn(&Vm, *const c_void) -> i32) -> Made {
    let mut m = Made::new();
    m.code(&[0x5800_0050, 0xd61f_0200]); // ldr x16, .+8; br x16
    m.put(CODE + 8, f as *const () as u64);
    m
}

/// The environment a library gets from its JavaVM, and its table.
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code, reason = "the Mac's tests"))]
pub fn guest(vm: &Vm) -> (*const usize, &'static [usize]) {
    let mut g: *const usize = std::ptr::null();
    // SAFETY: a library's JavaVM and environment start with their tables, of 8 and `FUNCTIONS` functions, and GetEnv is
    // the VM's sixth.
    unsafe {
        let table = *std::ptr::from_ref(vm).cast::<*const usize>();
        let get = std::mem::transmute::<usize, extern "C" fn(&Vm, *mut *const usize, i32) -> i32>(*table.add(6));
        assert_eq!(get(vm, &mut g, 0x1_0006), 0);
        (g, std::slice::from_raw_parts(*g.cast::<*const usize>(), FUNCTIONS))
    }
}

#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code, reason = "the Mac's tests"))]
fn find_from(g: *const usize, name: &CStr) -> usize {
    // SAFETY: `g` is a library's environment, and FindClass is its function 6.
    unsafe {
        let table = *g.cast::<*const usize>();
        std::mem::transmute::<usize, extern "C" fn(*const usize, *const c_char) -> usize>(*table.add(6))(g, name.as_ptr())
    }
}

#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code, reason = "the Mac's tests"))]
pub fn register_from(vm: &Vm, methods: &[Method]) -> i32 {
    let (g, table) = guest(vm);
    // SAFETY: RegisterNatives, of these methods.
    let f = unsafe { std::mem::transmute::<usize, extern "C" fn(*const usize, Object, *const Method, i32) -> i32>(table[215]) };
    f(g, at(0), methods.as_ptr(), methods.len() as i32)
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn a_library_is_loaded_once() {
    let c = Case::new();
    c.write(&Made::new());
    let before = guard::AREAS.get();
    // JNI 1.1, which its JNI_OnLoad answers, is not a version ART takes.
    assert!(c.load(0x1000).unwrap().contains("JNI_OnLoad failed"));
    drop(c);
    let c = Case::new();
    extern "C" fn good(_: &Vm, _: *const c_void) -> i32 {
        0x1_0006
    }
    assert_eq!(c.on_load(good), None);
    let once = guard::AREAS.get();
    assert!(once > before);
    assert_eq!((c.load(0x1000), guard::AREAS.get()), (None, once));
    assert!(c.load(0x2000).unwrap().contains("another class loader"));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn what_is_no_elf_file_is_arts() {
    let c = Case::new();
    assert_eq!(c.load(0x1000).as_deref(), Some("ART's"), "no file");
    std::fs::write(&c.path, b"\xcf\xfa\xed\xfe").unwrap();
    assert_eq!(c.load(0x1000).as_deref(), Some("ART's"), "a Mach-O one");
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn while_it_loads_a_library_finds_classes_with_its_class_loader() {
    extern "C" fn finds(vm: &Vm, _: *const c_void) -> i32 {
        let g = guest(vm).0;
        let long = CString::new([b'a'; 700]).unwrap();
        for (name, asked) in [(c"a/B", "a.B"), (c"[Ljava/lang/String;", "[Ljava.lang.String;"), (&long, long.to_str().unwrap())] {
            assert_eq!(find_from(g, name), 0x78);
            assert_eq!(java(|j| j.asked.take()), Some((asked.to_owned(), 0x1000)));
        }
        assert_eq!(find_from(g, c"not/There"), 0);
        assert_eq!(java(|j| (std::mem::take(&mut j.pending), j.thrown.clone())), (true, "not/There".into()));
        0x1_0006
    }
    assert_eq!(Case::new().on_load(finds), None);
    assert_eq!(java(|j| j.arts.len()), 0);
}

/// ART knows which Java method called a native one, and so which class loader is asked.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn a_native_method_finds_classes_as_art_does() {
    extern "C" fn native(g: *const usize, class: usize) -> i64 {
        (find_from(g, c"a/B") + class) as i64
    }
    extern "C" fn registers(vm: &Vm, _: *const c_void) -> i32 {
        let m = Method { name: c"find".as_ptr(), signature: c"()J".as_ptr(), function: native as *const c_void };
        assert_eq!((register_from(vm, &[]), register_from(vm, &[m])), (0, 0));
        0x1_0006
    }
    assert_eq!(Case::new().on_load(registers), None);
    let (name, entry) = java(|j| j.registered[0].clone());
    assert_ne!((name.as_str(), entry), ("find", native as *const () as usize));
    // SAFETY: the entry of `native`, which ART would call with its own environment.
    let answer = unsafe { std::mem::transmute::<usize, extern "C" fn(Env, usize) -> i64>(entry)(env(), 7) };
    assert_eq!((answer, java(|j| (j.asked.clone(), j.arts.clone()))), (0x80, (None, vec!["a/B".to_owned()])));
}

/// A class that calls its own natives as it starts has to have them by then.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn natives_are_registered_before_their_class_starts() {
    extern "C" fn native() {}
    extern "C" fn registers(vm: &Vm, _: *const c_void) -> i32 {
        let named = |name: &'static CStr| Method { name: name.as_ptr(), signature: c"()V".as_ptr(), function: native as *const c_void };
        java(|j| j.started.clear());
        assert_eq!(register_from(vm, &[named(c"one"), named(c"two")]), 0);
        assert_eq!(java(|j| (j.started.clone(), j.registered.len())), (vec![], 2));
        // One that isn't there is asked of ART, whose exception it is, and none is registered.
        assert_eq!(register_from(vm, &[named(c"nowhere")]), -1);
        assert_eq!(java(|j| (j.started.clone(), j.registered.len())), (vec!["nowhere".to_owned()], 2));
        0x1_0006
    }
    assert_eq!(Case::new().on_load(registers), None);
}

/// Nothing may come before a critical native: its first argument is the method's own.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn a_critical_native_is_called_directly() {
    extern "C" fn native(n: i64) -> i64 {
        n
    }
    extern "C" fn registers(vm: &Vm, _: *const c_void) -> i32 {
        for flags in [0x108, 0x20_0108, 0x10_0108] {
            METHOD[1].store(flags, Ordering::Relaxed);
            let m = Method { name: c"same".as_ptr(), signature: c"(J)J".as_ptr(), function: native as *const c_void };
            assert_eq!(register_from(vm, &[m]), 0);
        }
        0x1_0006
    }
    assert_eq!(Case::new().on_load(registers), None);
    let direct: Vec<bool> = java(|j| j.registered.iter().map(|r| r.1 == native as *const () as usize).collect());
    assert_eq!(direct, [false, false, true]);
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn what_on_load_throws_goes_on() {
    extern "C" fn throws(_: &Vm, _: *const c_void) -> i32 {
        java(|j| j.pending = true);
        -1
    }
    assert_eq!(Case::new().on_load(throws), None);
    assert!(java(|j| j.pending));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn eight_threads_load_it_once() {
    static STARTS: AtomicUsize = AtomicUsize::new(0);
    extern "C" fn slow(_: &Vm, _: *const c_void) -> i32 {
        STARTS.fetch_add(1, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(20));
        0x1_0006
    }
    let c = Case::new();
    c.write(&with_on_load(slow));
    std::thread::scope(|s| {
        let all: Vec<_> = (0..8).map(|_| s.spawn(|| load(&c.path, 0x1000))).collect();
        assert!(all.into_iter().all(|t| t.join().unwrap().is_none()));
    });
    assert_eq!(STARTS.load(Ordering::Relaxed), 1);
}
