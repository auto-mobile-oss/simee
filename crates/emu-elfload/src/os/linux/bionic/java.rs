//! The natives of `simee.host.Natives` that the program's Kotlin half calls on a host with this loader, and what each
//! answers on Linux: the Mac has none of `/proc` or of a phone's fonts, and this host has them or has no use for them.

use std::ffi::c_int;

use crate::jni::{Env, Object};
use crate::sys;

/// `Natives.threadId`, for `android.os.Process.myTid`.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_threadId(_e: Env, _class: Object) -> c_int {
    // SAFETY: takes nothing and can't fail.
    unsafe { sys::gettid() }
}

/// `Natives.proc(path)`: a file of `/proc` that this host has none of, open, or -1 when it is none. A Linux host has them all.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_proc(_e: Env, _class: Object, _path: Object) -> c_int {
    -1
}

/// `Natives.systemFonts(folder)`: where the phone's fonts are, for a library that opens one by its path on a phone
/// (`files.rs`).
#[cfg_attr(in_process, unsafe(no_mangle))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_systemFonts(e: Env, _class: Object, folder: Object) {
    if let Some(folder) = e.text(folder) {
        crate::phone_files::set_folder(folder);
    }
}
