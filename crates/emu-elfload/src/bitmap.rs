//! `libjnigraphics.so`: a Java Bitmap's size and pixels. The host's Bitmap gives no address, so a library works on a copy,
//! which goes back when it unlocks them.

use std::ffi::{CStr, c_int, c_void};
use std::sync::{Mutex, PoisonError};

use crate::jni::{Env, Guest, Object};

/// `AndroidBitmapInfo`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: i32,
    flags: u32,
}

const BAD: c_int = -1;
const THROWN: c_int = -2;

/// A Bitmap whose pixels a library has: a global reference to it, and to the buffer around the copy.
struct Locked {
    bitmap: Object,
    buffer: Object,
    pixels: Vec<u64>,
    times: u32,
}
// SAFETY: global references are good in every thread.
unsafe impl Send for Locked {}
static LOCKED: Mutex<Vec<Locked>> = Mutex::new(Vec::new());

fn number(e: Env, bitmap: Object, name: &CStr) -> Option<u32> {
    let class = e.class_of(bitmap);
    let id = e.method(class, name.as_ptr(), c"()I".as_ptr());
    e.drop_local(class);
    let n = if id.is_null() { 0 } else { e.call_int(bitmap, id) };
    (!e.thrown()).then_some(n as u32)
}

/// ANDROID_BITMAP_FORMAT_: the config's name says which.
fn format(e: Env, bitmap: Object) -> Option<i32> {
    let class = e.class_of(bitmap);
    let id = e.method(class, c"getConfig".as_ptr(), c"()Landroid/graphics/Bitmap$Config;".as_ptr());
    let config = if id.is_null() { id } else { e.call_object(bitmap, id, &[]) };
    e.drop_local(class);
    if e.thrown() {
        return None;
    }
    if config.is_null() {
        return Some(0);
    }
    let class = e.class_of(config);
    let id = e.method(class, c"name".as_ptr(), c"()Ljava/lang/String;".as_ptr());
    let name = e.call_object(config, id, &[]);
    let text = e.text(name)?;
    for o in [class, config, name] {
        e.drop_local(o);
    }
    Some(match text.to_bytes() {
        b"ARGB_8888" => 1,
        b"RGB_565" => 4,
        b"ARGB_4444" => 7,
        b"ALPHA_8" => 8,
        b"RGBA_F16" => 9,
        b"RGBA_1010102" => 10,
        _ => 0,
    })
}

fn info(e: Env, bitmap: Object) -> Option<Info> {
    let stride = number(e, bitmap, c"getRowBytes")?;
    let (width, height) = (number(e, bitmap, c"getWidth")?, number(e, bitmap, c"getHeight")?);
    // Premultiplied, as every Bitmap is unless its app says otherwise.
    Some(Info { width, height, stride, format: format(e, bitmap)?, flags: 0 })
}

pub unsafe extern "C" fn get_info(env: *const Guest, bitmap: Object, to: *mut Info) -> c_int {
    if env.is_null() || bitmap.is_null() {
        return BAD;
    }
    // SAFETY: the environment this loader gave, and room for one.
    unsafe {
        let Some(i) = info((*env).real, bitmap) else { return THROWN };
        if !to.is_null() {
            to.write(i);
        }
    }
    0
}

/// `copyPixelsToBuffer` or `copyPixelsFromBuffer`, from the buffer's start.
fn copy(e: Env, name: &CStr, bitmap: Object, buffer: Object) -> bool {
    for (of, name, signature, given) in
        [(buffer, c"rewind", c"()Ljava/nio/Buffer;", &[][..]), (bitmap, name, c"(Ljava/nio/Buffer;)V", &[buffer][..])]
    {
        let class = e.class_of(of);
        let id = e.method(class, name.as_ptr(), signature.as_ptr());
        e.drop_local(class);
        if id.is_null() {
            return false;
        }
        if given.is_empty() {
            e.drop_local(e.call_object(of, id, given));
        } else {
            e.call_void_with(of, id, given);
        }
        if e.thrown() {
            return false;
        }
    }
    true
}

/// A copy of the pixels, and the buffer around it. `None` with an exception pending.
fn read(e: Env, bitmap: Object) -> Option<(Info, Vec<u64>, Object)> {
    let i = info(e, bitmap)?;
    let size = i.stride as usize * i.height as usize;
    let mut pixels = vec![0u64; size.div_ceil(8)];
    let made = e.buffer(pixels.as_mut_ptr().cast(), size as i64);
    (!made.is_null() && copy(e, c"copyPixelsToBuffer", bitmap, made)).then_some((i, pixels, made))
}

/// A Bitmap's size and a copy of its pixels.
#[cfg_attr(
    not(all(target_os = "macos", target_arch = "aarch64")),
    allow(dead_code, reason = "OpenGL's Java classes copy a Bitmap, on the Mac")
)]
pub fn copied(e: Env, bitmap: Object) -> Option<(Info, Vec<u64>)> {
    let (info, pixels, buffer) = read(e, bitmap)?;
    e.drop_local(buffer);
    Some((info, pixels))
}

pub unsafe extern "C" fn lock(env: *const Guest, bitmap: Object, to: *mut *mut c_void) -> c_int {
    if env.is_null() || bitmap.is_null() {
        return BAD;
    }
    // SAFETY: the environment this loader gave.
    let e = unsafe { (*env).real };
    let answer = |pixels: &mut Vec<u64>| {
        if !to.is_null() {
            // SAFETY: room for one address.
            unsafe { to.write(pixels.as_mut_ptr().cast()) };
        }
    };
    let mut all = LOCKED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(l) = all.iter_mut().find(|l| e.same(l.bitmap, bitmap)) {
        l.times += 1;
        answer(&mut l.pixels);
        return 0;
    }
    let Some((_, mut pixels, made)) = read(e, bitmap) else { return THROWN };
    answer(&mut pixels);
    all.push(Locked { bitmap: e.global(bitmap), buffer: e.global(made), pixels, times: 1 });
    e.drop_local(made);
    0
}

pub unsafe extern "C" fn unlock(env: *const Guest, bitmap: Object) -> c_int {
    if env.is_null() || bitmap.is_null() {
        return BAD;
    }
    // SAFETY: the environment this loader gave.
    let e = unsafe { (*env).real };
    let mut all = LOCKED.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(at) = all.iter().position(|l| e.same(l.bitmap, bitmap)) else { return BAD };
    all[at].times -= 1;
    if all[at].times != 0 {
        return 0;
    }
    let l = all.swap_remove(at);
    // An immutable one takes nothing back, and a library may only have read it.
    if !copy(e, c"copyPixelsFromBuffer", l.bitmap, l.buffer) {
        e.clear();
    }
    e.drop_global(l.bitmap);
    e.drop_global(l.buffer);
    0
}
