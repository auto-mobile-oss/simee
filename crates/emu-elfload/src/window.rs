//! `ANativeWindow`: a Surface that a library draws into by itself, in memory. simee.host.Surfaces has the Surface and what
//! was last drawn; the pixels being drawn are here.

use std::ffi::c_int;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};

use crate::calls::{ask, vm};
use crate::jni::{self, Env, Guest, Object};

/// `ANativeWindow`.
#[derive(Debug)]
pub struct Window {
    /// Surfaces' number for it.
    id: i64,
    count: AtomicU32,
    state: Mutex<State>,
}

/// A buffer's width, height and format, and in what a library asked for 0 where it asked for none.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shape {
    pub width: c_int,
    pub height: c_int,
    pub format: c_int,
}

#[derive(Debug, Default)]
struct State {
    asked: Shape,
    drawn: Shape,
    /// Kept from frame to frame: a library may draw only what changed.
    pixels: Vec<u64>,
    locked: bool,
}

/// `ANativeWindow_Buffer`.
#[repr(C)]
#[derive(Debug)]
pub struct Buffer {
    pub width: c_int,
    pub height: c_int,
    /// In pixels.
    pub stride: c_int,
    pub format: c_int,
    pub bits: *mut u64,
    reserved: [u32; 6],
}

/// `ARect`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub left: c_int,
    pub top: c_int,
    pub right: c_int,
    pub bottom: c_int,
}

const NO_WINDOW: c_int = -19;
const BAD: c_int = -22;
/// Not now: it is locked already, or isn't.
const NOT_NOW: c_int = -38;

/// The same Surface is the same window, by its number.
static ALL: Mutex<Vec<Kept>> = Mutex::new(Vec::new());
struct Kept(*mut Window);
// SAFETY: everything in a window may be used by any thread.
unsafe impl Send for Kept {}

/// Numbers that Java packed, as `int`s.
pub fn numbers(bytes: &[u8]) -> impl Iterator<Item = i32> + '_ {
    bytes.as_chunks().0.iter().map(|b| i32::from_le_bytes(*b))
}

/// What a method of Natives that answers bytes says.
pub fn told(e: Env, name: &std::ffi::CStr, signature: &std::ffi::CStr, arguments: &[i64]) -> Option<Vec<u8>> {
    let array = ask(e, name, signature, arguments)?;
    let bytes = e.bytes(array);
    e.drop_local(array);
    Some(bytes)
}

/// The window of a Surface or a SurfaceTexture, held once more; none for one that is gone, or that the framework's own code has.
pub fn of(e: Env, surface: Object) -> Option<*mut Window> {
    let bytes = told(e, c"windowOf", c"(Ljava/lang/Object;)[B", &[surface as i64])?;
    let id = i64::from_le_bytes(bytes.try_into().ok()?);
    let mut all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
    for w in all.iter() {
        // SAFETY: each in the list is there until its last holder takes it out, with the list held.
        let one = unsafe { &*w.0 };
        if one.id == id {
            one.count.fetch_add(1, Ordering::Relaxed);
            drop(all);
            done(e, id);
            return Some(w_pointer(one));
        }
    }
    let made = Box::into_raw(Box::new(Window { id, count: AtomicU32::new(1), state: Mutex::default() }));
    all.push(Kept(made));
    Some(made)
}

fn w_pointer(w: &Window) -> *mut Window {
    std::ptr::from_ref(w).cast_mut()
}

/// Gives back what `windowOf` held.
fn done(e: Env, id: i64) {
    ask(e, c"windowDone", c"(J)Ljava/lang/Object;", &[id]);
}

/// `ANativeWindow_fromSurface`: `env` is the library's.
pub unsafe extern "C" fn from_surface(env: *const Guest, surface: Object) -> *mut Window {
    if surface.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: an environment this loader gave the library.
    of(unsafe { (*env).real }, surface).unwrap_or(std::ptr::null_mut())
}

pub unsafe extern "C" fn to_surface(env: *const Guest, w: Option<&Window>) -> Object {
    let Some(w) = w else { return std::ptr::null_mut() };
    // SAFETY: an environment this loader gave the library.
    let e = unsafe { (*env).real };
    ask(e, c"windowSurface", c"(J)Landroid/view/Surface;", &[w.id]).unwrap_or(std::ptr::null_mut())
}

pub extern "C" fn acquire(w: &Window) {
    w.count.fetch_add(1, Ordering::Relaxed);
}

pub unsafe extern "C" fn release(w: *mut Window) {
    let mut all = ALL.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: one of `of`'s, which its caller still holds.
    let one = unsafe { &*w };
    if one.count.fetch_sub(1, Ordering::AcqRel) != 1 {
        return;
    }
    all.retain(|k| !std::ptr::eq(k.0, w));
    drop(all);
    // SAFETY: nobody holds it now, and it left the list.
    let last = unsafe { Box::from_raw(w) };
    if let Some(vm) = vm() {
        jni::here(vm, |e| done(e, last.id));
    }
}

fn state(w: &Window) -> std::sync::MutexGuard<'_, State> {
    w.state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The window's own shape; none once it is gone.
fn own(w: &Window) -> Option<Shape> {
    let bytes = jni::here(vm()?, |e| told(e, c"windowShape", c"(J)[B", &[w.id]))??;
    let mut n = numbers(&bytes);
    Some(Shape { width: n.next()?, height: n.next()?, format: n.next()? })
}

/// Android's own answers: the size stays the window's whatever was asked for, and the format is what was.
pub extern "C" fn width(w: &Window) -> c_int {
    own(w).map_or(NO_WINDOW, |s| s.width)
}
pub extern "C" fn height(w: &Window) -> c_int {
    own(w).map_or(NO_WINDOW, |s| s.height)
}
pub extern "C" fn format(w: &Window) -> c_int {
    let asked = state(w).asked.format;
    if asked != 0 { asked } else { own(w).map_or(NO_WINDOW, |s| s.format) }
}

pub extern "C" fn set_geometry(w: &Window, width: c_int, height: c_int, format: c_int) -> c_int {
    if (width == 0) != (height == 0) {
        return BAD;
    }
    state(w).asked = Shape { width, height, format };
    0
}

/// The bytes of a pixel, in the formats a library can draw itself.
fn pixel(format: c_int) -> Option<usize> {
    match format {
        // RGBA_8888, RGBX_8888 and RGB_565.
        1 | 2 => Some(4),
        4 => Some(2),
        _ => None,
    }
}

/// The 64-bit words a buffer of that shape takes; none for one that can't be.
pub fn words(s: Shape) -> Option<usize> {
    let (width, height) = (usize::try_from(s.width).ok()?, usize::try_from(s.height).ok()?);
    // As large as the largest texture of any phone.
    if !(1..=16384).contains(&width) || !(1..=16384).contains(&height) {
        return None;
    }
    Some((width * height * pixel(s.format)?).div_ceil(8))
}

pub unsafe extern "C" fn lock(w: &Window, to: *mut Buffer, dirty: *mut Rect) -> c_int {
    let mut s = state(w);
    if s.locked {
        return NOT_NOW;
    }
    let Some(own) = own(w) else { return NO_WINDOW };
    let asked = s.asked;
    let (width, height) = if asked.width != 0 { (asked.width, asked.height) } else { (own.width, own.height) };
    let shape = Shape { width, height, format: if asked.format != 0 { asked.format } else { own.format } };
    let Some(size) = words(shape) else { return BAD };
    let all = Rect { left: 0, top: 0, right: width, bottom: height };
    let fresh = s.drawn != shape;
    if fresh {
        s.pixels.clear();
        s.pixels.resize(size, 0);
        s.drawn = shape;
    }
    // SAFETY: the library's places for each, or null.
    unsafe {
        if let Some(dirty) = dirty.as_mut() {
            *dirty = if fresh { all } else { within(*dirty, all) };
        }
        if to.is_null() {
            return BAD;
        }
        to.write(Buffer { width, height, stride: width, format: shape.format, bits: s.pixels.as_mut_ptr(), reserved: [0; 6] });
    }
    s.locked = true;
    0
}

/// The part of `r` in `all`, or `all` when there is none.
pub fn within(r: Rect, all: Rect) -> Rect {
    let part =
        Rect { left: r.left.max(all.left), top: r.top.max(all.top), right: r.right.min(all.right), bottom: r.bottom.min(all.bottom) };
    if part.left < part.right && part.top < part.bottom { part } else { all }
}

pub extern "C" fn post(w: &Window) -> c_int {
    let mut s = state(w);
    if !s.locked {
        return NOT_NOW;
    }
    s.locked = false;
    let at = s.pixels.as_mut_ptr().cast();
    give(w, s.drawn, at);
    0
}

/// The size of the next picture; none once the window is gone.
#[cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code, reason = "OpenGL's surfaces ask, on the Mac"))]
pub fn size(w: &Window) -> Option<(c_int, c_int)> {
    let own = own(w)?;
    let asked = state(w).asked;
    let size = if asked.width != 0 { (asked.width, asked.height) } else { (own.width, own.height) };
    words(Shape { width: size.0, height: size.1, format: 1 }).map(|_| size)
}

/// Has these pixels, which fill that shape, be what the window shows. They are copied before this answers.
pub fn give(w: &Window, shape: Shape, at: *mut std::ffi::c_void) {
    let Some(vm) = vm() else { return };
    let Shape { width, height, format } = shape;
    let bytes = width as i64 * height as i64 * if format == 4 { 2 } else { 4 };
    jni::here(vm, |e| {
        let buffer = e.buffer(at, bytes);
        ask(
            e,
            c"windowGive",
            c"(JLjava/nio/ByteBuffer;III)Ljava/lang/Object;",
            &[w.id, buffer as i64, width.into(), height.into(), format.into()],
        );
        e.drop_local(buffer);
    });
}

/// How the picture is turned and which colors it has: as it is, and the usual ones.
pub extern "C" fn set_transform(_w: &Window, transform: c_int) -> c_int {
    if transform != 0 {
        say!("a library asked for its picture to be turned ({transform}): it is shown as it is");
    }
    0
}
pub extern "C" fn set_colors(_w: &Window, _colors: c_int) -> c_int {
    0
}
pub extern "C" fn colors(_w: &Window) -> c_int {
    0
}
pub extern "C" fn nothing_to_do(_w: &Window) {}
pub extern "C" fn set_rate(_w: &Window, _rate: f32, _compatibility: i8) -> c_int {
    0
}
pub extern "C" fn set_rate_when(_w: &Window, _rate: f32, _compatibility: i8, _when: i8) -> c_int {
    0
}
