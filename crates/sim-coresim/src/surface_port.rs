//! IOSurfaces between processes over Mach: how an emulator hands a frame to simee without copying
//! it (`sim_core::stream::Record::Surface`, `emu -gpu metal`, issue #356).
//!
//! The receiving side checks a fresh bootstrap name in ([`SurfaceInbox::check_in`]): launchd
//! makes the name for it and gives it the port's receive right, as Chromium's Mach port rendezvous
//! does. It tells the sender the name over the display socket (`surfaces <name>`). The sender
//! looks the name up ([`SurfaceOutbox::look_up`]) and, per frame, moves a send right for the
//! surface (`IOSurfaceCreateMachPort`) to the port in a message with id
//! [`sim_core::stream::SURFACE_MSG_ID`]: one port descriptor, then the frame's sequence number.
//! The receiver turns the right back into the surface (`IOSurfaceLookupFromMachPort`).
//! `emu_gfxstream::metal` holds emu's own sender, with the same message layout.
//!
//! The camera feed's protocol 2 (`sim_camera::feed`, issue #679) runs the other way: the shim in a
//! simulator app checks a name in to the device's launchd_sim, simee looks it up there
//! ([`crate::Device::look_up_port`], then [`SurfaceOutbox::from_send_right`]) and sends each frame
//! as a surface from a [`SurfaceRing`] with [`SurfaceOutbox::send_frame`]: one port descriptor,
//! then the feed's 32-byte frame header.

use std::ffi::{CString, c_char, c_void};
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use sim_core::stream::SURFACE_MSG_ID;

use crate::display::Surface;
use crate::error::{Error, Result};

type MachPort = u32;
type KernReturn = i32;

const MACH_MSG_TYPE_MOVE_SEND: u32 = 17;
const MACH_MSG_TYPE_COPY_SEND: u32 = 19;
/// A received send right (`MACH_MSG_TYPE_PORT_SEND`).
const MACH_MSG_TYPE_PORT_SEND: u8 = 17;
const MACH_MSGH_BITS_COMPLEX: u32 = 0x8000_0000;
const MACH_MSG_PORT_DESCRIPTOR: u8 = 0;
const MACH_SEND_MSG: i32 = 1;
const MACH_RCV_MSG: i32 = 2;
const MACH_SEND_TIMEOUT: i32 = 0x10;
const MACH_RCV_TIMEOUT: i32 = 0x100;
const MACH_RCV_TIMED_OUT: KernReturn = 0x1000_4003;
const MACH_RCV_TOO_LARGE: KernReturn = 0x1000_4004;
const MACH_PORT_RIGHT_RECEIVE: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Header {
    bits: u32,
    size: u32,
    remote: MachPort,
    local: MachPort,
    voucher: MachPort,
    id: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PortDescriptor {
    name: MachPort,
    pad1: u32,
    pad2: u16,
    disposition: u8,
    kind: u8,
}

/// The surface message: a complex message with one port and the sequence number.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Message {
    header: Header,
    descriptors: u32,
    port: PortDescriptor,
    seq: u32,
}

/// A frame message: one port, then a fixed 32-byte payload (the camera feed's frame header).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FrameMessage {
    header: Header,
    descriptors: u32,
    port: PortDescriptor,
    payload: [u8; FRAME_PAYLOAD],
}

/// Bytes of payload a [`SurfaceOutbox::send_frame`] message carries after its port.
pub const FRAME_PAYLOAD: usize = 32;

const _: () = assert!(std::mem::size_of::<FrameMessage>() == 72);

/// `MACH_SEND_TIMED_OUT`: the destination's queue is full (a zero-timeout send).
const MACH_SEND_TIMED_OUT: KernReturn = 0x1000_0004;

/// A received [`Message`] and the kernel's audit trailer right after it (at the message's size,
/// rounded to 4 bytes: `Message` is 44, so no gap).
#[repr(C)]
#[derive(Default)]
struct Received {
    message: Message,
    trailer: AuditTrailer,
}

/// `mach_msg_audit_trailer_t`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AuditTrailer {
    kind: u32,
    size: u32,
    seqno: u32,
    sender: [u32; 2],
    /// `audit_token_t`; the sender's pid is `val[5]` (`audit_token_to_pid`).
    audit: [u32; 8],
}

const _: () = assert!(std::mem::size_of::<Message>() == 44 && std::mem::offset_of!(Received, trailer) == 44);
const _: () = assert!(std::mem::size_of::<AuditTrailer>() == 52);

/// `MACH_RCV_TRAILER_TYPE(MACH_MSG_TRAILER_FORMAT_0) | MACH_RCV_TRAILER_ELEMENTS(MACH_RCV_TRAILER_AUDIT)`.
const MACH_RCV_TRAILER_AUDIT: i32 = 3 << 24;

unsafe extern "C" {
    static bootstrap_port: MachPort;
    static mach_task_self_: MachPort;
    fn bootstrap_check_in(bp: MachPort, name: *const c_char, port: *mut MachPort) -> KernReturn;
    fn bootstrap_look_up(bp: MachPort, name: *const c_char, port: *mut MachPort) -> KernReturn;
    fn mach_msg(
        msg: *mut c_void,
        option: i32,
        send_size: u32,
        rcv_size: u32,
        rcv_name: MachPort,
        timeout: u32,
        notify: MachPort,
    ) -> KernReturn;
    fn mach_msg_destroy(msg: *mut Header);
    fn mach_port_deallocate(task: MachPort, name: MachPort) -> KernReturn;
    fn mach_port_mod_refs(task: MachPort, name: MachPort, right: u32, delta: i32) -> KernReturn;
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceCreateMachPort(surface: *const AnyObject) -> MachPort;
    fn IOSurfaceLookupFromMachPort(port: MachPort) -> *mut AnyObject;
}

fn task() -> MachPort {
    // SAFETY: the task's own port name, set by libSystem before main.
    unsafe { mach_task_self_ }
}

fn mach_error(op: &'static str, kr: KernReturn) -> Error {
    Error::Service { op, message: format!("kern_return_t {kr:#x}") }
}

/// A bootstrap name no other inbox of this host has.
fn fresh_name() -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("dev.simee.surfaces.{}.{n}.{t:x}", std::process::id())
}

/// The process at the other end of a connected Unix socket (`LOCAL_PEERPID`): the emulator a
/// display connection reached, whose surfaces alone an inbox takes ([`SurfaceInbox::check_in`]).
pub fn peer_pid(stream: &std::os::unix::net::UnixStream) -> Option<i32> {
    use std::os::fd::AsRawFd;
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: a live socket descriptor and an out-buffer of `len` bytes for the pid.
    let rc = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_LOCAL, libc::LOCAL_PEERPID, (&raw mut pid).cast(), &mut len) };
    (rc == 0 && pid > 0).then_some(pid)
}

/// The receive side: a port checked in under a fresh bootstrap name, which a sender looks up.
pub struct SurfaceInbox {
    port: MachPort,
    name: String,
    /// The only process whose messages are taken (by the kernel's audit token for the sender).
    sender: i32,
}

// SAFETY: a port name is valid on every thread of the task; receives on it are serialized by the
// kernel.
unsafe impl Send for SurfaceInbox {}
// SAFETY: as above.
unsafe impl Sync for SurfaceInbox {}

impl SurfaceInbox {
    /// Checks a fresh name in with launchd and takes its receive right. Only surfaces process
    /// `sender` sends are taken: the name can be found by any process of the user, so anyone else's
    /// message is dropped ([`peer_pid`] says which process the emulator is).
    pub fn check_in(sender: i32) -> Result<SurfaceInbox> {
        let name = fresh_name();
        let c = CString::new(name.clone()).map_err(|e| Error::Invalid(e.to_string()))?;
        let mut port = 0;
        // SAFETY: the task's bootstrap port, a NUL-terminated name and a live out-pointer.
        let kr = unsafe { bootstrap_check_in(bootstrap_port, c.as_ptr(), &mut port) };
        if kr != 0 || port == 0 {
            return Err(mach_error("bootstrap_check_in", kr));
        }
        Ok(SurfaceInbox { port, name, sender })
    }

    /// The bootstrap name a sender looks up (`surfaces <name>`).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The next surface sent here and its sequence number, waiting up to `timeout`; `None` when
    /// none came by then. A malformed message, or one from a process other than the inbox's
    /// sender, is dropped (its rights freed) and the wait goes on.
    pub fn recv(&self, timeout: Duration) -> Result<Option<(u32, Surface)>> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let mut buf = Received::default();
            let size = std::mem::size_of::<Received>() as u32;
            // SAFETY: `buf` is a writable buffer of `size` bytes, aligned for a message header; the
            // port is our receive right.
            let kr = unsafe {
                mach_msg(
                    (&raw mut buf.message.header).cast(),
                    MACH_RCV_MSG | MACH_RCV_TIMEOUT | MACH_RCV_TRAILER_AUDIT,
                    0,
                    size,
                    self.port,
                    left.as_millis().min(u128::from(u32::MAX)) as u32,
                    0,
                )
            };
            if kr == MACH_RCV_TIMED_OUT {
                return Ok(None);
            }
            // Bigger than a surface message: the kernel dropped it (no MACH_RCV_LARGE); not ours.
            if kr == MACH_RCV_TOO_LARGE {
                continue;
            }
            if kr != 0 {
                return Err(mach_error("mach_msg (receive)", kr));
            }
            let (m, t) = (buf.message, buf.trailer);
            // The kernel's word for who sent it, not the message's.
            let from_sender = t.kind == 0 && t.size as usize >= std::mem::size_of::<AuditTrailer>() && t.audit[5] as i32 == self.sender;
            let shaped = from_sender
                && m.header.id == SURFACE_MSG_ID
                && m.header.bits & MACH_MSGH_BITS_COMPLEX != 0
                && m.header.size as usize == std::mem::size_of::<Message>()
                && m.descriptors == 1
                && m.port.kind == MACH_MSG_PORT_DESCRIPTOR
                && m.port.disposition == MACH_MSG_TYPE_PORT_SEND;
            if !shaped {
                // SAFETY: a message the kernel just delivered into `buf`; this frees its rights.
                unsafe { mach_msg_destroy(&mut buf.message.header) };
                continue;
            }
            // SAFETY: a send right we were just given; the lookup returns a +1 surface or null,
            // and the right is ours to free after it.
            let surface = unsafe {
                let s = IOSurfaceLookupFromMachPort(m.port.name);
                mach_port_deallocate(task(), m.port.name);
                s
            };
            // SAFETY: a +1 IOSurfaceRef (an Objective-C object) the handle takes over.
            if let Some(s) = unsafe { Retained::from_raw(surface) } {
                return Ok(Some((m.seq, Surface::from_retained(s))));
            }
        }
    }
}

impl Drop for SurfaceInbox {
    fn drop(&mut self) {
        // SAFETY: our receive right, destroyed once; launchd drops the name with it.
        unsafe { mach_port_mod_refs(task(), self.port, MACH_PORT_RIGHT_RECEIVE, -1) };
    }
}

/// The send side: a send right to an inbox, by its bootstrap name. emu's own is
/// `emu_gfxstream::metal::MachSender`; this one is for front ends and tests.
pub struct SurfaceOutbox {
    port: MachPort,
}

// SAFETY: a send right's name is valid on every thread of the task; sends are atomic.
unsafe impl Send for SurfaceOutbox {}
// SAFETY: as above.
unsafe impl Sync for SurfaceOutbox {}

impl SurfaceOutbox {
    pub fn look_up(name: &str) -> Result<SurfaceOutbox> {
        let c = CString::new(name).map_err(|e| Error::Invalid(e.to_string()))?;
        let mut port = 0;
        // SAFETY: the task's bootstrap port, a NUL-terminated name and a live out-pointer.
        let kr = unsafe { bootstrap_look_up(bootstrap_port, c.as_ptr(), &mut port) };
        if kr != 0 || port == 0 {
            return Err(mach_error("bootstrap_look_up", kr));
        }
        Ok(SurfaceOutbox { port })
    }

    /// Sends `surface` as number `seq`, without blocking: a full queue is an error.
    pub fn send(&self, surface: &Surface, seq: u32) -> Result<()> {
        let port = surface.mach_port().ok_or_else(|| Error::Service { op: "IOSurfaceCreateMachPort", message: "no port".into() })?;
        let mut m = Message {
            header: Header {
                bits: MACH_MSG_TYPE_COPY_SEND | MACH_MSGH_BITS_COMPLEX,
                size: std::mem::size_of::<Message>() as u32,
                remote: self.port,
                id: SURFACE_MSG_ID,
                ..Header::default()
            },
            descriptors: 1,
            port: PortDescriptor {
                name: port,
                disposition: MACH_MSG_TYPE_MOVE_SEND as u8,
                kind: MACH_MSG_PORT_DESCRIPTOR,
                ..PortDescriptor::default()
            },
            seq,
        };
        // SAFETY: a well-formed message of the size given, to our send right.
        let kr = unsafe { mach_msg((&raw mut m.header).cast(), MACH_SEND_MSG | MACH_SEND_TIMEOUT, m.header.size, 0, 0, 0, 0) };
        if kr != 0 {
            unsent(kr, m.port.name, m.header.remote);
            return Err(mach_error("mach_msg (send)", kr));
        }
        Ok(())
    }

    /// Takes over a send right this task holds: one [`crate::Device::look_up_port`] returned.
    /// Dropping the outbox releases it.
    pub fn from_send_right(port: u32) -> SurfaceOutbox {
        SurfaceOutbox { port }
    }

    /// Sends `surface` in a message with id `id` and `payload` after its port, without blocking:
    /// `Ok(false)` when the receiver's queue is full (the frame is dropped, the receiver is still
    /// there), an error when it can't be sent at all (the receiver is gone: its port is dead).
    pub fn send_frame(&self, surface: &Surface, id: i32, payload: &[u8; FRAME_PAYLOAD]) -> Result<bool> {
        let port = surface.mach_port().ok_or_else(|| Error::Service { op: "IOSurfaceCreateMachPort", message: "no port".into() })?;
        let mut m = FrameMessage {
            header: Header {
                bits: MACH_MSG_TYPE_COPY_SEND | MACH_MSGH_BITS_COMPLEX,
                size: std::mem::size_of::<FrameMessage>() as u32,
                remote: self.port,
                id,
                ..Header::default()
            },
            descriptors: 1,
            port: PortDescriptor {
                name: port,
                disposition: MACH_MSG_TYPE_MOVE_SEND as u8,
                kind: MACH_MSG_PORT_DESCRIPTOR,
                ..PortDescriptor::default()
            },
            payload: *payload,
        };
        // SAFETY: a well-formed message of the size given, to our send right.
        let kr = unsafe { mach_msg((&raw mut m.header).cast(), MACH_SEND_MSG | MACH_SEND_TIMEOUT, m.header.size, 0, 0, 0, 0) };
        if kr == 0 {
            return Ok(true);
        }
        unsent(kr, m.port.name, m.header.remote);
        if kr & !0x3e00 == MACH_SEND_TIMED_OUT {
            return Ok(false);
        }
        Err(mach_error("mach_msg (send)", kr))
    }
}

/// Cleans up after a send that failed with `kr`: the moved surface right `moved` is still ours
/// (returned under its name), and a send copied in and handed back (a full queue times out)
/// returned one more reference on the destination `remote` too.
fn unsent(kr: KernReturn, moved: MachPort, remote: MachPort) {
    // SAFETY: a right this task holds.
    unsafe { mach_port_deallocate(task(), moved) };
    if sim_core::stream::mach_send_pseudo_received(kr) && remote != 0 {
        // SAFETY: the reference the pseudo-receive just gave this task.
        unsafe { mach_port_deallocate(task(), remote) };
    }
}

impl Drop for SurfaceOutbox {
    fn drop(&mut self) {
        // SAFETY: our send right, released once.
        unsafe { mach_port_deallocate(task(), self.port) };
    }
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    fn CFDictionaryCreateMutable(alloc: *const c_void, capacity: isize, keys: *const u8, values: *const u8) -> *mut c_void;
    fn CFDictionarySetValue(dict: *mut c_void, key: *const c_void, value: *const c_void);
    fn CFNumberCreate(alloc: *const c_void, kind: isize, value: *const c_void) -> *const c_void;
    fn CFStringCreateWithCString(alloc: *const c_void, c: *const c_char, encoding: u32) -> *const c_void;
    fn CFRelease(cf: *const c_void);
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    static kIOSurfaceWidth: *const c_void;
    static kIOSurfaceHeight: *const c_void;
    static kIOSurfaceBytesPerElement: *const c_void;
    static kIOSurfaceBytesPerRow: *const c_void;
    static kIOSurfacePixelFormat: *const c_void;
    fn IOSurfaceCreate(properties: *const c_void) -> *mut AnyObject;
    fn IOSurfaceGetID(surface: *const AnyObject) -> u32;
    fn IOSurfaceIsInUse(surface: *const AnyObject) -> u8;
    fn IOSurfaceLock(surface: *const AnyObject, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(surface: *const AnyObject, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetBaseAddress(surface: *const AnyObject) -> *mut c_void;
    fn IOSurfaceGetBytesPerRow(surface: *const AnyObject) -> usize;
}

/// What IOSurface asks of a BGRA surface.
fn bgra_keys(width: u32, height: u32, stride: i64) -> [(*const c_void, i64); 5] {
    // SAFETY: IOSurface's constant strings, set when the framework loads.
    unsafe {
        [
            (kIOSurfaceWidth, i64::from(width)),
            (kIOSurfaceHeight, i64::from(height)),
            (kIOSurfaceBytesPerElement, 4),
            (kIOSurfaceBytesPerRow, stride),
            (kIOSurfacePixelFormat, i64::from(u32::from_be_bytes(*b"BGRA"))),
        ]
    }
}

/// A BGRA surface whose pixels are memory the caller has, which another process may write: nothing is copied. What
/// reads the surface (VideoToolbox, the GPU) reads that memory.
pub struct MemorySurface<M> {
    surface: Surface,
    /// The pixels, kept mapped while the surface lives.
    _memory: std::sync::Arc<M>,
}

impl<M: AsRef<[u8]>> MemorySurface<M> {
    /// The `height` rows of `stride` bytes at `offset` in `memory`, which has to be mapped for reading and writing:
    /// IOSurface refuses it otherwise. `offset` is a multiple of the page size, and whole pages are there.
    pub fn new(memory: std::sync::Arc<M>, offset: usize, (width, height): (u32, u32), stride: usize) -> Result<MemorySurface<M>> {
        // SAFETY: a question about the system, with no memory of ours.
        let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap_or(16384);
        let bytes: &[u8] = (*memory).as_ref();
        let size = stride.checked_mul(height as usize).and_then(|n| n.checked_next_multiple_of(page));
        let there = size.filter(|&n| n > 0 && stride / 4 >= width as usize).and_then(|n| bytes.get(offset..)?.get(..n));
        let Some(rows) = there.filter(|r| r.as_ptr().addr().is_multiple_of(page)) else {
            return Err(Error::Invalid(format!("a {width}x{height} picture at {offset} isn't in {} bytes, in whole pages", bytes.len())));
        };
        // Private names, which IOSurface has had since the first iOS simulators; without them it makes memory of its own.
        let (address, length) = (Name::new("IOSurfaceAddress")?, Name::new("IOSurfaceAllocSize")?);
        let mut keys = bgra_keys(width, height, stride as i64).to_vec();
        keys.extend([(address.0, rows.as_ptr().expose_provenance() as i64), (length.0, rows.len() as i64)]);
        let surface = Surface::create(&keys)?;
        // SAFETY: a live surface; its base address is only compared.
        let base = unsafe { IOSurfaceGetBaseAddress(surface.as_raw().cast()) };
        if !std::ptr::eq(base.cast::<u8>(), rows.as_ptr()) {
            return Err(Error::Unavailable("IOSurface made memory of its own instead of taking the picture's".into()));
        }
        Ok(MemorySurface { surface, _memory: memory })
    }

    pub fn surface(&self) -> &Surface {
        &self.surface
    }

    /// Says the pixels have changed: IOSurface can't see another process write them, and what reads a surface may keep
    /// what it made of one whose count of changes stands still.
    pub fn changed(&self) {
        let raw: *const AnyObject = self.surface.as_raw().cast();
        // SAFETY: a live surface. Locked for writing and unlocked, with nothing written: that is what counts a change.
        unsafe {
            if IOSurfaceLock(raw, 0, std::ptr::null_mut()) == 0 {
                IOSurfaceUnlock(raw, 0, std::ptr::null_mut());
            }
        }
    }
}

/// A CoreFoundation string, released when dropped.
struct Name(*const c_void);

impl Name {
    fn new(s: &str) -> Result<Name> {
        const UTF8: u32 = 0x0800_0100;
        let c = CString::new(s).map_err(|_| Error::Invalid(s.into()))?;
        // SAFETY: a live C string, copied.
        let p = unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8) };
        if p.is_null() { Err(Error::Invalid(s.into())) } else { Ok(Name(p)) }
    }
}

impl Drop for Name {
    fn drop(&mut self) {
        // SAFETY: our own reference, released once.
        unsafe { CFRelease(self.0) };
    }
}

impl Surface {
    /// A new BGRA surface of `width` x `height` (rows 64-byte aligned), for senders and tests.
    pub fn new_bgra(width: u32, height: u32) -> Result<Surface> {
        let stride = (i64::from(width) * 4 + 63) & !63;
        Surface::create(&bgra_keys(width, height, stride))
    }

    /// A surface of the properties given.
    fn create(properties: &[(*const c_void, i64)]) -> Result<Surface> {
        let number = |v: i64| {
            // SAFETY: kCFNumberSInt64Type (4) reads an i64 from a live pointer.
            unsafe { CFNumberCreate(std::ptr::null(), 4, (&raw const v).cast()) }
        };
        // SAFETY: a CF dictionary with CF-type callbacks; the keys are IOSurface's constant
        // strings, the values fresh numbers the dictionary retains (released after insertion).
        let surface = unsafe {
            let dict = CFDictionaryCreateMutable(
                std::ptr::null(),
                0,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            );
            for &(k, v) in properties {
                let n = number(v);
                CFDictionarySetValue(dict, k, n);
                CFRelease(n);
            }
            let s = IOSurfaceCreate(dict);
            CFRelease(dict);
            s
        };
        // SAFETY: IOSurfaceCreate returns a +1 surface or null.
        let s = unsafe { Retained::from_raw(surface) }.ok_or_else(|| Error::Service { op: "IOSurfaceCreate", message: "null".into() })?;
        Ok(Surface::from_retained(s))
    }

    /// A new Mach send right for the surface (`IOSurfaceCreateMachPort`), owned by the caller.
    pub fn mach_port(&self) -> Option<u32> {
        // SAFETY: a live surface; the result is a new send right (0 on failure).
        Some(unsafe { IOSurfaceCreateMachPort(self.as_raw().cast()) }).filter(|&p| p != 0)
    }

    /// The surface's system-wide ID (`IOSurfaceGetID`): the same surface has the same ID in every
    /// process.
    pub fn id(&self) -> u32 {
        // SAFETY: a live, retained IOSurface.
        unsafe { IOSurfaceGetID(self.as_raw().cast()) }
    }

    /// Whether any process holds the surface (`IOSurfaceIsInUse`): true from the moment a port
    /// for it is sent until the receiver has freed that right and every buffer it made of the
    /// surface, so a sender that writes only surfaces not in use never writes one being read.
    pub fn in_use(&self) -> bool {
        // SAFETY: a live, retained IOSurface.
        unsafe { IOSurfaceIsInUse(self.as_raw().cast()) != 0 }
    }

    /// Copies a packed BGRA frame (`width * height * 4` bytes, top row first) into the surface,
    /// which must be a BGRA surface of that size; its rows may be padded.
    pub fn write_bgra(&self, bgra: &[u8], width: u32, height: u32) -> Result<()> {
        let row = width as usize * 4;
        if self.size() != (width, height) || self.pixel_format() != *b"BGRA" || bgra.len() != row * height as usize {
            return Err(Error::Invalid(format!(
                "a {width}x{height} BGRA frame of {} bytes doesn't fit a {:?} {} surface",
                bgra.len(),
                self.size(),
                String::from_utf8_lossy(&self.pixel_format())
            )));
        }
        let raw: *const AnyObject = self.as_raw().cast();
        // SAFETY: a live surface, locked for writing (no options) around the copy below.
        let kr = unsafe { IOSurfaceLock(raw, 0, std::ptr::null_mut()) };
        if kr != 0 {
            return Err(Error::Service { op: "IOSurfaceLock", message: format!("kern_return_t {kr:#x}") });
        }
        // SAFETY: while locked, the base address maps `height` rows of `stride` bytes each; the
        // stride is at least `row` (the surface is `width` BGRA pixels wide, checked above), and
        // `bgra` holds `height` rows of `row` bytes.
        let (base, stride) = unsafe {
            let base = IOSurfaceGetBaseAddress(raw).cast::<u8>();
            let stride = IOSurfaceGetBytesPerRow(raw);
            if !base.is_null() && stride >= row {
                if stride == row {
                    std::ptr::copy_nonoverlapping(bgra.as_ptr(), base, bgra.len());
                } else {
                    for (y, line) in bgra.chunks_exact(row).enumerate() {
                        std::ptr::copy_nonoverlapping(line.as_ptr(), base.add(y * stride), row);
                    }
                }
            }
            IOSurfaceUnlock(raw, 0, std::ptr::null_mut());
            (base, stride)
        };
        // Nothing copied: an error, so the caller doesn't send the surface's stale pixels as a
        // new frame.
        if base.is_null() || stride < row {
            return Err(Error::Service {
                op: "IOSurfaceGetBaseAddress",
                message: format!("nothing written: base {base:p}, {stride} bytes a row for rows of {row}"),
            });
        }
        Ok(())
    }
}

/// The surfaces a sender writes frames into and hands out ([`SurfaceRing::free`]): one nobody
/// holds ([`Surface::in_use`]), or a new one while there are fewer than its cap. Frames of a new
/// size start the ring over.
pub struct SurfaceRing {
    surfaces: Vec<Surface>,
    size: (u32, u32),
    cap: usize,
    next: usize,
}

impl SurfaceRing {
    /// A ring of at most `cap` surfaces (at least 1).
    pub fn new(cap: usize) -> SurfaceRing {
        SurfaceRing { surfaces: Vec::new(), size: (0, 0), cap: cap.max(1), next: 0 }
    }

    /// A `width` x `height` BGRA surface no process holds, or `None` when all `cap` are held (the
    /// receiver keeps them: drop the frame).
    pub fn free(&mut self, width: u32, height: u32) -> Result<Option<&Surface>> {
        if self.size != (width, height) {
            self.surfaces.clear();
            self.size = (width, height);
            self.next = 0;
        }
        let n = self.surfaces.len();
        // Round-robin from the one after the last handed out, so a receiver that just released a
        // surface isn't handed it back while it might still be reading its own copy.
        let found = (0..n).map(|k| (self.next + k) % n).find(|&i| !self.surfaces[i].in_use());
        let i = match found {
            Some(i) => i,
            None if n < self.cap => {
                self.surfaces.push(Surface::new_bgra(width, height)?);
                n
            }
            None => return Ok(None),
        };
        self.next = (i + 1) % self.surfaces.len();
        Ok(Some(&self.surfaces[i]))
    }

    /// Surfaces made so far.
    pub fn len(&self) -> usize {
        self.surfaces.len()
    }

    /// Whether none has been made yet.
    pub fn is_empty(&self) -> bool {
        self.surfaces.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me() -> i32 {
        std::process::id() as i32
    }

    unsafe extern "C" {
        fn mach_port_get_refs(task: MachPort, name: MachPort, right: u32, refs: *mut u32) -> KernReturn;
    }

    /// User references this task holds on send right `port`.
    fn send_refs(port: MachPort) -> u32 {
        let mut refs = 0;
        // SAFETY: the task's own port, a name it holds and a live out-pointer; MACH_PORT_RIGHT_SEND
        // is 0.
        let kr = unsafe { mach_port_get_refs(task(), port, 0, &mut refs) };
        assert_eq!(kr, 0, "mach_port_get_refs");
        refs
    }

    #[test]
    fn a_refused_send_leaves_the_outboxs_right_to_the_inbox_as_it_was() {
        let inbox = SurfaceInbox::check_in(me()).expect("check in");
        let outbox = SurfaceOutbox::look_up(inbox.name()).expect("look up");
        let s = Surface::new_bgra(4, 4).expect("surface");
        let before = send_refs(outbox.port);
        let sent = (0..64).take_while(|&i| outbox.send(&s, i).is_ok()).count();
        assert!(sent < 64, "the queue fills");
        for i in 0..3 {
            assert!(outbox.send(&s, 100 + i).is_err(), "still full");
        }
        assert_eq!(send_refs(outbox.port), before, "a timed-out send hands the destination back: dropped again");
    }

    #[test]
    fn an_inbox_takes_surfaces_only_from_the_sender_it_was_made_for() {
        let s = Surface::new_bgra(4, 4).expect("surface");
        // Made for another process: ours is dropped, rights and all, and nothing is left queued.
        let theirs = SurfaceInbox::check_in(me() + 1).expect("check in");
        let outbox = SurfaceOutbox::look_up(theirs.name()).expect("look up");
        outbox.send(&s, 1).expect("send");
        assert!(theirs.recv(Duration::ZERO).expect("recv").is_none(), "not from its sender");
        // Made for this one: taken.
        let ours = SurfaceInbox::check_in(me()).expect("check in");
        let outbox = SurfaceOutbox::look_up(ours.name()).expect("look up");
        outbox.send(&s, 2).expect("send");
        assert_eq!(ours.recv(Duration::ZERO).expect("recv").map(|(seq, got)| (seq, got.id())), Some((2, s.id())));
    }

    #[test]
    fn a_connected_sockets_peer_is_found_by_pid() {
        let (a, _b) = std::os::unix::net::UnixStream::pair().expect("pair");
        assert_eq!(peer_pid(&a), Some(me()));
    }

    #[test]
    fn surfaces_cross_a_checked_in_port_by_name() {
        let inbox = SurfaceInbox::check_in(me()).expect("check in");
        let outbox = SurfaceOutbox::look_up(inbox.name()).expect("look up");
        assert!(inbox.recv(Duration::from_millis(1)).expect("recv").is_none(), "nothing sent yet");
        let a = Surface::new_bgra(64, 32).expect("surface");
        let b = Surface::new_bgra(8, 8).expect("surface");
        outbox.send(&a, 1).expect("send a");
        outbox.send(&b, 2).expect("send b");
        // In order, the same surfaces (by ID), at their sizes.
        let (seq, got) = inbox.recv(Duration::from_secs(1)).expect("recv").expect("a");
        assert_eq!((seq, got.id(), got.size()), (1, a.id(), (64, 32)));
        let (seq, got) = inbox.recv(Duration::from_secs(1)).expect("recv").expect("b");
        assert_eq!((seq, got.id(), got.size()), (2, b.id(), (8, 8)));
        // A dropped inbox takes its name with it: a sender can no longer find it.
        let name = inbox.name().to_owned();
        drop(inbox);
        assert!(outbox.send(&a, 3).is_err(), "the port is dead");
        // launchd releases the name a moment after the port dies, not in the same instant: poll
        // for it, up to a deadline that only a name launchd never releases outlasts.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while SurfaceOutbox::look_up(&name).is_ok() {
            assert!(std::time::Instant::now() < deadline, "the name went with its port");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Receives one frame message on `inbox`'s port: its id, payload and surface.
    fn recv_frame(inbox: &SurfaceInbox) -> Option<(i32, [u8; FRAME_PAYLOAD], Surface)> {
        #[repr(C)]
        #[derive(Default)]
        struct Got {
            message: FrameMessage,
            trailer: AuditTrailer,
        }
        let mut buf = Got::default();
        // SAFETY: a writable buffer of the size given, aligned for a header; our receive right.
        let kr = unsafe {
            mach_msg(
                (&raw mut buf.message.header).cast(),
                MACH_RCV_MSG | MACH_RCV_TIMEOUT,
                0,
                std::mem::size_of::<Got>() as u32,
                inbox.port,
                1000,
                0,
            )
        };
        if kr != 0 {
            return None;
        }
        let m = buf.message;
        assert_eq!((m.descriptors, m.port.kind, m.port.disposition), (1, MACH_MSG_PORT_DESCRIPTOR, MACH_MSG_TYPE_PORT_SEND));
        // SAFETY: the send right just received; the lookup returns a +1 surface or null.
        let surface = unsafe {
            let s = IOSurfaceLookupFromMachPort(m.port.name);
            mach_port_deallocate(task(), m.port.name);
            Retained::from_raw(s)
        }?;
        Some((m.header.id, m.payload, Surface::from_retained(surface)))
    }

    /// The surface's pixels, packed rows.
    fn read_bgra(s: &Surface) -> Vec<u8> {
        let (w, h) = s.size();
        let row = w as usize * 4;
        let raw: *const AnyObject = s.as_raw().cast();
        let mut out = Vec::with_capacity(row * h as usize);
        // SAFETY: a live surface locked read-only (1) around reading its `h` rows of `stride` bytes.
        unsafe {
            IOSurfaceLock(raw, 1, std::ptr::null_mut());
            let base = IOSurfaceGetBaseAddress(raw).cast::<u8>();
            let stride = IOSurfaceGetBytesPerRow(raw);
            for y in 0..h as usize {
                out.extend_from_slice(std::slice::from_raw_parts(base.add(y * stride), row));
            }
            IOSurfaceUnlock(raw, 1, std::ptr::null_mut());
        }
        out
    }

    #[test]
    fn a_frame_crosses_with_its_payload_and_pixels() {
        let inbox = SurfaceInbox::check_in(me()).expect("check in");
        // A send right as the device's lookup hands one over: a lookup's own right, taken over.
        let mut port = 0;
        let c = CString::new(inbox.name()).expect("name");
        // SAFETY: the task's bootstrap port, a NUL-terminated name and a live out-pointer.
        assert_eq!(unsafe { bootstrap_look_up(bootstrap_port, c.as_ptr(), &mut port) }, 0);
        let outbox = SurfaceOutbox::from_send_right(port);
        // 6 pixels wide: rows of 24 bytes, padded to 64 in the surface.
        let (w, h) = (6u32, 3u32);
        let frame: Vec<u8> = (0..w * h * 4).map(|i| i as u8).collect();
        let s = Surface::new_bgra(w, h).expect("surface");
        s.write_bgra(&frame, w, h).expect("write");
        let payload: [u8; FRAME_PAYLOAD] = std::array::from_fn(|i| 0xa0 + i as u8);
        assert!(outbox.send_frame(&s, 0x5349_4d46, &payload).expect("send"));
        let (id, got_payload, got) = recv_frame(&inbox).expect("a frame");
        assert_eq!((id, got_payload, got.id()), (0x5349_4d46, payload, s.id()));
        assert_eq!(read_bgra(&got), frame, "the frame's pixels, row by row past the padding");
        // A frame of another size, or a short one, is refused rather than written in part.
        assert!(s.write_bgra(&frame, h, w).is_err());
        assert!(s.write_bgra(&frame[1..], w, h).is_err());
    }

    #[test]
    fn a_surface_captures_as_rgba_rows_past_its_padding() {
        // 6 pixels wide: rows of 24 bytes, padded to 64 in the surface.
        let (w, h) = (6u32, 3u32);
        let bgra: Vec<u8> = (0..w * h * 4).map(|i| i as u8).collect();
        let s = Surface::new_bgra(w, h).expect("surface");
        s.write_bgra(&bgra, w, h).expect("write");
        let frame = s.capture().expect("capture");
        assert_eq!((frame.width, frame.height), (w, h));
        let rgba: Vec<u8> = bgra.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], 0xff]).collect();
        assert_eq!(frame.rgba, rgba, "each pixel's blue and red swapped, opaque, the padding left out");
    }

    #[test]
    fn a_full_frame_queue_drops_the_frame_and_a_dead_port_is_an_error() {
        let inbox = SurfaceInbox::check_in(me()).expect("check in");
        let outbox = SurfaceOutbox::look_up(inbox.name()).expect("look up");
        let s = Surface::new_bgra(4, 4).expect("surface");
        let payload = [0; FRAME_PAYLOAD];
        let sent = (0..64).take_while(|_| outbox.send_frame(&s, 1, &payload).expect("sent or dropped")).count();
        assert!(sent < 64, "the queue fills");
        let before = send_refs(outbox.port);
        assert!(!outbox.send_frame(&s, 1, &payload).expect("dropped, not failed"));
        assert_eq!(send_refs(outbox.port), before, "a dropped frame leaves the outbox's right as it was");
        drop(inbox);
        assert!(outbox.send_frame(&s, 1, &payload).is_err(), "the receiver is gone");
    }

    #[test]
    fn a_surface_is_in_use_while_its_port_is_out_and_the_ring_skips_it() {
        let inbox = SurfaceInbox::check_in(me()).expect("check in");
        let outbox = SurfaceOutbox::look_up(inbox.name()).expect("look up");
        let mut ring = SurfaceRing::new(2);
        let first = ring.free(8, 8).expect("free").expect("a new one").id();
        // Not handed out yet: still free, and the ring offers it again rather than making more.
        assert_eq!(ring.free(8, 8).expect("free").map(Surface::id), Some(first));
        assert_eq!(ring.len(), 1);
        let s = ring.free(8, 8).expect("free").expect("one");
        assert_eq!(s.id(), first);
        assert!(outbox.send_frame(s, 1, &[0; FRAME_PAYLOAD]).expect("send"));
        // In flight: in use, so the ring makes a second, then has none left.
        let second = ring.free(8, 8).expect("free").expect("a second").id();
        assert_ne!(second, first);
        let held = ring.free(8, 8).expect("free").expect("the second again").id();
        assert_eq!(held, second);
        let s2 = ring.free(8, 8).expect("free").expect("the second").id();
        assert_eq!(s2, second);
        // Received and released: the first is free again.
        let (_, _, got) = recv_frame(&inbox).expect("frame");
        assert_eq!(got.id(), first);
        // (In this process the lookup is the sender's own surface object, which a plain retain doesn't
        // mark in use; another process's lookup and its buffers do, until it frees them: the lane's
        // probe on a simulator, docs/research/camera-feed-v2.md.)
        drop(got);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while ring.free(8, 8).expect("free").map(Surface::id) != Some(first) {
            assert!(std::time::Instant::now() < deadline, "released");
        }
        // A new size starts over: the 8x8 surfaces go, and the one offered is a new 16x8 one. (Not
        // checked by ID: the first is released here, and IOSurface IDs are reused once freed, so
        // the new surface may well get the first's ID.)
        let resized = ring.free(16, 8).expect("free").expect("a new one");
        assert_eq!((resized.size(), resized.in_use()), ((16, 8), false));
        assert_eq!(ring.len(), 1);
    }

    #[test]
    fn a_ring_with_every_surface_held_has_none_free() {
        let inbox = SurfaceInbox::check_in(me()).expect("check in");
        let outbox = SurfaceOutbox::look_up(inbox.name()).expect("look up");
        let mut ring = SurfaceRing::new(1);
        let s = ring.free(4, 4).expect("free").expect("one");
        assert!(outbox.send_frame(s, 1, &[0; FRAME_PAYLOAD]).expect("send"));
        assert!(ring.free(4, 4).expect("free").is_none(), "the only surface is out");
    }

    #[test]
    fn a_full_inbox_refuses_rather_than_blocking() {
        let inbox = SurfaceInbox::check_in(me()).expect("check in");
        let outbox = SurfaceOutbox::look_up(inbox.name()).expect("look up");
        let s = Surface::new_bgra(4, 4).expect("surface");
        let sent = (0..64).take_while(|&i| outbox.send(&s, i).is_ok()).count();
        assert!(sent < 64, "a port queues a few messages, not 64");
        // Refused because it would have to wait (a zero timeout), not queued or blocked on.
        let refused = outbox.send(&s, 64).expect_err("full").to_string();
        assert!(refused.contains("0x10000004"), "MACH_SEND_TIMED_OUT: {refused}");
        // The ones queued still arrive.
        for i in 0..sent as u32 {
            assert_eq!(inbox.recv(Duration::from_secs(1)).expect("recv").map(|(seq, _)| seq), Some(i));
        }
    }
}
