//! Files. Flags, the `*at` directory and structures differ.

use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::mem::MaybeUninit;

use super::{fonts, put, same_but_errno, set_errno, unsupported};
use crate::sys::{self, TimeSpec};

type Path = *const c_char;

same_but_errno! {
    chdir(path: Path) -> c_int;
    fchdir(directory: c_int) -> c_int;
    ftruncate(file: c_int, size: i64) -> c_int;
    truncate(path: Path, size: i64) -> c_int;
    symlink(to: Path, path: Path) -> c_int;
    rename(from: Path, to: Path) -> c_int;
    rmdir(path: Path) -> c_int;
    remove(path: Path) -> c_int;
    getcwd(to: *mut c_char, size: usize) -> *mut c_char;
    mkstemp(name: *mut c_char) -> c_int;
    readlink(path: Path, to: *mut c_char, size: usize) -> i64;
    unlink(path: Path) -> c_int;
    fchown(file: c_int, user: c_uint, group: c_uint) -> c_int;
    chown(path: Path, user: c_uint, group: c_uint) -> c_int;
    lchown(path: Path, user: c_uint, group: c_uint) -> c_int;
}

pub unsafe extern "C" fn access(path: Path, mode: c_int) -> c_int {
    let own = unsafe { fonts::file(path) };
    put(unsafe { sys::access(own.as_deref().map_or(path, CStr::as_ptr), mode) })
}

/// Android's refuses every flag, and any other mode.
pub unsafe extern "C" fn faccessat(directory: c_int, path: Path, mode: c_int, flags: c_int) -> c_int {
    if flags != 0 || mode & !7 != 0 {
        set_errno(22);
        return -1;
    }
    let own = unsafe { fonts::file(path) };
    put(unsafe { sys::faccessat(at(directory), own.as_deref().map_or(path, CStr::as_ptr), mode, 0) })
}

fn open_flags(flags: c_int) -> c_int {
    // Android's and the Mac's, those of several bits before those of one.
    const FLAGS: [(c_int, c_int); 12] = [
        (0x40, 0x200),
        (0x80, 0x800),
        (0x100, 0x2_0000),
        (0x200, 0x400),
        (0x400, 8),
        (0x800, 4),
        (0x4000, 0x10_0000),
        (0x8000, 0x100),
        // O_LARGEFILE
        (0x2_0000, 0),
        (0x8_0000, 0x100_0000),
        // O_SYNC, and O_DSYNC alone
        (0x10_1000, 0x80),
        (0x1000, 0x40_0000),
    ];
    let (mut out, mut left) = (flags & 3, flags & !3);
    for (android, mac) in FLAGS {
        if left & android == android {
            out |= mac;
            left &= !android;
        }
    }
    if left == 0 { out } else { unsupported("open", "the flags", i64::from(left)) }
}

/// Android's AT_FDCWD is another number.
fn at(directory: c_int) -> c_int {
    if directory == -100 { -2 } else { directory }
}

fn at_flags(flags: c_int, removes: bool) -> c_int {
    let left = flags & !(0x100 | if removes { 0x200 } else { 0 });
    if left != 0 {
        unsupported("a file function", "the flags", i64::from(left));
    }
    (if flags & 0x100 == 0 { 0 } else { 0x20 }) | if flags & 0x200 == 0 { 0 } else { 0x80 }
}

/// Variadic on Android, where that makes no difference to a caller with one more integer.
pub unsafe extern "C" fn open(path: Path, flags: c_int, mode: c_uint) -> c_int {
    if let Some(file) = unsafe { super::proc::open(path, flags) } {
        return file;
    }
    let own = unsafe { fonts::file(path) };
    put(unsafe { sys::open(own.as_deref().map_or(path, CStr::as_ptr), open_flags(flags), mode) })
}

/// `open` with `O_WRONLY | O_CREAT | O_TRUNC`, which are 1, 0o100 and 0o1000 on Android.
pub unsafe extern "C" fn creat(path: Path, mode: c_uint) -> c_int {
    // SAFETY: as `open`.
    unsafe { open(path, 0o1101, mode) }
}

pub unsafe extern "C" fn openat(directory: c_int, path: Path, flags: c_int, mode: c_uint) -> c_int {
    if let Some(file) = unsafe { super::proc::open(path, flags) } {
        return file;
    }
    let own = unsafe { fonts::file(path) };
    put(unsafe { sys::openat(at(directory), own.as_deref().map_or(path, CStr::as_ptr), open_flags(flags), mode) })
}

/// Android's `struct stat`.
#[repr(C)]
#[derive(Default)]
pub struct Stat {
    dev: u64,
    ino: u64,
    pub mode: u32,
    nlink: u32,
    uid: u32,
    gid: u32,
    rdev: u64,
    pad: u64,
    size: i64,
    blksize: i32,
    pad2: i32,
    blocks: i64,
    accessed: TimeSpec,
    modified: TimeSpec,
    changed: TimeSpec,
    unused: [u32; 2],
}
const _: () = assert!(size_of::<Stat>() == 128);

unsafe fn put_stat(to: *mut Stat, ask: impl FnOnce(*mut sys::Stat) -> c_int) -> c_int {
    let mut s = MaybeUninit::uninit();
    let r = put(ask(s.as_mut_ptr()));
    if r == 0 {
        let s = unsafe { s.assume_init() };
        let stat = Stat {
            dev: u64::from(s.dev as u32),
            ino: s.ino,
            mode: u32::from(s.mode),
            nlink: u32::from(s.nlink),
            uid: s.uid,
            gid: s.gid,
            rdev: u64::from(s.rdev as u32),
            size: s.size,
            blksize: s.blksize,
            blocks: s.blocks,
            accessed: s.accessed,
            modified: s.modified,
            changed: s.changed,
            ..Stat::default()
        };
        unsafe { to.write(stat) };
    }
    r
}

pub unsafe extern "C" fn stat(path: Path, to: *mut Stat) -> c_int {
    let own = unsafe { fonts::file(path) };
    unsafe { put_stat(to, |s| sys::stat(own.as_deref().map_or(path, CStr::as_ptr), s)) }
}

pub unsafe extern "C" fn lstat(path: Path, to: *mut Stat) -> c_int {
    let own = unsafe { fonts::file(path) };
    unsafe { put_stat(to, |s| sys::lstat(own.as_deref().map_or(path, CStr::as_ptr), s)) }
}

/// `read` and `write`, where the file may be one of Linux's that a Mac has none of.
pub unsafe extern "C" fn read(file: c_int, to: *mut c_void, size: usize) -> isize {
    unsafe { super::events::read(file, to, size).unwrap_or_else(|| put(sys::read(file, to, size))) }
}
pub unsafe extern "C" fn write(file: c_int, from: *const c_void, size: usize) -> isize {
    unsafe { super::events::write(file, from, size).unwrap_or_else(|| put(sys::write(file, from, size))) }
}

pub unsafe extern "C" fn fstat(file: c_int, to: *mut Stat) -> c_int {
    unsafe { put_stat(to, |s| sys::fstat(file, s)) }
}

pub unsafe extern "C" fn fstatat(directory: c_int, path: Path, to: *mut Stat, flags: c_int) -> c_int {
    let own = unsafe { fonts::file(path) };
    unsafe { put_stat(to, |s| sys::fstatat(at(directory), own.as_deref().map_or(path, CStr::as_ptr), s, at_flags(flags, false))) }
}

pub unsafe extern "C" fn statvfs(path: Path, to: *mut [u64; 14]) -> c_int {
    unsafe { volume(|s| sys::statvfs(path, s), to) }
}
unsafe fn volume(ask: impl FnOnce(*mut sys::StatVfs) -> c_int, to: *mut [u64; 14]) -> c_int {
    let mut s = MaybeUninit::uninit();
    let r = put(ask(s.as_mut_ptr()));
    if r == 0 {
        let s = unsafe { s.assume_init() };
        let [blocks, free, available, files, files_free, files_available] = s.counts.map(u64::from);
        // Of the flags, "read-only" and "no setuid" are the same. The last three words are unused.
        let all =
            [s.block, s.fragment, blocks, free, available, files, files_free, files_available, s.id, s.flags & 3, s.longest_name, 0, 0, 0];
        unsafe { to.write(all) };
    }
    r
}

/// Android's `struct statfs`: the kind of file system, which is said to be ext4, as a phone's may be; the Mac's have
/// numbers of their own.
pub unsafe extern "C" fn statfs(path: Path, to: *mut [u64; 15]) -> c_int {
    unsafe { short(|s| statvfs(path, s), to) }
}
pub unsafe extern "C" fn fstatfs(file: c_int, to: *mut [u64; 15]) -> c_int {
    unsafe { short(|s| volume(|v| sys::fstatvfs(file, v), s), to) }
}
unsafe fn short(ask: impl FnOnce(*mut [u64; 14]) -> c_int, to: *mut [u64; 15]) -> c_int {
    let mut s = [0; 14];
    let r = ask(&raw mut s);
    if r == 0 {
        let [block, fragment, blocks, free, available, files, files_free, _, id, flags, longest_name, ..] = s;
        unsafe { to.write([0xef53, block, blocks, free, available, files, files_free, id, longest_name, fragment, flags, 0, 0, 0, 0]) };
    }
    r
}

/// Android's `struct dirent`.
#[repr(C)]
pub struct Entry {
    ino: u64,
    offset: i64,
    length: u16,
    kind: u8,
    name: [c_char; 256],
}

pub struct Directory {
    host: *mut c_void,
    entry: Entry,
}

fn directory(host: *mut c_void) -> *mut Directory {
    if put(host).is_null() {
        return std::ptr::null_mut();
    }
    let entry = Entry { ino: 0, offset: 0, length: size_of::<Entry>() as u16, kind: 0, name: [0; 256] };
    Box::into_raw(Box::new(Directory { host, entry }))
}

pub unsafe extern "C" fn opendir(path: Path) -> *mut Directory {
    let own = unsafe { fonts::file(path) };
    directory(unsafe { sys::opendir(own.as_deref().map_or(path, CStr::as_ptr)) })
}

pub unsafe extern "C" fn fdopendir(file: c_int) -> *mut Directory {
    directory(unsafe { sys::fdopendir(file) })
}

pub unsafe extern "C" fn closedir(d: *mut Directory) -> c_int {
    let d = unsafe { Box::from_raw(d) };
    put(unsafe { sys::closedir(d.host) })
}

pub unsafe extern "C" fn dirfd(d: *mut Directory) -> c_int {
    unsafe { sys::dirfd((*d).host) }
}

pub unsafe extern "C" fn readdir(d: *mut Directory) -> *mut Entry {
    let d = unsafe { &mut *d };
    // At the end it answers null too, and leaves errno alone.
    let before = super::errno();
    set_errno(0);
    let found = unsafe { sys::readdir(d.host) };
    if found.is_null() {
        if super::errno() == 0 {
            set_errno(before)
        } else {
            let _ = put(found);
        }
        return std::ptr::null_mut();
    }
    set_errno(before);
    // Only what the entry has: its record ends with its name.
    unsafe {
        d.entry.ino = (&raw const (*found).ino).read();
        d.entry.offset = (&raw const (*found).offset).read() as i64;
        d.entry.kind = (&raw const (*found).kind).read();
        sys::strlcpy(d.entry.name.as_mut_ptr(), (&raw const (*found).name).cast(), d.entry.name.len());
    }
    &mut d.entry
}

pub unsafe extern "C" fn unlinkat(directory: c_int, path: Path, flags: c_int) -> c_int {
    put(unsafe { sys::unlinkat(at(directory), path, at_flags(flags, true)) })
}

// Android's mode_t has 32 bits and the Mac's 16, which its functions take to be all there is.
pub unsafe extern "C" fn fchmodat(directory: c_int, path: Path, mode: u32, flags: c_int) -> c_int {
    put(unsafe { sys::fchmodat(at(directory), path, mode as u16, at_flags(flags, false)) })
}

pub unsafe extern "C" fn chmod(path: Path, mode: u32) -> c_int {
    put(unsafe { sys::chmod(path, mode as u16) })
}

pub unsafe extern "C" fn fchmod(file: c_int, mode: u32) -> c_int {
    put(unsafe { sys::fchmod(file, mode as u16) })
}

pub unsafe extern "C" fn mkdir(path: Path, mode: u32) -> c_int {
    put(unsafe { sys::mkdir(path, mode as u16) })
}

pub unsafe extern "C" fn mkdirat(directory: c_int, path: Path, mode: u32) -> c_int {
    put(unsafe { sys::mkdirat(at(directory), path, mode as u16) })
}

pub unsafe extern "C" fn mkfifo(path: Path, mode: u32) -> c_int {
    put(unsafe { sys::mkfifo(path, mode as u16) })
}

pub unsafe extern "C" fn readlinkat(directory: c_int, path: Path, to: *mut c_char, size: usize) -> isize {
    put(unsafe { sys::readlinkat(at(directory), path, to, size) })
}

pub unsafe extern "C" fn renameat(from_directory: c_int, from: Path, to_directory: c_int, to: Path) -> c_int {
    put(unsafe { sys::renameat(at(from_directory), from, at(to_directory), to) })
}

pub unsafe extern "C" fn symlinkat(to: Path, directory: c_int, path: Path) -> c_int {
    put(unsafe { sys::symlinkat(to, at(directory), path) })
}

/// Linux's: of a symbolic link itself, unless AT_SYMLINK_FOLLOW asks for what it leads to.
pub unsafe extern "C" fn linkat(from_directory: c_int, from: Path, to_directory: c_int, to: Path, flags: c_int) -> c_int {
    if flags & !0x400 != 0 {
        unsupported("linkat", "the flags", i64::from(flags));
    }
    put(unsafe { sys::linkat(at(from_directory), from, at(to_directory), to, if flags == 0 { 0 } else { 0x40 }) })
}

pub unsafe extern "C" fn umask(mask: u32) -> u32 {
    u32::from(unsafe { sys::umask((mask & 0o777) as u16) })
}

/// Android links a link itself.
pub unsafe extern "C" fn link(from: Path, to: Path) -> c_int {
    put(unsafe { sys::linkat(-2, from, -2, to, 0) })
}

pub unsafe extern "C" fn utimensat(directory: c_int, path: Path, times: *const [TimeSpec; 2], flags: c_int) -> c_int {
    const NOW: i64 = (1 << 30) - 1;
    const OMIT: i64 = (1 << 30) - 2;
    let times = unsafe { times.as_ref() }.map(|t| {
        t.map(|t| TimeSpec {
            nanoseconds: match t.nanoseconds {
                NOW => -1,
                OMIT => -2,
                n => n,
            },
            ..t
        })
    });
    let times = times.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
    if path.is_null() {
        return put(unsafe { sys::futimens(directory, times) });
    }
    put(unsafe { sys::utimensat(at(directory), path, times, at_flags(flags, false)) })
}

/// Linux's, which copies from a file to anything.
pub unsafe extern "C" fn sendfile(to: c_int, from: c_int, offset: *mut i64, size: usize) -> i64 {
    let mut room = vec![0u8; size.min(65536)];
    let offset = unsafe { offset.as_mut() };
    let mut position = offset.as_ref().map(|o| **o);
    let mut done = 0;
    while done < size {
        let want = room.len().min(size - done);
        let got = match position {
            Some(p) => unsafe { sys::pread(from, room.as_mut_ptr().cast(), want, p) },
            None => unsafe { sys::read(from, room.as_mut_ptr().cast(), want) as i64 },
        };
        let sent = if got > 0 { unsafe { sys::write(to, room.as_ptr().cast(), got as usize) as i64 } } else { got };
        if sent > 0 {
            done += sent as usize;
            position = position.map(|p| p + sent);
        }
        if sent == got && got > 0 {
            continue;
        }
        if got > 0 && position.is_none() {
            // What was read and not sent is read again next time.
            let why = super::errno();
            unsafe { sys::lseek(from, sent.max(0) - got, 1) };
            set_errno(why);
        }
        if sent < 0 && done == 0 {
            return put(-1i64);
        }
        break;
    }
    if let (Some(o), Some(p)) = (offset, position) {
        *o = p;
    }
    done as i64
}

pub unsafe extern "C" fn pathconf(path: Path, name: c_int) -> c_long {
    let host = match name {
        0 => 18,
        1..=4 => name,
        // Android's PATH_MAX; the Mac's is 1024.
        5 => return if put(unsafe { sys::access(path, 0) }) == 0 { 4096 } else { -1 },
        6 => 6,
        _ => unsupported("pathconf", "the name", i64::from(name)),
    };
    put(unsafe { sys::pathconf(path, host) })
}

pub unsafe extern "C" fn ioctl(file: c_int, request: c_uint, argument: *mut c_int) -> c_int {
    match request {
        // FIONREAD
        0x541b => put(unsafe { sys::ioctl(file, 0x4004_667f as c_ulong, argument) }),
        // RNDGETENTCNT: Linux's pool is always full since 5.18.
        0x8004_5200 => {
            unsafe { argument.write(256) };
            0
        }
        // F2FS's own, which SQLite asks any file it opens: "not of this file".
        r if r >> 8 & 0xff == 0xf5 => {
            set_errno(25);
            -1
        }
        _ => unsupported("ioctl", "the request", i64::from(request)),
    }
}

/// XATTR_NOFOLLOW: of a link itself. The Mac has the `l` functions as this option.
const OF_LINK: c_int = 1;

pub unsafe extern "C" fn getxattr(path: Path, name: *const c_char, to: *mut c_void, size: usize) -> isize {
    put(unsafe { sys::getxattr(path, name, to, size, 0, 0) })
}

pub unsafe extern "C" fn lgetxattr(path: Path, name: *const c_char, to: *mut c_void, size: usize) -> isize {
    put(unsafe { sys::getxattr(path, name, to, size, 0, OF_LINK) })
}

pub unsafe extern "C" fn listxattr(path: Path, to: *mut c_char, size: usize) -> isize {
    put(unsafe { sys::listxattr(path, to, size, 0) })
}

pub unsafe extern "C" fn llistxattr(path: Path, to: *mut c_char, size: usize) -> isize {
    put(unsafe { sys::listxattr(path, to, size, OF_LINK) })
}

pub unsafe extern "C" fn fgetxattr(file: c_int, name: *const c_char, to: *mut c_void, size: usize) -> isize {
    put(unsafe { sys::fgetxattr(file, name, to, size, 0, 0) })
}

pub unsafe extern "C" fn fsetxattr(file: c_int, name: *const c_char, from: *const c_void, size: usize, flags: c_int) -> c_int {
    let Some(flags) = attribute_flags(flags) else { return -1 };
    put(unsafe { sys::fsetxattr(file, name, from, size, 0, flags) })
}

/// XATTR_CREATE and XATTR_REPLACE are 1 and 2, the Mac's 2 and 4.
fn attribute_flags(flags: c_int) -> Option<c_int> {
    if flags & !3 != 0 {
        set_errno(22);
        return None;
    }
    Some(flags << 1)
}

pub unsafe extern "C" fn setxattr(path: Path, name: *const c_char, from: *const c_void, size: usize, flags: c_int) -> c_int {
    unsafe { set_attribute(path, name, from, size, flags, 0) }
}

pub unsafe extern "C" fn lsetxattr(path: Path, name: *const c_char, from: *const c_void, size: usize, flags: c_int) -> c_int {
    unsafe { set_attribute(path, name, from, size, flags, OF_LINK) }
}

unsafe fn set_attribute(path: Path, name: *const c_char, from: *const c_void, size: usize, flags: c_int, link: c_int) -> c_int {
    let Some(flags) = attribute_flags(flags) else { return -1 };
    put(unsafe { sys::setxattr(path, name, from, size, 0, flags | link) })
}

pub unsafe extern "C" fn lseek(file: c_int, offset: i64, whence: c_int) -> i64 {
    // SEEK_DATA and SEEK_HOLE are the other way round.
    let whence = match whence {
        3 => 4,
        4 => 3,
        w => w,
    };
    put(unsafe { sys::lseek(file, offset, whence) })
}

pub unsafe extern "C" fn pipe2(files: *mut [c_int; 2], flags: c_int) -> c_int {
    if flags & !0x8_0800 != 0 {
        set_errno(22);
        return -1;
    }
    if put(unsafe { sys::pipe(files.cast()) }) != 0 {
        return -1;
    }
    // Not at once as on Android: a fork on another thread between the calls would inherit them.
    for file in unsafe { *files } {
        if flags & 0x8_0000 != 0 {
            unsafe { sys::fcntl(file, 2, 1 as c_int) };
        }
        if flags & 0x800 != 0 {
            unsafe { sys::fcntl(file, 4, 4 as c_int) };
        }
    }
    0
}

pub unsafe extern "C" fn realpath(path: Path, to: *mut c_char) -> *mut c_char {
    let real = put(unsafe { sys::realpath(path, std::ptr::null_mut()) });
    if real.is_null() || to.is_null() {
        return real;
    }
    // Android's PATH_MAX, which the caller has room for.
    let length = unsafe { sys::strlcpy(to, real, 4096) };
    unsafe { sys::free(real.cast()) };
    if length >= 4096 {
        set_errno(36);
        return std::ptr::null_mut();
    }
    to
}

/// No flags is `pipe`.
pub unsafe extern "C" fn pipe(files: *mut [c_int; 2]) -> c_int {
    unsafe { pipe2(files, 0) }
}

/// Seconds and microseconds, a `struct timeval` whose second number is a `long` on Android and an `int` here.
pub unsafe extern "C" fn gettimeofday(to: *mut [i64; 2], zone: *mut [c_int; 2]) -> c_int {
    let mut now = TimeSpec { seconds: 0, nanoseconds: 0 };
    let r = put(unsafe { sys::clock_gettime(0, &mut now) });
    if r == 0 && !to.is_null() {
        unsafe { *to = [now.seconds, now.nanoseconds / 1000] };
    }
    if r == 0 && !zone.is_null() {
        // Linux's own, which nothing sets.
        unsafe { *zone = [0, 0] };
    }
    r
}

pub unsafe extern "C" fn utimes(path: Path, times: *const [[i64; 2]; 2]) -> c_int {
    unsafe { set_times(path, times, 0) }
}
/// Of a link itself.
pub unsafe extern "C" fn lutimes(path: Path, times: *const [[i64; 2]; 2]) -> c_int {
    unsafe { set_times(path, times, 0x20) }
}
unsafe fn set_times(path: Path, times: *const [[i64; 2]; 2], flags: c_int) -> c_int {
    if times.is_null() {
        return put(unsafe { sys::utimensat(-2, path, std::ptr::null(), flags) });
    }
    let times = unsafe { *times };
    if times.iter().any(|t| !(0..1_000_000).contains(&t[1])) {
        set_errno(22);
        return -1;
    }
    let times = times.map(|t| TimeSpec { seconds: t[0], nanoseconds: t[1] * 1000 });
    put(unsafe { sys::utimensat(-2, path, &times, flags) })
}
/// `struct utimbuf`: when it was read and written, in seconds.
pub unsafe extern "C" fn utime(path: Path, times: *const [i64; 2]) -> c_int {
    let times = unsafe { times.as_ref() }.map(|t| t.map(|t| [t, 0]));
    unsafe { utimes(path, times.as_ref().map_or(std::ptr::null(), std::ptr::from_ref)) }
}
pub unsafe extern "C" fn rewinddir(d: *mut Directory) {
    unsafe { sys::rewinddir((*d).host) }
}
/// An open file's length; `None`, with the reason in `errno`, for none.
pub unsafe fn length(file: c_int) -> Option<i64> {
    let mut s = MaybeUninit::<Stat>::uninit();
    (unsafe { fstat(file, s.as_mut_ptr()) } == 0).then(|| unsafe { s.assume_init() }.size)
}

/// What tells a file from every other: its disk and its number there.
pub fn which(file: c_int) -> Option<(i32, u64)> {
    let mut s = MaybeUninit::<sys::Stat>::uninit();
    // SAFETY: a place for one, which is read when it was written.
    unsafe { (sys::fstat(file, s.as_mut_ptr()) == 0).then(|| s.assume_init()).map(|s| (s.dev, s.ino)) }
}

/// An answer of its own for each caller. It answers an error's number.
pub unsafe extern "C" fn readdir_r(d: *mut Directory, entry: *mut Entry, to: *mut *mut Entry) -> c_int {
    let before = super::errno();
    set_errno(0);
    let found = unsafe { readdir(d) };
    let failed = super::errno();
    set_errno(before);
    unsafe {
        if !found.is_null() {
            std::ptr::copy_nonoverlapping(found, entry, 1);
        }
        to.write(if found.is_null() { found } else { entry });
    }
    if found.is_null() { failed } else { 0 }
}
