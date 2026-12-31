//! Sockets. Addresses, options and flags have other forms and numbers on a Mac. Those between processes and on this
//! machine are the Mac's. There is no network, as on a phone in airplane mode, unless the run has one (`network.rs`):
//! then the connections and names are this Mac's.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use super::{put, set_errno, unsupported};
use crate::network::{self, Network};
use crate::sys;

const INET: u16 = 2;
const INET6: u16 = 10;
const NO_NETWORK: c_int = 101;

fn refuse(android: c_int) -> c_int {
    set_errno(android);
    -1
}

/// The Mac's number of a family, or `None` with the reason in `errno`.
fn family(n: c_int) -> Option<c_int> {
    match n {
        1 | 2 => Some(n),
        10 => Some(30),
        // AF_NETLINK, which Android keeps from apps.
        16 => refuse_none(13),
        _ => refuse_none(97),
    }
}
fn refuse_none<T>(android: c_int) -> Option<T> {
    set_errno(android);
    None
}

/// SOCK_NONBLOCK and SOCK_CLOEXEC, and that a broken connection is an error and not a signal.
fn set_up(file: c_int, flags: c_int) {
    let on = 1 as c_int;
    // SAFETY: SO_NOSIGPIPE is an `int`; the rest are numbers.
    unsafe {
        sys::setsockopt(file, 0xffff, 0x1022, (&raw const on).cast(), 4);
        if flags & 0x8_0000 != 0 {
            sys::fcntl(file, 2, 1 as c_int);
        }
        if flags & 0x800 != 0 {
            sys::fcntl(file, 4, 4 as c_int);
        }
    }
}
const FLAGS: c_int = 0x8_0800;

pub extern "C" fn socket(f: c_int, kind: c_int, protocol: c_int) -> c_int {
    let Some(f) = family(f) else { return -1 };
    // As a phone's kernel: an app without the permission gets no internet socket. EPERM
    if f != 1 && network::get() == Network::Refused {
        return refuse(1);
    }
    // SAFETY: numbers alone.
    let file = put(unsafe { sys::socket(f, kind & !FLAGS, protocol) });
    if file >= 0 {
        set_up(file, kind);
    }
    file
}
pub unsafe extern "C" fn socketpair(f: c_int, kind: c_int, protocol: c_int, to: *mut [c_int; 2]) -> c_int {
    let Some(f) = family(f) else { return -1 };
    // SAFETY: room for two, says the caller.
    let r = put(unsafe { sys::socketpair(f, kind & !FLAGS, protocol, to.cast()) });
    if r == 0 {
        // SAFETY: just written.
        for file in unsafe { *to } {
            set_up(file, kind);
        }
    }
    r
}

/// An address as the Mac has it: a length and a family of a byte each, where Android's family takes both.
#[repr(C, align(8))]
struct Address([u8; 128]);

/// Android's to the Mac's, with its size; `None` with the reason in `errno`.
unsafe fn to_mac(at: *const u8, size: u32) -> Option<(Address, u32)> {
    if at.is_null() || size < 2 || size > 110 && size != 128 {
        return refuse_none(22);
    }
    let mut a = Address([0; 128]);
    // SAFETY: as many bytes as the caller says there are, and no more than fit.
    unsafe { std::ptr::copy_nonoverlapping(at, a.0.as_mut_ptr(), size as usize) };
    let (f, size) = match u16::from_le_bytes([a.0[0], a.0[1]]) {
        0 => (0, size.min(16)),
        INET if size >= 16 => (2, 16),
        INET6 if size >= 28 => (30, 28),
        1 => {
            // A name that isn't a file's: nobody on a Mac has one.
            if size > 2 && a.0[2] == 0 {
                return refuse_none(111);
            }
            if size > 106 {
                return refuse_none(36);
            }
            (1, size)
        }
        INET | INET6 => return refuse_none(22),
        _ => return refuse_none(97),
    };
    a.0[0] = size as u8;
    a.0[1] = f;
    Some((a, size))
}

/// The Mac's to Android's, cut to the room there is, as Linux does.
unsafe fn to_android(a: &mut Address, size: u32, to: *mut u8, room: *mut u32) {
    if to.is_null() || room.is_null() {
        return;
    }
    let f = if size == 0 { 0 } else { u16::from(a.0[1]) };
    a.0[..2].copy_from_slice(&if f == 30 { INET6 } else { f }.to_le_bytes());
    // A name of a file ends in 0 on Linux, and one that was never bound is its family alone.
    let size = match f {
        0 | 1 if a.0[2] == 0 => 2,
        1 => 3 + a.0[2..].iter().position(|c| *c == 0).unwrap_or(104) as u32,
        _ => size,
    };
    // SAFETY: no more than the caller has room for.
    unsafe {
        std::ptr::copy_nonoverlapping(a.0.as_ptr(), to, size.min(*room) as usize);
        *room = size;
    }
}

/// Whether an address is another machine's, or would be, and the phone has no way to one.
fn is_outside(a: &Address) -> bool {
    matches!(a.0[1], 2 | 30) && network::get() == Network::None
}
fn no_network() -> c_int {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| say!("a library asked for a connection: there is no network here"));
    refuse(NO_NETWORK)
}

pub unsafe extern "C" fn connect(file: c_int, to: *const u8, size: u32) -> c_int {
    // SAFETY: the caller's address.
    match unsafe { to_mac(to, size) } {
        None => -1,
        Some((a, _)) if is_outside(&a) => no_network(),
        Some((mut a, size)) => {
            // Linux takes port 0 for a datagram socket, to ask only for a route; a Mac refuses it.
            if matches!(a.0[1], 2 | 30) && a.0[2..4] == [0, 0] && is_datagram(file) {
                a.0[3] = 9;
            }
            // SAFETY: an address and its size.
            put(unsafe { sys::connect(file, a.0.as_ptr().cast(), size) })
        }
    }
}
/// `SO_TYPE` of `SOL_SOCKET`, by the Mac's numbers, is `SOCK_DGRAM`.
fn is_datagram(file: c_int) -> bool {
    let (mut kind, mut size) = (0 as c_int, size_of::<c_int>() as u32);
    // SAFETY: room for the int the option is.
    let r = unsafe { sys::getsockopt(file, 0xffff, 0x1008, (&raw mut kind).cast(), &mut size) };
    r == 0 && kind == 2
}
pub unsafe extern "C" fn bind(file: c_int, to: *const u8, size: u32) -> c_int {
    // SAFETY: as above.
    unsafe {
        if size > 2 && !to.is_null() && to.cast::<u16>().read_unaligned() == 1 && *to.add(2) == 0 {
            unsupported("bind", "a name that isn't a file's, of length", i64::from(size));
        }
        to_mac(to, size).map_or(-1, |(a, size)| put(sys::bind(file, a.0.as_ptr().cast(), size)))
    }
}

type Name = unsafe extern "C" fn(c_int, *mut c_void, *mut u32) -> c_int;
unsafe fn name(f: Name, file: c_int, to: *mut u8, room: *mut u32) -> c_int {
    let (mut a, mut size) = (Address([0; 128]), 128);
    // SAFETY: room for the largest.
    let r = put(unsafe { f(file, a.0.as_mut_ptr().cast(), &mut size) });
    if r >= 0 {
        // SAFETY: the caller's.
        unsafe { to_android(&mut a, size, to, room) };
    }
    r
}
pub unsafe extern "C" fn getsockname(file: c_int, to: *mut u8, room: *mut u32) -> c_int {
    // SAFETY: the caller's.
    unsafe { name(sys::getsockname, file, to, room) }
}
pub unsafe extern "C" fn getpeername(file: c_int, to: *mut u8, room: *mut u32) -> c_int {
    // SAFETY: the caller's.
    unsafe { name(sys::getpeername, file, to, room) }
}
pub unsafe extern "C" fn accept4(file: c_int, to: *mut u8, room: *mut u32, flags: c_int) -> c_int {
    if flags & !FLAGS != 0 {
        return refuse(22);
    }
    // SAFETY: the caller's.
    let new = unsafe { name(sys::accept, file, to, room) };
    if new >= 0 {
        // The Mac's takes O_NONBLOCK over from the one that listens, Linux's doesn't.
        // SAFETY: numbers alone.
        unsafe { sys::fcntl(new, 4, 0 as c_int) };
        set_up(new, flags);
    }
    new
}
pub unsafe extern "C" fn accept(file: c_int, to: *mut u8, room: *mut u32) -> c_int {
    // SAFETY: the caller's.
    unsafe { accept4(file, to, room, 0) }
}
super::same_but_errno! {
    listen(file: c_int, waiting: c_int) -> c_int;
    shutdown(file: c_int, how: c_int) -> c_int;
}

/// The Mac's level and name of an option; `None` for one it hasn't, as an older kernel has not.
fn option(level: c_int, name: c_int) -> Option<(c_int, c_int)> {
    let socket = |n| Some((0xffff, n));
    match (level, name) {
        (1, 2) => socket(4),
        (1, 3) => socket(0x1008),
        (1, 4) => socket(0x1007),
        (1, 6) => socket(0x20),
        (1, 7) => socket(0x1001),
        (1, 8) => socket(0x1002),
        (1, 9) => socket(8),
        // SO_LINGER in seconds, as Linux counts.
        (1, 13) => socket(0x1080),
        (1, 15) => socket(0x200),
        (1, 20) => socket(0x1006),
        (1, 21) => socket(0x1005),
        (1, 30) => socket(2),
        (6, 1 | 2) => Some((6, name)),
        (6, 4) => Some((6, 0x10)),
        (6, 5) => Some((6, 0x101)),
        (6, 6) => Some((6, 0x102)),
        (0, 1) => Some((0, 3)),
        (0, 2) => Some((0, 4)),
        (41, 16) => Some((41, 4)),
        (41, 26) => Some((41, 27)),
        _ => None,
    }
}
pub unsafe extern "C" fn setsockopt(file: c_int, level: c_int, name: c_int, value: *const c_void, size: u32) -> c_int {
    let Some((level, name)) = option(level, name) else { return refuse(92) };
    // SAFETY: the caller's value. A `struct timeval` is the same for any number of microseconds that is one.
    put(unsafe { sys::setsockopt(file, level, name, value, size) })
}
pub unsafe extern "C" fn getsockopt(file: c_int, level: c_int, name: c_int, to: *mut c_void, size: *mut u32) -> c_int {
    let Some((level, name)) = option(level, name) else { return refuse(92) };
    // SAFETY: the caller's room.
    unsafe {
        let r = put(sys::getsockopt(file, level, name, to, size));
        if r == 0 && (level, name) == (0xffff, 0x1007) && *size >= 4 {
            let failed = to.cast::<c_int>();
            *failed = super::error(*failed);
        }
        if r == 0 && matches!((level, name), (0xffff, 0x1005 | 0x1006)) && *size >= 16 {
            // The upper half of the microseconds, which are an `int` there.
            to.cast::<u32>().add(3).write(0);
        }
        r
    }
}

/// MSG_ flags: Android's and the Mac's. MSG_NOSIGNAL is always so (`set_up`), and MSG_CMSG_CLOEXEC is set after.
const MESSAGE: [(c_int, c_int); 9] =
    [(1, 1), (2, 2), (4, 4), (8, 0x20), (0x20, 0x10), (0x40, 0x80), (0x100, 0x40), (0x4000, 0), (0x4000_0000, 0)];
fn flags(function: &str, given: c_int) -> c_int {
    let left = MESSAGE.iter().fold(given, |left, f| left & !f.0);
    if left != 0 {
        unsupported(function, "the flags", i64::from(left));
    }
    MESSAGE.iter().filter(|f| given & f.0 != 0).fold(0, |all, f| all | f.1)
}

pub unsafe extern "C" fn sendto(file: c_int, from: *const c_void, n: usize, given: c_int, to: *const u8, size: u32) -> isize {
    let given = flags("sendto", given);
    let to = if to.is_null() || size == 0 {
        None
    } else {
        // SAFETY: the caller's address.
        match unsafe { to_mac(to, size) } {
            None => return -1,
            Some((a, _)) if is_outside(&a) => return no_network() as isize,
            one => one,
        }
    };
    let (at, size) = to.as_ref().map_or((std::ptr::null(), 0), |(a, size)| (a.0.as_ptr().cast(), *size));
    // SAFETY: the caller's bytes, and an address or none.
    put(unsafe { sys::sendto(file, from, n, given, at, size) })
}
pub unsafe extern "C" fn send(file: c_int, from: *const c_void, n: usize, given: c_int) -> isize {
    // SAFETY: the caller's.
    unsafe { sendto(file, from, n, given, std::ptr::null(), 0) }
}
pub unsafe extern "C" fn recvfrom(file: c_int, to: *mut c_void, n: usize, given: c_int, from: *mut u8, room: *mut u32) -> isize {
    let (mut a, mut size) = (Address([0; 128]), 128);
    // SAFETY: the caller's room, and enough for any address.
    let r = put(unsafe { sys::recvfrom(file, to, n, flags("recvfrom", given), a.0.as_mut_ptr().cast(), &mut size) });
    if r >= 0 {
        // SAFETY: the caller's.
        unsafe { to_android(&mut a, size, from, room) };
    }
    r
}
pub unsafe extern "C" fn recv(file: c_int, to: *mut c_void, n: usize, given: c_int) -> isize {
    // SAFETY: the caller's.
    unsafe { recvfrom(file, to, n, given, std::ptr::null_mut(), std::ptr::null_mut()) }
}

/// Android's `struct msghdr`. The Mac's has `int`s for the two counts.
#[repr(C)]
#[derive(Debug)]
pub struct Message {
    name: *mut u8,
    name_size: u32,
    parts: *mut c_void,
    parts_count: usize,
    control: *mut u8,
    control_size: usize,
    flags: c_int,
}
/// Files sent along: SCM_RIGHTS, the one kind of control message there is here.
const RIGHTS: (c_int, c_int) = (1, 1);
/// Android's `struct cmsghdr`, 16 bytes; the Mac's has a `u32` for its size, 12 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Control {
    size: usize,
    level: c_int,
    kind: c_int,
}

/// The next control message after `at`, or null: `CMSG_NXTHDR`.
pub unsafe extern "C" fn next_control(m: &Message, at: *mut Control) -> *mut Control {
    // SAFETY: a control message of that message, whose end is not passed.
    let next = at.addr() + unsafe { (*at).size.next_multiple_of(8) };
    if next + size_of::<Control>() > m.control.addr() + m.control_size { std::ptr::null_mut() } else { at.with_addr(next) }
}

pub unsafe extern "C" fn sendmsg(file: c_int, m: &Message, given: c_int) -> isize {
    let given = flags("sendmsg", given);
    // SAFETY: the message is the caller's, with as much of everything as it says.
    unsafe {
        let mut to = None;
        if !m.name.is_null() && m.name_size != 0 {
            match to_mac(m.name, m.name_size) {
                None => return -1,
                Some((a, _)) if is_outside(&a) => return no_network() as isize,
                one => to = one,
            }
        }
        let mut control: Vec<u32> = Vec::new();
        let mut at = if m.control_size >= 16 { m.control.cast::<Control>() } else { std::ptr::null_mut() };
        while !at.is_null() {
            let c = *at;
            if (c.level, c.kind) != RIGHTS || c.size < 16 {
                unsupported("sendmsg", "the control message", i64::from(c.kind));
            }
            let files = (c.size - 16) / 4;
            control.extend([12 + 4 * files as u32, 0xffff, 1]);
            control.extend(std::slice::from_raw_parts(at.add(1).cast::<u32>(), files));
            at = next_control(m, at);
        }
        let host = sys::Message {
            name: to.as_mut().map_or(std::ptr::null_mut(), |(a, _)| a.0.as_mut_ptr().cast()),
            name_size: to.as_ref().map_or(0, |t| t.1),
            parts: m.parts,
            parts_count: m.parts_count as c_int,
            control: if control.is_empty() { std::ptr::null_mut() } else { control.as_mut_ptr().cast() },
            control_size: 4 * control.len() as u32,
            flags: 0,
        };
        put(sys::sendmsg(file, &host, given))
    }
}

pub unsafe extern "C" fn recvmsg(file: c_int, m: &mut Message, given: c_int) -> isize {
    let mut from = Address([0; 128]);
    // As many files as Android's room holds.
    let mut control = vec![0u32; if m.control_size < 16 { 0 } else { 3 + (m.control_size - 16) / 4 }];
    let mut host = sys::Message {
        name: from.0.as_mut_ptr().cast(),
        name_size: 128,
        parts: m.parts,
        parts_count: m.parts_count as c_int,
        control: if control.is_empty() { std::ptr::null_mut() } else { control.as_mut_ptr().cast() },
        control_size: 4 * control.len() as u32,
        flags: 0,
    };
    // SAFETY: the caller's room for the bytes, and this function's for the rest.
    let r = put(unsafe { sys::recvmsg(file, &mut host, flags("recvmsg", given)) });
    if r < 0 {
        return r;
    }
    // SAFETY: what the caller has room for, by the message.
    unsafe {
        to_android(&mut from, host.name_size, m.name, &mut m.name_size);
        m.flags = MESSAGE.iter().filter(|f| f.1 != 0 && host.flags & f.1 != 0).fold(0, |all, f| all | f.0);
        let got = (host.control_size as usize / 4).min(control.len());
        let files = if got > 3 && (control[1], control[2]) == (0xffff, 1) { (control[0] as usize / 4).min(got) - 3 } else { 0 };
        m.control_size = 0;
        if files != 0 {
            let to = m.control.cast::<Control>();
            to.write(Control { size: 16 + 4 * files, level: RIGHTS.0, kind: RIGHTS.1 });
            for (i, f) in control[3..3 + files].iter().enumerate() {
                if given & 0x4000_0000 != 0 {
                    sys::fcntl(*f as c_int, 2, 1 as c_int);
                }
                to.add(1).cast::<u32>().add(i).write(*f);
            }
            m.control_size = 16 + 4 * files;
        }
    }
    r
}

/// `struct mmsghdr`: a message, and how many bytes went.
#[repr(C)]
#[derive(Debug)]
pub struct Many {
    message: Message,
    went: u32,
}
/// One after another, until one fails: that is told only when it is the first.
unsafe fn many(all: *mut Many, n: c_uint, mut one: impl FnMut(&mut Message, bool) -> isize) -> c_int {
    let mut done = 0;
    while done < n.min(1024) {
        // SAFETY: the caller has `n`.
        let m = unsafe { &mut *all.add(done as usize) };
        let before = super::errno();
        let r = one(&mut m.message, done == 0);
        if r < 0 {
            if done == 0 {
                return -1;
            }
            set_errno(before);
            break;
        }
        m.went = r as u32;
        done += 1;
    }
    done as c_int
}
pub unsafe extern "C" fn sendmmsg(file: c_int, all: *mut Many, n: c_uint, given: c_int) -> c_int {
    // SAFETY: the caller's.
    unsafe { many(all, n, |m, _| sendmsg(file, m, given)) }
}
/// MSG_WAITFORONE, and its lack: the rest are taken only when they are there. A time to wait has never been given.
pub unsafe extern "C" fn recvmmsg(file: c_int, all: *mut Many, n: c_uint, given: c_int, time: *const c_void) -> c_int {
    if !time.is_null() {
        unsupported("recvmmsg", "a time", 1);
    }
    let given = given & !0x1_0000;
    // SAFETY: the caller's.
    unsafe { many(all, n, |m, first| recvmsg(file, m, if first { given } else { given | 0x40 })) }
}

/// Android's `struct addrinfo`.
#[repr(C)]
#[derive(Debug)]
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
/// One of a list, with its address beside it.
#[repr(C)]
struct Kept {
    found: Found,
    address: [u8; 28],
}

/// Android's `struct hostent`.
#[repr(C)]
pub struct HostEntry {
    name: *const c_char,
    aliases: *const *const c_char,
    family: c_int,
    length: c_int,
    addresses: *const *const u8,
}
/// The last answer of the functions below, which the next one on the same thread takes the place of.
struct Host {
    name: std::ffi::CString,
    address: [u8; 16],
    /// The address and the end of its list; the second is the end of the aliases too.
    list: [*const u8; 2],
    entry: HostEntry,
}
thread_local! {
    static HOST: std::cell::RefCell<Option<Box<Host>>> = const { std::cell::RefCell::new(None) };
    static HOST_ERROR: std::cell::Cell<c_int> = const { std::cell::Cell::new(0) };
}
fn host(name: &str, address: IpAddr) -> *const HostEntry {
    let (family, length, mut bytes) = match address {
        IpAddr::V4(a) => (2, 4, a.octets().to_vec()),
        IpAddr::V6(a) => (10, 16, a.octets().to_vec()),
    };
    bytes.resize(16, 0);
    let none = std::ptr::null();
    let mut h = Box::new(Host {
        name: std::ffi::CString::new(name).unwrap_or_default(),
        address: bytes.try_into().unwrap_or_default(),
        list: [none; 2],
        entry: HostEntry { name: std::ptr::null(), aliases: std::ptr::null(), family, length, addresses: std::ptr::null() },
    });
    h.list[0] = h.address.as_ptr();
    h.entry.name = h.name.as_ptr();
    h.entry.addresses = h.list.as_ptr();
    h.entry.aliases = (&raw const h.list[1]).cast();
    HOST.with_borrow_mut(|last| &raw const last.insert(h).entry)
}
/// HOST_NOT_FOUND
fn no_host() -> *const HostEntry {
    HOST_ERROR.set(1);
    std::ptr::null()
}
pub extern "C" fn host_error() -> *mut c_int {
    HOST_ERROR.with(std::cell::Cell::as_ptr)
}
/// The addresses the Mac has for a name, when the run has a network.
fn looked_up(name: &str) -> Vec<IpAddr> {
    if network::get() == Network::None || name.is_empty() {
        return Vec::new();
    }
    if let Some(found) = crate::names::lookup(name) {
        return found;
    }
    std::net::ToSocketAddrs::to_socket_addrs(&(name, 0)).map(|all| all.map(|a| a.ip()).collect()).unwrap_or_default()
}
/// The address of a name: numbers, this machine's own names, and on a network any other.
fn resolve(name: &str, family: c_int) -> Option<IpAddr> {
    match (name, family) {
        ("localhost", 2) => Some(Ipv4Addr::LOCALHOST.into()),
        ("ip6-localhost", 10) => Some(Ipv6Addr::LOCALHOST.into()),
        (n, 2) => n.parse::<Ipv4Addr>().ok().map(IpAddr::from).or_else(|| looked_up(n).into_iter().find(IpAddr::is_ipv4)),
        (n, 10) => n.parse::<Ipv6Addr>().ok().map(IpAddr::from).or_else(|| looked_up(n).into_iter().find(IpAddr::is_ipv6)),
        _ => None,
    }
}
/// As [`getaddrinfo`].
pub unsafe extern "C" fn gethostbyname2(name: *const c_char, family: c_int) -> *const HostEntry {
    let name = unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("");
    let Some(address) = resolve(name, family) else {
        say!("a library asked for the address of a name: there is no network here");
        return no_host();
    };
    host(name, address)
}
/// `gethostbyname_r(name, entry, buffer, size, result, error)`: as `gethostbyname`, with the answer in the caller's
/// `entry` and `buffer` (the name, the addresses and their lists, in 8 bytes' alignment). `ERANGE` with a null `*result`
/// and `-1` (`NETDB_INTERNAL`) in `*error` when `size` is too small; a name with no address is `0`, a null `*result` and
/// `1` (`HOST_NOT_FOUND`), as glibc answers; a null name, entry or result is `EINVAL`.
pub unsafe extern "C" fn gethostbyname_r(
    name: *const c_char,
    entry: *mut HostEntry,
    buffer: *mut c_char,
    size: usize,
    result: *mut *const HostEntry,
    error: *mut c_int,
) -> c_int {
    if result.is_null() {
        return 22;
    }
    // SAFETY: the caller's place for the answer, and for the reason when it has one.
    unsafe { result.write(std::ptr::null()) };
    if name.is_null() || entry.is_null() || buffer.is_null() && size != 0 {
        return 22;
    }
    let set_error = |n: c_int| {
        if !error.is_null() {
            // SAFETY: the caller's place for the reason.
            unsafe { error.write(n) };
        }
    };
    // SAFETY: a string that ends.
    let text = unsafe { CStr::from_ptr(name) };
    let name = text.to_str().unwrap_or("");
    let Some(address) = resolve(name, 2) else {
        say!("a library asked for the address of a name: there is no network here");
        set_error(1);
        return 0;
    };
    let IpAddr::V4(four) = address else { return 22 };
    // Two pointers (the address, and the end of both lists), then the address, then the name.
    let start = buffer as usize;
    let lists = start.next_multiple_of(8) - start;
    let needed = lists + 16 + 4 + text.to_bytes_with_nul().len();
    if size < needed {
        set_error(-1);
        return 34;
    }
    // SAFETY: `needed` bytes of the caller's buffer, which `size` covers, written by offsets inside them.
    unsafe {
        let base = buffer.add(lists);
        let (list, bytes, names) = (base.cast::<*const u8>(), base.add(16).cast::<u8>(), base.add(20).cast::<u8>());
        bytes.copy_from_nonoverlapping(four.octets().as_ptr(), 4);
        names.copy_from_nonoverlapping(text.as_ptr().cast(), text.to_bytes_with_nul().len());
        list.write_unaligned(bytes);
        list.add(1).write_unaligned(std::ptr::null());
        entry.write(HostEntry { name: names.cast(), aliases: list.add(1).cast(), family: 2, length: 4, addresses: list.cast() });
        result.write(entry);
    }
    0
}
pub unsafe extern "C" fn gethostbyname(name: *const c_char) -> *const HostEntry {
    unsafe { gethostbyname2(name, 2) }
}
pub unsafe extern "C" fn gethostbyaddr(address: *const c_void, length: u32, family: c_int) -> *const HostEntry {
    // SAFETY: the caller's address, of the length it says.
    let address: IpAddr = match (family, length) {
        (2, 4..) => unsafe { address.cast::<[u8; 4]>().read_unaligned() }.into(),
        (10, 16..) => unsafe { address.cast::<[u8; 16]>().read_unaligned() }.into(),
        _ => return no_host(),
    };
    match address {
        IpAddr::V4(Ipv4Addr::LOCALHOST) => host("localhost", address),
        IpAddr::V6(Ipv6Addr::LOCALHOST) => host("ip6-localhost", address),
        _ => no_host(),
    }
}
/// Android knows no protocol by name or number.
pub extern "C" fn no_protocol(_name_or_number: *const c_void) -> *const c_void {
    std::ptr::null()
}

/// A question for a name server gets a file, which can be read at once, and then the answer that a phone without a network
/// gives.
pub unsafe extern "C" fn name_query(_network: u64, _name: *const c_char, _class: c_int, _kind: c_int, _flags: u32) -> c_int {
    say!("a library asked for the address of a name: there is no network here");
    let mut ends = [-1; 2];
    // SAFETY: a place for two, and the second is this function's own.
    unsafe {
        if super::files::pipe(ends.as_mut_ptr().cast()) != 0 {
            return -super::errno();
        }
        sys::close(ends[1]);
    }
    ends[0]
}
pub extern "C" fn name_result(file: c_int, _code: *mut c_int, _answer: *mut u8, _size: usize) -> c_int {
    // SAFETY: the file of `name_query`, which this ends.
    unsafe { sys::close(file) };
    -3
}

/// Numbers and this machine's own name; any other name is one to ask the network for, when the run has one.
pub unsafe extern "C" fn getaddrinfo(node: *const c_char, service: *const c_char, hints: *const Found, to: *mut *mut Found) -> c_int {
    // SAFETY: strings or null, and hints or null, says the caller.
    let (node, service, hints) = unsafe {
        let text = |s: *const c_char| if s.is_null() { None } else { Some(CStr::from_ptr(s).to_bytes()) };
        (text(node), text(service), hints.as_ref())
    };
    let (asked, family, kind, protocol) = hints.map_or((0, 0, 0, 0), |h| (h.flags, h.family, h.kind, h.protocol));
    if node.is_none() && service.is_none() {
        return 8;
    }
    if !matches!(family, 0 | 2 | 10) {
        return 5;
    }
    let port = match service.map(|s| std::str::from_utf8(s).unwrap_or("")) {
        None => 0,
        Some("http") => 80,
        Some("https") => 443,
        Some(s) => match s.parse::<u16>() {
            Ok(n) => n,
            Err(_) => return 9,
        },
    };
    let here: [IpAddr; 2] = [Ipv6Addr::LOCALHOST.into(), Ipv4Addr::LOCALHOST.into()];
    let numeric = asked & 4 != 0;
    let name = node.map(|n| std::str::from_utf8(n).unwrap_or(""));
    let mut addresses = Vec::new();
    let found: Vec<IpAddr> = match name {
        // AI_PASSIVE: any of this machine's.
        None if asked & 1 != 0 => vec![Ipv6Addr::UNSPECIFIED.into(), Ipv4Addr::UNSPECIFIED.into()],
        None => here.to_vec(),
        // AI_NUMERICHOST
        Some("localhost") if numeric => return 8,
        Some("localhost" | "ip6-localhost") => here.to_vec(),
        Some(n) => match n.parse::<IpAddr>() {
            Ok(a) => vec![a],
            Err(_) if numeric => return 8,
            Err(_) => {
                let found = looked_up(n);
                if found.is_empty() {
                    if network::get() == Network::None {
                        say!("a library asked for the address of a name: there is no network here");
                    }
                    return 7;
                }
                found
            }
        },
    };
    for a in found {
        let mut b = [0; 28];
        b[2..4].copy_from_slice(&port.to_be_bytes());
        match a {
            IpAddr::V6(a) if family != 2 => {
                b[..2].copy_from_slice(&INET6.to_le_bytes());
                b[8..24].copy_from_slice(&a.octets());
                addresses.push((10, 28, b));
            }
            IpAddr::V4(a) if family != 10 => {
                b[..2].copy_from_slice(&INET.to_le_bytes());
                b[4..8].copy_from_slice(&a.octets());
                addresses.push((2, 16, b));
            }
            _ => {}
        }
    }
    if addresses.is_empty() {
        return 8;
    }
    // Every kind of socket when none is named: TCP and UDP.
    let kinds: Vec<(c_int, c_int)> = [(1, 6), (2, 17)]
        .into_iter()
        .filter(|k| (kind == 0 || kind == k.0) && (protocol == 0 || protocol == k.1))
        .chain((kind == 3).then_some((3, protocol)))
        .collect();
    let mut first = std::ptr::null_mut();
    for (family, size, address) in addresses.into_iter().rev() {
        for &(kind, protocol) in kinds.iter().rev() {
            let found =
                Found { flags: 0, family, kind, protocol, size, name: std::ptr::null_mut(), address: std::ptr::null_mut(), next: first };
            let one = Box::into_raw(Box::new(Kept { found, address }));
            // SAFETY: just made.
            unsafe { (*one).found.address = (&raw mut (*one).address).cast() };
            first = one.cast();
        }
    }
    if first.is_null() {
        return 10;
    }
    // SAFETY: room for one.
    unsafe { to.write(first) };
    0
}
pub unsafe extern "C" fn freeaddrinfo(mut at: *mut Found) {
    while !at.is_null() {
        // SAFETY: `getaddrinfo` made each of them, as a `Kept`.
        let one = unsafe { Box::from_raw(at.cast::<Kept>()) };
        at = one.found.next;
    }
}

/// Android's `struct ifaddrs`.
#[repr(C)]
pub struct Interface {
    next: *mut Interface,
    name: *const c_char,
    flags: c_uint,
    address: *mut u8,
    mask: *mut u8,
    /// Where its other end is, or whom it reaches at once: nobody.
    far: *mut u8,
    data: *mut c_void,
}
/// One of a list, with its address and mask beside it.
#[repr(C)]
struct KeptInterface {
    interface: Interface,
    address: [u8; 28],
    mask: [u8; 28],
}

/// The network interfaces: the loopback one alone, by both its addresses, as on a phone in flight mode. The host's own are its user's,
/// and nothing here reaches a network by them.
pub unsafe extern "C" fn getifaddrs(to: *mut *mut Interface) -> c_int {
    let (mut four, mut four_mask) = ([0; 28], [0; 28]);
    let (mut six, mut six_mask) = ([0; 28], [0; 28]);
    for b in [&mut four, &mut four_mask] {
        b[..2].copy_from_slice(&INET.to_le_bytes());
    }
    for b in [&mut six, &mut six_mask] {
        b[..2].copy_from_slice(&INET6.to_le_bytes());
    }
    four[4..8].copy_from_slice(&Ipv4Addr::LOCALHOST.octets());
    four_mask[4] = 0xff;
    six[8..24].copy_from_slice(&Ipv6Addr::LOCALHOST.octets());
    six_mask[8..24].fill(0xff);
    let mut first = std::ptr::null_mut();
    for (address, mask) in [(six, six_mask), (four, four_mask)] {
        let null = std::ptr::null_mut();
        // IFF_UP, IFF_LOOPBACK and IFF_RUNNING.
        let interface =
            Interface { next: first, name: c"lo".as_ptr(), flags: 0x49, address: null, mask: null, far: null, data: null.cast() };
        let one = Box::into_raw(Box::new(KeptInterface { interface, address, mask }));
        // SAFETY: just made.
        unsafe {
            (*one).interface.address = (&raw mut (*one).address).cast();
            (*one).interface.mask = (&raw mut (*one).mask).cast();
        }
        first = one.cast();
    }
    // SAFETY: room for one, says the caller.
    unsafe { to.write(first) };
    0
}
pub unsafe extern "C" fn freeifaddrs(mut at: *mut Interface) {
    while !at.is_null() {
        // SAFETY: `getifaddrs` made each of them, as a `KeptInterface`.
        let one = unsafe { Box::from_raw(at.cast::<KeptInterface>()) };
        at = one.interface.next;
    }
}
pub extern "C" fn gai_strerror(n: c_int) -> *const c_char {
    const SAID: [&CStr; 15] = [
        c"Success",
        c"Address family for hostname not supported",
        c"Temporary failure in name resolution",
        c"Invalid value for ai_flags",
        c"Non-recoverable failure in name resolution",
        c"ai_family not supported",
        c"Memory allocation failure",
        c"No address associated with hostname",
        c"hostname or servname not provided, or not known",
        c"servname not supported for ai_socktype",
        c"ai_socktype not supported",
        c"System error returned in errno",
        c"Invalid value for hints",
        c"Resolved protocol is unknown",
        c"Argument buffer overflow",
    ];
    usize::try_from(n).ok().and_then(|n| SAID.get(n)).unwrap_or(&c"Unknown error").as_ptr()
}

pub unsafe extern "C" fn inet_ntop(family: c_int, from: *const u8, to: *mut c_char, room: u32) -> *const c_char {
    // SAFETY: an address of that family, and as much room as is said.
    unsafe {
        let text = match family {
            2 => Ipv4Addr::from(from.cast::<[u8; 4]>().read()).to_string(),
            10 => Ipv6Addr::from(from.cast::<[u8; 16]>().read()).to_string(),
            _ => return refuse_none(97).unwrap_or(std::ptr::null()),
        };
        if text.len() >= room as usize {
            return refuse_none(28).unwrap_or(std::ptr::null());
        }
        std::ptr::copy_nonoverlapping(text.as_ptr().cast(), to, text.len());
        to.add(text.len()).write(0);
    }
    to
}
/// An address in the forms of old: up to four numbers, the last of which fills what is left, each decimal, octal or
/// hexadecimal.
pub fn old_address(text: &str) -> Option<[u8; 4]> {
    // What follows a space is not looked at.
    let text = text.split(|c: char| c.is_ascii_whitespace()).next()?;
    let parts: Vec<u32> = text.split('.').map(number).collect::<Option<_>>()?;
    let (last, first) = parts.split_last()?;
    if first.len() > 3 || first.iter().any(|&p| p > 255) || u64::from(*last) >= 1 << (32 - 8 * first.len()) {
        return None;
    }
    let first = first.iter().enumerate().fold(0, |all, (i, p)| all | p << (24 - 8 * i));
    Some((first | last).to_be_bytes())
}
fn number(text: &str) -> Option<u32> {
    // `from_str_radix` takes a sign, and an address has none.
    let digits = |s: &str, base| s.bytes().all(|b| b.is_ascii_alphanumeric()).then(|| u32::from_str_radix(s, base).ok()).flatten();
    match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(rest) => digits(rest, 16),
        None if text.len() > 1 && text.starts_with('0') => digits(text, 8),
        None => digits(text, 10),
    }
}
pub unsafe extern "C" fn inet_aton(from: *const c_char, to: *mut [u8; 4]) -> c_int {
    // SAFETY: a string, and room for an address or null.
    unsafe {
        let Some(address) = CStr::from_ptr(from).to_str().ok().and_then(old_address) else { return 0 };
        if let Some(to) = to.as_mut() {
            *to = address;
        }
    }
    1
}
pub unsafe extern "C" fn inet_pton(family: c_int, from: *const c_char, to: *mut u8) -> c_int {
    // SAFETY: a string, and room for an address of that family.
    unsafe {
        let text = CStr::from_ptr(from).to_str().unwrap_or("");
        match family {
            2 => text.parse::<Ipv4Addr>().map(|a| to.cast::<[u8; 4]>().write(a.octets())).map_or(0, |()| 1),
            10 => text.parse::<Ipv6Addr>().map(|a| to.cast::<[u8; 16]>().write(a.octets())).map_or(0, |()| 1),
            _ => refuse(97),
        }
    }
}
/// Four numbers with dots between; INADDR_NONE for anything else.
pub unsafe extern "C" fn inet_addr(from: *const c_char) -> u32 {
    let mut to = [0xff; 4];
    // SAFETY: the caller's string, and room for four bytes.
    unsafe { inet_pton(2, from, to.as_mut_ptr()) };
    u32::from_le_bytes(to)
}

/// No interface of a phone's is here.
pub unsafe extern "C" fn if_indextoname(n: c_uint, to: *mut c_char) -> *const c_char {
    if n == 1 {
        // SAFETY: room for 16, says the caller.
        unsafe { to.copy_from_nonoverlapping(c"lo".as_ptr(), 3) };
        return to;
    }
    refuse_none(6).unwrap_or(std::ptr::null())
}
pub unsafe extern "C" fn if_nametoindex(name: *const c_char) -> c_uint {
    // SAFETY: a string, says the caller.
    if unsafe { CStr::from_ptr(name) } == c"lo" {
        return 1;
    }
    set_errno(19);
    0
}
/// What an Android phone calls itself.
pub unsafe extern "C" fn gethostname(to: *mut c_char, room: usize) -> c_int {
    if room < 10 {
        return refuse(36);
    }
    // SAFETY: room for the ten.
    unsafe { std::ptr::copy_nonoverlapping(c"localhost".as_ptr(), to, 10) };
    0
}

/// An address in numbers, which is all there is without a network. It answers a number of its own kind, as on a Mac.
pub unsafe extern "C" fn getnameinfo(
    a: *const u8,
    size: u32,
    host: *mut c_char,
    hosts: usize,
    service: *mut c_char,
    services: usize,
    flags: c_int,
) -> c_int {
    // NI_NAMEREQD: a name or nothing.
    if flags & 4 != 0 {
        return 8;
    }
    // SAFETY: the caller's address, and room for as much as it says.
    unsafe {
        let Some((a, size)) = to_mac(a, size) else { return 5 };
        // NI_NUMERICHOST and NI_NUMERICSERV.
        sys::getnameinfo(a.0.as_ptr(), size, host, hosts as u32, service, services as u32, flags | 2 | 8)
    }
}
