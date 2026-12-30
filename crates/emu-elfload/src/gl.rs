//! OpenGL ES and EGL: the ones simee's renderer comes with (ANGLE), drawing in software, so that an app's code reaches no
//! GPU. A window is an image in memory here (window.rs), so an EGL surface of one is drawn off screen, and copied to it
//! when it is swapped.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::jni::{Env, Object};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use crate::memory::Thunks;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use crate::thunk;
use crate::window::{self, Shape, Window};

type P = *mut c_void;
type Attributes = *const c_int;

/// The folder with ANGLE's two libraries.
static FOLDER: OnceLock<CString> = OnceLock::new();

/// `Natives.openGl`.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[cfg_attr(not(in_process), allow(dead_code))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_openGl(e: Env, _class: Object, folder: Object) {
    if let Some(folder) = e.text(folder) {
        // A second folder would be a mistake of simee's: the first one stays.
        let _ = FOLDER.set(folder);
    }
}

/// ANGLE's libraries, opened when an app first asks for a function of theirs.
fn libraries() -> Option<&'static [usize; 2]> {
    static BOTH: OnceLock<Option<[usize; 2]>> = OnceLock::new();
    BOTH.get_or_init(|| {
        let folder = FOLDER.get()?;
        let open = |name: &CStr| {
            let path = CString::new([folder.to_bytes(), b"/", name.to_bytes()].concat()).ok()?;
            // SAFETY: a path; now, and for itself alone.
            let library = unsafe { crate::sys::dlopen(path.as_ptr(), crate::sys::NOW_LOCAL) };
            if library.is_null() {
                // SAFETY: a string that stays until this thread's next call of `dlopen` or `dlsym`, or null.
                let why = unsafe { crate::sys::dlerror() };
                // SAFETY: as above, when it is not null.
                let why = if why.is_null() { None } else { Some(unsafe { CStr::from_ptr(why) }) };
                say!("{}: not opened: {}", path.to_string_lossy(), why.map_or("no reason given".into(), CStr::to_string_lossy));
            }
            (!library.is_null()).then_some(library as usize)
        };
        let (v2, egl) = if cfg!(target_os = "macos") { (c"libGLESv2.dylib", c"libEGL.dylib") } else { (c"libGLESv2.so", c"libEGL.so") };
        Some([open(v2)?, open(egl)?])
    })
    .as_ref()
}

fn host(name: &CStr) -> Option<u64> {
    let of = usize::from(name.to_bytes().starts_with(b"egl"));
    // SAFETY: a library that is open, and a name.
    let at = unsafe { crate::sys::dlsym(libraries()?[of] as P, name.as_ptr()) };
    (!at.is_null()).then_some(at as u64)
}

/// One of ANGLE's functions, of a type that its header gives it.
macro_rules! host {
    ($name:literal: fn($($t:ty),*) $(-> $r:ty)?) => {{
        static AT: AtomicUsize = AtomicUsize::new(0);
        let mut at = AT.load(Ordering::Relaxed);
        if at == 0 {
            // Every caller here is one of `find`'s answers, so the libraries are open; these names are in each ANGLE.
            at = host($name).map_or_else(|| crate::sys::end(), |a| a as usize);
            AT.store(at, Ordering::Relaxed);
        }
        // SAFETY: what the header says.
        #[allow(unused_unsafe, reason = "most callers are in a block of their own")]
        let f = unsafe { std::mem::transmute::<usize, unsafe extern "C" fn($($t),*) $(-> $r)?>(at) };
        f
    }};
}

// Android's arguments of a function that has more than the registers hold, and those of one byte, differ from Apple's: the
// Mac's wrappers below. x86-64's System V convention is the same on both sides (each argument past the registers takes
// eight bytes of the stack, and clang's callers extend a byte to 32 bits, as clang's callees count on), so on Linux what a
// library calls is ANGLE's own function.

/// Functions with more arguments than there are registers: Android gives each of the others eight bytes, Apple its size.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
macro_rules! unpacked {
    ($($f:ident $name:literal ($($r:ident)*; $($s:ident $t:ty),*);)*) => { $(
        extern "C" fn $f($($r: i64,)* $($s: i64),*) {
            // SAFETY: the library's own arguments, each in its place.
            unsafe { host!($name: fn($(unpacked!(@ $r),)* $($t),*))($($r,)* $($s as $t),*) }
        }
    )* };
    (@ $r:ident) => { i64 };
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
unpacked! {
    blit c"glBlitFramebuffer" (a b c d e f g h; i i32, j i32);
    blit_angle c"glBlitFramebufferANGLE" (a b c d e f g h; i i32, j i32);
    compressed_part c"glCompressedTexSubImage3D" (a b c d e f g h; i i32, j i32, k i64);
    compressed_part_oes c"glCompressedTexSubImage3DOES" (a b c d e f g h; i i32, j i32, k i64);
    copy_image c"glCopyImageSubData" (a b c d e f g h; i i32, j i32, k i32, l i32, m i32, n i32, o i32);
    copy_image_ext c"glCopyImageSubDataEXT" (a b c d e f g h; i i32, j i32, k i32, l i32, m i32, n i32, o i32);
    copy_image_oes c"glCopyImageSubDataOES" (a b c d e f g h; i i32, j i32, k i32, l i32, m i32, n i32, o i32);
    copy_part c"glCopyTexSubImage3D" (a b c d e f g h; i i32);
    copy_part_oes c"glCopyTexSubImage3DOES" (a b c d e f g h; i i32);
    image c"glTexImage3D" (a b c d e f g h; i i32, j i64);
    image_oes c"glTexImage3DOES" (a b c d e f g h; i i32, j i64);
    part c"glTexSubImage3D" (a b c d e f g h; i i32, j i32, k i64);
    part_oes c"glTexSubImage3DOES" (a b c d e f g h; i i32, j i32, k i64);
}

/// The registers with an argument of one byte. Apple's code counts on its caller to have extended it, and Android's
/// callers don't.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn bytes(name: &[u8]) -> &'static [u32] {
    let starts = |s: &[u8]| name.starts_with(s);
    match name {
        b"glColorMask" => &[0, 1, 2, 3],
        // The first argument is a float, in a register of the others.
        b"glDepthMask" | b"glSampleCoverage" => &[0],
        b"glSampleCoveragex" | b"glSampleCoveragexOES" | b"glRasterSamplesEXT" => &[1],
        b"glColor4ub" => &[0, 1, 2, 3],
        b"glBindImageTexture" | b"glVertexAttribPointer" | b"glVertexAttribFormat" => &[3],
        b"glSelectPerfMonitorCountersAMD" => &[1],
        _ if starts(b"glColorMaski") => &[1, 2, 3, 4],
        _ if starts(b"glDebugMessageControl") => &[5],
        _ if starts(b"glProgramUniformMatrix") => &[3],
        _ if starts(b"glUniformMatrix") => &[2],
        _ if starts(b"glTex") && name.windows(13).any(|w| w == b"2DMultisample") => &[5],
        _ if starts(b"glTex") && name.windows(13).any(|w| w == b"3DMultisample") => &[6],
        _ => &[],
    }
}

/// What a library that asks for this name of EGL or OpenGL ES gets.
pub fn find(name: &CStr) -> Option<u64> {
    let bytes_of = name.to_bytes();
    if !(bytes_of.starts_with(b"egl") || bytes_of.starts_with(b"gl"))
        || !bytes_of.get(if bytes_of[0] == b'e' { 3 } else { 2 }).is_some_and(u8::is_ascii_uppercase)
    {
        return None;
    }
    // ANGLE's own, which no phone's driver has.
    if bytes_of.ends_with(b"RobustANGLE") {
        return None;
    }
    let at = host(name)?;
    macro_rules! own {
        ($($n:literal => $f:expr,)*) => { match bytes_of { $($n => Some($f as *const () as u64),)* _ => None } };
    }
    let own = own! {
        b"eglGetDisplay" => get_display, b"eglGetPlatformDisplay" => platform_display, b"eglGetPlatformDisplayEXT" => platform_display,
        b"eglGetProcAddress" => proc_address, b"eglGetError" => error, b"eglChooseConfig" => choose_config,
        b"eglGetConfigAttrib" => config_attribute, b"eglCreateWindowSurface" => create_window,
        b"eglCreatePlatformWindowSurface" => create_platform_window, b"eglCreatePlatformWindowSurfaceEXT" => create_platform_window_ext,
        b"eglDestroySurface" => destroy_surface, b"eglMakeCurrent" => make_current, b"eglGetCurrentSurface" => current_surface,
        b"eglQuerySurface" => query_surface, b"eglSurfaceAttrib" => surface_attribute, b"eglSwapBuffers" => swap,
        b"eglSwapBuffersWithDamageKHR" => swap_damaged, b"eglSwapBuffersWithDamageEXT" => swap_damaged,
        b"eglSwapInterval" => swap_interval, b"eglPresentationTimeANDROID" => presentation_time,
        b"eglBindTexImage" => bind_image, b"eglReleaseTexImage" => release_image,
    };
    // The functions whose arguments Apple's convention passes another way than Android's.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let own = own.or(own! {
        b"glBlitFramebuffer" => blit, b"glBlitFramebufferANGLE" => blit_angle,
        b"glCompressedTexSubImage3D" => compressed_part, b"glCompressedTexSubImage3DOES" => compressed_part_oes,
        b"glCopyImageSubData" => copy_image, b"glCopyImageSubDataEXT" => copy_image_ext, b"glCopyImageSubDataOES" => copy_image_oes,
        b"glCopyTexSubImage3D" => copy_part, b"glCopyTexSubImage3DOES" => copy_part_oes,
        b"glTexImage3D" => image, b"glTexImage3DOES" => image_oes, b"glTexSubImage3D" => part, b"glTexSubImage3DOES" => part_oes,
    });
    if own.is_some() {
        return own;
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        let narrow = bytes(bytes_of);
        if !narrow.is_empty() {
            return extended(name, narrow, at);
        }
    }
    Some(at)
}

/// `to`, called with the bytes in these registers extended.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn extended(name: &CStr, registers: &[u32], to: u64) -> Option<u64> {
    static MADE: Mutex<Vec<(CString, u64)>> = Mutex::new(Vec::new());
    let mut made = MADE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(m) = made.iter().find(|m| m.0.as_c_str() == name) {
        return Some(m.1);
    }
    let code = thunk::extended(registers, to);
    let mut area = Thunks::new(code.len())?;
    let at = area.push(&code)?;
    // Code that stays: whoever asked keeps the address.
    std::mem::forget(area.finish().ok()?);
    made.push((name.to_owned(), at));
    Some(at)
}

/// The software one, whatever display is asked for: Android has one.
extern "C" fn get_display(_display: P) -> P {
    // EGL_PLATFORM_ANGLE_TYPE_ANGLE: Vulkan, whose device type is SwiftShader, which is a processor's.
    const SOFTWARE: [c_int; 5] = [0x3203, 0x3450, 0x3209, 0x3487, 0x3038];
    // With no window system: EGL_PLATFORM_ANGLE_NATIVE_PLATFORM_TYPE_ANGLE is EGL_PLATFORM_VULKAN_DISPLAY_MODE_HEADLESS_ANGLE
    // (EGL_ANGLE_vulkan_display). Where ANGLE has X11 behind its default it tries to reach a server, fails when `DISPLAY`
    // names one that isn't there, and has no configuration of a window's kind; this one has neither need.
    const HEADLESS: [c_int; 7] = [0x3203, 0x3450, 0x3209, 0x3487, 0x348f, 0x34a5, 0x3038];
    let get = |attributes: &[c_int]| {
        // SAFETY: a list that ends.
        unsafe { host!(c"eglGetPlatformDisplayEXT": fn(u32, P, Attributes) -> P)(0x3202, std::ptr::null_mut(), attributes.as_ptr()) }
    };
    if cfg!(target_os = "linux") {
        let display = get(&HEADLESS);
        if !display.is_null() {
            return display;
        }
        // An ANGLE that doesn't know the mode says EGL_BAD_ATTRIBUTE, and is asked again without it.
        egl_error();
    }
    get(&SOFTWARE)
}
extern "C" fn platform_display(_platform: u32, display: P, _attributes: P) -> P {
    get_display(display)
}

unsafe extern "C" fn proc_address(name: *const c_char) -> u64 {
    // SAFETY: a string, as EGL asks for.
    find(unsafe { CStr::from_ptr(name) }).unwrap_or(0)
}

/// The error of a function here, which ANGLE has no way to be told.
static ERROR: AtomicU32 = AtomicU32::new(0);
extern "C" fn error() -> u32 {
    match ERROR.swap(0, Ordering::Relaxed) {
        // SAFETY: takes nothing.
        0 => unsafe { host!(c"eglGetError": fn() -> u32)() },
        e => e,
    }
}

/// A list's pairs, up to its end.
unsafe fn pairs(list: Attributes) -> Vec<(c_int, c_int)> {
    let mut all = Vec::new();
    let mut at = list;
    // SAFETY: a list that ends with EGL_NONE, or none.
    while !at.is_null() && unsafe { *at } != 0x3038 {
        // SAFETY: as above: a value follows each name.
        all.push(unsafe { (*at, *at.add(1)) });
        // SAFETY: as above.
        at = unsafe { at.add(2) };
    }
    all
}
fn list(pairs: &[(c_int, c_int)]) -> Vec<c_int> {
    pairs.iter().flat_map(|p| [p.0, p.1]).chain([0x3038]).collect()
}

const SURFACE_TYPE: c_int = 0x3033;
const PBUFFER: c_int = 1;
const WINDOW: c_int = 4;

/// What to ask ANGLE for: a surface off screen where a window is wanted, and nothing that only Android's own has names for.
pub fn configuration(asked: &[(c_int, c_int)]) -> Vec<(c_int, c_int)> {
    let types = asked.iter().find(|p| p.0 == SURFACE_TYPE).map_or(WINDOW, |p| p.1);
    let types = if types == -1 {
        -1
    } else if types & WINDOW != 0 {
        types & !WINDOW | PBUFFER
    } else {
        types
    };
    // EGL_RECORDABLE_ANDROID and EGL_FRAMEBUFFER_TARGET_ANDROID: any may be.
    let kept = asked.iter().filter(|p| ![SURFACE_TYPE, 0x3142, 0x3147].contains(&p.0)).copied();
    kept.chain([(SURFACE_TYPE, types)]).collect()
}

unsafe extern "C" fn choose_config(display: P, asked: Attributes, to: *mut P, room: c_int, count: *mut c_int) -> u32 {
    // SAFETY: the library's list and places.
    unsafe {
        let asked = list(&configuration(&pairs(asked)));
        host!(c"eglChooseConfig": fn(P, Attributes, *mut P, c_int, *mut c_int) -> u32)(display, asked.as_ptr(), to, room, count)
    }
}

fn attribute(display: P, config: P, what: c_int) -> c_int {
    let mut value = 0;
    // SAFETY: a place for one.
    unsafe { host!(c"eglGetConfigAttrib": fn(P, P, c_int, *mut c_int) -> u32)(display, config, what, &mut value) };
    value
}
/// Android's number for a buffer with these bits of red, green, blue and alpha.
pub fn visual(bits: [c_int; 4]) -> c_int {
    match bits {
        [8, 8, 8, 0] => 2,
        [5, 6, 5, 0] => 4,
        [10, 10, 10, 2] => 43,
        [16, 16, 16, 16] => 22,
        _ => 1,
    }
}
fn bits(display: P, config: P) -> [c_int; 4] {
    [0x3024, 0x3023, 0x3022, 0x3021].map(|a| attribute(display, config, a))
}
unsafe extern "C" fn config_attribute(display: P, config: P, what: c_int, to: *mut c_int) -> u32 {
    // SAFETY: the library's place.
    unsafe {
        let done = host!(c"eglGetConfigAttrib": fn(P, P, c_int, *mut c_int) -> u32)(display, config, what, to);
        match what {
            SURFACE_TYPE if done != 0 && *to & PBUFFER != 0 => *to |= WINDOW,
            // EGL_NATIVE_VISUAL_ID, which apps give to ANativeWindow_setBuffersGeometry.
            0x302e if done != 0 => *to = visual(bits(display, config)),
            0x3142 | 0x3147 => {
                error();
                *to = 1;
                return 1;
            }
            _ => {}
        }
        done
    }
}

/// An EGL surface of a window.
struct Surface {
    display: P,
    config: P,
    asked: Vec<c_int>,
    window: *mut Window,
    state: Mutex<Drawn>,
}
struct Drawn {
    /// ANGLE's surface, off screen.
    own: P,
    size: (c_int, c_int),
    pixels: Vec<u64>,
    /// When the screen would take the next picture.
    next: Instant,
}

/// Those there are. A library's own pointers are only looked for here, never followed.
static ALL: Mutex<Vec<usize>> = Mutex::new(Vec::new());
fn all() -> std::sync::MutexGuard<'static, Vec<usize>> {
    ALL.lock().unwrap_or_else(PoisonError::into_inner)
}
fn ours(s: P) -> Option<&'static Surface> {
    // SAFETY: there until `destroy_surface` takes it out, after which EGL has the library not use it.
    all().contains(&(s as usize)).then(|| unsafe { &*s.cast::<Surface>() })
}
fn drawn(s: &Surface) -> std::sync::MutexGuard<'_, Drawn> {
    s.state.lock().unwrap_or_else(PoisonError::into_inner)
}
/// ANGLE's surface for what a library has.
fn own(s: P) -> P {
    ours(s).map_or(s, |s| drawn(s).own)
}

fn off_screen(display: P, config: P, asked: &[c_int], size: (c_int, c_int)) -> P {
    // EGL_WIDTH and EGL_HEIGHT.
    let mut with: Vec<c_int> = vec![0x3057, size.0, 0x3056, size.1];
    with.extend(asked);
    // SAFETY: a list that ends.
    unsafe { host!(c"eglCreatePbufferSurface": fn(P, P, Attributes) -> P)(display, config, with.as_ptr()) }
}

unsafe extern "C" fn create_window(display: P, config: P, window: *mut Window, asked: Attributes) -> P {
    // SAFETY: a window the library holds, or null.
    let Some((w, size)) = unsafe { window.as_ref() }.and_then(|w| Some((w, window::size(w)?))) else {
        ERROR.store(0x300b, Ordering::Relaxed);
        return std::ptr::null_mut();
    };
    // SAFETY: the library's list. EGL_RENDER_BUFFER is for windows alone.
    let asked: Vec<_> = unsafe { pairs(asked) }.into_iter().filter(|p| p.0 != 0x3086).collect();
    let asked = list(&asked);
    let own = off_screen(display, config, &asked, size);
    if own.is_null() {
        return own;
    }
    window::acquire(w);
    let state = Mutex::new(Drawn { own, size, pixels: Vec::new(), next: Instant::now() });
    let made = Box::into_raw(Box::new(Surface { display, config, asked, window, state }));
    all().push(made as usize);
    made.cast()
}
unsafe extern "C" fn create_platform_window(display: P, config: P, window: *mut Window, asked: *const isize) -> P {
    let mut narrow = Vec::new();
    // SAFETY: a list that ends, of longer numbers.
    unsafe {
        let mut at = asked;
        while !at.is_null() && *at != 0x3038 {
            narrow.push((*at as c_int, *at.add(1) as c_int));
            at = at.add(2);
        }
        create_window(display, config, window, list(&narrow).as_ptr())
    }
}
unsafe extern "C" fn create_platform_window_ext(display: P, config: P, window: *mut Window, asked: Attributes) -> P {
    // SAFETY: as the library gave them.
    unsafe { create_window(display, config, window, asked) }
}

type OnSurface = unsafe extern "C" fn(P, P) -> u32;
fn destroy_own(display: P, own: P) -> u32 {
    // SAFETY: ANGLE looks for it among its own.
    unsafe { (host!(c"eglDestroySurface": fn(P, P) -> u32) as OnSurface)(display, own) }
}
unsafe extern "C" fn destroy_surface(display: P, s: P) -> u32 {
    // Found and taken out in one go: two threads may destroy the same.
    let taken = {
        let mut all = all();
        all.iter().position(|&a| a == s as usize).map(|n| all.swap_remove(n))
    };
    if taken.is_none() {
        return destroy_own(display, s);
    }
    // SAFETY: `create_window` made it, and it just left the list. The window was held for it.
    let last = unsafe { Box::from_raw(s.cast::<Surface>()) };
    let done = destroy_own(display, drawn(&last).own);
    // SAFETY: as above.
    unsafe { window::release(last.window) };
    done
}

fn current(context: P, display: P, draw: P, read: P) -> u32 {
    // SAFETY: ANGLE looks for each among its own.
    unsafe { host!(c"eglMakeCurrent": fn(P, P, P, P) -> u32)(display, draw, read, context) }
}
fn context() -> P {
    // SAFETY: takes nothing.
    unsafe { host!(c"eglGetCurrentContext": fn() -> P)() }
}
fn surface_now(which: c_int) -> P {
    // SAFETY: a number.
    unsafe { host!(c"eglGetCurrentSurface": fn(c_int) -> P)(which) }
}
const DRAW: c_int = 0x3059;
const READ: c_int = 0x305a;

extern "C" fn make_current(display: P, draw: P, read: P, context: P) -> u32 {
    if let Some(s) = ours(draw) {
        fit(s, &mut drawn(s));
    }
    current(context, display, own(draw), own(read))
}
extern "C" fn current_surface(which: c_int) -> P {
    let now = surface_now(which);
    if now.is_null() {
        return now;
    }
    // SAFETY: what is in the list is there.
    all().iter().find(|&&a| drawn(unsafe { &*(a as *const Surface) }).own == now).map_or(now, |&a| a as P)
}

/// A window that has another size by now gets a surface of that size, as Android's does with its next picture.
fn fit(s: &Surface, d: &mut Drawn) {
    // SAFETY: the surface holds it.
    let Some(size) = window::size(unsafe { &*s.window }).filter(|z| *z != d.size) else { return };
    let new = off_screen(s.display, s.config, &s.asked, size);
    if new.is_null() {
        // The old one draws on, and is shown larger or smaller.
        error();
        return;
    }
    let was = std::mem::replace(&mut d.own, new);
    d.size = size;
    let (draw, read) = (surface_now(DRAW), surface_now(READ));
    if draw == was || read == was {
        let now = |s| if s == was { new } else { s };
        current(context(), s.display, now(draw), now(read));
    }
    destroy_own(s.display, was);
}

unsafe extern "C" fn query_surface(display: P, s: P, what: c_int, to: *mut c_int) -> u32 {
    // SAFETY: the library's place.
    unsafe { host!(c"eglQuerySurface": fn(P, P, c_int, *mut c_int) -> u32)(display, own(s), what, to) }
}
extern "C" fn surface_attribute(display: P, s: P, what: c_int, value: c_int) -> u32 {
    if ours(s).is_some() {
        // What becomes of a window's picture after it is shown, and its times: nothing to do.
        return 1;
    }
    // SAFETY: numbers, and a surface that ANGLE looks for.
    unsafe { host!(c"eglSurfaceAttrib": fn(P, P, c_int, c_int) -> u32)(display, s, what, value) }
}
extern "C" fn bind_image(display: P, s: P, buffer: c_int) -> u32 {
    // SAFETY: as above.
    unsafe { host!(c"eglBindTexImage": fn(P, P, c_int) -> u32)(display, own(s), buffer) }
}
extern "C" fn release_image(display: P, s: P, buffer: c_int) -> u32 {
    // SAFETY: as above.
    unsafe { host!(c"eglReleaseTexImage": fn(P, P, c_int) -> u32)(display, own(s), buffer) }
}
extern "C" fn presentation_time(_display: P, _s: P, _time: i64) -> u32 {
    1
}

/// Whether a picture waits for the screen.
static INTERVAL: AtomicU32 = AtomicU32::new(1);
extern "C" fn swap_interval(_display: P, interval: c_int) -> u32 {
    INTERVAL.store(interval.clamp(0, 1) as u32, Ordering::Relaxed);
    1
}
/// 60 a second.
const FRAME: Duration = Duration::from_nanos(16_666_667);

extern "C" fn swap(display: P, s: P) -> u32 {
    let Some(s) = ours(s) else {
        // SAFETY: a surface that ANGLE looks for.
        return unsafe { (host!(c"eglSwapBuffers": fn(P, P) -> u32) as OnSurface)(display, s) };
    };
    let mut d = drawn(s);
    if surface_now(DRAW) != d.own {
        // EGL_BAD_SURFACE: it isn't this thread's.
        ERROR.store(0x300d, Ordering::Relaxed);
        return 0;
    }
    let (width, height) = d.size;
    let row = width as usize * 4;
    d.pixels.resize((row * height as usize).div_ceil(8), 0);
    picture(d.size, d.pixels.as_mut_ptr().cast());
    let opaque = bits(display, s.config)[3] == 0;
    // SAFETY: that many bytes were made room for above.
    let pixels = unsafe { std::slice::from_raw_parts_mut(d.pixels.as_mut_ptr().cast::<u8>(), row * height as usize) };
    turned(pixels, row);
    // SAFETY: the surface holds it.
    window::give(unsafe { &*s.window }, Shape { width, height, format: if opaque { 2 } else { 1 } }, pixels.as_mut_ptr().cast());
    fit(s, &mut d);
    if INTERVAL.load(Ordering::Relaxed) != 0 {
        let now = Instant::now();
        let left = d.next.checked_duration_since(now);
        d.next = d.next.max(now) + FRAME;
        drop(d);
        std::thread::sleep(left.unwrap_or_default());
    }
    1
}
extern "C" fn swap_damaged(display: P, s: P, _rects: Attributes, _count: c_int) -> u32 {
    swap(display, s)
}

/// This thread's context; null while it has none, or when no app has asked for OpenGL.
pub fn context_now() -> P {
    if libraries().is_none() { std::ptr::null_mut() } else { context() }
}

pub const UNSIGNED_BYTE: u32 = 0x1401;
type Pixels = (c_int, c_int, u32, u32);

fn get(what: u32) -> c_int {
    let mut value = 0;
    // SAFETY: each that is asked for is one number.
    unsafe { host!(c"glGetIntegerv": fn(u32, *mut c_int))(what, &mut value) };
    value
}
/// The version of OpenGL ES this thread's context has.
fn version() -> c_int {
    let mut version = 2;
    // SAFETY: a place for one. EGL_CONTEXT_CLIENT_VERSION
    unsafe {
        host!(c"eglQueryContext": fn(P, P, c_int, *mut c_int) -> u32)(get_display(std::ptr::null_mut()), context(), 0x3098, &mut version)
    };
    version
}
pub fn bind(target: u32, name: u32) {
    // SAFETY: numbers.
    unsafe { host!(c"glBindTexture": fn(u32, u32))(target, name) }
}
pub fn delete(name: u32) {
    // SAFETY: one name.
    unsafe { host!(c"glDeleteTextures": fn(c_int, *const u32))(1, &name) }
}
/// Has the texture bound to `target` be the image.
pub fn made_of(target: u32, image: P) {
    // SAFETY: an image of `image_of`'s that is there.
    unsafe { host!(c"glEGLImageTargetTexture2DOES": fn(u32, P))(target, image) }
}
pub fn egl_error() -> u32 {
    // SAFETY: takes nothing.
    unsafe { host!(c"eglGetError": fn() -> u32)() }
}
pub fn destroy_image(image: P) {
    // SAFETY: ANGLE looks for it among its own.
    unsafe { host!(c"eglDestroyImageKHR": fn(P, P) -> u32)(get_display(std::ptr::null_mut()), image) };
}

/// Has `f` work on a texture of its own, which is gone after it, with the pixels it hands over read as they are; the
/// context is then as it was.
fn aside<T>(f: impl FnOnce(u32) -> T) -> T {
    // GL_UNPACK_ALIGNMENT, and since version 3 GL_UNPACK_ROW_LENGTH, _SKIP_ROWS and _SKIP_PIXELS.
    let three = version() >= 3;
    let store: Vec<(u32, c_int)> = if three { &[0xcf5, 0xcf2, 0xcf3, 0xcf4][..] } else { &[0xcf5] }.iter().map(|&w| (w, get(w))).collect();
    // GL_PIXEL_UNPACK_BUFFER
    let buffer = if three { get(0x88ef) } else { 0 };
    let bound = get(0x8069);
    let mut name = 0;
    // SAFETY: numbers, and a place for one name.
    unsafe {
        let set = host!(c"glPixelStorei": fn(u32, c_int));
        let from = host!(c"glBindBuffer": fn(u32, u32));
        store.iter().for_each(|s| set(s.0, c_int::from(s.0 == 0xcf5)));
        if buffer != 0 {
            from(0x88ec, 0);
        }
        host!(c"glGenTextures": fn(c_int, *mut u32))(1, &mut name);
        bind(0xde1, name);
        let done = f(name);
        delete(name);
        bind(0xde1, bound as u32);
        if buffer != 0 {
            from(0x88ec, buffer as u32);
        }
        store.iter().for_each(|s| set(s.0, s.1));
        done
    }
}

/// An `EGLImage` with these pixels, which outlives the texture it is made with; null when there is none.
pub fn image_of((width, height, colors, kind): Pixels, pixels: &[u8]) -> P {
    aside(|name| {
        // SAFETY: that many pixels, says the caller, and a list that ends. GL_TEXTURE_MIN_FILTER is GL_LINEAR, as there are
        // no smaller pictures; EGL_GL_TEXTURE_2D_KHR, with EGL_IMAGE_PRESERVED_KHR.
        unsafe {
            host!(c"glTexParameteri": fn(u32, u32, c_int))(0xde1, 0x2801, 0x2601);
            host!(c"glTexImage2D": fn(u32, c_int, c_int, c_int, c_int, c_int, u32, u32, P))(
                0xde1,
                0,
                colors as c_int,
                width,
                height,
                0,
                colors,
                kind,
                pixels.as_ptr().cast_mut().cast(),
            );
            host!(c"eglCreateImageKHR": fn(P, P, u32, P, Attributes) -> P)(
                get_display(std::ptr::null_mut()),
                context(),
                0x30b1,
                name as usize as P,
                [0x30d2, 1, 0x3038].as_ptr(),
            )
        }
    })
}

/// Copies other pixels of the same shape to an image.
pub fn fill(image: P, (width, height, colors, kind): Pixels, pixels: &[u8]) {
    aside(|_| {
        made_of(0xde1, image);
        // SAFETY: that many pixels, says the caller.
        unsafe {
            host!(c"glTexSubImage2D": fn(u32, c_int, c_int, c_int, c_int, c_int, u32, u32, P))(
                0xde1,
                0,
                0,
                0,
                width,
                height,
                colors,
                kind,
                pixels.as_ptr().cast_mut().cast(),
            );
        }
    });
}

/// The last row first: OpenGL counts them from below.
pub fn turned(pixels: &mut [u8], row: usize) {
    let (top, bottom) = pixels.split_at_mut(pixels.len() / row / 2 * row);
    for (a, b) in top.chunks_exact_mut(row).zip(bottom.chunks_exact_mut(row).rev()) {
        a.swap_with_slice(b);
    }
}

/// Reads what this thread's context drew in its surface, and leaves the context as it was.
fn picture(size: (c_int, c_int), to: P) {
    let bind = |target: u32, n: c_int| {
        // SAFETY: numbers.
        unsafe { host!(c"glBindFramebuffer": fn(u32, u32))(target, n as u32) }
    };
    let store = |what: u32, value: c_int| {
        // SAFETY: numbers.
        unsafe { host!(c"glPixelStorei": fn(u32, c_int))(what, value) }
    };
    let pack = |buffer: c_int| {
        // SAFETY: numbers.
        unsafe { host!(c"glBindBuffer": fn(u32, u32))(0x88eb, buffer as u32) }
    };
    let version = version();
    // GL_FRAMEBUFFER and what is bound to it, or since version 3 GL_READ_FRAMEBUFFER.
    let (target, binding) = if version >= 3 { (0x8ca8, 0x8caa) } else { (0x8d40, 0x8ca6) };
    let framebuffer = get(binding);
    let alignment = get(0xd05);
    // GL_PACK_ROW_LENGTH, _SKIP_ROWS and _SKIP_PIXELS.
    let packing: Vec<(u32, c_int)> = if version >= 3 { [0xd02, 0xd03, 0xd04].map(|w| (w, get(w))).to_vec() } else { Vec::new() };
    let buffer = if version >= 3 { get(0x88ed) } else { 0 };
    bind(target, 0);
    store(0xd05, 4);
    packing.iter().for_each(|p| store(p.0, 0));
    if buffer != 0 {
        pack(0);
    }
    // SAFETY: room for that many pixels of four bytes, says the caller.
    unsafe { host!(c"glReadPixels": fn(c_int, c_int, c_int, c_int, u32, u32, P))(0, 0, size.0, size.1, 0x1908, 0x1401, to) };
    if buffer != 0 {
        pack(buffer);
    }
    packing.iter().for_each(|p| store(p.0, p.1));
    store(0xd05, alignment);
    bind(target, framebuffer);
}
