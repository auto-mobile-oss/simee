//! The phone's own fonts, by the paths they have there. A library that draws its text itself reads `/system/etc/fonts.xml`
//! and then the files it names; those of the image are elsewhere on this host.

use std::ffi::{CStr, CString, c_char};
use std::sync::OnceLock;

use crate::jni::{Env, Object};

static FOLDER: OnceLock<CString> = OnceLock::new();

/// `Natives.systemFonts`: the folder with the fonts and their list.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_systemFonts(e: Env, _class: Object, folder: Object) {
    if let Some(folder) = e.text(folder) {
        // A second folder would be a mistake of simee's: the first one stays.
        let _ = FOLDER.set(folder);
    }
}

/// Where the file at a phone's `path` is, when it is a font or their list.
pub(super) unsafe fn file(path: *const c_char) -> Option<CString> {
    let folder = FOLDER.get()?;
    if path.is_null() {
        return None;
    }
    // SAFETY: a string, as every function that takes a path is given.
    let rest = unsafe { CStr::from_ptr(path) }.to_bytes().strip_prefix(b"/system/")?;
    let name = if rest == b"etc/fonts.xml" { &b"fonts.xml"[..] } else { rest.strip_prefix(b"fonts/")? };
    // One of that folder, and no way out of it.
    if name.is_empty() || name.contains(&b'/') {
        return None;
    }
    CString::new([folder.to_bytes(), b"/", name].concat()).ok()
}
