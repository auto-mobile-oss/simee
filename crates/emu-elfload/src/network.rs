//! What the phone has of a network, for the libraries' sockets and names: none until `Natives.network` says the run has
//! one, and then this host's, for an app that may use it.

use std::sync::atomic::{AtomicU8, Ordering};

use crate::jni::{Env, Object};
use crate::phone_files;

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
