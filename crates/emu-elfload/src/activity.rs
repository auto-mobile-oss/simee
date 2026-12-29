//! `android.app.NativeActivity`: a screen that a library runs, told of each change by the functions it gives. In the order
//! and with the words of Android's own (`android_app_NativeActivity.cpp`), as an emulator has them.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::{Mutex, PoisonError};

use crate::calls::{ask, vm};
use crate::input::{self, Queue};
use crate::jni::{self, Env, Guest, Method, Object, Vm};
use crate::loads;
use crate::window::{self, Rect, Window};

type Told = Option<extern "C" fn(*mut Activity)>;
type ToldOf<T> = Option<extern "C" fn(*mut Activity, T)>;

/// `ANativeActivityCallbacks`.
#[repr(C)]
#[derive(Debug, Default)]
struct Callbacks {
    start: Told,
    resume: Told,
    save: Option<extern "C" fn(*mut Activity, *mut usize) -> *mut c_void>,
    pause: Told,
    stop: Told,
    destroy: Told,
    focus: ToldOf<c_int>,
    window: ToldOf<*mut Window>,
    resized: ToldOf<*mut Window>,
    redraw: ToldOf<*mut Window>,
    window_gone: ToldOf<*mut Window>,
    queue: ToldOf<&'static Queue>,
    queue_gone: ToldOf<&'static Queue>,
    content: ToldOf<*const Rect>,
    configuration: Told,
    low_memory: Told,
}

/// `ANativeActivity`.
#[repr(C)]
#[derive(Debug)]
pub struct Activity {
    callbacks: *mut Callbacks,
    vm: *const Vm,
    env: *const Guest,
    object: Object,
    internal: *const c_char,
    external: *const c_char,
    sdk: i32,
    instance: *mut c_void,
    assets: *const c_void,
    obb: *const c_char,
}

/// What Java has the address of. All of it is the main thread's.
#[derive(Debug)]
struct Code {
    activity: Activity,
    /// What `activity` points at.
    _callbacks: Box<Callbacks>,
    _paths: [Option<CString>; 3],
    window: *mut Window,
    size: (c_int, c_int),
}

static ERROR: Mutex<Option<CString>> = Mutex::new(None);

/// `NativeActivity`'s and `InputQueue`'s natives.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_activities(e: Env, _class: Object, activity: Object, queue: Object) -> u8 {
    let method = |name: &'static CStr, signature: &'static CStr, function: *const c_void| Method {
        name: name.as_ptr(),
        signature: signature.as_ptr(),
        function,
    };
    let queues = [
        method(c"nativeInit", c"(Ljava/lang/ref/WeakReference;Landroid/os/MessageQueue;)J", input::java_make as *const c_void),
        method(c"nativeDispose", c"(J)V", input::java_drop as *const c_void),
        method(c"nativeSendKeyEvent", c"(JLandroid/view/KeyEvent;Z)J", input::java_key as *const c_void),
        method(c"nativeSendMotionEvent", c"(JLandroid/view/MotionEvent;)J", input::java_motion as *const c_void),
    ];
    let load = c"(Ljava/lang/String;Ljava/lang/String;Landroid/os/MessageQueue;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;ILandroid/content/res/AssetManager;[BLjava/lang/ClassLoader;Ljava/lang/String;)J";
    let activities = [
        method(c"loadNativeCode", load, open as *const c_void),
        method(c"getDlError", c"()Ljava/lang/String;", error as *const c_void),
        method(c"unloadNativeCode", c"(J)V", close as *const c_void),
        method(c"onStartNative", c"(J)V", started as *const c_void),
        method(c"onResumeNative", c"(J)V", resumed as *const c_void),
        method(c"onSaveInstanceStateNative", c"(J)[B", save as *const c_void),
        method(c"onPauseNative", c"(J)V", paused as *const c_void),
        method(c"onStopNative", c"(J)V", stopped as *const c_void),
        method(c"onConfigurationChangedNative", c"(J)V", reconfigured as *const c_void),
        method(c"onLowMemoryNative", c"(J)V", low_memory as *const c_void),
        method(c"onWindowFocusChangedNative", c"(JZ)V", focus as *const c_void),
        method(c"onSurfaceCreatedNative", c"(JLandroid/view/Surface;)V", surface_created as *const c_void),
        method(c"onSurfaceChangedNative", c"(JLandroid/view/Surface;III)V", surface_changed as *const c_void),
        method(c"onSurfaceRedrawNeededNative", c"(JLandroid/view/Surface;)V", surface_redraw as *const c_void),
        method(c"onSurfaceDestroyedNative", c"(J)V", surface_gone as *const c_void),
        method(c"onInputQueueCreatedNative", c"(JJ)V", queue_created as *const c_void),
        method(c"onInputQueueDestroyedNative", c"(JJ)V", queue_gone as *const c_void),
        method(c"onContentRectChangedNative", c"(JIIII)V", content as *const c_void),
    ];
    u8::from(e.register(activity, &activities) == 0 && e.register(queue, &queues) == 0 && !e.thrown())
}

type Create = extern "C" fn(*mut Activity, *const u8, usize);

/// The library's function that starts it, and whose it is.
fn entry(e: Env, path: &CStr, name: &CStr, class_loader: Object) -> Result<(Create, &'static jni::Loaded), String> {
    let lib = loads::open_for(e, path.to_str().map_err(|_| "its path isn't UTF-8")?, class_loader)?;
    let undefined = || format!("undefined symbol: {}", name.to_string_lossy());
    let at = loads::find(Some(lib), name, 0).ok_or_else(undefined)?;
    let library = loads::owner(at).ok_or_else(undefined)?;
    // SAFETY: a function of the library's with the name the app's manifest gives, which is of this type.
    Ok((unsafe { std::mem::transmute::<u64, Create>(at) }, library))
}

#[allow(clippy::too_many_arguments)]
extern "C" fn open(
    e: Env,
    this: Object,
    path: Object,
    name: Object,
    _messages: Object,
    internal: Object,
    obb: Object,
    external: Object,
    sdk: i32,
    assets: Object,
    saved: Object,
    class_loader: Object,
    _library_path: Object,
) -> i64 {
    let (Some(path), Some(name)) = (e.text(path), e.text(name)) else { return 0 };
    let (create, library) = match entry(e, &path, &name, class_loader) {
        Ok(found) => found,
        Err(why) => {
            say!("{}: not loaded: {why}", path.to_string_lossy());
            *ERROR.lock().unwrap_or_else(PoisonError::into_inner) = CString::new(why.replace('\0', "")).ok();
            return 0;
        }
    };
    let paths = [internal, external, obb].map(|p| e.text(p));
    let [internal, external, obb] = [0, 1, 2].map(|i: usize| paths[i].as_ref().map_or(std::ptr::null(), |p| p.as_ptr()));
    let env = jni::guest(e, library);
    let mut callbacks = Box::<Callbacks>::default();
    let activity = Activity {
        callbacks: &raw mut *callbacks,
        vm: library.vm(),
        env,
        object: e.global(this),
        internal,
        external,
        sdk,
        instance: std::ptr::null_mut(),
        // SAFETY: the library's environment, just made.
        assets: unsafe { crate::assets::from_java(env, assets) }.cast(),
        obb,
    };
    let code = Box::into_raw(Box::new(Code { activity, _callbacks: callbacks, _paths: paths, window: std::ptr::null_mut(), size: (0, 0) }));
    let state = if saved.is_null() { Vec::new() } else { e.bytes(saved) };
    let at = if saved.is_null() { std::ptr::null() } else { state.as_ptr() };
    // SAFETY: made above; the library keeps the address.
    create(unsafe { &raw mut (*code).activity }, at, state.len());
    code as i64
}

extern "C" fn error(e: Env, _this: Object) -> Object {
    ERROR.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map_or(std::ptr::null_mut(), |s| e.string(s))
}

/// The activity and the function it has for this, when it has one. No reference is held while that runs: it may come
/// back here.
fn with<T>(code: *mut Code, which: impl Fn(&Callbacks) -> Option<T>) -> Option<(*mut Activity, T)> {
    // SAFETY: what `open` answered, or null; Java keeps to one thread and to the time before `close`.
    unsafe {
        let code = code.as_mut()?;
        let f = which(code.activity.callbacks.as_ref()?)?;
        Some((&raw mut code.activity, f))
    }
}

fn tell(code: *mut Code, which: impl Fn(&Callbacks) -> Told) {
    if let Some((a, f)) = with(code, which) {
        f(a);
    }
}

extern "C" fn started(_e: Env, _this: Object, code: *mut Code) {
    tell(code, |c| c.start);
}
extern "C" fn resumed(_e: Env, _this: Object, code: *mut Code) {
    tell(code, |c| c.resume);
}
extern "C" fn paused(_e: Env, _this: Object, code: *mut Code) {
    tell(code, |c| c.pause);
}
extern "C" fn stopped(_e: Env, _this: Object, code: *mut Code) {
    tell(code, |c| c.stop);
}
extern "C" fn reconfigured(_e: Env, _this: Object, code: *mut Code) {
    tell(code, |c| c.configuration);
}
extern "C" fn low_memory(_e: Env, _this: Object, code: *mut Code) {
    tell(code, |c| c.low_memory);
}
extern "C" fn focus(_e: Env, _this: Object, code: *mut Code, has: u8) {
    if let Some((a, f)) = with(code, |c| c.focus) {
        f(a, c_int::from(has != 0));
    }
}
extern "C" fn queue_created(_e: Env, _this: Object, code: *mut Code, queue: &'static Queue) {
    if let Some((a, f)) = with(code, |c| c.queue) {
        f(a, queue);
    }
}
extern "C" fn queue_gone(_e: Env, _this: Object, code: *mut Code, queue: &'static Queue) {
    if let Some((a, f)) = with(code, |c| c.queue_gone) {
        f(a, queue);
    }
}
extern "C" fn content(_e: Env, _this: Object, code: *mut Code, x: c_int, y: c_int, width: c_int, height: c_int) {
    if let Some((a, f)) = with(code, |c| c.content) {
        f(a, &Rect { left: x, top: y, right: x.wrapping_add(width), bottom: y.wrapping_add(height) });
    }
}

extern "C" fn save(e: Env, _this: Object, code: *mut Code) -> Object {
    let Some((a, f)) = with(code, |c| c.save) else { return std::ptr::null_mut() };
    let mut size = 0;
    let state = f(a, &mut size);
    if state.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: that many bytes, which the library got from `malloc` for this to free.
    unsafe {
        let array = e.new_bytes(std::slice::from_raw_parts(state.cast(), size));
        crate::sys::free(state);
        array
    }
}

/// Has the window be that of `surface`; what it was, still held.
fn set_window(e: Env, code: *mut Code, surface: Object) -> Option<(*mut Window, *mut Window)> {
    // SAFETY: as `with` has it.
    let code = unsafe { code.as_mut() }?;
    let new = if surface.is_null() { None } else { window::of(e, surface) }.unwrap_or(std::ptr::null_mut());
    Some((std::mem::replace(&mut code.window, new), new))
}
fn drop_window(w: *mut Window) {
    if !w.is_null() {
        // SAFETY: held by `set_window`.
        unsafe { window::release(w) };
    }
}
fn tell_window(code: *mut Code, w: *mut Window, which: impl Fn(&Callbacks) -> ToldOf<*mut Window>) {
    if w.is_null() {
        return;
    }
    if let Some((a, f)) = with(code, which) {
        f(a, w);
    }
}
fn size(w: *mut Window) -> (c_int, c_int) {
    // SAFETY: null or a window that the caller holds.
    unsafe { w.as_ref() }.map_or((0, 0), |w| (window::width(w), window::height(w)))
}

extern "C" fn surface_created(e: Env, _this: Object, code: *mut Code, surface: Object) {
    let Some((was, new)) = set_window(e, code, surface) else { return };
    drop_window(was);
    tell_window(code, new, |c| c.window);
}
extern "C" fn surface_changed(e: Env, _this: Object, code: *mut Code, surface: Object, _format: c_int, _width: c_int, _height: c_int) {
    let Some((was, new)) = set_window(e, code, surface) else { return };
    if was != new {
        tell_window(code, was, |c| c.window_gone);
        tell_window(code, new, |c| c.window);
        // SAFETY: as `with` has it.
        unsafe { (*code).size = size(new) };
    // SAFETY: as above.
    } else if size(new) != unsafe { (*code).size } {
        tell_window(code, new, |c| c.resized);
    }
    drop_window(was);
}
extern "C" fn surface_redraw(_e: Env, _this: Object, code: *mut Code, _surface: Object) {
    // SAFETY: as `with` has it.
    let w = unsafe { code.as_ref() }.map_or(std::ptr::null_mut(), |c| c.window);
    tell_window(code, w, |c| c.redraw);
}
extern "C" fn surface_gone(e: Env, _this: Object, code: *mut Code) {
    // SAFETY: as `with` has it.
    let w = unsafe { code.as_ref() }.map_or(std::ptr::null_mut(), |c| c.window);
    tell_window(code, w, |c| c.window_gone);
    if let Some((was, _)) = set_window(e, code, std::ptr::null_mut()) {
        drop_window(was);
    }
}

extern "C" fn close(e: Env, _this: Object, code: *mut Code) {
    if code.is_null() {
        return;
    }
    tell(code, |c| c.destroy);
    // SAFETY: Java forgets the address now; a library that still has it had it from Android no longer either.
    let code = unsafe { Box::from_raw(code) };
    drop_window(code.window);
    e.drop_global(code.activity.object);
}

/// What a library asks of its activity, done on the main thread as Android does.
fn please(a: &Activity, what: c_int, first: u32, second: u32) {
    if let Some(vm) = vm() {
        let what = [a.object as i64, what.into(), first.into(), second.into()];
        jni::here(vm, |e| ask(e, c"please", c"(Landroid/app/NativeActivity;III)Ljava/lang/Object;", &what));
    }
}
pub extern "C" fn finish(a: &Activity) {
    please(a, 0, 0, 0);
}
pub extern "C" fn set_window_format(a: &Activity, format: u32) {
    please(a, 1, format, 0);
}
pub extern "C" fn set_window_flags(a: &Activity, add: u32, remove: u32) {
    please(a, 2, add, remove);
}
pub extern "C" fn show_keyboard(a: &Activity, flags: u32) {
    please(a, 3, flags, 0);
}
pub extern "C" fn hide_keyboard(a: &Activity, flags: u32) {
    please(a, 4, flags, 0);
}
