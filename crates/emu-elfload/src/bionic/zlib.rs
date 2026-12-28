//! `libz.so`: the Mac's own zlib, whose functions and `z_stream` are the same.

use std::ffi::{CStr, CString, c_void};
use std::sync::atomic::{AtomicPtr, Ordering};

use crate::sys;

/// What a library may call: all but those with a format, whose arguments a Mac passes another way.
#[rustfmt::skip]
const NAMES: &[&[u8]] = &[
    b"adler32", b"adler32_combine", b"compress", b"compress2", b"compressBound", b"crc32", b"crc32_combine", b"crc32_z",
    b"deflate", b"deflateBound", b"deflateCopy", b"deflateEnd", b"deflateInit2_", b"deflateInit_", b"deflateParams",
    b"deflatePrime", b"deflateReset", b"deflateSetDictionary", b"deflateSetHeader", b"deflateTune", b"get_crc_table",
    b"gzbuffer", b"gzclose", b"gzdopen", b"gzeof", b"gzerror", b"gzflush", b"gzgets", b"gzopen", b"gzputs", b"gzread",
    b"gzrewind", b"gzseek", b"gztell", b"gzwrite", b"inflate", b"inflateBack", b"inflateBackEnd", b"inflateBackInit_",
    b"inflateCopy", b"inflateEnd", b"inflateGetHeader", b"inflateInit2_", b"inflateInit_", b"inflatePrime",
    b"inflateReset", b"inflateReset2", b"inflateSetDictionary", b"inflateSync", b"uncompress", b"uncompress2",
    b"zError", b"zlibCompileFlags", b"zlibVersion",
];

pub fn find(name: &[u8]) -> Option<u64> {
    static LIBRARY: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    if !NAMES.contains(&name) {
        return None;
    }
    let mut library = LIBRARY.load(Ordering::Acquire);
    if library.is_null() {
        const PATH: &CStr = c"/usr/lib/libz.1.dylib";
        // SAFETY: macOS's own library, RTLD_NOW and RTLD_LOCAL. Opened twice, it is the same one.
        library = unsafe { sys::dlopen(PATH.as_ptr(), 2 | 4) };
        LIBRARY.store(library, Ordering::Release);
    }
    let name = CString::new(name).ok()?;
    // SAFETY: an open library, and a name with its end.
    let at = if library.is_null() { std::ptr::null_mut() } else { unsafe { sys::dlsym(library, name.as_ptr()) } };
    (!at.is_null()).then_some(at.addr() as u64)
}
