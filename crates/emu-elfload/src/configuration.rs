//! `AConfiguration`: the phone's language, screen and keyboard, as a library reads them.

use std::ffi::{c_char, c_int, c_void};

use crate::calls::vm;
use crate::jni;
use crate::window::{numbers, told};

/// `AConfiguration`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Configuration {
    pub language: [c_char; 2],
    pub country: [c_char; 2],
    /// In the order of `Natives.configuration`.
    pub numbers: [c_int; NUMBERS],
}
pub const NUMBERS: usize = 19;

pub extern "C" fn new() -> *mut Configuration {
    Box::into_raw(Box::default())
}
pub unsafe extern "C" fn delete(c: *mut Configuration) {
    if !c.is_null() {
        // SAFETY: one of `new`'s, which the caller is done with.
        drop(unsafe { Box::from_raw(c) });
    }
}

pub fn read(bytes: &[u8]) -> Option<Configuration> {
    let (words, rest) = bytes.split_first_chunk::<4>()?;
    let [a, b, c, d] = words.map(|b| b as c_char);
    let mut all = numbers(rest);
    let mut of = [0; NUMBERS];
    for n in &mut of {
        *n = all.next()?;
    }
    Some(Configuration { language: [a, b], country: [c, d], numbers: of })
}

/// The app's: it has one asset manager's configuration at a time.
pub extern "C" fn from_assets(to: &mut Configuration, _assets: *const c_void) {
    let bytes = vm().and_then(|vm| jni::here(vm, |e| told(e, c"configuration", c"()[B", &[]))).flatten();
    if let Some(c) = bytes.and_then(|b| read(&b)) {
        *to = c;
    }
}
pub extern "C" fn copy(to: &mut Configuration, from: &Configuration) {
    *to = *from;
}
pub unsafe extern "C" fn language(c: &Configuration, to: *mut [c_char; 2]) {
    // SAFETY: the library's place for two letters.
    unsafe { to.write(c.language) };
}
pub unsafe extern "C" fn country(c: &Configuration, to: *mut [c_char; 2]) {
    // SAFETY: as above.
    unsafe { to.write(c.country) };
}
pub extern "C" fn number<const AT: usize>(c: &Configuration) -> c_int {
    c.numbers[AT]
}
