//! Host names and addresses: `getaddrinfo`, `freeaddrinfo`, `gai_strerror` and `getnameinfo` of bionic (Android 16;
//! `netdb.h`, `dns/net/getaddrinfo.c`, `dns/net/getnameinfo.c`) over the process's own, which look names up.
//!
//! Nothing of Android's goes to glibc as it is: its `struct addrinfo` has `ai_canonname` before `ai_addr` where glibc's
//! has them the other way, its `EAI_*`, `AI_*` and `NI_*` have other numbers, and its `gai_strerror` has other texts. So
//! the hints are checked as bionic checks them and given to glibc in glibc's structure and numbers (and never as a null
//! pointer: glibc's default for no hints is `AI_ADDRCONFIG`, bionic's is none), the list that comes back is copied into
//! a list of Android's layout that `freeaddrinfo` frees, and each error number is turned into Android's.
//!
//! What is not the same as bionic: a name that isn't a number is looked up by glibc, in the host's own files and
//! resolver, not by Android's netd; bionic's check that a `socktype` and a `protocol` go together is left to glibc,
//! which refuses the same pairs with its own error; `getnameinfo` leaves the choice of the numeric form for a
//! multicast or reserved address to glibc.

use std::ffi::{CStr, CString, c_char, c_int, c_void};

use crate::network::{self, Network};

unsafe extern "C" {
    #[link_name = "socket"]
    fn glibc_socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int;
    fn __errno_location() -> *mut c_int;
    #[link_name = "connect"]
    fn glibc_connect(file: c_int, to: *const u8, size: u32) -> c_int;
    #[link_name = "sendto"]
    fn glibc_sendto(file: c_int, data: *const c_void, len: usize, flags: c_int, to: *const c_void, size: u32) -> isize;
    #[link_name = "getaddrinfo"]
    fn glibc_getaddrinfo(node: *const c_char, service: *const c_char, hints: *const Glibc, to: *mut *mut Glibc) -> c_int;
    #[link_name = "freeaddrinfo"]
    fn glibc_freeaddrinfo(list: *mut Glibc);
    #[link_name = "gethostbyname_r"]
    fn glibc_gethostbyname_r(
        name: *const c_char,
        entry: *mut c_void,
        buffer: *mut c_char,
        size: usize,
        result: *mut *mut c_void,
        error: *mut c_int,
    ) -> c_int;
    #[link_name = "getnameinfo"]
    fn glibc_getnameinfo(
        sa: *const u8,
        salen: u32,
        host: *mut c_char,
        hostlen: u32,
        serv: *mut c_char,
        servlen: u32,
        flags: c_int,
    ) -> c_int;
}

/// Android's `struct addrinfo`.
#[repr(C)]
pub struct Found {
    flags: c_int,
    family: c_int,
    kind: c_int,
    protocol: c_int,
    size: u32,
    name: *mut c_char,
    address: *mut u8,
    next: *mut Found,
}

/// glibc's `struct addrinfo`: the address, then the name.
#[repr(C)]
struct Glibc {
    flags: c_int,
    family: c_int,
    kind: c_int,
    protocol: c_int,
    size: u32,
    address: *mut u8,
    name: *mut c_char,
    next: *mut Glibc,
}

/// One node of a list that this made, with what its pointers point to.
#[repr(C)]
struct Kept {
    found: Found,
    name: Option<CString>,
    address: Vec<u8>,
}

// Android's `AI_*`: those that bionic accepts (its `AI_MASK`) and what they are in glibc.
const AI_PASSIVE: c_int = 0x1;
const AI_CANONNAME: c_int = 0x2;
const AI_NUMERICHOST: c_int = 0x4;
const AI_NUMERICSERV: c_int = 0x8;
const AI_ADDRCONFIG: c_int = 0x400;
const AI_MASK: c_int = AI_PASSIVE | AI_CANONNAME | AI_NUMERICHOST | AI_NUMERICSERV | AI_ADDRCONFIG;
const GLIBC_AI_NUMERICSERV: c_int = 0x400;
const GLIBC_AI_ADDRCONFIG: c_int = 0x20;

// Android's `EAI_*`.
const EAI_AGAIN: c_int = 2;
const EAI_BADFLAGS: c_int = 3;
const EAI_FAIL: c_int = 4;
const EAI_FAMILY: c_int = 5;
const EAI_MEMORY: c_int = 6;
const EAI_NODATA: c_int = 7;
const EAI_NONAME: c_int = 8;
const EAI_SERVICE: c_int = 9;
const EAI_SOCKTYPE: c_int = 10;
const EAI_SYSTEM: c_int = 11;
const EAI_BADHINTS: c_int = 12;
const EAI_OVERFLOW: c_int = 14;
const EAI_MAX: c_int = 15;
const EAI_ADDRFAMILY: c_int = 1;

/// Android's number for glibc's `EAI_*`, which are negative. One that Android has no word for is a failure.
fn error(glibc: c_int) -> c_int {
    match glibc {
        0 => 0,
        -1 => EAI_BADFLAGS,
        -2 => EAI_NONAME,
        -3 => EAI_AGAIN,
        -4 => EAI_FAIL,
        -5 => EAI_NODATA,
        -6 => EAI_FAMILY,
        -7 => EAI_SOCKTYPE,
        -8 => EAI_SERVICE,
        -9 => EAI_ADDRFAMILY,
        -10 => EAI_MEMORY,
        -11 => EAI_SYSTEM,
        -12 => EAI_OVERFLOW,
        _ => EAI_FAIL,
    }
}

const AF_UNIX: u16 = 1;
const AF_INET: u16 = 2;
const AF_INET6: u16 = 10;

/// `socket(domain, type, protocol)`: glibc's, whose numbers are Android's. On a network, an app without the permission
/// gets no internet socket, as from a phone's kernel; what a confined app gets, the filter says.
pub unsafe extern "C" fn socket(domain: c_int, kind: c_int, protocol: c_int) -> c_int {
    if (domain == c_int::from(AF_INET) || domain == c_int::from(AF_INET6)) && network::get() == Network::Refused {
        // SAFETY: the address of this thread's `errno`. EPERM
        unsafe { *__errno_location() = 1 };
        return -1;
    }
    // SAFETY: numbers alone.
    unsafe { glibc_socket(domain, kind, protocol) }
}

/// Whether an address is one a phone with no network has no way to: any internet one, as a Mac refuses it too.
///
/// # Safety
/// `to` is null, or `size` bytes of an address.
unsafe fn no_way(to: *const u8, size: u32) -> bool {
    // SAFETY: an address begins with its family, and the caller says how long it is.
    let internet = !to.is_null() && size >= 2 && matches!(unsafe { to.cast::<u16>().read_unaligned() }, AF_INET | AF_INET6);
    if internet && network::get() == Network::None {
        // SAFETY: the address of this thread's `errno`. ENETUNREACH
        unsafe { *__errno_location() = 101 };
        return true;
    }
    false
}

/// `connect(socket, address, size)`: glibc's, but not to the internet in flight mode.
pub unsafe extern "C" fn connect(file: c_int, to: *const u8, size: u32) -> c_int {
    // SAFETY: the caller's address and its size.
    if unsafe { no_way(to, size) } { -1 } else { unsafe { glibc_connect(file, to, size) } }
}

/// `sendto(socket, data, length, flags, address, size)`: the same.
pub unsafe extern "C" fn sendto(file: c_int, data: *const c_void, len: usize, flags: c_int, to: *const c_void, size: u32) -> isize {
    // SAFETY: the caller's address and its size, and its bytes.
    if unsafe { no_way(to.cast(), size) } { -1 } else { unsafe { glibc_sendto(file, data, len, flags, to, size) } }
}

/// `getaddrinfo(node, service, hints, result)`.
pub unsafe extern "C" fn getaddrinfo(node: *const c_char, service: *const c_char, hints: *const Found, to: *mut *mut Found) -> c_int {
    if node.is_null() && service.is_null() {
        return EAI_NONAME;
    }
    let mut ask = Glibc {
        flags: 0,
        family: 0,
        kind: 0,
        protocol: 0,
        size: 0,
        address: std::ptr::null_mut(),
        name: std::ptr::null_mut(),
        next: std::ptr::null_mut(),
    };
    let mut asked = 0;
    // SAFETY: hints of Android's layout, or none, says the caller.
    if let Some(h) = unsafe { hints.as_ref() } {
        if h.size != 0 || !h.name.is_null() || !h.address.is_null() || !h.next.is_null() {
            return EAI_BADHINTS;
        }
        if h.flags & !AI_MASK != 0 {
            return EAI_BADFLAGS;
        }
        if !matches!(h.family, 0 | 2 | 10) {
            return EAI_FAMILY;
        }
        asked = h.flags;
        let both = [
            (AI_PASSIVE, 1),
            (AI_CANONNAME, 2),
            (AI_NUMERICHOST, 4),
            (AI_NUMERICSERV, GLIBC_AI_NUMERICSERV),
            (AI_ADDRCONFIG, GLIBC_AI_ADDRCONFIG),
        ];
        ask.flags = both.iter().filter(|(android, _)| h.flags & android != 0).fold(0, |all, (_, glibc)| all | glibc);
        (ask.family, ask.kind, ask.protocol) = (h.family, h.kind, h.protocol);
    }
    // A name the run's own `dns` answers is asked of glibc address by address, in numbers.
    // SAFETY: a string that ends, or none, says the caller.
    let listed = (!node.is_null())
        .then(|| unsafe { CStr::from_ptr(node) }.to_string_lossy())
        .and_then(|n| if asked & AI_NUMERICHOST != 0 || network::get() == Network::None { None } else { crate::names::lookup(&n) });
    let numbers: Vec<Option<CString>> = match listed {
        None => vec![None],
        Some(all) => all.iter().map(|a| CString::new(a.to_string()).ok()).filter(Option::is_some).collect(),
    };
    let mut first: *mut Found = std::ptr::null_mut();
    let mut last: *mut Found = std::ptr::null_mut();
    let mut refused = EAI_NODATA;
    for number in &numbers {
        let mut list = std::ptr::null_mut();
        // SAFETY: strings or null, glibc's hints, and a place for its list.
        let r = unsafe { glibc_getaddrinfo(number.as_ref().map_or(node, |n| n.as_ptr()), service, &ask, &mut list) };
        if r != 0 {
            // An address of the other family than asked for is left out. Android says of a name nobody knows that it has
            // no address (`AI_NUMERICHOST`, 4, looks up none).
            let unknown = r == -2 && !node.is_null() && asked & 4 == 0;
            refused = match number {
                Some(_) => refused,
                None if unknown => EAI_NODATA,
                None => error(r),
            };
            continue;
        }
        let mut at = list;
        while !at.is_null() {
            // SAFETY: glibc's node, and its address of the length it says.
            let one = unsafe { &*at };
            let address = if one.address.is_null() {
                Vec::new()
            } else {
                unsafe { std::slice::from_raw_parts(one.address, one.size as usize) }.to_vec()
            };
            // SAFETY: a string that ends, or none.
            let name = (!one.name.is_null()).then(|| unsafe { CStr::from_ptr(one.name) }.to_owned());
            let mut kept = Box::new(Kept {
                found: Found {
                    flags: asked,
                    family: one.family,
                    kind: one.kind,
                    protocol: one.protocol,
                    size: one.size,
                    name: std::ptr::null_mut(),
                    address: std::ptr::null_mut(),
                    next: std::ptr::null_mut(),
                },
                name,
                address,
            });
            if let Some(n) = &kept.name {
                kept.found.name = n.as_ptr().cast_mut();
            }
            if !kept.address.is_empty() {
                kept.found.address = kept.address.as_mut_ptr();
            }
            let node = Box::into_raw(kept).cast::<Found>();
            if first.is_null() {
                first = node;
            } else {
                // SAFETY: the node before, made just above.
                unsafe { (*last).next = node };
            }
            last = node;
            at = one.next;
        }
        // SAFETY: glibc's list, which is copied.
        unsafe { glibc_freeaddrinfo(list) };
    }
    if first.is_null() {
        return refused;
    }
    // SAFETY: the caller's place for the answer.
    unsafe { to.write(first) };
    0
}

/// `freeaddrinfo(list)`: null is nothing.
pub unsafe extern "C" fn freeaddrinfo(mut at: *mut Found) {
    while !at.is_null() {
        // SAFETY: `getaddrinfo` made each of them, as a `Kept`.
        let one = unsafe { Box::from_raw(at.cast::<Kept>()) };
        at = one.found.next;
    }
}

/// bionic's `ai_errlist`.
static ERRORS: [&CStr; 16] = [
    c"Success",
    c"Address family for hostname not supported",
    c"Temporary failure in name resolution",
    c"Invalid value for ai_flags",
    c"Non-recoverable failure in name resolution",
    c"ai_family not supported",
    c"Memory allocation failure",
    c"No address associated with hostname",
    c"hostname nor servname provided, or not known",
    c"servname not supported for ai_socktype",
    c"ai_socktype not supported",
    c"System error returned in errno",
    c"Invalid value for hints",
    c"Resolved protocol is unknown",
    c"Argument buffer overflow",
    c"Unknown error",
];

pub extern "C" fn gai_strerror(code: c_int) -> *const c_char {
    let at = if (0..=EAI_MAX).contains(&code) { code as usize } else { EAI_MAX as usize };
    ERRORS[at].as_ptr()
}

// Android's `NI_*` and what each is in glibc.
const NI_FLAGS: [(c_int, c_int); 5] = [(0x1, 0x4), (0x2, 0x1), (0x4, 0x8), (0x8, 0x2), (0x10, 0x10)];

/// `getnameinfo(sa, salen, host, hostlen, serv, servlen, flags)`.
pub unsafe extern "C" fn getnameinfo(
    sa: *const u8,
    salen: u32,
    host: *mut c_char,
    hostlen: usize,
    serv: *mut c_char,
    servlen: usize,
    flags: c_int,
) -> c_int {
    if sa.is_null() {
        return EAI_FAIL;
    }
    if salen < 2 {
        return EAI_FAMILY;
    }
    // SAFETY: at least two bytes, which `salen` says.
    let family = unsafe { sa.cast::<u16>().read_unaligned() };
    let wanted_host = !host.is_null() && hostlen > 0;
    let wanted_serv = !serv.is_null() && servlen > 0;
    match family {
        AF_UNIX => {
            // `sun_path` starts at 2.
            // SAFETY: the caller's address of `salen` bytes, and buffers of the lengths they say.
            unsafe {
                if wanted_serv {
                    serv.write(0);
                }
                if wanted_host {
                    let path = std::slice::from_raw_parts(sa.add(2), (salen as usize - 2).min(108));
                    let text = &path[..path.iter().position(|&b| b == 0).unwrap_or(path.len())];
                    let room = hostlen.min(109) - 1;
                    let n = text.len().min(room);
                    std::ptr::copy_nonoverlapping(text.as_ptr(), host.cast(), n);
                    host.add(n).write(0);
                }
            }
            0
        }
        AF_INET | AF_INET6 => {
            if salen < if family == AF_INET { 16 } else { 28 } {
                return EAI_FAMILY;
            }
            let glibc_flags = NI_FLAGS.iter().filter(|(android, _)| flags & android != 0).fold(0, |all, (_, glibc)| all | glibc);
            let (mut host_text, mut serv_text) = ([0 as c_char; 1025], [0 as c_char; 32]);
            // SAFETY: an address of the length it says, and buffers of the sizes given.
            let r = unsafe {
                glibc_getnameinfo(
                    sa,
                    salen,
                    if wanted_host { host_text.as_mut_ptr() } else { std::ptr::null_mut() },
                    if wanted_host { 1025 } else { 0 },
                    if wanted_serv { serv_text.as_mut_ptr() } else { std::ptr::null_mut() },
                    if wanted_serv { 32 } else { 0 },
                    glibc_flags,
                )
            };
            if r != 0 {
                return error(r);
            }
            // The service first, as bionic does, then the host: a text that doesn't fit is `EAI_MEMORY`, but a numeric IPv6 one
            // is `EAI_OVERFLOW`.
            // SAFETY: strings glibc ended, copied to buffers the caller says have the room, which is checked.
            unsafe {
                if wanted_serv {
                    let text = CStr::from_ptr(serv_text.as_ptr()).to_bytes_with_nul();
                    if text.len() > servlen {
                        return EAI_MEMORY;
                    }
                    std::ptr::copy_nonoverlapping(text.as_ptr(), serv.cast(), text.len());
                }
                if wanted_host {
                    let text = CStr::from_ptr(host_text.as_ptr()).to_bytes_with_nul();
                    if text.len() > hostlen {
                        return if family == AF_INET6 && text.contains(&b':') { EAI_OVERFLOW } else { EAI_MEMORY };
                    }
                    std::ptr::copy_nonoverlapping(text.as_ptr(), host.cast(), text.len());
                }
            }
            0
        }
        _ => EAI_FAMILY,
    }
}

const _: () = {
    assert!(size_of::<Found>() == 48 && size_of::<Glibc>() == 48);
    assert!(std::mem::offset_of!(Found, name) == 24 && std::mem::offset_of!(Found, address) == 32);
};

/// `gethostbyname_r(name, entry, buffer, size, result, error)`: glibc's own, whose `struct hostent` is Android's, with the
/// arguments checked first. It answers `0` and fills `*result`, or the error number (`ERANGE` when `buffer` is too small,
/// `EINVAL` for a null name, entry or result) with `*result` null, and `*error` says why a name has no address
/// (`HOST_NOT_FOUND`, `TRY_AGAIN`, ...: the same numbers on both). The name is looked up by the host's own resolver, as
/// `getaddrinfo` does here.
pub unsafe extern "C" fn gethostbyname_r(
    name: *const c_char,
    entry: *mut c_void,
    buffer: *mut c_char,
    size: usize,
    result: *mut *mut c_void,
    error: *mut c_int,
) -> c_int {
    const EINVAL: c_int = 22;
    if result.is_null() {
        return EINVAL;
    }
    // SAFETY: the caller's place for the answer.
    unsafe { result.write(std::ptr::null_mut()) };
    if name.is_null() || entry.is_null() || buffer.is_null() && size != 0 {
        return EINVAL;
    }
    // SAFETY: a string that ends.
    let listed =
        (network::get() != Network::None).then(|| unsafe { CStr::from_ptr(name) }.to_string_lossy()).and_then(|n| crate::names::lookup(&n));
    // The first IPv4 address of the run's own `dns`, in numbers; an empty name, which has none, when it lists no such one.
    let number = listed.map(|all| all.iter().find(|a| a.is_ipv4()).and_then(|a| CString::new(a.to_string()).ok()).unwrap_or_default());
    let name = number.as_ref().map_or(name, |n| n.as_ptr());
    let mut ignored = 0;
    // SAFETY: glibc's function, with the caller's own places; one for the reason, which glibc always writes.
    unsafe { glibc_gethostbyname_r(name, entry, buffer, size, result, if error.is_null() { &raw mut ignored } else { error }) }
}
