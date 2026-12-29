//! The `dtuhidd` input transport (#2741): one XPC connection from the host to the device's
//! `dtuhidd` digitizer service, for the touches and keys the legacy HID services drop once the
//! device's input switched to `dtuhidd` (Xcode 27's Device Hub; `sim_core::dtuhidd`).
//!
//! The service's Mach port is looked up in the device's bootstrap namespace (`SimDevice`
//! `lookup:error:`), wrapped in an endpoint by libxpc's private `xpc_endpoint_create_mach_port_4sim`
//! and connected; `xpc_connection_enable_sim2host_4sim` marks the connection as coming from the
//! host, without which the daemon sees the peer but no payload. The private symbols are looked up
//! at runtime, so a libxpc without them is [`Error::Unavailable`]. The messages themselves are
//! `sim_core::dtuhidd`'s. The sequence is the one idb publishes (`SimulatorXPCConnection.swift`,
//! MIT).

use std::ffi::{CString, c_char, c_void};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use block2::RcBlock;
use objc2::msg_send;
use objc2::runtime::AnyObject;
use objc2_foundation::NSError;
use sim_core::dtuhidd::{self, Wire};

use crate::error::{Error, Result};
use crate::rt::{self, ObjBlock, VoidBlock};

/// libxpc's object handle (`xpc_object_t`, `xpc_connection_t`).
type Xpc = *mut c_void;

type EndpointFromPortFn = unsafe extern "C" fn(u32, u64, u64) -> Xpc;
type ConnectionFromEndpointFn = unsafe extern "C" fn(Xpc) -> Xpc;
type EnableSim2HostFn = unsafe extern "C" fn(Xpc);

unsafe extern "C" {
    fn xpc_dictionary_create(keys: *const *const c_char, values: *const Xpc, count: usize) -> Xpc;
    fn xpc_dictionary_set_uint64(dict: Xpc, key: *const c_char, value: u64);
    fn xpc_dictionary_set_double(dict: Xpc, key: *const c_char, value: f64);
    fn xpc_dictionary_set_bool(dict: Xpc, key: *const c_char, value: bool);
    fn xpc_dictionary_set_string(dict: Xpc, key: *const c_char, value: *const c_char);
    fn xpc_dictionary_set_value(dict: Xpc, key: *const c_char, value: Xpc);
    fn xpc_release(object: Xpc);
    fn xpc_get_type(object: Xpc) -> *const c_void;
    fn xpc_connection_set_event_handler(connection: Xpc, handler: *const block2::Block<dyn Fn(*mut AnyObject)>);
    fn xpc_connection_resume(connection: Xpc);
    fn xpc_connection_cancel(connection: Xpc);
    fn xpc_connection_send_message(connection: Xpc, message: Xpc);
    fn xpc_connection_send_message_with_reply(
        connection: Xpc,
        message: Xpc,
        queue: *const AnyObject,
        handler: *const block2::Block<dyn Fn(*mut AnyObject)>,
    );
    fn xpc_connection_send_barrier(connection: Xpc, barrier: *const block2::Block<dyn Fn()>);
    static _xpc_type_error: u8;
}

/// Whether `object` is an XPC error (a connection interrupted or invalidated).
fn is_error(object: *mut AnyObject) -> bool {
    // SAFETY: `object` is a live XPC object handed to a handler; `_xpc_type_error` is libxpc's
    // type constant, compared by address only.
    !object.is_null() && unsafe { xpc_get_type(object.cast()) == ptr::addr_of!(_xpc_type_error).cast() }
}

/// An XPC object this module made, released on drop.
struct Owned(NonNull<c_void>);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the object came from a create function (+1) and is released once.
        unsafe { xpc_release(self.0.as_ptr()) };
    }
}

fn key(name: &str) -> Result<CString> {
    CString::new(name).map_err(|_| Error::Invalid(format!("XPC key contains NUL: {name}")))
}

/// `wire` as an XPC object: a dictionary at the top (`dtuhidd` takes nothing else).
fn object(wire: &Wire) -> Result<Owned> {
    let Wire::Dict(entries) = wire else {
        return Err(Error::Invalid("a dtuhidd message is a dictionary".into()));
    };
    // SAFETY: an empty dictionary: null keys and values with a count of 0.
    let dict = NonNull::new(unsafe { xpc_dictionary_create(ptr::null(), ptr::null(), 0) })
        .map(Owned)
        .ok_or_else(|| Error::Service { op: "dtuhidd", message: "xpc_dictionary_create returned nothing".into() })?;
    let d = dict.0.as_ptr();
    for (name, value) in entries {
        let k = key(name)?;
        // Every call below: `d` is a live dictionary and `k` a NUL-terminated key that outlives
        // the call; libxpc copies keys and strings, and `set_value` retains the child it is given.
        match value {
            // SAFETY: see above.
            Wire::U64(v) => unsafe { xpc_dictionary_set_uint64(d, k.as_ptr(), *v) },
            // SAFETY: see above.
            Wire::F64(v) => unsafe { xpc_dictionary_set_double(d, k.as_ptr(), *v) },
            // SAFETY: see above.
            Wire::Bool(v) => unsafe { xpc_dictionary_set_bool(d, k.as_ptr(), *v) },
            Wire::Str(v) => {
                let v = key(v)?;
                // SAFETY: see above; `v` is NUL-terminated and outlives the call.
                unsafe { xpc_dictionary_set_string(d, k.as_ptr(), v.as_ptr()) }
            }
            Wire::Dict(_) => {
                let child = object(value)?;
                // SAFETY: see above; `child` is live until it drops after the call.
                unsafe { xpc_dictionary_set_value(d, k.as_ptr(), child.0.as_ptr()) }
            }
        }
    }
    Ok(dict)
}

/// A connection to the device's `dtuhidd` digitizer service that answered a barrier.
pub(crate) struct Connection {
    connection: NonNull<c_void>,
    /// Set by the event handler when the daemon went away or the connection was invalidated:
    /// whatever it held (a contact in progress) is gone, so the caller connects again.
    broken: Arc<AtomicBool>,
    /// Whether anything was sent, so a teardown waits for the daemon to read it.
    sent: bool,
}

impl Connection {
    /// Connects to `device`'s `dtuhidd` digitizer service and waits until the daemon answers a
    /// barrier ([`dtuhidd::LIVENESS_ATTEMPTS`] tries): a lookup and a connection succeed whether or
    /// not a daemon can run, and sends to one that can't vanish without an error.
    pub(crate) fn open(device: &AnyObject) -> Result<Self> {
        let symbols = Symbols::get()?;
        let mut last = String::new();
        for attempt in 1..=dtuhidd::LIVENESS_ATTEMPTS {
            let connection = Self::connect(device, &symbols)?;
            match connection.confirm() {
                Ok(()) => {
                    std::thread::sleep(dtuhidd::ACTIVATION_TAIL);
                    return Ok(connection);
                }
                Err(e) => last = e,
            }
            drop(connection);
            if attempt < dtuhidd::LIVENESS_ATTEMPTS {
                std::thread::sleep(dtuhidd::LIVENESS_BACKOFF);
            }
        }
        Err(Error::Service {
            op: "dtuhidd",
            message: format!("{} didn't answer after {} attempts: {last}", dtuhidd::DIGITIZER, dtuhidd::LIVENESS_ATTEMPTS),
        })
    }

    /// One connection, resumed, before any liveness check.
    fn connect(device: &AnyObject, symbols: &Symbols) -> Result<Self> {
        let port = lookup(device, dtuhidd::DIGITIZER)?;
        // SAFETY: libxpc's `(mach_port_t, uint64_t, uint64_t) -> xpc_endpoint_t` (+1); the endpoint
        // takes the lookup's send right.
        let endpoint = NonNull::new(unsafe { (symbols.endpoint_from_port)(port, 0, 0) })
            .map(Owned)
            .ok_or_else(|| Error::Service { op: "dtuhidd", message: "no endpoint for the service's port".into() })?;
        // SAFETY: a live endpoint; returns a new, unresumed connection (+1).
        let connection = NonNull::new(unsafe { (symbols.connection_from_endpoint)(endpoint.0.as_ptr()) })
            .ok_or_else(|| Error::Service { op: "dtuhidd", message: "no connection from the service's endpoint".into() })?;
        // SAFETY: a live, unresumed connection.
        unsafe { (symbols.enable_sim2host)(connection.as_ptr()) };
        let broken = Arc::new(AtomicBool::new(false));
        let flag = broken.clone();
        let handler = RcBlock::with_encoding::<_, _, _, ObjBlock>(move |event: *mut AnyObject| {
            if is_error(event) {
                flag.store(true, Ordering::Release);
            }
        });
        // SAFETY: the connection is live and not yet resumed, as setting a handler requires; libxpc
        // copies the block.
        unsafe { xpc_connection_set_event_handler(connection.as_ptr(), &*handler) };
        // SAFETY: a live connection with its event handler set.
        unsafe { xpc_connection_resume(connection.as_ptr()) };
        Ok(Self { connection, broken, sent: false })
    }

    /// Round-trips [`dtuhidd::barrier`] within [`dtuhidd::LIVENESS_TIMEOUT`].
    fn confirm(&self) -> std::result::Result<(), String> {
        let message = object(&dtuhidd::barrier()).map_err(|e| e.to_string())?;
        let (tx, rx) = mpsc::sync_channel(1);
        let handler = RcBlock::with_encoding::<_, _, _, ObjBlock>(move |reply: *mut AnyObject| {
            tx.try_send(!is_error(reply)).ok();
        });
        // SAFETY: a live, resumed connection and message; a null queue is the connection's target
        // queue; libxpc copies the block.
        unsafe { xpc_connection_send_message_with_reply(self.connection.as_ptr(), message.0.as_ptr(), ptr::null(), &*handler) };
        match rx.recv_timeout(dtuhidd::LIVENESS_TIMEOUT) {
            Ok(true) => Ok(()),
            Ok(false) => Err("the connection was refused or interrupted".into()),
            Err(_) => Err(format!("no reply within {:?}", dtuhidd::LIVENESS_TIMEOUT)),
        }
    }

    /// Whether the daemon dropped this connection since it answered.
    pub(crate) fn broken(&self) -> bool {
        self.broken.load(Ordering::Acquire)
    }

    /// Sends one message, and, with `sent`, calls it once libxpc has handed the message (and
    /// everything before it) to the daemon.
    pub(crate) fn send(&mut self, wire: &Wire, sent: Option<Box<dyn Fn()>>) -> Result<()> {
        if self.broken() {
            return Err(Error::Disconnected { op: "dtuhidd", message: "the daemon dropped the connection".into() });
        }
        let message = object(wire)?;
        // SAFETY: a live, resumed connection and message; libxpc retains what it sends.
        unsafe { xpc_connection_send_message(self.connection.as_ptr(), message.0.as_ptr()) };
        self.sent = true;
        if let Some(done) = sent {
            let barrier = RcBlock::with_encoding::<_, _, _, VoidBlock>(done);
            // SAFETY: a live connection; libxpc copies the block and calls it once.
            unsafe { xpc_connection_send_barrier(self.connection.as_ptr(), &*barrier) };
        }
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if self.sent && !self.broken() {
            std::thread::sleep(dtuhidd::DRAIN);
        }
        // SAFETY: the connection came from a create function (+1): cancelled, then released once.
        unsafe {
            xpc_connection_cancel(self.connection.as_ptr());
            xpc_release(self.connection.as_ptr());
        }
    }
}

/// libxpc's private functions for host-to-simulator connections.
#[derive(Clone, Copy)]
struct Symbols {
    endpoint_from_port: EndpointFromPortFn,
    connection_from_endpoint: ConnectionFromEndpointFn,
    enable_sim2host: EnableSim2HostFn,
}

impl Symbols {
    fn get() -> Result<Self> {
        let endpoint = rt::default_symbol(c"xpc_endpoint_create_mach_port_4sim")?;
        let connection = rt::default_symbol(c"xpc_connection_create_from_endpoint")?;
        let sim2host = rt::default_symbol(c"xpc_connection_enable_sim2host_4sim")?;
        // SAFETY: libxpc's functions with these C signatures (as idb calls them).
        unsafe {
            Ok(Self {
                endpoint_from_port: std::mem::transmute::<*mut c_void, EndpointFromPortFn>(endpoint.as_ptr()),
                connection_from_endpoint: std::mem::transmute::<*mut c_void, ConnectionFromEndpointFn>(connection.as_ptr()),
                enable_sim2host: std::mem::transmute::<*mut c_void, EnableSim2HostFn>(sim2host.as_ptr()),
            })
        }
    }
}

/// The send right to `service` in `device`'s bootstrap namespace.
fn lookup(device: &AnyObject, service: &str) -> Result<u32> {
    rt::require(device, objc2::sel!(lookup:error:))?;
    let name = rt::nsstring(service);
    let mut error: *mut NSError = ptr::null_mut();
    // SAFETY: the device responds to `lookup:error:` (checked), which takes (NSString *, NSError **)
    // and returns a mach_port_t.
    let port: u32 = unsafe { msg_send![device, lookup: &*name, error: &mut error] };
    if port == 0 {
        return Err(if error.is_null() {
            Error::Service { op: "dtuhidd", message: format!("the device has no {service}") }
        } else {
            rt::raw_error("look up dtuhidd", error)
        });
    }
    Ok(port)
}
