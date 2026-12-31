//! What the phone has of a network, for the libraries' sockets and names: none until `Natives.network` says the run has
//! one, and then this host's, for an app that may use it.

use std::net::IpAddr;
use std::sync::atomic::{AtomicU8, Ordering};

use std::ffi::{CString, c_char, c_int};
use std::io::Write;
use std::os::fd::{IntoRawFd, OwnedFd};

use crate::jni::{Env, Object};
use crate::{names, phone_files, sys};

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

pub fn get() -> Network {
    match STATE.load(Ordering::Relaxed) {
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

/// `Natives.dns(config)`: the run's own names and servers, as the lines `names::parse` reads.
#[cfg_attr(in_process, unsafe(no_mangle))]
#[allow(non_snake_case)]
pub extern "C" fn Java_simee_host_Natives_dns(e: Env, _class: Object, config: Object) {
    if let Some(text) = e.text(config) {
        names::set(names::parse(&text.to_string_lossy()), shaped);
    }
}

/// Asks the network shaper, when it is in this process (a run that shapes its network, #6177), about a lookup that the
/// run's `dns` answers, so it waits and fails as the host's own do: false when it fails. `found` are the addresses the
/// name has, which rules by name then match.
fn shaped(name: &str, found: &[IpAddr]) -> bool {
    let (Some(lookup), Some(learn), Ok(name)) =
        (sys::symbol(c"simee_netshape_lookup"), sys::symbol(c"simee_netshape_learn"), CString::new(name))
    else {
        return true;
    };
    // SAFETY: the two functions netshape_host.c exports by these names, with these signatures.
    let (lookup, learn) = unsafe {
        (
            std::mem::transmute::<usize, extern "C" fn(*const c_char) -> c_int>(lookup),
            std::mem::transmute::<usize, extern "C" fn(*const c_char, *const c_char)>(learn),
        )
    };
    if lookup(name.as_ptr()) != 0 {
        return false;
    }
    for address in found {
        if let Ok(address) = CString::new(address.to_string()) {
            learn(name.as_ptr(), address.as_ptr());
        }
    }
    true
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
