//! Libraries that NDK built for x86-64, loaded through `Runtime.nativeLoad`'s stand-in (`java`) as an app's
//! `System.loadLibrary` does: `loads` reads them, `dl` answers for them and `dl_iterate_phdr` lists them.

use std::ffi::{CStr, c_char, c_int, c_void};

use super::java::{Case, load};
use crate::bionic;
use crate::library::{Library, Source};

const FIXTURE: &[u8] = include_bytes!("x86_64/libfixture.so");

/// The library of these bytes, which has `symbol`, loaded in `case`: `Err` with what `nativeLoad` says when it isn't. A
/// second file of one library's soname is that library, as on Android, so it is found by what it has, not by its path.
fn load_in(case: &Case, bytes: &[u8], symbol: &CStr) -> Result<&'static Library, String> {
    let path = case.file(bytes);
    // The file is removed with the case, and a new one could get its inode, which names a library to the loader: one
    // that stays open keeps the number.
    std::mem::forget(std::fs::File::open(path).unwrap());
    if let Some(why) = load(path, 0x1000) {
        return Err(why);
    }
    let (all, _) = crate::loads::every();
    all.into_iter()
        .map(|l| &l.library)
        .find(|l| crate::library::address(&[Source::Library(l.exports.clone())], symbol).is_some())
        .ok_or_else(|| "it is not among the libraries loaded".into())
}

pub fn through_the_loader(bytes: &[u8], symbol: &CStr) -> Result<&'static Library, String> {
    load_in(&Case::new(), bytes, symbol)
}

fn address(name: &CStr) -> usize {
    bionic::find(name).unwrap_or_else(|| panic!("{name:?} has no function")) as usize
}

type Each = unsafe extern "C" fn(*const c_void, usize, *mut c_void) -> c_int;
type Iterate = unsafe extern "C" fn(Each, *mut c_void) -> c_int;

/// `dl_phdr_info`'s first words: the base, the name's address, the headers' address and how many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    base: u64,
    name: u64,
    headers: u64,
    count: u16,
}

unsafe extern "C" fn remember(info: *const c_void, size: usize, data: *mut c_void) -> c_int {
    // SAFETY: `dl_phdr_info`'s first words, as the loader fills them, and the test's own vector.
    unsafe {
        assert!(size >= 56);
        let words = info as *const u64;
        (*(data as *mut Vec<Seen>)).push(Seen {
            base: *words,
            name: *words.add(1),
            headers: *words.add(2),
            count: *words.add(3).cast::<u16>(),
        });
    }
    0
}

fn listed() -> Vec<Seen> {
    let mut all = Vec::new();
    // SAFETY: the callback takes what the function passes, and the vector is the test's.
    unsafe { std::mem::transmute::<usize, Iterate>(address(c"dl_iterate_phdr"))(remember, std::ptr::from_mut(&mut all).cast()) };
    all
}

#[test]
fn dl_iterate_phdr_lists_a_library_with_its_own_headers_each_time_and_copies_none_of_them() {
    let l = through_the_loader(FIXTURE, c"add").unwrap();
    let (first, second) = (listed(), listed());
    let mine = |all: &[Seen]| *all.iter().find(|s| s.base == l.exports.base).expect("the library is listed");
    assert_eq!(mine(&first), mine(&second), "the unwinder asks for each frame: names and headers are not copied");
    let seen = mine(&first);
    // SAFETY: the name the loader keeps, which ends.
    assert_eq!(unsafe { CStr::from_ptr(seen.name as *const c_char) }, l.path.as_c_str());
    assert_eq!(usize::from(seen.count), l.headers.len());
}

unsafe extern "C" fn stop_at_first(_info: *const c_void, _size: usize, data: *mut c_void) -> c_int {
    // SAFETY: the test's own counter.
    unsafe { *data.cast::<c_int>() += 1 };
    7
}

#[test]
fn dl_iterate_phdr_stops_where_the_callback_says() {
    through_the_loader(FIXTURE, c"add").unwrap();
    let mut calls: c_int = 0;
    // SAFETY: as `listed`.
    let answer =
        unsafe { std::mem::transmute::<usize, Iterate>(address(c"dl_iterate_phdr"))(stop_at_first, std::ptr::from_mut(&mut calls).cast()) };
    assert_eq!((answer, calls), (7, 1), "its answer is the callback's, and no library after it is asked");
}

#[test]
fn dlsym_dladdr_and_dlopen_answer_for_a_loaded_library() {
    let l = through_the_loader(FIXTURE, c"add").unwrap();
    // `__loader_dlopen(name, flags, from)` is `dlopen` for a caller that is at `from`, as Android's own `dlopen` passes it.
    type Open = unsafe extern "C" fn(*const c_char, c_int, u64) -> u64;
    type Symbol = unsafe extern "C" fn(u64, *const c_char) -> u64;
    type Addr = unsafe extern "C" fn(u64, *mut [u64; 4]) -> c_int;
    // SAFETY: Android's `dlopen`, `dlsym` and `dladdr` of this loader, with strings that end and a place for `Dl_info`.
    unsafe {
        // RTLD_NOLOAD: only what is loaded already, by its soname.
        let from = l.exports.base + 0x2338;
        let open = std::mem::transmute::<usize, Open>(address(c"__loader_dlopen"));
        let handle = open(c"libfixture.so".as_ptr(), 4, from);
        assert_ne!(handle, 0, "it is loaded, so its name finds it");
        let add = std::mem::transmute::<usize, Symbol>(address(c"dlsym"))(handle, c"add".as_ptr());
        assert_eq!(add, crate::library::address(&[crate::library::Source::Library(l.exports.clone())], c"add").unwrap());
        assert_eq!(std::mem::transmute::<u64, extern "C" fn(c_int, c_int) -> c_int>(add)(40, 2), 42);
        let mut info = [0u64; 4];
        assert_eq!(std::mem::transmute::<usize, Addr>(address(c"dladdr"))(add, &mut info), 1);
        assert_eq!((info[1], CStr::from_ptr(info[2] as *const c_char)), (l.exports.base, c"add"));
        assert_eq!(CStr::from_ptr(info[0] as *const c_char), l.path.as_c_str());
        // Not a library of an app: nothing of it is loaded.
        assert_eq!(open(c"/no/such/libnothing.so".as_ptr(), 4, from), 0);
    }
}

const JNIDEMO: &[u8] = include_bytes!("x86_64/libjnidemo.so");

#[test]
fn jni_on_load_registers_natives_that_run_with_the_own_environment_of_the_library_and_throw_through_java() {
    let case = Case::new();
    load_in(&case, JNIDEMO, c"JNI_OnLoad").unwrap();
    type Thrower = extern "C" fn(crate::jni::Env, crate::jni::Object, i32) -> i32;
    // SAFETY: the entry the loader made for `thrower`, which takes what a registered native does.
    let thrower: Thrower = unsafe { std::mem::transmute(super::java::registered("thrower")) };
    let (env, class) = (super::java::env(), std::ptr::null_mut());
    assert_eq!(thrower(env, class, 21), 42);
    assert_eq!(super::java::thrown(), (false, String::new()));
    // `ThrowNew` goes through the library's own environment to Java's, and the native returns.
    assert_eq!(thrower(env, class, -1), 0);
    assert_eq!(super::java::thrown(), (true, "negative from the library".into()));
}
