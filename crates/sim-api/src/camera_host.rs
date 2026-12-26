//! What `simee-api-camera` asks of this crate (#3423): the session it calls through ([`Ctx`]), the
//! process it runs in ([`Process`]) and the iOS backend's simulators ([`IosHost`]). The camera
//! methods sit below this crate, so each is a trait they take and this module fills in.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use sim_api_camera::{Ctx, IosHost, IosTarget, Peer, Process};

use crate::methods::Session;

/// This process, as the camera methods see it.
pub(crate) struct ApiProcess;

/// The one [`ApiProcess`]: the camera's feeds outlive a call, so they hold it for the process's life.
pub(crate) static PROCESS: ApiProcess = ApiProcess;

impl Process for ApiProcess {
    fn serving(&self) -> bool {
        crate::serving()
    }

    fn is_desktop(&self) -> bool {
        crate::forward::is_desktop()
    }

    fn serves_on(&self, socket: &Path) -> bool {
        crate::forward::serves_on(socket)
    }

    fn default_socket(&self) -> PathBuf {
        crate::default_socket()
    }

    fn desktop_socket(&self) -> PathBuf {
        crate::desktop_socket()
    }

    fn connect(&self, socket: &Path, peer: bool) -> Option<Box<dyn Peer>> {
        let client = if peer {
            crate::Client::handshake_peer(socket, crate::HANDSHAKE_TIMEOUT)
        } else {
            crate::Client::handshake(socket, crate::HANDSHAKE_TIMEOUT)
        }
        .ok()?;
        Some(Box::new(Server(client)))
    }

    fn surfaces(&self, udid: &str, data_dir: &Path) -> Option<Arc<dyn sim_camera::feed::SurfaceLink>> {
        #[cfg(unix)]
        return crate::ios::camera_surfaces(udid, data_dir);
        // No feeds without Unix sockets.
        #[cfg(not(unix))]
        return {
            let _ = (udid, data_dir);
            None
        };
    }
}

/// A connection to another simee server, after its handshake.
struct Server(crate::Client);

impl Peer for Server {
    #[cfg(unix)]
    fn call(mut self: Box<Self>, method: &str, params: &Value, timeout: Duration) -> Result<Value, String> {
        // A socket has read and write deadlines.
        crate::transport::set_timeouts(self.0.stream.get_ref(), Some(timeout)).map_err(|e| e.to_string())?;
        self.0.call(method, params)
    }

    /// A pipe has no deadline ([`crate::transport::set_timeouts`] does nothing there), so the call
    /// runs on a thread this one stops waiting for at `timeout`. That thread ends when the server
    /// answers or the pipe breaks, or with the process.
    #[cfg(not(unix))]
    fn call(self: Box<Self>, method: &str, params: &Value, timeout: Duration) -> Result<Value, String> {
        let (method, params) = (method.to_owned(), params.clone());
        let mut client = self.0;
        within(timeout, move || client.call(&method, &params))?
    }
}

/// Runs `f` on a thread of its own: its result, or an error when it isn't done within `timeout`
/// (the thread runs on to its end, unwaited) or the thread couldn't start.
#[cfg_attr(unix, allow(dead_code))]
fn within<T: Send + 'static>(timeout: Duration, f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("simee-forward".into())
        .spawn(move || drop(tx.send(f())))
        .map_err(|e| format!("starting the call's thread: {e}"))?;
    rx.recv_timeout(timeout).map_err(|e| match e {
        std::sync::mpsc::RecvTimeoutError::Timeout => "timed out".to_owned(),
        std::sync::mpsc::RecvTimeoutError::Disconnected => "the call's thread ended without an answer".to_owned(),
    })
}

/// The iOS backend's simulators.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct Backend<'a>(pub(crate) &'a mut crate::ios::Session);

#[cfg(target_os = "macos")]
impl IosHost for Backend<'_> {
    fn target(&mut self, query: &str) -> Result<IosTarget, String> {
        crate::ios::camera_device(self.0, query)
    }

    fn targets(&mut self) -> Result<Vec<IosTarget>, String> {
        crate::ios::camera_devices(self.0)
    }

    fn launchctl(&mut self, udid: &str, args: &[String], env: &[(String, String)]) -> Result<(String, String), String> {
        crate::ios::camera_launchctl(self.0, udid, args, env)
    }
}

#[cfg(not(target_os = "macos"))]
impl IosHost for Backend<'_> {
    fn target(&mut self, query: &str) -> Result<IosTarget, String> {
        Err(format!("no device matches `{query}` ({})", crate::ios::REASON))
    }

    fn targets(&mut self) -> Result<Vec<IosTarget>, String> {
        Ok(Vec::new())
    }

    fn launchctl(&mut self, _udid: &str, _args: &[String], _env: &[(String, String)]) -> Result<(String, String), String> {
        Err(crate::ios::REASON.into())
    }
}

impl Ctx for Session {
    fn process(&self) -> &'static dyn Process {
        &PROCESS
    }

    fn android(&mut self) -> &sim_android::Android {
        self.android.backend()
    }

    fn call_device_set(&self) -> Result<Option<String>, String> {
        self.ios.set()
    }

    fn environment_device_set(&self) -> Result<Option<String>, String> {
        crate::methods::environment_set(self)
    }

    fn camera(&mut self) -> &mut sim_api_camera::Session {
        &mut self.camera
    }

    fn camera_and_ios(&mut self) -> (&mut sim_api_camera::Session, Box<dyn IosHost + '_>) {
        (&mut self.camera, Box::new(Backend(&mut self.ios)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_on_its_own_thread_answers_or_stops_waiting_at_its_deadline() {
        // What bounds a forwarded call on Windows, whose pipes have no deadline.
        use std::time::Instant;
        assert_eq!(within(Duration::from_secs(5), || 7), Ok(7));
        let start = Instant::now();
        let e = within(Duration::from_millis(100), || std::thread::sleep(Duration::from_secs(5))).expect_err("no answer");
        assert_eq!(e, "timed out");
        assert!(start.elapsed() < Duration::from_secs(2), "it stops waiting at the deadline: {:?}", start.elapsed());
    }
}
