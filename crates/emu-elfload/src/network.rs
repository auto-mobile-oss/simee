//! What the phone has of a network, for the libraries' sockets and names: none until `Natives.network` says the run has
//! one, and then this host's, for an app that may use it.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use std::ffi::{CString, c_int};
use std::io::Write;
use std::os::fd::{IntoRawFd, OwnedFd};

use crate::jni::{Env, Object};
use crate::{names, phone_files};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Network {
    /// Flight mode: nothing is reachable.
    None,
    /// On Wi-Fi.
    Online,
    /// On Wi-Fi, for an app without `android.permission.INTERNET`, which gets no internet socket.
    Refused,
}

static STATE: AtomicU8 = AtomicU8::new(0);

pub fn set(to: Network) {
    STATE.store(to as u8, Ordering::Relaxed);
}

/// The run's network is gone for now (`network offline`, #6177).
static FLIGHT: AtomicBool = AtomicBool::new(false);

pub fn get() -> Network {
    match STATE.load(Ordering::Relaxed) {
        1 if FLIGHT.load(Ordering::Relaxed) => Network::None,
        1 => Network::Online,
        2 => Network::Refused,
        _ => Network::None,
    }
}

/// `Natives.network(certificates, internet)`: the run has a network, the phone's certificates are in that folder, and
/// `internet` says whether the app may use it. A confined app's sockets stay refused whatever is said here.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_network(e: Env, _class: Object, certificates: Object, internet: u8) {
    if let Some(folder) = e.text(certificates) {
        phone_files::set_certificates(folder);
    }
    set(if internet != 0 { Network::Online } else { Network::Refused });
}

/// `Natives.flightMode(on)`: the run's network is gone, or back. An app without the permission stays refused.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_flightMode(_e: Env, _class: Object, on: u8) {
    FLIGHT.store(on != 0, Ordering::Relaxed);
}

/// `Natives.dns(config)`: the run's own names and servers, as the lines `names::parse` reads.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_dns(e: Env, _class: Object, config: Object) {
    if let Some(text) = e.text(config) {
        names::set(names::parse(&text.to_string_lossy()));
    }
}

/// `Natives.dnsAddresses(name)`: the name's addresses by the run's `dns`, with a space between; empty for none, and
/// null when the host is to be asked.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_dnsAddresses(e: Env, _class: Object, name: Object) -> Object {
    let Some(name) = e.text(name) else { return std::ptr::null_mut() };
    let Some(found) = names::lookup(&name.to_string_lossy()) else { return std::ptr::null_mut() };
    let text = found.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ");
    CString::new(text).map(|t| e.string(&t)).unwrap_or(std::ptr::null_mut())
}

/// `Natives.dnsAsk(name, kind)`: a file that will have the DNS message that answers, and then its end; -1 for none.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_dnsAsk(e: Env, _class: Object, name: Object, kind: c_int) -> c_int {
    let (Some(name), Ok(kind), Ok((from, mut to))) = (e.text(name), u16::try_from(kind), std::io::pipe()) else { return -1 };
    // Looked up beside the caller, which waits for the file.
    std::thread::spawn(move || {
        let _ = to.write_all(&names::answer(&name.to_string_lossy(), kind));
    });
    OwnedFd::from(from).into_raw_fd()
}
