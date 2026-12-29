//! Java's OpenGL ES and EGL (`android.opengl.GLES20`, `EGL14`, `javax.microedition.khronos`): their natives, which are in
//! Android's own libandroid_runtime, over the functions a library gets (gl.rs). There are about 1,200 of them, and almost all do
//! the same: hand over numbers, and where an array, a buffer or a string starts. So one function here answers for them all,
//! and reads in each one's signature what its arguments are.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::OnceLock;

use crate::calls::{self, Registers, ask};
use crate::jni::{Env, Id, Method, Object};
use crate::memory::Thunks;
use crate::thunk::{self, Moved};
use crate::{bitmap, gl, window};

/// What one argument of Java's is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Argument {
    /// A whole number, or a `boolean`.
    Number,
    Real,
    /// An array of numbers of this size, and whether the next argument says where in it to start.
    Array {
        size: usize,
        from: bool,
    },
    /// A `java.nio` one.
    Buffer,
    Text,
    /// How many, and then where they are.
    Texts,
    /// What EGL gave, in an object.
    Handle(Handle),
    /// Nothing that EGL is told.
    Unused,
}

/// The objects that keep a pointer of EGL's, by the field that has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    /// `android.opengl`'s.
    New,
    Display,
    Surface,
    Config,
    Context,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Nothing,
    Number,
    Truth,
    Long,
    Text,
    /// An `android.opengl` object, by its class.
    Made(&'static CStr),
}

/// The name without what only Java's has: `_` before one that Java wraps, and `Bounds` after one that is told how much its
/// buffer has, in a last argument more.
pub fn plain(name: &str) -> (&str, bool) {
    let name = name.strip_prefix('_').unwrap_or(name);
    name.strip_suffix("Bounds").map_or((name, false), |n| (n, true))
}

/// What the arguments and the answer are. `None` for one with something that isn't handed over here.
pub fn read(signature: &str, offsets: bool) -> Option<(Vec<Argument>, Answer)> {
    let (mut rest, answer) = signature.strip_prefix('(')?.split_once(')')?;
    let mut all = Vec::new();
    while let Some(first) = rest.bytes().next() {
        let of = if first == b'L' || rest.starts_with("[L") { rest.find(';')? + 1 } else { 1 + usize::from(first == b'[') };
        let one = rest.get(..of)?;
        rest = &rest[of..];
        let mut array = |size| {
            let from = offsets && rest.starts_with('I');
            rest = if from { &rest[1..] } else { rest };
            Argument::Array { size, from }
        };
        all.push(match one {
            "I" | "J" | "Z" => Argument::Number,
            "F" => Argument::Real,
            "[I" | "[F" => array(4),
            "[J" => array(8),
            "[S" => array(2),
            "[B" | "[Z" => array(1),
            "Ljava/lang/String;" => Argument::Text,
            "[Ljava/lang/String;" => Argument::Texts,
            "Ljava/lang/Object;" => Argument::Unused,
            _ if one.starts_with("Ljava/nio/") => Argument::Buffer,
            _ if one.starts_with("Landroid/opengl/EGL") => Argument::Handle(Handle::New),
            "Ljavax/microedition/khronos/egl/EGLDisplay;" => Argument::Handle(Handle::Display),
            "Ljavax/microedition/khronos/egl/EGLSurface;" => Argument::Handle(Handle::Surface),
            "Ljavax/microedition/khronos/egl/EGLConfig;" => Argument::Handle(Handle::Config),
            "Ljavax/microedition/khronos/egl/EGLContext;" => Argument::Handle(Handle::Context),
            _ => return None,
        });
    }
    let answer = match answer {
        "V" => Answer::Nothing,
        "I" => Answer::Number,
        "Z" => Answer::Truth,
        "J" => Answer::Long,
        "Ljava/lang/String;" => Answer::Text,
        "Landroid/opengl/EGLDisplay;" => Answer::Made(c"EGLDisplay"),
        "Landroid/opengl/EGLSurface;" => Answer::Made(c"EGLSurface"),
        "Landroid/opengl/EGLContext;" => Answer::Made(c"EGLContext"),
        "Landroid/opengl/EGLSync;" => Answer::Made(c"EGLSync"),
        "Landroid/opengl/EGLImage;" => Answer::Made(c"EGLImage"),
        _ => return None,
    };
    Some((all, answer))
}

/// How many numbers a function reads or writes where its array starts, as far as its name and its numbers say.
pub fn needed(name: &str, numbers: &[i64]) -> usize {
    let count = |n: usize| numbers.get(n).map_or(1, |&c| usize::try_from(c as i32).unwrap_or(0));
    let digits = |s: &str| {
        let mut sizes =
            s.bytes().take_while(|c| c.is_ascii_digit() || *c == b'x').filter(u8::is_ascii_digit).map(|c| usize::from(c - b'0'));
        (sizes.next().unwrap_or(1), sizes.next())
    };
    let (rest, at) = match name.strip_prefix("glProgram") {
        Some(rest) if rest.starts_with("Uniform") => (rest, 2),
        _ => (name.strip_prefix("gl").unwrap_or(name), 1),
    };
    if let Some(of) = rest.strip_prefix("UniformMatrix") {
        let (wide, high) = digits(of);
        return count(at).saturating_mul(wide * high.unwrap_or(wide));
    }
    if let Some(of) = rest.strip_prefix("Uniform").filter(|r| r.starts_with(|c: char| c.is_ascii_digit())) {
        return count(at).saturating_mul(digits(of).0);
    }
    if let Some(of) = rest.strip_prefix("VertexAttribI").or_else(|| rest.strip_prefix("VertexAttrib")) {
        return digits(of).0;
    }
    if (rest.starts_with("Gen") && !rest.starts_with("Generate")) || rest.starts_with("Delete") || rest == "DrawBuffers" {
        return count(0);
    }
    1
}

/// One native method.
#[derive(Debug)]
struct Native {
    name: CString,
    arguments: Vec<Argument>,
    answer: Answer,
    /// Those of Java's arguments that are on the stack.
    moved: Vec<Moved>,
    bounds: bool,
    /// Whether `null` may be given for an array: EGL 1.0's Java hands it on, the later ones say no.
    absent: bool,
    by: Way,
    function: OnceLock<Option<u64>>,
}
type Own = fn(Env, &Native, &[Given]) -> Option<i64>;
#[derive(Clone, Copy, Debug)]
enum Way {
    /// By its arguments alone.
    Plain,
    Own(Own),
}

/// An argument as it came.
#[derive(Clone, Copy, Debug)]
struct Given {
    value: i64,
    /// Where an array starts.
    from: i32,
}
impl Given {
    fn object(self) -> Object {
        self.value as usize as Object
    }
}

/// `Natives.openGlClasses`: has each of these classes ask for its natives when it is first used.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[cfg_attr(not(in_process), allow(dead_code))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_openGlClasses(e: Env, _class: Object, classes: Object, utilities: Object) -> u8 {
    let first = Method { name: c"_nativeClassInit".as_ptr(), signature: c"()V".as_ptr(), function: used as *const c_void };
    let mut done = true;
    for i in 0..e.length(classes) {
        let class = e.item(classes, i);
        done &= e.register(class, &[first]) == 0;
        e.drop_local(class);
    }
    // GLUtils has no such function, and few natives.
    used(e, utilities);
    u8::from(done && !e.thrown())
}

/// A class is used for the first time.
extern "C" fn used(e: Env, class: Object) {
    let Some(all) = ask(e, c"openGlNatives", c"(Ljava/lang/Class;)Ljava/lang/String;", &[class as i64]) else { return };
    let Some(text) = e.text(all) else { return };
    e.drop_local(all);
    let text = text.to_string_lossy();
    let mut natives = Vec::new();
    for line in text.lines() {
        // The class's package, whose arrays have an offset or not, and what it declares.
        let mut words = line.split(' ');
        let (Some(of), Some(name), Some(signature)) = (words.next(), words.next(), words.next()) else { continue };
        if let Some(n) = native(name, signature, of == "EGLImpl") {
            let (Ok(name), Ok(signature)) = (CString::new(name), CString::new(signature)) else { continue };
            natives.push((name, signature, n));
        }
    }
    let Some(mut area) = Thunks::new(natives.len()) else { return };
    let mut entries = Vec::new();
    for (_, _, n) in &mut natives {
        // For good: the class keeps what it has.
        let kept: &'static Native = Box::leak(Box::new(std::mem::replace(n, Native::none())));
        let code = thunk::variable(call as *const () as u64, std::ptr::from_ref(kept) as u64, calls::variable as *const () as u64);
        let Some(at) = area.push(&code) else { return };
        entries.push(at);
    }
    match area.finish() {
        Ok(a) => std::mem::forget(a),
        Err(why) => return say!("Java's OpenGL: {why}"),
    }
    let methods: Vec<_> = natives
        .iter()
        .zip(entries)
        .map(|((name, signature, _), at)| Method { name: name.as_ptr(), signature: signature.as_ptr(), function: at as *const c_void })
        .collect();
    if e.register(class, &methods) != 0 {
        say!("Java's OpenGL: a class didn't take its natives");
        e.describe();
        e.clear();
    }
}

impl Native {
    fn none() -> Native {
        let (name, by) = (CString::default(), Way::Plain);
        Native {
            name,
            arguments: Vec::new(),
            answer: Answer::Nothing,
            moved: Vec::new(),
            bounds: false,
            absent: false,
            by,
            function: OnceLock::new(),
        }
    }
}

fn native(name: &str, signature: &str, first_egl: bool) -> Option<Native> {
    let (plain, bounds) = plain(name);
    let own: Option<Own> = match plain {
        "eglChooseConfig" | "eglGetConfigs" => Some(configurations),
        "eglCreateWindowSurface" | "eglCreateWindowSurfaceTexture" => Some(window_surface),
        "eglInitialize" if first_egl => Some(initialize),
        "eglGetDisplay" => Some(|_, _, _| Some(call_gl(gl::find(c"eglGetDisplay")?, &[0], &[]))),
        "glShaderSource" => Some(shader_source),
        "glGetShaderInfoLog" => Some(|e, _, g| log(e, g, c"glGetShaderiv", 0x8b84, c"glGetShaderInfoLog")),
        "glGetShaderSource" if signature.ends_with("String;") => Some(|e, _, g| log(e, g, c"glGetShaderiv", 0x8b88, c"glGetShaderSource")),
        "glGetProgramInfoLog" => Some(|e, _, g| log(e, g, c"glGetProgramiv", 0x8b84, c"glGetProgramInfoLog")),
        "glGetProgramPipelineInfoLog" => Some(|e, _, g| log(e, g, c"glGetProgramPipelineiv", 0x8b84, c"glGetProgramPipelineInfoLog")),
        "glGetActiveAttrib" | "glGetActiveUniform" | "glGetTransformFeedbackVarying" if signature.ends_with("String;") => Some(active),
        "glGetActiveUniformBlockName" if signature.ends_with("String;") => Some(block_name),
        "native_getInternalFormat" => Some(|e, _, g| Some(picture(e, g[0].object()).map_or(-1, |p| p.format.into()))),
        "native_getType" => Some(|e, _, g| Some(picture(e, g[0].object()).map_or(-1, |p| p.kind.into()))),
        "native_texImage2D" => Some(image),
        "native_texSubImage2D" => Some(part_of_image),
        _ => None,
    };
    let absent = first_egl;
    let moved = calls::on_stack(signature.as_bytes(), false)?;
    let read = read(signature, !first_egl);
    let (arguments, answer) = match (own, read) {
        // Its own function knows what they are; here they are only to be brought.
        (Some(_), None) => (brought(signature, !first_egl)?, if signature.ends_with(")I") { Answer::Number } else { Answer::Truth }),
        (_, read) => read?,
    };
    // Not by their arguments alone, and not here yet: they answer nothing, and the run says so.
    const LEFT: [&str; 10] = [
        "eglCopyBuffers",
        "eglCreatePixmapSurface",
        "eglCreatePlatformPixmapSurface",
        "eglCreatePlatformWindowSurface",
        "glGetObjectLabel",
        "glGetObjectLabelKHR",
        "glGetObjectPtrLabel",
        "glGetObjectPtrLabelKHR",
        "glGetPointerv",
        "glGetProgramResourceName",
    ];
    if own.is_none() && (LEFT.contains(&plain) || !(plain.starts_with("gl") || plain.starts_with("egl"))) {
        return None;
    }
    let by = own.map_or(Way::Plain, Way::Own);
    Some(Native { name: CString::new(plain).ok()?, arguments, answer, moved, bounds, absent, by, function: OnceLock::new() })
}

/// The arguments of one with others than [`read`] knows: an object is whatever its own function takes it for.
fn brought(signature: &str, offsets: bool) -> Option<Vec<Argument>> {
    let mut simple = String::from("(");
    let mut rest = signature.strip_prefix('(')?.split_once(')')?.0;
    while !rest.is_empty() {
        let of = if rest.starts_with("[L") || rest.starts_with('L') { rest.find(';')? + 1 } else { 1 + usize::from(rest.starts_with('[')) };
        let one = &rest[..of];
        simple += match one {
            // As an array of pointers.
            _ if one.starts_with("[L") => "[J",
            _ if one.starts_with("Landroid/graphics/") => "Ljava/lang/Object;",
            _ => one,
        };
        rest = &rest[of..];
    }
    Some(read(&(simple + ")V"), offsets)?.0)
}

/// Calls one of `gl::find`'s functions, which take their arguments as Android's callers give them: past the eighth, eight
/// bytes each. What is too much is not looked at.
fn call_gl(at: u64, numbers: &[i64], reals: &[u32]) -> i64 {
    type F = unsafe extern "C" fn(
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        f64,
        f64,
        f64,
        f64,
        f64,
        f64,
        f64,
        f64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
    ) -> i64;
    let n = |i: usize| numbers.get(i).copied().unwrap_or(0);
    // A `float` is the low half of its register.
    let r = |i: usize| f64::from_bits(reals.get(i).map_or(0, |&r| u64::from(r)));
    // SAFETY: a function of OpenGL ES or EGL, with what its Java name's signature has. What a pointer among them leads to
    // stays for the call, and is as large as `needed` says or as the app answers for, as with Android's own.
    unsafe {
        let f = std::mem::transmute::<usize, F>(at as usize);
        f(
            n(0),
            n(1),
            n(2),
            n(3),
            n(4),
            n(5),
            n(6),
            n(7),
            r(0),
            r(1),
            r(2),
            r(3),
            r(4),
            r(5),
            r(6),
            r(7),
            n(8),
            n(9),
            n(10),
            n(11),
            n(12),
            n(13),
            n(14),
            n(15),
        )
    }
}

/// Every one of them ends here: x0 is the environment, x1 the class or the object, and then what Java gave.
extern "C" fn call(r: &mut Registers, stack: *const u8, native: u64) {
    // SAFETY: `used` made it, for good.
    let native = unsafe { &*(native as *const Native) };
    // SAFETY: the first argument of every native method.
    let e = unsafe { Env::of(r.whole(0)) };
    let answer = match native.by {
        Way::Plain => plainly(e, native, &given(r, stack, native)),
        Way::Own(own) => own(e, native, &given(r, stack, native)),
    };
    r.answer(match (answer, native.answer) {
        (None, _) | (_, Answer::Nothing) => 0,
        (Some(n), Answer::Truth) => i64::from(n as u32 != 0),
        (Some(n), Answer::Made(class)) => made(e, class, n),
        (Some(n), Answer::Text) if matches!(native.by, Way::Plain) => {
            // SAFETY: OpenGL's own string, or null.
            let text = (n != 0).then(|| unsafe { CStr::from_ptr(n as usize as *const c_char) });
            text.map_or(0, |t| e.string(t) as i64)
        }
        (Some(n), _) => n,
    });
}

fn made(e: Env, class: &CStr, handle: i64) -> i64 {
    let name = e.string(class);
    ask(e, c"openGlMade", c"(Ljava/lang/String;J)Ljava/lang/Object;", &[name as i64, handle]).map_or(0, |o| o as i64)
}

fn given(r: &Registers, stack: *const u8, native: &Native) -> Vec<Given> {
    let (mut whole, mut real, mut moved) = (2, 0, native.moved.iter());
    let mut next = |is_real: bool| {
        let at = if is_real { &mut real } else { &mut whole };
        *at += 1;
        if *at <= 8 {
            return if is_real { i64::from(r.real(*at - 1)) } else { r.whole(*at - 1) as i64 };
        }
        let Some(m) = moved.next() else { return 0 };
        let size = match m.kind {
            b'Z' | b'B' => 1,
            b'C' | b'S' => 2,
            b'I' | b'F' => 4,
            _ => 8,
        };
        // SAFETY: where `calls::on_stack` says that Apple's convention put it, in its size.
        unsafe {
            let at = stack.add(m.at as usize * size);
            match size {
                1 => i64::from(at.read()),
                2 => i64::from(at.cast::<i16>().read()),
                4 => i64::from(at.cast::<i32>().read()),
                _ => at.cast::<i64>().read(),
            }
        }
    };
    let each = |a: &Argument| Given {
        value: next(*a == Argument::Real),
        from: if matches!(a, Argument::Array { from: true, .. }) { next(false) as i32 } else { 0 },
    };
    native.arguments.iter().map(each).collect()
}

fn wrong(e: Env, class: &CStr, why: &str) {
    e.throw(class, &CString::new(why).unwrap_or_default());
}
const ARGUMENT: &CStr = c"java/lang/IllegalArgumentException";

/// What is held while a function is called, and given back after it.
enum Held {
    Array(Object, *mut c_void),
    #[allow(dead_code, reason = "kept for what points at them")]
    Text(CString),
    #[allow(dead_code, reason = "as above")]
    Texts(Vec<CString>, Vec<*const c_char>),
}

fn plainly(e: Env, native: &Native, given: &[Given]) -> Option<i64> {
    let name = native.name.to_string_lossy();
    let Some(at) = *native.function.get_or_init(|| gl::find(&native.name)) else {
        wrong(e, c"java/lang/UnsupportedOperationException", &format!("{name} is not in this renderer"));
        return None;
    };
    // First what asks Java something: with an array held, nothing may.
    let (mut numbers, mut reals, mut held) = (Vec::with_capacity(16), Vec::with_capacity(8), Vec::new());
    let mut arrays = Vec::new();
    for (a, g) in native.arguments.iter().zip(given) {
        match *a {
            Argument::Number => numbers.push(g.value),
            Argument::Real => reals.push(g.value as u32),
            Argument::Unused => numbers.push(0),
            Argument::Handle(h) => numbers.push(handle(e, h, g.object())),
            Argument::Text => {
                if g.value == 0 {
                    wrong(e, ARGUMENT, "a string == null");
                    return None;
                }
                let text = e.text(g.object())?;
                numbers.push(text.as_ptr() as i64);
                held.push(Held::Text(text));
            }
            Argument::Texts => {
                let texts = (0..if g.value == 0 { 0 } else { e.length(g.object()) })
                    .map(|i| e.text(e.item(g.object(), i)))
                    .collect::<Option<Vec<_>>>()?;
                let places: Vec<_> = texts.iter().map(|t| t.as_ptr()).collect();
                numbers.extend([places.len() as i64, places.as_ptr() as i64]);
                held.push(Held::Texts(texts, places));
            }
            Argument::Buffer => match buffer(e, g.object()) {
                At::Memory(at) => numbers.push(at),
                // It is read by later calls, when no array is held.
                At::Array(..) if native.bounds => {
                    wrong(e, ARGUMENT, "Must use a native order direct Buffer");
                    return None;
                }
                At::Array(array, from) => {
                    arrays.push((numbers.len(), array, i64::from(from)));
                    numbers.push(0);
                }
            },
            Argument::Array { size, .. } => {
                if g.value == 0 {
                    // The later EGL needn't say its version.
                    if !native.absent && name != "eglInitialize" {
                        wrong(e, ARGUMENT, "array == null");
                        return None;
                    }
                    numbers.push(0);
                    continue;
                }
                if g.from < 0 {
                    wrong(e, ARGUMENT, "offset < 0");
                    return None;
                }
                let needed = needed(&name, &numbers);
                if (e.length(g.object()).saturating_sub(g.from)) < i32::try_from(needed).unwrap_or(i32::MAX) {
                    wrong(e, ARGUMENT, &format!("length - offset < {needed} < needed"));
                    return None;
                }
                arrays.push((numbers.len(), g.object(), i64::from(g.from) * size as i64));
                numbers.push(0);
            }
        }
        if e.thrown() {
            return None;
        }
    }
    for (to, array, from) in arrays {
        let start = e.hold(array);
        if start.is_null() {
            break;
        }
        numbers[to] = start as i64 + from;
        held.push(Held::Array(array, start));
    }
    if native.bounds {
        numbers.pop();
    }
    let answer = call_gl(at, &numbers, &reals);
    for h in held.into_iter().rev() {
        if let Held::Array(array, start) = h {
            e.let_go(array, start);
        }
    }
    Some(if native.answer == Answer::Number { i64::from(answer as i32) } else { answer })
}

enum At {
    Memory(i64),
    /// One of Java's arrays, and how many bytes into it.
    Array(Object, i32),
}

/// `java.nio.NIOAccess`, and its three functions.
fn access(e: Env) -> Option<(Object, [Id; 3])> {
    static IT: OnceLock<Option<[usize; 4]>> = OnceLock::new();
    let found = IT.get_or_init(|| {
        let class = e.find(c"java/nio/NIOAccess");
        if class.is_null() {
            return None;
        }
        let class = e.global(class);
        let of = |name: &CStr, signature: &CStr| e.static_method(class, name.as_ptr(), signature.as_ptr()) as usize;
        let ids = [
            of(c"getBasePointer", c"(Ljava/nio/Buffer;)J"),
            of(c"getBaseArray", c"(Ljava/nio/Buffer;)Ljava/lang/Object;"),
            of(c"getBaseArrayOffset", c"(Ljava/nio/Buffer;)I"),
        ];
        (!ids.contains(&0)).then_some([class as usize, ids[0], ids[1], ids[2]])
    });
    found.map(|[class, a, b, c]| (class as Object, [a as Id, b as Id, c as Id]))
}

/// Where a buffer's next element is.
fn buffer(e: Env, buffer: Object) -> At {
    if buffer.is_null() {
        return At::Memory(0);
    }
    let Some((class, [pointer, array, offset])) = access(e) else { return At::Memory(0) };
    let with = [buffer as i64];
    match e.static_long(class, pointer, &with) {
        0 => {
            let of = e.call_static(class, array, &with);
            if of.is_null() { At::Memory(0) } else { At::Array(of, e.static_int(class, offset, &with)) }
        }
        at => At::Memory(at),
    }
}

fn handle(e: Env, h: Handle, object: Object) -> i64 {
    static FIELDS: [OnceLock<usize>; 5] = [const { OnceLock::new() }; 5];
    if object.is_null() {
        return 0;
    }
    let (n, name) = match h {
        Handle::New => (0, c"mHandle"),
        Handle::Display => (1, c"mEGLDisplay"),
        Handle::Surface => (2, c"mEGLSurface"),
        Handle::Config => (3, c"mEGLConfig"),
        Handle::Context => (4, c"mEGLContext"),
    };
    // An id stays good while its class is there, and these are the framework's.
    let id = FIELDS[n].get_or_init(|| e.field(e.class_of(object), name, c"J") as usize);
    if *id == 0 { 0 } else { e.long(object, *id as Id) }
}

/// `eglChooseConfig` and `eglGetConfigs`: the last array is told how many, and the one before it gets objects.
fn configurations(e: Env, native: &Native, g: &[Given]) -> Option<i64> {
    let chooses = native.name.as_c_str() == c"eglChooseConfig";
    let first = if native.absent { Handle::Display } else { Handle::New };
    let display = handle(e, first, g[0].object());
    let asked = if chooses { Some(ints(e, native, g[1])?) } else { None };
    let [to, room, count] = g[usize::from(chooses) + 1..] else { return None };
    let space = if to.value == 0 { 0 } else { usize::try_from(e.length(to.object()).saturating_sub(to.from)).unwrap_or(0) };
    let size = usize::try_from(room.value as i32).unwrap_or(0).min(space);
    let (mut found, mut n) = (vec![0i64; size], 0i32);
    let places = [if to.value == 0 { 0 } else { found.as_mut_ptr() as i64 }, size as i64, std::ptr::from_mut(&mut n) as i64];
    let at = gl::find(&native.name)?;
    let done = match &asked {
        Some(a) => call_gl(at, &[display, if a.is_empty() { 0 } else { a.as_ptr() as i64 }, places[0], places[1], places[2]], &[]),
        None => call_gl(at, &[display, places[0], places[1], places[2]], &[]),
    };
    if count.value != 0 {
        e.put_ints(count.object(), count.from, &[n]);
    }
    if done as u32 != 0 && to.value != 0 {
        // `EGL14`'s fills all of its array, as Android's does: with configurations of nothing behind the found ones.
        found.resize(if native.absent { size.min(usize::try_from(n).unwrap_or(0)) } else { space }, 0);
        for (i, c) in (0..).zip(&found) {
            let kind = e.string(if native.absent { c"EGLConfigImpl" } else { c"EGLConfig" });
            let one = ask(e, c"openGlMade", c"(Ljava/lang/String;J)Ljava/lang/Object;", &[kind as i64, *c])?;
            e.put_item(to.object(), to.from + i, one);
            e.drop_local(one);
            e.drop_local(kind);
        }
    }
    Some(done)
}

/// What an array of `int`s has from its offset on; nothing for `null`, where that may be.
fn ints(e: Env, native: &Native, g: Given) -> Option<Vec<c_int>> {
    if g.value == 0 {
        if native.absent {
            return Some(Vec::new());
        }
        wrong(e, ARGUMENT, "attrib_list == null");
        return None;
    }
    let mut all = e.ints(g.object());
    all.drain(..usize::try_from(g.from).unwrap_or(usize::MAX).min(all.len()));
    // Android asks for the end as well.
    if !all.contains(&0x3038) {
        wrong(e, ARGUMENT, "attrib_list must contain EGL_NONE!");
        return None;
    }
    Some(all)
}

/// A Surface, or a SurfaceTexture: the program's side tells them apart.
fn window_surface(e: Env, native: &Native, g: &[Given]) -> Option<i64> {
    let [display, config] = if native.absent { [Handle::Display, Handle::Config] } else { [Handle::New; 2] };
    let (display, config) = (handle(e, display, g[0].object()), handle(e, config, g[1].object()));
    let window = if g[2].value == 0 { None } else { window::of(e, g[2].object()) };
    let Some(window) = window else {
        wrong(e, ARGUMENT, "Make sure the SurfaceView or associated SurfaceHolder has a valid Surface");
        return None;
    };
    let asked = ints(e, native, g[3]);
    let made = asked.and_then(|a| {
        Some(call_gl(
            gl::find(c"eglCreateWindowSurface")?,
            &[display, config, window as i64, if a.is_empty() { 0 } else { a.as_ptr() as i64 }],
            &[],
        ))
    });
    // SAFETY: `window::of` held it, and the surface holds it by itself.
    unsafe { window::release(window) };
    made
}

/// EGL 1.0's: both numbers in one array.
fn initialize(e: Env, _: &Native, g: &[Given]) -> Option<i64> {
    let mut version = [0i32; 2];
    let to = version.as_mut_ptr() as i64;
    let done = call_gl(gl::find(c"eglInitialize")?, &[handle(e, Handle::Display, g[0].object()), to, to + 4], &[]);
    if g[1].value != 0 {
        let room = e.length(g[1].object()).clamp(0, 2) as usize;
        e.put_ints(g[1].object(), 0, &version[..room]);
    }
    Some(done)
}

fn shader_source(e: Env, _: &Native, g: &[Given]) -> Option<i64> {
    if g[1].value == 0 {
        wrong(e, ARGUMENT, "string == null");
        return None;
    }
    let text = e.text(g[1].object())?;
    let place = text.as_ptr();
    Some(call_gl(gl::find(c"glShaderSource")?, &[g[0].value, 1, std::ptr::from_ref(&place) as i64, 0], &[]))
}

/// How much `asks` says of `of` under this name.
fn told(asks: &CStr, of: i64, what: i64) -> Option<usize> {
    let mut n = 0i32;
    call_gl(gl::find(asks)?, &[of, what, std::ptr::from_mut(&mut n) as i64], &[]);
    Some(usize::try_from(n).unwrap_or(0))
}

/// A string of OpenGL's, in Java's.
fn java(e: Env, bytes: &[u8]) -> Option<i64> {
    Some(e.string(CStr::from_bytes_until_nul(bytes).unwrap_or(c"")) as i64)
}

fn log(e: Env, g: &[Given], asks: &CStr, length: i64, gets: &CStr) -> Option<i64> {
    let size = told(asks, g[0].value, length)?;
    let mut text = vec![0u8; size + 1];
    if size > 0 {
        call_gl(gl::find(gets)?, &[g[0].value, size as i64, 0, text.as_mut_ptr() as i64], &[]);
    }
    java(e, &text)
}

/// The variables of a program: the name is the answer, and the size and the type go in two arrays or buffers.
fn active(e: Env, native: &Native, g: &[Given]) -> Option<i64> {
    let length = match native.name.to_bytes() {
        b"glGetActiveAttrib" => 0x8b8a,
        b"glGetActiveUniform" => 0x8b87,
        _ => 0x8c76,
    };
    let size = told(c"glGetProgramiv", g[0].value, length)?.max(1);
    let (mut text, mut numbers) = (vec![0u8; size + 1], [0i32; 3]);
    let first = numbers.as_mut_ptr() as i64;
    let at = |i: i64| first + 4 * i;
    call_gl(gl::find(&native.name)?, &[g[0].value, g[1].value, size as i64, at(0), at(1), at(2), text.as_mut_ptr() as i64], &[]);
    for (to, (a, n)) in g[2..].iter().zip(native.arguments[2..].iter().zip(&numbers[1..])) {
        match a {
            _ if to.value == 0 => {}
            Argument::Array { .. } => e.put_ints(to.object(), to.from, &[*n]),
            _ => match buffer(e, to.object()) {
                At::Memory(0) => {}
                // SAFETY: a direct buffer of `int`s, at its next one: the app answers for its room, as with Android's own.
                At::Memory(at) => unsafe { (at as usize as *mut i32).write_unaligned(*n) },
                At::Array(array, from) => e.put_ints(array, from / 4, &[*n]),
            },
        }
        if e.thrown() {
            return None;
        }
    }
    java(e, &text)
}

fn block_name(e: Env, _: &Native, g: &[Given]) -> Option<i64> {
    let size = told(c"glGetProgramiv", g[0].value, 0x8a35)?.max(1);
    let mut text = vec![0u8; size + 1];
    call_gl(gl::find(c"glGetActiveUniformBlockName")?, &[g[0].value, g[1].value, size as i64, 0, text.as_mut_ptr() as i64], &[]);
    java(e, &text)
}

/// A Bitmap as OpenGL has it.
struct Picture {
    format: i32,
    kind: i32,
    width: i64,
    height: i64,
    pixels: Vec<u64>,
}
fn picture(e: Env, b: Object) -> Option<Picture> {
    let (info, pixels) = if b.is_null() { None } else { bitmap::copied(e, b) }?;
    // GL_RGBA, GL_RGB and GL_ALPHA, and how many bits.
    let (format, kind) = match info.format {
        1 => (0x1908, 0x1401),
        4 => (0x1907, 0x8363),
        7 => (0x1908, 0x8033),
        8 => (0x1906, 0x1401),
        9 => (0x1908, 0x140b),
        _ => return None,
    };
    Some(Picture { format, kind, width: info.width.into(), height: info.height.into(), pixels })
}

fn or(n: i64, else_: i32) -> i64 {
    if (n as i32) < 0 { else_.into() } else { n }
}

/// `GLUtils.texImage2D`: -1 says that the Bitmap's kind is none of OpenGL's.
fn image(e: Env, _: &Native, g: &[Given]) -> Option<i64> {
    let Some(p) = picture(e, g[3].object()) else { return Some(-1) };
    let (inside, kind) = (or(g[2].value, p.format), or(g[4].value, p.kind));
    call_gl(
        gl::find(c"glTexImage2D")?,
        &[g[0].value, g[1].value, inside, p.width, p.height, g[5].value, p.format.into(), kind, p.pixels.as_ptr() as i64],
        &[],
    );
    Some(0)
}
fn part_of_image(e: Env, _: &Native, g: &[Given]) -> Option<i64> {
    let Some(p) = picture(e, g[4].object()) else { return Some(-1) };
    let (format, kind) = (or(g[5].value, p.format), or(g[6].value, p.kind));
    let [target, level, x, y] = [0, 1, 2, 3].map(|i| g[i].value);
    call_gl(gl::find(c"glTexSubImage2D")?, &[target, level, x, y, p.width, p.height, format, kind, p.pixels.as_ptr() as i64], &[]);
    Some(0)
}
