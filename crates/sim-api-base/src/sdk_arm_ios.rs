//! Arming the SDK channel for one app on one iOS simulator (#3432, docs/design/sdk-channel.md
//! "Arming and discovery"): a fresh token from [`SdkHost::arm`], a loopback listener on an
//! ephemeral port (the simulator shares the host's network, so no reverse is needed) and
//! `Library/Application Support/simee/sdk-channel.json` written into the app's data container.
//!
//! It takes the container's path, so nothing here is macOS-only: the caller in `ios.rs` resolves
//! the path with whichever container lookup it has (`simctl get_app_container <udid> <bundle>
//! data`, or CoreSimulator) and tests pass a temporary directory. It is not an API method;
//! `sdk_events`, `sdk_request` and `launch` call it. Apps on one simulator share the listener and
//! each get a token of their own; the listener goes with the last app.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::thread::JoinHandle;

use sim_core::hostfs::OpenOptionsExt;
use sim_core::sdk_channel::{ChannelFile, Endpoint};

use crate::sdk_host::SdkHost;

/// The channel file's place under an app's data container.
const FILE: &str = "Library/Application Support/simee/sdk-channel.json";

/// The loopback listener of one simulator's host, and the apps armed through it.
struct Bridge {
    host: SdkHost,
    port: u16,
    apps: HashSet<String>,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
}

impl Bridge {
    /// Opens the listener for `udid`'s host: the installed one, or a new one installed now. The
    /// caller holds the bridges' lock, so two first arms can't each make a host.
    fn open(udid: &str) -> Result<Self, String> {
        let host = SdkHost::of(udid).unwrap_or_else(|| {
            let host = SdkHost::new(udid);
            host.install(udid);
            host
        });
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| format!("the SDK channel's listener: {e}"))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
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
        Ok(Self { host, port, apps: HashSet::new(), stop, accept: Some(accept) })
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // `accept` blocks: one connection wakes it to see the flag.
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port));
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

/// The bridges of this process, by simulator UDID.
static BRIDGES: LazyLock<Mutex<HashMap<String, Bridge>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn bridges() -> MutexGuard<'static, HashMap<String, Bridge>> {
    BRIDGES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Writes `text` to `path` mode 0600: to a temporary file beside it, then renamed over it.
fn write_private(path: &Path, text: &str) -> Result<(), String> {
    let dir = path.parent().ok_or_else(|| format!("{} has no directory", path.display()))?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp: PathBuf = dir.join(".sdk-channel.json.tmp");
    let _ = std::fs::remove_file(&tmp);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .and_then(|()| std::fs::rename(&tmp, path));
    written.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// Arms `bundle_id` on the simulator `udid`, whose app data container is `container`: the app can
/// read the returned file, which is also what was written. Arming again replaces the token; the
/// listener stays. A failed write changes nothing.
pub fn arm(udid: &str, bundle_id: &str, container: &Path) -> Result<ChannelFile, String> {
    if bundle_id.is_empty() {
        return Err("a bundle id is needed to arm the SDK channel".into());
    }
    if !container.is_dir() {
        return Err(format!("{} isn't a directory: the app has no data container", container.display()));
    }
    let mut all = bridges();
    let was_open = all.contains_key(udid);
    if !was_open {
        all.insert(udid.to_owned(), Bridge::open(udid)?);
    }
    let bridge = all.get_mut(udid).ok_or("the SDK channel's listener is gone")?;
    let host = bridge.host.clone();
    let token = host.arm(bundle_id).map_err(|e| e.to_string())?;
    let file = ChannelFile::new(udid, &token, vec![Endpoint { host: "127.0.0.1".to_owned(), port: bridge.port }]);
    if let Err(e) = write_private(&container.join(FILE), &file.encode()) {
        // Take back what this call made; a bridge with no app left goes with it.
        if !bridge.apps.contains(bundle_id) {
            host.disarm(bundle_id);
        }
        if bridge.apps.is_empty() {
            all.remove(udid);
        }
        return Err(e);
    }
    bridge.apps.insert(bundle_id.to_owned());
    Ok(file)
}

/// Disarms `bundle_id` on `udid`: its channel file goes and its token stops working. Disarming
/// twice is not an error.
pub fn disarm(udid: &str, bundle_id: &str, container: &Path) -> Result<(), String> {
    let path = container.join(FILE);
    let removed = match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
        _ => Ok(()),
    };
    let mut all = bridges();
    if let Some(bridge) = all.get_mut(udid) {
        bridge.host.disarm(bundle_id);
        bridge.apps.remove(bundle_id);
        if bridge.apps.is_empty() {
            all.remove(udid);
        }
    }
    removed
}

#[cfg(all(test, unix))]
mod tests;
