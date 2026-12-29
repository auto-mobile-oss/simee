//! The pictures of a `SurfaceTexture` as a texture of the app's own OpenGL (`updateTexImage`). Android's code shares the memory of
//! each picture with the texture; here an `EGLImage` for each SurfaceTexture has a copy of the last one. The app's texture
//! is made of that image. Nothing else stays in the app's context: what
//! copies a picture is a texture for that time alone, so a SurfaceTexture may end on any thread, and go to another context.

use std::ffi::{c_int, c_void};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::jni::{Env, Object};
use crate::{bitmap, gl};

const EXTERNAL: u32 = 0x8d65;

/// What an image has room for: width, height, and OpenGL's names for a pixel's colors and their type.
type Shape = (c_int, c_int, u32, u32);

struct Film {
    id: i64,
    shape: Shape,
    /// The `EGLImage`.
    image: usize,
}

static ALL: Mutex<Vec<Film>> = Mutex::new(Vec::new());
fn all() -> MutexGuard<'static, Vec<Film>> {
    ALL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `Natives.glContext`.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[cfg_attr(not(in_process), allow(dead_code))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_glContext(_e: Env, _class: Object) -> i64 {
    gl::context_now() as i64
}

/// `Natives.film`.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[cfg_attr(not(in_process), allow(dead_code))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_film(e: Env, _class: Object, id: i64, name: c_int, picture: Object, opaque: u8) {
    let mut all = all();
    if !picture.is_null()
        && let Some((shape, mut pixels)) = pixels(e, picture)
    {
        if opaque != 0 && shape.3 == gl::UNSIGNED_BYTE {
            covering(&mut pixels);
        }
        if let Some(f) = all.iter().find(|f| f.id == id && f.shape == shape) {
            gl::fill(f.image as *mut c_void, shape, &pixels);
        } else {
            let image = gl::image_of(shape, &pixels);
            if image.is_null() {
                say!("a SurfaceTexture's picture of {} x {} was not made a texture: {:#x}", shape.0, shape.1, gl::egl_error());
            } else {
                let made = Film { id, shape, image: image as usize };
                match all.iter_mut().find(|f| f.id == id) {
                    Some(f) => gl::destroy_image(std::mem::replace(f, made).image as *mut c_void),
                    None => all.push(made),
                }
            }
        }
    }
    // Android leaves it bound, with a new picture or without.
    gl::bind(EXTERNAL, name as u32);
    if let Some(f) = all.iter().find(|f| f.id == id) {
        gl::made_of(EXTERNAL, f.image as *mut c_void);
    }
}

/// `Natives.filmless`.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[cfg_attr(not(in_process), allow(dead_code))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_filmless(_e: Env, _class: Object, name: c_int) {
    gl::delete(name as u32);
}

/// `Natives.filmGone`. The app's texture keeps its last picture, as on Android.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[cfg_attr(not(in_process), allow(dead_code))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_filmGone(_e: Env, _class: Object, id: i64) {
    let mut all = all();
    if let Some(at) = all.iter().position(|f| f.id == id) {
        gl::destroy_image(all.swap_remove(at).image as *mut c_void);
    }
}

/// A Bitmap's pixels as OpenGL takes them, row on row with nothing between.
fn pixels(e: Env, picture: Object) -> Option<(Shape, Vec<u8>)> {
    let (info, words) = bitmap::copied(e, picture)?;
    let (colors, kind, each) = match info.format {
        1 => (0x1908, gl::UNSIGNED_BYTE, 4),
        4 => (0x1907, 0x8363, 2),
        _ => return None,
    };
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_ne_bytes()).collect();
    let packed = rows(bytes, info.stride as usize, info.width as usize * each, info.height as usize);
    Some(((info.width.cast_signed(), info.height.cast_signed(), colors, kind), packed))
}

/// The first `row` bytes of each `stride`.
pub fn rows(mut bytes: Vec<u8>, stride: usize, row: usize, height: usize) -> Vec<u8> {
    if stride > row {
        for y in 1..height {
            bytes.copy_within(y * stride..y * stride + row, y * row);
        }
    }
    bytes.truncate(row * height);
    bytes
}

/// Makes every pixel of four bytes one that nothing shows through.
pub fn covering(pixels: &mut [u8]) {
    pixels.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
}
