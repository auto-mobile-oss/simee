//! Several libraries, thread-local variables, what a thread leaves, and `dlopen`.

use std::ffi::{CStr, CString, c_int, c_void};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use super::java::{Case, load};
use super::made::*;
use crate::bionic::find;
use crate::jni::Loaded;
use crate::{loads, sys, thread};

/// Where `Made`'s own names end.
const FREE: u64 = 34;
const CLASS_LOADER: usize = 0x1000;

/// Libraries in one directory.
struct Many {
    _one: Case,
    at: PathBuf,
}

impl Many {
    fn new() -> Many {
        let _one = Case::new();
        let at = std::env::temp_dir().join(format!("simee-elfload-many-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&at).unwrap();
        // The loader names a library by the path it was given.
        Many { _one, at: at.canonicalize().unwrap() }
    }

    fn write(&self, name: &str, m: &Made) {
        std::fs::write(self.at.join(name), &m.bytes).unwrap();
    }

    fn load(&self, name: &str) -> Option<String> {
        load(&self.at.join(name), CLASS_LOADER)
    }

    fn find(&self, name: &str) -> &'static Loaded {
        let path = CString::new(self.at.join(name).to_str().unwrap()).unwrap();
        loads::every().0.into_iter().find(|l| l.library.path == path).unwrap()
    }
}

impl Drop for Many {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.at);
    }
}

/// A library that calls itself `soname` and needs these. Its JNI_OnLoad answers 1.6.
fn library(soname: &str, needed: &[&str]) -> Made {
    let mut m = Made::new();
    m.code(&[0x5280_00c0, 0x72a0_0020, 0xd65f_03c0]); // mov w0, #6; movk w0, #1, lsl #16; ret
    let mut at = FREE;
    for (i, name) in [soname].iter().chain(needed).enumerate() {
        m.bytes[(NAMES + at) as usize..][..name.len()].copy_from_slice(name.as_bytes());
        m.add(if i == 0 { 14 } else { 1 }, at);
        at += name.len() as u64 + 1;
    }
    m.tag(10, at);
    m
}

/// With an initializer that jumps to `f`.
fn starts(m: &mut Made, f: extern "C" fn()) {
    let at = CODE + 0x100;
    m.put(at, 0xd61f_0200_5800_0050); // ldr x16, .+8; br x16
    m.put(at + 8, f as *const () as u64);
    m.initializers(INITS, &[at]);
    m.relocation(9, INITS, 1027, at);
}

fn word(l: &Loaded, at: u64) -> u64 {
    // SAFETY: a word of a made library's data.
    unsafe { ((l.library.image.address() + at) as *const u64).read() }
}

#[test]
fn a_library_gets_what_the_next_one_has() {
    static ORDER: Mutex<Vec<char>> = Mutex::new(Vec::new());
    extern "C" fn first() {
        ORDER.lock().unwrap().push('a');
    }
    extern "C" fn second() {
        ORDER.lock().unwrap().push('b');
    }
    let many = Many::new();
    let mut a = library("liba.so", &["libc.so", "libb.so"]);
    // `nowhere`, a function, and `data_sym`, a variable, are libb's.
    a.relocation(0, DATA, 1 << 32 | 1026, 0);
    a.relocation(1, DATA + 8, 3 << 32 | 1025, 8);
    a.relocations(10);
    (2..9).for_each(|n| a.relocation(n, DATA + 64, 1027, 0));
    starts(&mut a, first);
    let mut b = library("libb.so", &["liba.so"]);
    b.symbol(1, 1, 0x12, 1, CODE + 4);
    b.symbol(3, 20, 0x11, 2, DATA + 16);
    b.relocations(10);
    (0..9).for_each(|n| b.relocation(n, DATA + 64, 1027, 0));
    starts(&mut b, second);
    many.write("liba.so", &a);
    many.write("libb.so", &b);
    assert_eq!(many.load("liba.so"), None);
    let (a, b) = (many.find("liba.so"), many.find("libb.so"));
    let base = b.library.image.address();
    assert_eq!((word(a, DATA), word(a, DATA + 8)), (base + CODE + 4, base + DATA + 24));
    assert_eq!((a.library.missing().count(), ORDER.lock().unwrap().clone()), (0, vec!['b', 'a']), "what it needs starts first");
    // By a link it is the same library.
    std::os::unix::fs::symlink(many.at.join("libb.so"), many.at.join("link.so")).unwrap();
    assert_eq!((many.load("link.so"), loads::every().0.len()), (None, 2));
    // It is there already, and doesn't start again.
    assert_eq!((many.load("libb.so"), ORDER.lock().unwrap().len()), (None, 2));
}

#[test]
fn a_load_that_fails_leaves_nothing() {
    let many = Many::new();
    let before = super::guard::AREAS.get();
    many.write("liba.so", &library("liba.so", &["libb.so"]));
    let missing = format!("library \"libb.so\" not found: needed by {}", many.at.join("liba.so").display());
    assert_eq!(many.load("liba.so").unwrap(), missing);
    let mut b = library("libb.so", &[]);
    b.relocation(0, DATA, 1000, 0);
    b.relocations(1);
    many.write("libb.so", &b);
    assert_eq!(many.load("liba.so").unwrap(), "relocation type 1000");
    std::fs::write(many.at.join("libb.so"), b"text").unwrap();
    assert_eq!(many.load("liba.so").unwrap(), "libb.so: not an arm64 library");
    assert_eq!((super::guard::AREAS.get(), loads::every().0.len()), (before, 0));
    many.write("libb.so", &library("libb.so", &["libc.so"]));
    assert_eq!((many.load("liba.so"), loads::every().0.len()), (None, 2));
}

/// Eight bytes with a value and sixteen of zeros, and three ways to say where one is.
fn variables() -> Made {
    let mut m = library("libtls.so", &["libc.so"]);
    let at = m.header(3);
    m.put(52, 56 << 16 | 4 << 32);
    (0..).zip([4 << 32 | 7, DATA + 0x100, DATA + 0x100, 0, 8, 24, 8]).for_each(|(i, v)| m.put(at + 8 * i, v));
    m.put(DATA + 0x100, 0x1234);
    // Its first value is an address, relocated.
    m.relocation(0, DATA + 0x100, 1027, 0x40);
    m.symbol(3, 20, 0x16, 2, 8);
    m.relocation(1, DATA, 1031, 0);
    m.relocation(2, DATA + 16, 3 << 32 | 1031, 8);
    m.relocations(3);
    m
}

/// Asks where a variable is as compiled code does, which counts on every register but x0 and x30.
fn place(descriptor: u64) -> u64 {
    let (mut x, mut flags): ([u64; 5], u64) = ([1, 2, 3, 4, 5], 0x6000_0000);
    let mut at = descriptor;
    // SAFETY: the code a relocation wrote there, which uses the stack below this frame alone.
    unsafe {
        let code = (descriptor as *const u64).read();
        std::arch::asm!(
            "msr nzcv, {flags}", "blr {code}", "mrs {flags}, nzcv",
            code = in(reg) code, flags = inout(reg) flags,
            inout("x0") at, inout("x1") x[0], inout("x2") x[1], inout("x3") x[2], inout("x16") x[3], inout("x17") x[4],
            out("x30") _,
        );
    }
    assert_eq!((x, flags), ([1, 2, 3, 4, 5], 0x6000_0000));
    // SAFETY: a key this process has.
    at.wrapping_add(unsafe { sys::pthread_getspecific(thread::key()) } as u64)
}

#[test]
fn each_thread_has_its_own_variables() {
    let many = Many::new();
    many.write("libtls.so", &variables());
    many.write("libuses.so", &{
        let mut m = library("libuses.so", &["libtls.so"]);
        m.symbol(3, 20, 0x16, 0, 0);
        m.relocation(0, DATA, 3 << 32 | 1031, 0);
        m.relocations(1);
        m
    });
    assert_eq!(many.load("libuses.so"), None);
    let [of, uses] = ["libtls.so", "libuses.so"].map(|n| many.find(n).library.image.address());
    let check = || {
        let [first, last, theirs] = [of + DATA, of + DATA + 16, uses + DATA].map(place);
        assert_eq!((last, theirs), (first + 16, first + 8));
        let read = |at: u64| {
            // SAFETY: this thread's own variables.
            unsafe { (at as *const u64).read() }
        };
        assert_eq!([first, theirs, last].map(read), [of + 0x40, 0, 0]);
        // SAFETY: as above.
        unsafe { (first as *mut u64).write(7) };
        assert_eq!(read(place(of + DATA)), 7);
        first
    };
    let here = check();
    std::thread::scope(|t| {
        for _ in 0..8 {
            t.spawn(|| assert_ne!(check(), here));
        }
    });
}

#[test]
fn variables_out_of_bounds_are_refused() {
    let many = Many::new();
    let refused = |change: &dyn Fn(&mut Made), why: &str| {
        let mut m = variables();
        change(&mut m);
        many.write("libtls.so", &m);
        let said = many.load("libtls.so").unwrap();
        assert!(said.contains(why), "{said}");
    };
    let field = |m: &Made, n: u64| m.header(3) + 8 * n;
    let bounds = "variables are out of bounds";
    refused(&|m| m.put(field(m, 2), 0x9000), bounds);
    refused(&|m| m.put(field(m, 4), 32), bounds);
    refused(&|m| m.put(field(m, 6), 24), bounds);
    refused(&|m| m.put(field(m, 5), u64::MAX), bounds);
    refused(&|m| m.relocation(1, DATA, 1031, 25), "isn't there");
    refused(&|m| m.symbol(3, 20, 0x16, 2, 17), "isn't there");
    refused(&|m| m.symbol(3, 20, 0x16, 0, 0), "data_sym isn't there");
    refused(&|m| m.relocation(1, 0x7ff8, 1031, 0), "not in the library's data");
}

/// What a thread leaves under Android's keys is seen to in rounds, before its thread pointer's block goes.
#[test]
fn a_thread_ends_as_on_android() {
    static KEY: AtomicU32 = AtomicU32::new(0);
    static BLOCK: AtomicU64 = AtomicU64::new(0);
    static SEEN: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    fn block() -> u64 {
        // SAFETY: a key this process has.
        unsafe { sys::pthread_getspecific(thread::key()) as u64 }
    }
    fn set(value: u64) {
        let f = find(c"pthread_setspecific").unwrap() as usize;
        // SAFETY: that function, as Android's headers declare it.
        let f = unsafe { std::mem::transmute::<usize, extern "C" fn(u32, u64) -> c_int>(f) };
        assert_eq!(f(KEY.load(Ordering::Relaxed), value), 0);
    }
    unsafe extern "C" fn key_ends(value: *mut c_void) {
        assert_eq!(block(), BLOCK.load(Ordering::Relaxed), "the block is still the same");
        SEEN.lock().unwrap().push(value as u64);
        if value as u64 > 1 {
            set(value as u64 - 1);
        }
    }
    unsafe extern "C" fn local_ends(value: *mut c_void) {
        SEEN.lock().unwrap().push(value as u64);
    }
    type Create = unsafe extern "C" fn(*mut u32, unsafe extern "C" fn(*mut c_void)) -> c_int;
    type AtExit = extern "C" fn(unsafe extern "C" fn(*mut c_void), u64, u64) -> c_int;
    // SAFETY: those functions, as Android's headers declare them, and a place for a key.
    let at_exit = unsafe {
        assert_eq!(std::mem::transmute::<u64, Create>(find(c"pthread_key_create").unwrap())(KEY.as_ptr(), key_ends), 0);
        std::mem::transmute::<u64, AtExit>(find(c"__cxa_thread_atexit_impl").unwrap())
    };
    std::thread::spawn(move || {
        set(3);
        BLOCK.store(block(), Ordering::Relaxed);
        assert_eq!((at_exit(local_ends, 10, 0), at_exit(local_ends, 20, 0)), (0, 0));
    })
    .join()
    .unwrap();
    assert_eq!(*SEEN.lock().unwrap(), [20, 10, 3, 2, 1]);
}

#[test]
fn a_library_is_opened_by_another() {
    let many = Many::new();
    many.write("liba.so", &library("liba.so", &["libc.so"]));
    let mut b = library("libb.so", &["libc.so"]);
    b.symbol(1, 1, 0x12, 1, CODE + 4);
    b.put(SYMBOLS + 24 + 16, 4);
    many.write("libb.so", &b);
    assert_eq!(many.load("liba.so"), None);
    let from = many.find("liba.so").library.image.address() + CODE;
    assert_eq!(loads::dlopen("libb.so", true, from).unwrap_err(), "it isn't loaded");
    assert_eq!(loads::dlopen("libnone.so", false, from).unwrap_err(), "library \"libnone.so\" not found");
    let id = loads::dlopen("libb.so", false, from).unwrap();
    assert_eq!((loads::dlopen("libb.so", false, from), loads::dlopen("libb.so", true, from)), (Ok(id), Ok(id)));
    let nowhere = many.find("libb.so").library.image.address() + CODE + 4;
    assert_eq!((loads::find(Some(id), c"nowhere", from), loads::find(None, c"nowhere", from)), (Some(nowhere), None));
    assert_eq!(loads::find(Some(id), c"strlen", from), find(c"strlen"));
    // The next after the library that asks isn't its own, and nothing is next for whoever is no library.
    assert_eq!(
        (loads::next(c"strlen", nowhere), loads::next(c"nowhere", nowhere), loads::next(c"strlen", 1)),
        (find(c"strlen"), None, None)
    );
    let system = loads::dlopen("/system/lib64/libc.so", false, from).unwrap();
    assert_eq!((loads::find(Some(system), c"strlen", from), loads::find(Some(system), c"nowhere", from)), (find(c"strlen"), None));

    // By their names in Android's C library.
    #[repr(C)]
    struct Info(*const i8, u64, *const i8, u64);
    let mut info = Info(std::ptr::null(), 0, std::ptr::null(), 0);
    type Dladdr = unsafe extern "C" fn(u64, *mut Info) -> c_int;
    type Dlopen = unsafe extern "C" fn(*const i8, c_int) -> u64;
    type Dlsym = unsafe extern "C" fn(u64, *const i8) -> u64;
    type Dlerror = extern "C" fn() -> *const i8;
    // SAFETY: those functions, as Android's headers declare them, and strings and a place for what they take.
    unsafe {
        let [dladdr, dlopen, dlsym, dlerror] = [c"dladdr", c"dlopen", c"dlsym", c"dlerror"].map(|n| find(n).unwrap());
        assert_eq!(std::mem::transmute::<u64, Dladdr>(dladdr)(nowhere + 3, &mut info), 1);
        assert_eq!((CStr::from_ptr(info.2), info.3, info.1), (c"nowhere", nowhere, nowhere - CODE - 4));
        assert_eq!(std::mem::transmute::<u64, Dladdr>(dladdr)(nowhere + 8, &mut info), 1);
        assert!(info.2.is_null());
        let dlerror = std::mem::transmute::<u64, Dlerror>(dlerror);
        assert!(dlerror().is_null());
        // This test isn't a library's code.
        assert_eq!(std::mem::transmute::<u64, Dlopen>(dlopen)(c"libb.so".as_ptr(), 2), 0);
        assert_eq!(CStr::from_ptr(dlerror()), c"dlopen failed: library \"libb.so\" not found: no library of an app asks for it");
        // The linker's own function is told who asks: that library of an app, or none, which sees Android's alone.
        let from = |name: &CStr, who| {
            std::mem::transmute::<u64, unsafe extern "C" fn(*const i8, c_int, u64) -> u64>(find(c"__loader_dlopen").unwrap())(
                name.as_ptr(),
                2,
                who,
            )
        };
        assert!(
            from(c"libb.so", nowhere) != 0 && from(c"libc.so", 0) != 0 && from(c"/system/lib64/libc.so", 0) == from(c"libc.so", nowhere)
        );
        assert_eq!(from(c"libart.so", 0), 0);
        assert!(!dlerror().is_null());
        assert!(dlerror().is_null());
        let dlsym = std::mem::transmute::<u64, Dlsym>(dlsym);
        assert_eq!(
            (dlsym(std::mem::transmute::<u64, Dlopen>(dlopen)(std::ptr::null(), 0), c"nowhere".as_ptr()), dlsym(17, c"x".as_ptr())),
            (0, 0)
        );
        assert_eq!(CStr::from_ptr(dlerror()), c"dlsym failed: 0x11 is no library");
    }
}
