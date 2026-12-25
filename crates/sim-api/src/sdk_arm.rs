//! Arming the SDK channel for one app on one Android device (#3430, docs/design/sdk-channel.md
//! "Arming and discovery"): a fresh token from [`SdkHost::arm`], an `adb reverse` from a free
//! device port to the device's loopback listener, and `files/simee/sdk-channel.json` written into
//! the app's data with `run-as` (or as root) through the same helpers the app-file methods use.
//!
//! It is the function `sdk_events`, `sdk_request` and `launch` call, not an API method. emu's
//! first endpoint is `10.0.2.2:41000` (its NAT sends that to `<avd>/simee/sdk.sock`); every device's
//! stock endpoint is `127.0.0.1:<device port>`, a port in 41001-41999 that simee holds no reverse
//! on. The reverses simee made are tracked here and through `port_reverse`'s record, never read
//! back from `adb reverse --list`. Apps on one device share the listener and each get a token and
//! a device port of their own.

use std::collections::HashMap;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::thread::JoinHandle;

use serde_json::json;
use sim_android::files::{Allow, locate};
use sim_android::{Android, Device};
use sim_core::sdk_channel::{ChannelFile, Endpoint};

use crate::sdk_host::{Listener, SdkHost};

/// The device ports simee picks from for the stock endpoint.
const DEVICE_PORTS: RangeInclusive<u16> = 41001..=41999;

/// emu's native endpoint: the guest-side address its NAT redirects to simee's own socket.
const EMU_HOST: &str = "10.0.2.2";
const EMU_PORT: u16 = 41000;

/// The loopback listener of one device's host, and the device ports reversed to it.
struct Bridge {
    /// The device's host, which this bridge's listener serves and every arm goes through.
    host: SdkHost,
    host_port: u16,
    /// App to the device port made for it.
    ports: HashMap<String, u16>,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
    /// emu's native endpoint, `<avd>/simee/sdk.sock`, on a device simee's emu runs; dropped with
    /// the bridge, which removes the socket file.
    _native: Option<Listener>,
}

/// Listens on emu's SDK socket `path`. A file left by a crashed simee is replaced; a socket a
/// live process serves is an error that names it.
fn listen_native(host: &SdkHost, path: &Path) -> Result<Listener, String> {
    if path.exists() {
        if sim_core::net::UnixStream::connect(path).is_ok() {
            return Err(format!("{} is served by another process", path.display()));
        }
        std::fs::remove_file(path).map_err(|e| format!("removing the stale {}: {e}", path.display()))?;
    }
    host.listen_unix(path).map_err(|e| format!("listening on {}: {e}", path.display()))
}

/// The socket emu's NAT sends its endpoint to, when there is one to listen on: simee's emu, an AVD
/// directory, and a host with Unix sockets (`sockets`; Windows has none, #3855). Otherwise the
/// device arms through the stock reverse alone.
fn native_socket(emu: bool, sockets: bool, avd_dir: Option<&Path>) -> Option<std::path::PathBuf> {
    (emu && sockets).then_some(avd_dir).flatten().map(emu_avd::sdk_socket)
}

impl Bridge {
    /// Whether emu's native endpoint is served, so the channel file may name `10.0.2.2:41000`.
    fn has_native(&self) -> bool {
        self._native.is_some()
    }

    /// Opens the listener for `device`'s host: the installed one, or a new one installed now. The
    /// caller holds the bridges' lock, so two first arms can't each make a host. `native` is the
    /// socket emu's NAT sends its endpoint to, on a device simee's emu runs.
    fn open(device: &str, native: Option<&Path>) -> Result<Self, String> {
        let host = SdkHost::of(device).unwrap_or_else(|| {
            let host = SdkHost::new(device);
            host.install(device);
            host
        });
        let native = native.map(|path| listen_native(&host, path)).transpose()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| format!("the SDK channel's listener: {e}"))?;
        let host_port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let (served, flag) = (host.clone(), stop.clone());
        let accept = std::thread::Builder::new()
            .name("sdk-accept".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if flag.load(Ordering::SeqCst) {
                        break;
                    }
                    if let Ok(stream) = stream {
                        // A failed spawn drops this one connection; the SDK reconnects.
                        let _ = served.serve(stream);
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { host, host_port, ports: HashMap::new(), stop, accept: Some(accept), _native: native })
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // `accept` blocks: one connection wakes it to see the flag.
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.host_port));
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

/// The bridges of this process, by device serial.
static BRIDGES: LazyLock<Mutex<HashMap<String, Bridge>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn bridges() -> MutexGuard<'static, HashMap<String, Bridge>> {
    BRIDGES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where the channel file is, as the app-file methods name it.
fn file_path(bundle_id: &str) -> Result<String, String> {
    let plain = !bundle_id.is_empty() && bundle_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.');
    if !plain || bundle_id.starts_with('.') {
        return Err(format!("`{bundle_id}` isn't an Android package name"));
    }
    Ok(format!("data/data/{bundle_id}/files/simee/sdk-channel.json"))
}

/// The lowest port of [`DEVICE_PORTS`] not in `taken`.
fn free_port(taken: &[u16]) -> Option<u16> {
    DEVICE_PORTS.into_iter().find(|p| !taken.contains(p))
}

fn reverse(android: &Android, d: &Device, p: serde_json::Value) -> Result<(), String> {
    crate::android_net::call(android, d, "port_reverse", &p).map(|_| ())
}

/// Arms `bundle_id` on the running device `d`: the app can read the returned file, which is also
/// what was written to its data. Arming again keeps the app's device port and replaces its token.
/// An app that is not debuggable, on a device with no root, is refused with the reason before
/// anything is changed.
pub fn arm(android: &Android, d: &Device, bundle_id: &str, allow: Allow) -> Result<ChannelFile, String> {
    let path = file_path(bundle_id)?;
    let running = d.running.as_ref().ok_or_else(|| format!("{} isn't running", d.info.name))?;
    let (device, emu) = (running.serial(), running.simee);
    let adb = d.adb(android)?;
    adb.access(&locate(&path)?, allow)?;

    let mut all = bridges();
    if !all.contains_key(&device) {
        let avd_dir = d.avd.as_ref().map(|a| a.dir.clone()).or_else(|| running.avd_dir.clone());
        let socket = native_socket(emu, sim_core::net::AVAILABLE, avd_dir.as_deref());
        all.insert(device.clone(), Bridge::open(&device, socket.as_deref())?);
    }
    let bridge = all.get_mut(&device).ok_or("the SDK channel's listener is gone")?;
    let native = bridge.has_native();
    let host = bridge.host.clone();
    // The methods name an emulator by its AVD, whatever port it runs on.
    host.install(&d.info.udid);
    let (device_port, new_port) = match bridge.ports.get(bundle_id) {
        Some(port) => (*port, false),
        None => {
            let mut taken: Vec<u16> = crate::android_net::read_reverses(d)?.iter().map(|r| r.device_port).collect();
            taken.extend(bridge.ports.values());
            let port = free_port(&taken).ok_or("every device port from 41001 to 41999 already has a reverse")?;
            (port, true)
        }
    };
    reverse(android, d, json!({"action": "add", "device_port": device_port, "host_port": bridge.host_port}))?;
    let token = host.arm(bundle_id).map_err(|e| e.to_string())?;
    let mut endpoints = Vec::new();
    if native {
        endpoints.push(Endpoint { host: EMU_HOST.to_owned(), port: EMU_PORT });
    }
    endpoints.push(Endpoint { host: "127.0.0.1".to_owned(), port: device_port });
    let file = ChannelFile::new(&device, &token, endpoints);
    if let Err(e) = adb.write_file(&path, file.encode().as_bytes(), allow) {
        // Take back what this call made; a bridge with no app left goes with it.
        host.disarm(bundle_id);
        if new_port {
            let _ = reverse(android, d, json!({"action": "remove", "device_port": device_port}));
        }
        if bridge.ports.is_empty() {
            all.remove(&device);
        }
        return Err(e);
    }
    bridge.ports.insert(bundle_id.to_owned(), device_port);
    Ok(file)
}

/// Disarms `bundle_id` on `d`: its channel file and the reverse simee made for it go, and its
/// token stops working. Disarming twice is not an error.
pub fn disarm(android: &Android, d: &Device, bundle_id: &str, allow: Allow) -> Result<(), String> {
    let path = file_path(bundle_id)?;
    let running = d.running.as_ref().ok_or_else(|| format!("{} isn't running", d.info.name))?;
    let device = running.serial();
    let mut all = bridges();
    let port = all.get(&device).and_then(|b| b.ports.get(bundle_id).copied());
    // An app whose data was cleared has no file to remove.
    let removed = match d.adb(android)?.remove(&path, allow) {
        Err(e) if e.contains("No such file") => Ok(()),
        other => other,
    };
    if let Some(port) = port {
        reverse(android, d, json!({"action": "remove", "device_port": port}))?;
    }
    if let Some(bridge) = all.get_mut(&device) {
        bridge.host.disarm(bundle_id);
        bridge.ports.remove(bundle_id);
        if bridge.ports.is_empty() {
            all.remove(&device);
        }
    }
    removed
}

#[cfg(all(test, unix))]
mod tests;

#[cfg(test)]
mod native_tests {
    use super::*;

    #[test]
    fn native_socket_needs_emu_unix_sockets_and_an_avd_dir() {
        let dir = Path::new("/avd/phone.avd");
        assert_eq!(native_socket(true, true, Some(dir)), Some(emu_avd::sdk_socket(dir)));
        // A host without Unix sockets (Windows) arms through the stock reverse alone.
        assert_eq!(native_socket(true, false, Some(dir)), None);
        assert_eq!(native_socket(false, true, Some(dir)), None);
        assert_eq!(native_socket(true, true, None), None);
    }
}
