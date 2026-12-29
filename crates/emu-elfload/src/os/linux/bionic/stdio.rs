//! `FILE` functions, glibc's own on glibc's own streams, and `__sF`. Android's first three streams were an array once,
//! `__sF`, and a library built for Android 5 (and the NDK's C++ runtime, whatever the app's own minSdk: the static one
//! is built for API 21) still says `&__sF[2]` for standard error. There is no glibc object to point at, so `__sF` is
//! three 152-byte places that nothing reads, and each function here that takes a stream turns an address in them into
//! glibc's `stdin`, `stdout` or `stderr` before it goes on. Any other `FILE` is glibc's own, from `fopen`, `fdopen` or
//! the variables `stdin`, `stdout` and `stderr` that later libraries read.

use std::ffi::{c_char, c_int, c_long, c_void};

/// The size of Android's `FILE` on 64 bits: what separates the elements of `__sF`.
const EACH: usize = 152;

/// `&__sF[0]`: standard input, output and error of Android's older libraries.
#[repr(C, align(8))]
pub struct Streams([[u8; EACH]; 3]);
pub static FIRST: Streams = Streams([[0; EACH]; 3]);

unsafe extern "C" {
    static stdin: *mut c_void;
    static stdout: *mut c_void;
    static stderr: *mut c_void;
}

/// glibc's stream for a library's: one of `__sF` is standard input, output or error, and any other is glibc's own.
pub fn file(f: *mut c_void) -> *mut c_void {
    let first = &raw const FIRST as usize;
    let at = (f as usize).wrapping_sub(first);
    if at >= 3 * EACH || !at.is_multiple_of(EACH) {
        return f;
    }
    // SAFETY: glibc's variables, which nobody changes.
    unsafe {
        match at / EACH {
            0 => stdin,
            1 => stdout,
            _ => stderr,
        }
    }
}

/// Functions with a stream among their arguments, named, and otherwise the same on both sides.
macro_rules! streams {
    ($($name:ident($($a:ident: $t:ty),*) -> $r:ty [$f:ident] = $link:literal;)*) => { $(
        pub unsafe extern "C" fn $name($($a: $t),*) -> $r {
            unsafe extern "C" {
                #[link_name = $link]
                fn host($($a: $t),*) -> $r;
            }
            // SAFETY: glibc's function, with the arguments the library gave, the stream being glibc's.
            unsafe {
                let $f = file($f);
                host($($a),*)
            }
        }
    )* };
}

streams! {
    fclose(f: *mut c_void) -> c_int [f] = "fclose";
    // All of them, for null.
    fflush(f: *mut c_void) -> c_int [f] = "fflush";
    fileno(f: *mut c_void) -> c_int [f] = "fileno";
    ferror(f: *mut c_void) -> c_int [f] = "ferror";
    feof(f: *mut c_void) -> c_int [f] = "feof";
    clearerr(f: *mut c_void) -> () [f] = "clearerr";
    rewind(f: *mut c_void) -> () [f] = "rewind";
    fseek(f: *mut c_void, offset: c_long, whence: c_int) -> c_int [f] = "fseek";
    fseeko(f: *mut c_void, offset: i64, whence: c_int) -> c_int [f] = "fseeko";
    fseeko64(f: *mut c_void, offset: i64, whence: c_int) -> c_int [f] = "fseeko64";
    ftell(f: *mut c_void) -> c_long [f] = "ftell";
    ftello(f: *mut c_void) -> i64 [f] = "ftello";
    ftello64(f: *mut c_void) -> i64 [f] = "ftello64";
    fgets(to: *mut c_char, size: c_int, f: *mut c_void) -> *mut c_char [f] = "fgets";
    fgetc(f: *mut c_void) -> c_int [f] = "fgetc";
    getc(f: *mut c_void) -> c_int [f] = "getc";
    getc_unlocked(f: *mut c_void) -> c_int [f] = "getc_unlocked";
    fputc(c: c_int, f: *mut c_void) -> c_int [f] = "fputc";
    putc(c: c_int, f: *mut c_void) -> c_int [f] = "putc";
    putc_unlocked(c: c_int, f: *mut c_void) -> c_int [f] = "putc_unlocked";
    fputs(s: *const c_char, f: *mut c_void) -> c_int [f] = "fputs";
    fread(to: *mut c_void, size: usize, n: usize, f: *mut c_void) -> usize [f] = "fread";
    fwrite(from: *const c_void, size: usize, n: usize, f: *mut c_void) -> usize [f] = "fwrite";
    ungetc(c: c_int, f: *mut c_void) -> c_int [f] = "ungetc";
    getline(to: *mut *mut c_char, room: *mut usize, f: *mut c_void) -> isize [f] = "getline";
    setbuf(f: *mut c_void, buffer: *mut c_char) -> () [f] = "setbuf";
    setvbuf(f: *mut c_void, buffer: *mut c_char, mode: c_int, size: usize) -> c_int [f] = "setvbuf";
    flockfile(f: *mut c_void) -> () [f] = "flockfile";
    funlockfile(f: *mut c_void) -> () [f] = "funlockfile";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_three_of_sf_are_standard_input_output_and_error() {
        let first = (&raw const FIRST).cast::<u8>().cast_mut();
        // SAFETY: addresses inside and just past the array, which are only compared.
        let at = |n: usize| file(unsafe { first.add(n) }.cast());
        // SAFETY: glibc's variables.
        let host = unsafe { [stdin, stdout, stderr] };
        assert_eq!([at(0), at(EACH), at(2 * EACH)], host);
        // Inside an element, or past the three, or any other address, is not one of them.
        assert_ne!(at(1), host[0]);
        assert_eq!(at(3 * EACH) as usize, first as usize + 3 * EACH);
        let own = 0x1000 as *mut c_void;
        assert_eq!(file(own), own);
    }
}
