//! The files of `/proc` that libraries read about their own process and the phone, made when one is opened: a Mac has none.

use std::ffi::{CStr, c_char, c_int};
use std::fmt::Write as _;

use crate::jni::{Env, Object};
use crate::{loads, sys};

/// What `/proc/meminfo` says of the phone the framework tells of too: 8 GB, half of it free ([`super::process::sysinfo`]).
const MEMORY: &str = "MemTotal:        8388608 kB\nMemFree:         2097152 kB\nMemAvailable:    4194304 kB\nBuffers:               0 kB\n\
    Cached:          2097152 kB\nSwapCached:            0 kB\nSwapTotal:             0 kB\nSwapFree:              0 kB\n";

/// Which part of a library's file is at an address, if one is.
fn part(all: &[(u64, &[[u64; 7]], &str)], at: usize) -> Option<(u64, String)> {
    all.iter().find_map(|(base, headers, path)| {
        let inside = (at as u64).checked_sub(*base)?;
        // PT_LOAD: its kind, its place in the file and in memory, and its size there.
        let h = headers.iter().find(|h| h[0] as u32 == 1 && inside >= h[2] & !0xfff && inside - (h[2] & !0xfff) < h[5] + (h[2] & 0xfff))?;
        Some(((h[1] & !0xfff) + inside - (h[2] & !0xfff), (*path).to_owned()))
    })
}

/// `/proc/self/maps`: every mapping of the process, and the names of the app's libraries. With `sizes`, `smaps`: how large
/// each is, as far as a Mac knows.
fn maps(sizes: bool) -> String {
    let (loaded, _) = loads::every();
    let all: Vec<_> = loaded.iter().map(|l| &l.library).map(|l| (l.exports.base, &*l.headers, l.path.to_str().unwrap_or(""))).collect();
    let (mut text, mut at) = (String::new(), 0);
    while let Some((start, end, protection, pages)) = sys::resident(at) {
        let has = |bit: c_int, c: char| if protection & bit == 0 { '-' } else { c };
        let (offset, path) = part(&all, start).unwrap_or_default();
        let line = format!("{start:x}-{end:x} {}{}{}p {offset:08x} 00:00 0", has(1, 'r'), has(2, 'w'), has(4, 'x'));
        let _ = if path.is_empty() { writeln!(text, "{line} ") } else { writeln!(text, "{line:<73}{path}") };
        if sizes {
            let size = (end - start) / 1024;
            let _ =
                writeln!(text, "Size: {size:>18} kB\nKernelPageSize: {:>8} kB\nMMUPageSize: {:>11} kB\nRss: {:>19} kB", 16, 16, pages * 16);
        }
        if end <= at {
            break;
        }
        at = end;
    }
    text
}

/// The file of `/proc` with that path, open; `None` when it is no such file. `flags` are Android's.
pub(crate) unsafe fn open(path: *const c_char, flags: c_int) -> Option<c_int> {
    if path.is_null() || flags & 3 != 0 {
        return None;
    }
    // SAFETY: a string, as `open` takes it.
    let name = unsafe { CStr::from_ptr(path) }.to_str().ok()?.strip_prefix("/proc/")?;
    let text = if name == "meminfo" {
        MEMORY.to_owned()
    } else {
        let (who, file) = name.split_once('/')?;
        if !matches!(file, "maps" | "smaps") || who != "self" && who != std::process::id().to_string() {
            return None;
        }
        maps(file == "smaps")
    };
    // SAFETY: a new file of this function's own, and bytes with their number.
    unsafe {
        // MFD_CLOEXEC, for O_CLOEXEC.
        let file = super::process::memfd_create(path, u32::from(flags & 0x8_0000 != 0));
        if file < 0 {
            return Some(file);
        }
        let mut left = text.as_bytes();
        while !left.is_empty() {
            let n = sys::write(file, left.as_ptr().cast(), left.len());
            if n <= 0 {
                super::put(n);
                sys::close(file);
                return Some(-1);
            }
            left = &left[n as usize..];
        }
        sys::lseek(file, 0, 0);
        Some(file)
    }
}

/// The same for Java's files: -1 when there is none. O_CLOEXEC, as libcore opens all of its own.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_proc(e: Env, _class: Object, path: Object) -> c_int {
    let Some(path) = e.text(path) else { return -1 };
    // SAFETY: a string that ends.
    unsafe { open(path.as_ptr(), 0x8_0000) }.unwrap_or(-1)
}
