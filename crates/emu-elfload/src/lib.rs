//! Loads an Android library (ELF, bionic) into host ART, arm64 on an Apple silicon Mac and x86-64 on x86-64 Linux (#5573): maps the file,
//! relocates it, binds its imports, points its reads of Android's thread pointer at a block of its own, and gives it
//! a JNI environment of its own. `System.loadLibrary` ends in `Runtime.nativeLoad`, which it takes over.
//!
//! This crate is compiled twice. For ART's process, `build.rs` makes a library of it (`--cfg in_process`), whose one
//! entry is `Java_simee_host_Natives_loader`. For `simee`, it is that library's bytes, [`LIBRARY`].
//!
//! # What keeps a file from doing harm before its code runs
//!
//! Every number the file holds is read and judged by `emu-elfmath`, which Lean proofs cover (docs/verification.md).
//! What it accepts comes back as a type only it can make (`Slot`, `Function`, `Site`, `Pages`, ...), and `memory`,
//! which holds the image, asks for one before each unsafe step. The other modules' `unsafe` never sees a number of
//! the file: it is the JNI calls, the entries in assembly, and calling what `memory` says is code.
//!
//! - `plan`: the file's headers and tables, from its bytes. No `unsafe`.
//! - `arch`: what depends on the CPU: the entries in assembly, `calls`' arguments, and `thunk`, the instructions written at
//!   run time (no `unsafe`).
//! - `os`: what depends on the operating system: `sys`, the system calls, and `errno`, the error numbers (no `unsafe`).
//! - `memory`: the image and the pages of run-time code.
//! - `library`, `exports`: one library, from its file to its functions, and what it gives to others. No `unsafe`.
//! - `loads`: which libraries are loaded, by `emu-libset`'s rules, and running their code.
//! - `dl`: Android's `dlopen` and its kin.
//! - `quad`, `wide`: `long double` and characters, as Android has them. No `unsafe`.
//! - `bionic`: Android's C library over the Mac's, name by name.
//! - `thread`, `jni`, `android`: what a library finds in place of Android's.
//!
//! What depends on arm64 is in `arch` (`memory`'s rewriting of the thread pointer's reads is not yet),
//! and what depends on macOS in `os`: x86-64 Linux needs those, and its relocation types in `plan`.

// `LIBRARY` too, with what the build script made.
#[cfg(all(library, not(in_process)))]
include!(concat!(env!("OUT_DIR"), "/library.rs"));
/// The library for ART's process (a Mach-O one on a Mac, an ELF one on x86-64 Linux), or `None` on a host it isn't built for.
#[cfg(not(any(library, in_process)))]
pub const LIBRARY: Option<&[u8]> = None;

/// Says something on ART's standard error, where the caller of `host_app` reads it.
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
macro_rules! say {
    ($($t:tt)*) => { crate::said::line(format_args!("loader: {}", format_args!($($t)*))) };
}

#[cfg(any(in_process, test))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
mod arch;
#[cfg(test)]
mod lock;
#[cfg(any(in_process, test))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
mod os;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
use arch::arm64::thunk;
#[cfg(all(any(in_process, test), target_os = "linux", target_arch = "x86_64"))]
use arch::x86_64::thunk;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
use os::host::sys;
#[cfg(all(any(in_process, test), target_os = "linux", target_arch = "x86_64"))]
use os::linux::{bionic, thread};
#[cfg(any(in_process, test))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
#[forbid(unsafe_code)]
mod errno;
#[cfg(any(in_process, test))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
#[forbid(unsafe_code)]
mod exports;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
#[cfg_attr(not(in_process), allow(dead_code))]
#[forbid(unsafe_code)]
mod names;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
#[cfg_attr(not(in_process), allow(dead_code))]
mod network;
#[cfg(any(in_process, test))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
mod phone_files;
#[cfg(any(in_process, test))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
#[forbid(unsafe_code)]
mod plan;
#[cfg(any(in_process, test))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
#[forbid(unsafe_code)]
mod quad;
#[cfg(any(in_process, test))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
#[forbid(unsafe_code)]
mod tmpname;
#[cfg(any(in_process, test))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
#[forbid(unsafe_code)]
mod wide;

#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
#[cfg_attr(not(in_process), allow(dead_code))]
mod activity;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod android;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod assets;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod audio;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
#[allow(clippy::undocumented_unsafe_blocks, reason = "compiled C code calls these; the module says what it promises, once for all")]
mod bionic;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod bitmap;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod calls;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod camera;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod configuration;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod dl;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod film;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod gl;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod input;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod java_gl;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod jni;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
#[forbid(unsafe_code)]
mod library;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod loads;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod looper;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod memory;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod ndk;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod opensl;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod opensl_ids;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod said;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
mod thread;
#[cfg(all(
    any(in_process, test),
    any(all(target_os = "macos", target_arch = "aarch64"), all(target_os = "linux", target_arch = "x86_64"))
))]
mod window;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
