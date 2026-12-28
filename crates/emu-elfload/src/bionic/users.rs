//! Users and groups by number and by name. Android has no list of them on disk: the ones of the system are fixed, and
//! an app's is worked out from its number. Any other is not found, the Mac's own user too, as a number no phone gave
//! out is on a phone.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int};
use std::ptr::null_mut;

use super::set_errno;

/// The numbers libraries meet as the owner of a file or a permission's group.
const SYSTEM: [(u32, &str); 28] = [
    (0, "root"),
    (1, "daemon"),
    (2, "bin"),
    (3, "sys"),
    (1000, "system"),
    (1001, "radio"),
    (1002, "bluetooth"),
    (1003, "graphics"),
    (1004, "input"),
    (1005, "audio"),
    (1006, "camera"),
    (1007, "log"),
    (1010, "wifi"),
    (1011, "adb"),
    (1012, "install"),
    (1013, "media"),
    (1015, "sdcard_rw"),
    (1023, "media_rw"),
    (1028, "sdcard_r"),
    (2000, "shell"),
    (2001, "cache"),
    (3001, "net_bt_admin"),
    (3002, "net_bt"),
    (3003, "inet"),
    (3004, "net_raw"),
    (9997, "everybody"),
    (9998, "misc"),
    (9999, "nobody"),
];
/// The first app's number, the last's, and how far apart two users' are.
const APPS: std::ops::RangeInclusive<u32> = 10_000..=19_999;
const USER: u32 = 100_000;

pub(crate) fn name(id: u32) -> Option<String> {
    if let Some((_, name)) = SYSTEM.iter().find(|s| s.0 == id) {
        return Some((*name).to_owned());
    }
    APPS.contains(&(id % USER)).then(|| format!("u{}_a{}", id / USER, id % USER - APPS.start()))
}

pub(crate) fn id(name: &str) -> Option<u32> {
    if let Some((id, _)) = SYSTEM.iter().find(|s| s.1 == name) {
        return Some(*id);
    }
    let (user, app) = name.strip_prefix('u')?.split_once("_a")?;
    let number = |s: &str| s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse::<u32>().ok())?;
    let id = number(user)?.checked_mul(USER)?.checked_add(number(app)?.checked_add(*APPS.start())?)?;
    // Spelled as it would be told, and an app's.
    (self::name(id).as_deref() == Some(name)).then_some(id)
}

/// Android's `struct passwd`.
#[repr(C)]
pub struct User {
    name: *mut c_char,
    password: *mut c_char,
    user: u32,
    group: u32,
    about: *mut c_char,
    home: *mut c_char,
    shell: *mut c_char,
}

/// Android's `struct group`.
#[repr(C)]
pub struct Group {
    name: *mut c_char,
    password: *mut c_char,
    id: u32,
    members: *mut *mut c_char,
}

const NOT_FOUND: c_int = 2;
const TOO_SMALL: c_int = 34;
const SHELL: &CStr = c"/bin/sh";

fn home(id: u32) -> &'static CStr {
    if APPS.contains(&(id % USER)) { c"/data" } else { c"/" }
}

unsafe fn named(name: *const c_char) -> Option<u32> {
    id(unsafe { CStr::from_ptr(name) }.to_str().ok()?)
}

/// Puts `texts` one after the other in the caller's room, and answers where each went.
unsafe fn pack<const N: usize>(texts: [&CStr; N], to: *mut c_char, size: usize) -> Option<[*mut c_char; N]> {
    let all: usize = texts.iter().map(|t| t.count_bytes() + 1).sum();
    if to.is_null() || all > size {
        return None;
    }
    let mut at = to;
    Some(texts.map(|t| {
        let (here, bytes) = (at, t.to_bytes_with_nul());
        unsafe { std::ptr::copy_nonoverlapping(t.as_ptr(), here, bytes.len()) };
        at = unsafe { here.add(bytes.len()) };
        here
    }))
}

unsafe fn user(id: Option<u32>, to: *mut User, room: *mut c_char, size: usize, found: *mut *mut User) -> c_int {
    unsafe { found.write(null_mut()) };
    // One that isn't there is no failure.
    let Some((id, name)) = id.and_then(|id| Some((id, CString::new(name(id)?).ok()?))) else { return 0 };
    let Some([name, home, shell]) = (unsafe { pack([&name, home(id), SHELL], room, size) }) else { return TOO_SMALL };
    unsafe { to.write(User { name, password: null_mut(), user: id, group: id, about: null_mut(), home, shell }) };
    unsafe { found.write(to) };
    0
}

pub unsafe extern "C" fn getpwuid_r(id: u32, to: *mut User, room: *mut c_char, size: usize, found: *mut *mut User) -> c_int {
    unsafe { user(Some(id), to, room, size, found) }
}

pub unsafe extern "C" fn getpwnam_r(name: *const c_char, to: *mut User, room: *mut c_char, size: usize, found: *mut *mut User) -> c_int {
    unsafe { user(named(name), to, room, size, found) }
}

/// What this thread was last told, which stays until it asks again.
struct Told {
    user: User,
    group: Group,
    members: [*mut c_char; 2],
    room: [c_char; 128],
}

fn told<T>(f: impl FnOnce(&mut Told) -> *mut T) -> *mut T {
    thread_local!(static TOLD: RefCell<Box<Told>> = RefCell::new(Box::new(Told {
        user: User { name: null_mut(), password: null_mut(), user: 0, group: 0, about: null_mut(), home: null_mut(), shell: null_mut() },
        group: Group { name: null_mut(), password: null_mut(), id: 0, members: null_mut() },
        members: [null_mut(); 2],
        room: [0; 128],
    })));
    let r = TOLD.with(|t| f(&mut t.borrow_mut()));
    if r.is_null() {
        set_errno(NOT_FOUND);
    }
    r
}

fn told_user(id: Option<u32>) -> *mut User {
    told(|t| {
        let mut found = null_mut();
        // The room is more than the longest name takes.
        unsafe { user(id, &raw mut t.user, t.room.as_mut_ptr(), t.room.len(), &raw mut found) };
        found
    })
}

fn told_group(id: Option<u32>) -> *mut Group {
    told(|t| {
        let Some((id, name)) = id.and_then(|id| Some((id, CString::new(name(id)?).ok()?))) else { return null_mut() };
        let Some([name]) = (unsafe { pack([&name], t.room.as_mut_ptr(), t.room.len()) }) else { return null_mut() };
        // Its one member is the user of the same name.
        t.members = [name, null_mut()];
        t.group = Group { name, password: null_mut(), id, members: t.members.as_mut_ptr() };
        &raw mut t.group
    })
}

pub extern "C" fn getpwuid(id: u32) -> *mut User {
    told_user(Some(id))
}

pub unsafe extern "C" fn getpwnam(name: *const c_char) -> *mut User {
    told_user(unsafe { named(name) })
}

pub extern "C" fn getgrgid(id: u32) -> *mut Group {
    told_group(Some(id))
}

pub unsafe extern "C" fn getgrnam(name: *const c_char) -> *mut Group {
    told_group(unsafe { named(name) })
}
