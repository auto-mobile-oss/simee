//! The metrics endpoint (#4281): a process-wide [`sim_core::metrics::Registry`] that every API
//! call feeds, and a loopback-only `GET /metrics` listener that serves it. Off until
//! [`start`] binds an address. Labels are the method and the error code, never a device or app.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde_json::Value;
use sim_core::metrics::{CALL_SECONDS, CONTENT_TYPE, Registry};

static ON: AtomicBool = AtomicBool::new(false);
static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(Registry::default()));

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether calls are being counted.
pub(crate) fn enabled() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Counts one finished call. A method name the table doesn't have is `unknown`, so a caller can't
/// grow the label set.
pub(crate) fn record_call(method: &str, took: Duration, result: &Result<Value, String>) {
    if !enabled() {
        return;
    }
    let code = match result {
        Ok(_) => "ok",
        Err(e) => sim_core::error_detail::classify(e).code,
    };
    let method = if code == "unknown_method" { "unknown" } else { method };
    let mut r = registry();
    r.inc("simee_calls", "API calls by method and result code (ok, or the error code).", &[("method", method), ("code", code)], 1.0);
    r.observe("simee_call_seconds", "API call time in seconds.", CALL_SECONDS, &[("method", method)], took.as_secs_f64());
}

/// The exposition now.
pub fn render() -> String {
    let mut r = registry().clone();
    r.set("simee_up", "1 while the process serves.", &[], 1.0);
    r.render()
}

/// Binds `addr` (loopback only) and serves `GET /metrics` on a background thread; turns call
/// counting on. Returns the bound address.
pub fn start(addr: &str) -> Result<SocketAddr, String> {
    if !sim_core::metrics::is_loopback(addr) {
        return Err(format!("`{addr}` is not a loopback HOST:PORT; the metrics endpoint binds 127.0.0.1, ::1 or localhost only"));
    }
    let bind = addr.to_socket_addrs().map_err(|e| format!("{addr}: {e}"))?.next().ok_or_else(|| format!("{addr}: no address"))?;
    let listener = TcpListener::bind(bind).map_err(|e| format!("metrics endpoint on {addr}: {e}"))?;
    let local = listener.local_addr().map_err(|e| e.to_string())?;
    ON.store(true, Ordering::Relaxed);
    std::thread::Builder::new()
        .name("simee-metrics".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                // One scrape at a time, each bounded: a stuck client never holds the endpoint.
                let _ = answer(stream);
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(local)
}

fn answer(mut s: TcpStream) -> std::io::Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    // The whole head, so closing never resets a connection with request bytes unread.
    let mut buf = [0u8; 8192];
    let mut n = 0;
    while n < buf.len() && !buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
        match s.read(&mut buf[n..])? {
            0 => break,
            m => n += m,
        }
    }
    let head = String::from_utf8_lossy(&buf[..n]);
    let mut first = head.lines().next().unwrap_or("").split(' ');
    let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
    let path = path.split('?').next().unwrap_or("");
    let (status, ctype, body) = match (method, path) {
        ("GET", "/metrics") => ("200 OK", CONTENT_TYPE, render()),
        ("GET", _) => ("404 Not Found", "text/plain", "only /metrics\n".to_string()),
        _ => ("405 Method Not Allowed", "text/plain", "GET only\n".to_string()),
    };
    write!(s, "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())?;
    s.flush()?;
    s.shutdown(std::net::Shutdown::Write)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(addr: SocketAddr, path: &str) -> String {
        let mut s = TcpStream::connect(addr).expect("connect");
        write!(s, "GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").expect("write");
        let mut out = String::new();
        s.read_to_string(&mut out).expect("read");
        out
    }

    #[test]
    fn calls_are_counted_and_served_on_loopback_only() {
        assert!(start("0.0.0.0:0").is_err());
        let addr = start("127.0.0.1:0").expect("bind");
        record_call("tap", Duration::from_millis(40), &Ok(Value::Null));
        record_call("tap", Duration::from_millis(40), &Err("no such device".into()));
        record_call("nonsense", Duration::from_millis(1), &Err("unknown method `nonsense`; call `help`".into()));
        let reply = get(addr, "/metrics");
        assert!(reply.starts_with("HTTP/1.1 200 OK"), "{reply}");
        assert!(reply.contains("application/openmetrics-text"), "{reply}");
        let body = reply.split("\r\n\r\n").nth(1).expect("body");
        assert!(body.ends_with("# EOF\n"));
        assert!(body.contains("simee_calls_total{code=\"ok\",method=\"tap\"} 1\n"), "{body}");
        assert!(body.contains("code=\"unknown_method\",method=\"unknown\"} 1\n"), "{body}");
        assert!(body.contains("simee_call_seconds_count{method=\"tap\"} 2\n"), "{body}");
        assert!(body.contains("simee_up 1\n"));
        assert!(get(addr, "/other").starts_with("HTTP/1.1 404"));
    }
}
