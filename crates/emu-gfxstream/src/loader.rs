//! Loading the renderer's libraries and finding symbols in them: `dlopen`/`dlsym` on unix,
//! `LoadLibraryExW`/`GetProcAddress` on Windows. Handles are never closed: the renderer is
//! process-wide state with no teardown.
use std::ffi::{c_char, c_void};
use std::path::Path;

use crate::{Error, Result};

/// Loads the library at `path`. On unix `global` makes its symbols visible to libraries loaded
/// afterwards (how a preloaded dependency is found by soname or install name); Windows resolves
/// a DLL's imports by name against what is loaded already, so it has no such switch.
#[cfg(unix)]
pub(crate) fn open(path: &Path, global: bool) -> Result<*mut c_void> {
    let c =
        std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e| Error::Load(path.display().to_string(), e.to_string()))?;
    let mode = libc::RTLD_NOW | if global { libc::RTLD_GLOBAL } else { libc::RTLD_LOCAL };
    // SAFETY: valid NUL-terminated path; the handle is intentionally never closed.
    let h = unsafe { libc::dlopen(c.as_ptr(), mode) };
    if h.is_null() { Err(Error::Load(path.display().to_string(), dlerror())) } else { Ok(h) }
}

#[cfg(unix)]
fn dlerror() -> String {
    // SAFETY: dlerror returns a thread-local C string or null.
    unsafe {
        let e = libc::dlerror();
        if e.is_null() { "unknown error".into() } else { std::ffi::CStr::from_ptr(e).to_string_lossy().into_owned() }
    }
}

/// The address of `name` in the library `handle`, or null.
///
/// # Safety
/// `handle` is a live handle from [`open`] and `name` a NUL-terminated string.
#[cfg(unix)]
pub(crate) unsafe fn symbol(handle: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: the caller's contract.
    unsafe { libc::dlsym(handle, name) }
}

/// The flags for `LoadLibraryExW`: the DLL's own directory (so its bundled dependencies are
/// found beside it) and the system directories plus those added by `AddDllDirectory`, but never
/// the current directory or `PATH`, where a planted DLL of the same name would win.
#[cfg(windows)]
pub(crate) const SEARCH_FLAGS: u32 = windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR
    | windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;

/// `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR` needs an absolute path: a relative one is an error.
#[cfg(windows)]
pub(crate) fn open(path: &Path, _global: bool) -> Result<*mut c_void> {
    use std::os::windows::ffi::OsStrExt;
    let fail = |e: String| Error::Load(path.display().to_string(), e);
    let abs = std::path::absolute(path).map_err(|e| fail(e.to_string()))?;
    let wide: Vec<u16> = abs.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    if wide[..wide.len() - 1].contains(&0) {
        return Err(fail("path contains a NUL".into()));
    }
    // SAFETY: `wide` is NUL-terminated and outlives the call; no file handle is passed; the
    // module is intentionally never freed.
    let h = unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), SEARCH_FLAGS) };
    if h.is_null() { Err(fail(std::io::Error::last_os_error().to_string())) } else { Ok(h) }
}

/// The address of `name` in the module `handle`, or null.
///
/// # Safety
/// `handle` is a live handle from [`open`] and `name` a NUL-terminated string.
#[cfg(windows)]
pub(crate) unsafe fn symbol(handle: *mut c_void, name: *const c_char) -> *mut c_void {
    // SAFETY: the caller's contract; `name` is an ANSI export name.
    unsafe { windows_sys::Win32::System::LibraryLoader::GetProcAddress(handle, name.cast()) }
        .map_or(std::ptr::null_mut(), |f| f as *mut c_void)
}
