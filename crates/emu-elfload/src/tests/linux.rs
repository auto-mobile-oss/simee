//! Android's C library over glibc, called by name as a library's code would call it.

use std::arch::x86_64::{__m128i, _mm_set_epi64x};
use std::ffi::{CStr, c_char, c_int, c_void};

use crate::bionic;
use crate::sys;
use crate::thread::{self, Index, Variables};

/// Whoever takes the next block of thread-local variables holds this until it has published them: one at a time does, as
/// the loader's own lock has it. Shared with the tests that load through the loader, which take blocks too.
fn blocks() -> std::sync::MutexGuard<'static, ()> {
    super::java::ONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn address(name: &CStr) -> usize {
    bionic::find(name).unwrap_or_else(|| panic!("{name:?} has no function")) as usize
}

/// 1.5 as Android's `long double`, IEEE binary128: its high 64 bits are the sign, the exponent and the top of the fraction.
fn one_and_a_half() -> __m128i {
    // SAFETY: SSE2 is part of x86-64.
    unsafe { _mm_set_epi64x(0x3fff_8000_0000_0000, 0) }
}

type Snprintf = unsafe extern "C" fn(*mut c_char, usize, *const c_char, ...) -> c_int;

fn text(buffer: &[u8]) -> String {
    String::from_utf8_lossy(&buffer[..buffer.iter().position(|&b| b == 0).unwrap_or(buffer.len())]).into_owned()
}

#[test]
fn snprintf_is_glibcs_but_for_a_long_double() {
    // SAFETY: the function takes `...`, and these arguments are what its format asks for.
    unsafe {
        let snprintf: Snprintf = std::mem::transmute(address(c"snprintf"));
        let mut buffer = [0u8; 64];
        let n = snprintf(buffer.as_mut_ptr().cast(), 64, c"a%dc%s|%5.1f".as_ptr(), 7 as c_int, c"x".as_ptr(), 2.25f64);
        assert_eq!((n, text(&buffer).as_str()), (10, "a7cx|  2.2"));
        // A long double goes through `quad`, and what is before it and after still goes to glibc with the same arguments.
        let n = snprintf(
            buffer.as_mut_ptr().cast(),
            64,
            c"a%dc%Lf%s %*d".as_ptr(),
            7 as c_int,
            one_and_a_half(),
            c"z".as_ptr(),
            4 as c_int,
            5 as c_int,
        );
        assert_eq!(text(&buffer), "a7c1.500000z    5");
        assert_eq!(n, 17);
        let n = snprintf(buffer.as_mut_ptr().cast(), 64, c"%10.2Le|%-8Lg|".as_ptr(), one_and_a_half(), one_and_a_half());
        assert_eq!((n, text(&buffer).as_str()), (20, "  1.50e+00|1.5     |"));
        // Truncated, with a zero, and the length it would have had.
        let n = snprintf(buffer.as_mut_ptr().cast(), 4, c"%Lf".as_ptr(), one_and_a_half());
        assert_eq!((n, text(&buffer).as_str()), (8, "1.5"));
    }
}

#[test]
fn a_list_is_taken_as_it_is() {
    use crate::arch::x86_64::calls::Arguments;
    // The arguments all on the stack, as a caller that had none left in registers put them.
    let on_stack: [u64; 2] = [c"k".as_ptr() as u64, 9];
    let mut list =
        Arguments { gp_offset: 48, fp_offset: 176, overflow_arg_area: on_stack.as_ptr().cast(), reg_save_area: std::ptr::null() };
    let mut buffer = [0u8; 32];
    // SAFETY: `vsnprintf` takes the address of a `va_list`, which this is, with the two arguments the format asks for.
    let n = unsafe {
        let f: unsafe extern "C" fn(*mut c_char, usize, *const c_char, *mut Arguments) -> c_int =
            std::mem::transmute(address(c"vsnprintf"));
        f(buffer.as_mut_ptr().cast(), 32, c"%s=%d".as_ptr(), &mut list)
    };
    assert_eq!((n, text(&buffer).as_str()), (3, "k=9"));
}

#[test]
fn strtold_reads_binary128() {
    // SAFETY: a string that ends, and a place for where it ended.
    unsafe {
        let strtold: unsafe extern "C" fn(*const c_char, *mut *const c_char) -> __m128i = std::mem::transmute(address(c"strtold"));
        let mut end = std::ptr::null();
        let s = c"1.5xyz";
        let bits: [u64; 2] = std::mem::transmute(strtold(s.as_ptr(), &mut end));
        assert_eq!(bits, [0, 0x3fff_8000_0000_0000]);
        assert_eq!(end.offset_from(s.as_ptr()), 3);
    }
}

#[test]
fn a_recursive_mutex_that_bionic_initialized_is_one_here() {
    // A static recursive mutex of bionic's: 40 bytes, its type in the first word.
    let mut mutex = [0u64; 5];
    mutex[0] = 1 << 14;
    let m: *mut c_void = mutex.as_mut_ptr().cast();
    // SAFETY: the functions are the library's, on an object of its layout.
    unsafe {
        let lock: unsafe extern "C" fn(*mut c_void) -> c_int = std::mem::transmute(address(c"pthread_mutex_lock"));
        let unlock: unsafe extern "C" fn(*mut c_void) -> c_int = std::mem::transmute(address(c"pthread_mutex_unlock"));
        let trylock: unsafe extern "C" fn(*mut c_void) -> c_int = std::mem::transmute(address(c"pthread_mutex_trylock"));
        assert_eq!(lock(m), 0);
        // A normal one would deadlock, or refuse: recursive takes it again.
        assert_eq!(lock(m), 0);
        assert_eq!(trylock(m), 0);
        assert_eq!([unlock(m), unlock(m), unlock(m)], [0, 0, 0]);
        // Unlocked, it can be taken by another thread: the state is glibc's now.
        let at = m as usize;
        std::thread::spawn(move || assert_eq!(lock(at as *mut c_void), 0)).join().unwrap();
    }
    // An error-checking one refuses its owner a second time.
    let mut checking = [0u64; 5];
    checking[0] = 2 << 14;
    // SAFETY: as above.
    unsafe {
        let lock: unsafe extern "C" fn(*mut c_void) -> c_int = std::mem::transmute(address(c"pthread_mutex_lock"));
        assert_eq!(lock(checking.as_mut_ptr().cast()), 0);
        assert_eq!(lock(checking.as_mut_ptr().cast()), 35, "EDEADLK");
    }
    // A zeroed one is a normal mutex, and stays so.
    let mut plain = [0u64; 5];
    // SAFETY: as above.
    unsafe {
        let lock: unsafe extern "C" fn(*mut c_void) -> c_int = std::mem::transmute(address(c"pthread_mutex_lock"));
        assert_eq!(lock(plain.as_mut_ptr().cast()), 0);
        assert_eq!(plain[0] & 0xffff_ffff, 1);
    }
}

#[test]
fn each_thread_has_its_own_copy_of_the_variables_of_a_library() {
    let _one = blocks();
    let n = thread::free_block();
    thread::publish(n, Variables::new(Box::new([1, 2, 3, 4]), 16, 8).unwrap());
    let at = move |offset: u64| {
        // SAFETY: an index as `DTPMOD64` and `DTPOFF64` write it.
        unsafe { thread::tls_get_addr(&Index { module: n as u64 + 1, offset }) as usize }
    };
    let first = at(0);
    assert_eq!(at(8), first + 8, "the offset is added");
    assert_eq!(at(0), first, "the same thread has the same copy");
    // SAFETY: 16 bytes of this thread's copy.
    unsafe {
        assert_eq!(*(first as *const [u8; 6]), [1, 2, 3, 4, 0, 0], "the initial image, then zero");
        *(first as *mut u8) = 9;
    }
    let other = std::thread::spawn(move || {
        let there = at(0);
        // SAFETY: this thread's own copy.
        (there, unsafe { *(there as *const u8) })
    })
    .join()
    .unwrap();
    assert_ne!(other.0, first);
    assert_eq!(other.1, 1, "another thread starts from the image, not from what this one wrote");
}

// What a library built by the NDK does here: loaded, relocated and called.

use crate::library::{File, Library, Source};

const FIXTURE: &[u8] = include_bytes!("x86_64/libfixture.so");
const TLS: &[u8] = include_bytes!("x86_64/libtls.so");

/// A library alone, with nothing but Android's own to look in; its constructors have run and its variables are published.
/// It stays, as a loaded library does: a key's destructor that it made runs when a thread ends, in its code.
fn load(path: &CStr, bytes: &[u8]) -> Result<&'static Library, String> {
    let _one = blocks();
    let mut library = File::read(path, bytes.into())?.map(thread::free_block())?.link(&[Source::System])?;
    if let Some(variables) = library.variables.take() {
        thread::publish(thread::free_block(), variables);
    }
    for init in &library.init {
        // SAFETY: a constructor of the library, which takes nothing, and `link` found in its code.
        unsafe { std::mem::transmute::<usize, extern "C" fn()>(init.address())() };
    }
    Ok(Box::leak(Box::new(library)))
}

fn function(l: &Library, name: &CStr) -> usize {
    crate::library::address(&[Source::Library(l.exports.clone())], name).unwrap_or_else(|| panic!("{name:?} is not in the library"))
        as usize
}

/// Runs this test again in a process of its own, which must end the way a library that calls what the host doesn't have
/// does: with 97, naming `what`. True in that process.
fn ends(test: &str, what: &str) -> bool {
    if std::env::var_os("SIMEE_CHILD").is_some() {
        return true;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("tests::linux::{test}"), "--nocapture"])
        .env("SIMEE_CHILD", "1")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.code() == Some(97) && said.contains(what), "{:?}: {said}", out.status);
    false
}

#[test]
fn a_library_is_loaded_relocated_and_called() {
    let l = load(c"/libfixture.so", FIXTURE).unwrap();
    // SAFETY: the library's own functions and data, with the types fixture.c gives them.
    unsafe {
        let add: extern "C" fn(c_int, c_int) -> c_int = std::mem::transmute(function(l, c"add"));
        assert_eq!(add(20, 22), 42);
        // R_X86_64_RELATIVE: a pointer to its own data, and to a string; R_X86_64_64: the address of its own function and of
        // glibc's `strlen`, which was found by the name.
        let counter = function(l, c"counter") as *const c_int;
        assert_eq!(*counter, 40);
        let into = function(l, c"into_numbers") as *const *const c_int;
        assert_eq!([**into, **into.add(1)], [2, 4]);
        let greeting = *(function(l, c"greeting") as *const *const c_char);
        assert_eq!(CStr::from_ptr(greeting).to_str().unwrap(), "hello from the fixture");
        let adder = *(function(l, c"adder") as *const usize);
        assert_eq!(adder, function(l, c"add"));
        let strlen = *(function(l, c"strlen_address") as *const usize);
        assert_eq!(strlen, bionic::find(c"strlen").unwrap() as usize);
        // JUMP_SLOT: calls glibc's functions, and `malloc` and `free` of glibc's own.
        let length_of: extern "C" fn(*const c_char) -> usize = std::mem::transmute(function(l, c"length_of"));
        assert_eq!(length_of(c"four".as_ptr()), 4);
        let copy: extern "C" fn(*const c_int, c_int) -> *mut c_int = std::mem::transmute(function(l, c"heap_copy"));
        let release: extern "C" fn(*mut c_void) = std::mem::transmute(function(l, c"release"));
        let from = [5, 6, 7];
        let to = copy(from.as_ptr(), 3);
        assert_eq!(std::slice::from_raw_parts(to, 3), [5, 6, 7]);
        release(to.cast());
        // The constructor ran before anything else, and JNI_OnLoad answers.
        let was_loaded: extern "C" fn() -> c_int = std::mem::transmute(function(l, c"was_loaded"));
        assert_eq!(was_loaded(), 7);
        let on_load: extern "C" fn(usize, usize) -> c_int = std::mem::transmute(function(l, c"JNI_OnLoad"));
        assert_eq!(on_load(0, 0), 0x10006);
    }
}

#[test]
fn what_the_library_prints_goes_through_our_arguments_and_glibcs_formats() {
    let l = load(c"/libfixture.so", FIXTURE).unwrap();
    // SAFETY: the functions of fixture.c.
    unsafe {
        let format: extern "C" fn(*mut c_char, usize, c_int, __m128i, *const c_char) -> c_int = std::mem::transmute(function(l, c"format"));
        let mut out = [0u8; 80];
        let n = format(out.as_mut_ptr().cast(), 80, 3, one_and_a_half(), c"x".as_ptr());
        assert_eq!((n, text(&out).as_str()), (16, "3|1.500000|x|2.2"));
        // Seven whole arguments and ten doubles, which don't fit the registers.
        let stacked: extern "C" fn(*mut c_char, usize) -> c_int = std::mem::transmute(function(l, c"format_stack"));
        stacked(out.as_mut_ptr().cast(), 80);
        assert_eq!(text(&out), "1 2 3 4 5 6 7 1.0 2.0 3.0 4.0 5.0 6.0 7.0 8.0 9.0 10.0");
    }
}

#[test]
fn a_stack_protector_and_a_recursive_mutex_work() {
    let l = load(c"/libfixture.so", FIXTURE).unwrap();
    // SAFETY: the functions of fixture.c.
    unsafe {
        // The library reads the guard at %fs:0x28, which is glibc's, as it would its own on Android.
        let guarded: extern "C" fn(*const c_char) -> c_int = std::mem::transmute(function(l, c"guarded"));
        assert_eq!(guarded(c"a string that is not long".as_ptr()), 25);
        let twice: extern "C" fn() -> c_int = std::mem::transmute(function(l, c"lock_twice"));
        assert_eq!(twice(), 0, "a statically initialized recursive mutex can be taken twice and let go twice");
    }
}

#[test]
fn emulated_thread_locals_go_through_pthreads_keys() {
    let l = load(c"/libfixture.so", FIXTURE).unwrap();
    // SAFETY: the functions of fixture.c.
    let bump = unsafe { std::mem::transmute::<usize, extern "C" fn() -> c_int>(function(l, c"bump")) };
    // SAFETY: as above.
    let text_at = unsafe { std::mem::transmute::<usize, extern "C" fn() -> *const c_char>(function(l, c"thread_text")) };
    assert_eq!([bump(), bump()], [6, 7]);
    // SAFETY: a string that ends.
    assert_eq!(unsafe { CStr::from_ptr(text_at()) }.to_str().unwrap(), "thread");
    let there = std::thread::spawn(move || [bump(), bump()]).join().unwrap();
    assert_eq!(there, [6, 7], "another thread has its own");
    assert_eq!(bump(), 8);
}

#[test]
fn elf_thread_locals_go_through_tls_get_addr() {
    let l = load(c"/libtls.so", TLS).unwrap();
    assert!(l.relocations >= 4);
    // SAFETY: the functions of tls.c.
    unsafe {
        let bump: extern "C" fn() -> c_int = std::mem::transmute(function(l, c"bump"));
        let counter: extern "C" fn() -> *const c_int = std::mem::transmute(function(l, c"counter_address"));
        let text_at: extern "C" fn() -> *const c_char = std::mem::transmute(function(l, c"text_address"));
        let zeroed: extern "C" fn() -> i64 = std::mem::transmute(function(l, c"sum_zeroed"));
        assert_eq!([bump(), bump()], [6, 7]);
        assert_eq!(*counter(), 7);
        assert_eq!(CStr::from_ptr(text_at()).to_str().unwrap(), "thread", ".tdata starts as the file has it");
        assert_eq!([zeroed(), zeroed()], [3, 6], ".tbss starts as zero");
        let here = counter() as usize;
        let (there, bumped) = std::thread::spawn(move || (counter() as usize, [i64::from(bump()), zeroed()])).join().unwrap();
        assert_ne!(here, there, "each thread has its own block");
        assert_eq!(bumped, [6, 3]);
        let guarded: extern "C" fn(*const c_char) -> c_int = std::mem::transmute(function(l, c"guarded"));
        assert_eq!(guarded(c"abc".as_ptr()), 3);
    }
}

#[test]
fn what_the_host_doesnt_have_ends_the_run_naming_it() {
    if !ends("what_the_host_doesnt_have_ends_the_run_naming_it", "no_such_function") {
        return;
    }
    let l = load(c"/libfixture.so", FIXTURE).unwrap();
    assert_eq!(l.missing().map(|n| n.to_str().unwrap()).collect::<Vec<_>>(), ["no_such_function"]);
    // SAFETY: the function of fixture.c, which jumps to what stands in for the missing one.
    unsafe { std::mem::transmute::<usize, extern "C" fn(c_int) -> c_int>(function(l, c"calls_missing"))(1) };
    unreachable!("the call ends the process");
}

/// `bytes` with the first `from` in it replaced by `to`.
fn patched(bytes: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    assert_eq!(from.len(), to.len());
    let at = bytes.windows(from.len()).position(|w| w == from).expect("the bytes to change are in the library: was it rebuilt?");
    let mut changed = bytes.to_vec();
    changed[at..at + to.len()].copy_from_slice(to);
    changed
}

fn refused(path: &CStr, bytes: &[u8]) -> String {
    load(path, bytes).expect_err("the library is refused")
}

#[test]
fn a_library_that_reads_a_slot_that_is_glibcs_is_refused_naming_the_instruction() {
    // `mov rax, fs:[0x28]`, the guard, is the same on both sides; bionic's slot 2, at 0x10, is glibc's thread descriptor.
    let guard = [0x64, 0x48, 0x8b, 0x04, 0x25, 0x28, 0, 0, 0];
    let mut app = guard;
    app[5] = 0x10;
    let why = refused(c"/libfixture.so", &patched(FIXTURE, &guard, &app));
    assert!(
        why.contains("Mov") && why.contains("%fs:0x10") && why.contains("TLS_SLOT_APP") && why.contains("64, 48, 8b, 04, 25, 10"),
        "{why}"
    );
}

#[test]
fn an_initial_exec_variable_and_other_relocations_that_have_no_place_here_are_refused_by_number() {
    // The one DTPMOD64 of tls.c (type 16) at 0x2c30, as other types.
    let module = [0x30, 0x2c, 0, 0, 0, 0, 0, 0, 0x10, 0, 0, 0, 0, 0, 0, 0];
    for (kind, name) in [(18u8, "TPOFF64"), (37, "IRELATIVE"), (36, "TLSDESC"), (2, "PC32")] {
        let mut changed = module;
        changed[8] = kind;
        let why = refused(c"/libtls.so", &patched(TLS, &module, &changed));
        assert!(why.starts_with(&format!("relocation type {kind} (")) && why.contains(name), "{why}");
    }
    let mut unknown = module;
    unknown[8] = 99;
    assert_eq!(refused(c"/libtls.so", &patched(TLS, &module, &unknown)), "relocation type 99");
}

#[test]
fn a_library_of_the_other_machine_is_not_loaded() {
    assert_eq!(refused(c"/made.so", &crate::tests::made::Made::new().bytes), "not an x86-64 library");
}

const CPP: &[u8] = include_bytes!("x86_64/libcpp.so");

#[test]
fn a_library_with_the_cpp_runtime_inside_it_throws_and_catches() {
    // Through the loader, which `dl_iterate_phdr` lists the library from.
    let l = super::loaded::through_the_loader(CPP, c"run").unwrap();
    // SAFETY: the functions of cpp.cpp.
    unsafe {
        let run: extern "C" fn(c_int, *mut c_int) -> c_int = std::mem::transmute(function(l, c"run"));
        let messages: extern "C" fn() -> c_int = std::mem::transmute(function(l, c"distinct_messages"));
        let calls: extern "C" fn() -> c_int = std::mem::transmute(function(l, c"calls_on_this_thread"));
        let mut cleaned = 0;
        // 0 + 1 + 4 + 9 + 16: a vector, and no exception.
        assert_eq!((run(5, &mut cleaned), cleaned), (30, 1));
        // An exception: thrown through the destructor of a local, found by the unwinder in the library's own tables
        // (`dl_iterate_phdr`), and caught in `run`.
        assert_eq!((run(8, &mut cleaned), cleaned), (-1, 2));
        assert_eq!((run(8, &mut cleaned), cleaned), (-1, 3));
        assert_eq!(messages(), 1, "the message \"too big: 8\" was kept by a std::map");
        assert_eq!(run(9, &mut cleaned), -1);
        assert_eq!(messages(), 2);
        // A thread_local of the C++ runtime's kind, which the library's own code reads and writes.
        assert_eq!(calls(), 4);
        std::thread::spawn(move || {
            let mut c = 0;
            run(1, &mut c);
            assert_eq!(calls(), 1);
        })
        .join()
        .unwrap();
        // libc++ writes a double with `snprintf`, which is ours.
        let to_text: extern "C" fn(f64, *mut c_char, c_int) -> c_int = std::mem::transmute(function(l, c"to_text"));
        let mut out = [0u8; 32];
        assert_eq!(to_text(1.5, out.as_mut_ptr().cast(), 32), 8);
        assert_eq!(text(&out), "1.500000");
    }
}

/// With `NDK` set to the directory of NDK r27c, builds the libraries again and says whether they are the committed ones. The
/// compiler is deterministic for the same sources, flags and version, so a difference is a changed source or another NDK.
#[test]
fn the_fixtures_are_what_build_sh_makes() {
    let Some(ndk) = std::env::var_os("NDK") else {
        eprintln!("NDK is not set: the fixtures are not built again");
        return;
    };
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tests/x86_64");
    let out = std::env::temp_dir().join(format!("simee-fixtures-{}", std::process::id()));
    std::fs::create_dir_all(&out).unwrap();
    let done = std::process::Command::new("bash").arg(here.join("build.sh")).env("NDK", ndk).env("OUT", &out).status().unwrap();
    assert!(done.success(), "build.sh failed: {done}");
    for name in ["libfixture.so", "libtls.so", "libcpp.so", "libjnidemo.so"] {
        assert!(
            std::fs::read(out.join(name)).unwrap() == std::fs::read(here.join(name)).unwrap(),
            "{name} is not what build.sh makes: run it and commit"
        );
    }
    std::fs::remove_dir_all(&out).unwrap();
}

#[test]
fn what_the_loader_maps_is_aligned_to_its_pages() {
    for size in [4096usize, 16384, 3 * 16384 + 4096] {
        let at = sys::map(size, sys::READ | sys::WRITE).unwrap();
        assert_eq!(at as usize % 16384, 0, "{size}");
        // SAFETY: the first and last bytes of what was mapped, which is written; and then given back.
        unsafe {
            at.write(1);
            at.add(size - 1).write(2);
            assert_eq!(sys::munmap(at.cast(), size), 0);
        }
    }
}

/// What `link` found that the host has no function for, by library: not an error until it is called.
#[test]
#[ignore = "prints"]
fn print_what_is_missing() {
    for (path, bytes) in [(c"/libfixture.so", FIXTURE), (c"/libtls.so", TLS), (c"/libcpp.so", CPP)] {
        let l = load(path, bytes).unwrap();
        eprintln!("{path:?}: {:?}", l.missing().collect::<Vec<_>>());
    }
}

#[test]
fn a_percent_m_shows_the_errno_the_library_had() {
    // SAFETY: this thread's errno, and `snprintf` with a format of one `%m`.
    unsafe {
        let snprintf: Snprintf = std::mem::transmute(address(c"snprintf"));
        let mut out = [0u8; 64];
        *libc_errno() = 9;
        snprintf(out.as_mut_ptr().cast(), 64, c"%m|%d".as_ptr(), 4 as c_int);
        assert_eq!(text(&out), "Bad file descriptor|4");
        assert_eq!(*libc_errno(), 9);
    }
}

unsafe extern "C" {
    #[link_name = "__errno_location"]
    fn libc_errno() -> *mut c_int;
}

#[test]
fn numbered_arguments_go_to_glibc_when_no_conversion_is_a_long_double() {
    // SAFETY: `snprintf` with the arguments its format numbers.
    unsafe {
        let snprintf: Snprintf = std::mem::transmute(address(c"snprintf"));
        let mut out = [0u8; 64];
        snprintf(out.as_mut_ptr().cast(), 64, c"%2$s %1$d %2$s".as_ptr(), 7 as c_int, c"x".as_ptr());
        assert_eq!(text(&out), "x 7 x");
    }
}

#[test]
fn a_numbered_argument_beside_a_long_double_ends_the_run_and_does_not_print_a_wrong_number() {
    if !ends(
        "a_numbered_argument_beside_a_long_double_ends_the_run_and_does_not_print_a_wrong_number",
        "numbered argument in a format with a long double",
    ) {
        return;
    }
    // SAFETY: as above.
    unsafe {
        let snprintf: Snprintf = std::mem::transmute(address(c"snprintf"));
        let mut out = [0u8; 64];
        snprintf(out.as_mut_ptr().cast(), 64, c"%1$Lf".as_ptr(), one_and_a_half());
    }
    unreachable!("the run ends");
}

fn numbered_star(test: &str, format: &CStr) {
    if !ends(test, "numbered argument in a format with a long double") {
        return;
    }
    // SAFETY: `snprintf` with a format whose arguments the run ends before it reads.
    unsafe {
        let snprintf: Snprintf = std::mem::transmute(address(c"snprintf"));
        let mut out = [0u8; 64];
        snprintf(out.as_mut_ptr().cast(), 64, format.as_ptr(), one_and_a_half(), 8 as c_int);
    }
    unreachable!("the run ends");
}

#[test]
fn numbered_stars_in_a_width_end_the_run() {
    numbered_star("numbered_stars_in_a_width_end_the_run", c"%1$*2$Lf");
}

#[test]
fn numbered_stars_in_a_precision_end_the_run() {
    numbered_star("numbered_stars_in_a_precision_end_the_run", c"%1$.*2$Lf");
}

fn bad_condition(test: &str, word: u32, destroyed_first: bool) {
    if !ends(test, "a condition variable that was not made by pthread_cond_init, or was destroyed") {
        return;
    }
    let mut room = [0u64; 8];
    // SAFETY: the library's functions on 48 bytes of ours.
    unsafe {
        let signal: unsafe extern "C" fn(*mut c_void) -> c_int = std::mem::transmute(address(c"pthread_cond_signal"));
        let init: unsafe extern "C" fn(*mut c_void, *const c_void) -> c_int = std::mem::transmute(address(c"pthread_cond_init"));
        let destroy: unsafe extern "C" fn(*mut c_void) -> c_int = std::mem::transmute(address(c"pthread_cond_destroy"));
        let c = room.as_mut_ptr().cast::<c_void>();
        if destroyed_first {
            init(c, std::ptr::null());
            let number = *c.cast::<u32>();
            destroy(c);
            *c.cast::<u32>() = number;
        } else {
            *c.cast::<u32>() = word;
        }
        signal(c);
    }
    unreachable!("the run ends");
}

#[test]
fn a_condition_variable_number_out_of_range_ends_the_run_and_does_not_panic() {
    bad_condition("a_condition_variable_number_out_of_range_ends_the_run_and_does_not_panic", 0xffff_fff0, false);
}

#[test]
fn a_condition_variable_used_after_it_was_destroyed_ends_the_run() {
    bad_condition("a_condition_variable_used_after_it_was_destroyed_ends_the_run", 0, true);
}

/// The function of this name, as a pointer of the type.
macro_rules! f {
    ($name:expr, $t:ty) => {
        std::mem::transmute::<usize, $t>(address($name))
    };
}

/// What a thread's Looper does for a library, on glibc's own `eventfd` and `epoll` (`os/linux/bionic/events.rs`): Android's
/// documentation of `ALooper_pollOnce` and `ALooper_addFd` is what each answer is.
#[test]
fn a_looper_calls_back() {
    // Once a Java has been there, a Looper asks it for the thread's own, which the stand-in has none of.
    let _java = super::java::Case::new();
    extern "C" fn came(file: c_int, events: c_int, data: *mut c_void) -> c_int {
        let mut n = 0u64;
        // SAFETY: the counter that the test gave.
        unsafe {
            f!(c"eventfd_read", unsafe extern "C" fn(c_int, *mut u64) -> c_int)(file, &mut n);
            *data.cast::<u64>() += n * 10 + events as u64;
        }
        c_int::from(n < 3)
    }
    // SAFETY: files and structures of this test's.
    unsafe {
        let looper = f!(c"ALooper_prepare", unsafe extern "C" fn(c_int) -> *const c_void)(0);
        assert_eq!(f!(c"ALooper_forThread", unsafe extern "C" fn() -> *const c_void)(), looper);
        let add = f!(c"ALooper_addFd", unsafe extern "C" fn(*const c_void, c_int, c_int, c_int, *const c_void, *mut c_void) -> c_int);
        let once = f!(c"ALooper_pollOnce", unsafe extern "C" fn(c_int, *mut c_int, *mut c_int, *mut *mut c_void) -> c_int);
        let write = f!(c"eventfd_write", unsafe extern "C" fn(c_int, u64) -> c_int);
        let poll = || once(0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        let (count, mut seen) = (f!(c"eventfd", unsafe extern "C" fn(u32, c_int) -> c_int)(0, 0x800), 0u64);
        assert_eq!(add(looper, count, 0, 1, came as *const c_void, (&raw mut seen).cast()), 1);
        assert_eq!(poll(), -3, "ALOOPER_POLL_TIMEOUT");
        write(count, 2);
        assert_eq!((poll(), seen, poll()), (-2, 21, -3), "ALOOPER_POLL_CALLBACK");
        write(count, 3);
        assert_eq!((poll(), seen), (-2, 52));
        write(count, 3);
        assert_eq!((poll(), seen), (-3, 52), "its callback was through with it");
        f!(c"ALooper_wake", unsafe extern "C" fn(*const c_void))(looper);
        assert_eq!((poll(), poll()), (-1, -3), "ALOOPER_POLL_WAKE");
        let (mut file, mut events, mut data) = (0, 0, std::ptr::null_mut());
        assert_eq!(add(looper, count, 4, 1, std::ptr::null(), 0x77 as *mut c_void), 1);
        assert_eq!((once(-1, &mut file, &mut events, &mut data), file, events, data as usize), (4, count, 1, 0x77));
        let remove = f!(c"ALooper_removeFd", unsafe extern "C" fn(*const c_void, c_int) -> c_int);
        assert_eq!((remove(looper, count), remove(looper, count), poll()), (1, 0, -3));
        f!(c"close", unsafe extern "C" fn(c_int) -> c_int)(count);
    }
}
