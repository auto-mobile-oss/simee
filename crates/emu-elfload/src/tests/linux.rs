//! Android's C library over glibc, called by name as a library's code would call it.

use std::arch::x86_64::{__m128i, _mm_set_epi64x};
use std::ffi::{CStr, CString, c_char, c_int, c_void};

use crate::bionic::{self, loaded};
use crate::thread::{self, Index, Variables};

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
fn each_thread_has_its_own_copy_of_a_librarys_variables() {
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

unsafe extern "C" fn count(info: *const c_void, size: usize, data: *mut c_void) -> c_int {
    // SAFETY: `data` is the counter of the test; the structure is `dl_phdr_info`'s, whose first word is the base.
    unsafe {
        assert!(size >= 56);
        let base = *(info as *const u64);
        let all = &mut *(data as *mut Vec<u64>);
        all.push(base);
        c_int::from(base == 0x2000)
    }
}

#[test]
fn dl_iterate_phdr_lists_the_libraries_loaded() {
    let name = CString::new("/made.so").unwrap();
    loaded::register(0x1000, &name, &[[1, 0, 0, 0, 0x100, 0x100, 0x1000]]);
    loaded::register(0x2000, &name, &[]);
    loaded::register(0x3000, &name, &[]);
    let mut seen: Vec<u64> = Vec::new();
    // SAFETY: the callback takes what the function passes, and the vector is the test's.
    let stopped = unsafe {
        let iterate: unsafe extern "C" fn(unsafe extern "C" fn(*const c_void, usize, *mut c_void) -> c_int, *mut c_void) -> c_int =
            std::mem::transmute(address(c"dl_iterate_phdr"));
        iterate(count, std::ptr::from_mut(&mut seen).cast())
    };
    assert_eq!(stopped, 1, "its answer is what the callback's was");
    assert!(seen.ends_with(&[0x1000, 0x2000]) && !seen.contains(&0x3000), "{seen:x?}: it stops where the callback says");
}
