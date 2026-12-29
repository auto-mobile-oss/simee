//! What JNI's calls from a library need of the host, the same on every CPU: ART's JavaVM and `simee.host.Natives`,
//! the kinds of a method's arguments (which `Call<Type>Method` with `...` or a `va_list` reads from the caller's
//! registers and stack, as `arch::*::calls` says they are passed), and the questions that Java answers about classes.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{PoisonError, RwLock};

use emu_elfmath::{MOST_ARGUMENTS, Reader};

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use crate::arch::calls::on_stack;
pub use crate::arch::calls::{Arguments, Registers, native_piece, variable};
use crate::jni::{self, Env, Guest, Id, Object, call};
use crate::sys;
use crate::thunk;

/// The first letter of each argument's type (`[` for an array), or `None` for a signature that isn't well formed or
/// has more than a method can.
pub fn kinds(signature: &[u8]) -> Option<Vec<(u8, u64)>> {
    let mut reader = Reader::start();
    let rest = signature.strip_prefix(b"(")?;
    let all: Vec<(u8, u64)> = rest.iter().filter_map(|&c| Some((c, reader.step(c)?))).collect();
    (reader.closed() && all.len() as u64 <= MOST_ARGUMENTS).then_some(all)
}

/// The code of JNI's function `n`, which takes `...` or a `va_list`.
pub fn variable_call(n: usize) -> Vec<thunk::Unit> {
    thunk::variable(call_method as *const () as u64, n as u64, variable as *const () as u64)
}

/// `simee.host.Natives`, a global reference.
static NATIVES: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// ART's JavaVM.
static VM: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

#[cfg_attr(
    not(all(target_os = "macos", target_arch = "aarch64")),
    allow(dead_code, reason = "the Mac's windows, loopers and configuration ask for it")
)]
pub fn vm() -> Option<*const c_void> {
    Some(VM.load(Ordering::Acquire).cast_const()).filter(|v| !v.is_null())
}

pub fn ready(e: Env, natives: Object) {
    VM.store(e.vm().cast_mut(), Ordering::Release);
    NATIVES.store(e.global(natives), Ordering::Release);
}

/// What `Natives`' static method answers, an object.
pub fn ask(e: Env, name: &CStr, signature: &CStr, arguments: &[i64]) -> Option<Object> {
    let natives = NATIVES.load(Ordering::Acquire);
    let id = e.static_method(natives, name.as_ptr(), signature.as_ptr());
    let answer = if id.is_null() { id } else { e.call_static(natives, id, arguments) };
    if e.thrown() {
        e.describe();
        e.clear();
        return None;
    }
    (!answer.is_null()).then_some(answer)
}

/// The kinds of the arguments of each method that a library has the id of.
static METHODS: RwLock<BTreeMap<usize, &'static [u8]>> = RwLock::new(BTreeMap::new());

fn remember(id: Id, signature: &[u8]) -> Option<&'static [u8]> {
    let kinds: Vec<u8> = kinds(signature)?.into_iter().map(|k| k.0).collect();
    let mut methods = METHODS.write().unwrap_or_else(PoisonError::into_inner);
    // An id is given again after its class is gone.
    match methods.get(&(id as usize)) {
        Some(&known) if known == kinds => Some(known),
        _ => {
            let kept: &'static [u8] = kinds.leak();
            methods.insert(id as usize, kept);
            Some(kept)
        }
    }
}

unsafe fn remembered(id: Id, signature: *const c_char) -> Id {
    if !id.is_null() {
        // SAFETY: JNI asks the caller for a string.
        remember(id, unsafe { CStr::from_ptr(signature) }.to_bytes());
    }
    id
}

pub unsafe extern "C" fn get_method_id(g: &Guest, class: Object, name: *const c_char, signature: *const c_char) -> Id {
    // SAFETY: the caller's string.
    unsafe { remembered(g.real.method(class, name, signature), signature) }
}

pub unsafe extern "C" fn get_static_method_id(g: &Guest, class: Object, name: *const c_char, signature: *const c_char) -> Id {
    // SAFETY: the caller's string.
    unsafe { remembered(g.real.static_method(class, name, signature), signature) }
}

/// The kinds of a method's arguments. Java is asked for an id that didn't come from GetMethodID.
fn kinds_of(e: Env, class: impl Fn() -> (Object, bool), id: Id, is_static: bool) -> &'static [u8] {
    let known = METHODS.read().unwrap_or_else(PoisonError::into_inner).get(&(id as usize)).copied();
    if let Some(known) = known {
        return known;
    }
    let (class, ours) = class();
    let method = e.reflected(class, id, is_static);
    let text = ask(e, c"signatureOf", c"(Ljava/lang/Object;)Ljava/lang/String;", &[method as i64]);
    let kinds = text.and_then(|t| {
        let signature = e.text(t);
        e.drop_local(t);
        remember(id, signature?.to_bytes())
    });
    e.drop_local(method);
    if ours {
        e.drop_local(class);
    }
    kinds.unwrap_or_else(|| {
        say!("a library called a method by an id that no method has");
        sys::end()
    })
}

/// `Call<Type>Method`, its relatives and NewObject, with `...` or a `va_list`: the arguments go to the form that takes
/// an array. `n` is the function's place in JNI's table.
extern "C" fn call_method(r: &mut Registers, stack: *const u8, n: u64) {
    let n = n as usize;
    let x = r.first::<5>();
    // SAFETY: a library calls these with the environment it was given.
    let e = unsafe { &*(x[0] as *const Guest) }.real;
    let at = |n: u64| n as Object;
    // NewObject, on an object, on an object with a class named, and static.
    let (first, fixed) = match n {
        ..34 => (28, 3),
        34..64 => (34, 3),
        64..114 => (64, 4),
        _ => (114, 3),
    };
    let id = at(x[fixed - 1]);
    let (one, two) = (at(x[1]), at(x[2]));
    let class = || match first {
        34 => (e.class_of(one), true),
        64 => (two, false),
        _ => (one, false),
    };
    let kinds = kinds_of(e, class, id, first == 114);
    let form = jni::form(n);
    // SAFETY: a `va_list` comes as the address of one, which the caller doesn't use again.
    let mut from = if form == 1 { unsafe { *(x[fixed] as *const Arguments) } } else { r.after(stack, fixed) };
    let mut values = Vec::with_capacity(kinds.len());
    for k in kinds {
        // SAFETY: the method has another argument of this kind, and JNI asks the caller for all of them.
        values.push(unsafe {
            match k {
                b'D' => from.double().to_bits(),
                // A float is a double among variable arguments.
                b'F' => u64::from((from.double() as f32).to_bits()),
                _ => from.whole(),
            }
        });
    }
    let whole = n - form + 2;
    // The function of this environment that takes an array, with one value for each argument of the method.
    macro_rules! answer {
        ($t:ty) => {
            if fixed == 4 {
                call!(e, whole, fn(Object, Object, Id, *const u64) -> $t, one, two, id, values.as_ptr())
            } else {
                call!(e, whole, fn(Object, Id, *const u64) -> $t, one, id, values.as_ptr())
            }
        };
    }
    match (first, (n - first) / 3) {
        (34.., 7) => r.answer_real(u64::from(answer!(f32).to_bits())),
        (34.., 8) => r.answer_real(answer!(f64).to_bits()),
        _ => r.answer(answer!(u64) as i64),
    }
}

/// A native method that a library's symbol is the name of.
pub struct Named {
    pub class: Object,
    pub name: CString,
    pub signature: CString,
    pub method: Id,
}

/// The ids of a class's native methods with these names and signatures, in their order, or `None` when it lacks one. The class isn't
/// started.
pub fn declared<'a>(e: Env, class: Object, wanted: impl Iterator<Item = (&'a CStr, &'a CStr)>) -> Option<Vec<Id>> {
    let lines: Vec<Vec<u8>> = wanted.map(|(name, signature)| [name.to_bytes(), signature.to_bytes()].concat()).collect();
    let text = e.string(&CString::new(lines.join(&b'\n')).ok()?);
    let found = ask(e, c"declared", c"(Ljava/lang/Class;Ljava/lang/String;)Ljava/lang/String;", &[class as i64, text as i64]);
    e.drop_local(text);
    let ids = e.text(found?);
    e.drop_local(found?);
    let ids: Vec<Id> = ids?.to_str().ok()?.split(' ').filter_map(|n| n.parse::<usize>().ok()).map(|n| n as Id).collect();
    (ids.len() == lines.len()).then_some(ids)
}

pub fn exported(e: Env, class_loader: Object, symbol: &CStr) -> Option<Named> {
    let text = e.string(symbol);
    let asked = [class_loader as i64, text as i64];
    let found = ask(e, c"exported", c"(Ljava/lang/ClassLoader;Ljava/lang/String;)[Ljava/lang/Object;", &asked);
    e.drop_local(text);
    let found = found?;
    let part = |n| {
        let object = e.item(found, n);
        let text = e.text(object);
        e.drop_local(object);
        text
    };
    let (name, signature, method) = (part(1), part(2), part(3));
    let class = e.item(found, 0);
    e.drop_local(found);
    let method = method?.to_str().ok()?.parse::<usize>().ok()?;
    Some(Named { class, name: name?, signature: signature?, method: method as Id })
}
