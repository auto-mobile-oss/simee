//! A MediaMTX child process on free loopback ports with the test config (`tests/mediamtx/
//! mediamtx.yml`), shared by `simee-rtc`'s MediaMTX tests and `simee-whep-tests` (which includes
//! this file by path: keep it free of anything but `std`).
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Print why a MediaMTX test is skipped, or fail it when `SIMEE_REQUIRE_MEDIAMTX` is set.
pub fn skip(reason: &str) {
    assert!(std::env::var_os("SIMEE_REQUIRE_MEDIAMTX").is_none(), "SIMEE_REQUIRE_MEDIAMTX is set, but: {reason}");
    eprintln!("SKIP: {reason}");
}

/// The MediaMTX test config; the harness starts the server on free ports through MTX_* overrides.
const MEDIAMTX_CONFIG: &str = include_str!("../../../../tests/mediamtx/mediamtx.yml");

/// A MediaMTX child process on free loopback ports with the test config. It is killed (by the PID
/// this struct recorded) and its temp dir removed on drop; when the test is panicking, the drop
/// prints the server's log first.
pub struct MediaMtx {
    pub webrtc_port: u16,
    pub api_port: u16,
    child: Child,
    dir: PathBuf,
}

static MEDIAMTX_RUNS: AtomicUsize = AtomicUsize::new(0);

impl MediaMtx {
    /// The binary to run: `$MEDIAMTX_BIN` (which must exist: a path that doesn't is a mistake,
    /// not a reason to skip), else `mediamtx` on PATH. Nothing is downloaded.
    pub fn find() -> Option<PathBuf> {
        if let Some(bin) = std::env::var_os("MEDIAMTX_BIN") {
            let bin = PathBuf::from(bin);
            assert!(bin.is_file(), "MEDIAMTX_BIN={} is not a file", bin.display());
            return Some(bin);
        }
        std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join("mediamtx")).find(|p| p.is_file())
    }

    /// `find`, or print why the test is skipped. With `SIMEE_REQUIRE_MEDIAMTX` set (CI sets it) a
    /// missing binary fails the test instead, so a broken download step can't go green.
    pub fn find_or_skip() -> Option<PathBuf> {
        let bin = Self::find();
        if bin.is_none() {
            skip("no MediaMTX (set MEDIAMTX_BIN or put mediamtx on PATH; see docs/streaming.md)");
        }
        bin
    }

    /// Start it and wait until its API answers and its WebRTC listener accepts; `Err` carries the
    /// log when it dies or stalls. The ports are picked free and released before MediaMTX binds
    /// them (nextest runs each test in its own process, so another test can take one in between):
    /// a start that dies on "address already in use" is tried again on new ports.
    pub fn start(bin: &Path) -> Result<MediaMtx, String> {
        let mut last = String::new();
        for _ in 0..3 {
            match Self::start_once(bin) {
                Err(e) if e.contains("address already in use") => last = e,
                other => return other,
            }
        }
        Err(last)
    }

    fn start_once(bin: &Path) -> Result<MediaMtx, String> {
        let dir =
            std::env::temp_dir().join(format!("simee-mediamtx-{}-{}", std::process::id(), MEDIAMTX_RUNS.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir_all(&dir).map_err(|e| format!("temp dir: {e}"))?;
        let config = dir.join("mediamtx.yml");
        std::fs::write(&config, MEDIAMTX_CONFIG).map_err(|e| format!("config: {e}"))?;
        let log = std::fs::File::create(dir.join("mediamtx.log")).map_err(|e| format!("log: {e}"))?;
        let log2 = log.try_clone().map_err(|e| format!("log: {e}"))?;
        let [webrtc_port, api_port, media_port] = free_ports();
        let child = Command::new(bin)
            .arg(&config)
            .env("MTX_WEBRTCADDRESS", format!("127.0.0.1:{webrtc_port}"))
            .env("MTX_APIADDRESS", format!("127.0.0.1:{api_port}"))
            .env("MTX_WEBRTCLOCALUDPADDRESS", format!("127.0.0.1:{media_port}"))
            .env("MTX_WEBRTCLOCALTCPADDRESS", format!("127.0.0.1:{media_port}"))
            .stdin(Stdio::null())
            .stdout(log)
            .stderr(log2)
            .spawn()
            .map_err(|e| format!("spawn {}: {e}", bin.display()))?;
        let mut mtx = MediaMtx { webrtc_port, api_port, child, dir };
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            if let Ok(Some(status)) = mtx.child.try_wait() {
                return Err(format!("mediamtx exited during startup ({status}):\n{}", mtx.log()));
            }
            // MediaMTX starts its WebRTC server before its API, but the tests publish to the
            // former: check both rather than lean on that order.
            if matches!(mtx.api_get("/v3/config/global/get"), Some((200, _))) && mtx.webrtc_listening() {
                return Ok(mtx);
            }
            if Instant::now() > end {
                return Err(format!("mediamtx API not ready after 15s:\n{}", mtx.log()));
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Whether the WebRTC (WHIP/WHEP) HTTP listener accepts connections.
    fn webrtc_listening(&self) -> bool {
        TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], self.webrtc_port)), Duration::from_secs(2)).is_ok()
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The WHIP endpoint for a stream name.
    pub fn whip_url(&self, name: &str) -> String {
        format!("http://127.0.0.1:{}/{name}/whip", self.webrtc_port)
    }

    /// The WHEP endpoint for a stream name.
    pub fn whep_url(&self, name: &str) -> String {
        format!("http://127.0.0.1:{}/{name}/whep", self.webrtc_port)
    }

    /// The server's log so far.
    pub fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("mediamtx.log")).unwrap_or_default()
    }

    /// GET on the control API: status and body, `None` when nothing answers.
    pub fn api_get(&self, path: &str) -> Option<(u16, String)> {
        let mut conn = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], self.api_port)), Duration::from_secs(2)).ok()?;
        conn.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
        conn.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").as_bytes()).ok()?;
        let mut raw = Vec::new();
        conn.read_to_end(&mut raw).ok()?;
        let raw = String::from_utf8_lossy(&raw).into_owned();
        let (head, body) = raw.split_once("\r\n\r\n")?;
        let status = head.split(' ').nth(1)?.parse().ok()?;
        Some((status, body.to_owned()))
    }

    /// The API's description of a path (`GET /v3/paths/get/<name>`, v1.19.2: `name`, `ready`,
    /// `source {type, id}`, `tracks`, `tracks2 [{codec, codecProps {width, height, profile,
    /// level}}]`, `inboundBytes`, ...), whitespace stripped so `"ready":true` matches, once the
    /// path exists and is ready (a publisher is connected and its tracks are known). An unknown
    /// path is a 404 with `{"status":"error","error":"path not found"}`.
    pub fn ready_path(&self, name: &str) -> Option<String> {
        let (status, body) = self.api_get(&format!("/v3/paths/get/{name}"))?;
        let body: String = body.split_whitespace().collect();
        (status == 200 && body.contains("\"ready\":true")).then_some(body)
    }

    /// Poll `ready_path` until `timeout`.
    pub fn wait_ready_path(&self, name: &str, timeout: Duration) -> Option<String> {
        let end = Instant::now() + timeout;
        while Instant::now() < end {
            if let Some(body) = self.ready_path(name) {
                return Some(body);
            }
            thread::sleep(Duration::from_millis(50));
        }
        None
    }
}

impl Drop for MediaMtx {
    fn drop(&mut self) {
        if thread::panicking() {
            eprintln!("--- mediamtx log ({}) ---\n{}\n--- end mediamtx log ---", self.dir.display(), self.log());
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Three ports nothing listens on right now (TCP, held until all three are chosen).
fn free_ports() -> [u16; 3] {
    let listeners: Vec<TcpListener> = (0..3).map(|_| TcpListener::bind("127.0.0.1:0").expect("bind")).collect();
    let port = |i: usize| listeners[i].local_addr().expect("addr").port();
    [port(0), port(1), port(2)]
}
