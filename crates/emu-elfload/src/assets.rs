//! The app's assets as `libandroid.so` gives them to a library, through the `AssetManager` it was given: every answer is
//! the framework's.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::jni::{Env, Id, Object};
use crate::sys;

/// `AAssetManager`: one for each Java object, and never given back, as on Android, where it lives as long as that.
pub struct Manager {
    object: Object,
    vm: *const c_void,
}
// SAFETY: a global reference and ART's JavaVM are good in every thread.
unsafe impl Send for Manager {}
// SAFETY: as above.
unsafe impl Sync for Manager {}

/// `AAsset`.
pub struct Asset {
    manager: &'static Manager,
    /// Its path, as a Java string that every thread can use.
    path: Object,
    /// What is in it, once it is asked for: an app may only want to know where it is.
    bytes: OnceLock<Vec<u8>>,
    at: usize,
}

const OPEN: (&CStr, &CStr) = (c"open", c"(Ljava/lang/String;)Ljava/io/InputStream;");
const OPEN_FD: (&CStr, &CStr) = (c"openFd", c"(Ljava/lang/String;)Landroid/content/res/AssetFileDescriptor;");

fn method(env: Env, object: Object, (name, signature): (&CStr, &CStr)) -> Id {
    let class = env.class_of(object);
    let id = env.method(class, name.as_ptr(), signature.as_ptr());
    env.drop_local(class);
    id
}

/// The object a method answers; `None` for null, or when it throws, which only says that the asset isn't to be had.
fn object(env: Env, of: Object, what: (&CStr, &CStr), arguments: &[Object]) -> Option<Object> {
    let id = method(env, of, what);
    let answer = if id.is_null() { std::ptr::null_mut() } else { env.call_object(of, id, arguments) };
    if env.thrown() {
        env.clear();
        return None;
    }
    (!answer.is_null()).then_some(answer)
}
/// Closes it.
fn finish(env: Env, of: Object) {
    let id = method(env, of, (c"close", c"()V"));
    if !id.is_null() {
        env.call_void(of, id);
    }
    if env.thrown() {
        env.clear();
    }
}
fn long(env: Env, of: Object, name: &CStr) -> Option<i64> {
    let id = method(env, of, (name, c"()J"));
    let answer = if id.is_null() { -1 } else { env.call_long(of, id) };
    if env.thrown() {
        env.clear();
        return None;
    }
    Some(answer)
}

/// `AAssetManager_fromJava`: `env` is the library's.
pub unsafe extern "C" fn from_java(env: *const crate::jni::Guest, manager: Object) -> *const Manager {
    static MANAGERS: Mutex<Vec<&'static Manager>> = Mutex::new(Vec::new());
    if manager.is_null() {
        return std::ptr::null();
    }
    // SAFETY: an environment this loader gave the library.
    let env = unsafe { (*env).real };
    let mut all = MANAGERS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(m) = all.iter().find(|m| env.same(m.object, manager)) {
        return *m;
    }
    let made: &'static Manager = Box::leak(Box::new(Manager { object: env.global(manager), vm: env.vm() }));
    all.push(made);
    made
}

pub unsafe extern "C" fn open(manager: Option<&'static Manager>, path: *const c_char, _mode: c_int) -> *mut Asset {
    let Some(manager) = manager else { return std::ptr::null_mut() };
    // SAFETY: `AAssetManager_open` asks its caller for a string.
    let path = unsafe { CStr::from_ptr(path) };
    let made = crate::jni::here(manager.vm, |env| {
        let path = env.string(path);
        // One that is compressed has no place of its own in the APK.
        let found = object(env, manager.object, OPEN_FD, &[path]).or_else(|| object(env, manager.object, OPEN, &[path]))?;
        finish(env, found);
        env.drop_local(found);
        let global = env.global(path);
        env.drop_local(path);
        Some(Asset { manager, path: global, bytes: OnceLock::new(), at: 0 })
    });
    made.flatten().map_or(std::ptr::null_mut(), |a| Box::into_raw(Box::new(a)))
}

impl Asset {
    fn bytes(&self) -> &[u8] {
        self.bytes.get_or_init(|| {
            let read = crate::jni::here(self.manager.vm, |env| {
                let stream = object(env, self.manager.object, OPEN, &[self.path])?;
                let all = object(env, stream, (c"readAllBytes", c"()[B"), &[]);
                finish(env, stream);
                env.drop_local(stream);
                let all = all?;
                let bytes = env.bytes(all);
                env.drop_local(all);
                Some(bytes)
            });
            read.flatten().unwrap_or_default()
        })
    }
    fn left(&self) -> usize {
        self.bytes().len() - self.at
    }
}

pub unsafe extern "C" fn close(a: *mut Asset) {
    if a.is_null() {
        return;
    }
    // SAFETY: `open` made it, and it is closed once.
    let a = unsafe { Box::from_raw(a) };
    crate::jni::here(a.manager.vm, |env| env.drop_global(a.path));
}
pub unsafe extern "C" fn length(a: &Asset) -> i64 {
    a.bytes().len() as i64
}
pub unsafe extern "C" fn remaining(a: &Asset) -> i64 {
    a.left() as i64
}
pub unsafe extern "C" fn buffer(a: &Asset) -> *const c_void {
    a.bytes().as_ptr().cast()
}
/// Whether the buffer is memory of its own: always.
pub unsafe extern "C" fn is_allocated(_a: &Asset) -> c_int {
    1
}
pub unsafe extern "C" fn read(a: &mut Asset, to: *mut c_void, size: usize) -> c_int {
    let n = size.min(a.left()).min(c_int::MAX as usize);
    // SAFETY: as many bytes as the caller has room for and as there are.
    unsafe { sys::memcpy(to, a.bytes()[a.at..].as_ptr().cast(), n) };
    a.at += n;
    n as c_int
}
pub unsafe extern "C" fn seek(a: &mut Asset, offset: i64, whence: c_int) -> i64 {
    let from = match whence {
        0 => 0,
        1 => a.at,
        2 => a.bytes().len(),
        _ => return -1,
    };
    match (from as i64).checked_add(offset).and_then(|n| usize::try_from(n).ok()).filter(|&n| n <= a.bytes().len()) {
        Some(n) => {
            a.at = n;
            n as i64
        }
        None => -1,
    }
}
/// The APK, and where in it the asset is; -1 for one that is compressed.
pub unsafe extern "C" fn descriptor(a: &Asset, start: *mut i64, length: *mut i64) -> c_int {
    let found = crate::jni::here(a.manager.vm, |env| {
        let place = object(env, a.manager.object, OPEN_FD, &[a.path])?;
        let parcel = object(env, place, (c"getParcelFileDescriptor", c"()Landroid/os/ParcelFileDescriptor;"), &[]);
        let (from, size) = (long(env, place, c"getStartOffset"), long(env, place, c"getLength"));
        env.drop_local(place);
        let parcel = parcel?;
        let id = method(env, parcel, (c"detachFd", c"()I"));
        let file = env.call_int(parcel, id);
        env.drop_local(parcel);
        if env.thrown() {
            env.clear();
            return None;
        }
        Some((file, from?, size?))
    });
    let Some((file, from, size)) = found.flatten() else { return -1 };
    // SAFETY: room for both numbers.
    unsafe {
        start.write(from);
        length.write(size);
    }
    file
}
