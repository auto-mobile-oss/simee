//! JNI. A library gets its own environment, whose functions swap the first argument for ART's and jump to ART's function: only what
//! has to know which library asks is written here. The functions with variable arguments (`...` and `va_list`) differ
//! between Android's calls and Apple's, and end the process by name.

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};

use crate::library::Library;
use crate::memory::Thunks;
use crate::sys::{self, Key};
use crate::{android, calls, loads, thunk};

/// How many functions a JNI environment has.
pub const FUNCTIONS: usize = 235;
/// A reference to a Java object: local, global or none.
pub type Object = *mut c_void;
pub type Id = *mut c_void;

/// ART's JNI environment of a thread. Only that thread has it, and only while it runs a native method.
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
pub struct Env(*const *const usize);

/// A native method to register.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Method {
    pub name: *const c_char,
    pub signature: *const c_char,
    pub function: *const c_void,
}

/// Calls a function of the environment, by its place in JNI's table.
macro_rules! call {
    ($env:expr, $n:expr, fn($($t:ty),*) -> $r:ty, $($a:expr),*) => {{
        let env: Env = $env;
        // SAFETY: `env` is the environment ART (or a test) gave this thread, whose table has every function of JNI's
        // specification. The one at `$n` has these arguments, and the references are the caller's own.
        unsafe {
            let f = std::mem::transmute::<usize, unsafe extern "C" fn(Env, $($t),*) -> $r>(env.function($n));
            f(env, $($a),*)
        }
    }};
}

pub(crate) use call;

#[cfg_attr(
    not(all(target_os = "macos", target_arch = "aarch64")),
    allow(dead_code, reason = "the Mac's windows, loopers, assets, bitmaps and OpenGL call the rest of JNI")
)]
impl Env {
    /// The address of JNI's function `n`.
    ///
    /// # Safety
    /// This is an environment, and `n` is less than [`FUNCTIONS`].
    pub unsafe fn function(self, n: usize) -> usize {
        // SAFETY: an environment points at the address of its table, which has that many.
        unsafe { *(*self.0).add(n) }
    }

    #[cfg(test)]
    pub fn new(table: *const *const usize) -> Env {
        Env(table)
    }
    /// The one a native method got as its first argument.
    ///
    /// # Safety
    /// It is that, and the method hasn't returned.
    #[cfg_attr(
        not(all(target_os = "macos", target_arch = "aarch64")),
        allow(dead_code, reason = "the Mac's activity and input natives take their environment so")
    )]
    pub unsafe fn of(argument: u64) -> Env {
        Env(argument as *const *const usize)
    }
    fn find_class(self, name: &CStr) -> Object {
        call!(self, 6, fn(*const c_char) -> Object, name.as_ptr())
    }
    pub fn find(self, name: &CStr) -> Object {
        self.find_class(name)
    }
    /// Has `class`, one of Java's own exceptions, thrown when the native method returns.
    pub fn throw(self, class: &CStr, why: &CStr) {
        let class = self.find_class(class);
        if !class.is_null() {
            self.throw_new(class, why);
        }
    }
    pub fn length(self, array: Object) -> i32 {
        call!(self, 171, fn(Object) -> i32, array)
    }
    pub fn put_item(self, array: Object, n: i32, one: Object) {
        call!(self, 174, fn(Object, i32, Object) -> (), array, n, one);
    }
    pub fn field(self, class: Object, name: &CStr, signature: &CStr) -> Id {
        call!(self, 94, fn(Object, *const c_char, *const c_char) -> Id, class, name.as_ptr(), signature.as_ptr())
    }
    pub fn long(self, object: Object, field: Id) -> i64 {
        call!(self, 101, fn(Object, Id) -> i64, object, field)
    }
    pub fn static_int(self, class: Object, method: Id, arguments: &[i64]) -> i32 {
        call!(self, 131, fn(Object, Id, *const i64) -> i32, class, method, arguments.as_ptr())
    }
    pub fn static_long(self, class: Object, method: Id, arguments: &[i64]) -> i64 {
        call!(self, 134, fn(Object, Id, *const i64) -> i64, class, method, arguments.as_ptr())
    }
    /// What is in a Java array of `int`s.
    pub fn ints(self, array: Object) -> Vec<i32> {
        let mut to = vec![0; self.length(array) as usize];
        call!(self, 203, fn(Object, i32, i32, *mut i32) -> (), array, 0, to.len() as i32, to.as_mut_ptr());
        to
    }
    /// Writes `from` in a Java array of `int`s; an exception when there is no room at `at`.
    pub fn put_ints(self, array: Object, at: i32, from: &[i32]) {
        call!(self, 211, fn(Object, i32, i32, *const i32) -> (), array, at, from.len() as i32, from.as_ptr());
    }
    /// Where a Java array of numbers starts; until `let_go`, this thread may call no other function of the environment.
    pub fn hold(self, array: Object) -> *mut c_void {
        call!(self, 222, fn(Object, *mut u8) -> *mut c_void, array, std::ptr::null_mut())
    }
    pub fn let_go(self, array: Object, start: *mut c_void) {
        call!(self, 223, fn(Object, *mut c_void, i32) -> (), array, start, 0);
    }
    fn throw_new(self, class: Object, text: &CStr) {
        call!(self, 14, fn(Object, *const c_char) -> i32, class, text.as_ptr());
    }
    /// Writes the pending exception to standard error.
    pub fn describe(self) {
        call!(self, 16, fn() -> (),);
    }
    pub fn clear(self) {
        call!(self, 17, fn() -> (),);
    }
    pub fn global(self, object: Object) -> Object {
        call!(self, 21, fn(Object) -> Object, object)
    }
    pub fn drop_local(self, object: Object) {
        call!(self, 23, fn(Object) -> (), object);
    }
    pub fn same(self, a: Object, b: Object) -> bool {
        call!(self, 24, fn(Object, Object) -> u8, a, b) != 0
    }
    pub fn class_of(self, object: Object) -> Object {
        call!(self, 31, fn(Object) -> Object, object)
    }
    /// The `java.lang.reflect` object of a method.
    pub fn reflected(self, class: Object, method: Id, is_static: bool) -> Object {
        call!(self, 9, fn(Object, Id, u32) -> Object, class, method, u32::from(is_static))
    }
    pub fn item(self, array: Object, n: i32) -> Object {
        call!(self, 173, fn(Object, i32) -> Object, array, n)
    }
    pub fn method(self, class: Object, name: *const c_char, signature: *const c_char) -> Id {
        call!(self, 33, fn(Object, *const c_char, *const c_char) -> Id, class, name, signature)
    }
    pub fn static_method(self, class: Object, name: *const c_char, signature: *const c_char) -> Id {
        call!(self, 113, fn(Object, *const c_char, *const c_char) -> Id, class, name, signature)
    }
    pub fn call_static(self, class: Object, method: Id, arguments: &[i64]) -> Object {
        call!(self, 116, fn(Object, Id, *const i64) -> Object, class, method, arguments.as_ptr())
    }
    pub fn string(self, text: &CStr) -> Object {
        call!(self, 167, fn(*const c_char) -> Object, text.as_ptr())
    }
    /// A Java string's text, or `None` with an exception pending.
    pub fn text(self, string: Object) -> Option<CString> {
        let chars = call!(self, 169, fn(Object, *mut u8) -> *const c_char, string, std::ptr::null_mut());
        if chars.is_null() {
            return None;
        }
        // SAFETY: JNI's own copy, which ends in 0 and stays until it is released below.
        let text = unsafe { CStr::from_ptr(chars) }.to_owned();
        call!(self, 170, fn(Object, *const c_char) -> (), string, chars);
        Some(text)
    }
    pub fn register(self, class: Object, methods: &[Method]) -> i32 {
        call!(self, 215, fn(Object, *const Method, i32) -> i32, class, methods.as_ptr(), methods.len() as i32)
    }
    pub fn drop_global(self, object: Object) {
        call!(self, 22, fn(Object) -> (), object);
    }
    pub fn call_object(self, object: Object, method: Id, arguments: &[Object]) -> Object {
        call!(self, 36, fn(Object, Id, *const Object) -> Object, object, method, arguments.as_ptr())
    }
    pub fn call_int(self, object: Object, method: Id) -> i32 {
        call!(self, 51, fn(Object, Id, *const Object) -> i32, object, method, std::ptr::null())
    }
    /// A method that takes and answers nothing.
    pub fn call_void(self, object: Object, method: Id) {
        call!(self, 63, fn(Object, Id, *const Object) -> (), object, method, std::ptr::null());
    }
    /// A method that takes objects and answers nothing.
    pub fn call_void_with(self, object: Object, method: Id, arguments: &[Object]) {
        call!(self, 63, fn(Object, Id, *const Object) -> (), object, method, arguments.as_ptr());
    }
    /// A direct ByteBuffer around that memory.
    pub fn buffer(self, at: *mut c_void, size: i64) -> Object {
        call!(self, 229, fn(*mut c_void, i64) -> Object, at, size)
    }
    pub fn call_long(self, object: Object, method: Id) -> i64 {
        call!(self, 54, fn(Object, Id, *const Object) -> i64, object, method, std::ptr::null())
    }
    /// What is in a Java array of bytes.
    pub fn bytes(self, array: Object) -> Vec<u8> {
        let mut to = vec![0; call!(self, 171, fn(Object) -> i32, array) as usize];
        call!(self, 200, fn(Object, i32, i32, *mut u8) -> (), array, 0, to.len() as i32, to.as_mut_ptr());
        to
    }
    /// A Java array of those bytes; null, and an exception, when there is no room.
    pub fn new_bytes(self, from: &[u8]) -> Object {
        let array = call!(self, 176, fn(i32) -> Object, from.len() as i32);
        if !array.is_null() {
            call!(self, 208, fn(Object, i32, i32, *const u8) -> (), array, 0, from.len() as i32, from.as_ptr());
        }
        array
    }
    pub fn vm(self) -> *const c_void {
        let mut vm = std::ptr::null();
        call!(self, 219, fn(*mut *const c_void) -> i32, &mut vm);
        vm
    }
    pub fn thrown(self) -> bool {
        call!(self, 228, fn() -> u8,) != 0
    }
}

/// Runs `f` with this thread's environment, which a thread that has none gets for that long.
#[cfg_attr(
    not(all(target_os = "macos", target_arch = "aarch64")),
    allow(dead_code, reason = "the Mac's loopers call Java from their own threads")
)]
pub fn here<T>(vm: *const c_void, f: impl FnOnce(Env) -> T) -> Option<T> {
    // SAFETY: ART's JavaVM, whose table has these three at 5, 6 and 7 with these arguments.
    unsafe {
        let table = *vm.cast::<*const usize>();
        let get = std::mem::transmute::<usize, unsafe extern "C" fn(*const c_void, *mut Env, i32) -> i32>(*table.add(6));
        let mut env = Env(std::ptr::null());
        if get(vm, &mut env, 0x1_0006) == 0 {
            return Some(f(env));
        }
        let attach = std::mem::transmute::<usize, unsafe extern "C" fn(*const c_void, *mut Env, *const c_void) -> i32>(*table.add(7));
        if attach(vm, &mut env, std::ptr::null()) != 0 {
            return None;
        }
        let answer = f(env);
        std::mem::transmute::<usize, unsafe extern "C" fn(*const c_void) -> i32>(*table.add(5))(vm);
        Some(answer)
    }
}

/// A library that is loaded, and the JavaVM it is given. It is never given back: its code may be called from
/// anywhere, and what it is called with leads here.
#[derive(Debug)]
pub struct Loaded {
    pub library: Library,
    vm: AtomicPtr<Vm>,
}

// SAFETY: nothing in it changes but `vm`, and the addresses in it are good in every thread.
unsafe impl Send for Loaded {}
// SAFETY: as above.
unsafe impl Sync for Loaded {}

/// A library's JavaVM. The table comes first, as in ART's.
#[repr(C)]
#[derive(Debug)]
pub struct Vm {
    table: *const usize,
    real: *const c_void,
    library: &'static Loaded,
}

/// A library's environment in one thread. The table comes first, as in ART's, and `thunk::forward` reads `real` right
/// after it. There is one for each thread and library: a library may keep its own, and the JavaVM it asks for is its
/// own too.
#[repr(C)]
#[derive(Debug)]
pub struct Guest {
    table: *const usize,
    pub real: Env,
    library: &'static Loaded,
}

struct State {
    /// Each thread's `Vec<Box<Guest>>`.
    guests: Key,
    table: [usize; FUNCTIONS],
    vm_table: [usize; 8],
    vm: *const c_void,
}

// SAFETY: ART's JavaVM is one for all threads, and the rest is numbers that don't change.
unsafe impl Send for State {}
// SAFETY: as above.
unsafe impl Sync for State {}

static STATE: OnceLock<Option<State>> = OnceLock::new();

/// Makes the tables. `false` when the process has no room for them.
pub fn ready(e: Env) -> bool {
    STATE.get_or_init(|| State::new(e)).is_some()
}

fn state() -> &'static State {
    let Some(Some(s)) = STATE.get() else { sys::end() };
    s
}

/// The place in its three of a function that calls a method or makes an object: 0 takes `...`, 1 a `va_list`, 2 an
/// array, as every other function does.
pub fn form(n: usize) -> usize {
    match n {
        28..=30 => n - 28,
        34..=93 => (n - 34) % 3,
        114..=143 => (n - 114) % 3,
        _ => 2,
    }
}

impl State {
    fn new(e: Env) -> Option<State> {
        let mut guests = 0;
        // SAFETY: `end` takes what `guest` put under this key, and the key is a place for one.
        if unsafe { sys::pthread_key_create(&mut guests, Some(end)) } != 0 {
            return None;
        }
        let mut code = Thunks::new(FUNCTIONS + 8)?;
        let mut table = [0; FUNCTIONS];
        for (n, entry) in table.iter_mut().enumerate() {
            *entry = match (n, form(n)) {
                (6, _) => find_class as *const () as usize,
                (33, _) => calls::get_method_id as *const () as usize,
                (113, _) => calls::get_static_method_id as *const () as usize,
                (215, _) => register_natives as *const () as usize,
                (219, _) => get_vm as *const () as usize,
                (_, 2) => code.push(&thunk::forwarding(n as u32))? as usize,
                _ => code.push(&calls::variable_call(n))? as usize,
            };
        }
        let other = code.push(&android::stop(c"a library", c"JNI", c"a JavaVM function"))? as usize;
        let mut vm_table = [other; 8];
        vm_table[4] = vm_attach as *const () as usize;
        vm_table[5] = vm_detach as *const () as usize;
        vm_table[6] = vm_get_env as *const () as usize;
        vm_table[7] = vm_attach_daemon as *const () as usize;
        std::mem::forget(code.finish().ok()?);
        Some(State { guests, table, vm_table, vm: e.vm() })
    }
}

impl Loaded {
    pub fn new(library: Library) -> &'static Loaded {
        let s = state();
        let it: &'static Loaded = Box::leak(Box::new(Loaded { library, vm: AtomicPtr::default() }));
        let vm = Box::leak(Box::new(Vm { table: s.vm_table.as_ptr(), real: s.vm, library: it }));
        it.vm.store(vm, Ordering::Release);
        it
    }

    pub fn vm(&self) -> *const Vm {
        self.vm.load(Ordering::Acquire)
    }
}

/// This thread's environment for a library, with ART's as it is now.
pub extern "C" fn guest(real: Env, library: &'static Loaded) -> *const Guest {
    let s = state();
    // SAFETY: what is under the key is null or this thread's own list, which only this function and `end` touch, and
    // neither calls anything that comes back here while it has it.
    let own = unsafe {
        let mut own = sys::pthread_getspecific(s.guests).cast::<Vec<Box<Guest>>>();
        if own.is_null() {
            own = Box::into_raw(Box::default());
            sys::pthread_setspecific(s.guests, own.cast());
        }
        &mut *own
    };
    let at = own.iter().position(|g| std::ptr::eq(g.library, library)).unwrap_or_else(|| {
        own.push(Box::new(Guest { table: s.table.as_ptr(), real, library }));
        own.len() - 1
    });
    own[at].real = real;
    &raw const *own[at]
}

unsafe extern "C" fn end(own: *mut c_void) {
    // SAFETY: pthread calls this once with each list `guest` set.
    drop(unsafe { Box::from_raw(own.cast::<Vec<Box<Guest>>>()) });
}

crate::arch::native_entry!(
    /// A registered native's entry, from `thunk::native`: x16 is the library's function, x17 the library. Every argument
    /// is in a register, but the first is ART's environment, and the library's takes its place.
    enter, guest
);

/// FindClass. ART goes by the Java method that is running, which is right for a native method. While `JNI_OnLoad` runs
/// that is `Runtime.nativeLoad`, where ART puts the new library's class loader in its place, and only for its own
/// loader: this asks that one with `Class.forName` (`ClassLoader.loadClass` knows no arrays). A native method that a
/// `JNI_OnLoad` gets to by calling Java is taken for the `JNI_OnLoad`, which matters if its class loader is another.
unsafe extern "C" fn find_class(g: &Guest, name: *const c_char) -> Object {
    let e = g.real;
    // SAFETY: JNI asks the caller for a string.
    let name = unsafe { CStr::from_ptr(name) };
    let Some(class_loader) = loads::loading() else { return e.find_class(name) };
    let dotted: Vec<u8> = name.to_bytes().iter().map(|&b| if b == b'/' { b'.' } else { b }).collect();
    let text = e.string(&CString::new(dotted).unwrap_or_default());
    if text.is_null() {
        return text;
    }
    let class = e.find_class(c"java/lang/Class");
    let id = e.static_method(class, c"forName".as_ptr(), c"(Ljava/lang/String;ZLjava/lang/ClassLoader;)Ljava/lang/Class;".as_ptr());
    let mut found = std::ptr::null_mut();
    if !id.is_null() {
        found = e.call_static(class, id, &[text as i64, 0, class_loader as i64]);
    }
    if e.thrown() {
        e.clear();
        e.throw_new(e.find_class(c"java/lang/NoClassDefFoundError"), name);
        return std::ptr::null_mut();
    }
    e.drop_local(text);
    e.drop_local(class);
    found
}

/// RegisterNatives: each function gets an entry of its own.
unsafe extern "C" fn register_natives(g: &Guest, class: Object, methods: *const Method, count: i32) -> i32 {
    let (e, library) = (g.real, g.library);
    if count <= 0 {
        return 0;
    }
    // SAFETY: JNI asks the caller for that many methods.
    let methods = unsafe { std::slice::from_raw_parts(methods, count as usize) };
    let named = |m: &Method| {
        // SAFETY: JNI asks the caller for two strings.
        let (name, signature) = unsafe { (CStr::from_ptr(m.name), CStr::from_ptr(m.signature)) };
        // The old way to say @FastNative.
        let rest = signature.to_bytes_with_nul().strip_prefix(b"!");
        (name, rest.and_then(|r| CStr::from_bytes_with_nul(r).ok()).unwrap_or(signature))
    };
    // Not by GetMethodID, which starts the class: what it does as it starts may call what is registered here.
    let Some(ids) = calls::declared(e, class, methods.iter().map(named)) else {
        // ART's own answer for the one that isn't there: an exception.
        for (name, signature) in methods.iter().map(named) {
            if e.static_method(class, name.as_ptr(), signature.as_ptr()).is_null() {
                e.clear();
                if e.method(class, name.as_ptr(), signature.as_ptr()).is_null() {
                    break;
                }
            }
        }
        return -1;
    };
    let mut own = methods.to_vec();
    let mut pieces = Vec::new();
    for (m, id) in own.iter_mut().zip(ids) {
        let (name, signature) = named(m);
        pieces.push(entry(library, name, signature, is_critical(id), m.function));
    }
    if place(&pieces, &mut own).is_none() {
        return -1;
    }
    e.register(class, &own)
}

/// What ART calls in place of `function`: nothing else (no code) for a critical one with every argument in a register.
fn entry(library: &'static Loaded, name: &CStr, signature: &CStr, critical: bool, function: *const c_void) -> Vec<thunk::Unit> {
    let (f, l) = (function as u64, std::ptr::from_ref(library) as u64);
    let next = if critical { f } else { enter as *const () as u64 };
    match calls::native_piece(signature.to_bytes(), critical, f, l, next) {
        Some(piece) => piece,
        // ART knows the method, so its signature is a good one: this is a mistake of simee's.
        // SAFETY: a call that doesn't return, of three strings.
        None => unsafe {
            android::missing(
                library.library.name.as_ptr(),
                c"for a native method whose signature simee can't read,".as_ptr(),
                name.as_ptr(),
            )
        },
    }
}

/// Puts each method's code, where it has some, in the place of its function.
fn place(pieces: &[Vec<thunk::Unit>], methods: &mut [Method]) -> Option<()> {
    let mut code = Thunks::for_all(pieces)?;
    for (piece, m) in pieces.iter().zip(methods).filter(|(p, _)| !p.is_empty()) {
        m.function = code.push(piece)? as *const c_void;
    }
    // ART may call them for as long as it runs.
    std::mem::forget(code.finish().ok()?);
    Some(())
}

/// Registers the natives that go by their names. Android looks for one when it is first called, and this when the
/// library is loaded: a class that isn't there is only said.
pub fn register_named(e: Env, library: &'static Loaded, class_loader: Object) {
    let (mut pieces, mut found) = (Vec::new(), Vec::new());
    for (symbol, function) in &library.library.natives {
        let Some(n) = calls::exported(e, class_loader, symbol) else {
            say!("{}: no native method for {}", library.library.name.to_string_lossy(), symbol.to_string_lossy());
            continue;
        };
        pieces.push(entry(library, &n.name, &n.signature, is_critical(n.method), function.address() as *const c_void));
        found.push((n, function.address()));
    }
    let method =
        |(n, f): &(calls::Named, usize)| Method { name: n.name.as_ptr(), signature: n.signature.as_ptr(), function: *f as *const c_void };
    let mut methods: Vec<Method> = found.iter().map(method).collect();
    let placed = found.is_empty() || place(&pieces, &mut methods).is_some();
    for ((n, _), m) in found.iter().zip(&methods) {
        if !placed || e.register(n.class, &[*m]) != 0 {
            say!("{}: {} was not taken", library.library.name.to_string_lossy(), n.name.to_string_lossy());
        }
        e.drop_local(n.class);
    }
}

/// Whether a method is @CriticalNative, which gets no environment and no class.
fn is_critical(id: Id) -> bool {
    // An odd one is a number, which ART gives out only where asked to.
    if id as usize & 1 == 1 {
        return false;
    }
    // SAFETY: an even method id is ART's `ArtMethod`, which starts with its class and its access flags, 4 bytes each.
    let flags = unsafe { id.cast::<u32>().add(1).read() };
    // kAccCriticalNative and kAccNative, in Android 15's and 16's `libdexfile/dex/modifiers.h`.
    flags & 0x0010_0000 != 0 && flags & 0x100 != 0
}

unsafe extern "C" fn get_vm(g: &Guest, out: *mut *const Vm) -> i32 {
    // SAFETY: JNI asks the caller for a place for one.
    unsafe { out.write(g.library.vm()) };
    0
}

unsafe extern "C" fn vm_get_env(vm: &Vm, out: *mut *const Guest, version: i32) -> i32 {
    let mut real = std::ptr::null();
    // SAFETY: ART's own JavaVM, whose function 6 is GetEnv.
    let answer = unsafe {
        let table = *vm.real.cast::<*const usize>();
        let f = std::mem::transmute::<usize, unsafe extern "C" fn(*const c_void, *mut *const *const usize, i32) -> i32>(*table.add(6));
        f(vm.real, &mut real, version)
    };
    let guest = if answer == 0 { guest(Env(real), vm.library) } else { std::ptr::null() };
    // SAFETY: JNI asks the caller for a place for one.
    unsafe { out.write(guest) };
    answer
}

/// Calls ART's JavaVM function `n`, which answers with an environment.
fn attach(vm: &Vm, out: *mut *const Guest, how: *mut c_void, n: usize) -> i32 {
    let mut real = std::ptr::null();
    // SAFETY: ART's own JavaVM, whose functions 4 and 7 have these arguments.
    let answer = unsafe {
        let table = *vm.real.cast::<*const usize>();
        let f =
            std::mem::transmute::<usize, unsafe extern "C" fn(*const c_void, *mut *const *const usize, *mut c_void) -> i32>(*table.add(n));
        f(vm.real, &mut real, how)
    };
    let guest = if answer == 0 { guest(Env(real), vm.library) } else { std::ptr::null() };
    // SAFETY: JNI asks the caller for a place for one.
    unsafe { out.write(guest) };
    answer
}

unsafe extern "C" fn vm_attach(vm: &Vm, out: *mut *const Guest, how: *mut c_void) -> i32 {
    attach(vm, out, how, 4)
}

unsafe extern "C" fn vm_attach_daemon(vm: &Vm, out: *mut *const Guest, how: *mut c_void) -> i32 {
    attach(vm, out, how, 7)
}

unsafe extern "C" fn vm_detach(vm: &Vm) -> i32 {
    // SAFETY: ART's own JavaVM, whose function 5 is DetachCurrentThread.
    unsafe {
        let table = *vm.real.cast::<*const usize>();
        std::mem::transmute::<usize, unsafe extern "C" fn(*const c_void) -> i32>(*table.add(5))(vm.real)
    }
}
