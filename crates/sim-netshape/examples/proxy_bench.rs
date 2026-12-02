//! What the shaping proxy adds with no limits set: a loopback origin, measured direct and through
//! `Proxy` with the default (unshaped) profile, in one process. Prints one JSON line with, for
//! each path:
//!
//! - `connect`: a new connection to the first byte of an echo (direct: TCP connect, a byte out and
//!   back; proxied: TCP connect to the proxy, `CONNECT`, its `200`, then the same echo), p50 and
//!   p95 in ms.
//! - `request`: a small HTTP request on a new connection, read to the end (proxied: in absolute
//!   form, as a plain HTTP client sends it), p50 and p95 in ms, and requests per second with
//!   `--parallel` clients at once.
//! - `rtt`: one 64-byte exchange on an open connection (proxied: inside a `CONNECT` tunnel), p50
//!   and p95 in µs: the relay's per-chunk cost.
//! - `throughput`: `--mb` MiB downloaded on one connection (proxied: through a tunnel), MB/s, and
//!   the process's CPU per MB (the client and origin are in it too, so the difference between the
//!   paths is the proxy's).
//!
//! ```text
//! cargo run --release -p simee-netshape --example proxy_bench -- \
//!   [--connects 500] [--requests 2000] [--parallel 8] [--rtts 5000] [--mb 512]
//! ```
//! scripts/bench/proxy.sh runs it in rounds behind the quiet-host gate.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use simee_netshape::Profile;
use simee_netshape::proxy::Proxy;

struct Args {
    connects: usize,
    requests: usize,
    parallel: usize,
    rtts: usize,
    mb: usize,
}

fn args() -> Result<Args, String> {
    let mut a = Args { connects: 500, requests: 2000, parallel: 8, rtts: 5000, mb: 512 };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let value = it.next().ok_or_else(|| format!("{flag} needs a value"))?;
        let n: usize = value.parse().map_err(|_| format!("{flag} {value}: not a number"))?;
        match flag.as_str() {
            "--connects" => a.connects = n,
            "--requests" => a.requests = n,
            "--parallel" => a.parallel = n.max(1),
            "--rtts" => a.rtts = n,
            "--mb" => a.mb = n,
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    Ok(a)
}

/// The origin: an echo port (connect and round trips) and an HTTP port that answers
/// `GET /<bytes>` with that many bytes and closes.
struct Origin {
    echo: u16,
    http: u16,
}

fn serve(listener: TcpListener, conn: fn(TcpStream)) {
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            std::thread::spawn(move || conn(s));
        }
    });
}

fn echo(mut s: TcpStream) {
    let _ = s.set_nodelay(true);
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                if s.write_all(&buf[..n]).is_err() {
                    return;
                }
            }
        }
    }
}

fn http(mut s: TcpStream) {
    let _ = s.set_nodelay(true);
    let mut head = Vec::new();
    let mut buf = [0u8; 2048];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        match s.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => head.extend_from_slice(&buf[..n]),
        }
    }
    let line = String::from_utf8_lossy(&head);
    let size: usize = line.split_whitespace().nth(1).and_then(|p| p.trim_start_matches('/').parse().ok()).unwrap_or(0);
    let reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n");
    if s.write_all(reply.as_bytes()).is_err() {
        return;
    }
    let chunk = vec![0x5au8; 256 * 1024];
    let mut left = size;
    while left > 0 {
        let n = left.min(chunk.len());
        if s.write_all(&chunk[..n]).is_err() {
            return;
        }
        left -= n;
    }
    let _ = s.shutdown(Shutdown::Write);
    // Drain until the peer closes, so the close is never a reset.
    let _ = s.read(&mut buf);
}

impl Origin {
    fn start() -> io::Result<Self> {
        let e = TcpListener::bind("127.0.0.1:0")?;
        let h = TcpListener::bind("127.0.0.1:0")?;
        let origin = Origin { echo: e.local_addr()?.port(), http: h.local_addr()?.port() };
        serve(e, echo);
        serve(h, http);
        Ok(origin)
    }
}

/// How a client reaches the origin.
#[derive(Clone, Copy)]
enum Path {
    Direct,
    Proxied(u16),
}

impl Path {
    /// A connection to the origin's `port`: direct, or a `CONNECT` tunnel through the proxy.
    fn open(self, port: u16) -> io::Result<TcpStream> {
        match self {
            Path::Direct => {
                let s = TcpStream::connect(("127.0.0.1", port))?;
                s.set_nodelay(true)?;
                Ok(s)
            }
            Path::Proxied(proxy) => {
                let mut s = TcpStream::connect(("127.0.0.1", proxy))?;
                s.set_nodelay(true)?;
                s.write_all(format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes())?;
                let mut head = Vec::new();
                let mut b = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    s.read_exact(&mut b)?;
                    head.push(b[0]);
                }
                if !head.starts_with(b"HTTP/1.1 200") {
                    return Err(io::Error::other(String::from_utf8_lossy(&head).into_owned()));
                }
                Ok(s)
            }
        }
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

fn summary(mut v: Vec<f64>) -> (f64, f64) {
    v.sort_by(f64::total_cmp);
    (percentile(&v, 0.5), percentile(&v, 0.95))
}

fn connect(path: Path, origin: &Origin, n: usize) -> io::Result<Vec<f64>> {
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let t = Instant::now();
        let mut s = path.open(origin.echo)?;
        s.write_all(b"x")?;
        let mut b = [0u8; 1];
        s.read_exact(&mut b)?;
        out.push(t.elapsed().as_secs_f64() * 1e3);
    }
    Ok(out)
}

/// One small request on a new connection, read to the end; ms.
fn request(path: Path, origin: &Origin) -> io::Result<f64> {
    let t = Instant::now();
    let (mut s, target) = match path {
        Path::Direct => (TcpStream::connect(("127.0.0.1", origin.http))?, "/512".to_owned()),
        Path::Proxied(p) => (TcpStream::connect(("127.0.0.1", p))?, format!("http://127.0.0.1:{}/512", origin.http)),
    };
    s.set_nodelay(true)?;
    s.write_all(format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n", origin.http).as_bytes())?;
    let mut body = Vec::with_capacity(1024);
    s.read_to_end(&mut body)?;
    if !body.starts_with(b"HTTP/1.1 200") || !body.ends_with(&[0x5a; 16]) {
        return Err(io::Error::other("short or bad response"));
    }
    Ok(t.elapsed().as_secs_f64() * 1e3)
}

/// `n` requests one after another (latencies), then `n` across `parallel` clients (requests per
/// second).
fn requests(path: Path, origin: &Arc<Origin>, n: usize, parallel: usize) -> io::Result<(Vec<f64>, f64)> {
    let mut lat = Vec::with_capacity(n);
    for _ in 0..n {
        lat.push(request(path, origin)?);
    }
    let next = Arc::new(AtomicUsize::new(0));
    let t = Instant::now();
    let workers: Vec<_> = (0..parallel)
        .map(|_| {
            let (next, origin) = (next.clone(), origin.clone());
            std::thread::spawn(move || -> io::Result<()> {
                while next.fetch_add(1, Ordering::Relaxed) < n {
                    request(path, &origin)?;
                }
                Ok(())
            })
        })
        .collect();
    for w in workers {
        w.join().map_err(|_| io::Error::other("a client panicked"))??;
    }
    Ok((lat, n as f64 / t.elapsed().as_secs_f64()))
}

/// 64-byte exchanges on one open connection; µs each.
fn rtt(path: Path, origin: &Origin, n: usize) -> io::Result<Vec<f64>> {
    let mut s = path.open(origin.echo)?;
    let msg = [0x42u8; 64];
    let mut back = [0u8; 64];
    for _ in 0..n.min(200) {
        s.write_all(&msg)?;
        s.read_exact(&mut back)?;
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let t = Instant::now();
        s.write_all(&msg)?;
        s.read_exact(&mut back)?;
        out.push(t.elapsed().as_secs_f64() * 1e6);
    }
    Ok(out)
}

/// CPU seconds this process has used (every thread, those gone too), or `None` where it can't be
/// read.
fn cpu_s() -> Option<f64> {
    if let Ok(stat) = std::fs::read_to_string("/proc/self/stat") {
        let fields: Vec<&str> = stat.rsplit_once(") ")?.1.split_whitespace().collect();
        let ticks: f64 = fields.get(11)?.parse::<f64>().ok()? + fields.get(12)?.parse::<f64>().ok()?;
        return Some(ticks / clock_ticks());
    }
    // macOS and the other unixes: ps's cumulative time ([[dd-]hh:]mm:ss.cc).
    let out = std::process::Command::new("ps").args(["-o", "time=", "-p", &std::process::id().to_string()]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (days, rest) = text.trim().split_once('-').map_or((0.0, text.trim()), |(d, r)| (d.parse().unwrap_or(0.0), r));
    let secs = rest.split(':').try_fold(0.0, |acc, part| part.parse::<f64>().ok().map(|v| acc * 60.0 + v))?;
    Some(days * 86_400.0 + secs)
}

fn clock_ticks() -> f64 {
    std::process::Command::new("getconf")
        .arg("CLK_TCK")
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
        .unwrap_or(100.0)
}

/// `mb` MiB down one connection: (MB/s, CPU ms per MB).
fn throughput(path: Path, origin: &Origin, mb: usize) -> io::Result<(f64, Option<f64>)> {
    let size = mb << 20;
    let mut s = path.open(origin.http)?;
    let cpu0 = cpu_s();
    let t = Instant::now();
    s.write_all(format!("GET /{size} HTTP/1.1\r\nHost: origin\r\n\r\n").as_bytes())?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut got = 0usize;
    loop {
        match s.read(&mut buf)? {
            0 => break,
            n => got += n,
        }
    }
    let secs = t.elapsed().as_secs_f64();
    let cpu = cpu0.zip(cpu_s()).map(|(a, b)| (b - a) * 1e3 / mb as f64);
    if got < size {
        return Err(io::Error::other(format!("read {got} of {size} bytes")));
    }
    Ok((mb as f64 / secs, cpu))
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn measure(path: Path, origin: &Arc<Origin>, a: &Args) -> io::Result<serde_json::Value> {
    let (connect_p50, connect_p95) = summary(connect(path, origin, a.connects)?);
    let (lat, rps) = requests(path, origin, a.requests, a.parallel)?;
    let (request_p50, request_p95) = summary(lat);
    let (rtt_p50, rtt_p95) = summary(rtt(path, origin, a.rtts)?);
    let (mb_s, cpu_ms_per_mb) = throughput(path, origin, a.mb)?;
    Ok(serde_json::json!({
        "connect_ms_p50": round3(connect_p50),
        "connect_ms_p95": round3(connect_p95),
        "request_ms_p50": round3(request_p50),
        "request_ms_p95": round3(request_p95),
        "requests_per_s": round2(rps),
        "rtt_us_p50": round2(rtt_p50),
        "rtt_us_p95": round2(rtt_p95),
        "mb_s": round2(mb_s),
        "cpu_ms_per_mb": cpu_ms_per_mb.map(round2),
    }))
}

fn run() -> Result<(), String> {
    let a = args()?;
    let origin = Arc::new(Origin::start().map_err(|e| format!("origin: {e}"))?);
    let dir = std::env::temp_dir().join(format!("simee-proxy-bench-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let conf = dir.join("profile.conf");
    std::fs::write(&conf, Profile::default().to_conf()).map_err(|e| format!("{}: {e}", conf.display()))?;
    let result = (|| {
        let proxy = Proxy::start(conf.clone()).map_err(|e| format!("proxy: {e}"))?;
        let direct = measure(Path::Direct, &origin, &a).map_err(|e| format!("direct: {e}"))?;
        let proxied = measure(Path::Proxied(proxy.port), &origin, &a).map_err(|e| format!("proxied: {e}"))?;
        // Let the proxy's last flows log before counting them.
        std::thread::sleep(Duration::from_millis(100));
        let flows = proxy.flows().len();
        Ok::<_, String>(serde_json::json!({
            "direct": direct,
            "proxied": proxied,
            "flows_logged": flows,
            "args": {"connects": a.connects, "requests": a.requests, "parallel": a.parallel, "rtts": a.rtts, "mb": a.mb},
        }))
    })();
    std::fs::remove_dir_all(&dir).ok();
    println!("{}", result?);
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("proxy_bench: {e}");
        std::process::exit(1);
    }
}
