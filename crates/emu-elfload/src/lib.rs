//! Loads an Android library (ELF, arm64, bionic) into host ART on an Apple silicon Mac (#5573): maps the file,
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
//! - `thunk`: the instructions written at run time. No `unsafe`.
//! - `memory`: the image and the pages of run-time code.
//! - `library`, `exports`: one library, from its file to its functions, and what it gives to others. No `unsafe`.
//! - `loads`: which libraries are loaded, by `emu-libset`'s rules, and running their code.
//! - `dl`: Android's `dlopen` and its kin.
//! - `calls`: arguments that Android and Apple pass differently.
//! - `errno`, `quad`, `wide`: error numbers, `long double` and characters, as Android has them. No `unsafe`.
//! - `bionic`: Android's C library over the Mac's, name by name.
//! - `thread`, `jni`, `android`: what a library finds in place of Android's.
//! - `sys`: the system calls.
//!
//! What depends on arm64 is in `thunk`, `thread` and `jni`'s entry, and what depends on macOS in `sys`: x86-64 Linux
//! needs those, and its relocation types in `plan`.

// `LIBRARY` too, with what the build script made.
#[cfg(all(library, not(in_process)))]
include!(concat!(env!("OUT_DIR"), "/library.rs"));
/// The library for ART's process, a Mach-O one, or `None` on a host it isn't built for.
#[cfg(not(any(library, in_process)))]
pub const LIBRARY: Option<&[u8]> = None;

/// Says something on ART's standard error, where the caller of `host_app` reads it.
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
macro_rules! say {
    ($($t:tt)*) => { crate::said::line(format_args!("loader: {}", format_args!($($t)*))) };
}

#[cfg(any(in_process, test))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
#[forbid(unsafe_code)]
mod errno;
#[cfg(any(in_process, test))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
#[forbid(unsafe_code)]
mod exports;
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
mod thunk;
#[cfg(any(in_process, test))]
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
#[forbid(unsafe_code)]
mod wide;

#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
mod android;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
mod assets;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
#[allow(clippy::undocumented_unsafe_blocks, reason = "compiled C code calls these; the module says what it promises, once for all")]
mod bionic;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
mod bitmap;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
mod calls;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
mod dl;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
mod jni;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
#[forbid(unsafe_code)]
mod library;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
mod loads;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
mod looper;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
mod memory;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
mod said;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
mod sys;
#[cfg(all(any(in_process, test), target_os = "macos", target_arch = "aarch64"))]
mod thread;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
