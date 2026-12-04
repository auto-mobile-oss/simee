//! What HTTPS inspection adds per request (#712): a loopback TLS origin, reached three ways in one
//! process: `direct` (TLS end to end, no proxy), `tunnel` (through `Proxy` with inspection off: a
//! `CONNECT` tunnel, the client still talks TLS to the origin) and `inspected` (through `Proxy`
//! with an `Inspector`: the proxy ends the client's TLS with a leaf made by the simee CA and starts
//! its own to the origin). Prints one JSON line with, per path:
//!
//! - `cold`: `--connects` connections, each to a host name the proxy hasn't seen (a distinct SNI,
//!   `c<i>.bench.test`), so an inspecting proxy makes a leaf certificate first. A new connection
//!   (TCP, `CONNECT`, handshake) and a 1 KiB `GET` to the first response byte (`ttfb`) and to the
//!   whole response (`total`), p50 and p95 in ms.
//! - `warm`: the same, `--connects` times to one name the proxy has already made a leaf for.
//! - `open`: a 1 KiB `GET` on a connection that is already set up, `--requests` times (the
//!   per-request cost without a handshake), p50 and p95 in µs.
//! - `large`: `--mb` MiB in one response on a warm name: first byte and total in ms, MB/s, and the
//!   process's CPU ms per MB (the client and origin are in the process too, so what a path adds is
//!   its value minus `direct`'s).
//!
//! Client sessions aren't resumed, so every connection pays a full handshake on every path. The
//! origin has its own CA, which the client trusts directly (`direct`, `tunnel`) or the inspector
//! does (`inspected`, whose client trusts the simee CA).
//!
//! ```text
//! cargo run --release -p simee-netshape --features inspect --example proxy_bench_tls -- \
//!   [--connects 200] [--requests 2000] [--mb 64]
//! ```
//! scripts/bench/proxy-tls.sh runs it in rounds behind the quiet-host gate.

use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
use rustls::client::Resumption;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned};
use simee_netshape::Profile;
use simee_netshape::inspect::{Ca, Inspector};
use simee_netshape::proxy::Proxy;

/// The inspector's capture limit: the app's default order of magnitude, so a large body is cut
/// the way a real session's is.
const BODY_LIMIT: usize = 1 << 20;

struct Args {
    connects: usize,
    requests: usize,
    mb: usize,
}

fn args() -> Result<Args, String> {
    let mut a = Args { connects: 200, requests: 2000, mb: 64 };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let value = it.next().ok_or_else(|| format!("{flag} needs a value"))?;
        let n: usize = value.parse().map_err(|_| format!("{flag} {value}: not a number"))?;
        match flag.as_str() {
            "--connects" => a.connects = n.max(1),
            "--requests" => a.requests = n.max(1),
            "--mb" => a.mb = n.max(1),
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    Ok(a)
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// The origin's CA, and a leaf for `bench.test`, `*.bench.test` and 127.0.0.1 signed by it.
struct Certs {
    root: CertificateDer<'static>,
    chain: Vec<CertificateDer<'static>>,
    key: Vec<u8>,
}

fn origin_certs() -> Result<Certs, String> {
    let e = |e: rcgen::Error| e.to_string();
    let ca_key = KeyPair::generate().map_err(e)?;
    let mut ca = CertificateParams::default();
    ca.distinguished_name.push(DnType::CommonName, "proxy bench origin CA");
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let root = ca.self_signed(&ca_key).map_err(e)?;
    let issuer = Issuer::new(ca, ca_key);
    let key = KeyPair::generate().map_err(e)?;
    let leaf = CertificateParams::new(vec!["bench.test".to_owned(), "*.bench.test".to_owned(), "127.0.0.1".to_owned()])
        .map_err(e)?
        .signed_by(&key, &issuer)
        .map_err(e)?;
    Ok(Certs { root: root.der().clone(), chain: vec![leaf.der().clone()], key: key.serialize_der() })
}

/// A TLS origin answering `GET /<bytes>` with that many bytes, on a connection kept open.
fn serve(c: &Certs) -> Result<u16, String> {
    let config = ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(c.chain.clone(), PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(c.key.clone())))
        .map_err(|e| e.to_string())?;
    let config = Arc::new(config);
    let l = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = l.local_addr().map_err(|e| e.to_string())?.port();
    std::thread::spawn(move || {
        for tcp in l.incoming().flatten() {
            let config = config.clone();
            std::thread::spawn(move || {
                let _ = tcp.set_nodelay(true);
                let Ok(conn) = ServerConnection::new(config) else { return };
                let _ = answer(StreamOwned::new(conn, tcp));
            });
        }
    });
    Ok(port)
}

fn answer(mut tls: StreamOwned<ServerConnection, TcpStream>) -> io::Result<()> {
    let chunk = vec![0x5au8; 64 * 1024];
    let mut got = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        while let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&got[..end]).into_owned();
            got.drain(..end + 4);
            let size: usize = head.split(' ').nth(1).and_then(|p| p.trim_start_matches('/').parse().ok()).unwrap_or(0);
            tls.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\n").as_bytes())?;
            let mut left = size;
            while left > 0 {
                let n = left.min(chunk.len());
                tls.write_all(&chunk[..n])?;
                left -= n;
            }
            tls.flush()?;
        }
        match tls.read(&mut buf) {
            Ok(0) | Err(_) => return Ok(()),
            Ok(n) => got.extend_from_slice(&buf[..n]),
        }
    }
}

/// How a client reaches the origin, and which roots it trusts there.
#[derive(Clone)]
struct Path {
    /// The proxy's port, or `None` for a direct connection.
    proxy: Option<u16>,
    config: Arc<ClientConfig>,
    origin: u16,
}

type Tls = StreamOwned<ClientConnection, TcpStream>;

impl Path {
    fn new(proxy: Option<u16>, root: &[u8], origin: u16) -> Result<Self, String> {
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from(root.to_vec())).map_err(|e| e.to_string())?;
        let mut config = ClientConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.resumption = Resumption::disabled();
        Ok(Path { proxy, config: Arc::new(config), origin })
    }

    /// A connection set up for `name` (the SNI): TCP, `CONNECT` through a proxy, the handshake.
    fn open(&self, name: &str) -> io::Result<Tls> {
        let mut tcp = TcpStream::connect(("127.0.0.1", self.proxy.unwrap_or(self.origin)))?;
        tcp.set_nodelay(true)?;
        if self.proxy.is_some() {
            let host = format!("127.0.0.1:{}", self.origin);
            tcp.write_all(format!("CONNECT {host} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes())?;
            let mut head = Vec::new();
            let mut b = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                tcp.read_exact(&mut b)?;
                head.push(b[0]);
            }
            if !head.starts_with(b"HTTP/1.1 200") {
                return Err(io::Error::other(String::from_utf8_lossy(&head).into_owned()));
            }
        }
        let server = ServerName::try_from(name.to_owned()).map_err(io::Error::other)?;
        let conn = ClientConnection::new(self.config.clone(), server).map_err(io::Error::other)?;
        let mut tls = StreamOwned::new(conn, tcp);
        while tls.conn.is_handshaking() {
            tls.conn.complete_io(&mut tls.sock)?;
        }
        Ok(tls)
    }
}

/// One `GET /<size>` on `tls`, read to the end: (ms from `t` to the first response byte, ms from
/// `t` to the last).
fn get(tls: &mut Tls, size: usize, t: Instant) -> io::Result<(f64, f64)> {
    tls.write_all(format!("GET /{size} HTTP/1.1\r\nHost: origin\r\n\r\n").as_bytes())?;
    tls.flush()?;
    let mut buf = vec![0u8; 256 * 1024];
    let mut head = Vec::new();
    let mut ttfb = None;
    let (mut body, mut want) = (0usize, None);
    loop {
        let n = tls.read(&mut buf)?;
        if n == 0 {
            return Err(io::Error::other("the connection closed mid-response"));
        }
        ttfb.get_or_insert_with(|| t.elapsed().as_secs_f64() * 1e3);
        match want {
            None => {
                head.extend_from_slice(&buf[..n]);
                if let Some(end) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                    if !head.starts_with(b"HTTP/1.1 200") {
                        return Err(io::Error::other(String::from_utf8_lossy(&head[..end.min(80)]).into_owned()));
                    }
                    body = head.len() - (end + 4);
                    want = Some(size);
                }
            }
            Some(_) => body += n,
        }
        if want.is_some_and(|w| body >= w) {
            break;
        }
    }
    Ok((ttfb.unwrap_or(0.0), t.elapsed().as_secs_f64() * 1e3))
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[(((sorted.len() - 1) as f64 * p).round() as usize).min(sorted.len() - 1)]
}

fn summary(mut v: Vec<f64>) -> (f64, f64) {
    v.sort_by(f64::total_cmp);
    (percentile(&v, 0.5), percentile(&v, 0.95))
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// `n` new connections, each named by `name(i)`, each setting up and one `GET /1024`, timed from
/// the TCP connect: (ttfb, total) p50 and p95.
fn connects(path: &Path, n: usize, name: impl Fn(usize) -> String) -> io::Result<serde_json::Value> {
    let (mut first, mut total) = (Vec::with_capacity(n), Vec::with_capacity(n));
    for i in 0..n {
        let t = Instant::now();
        let mut tls = path.open(&name(i))?;
        let (ttfb, all) = get(&mut tls, 1024, t)?;
        first.push(ttfb);
        total.push(all);
    }
    let ((f50, f95), (t50, t95)) = (summary(first), summary(total));
    Ok(serde_json::json!({
        "ttfb_ms_p50": round3(f50), "ttfb_ms_p95": round3(f95),
        "total_ms_p50": round3(t50), "total_ms_p95": round3(t95),
    }))
}

/// `n` small requests on one open connection: (total) p50 and p95 in µs.
fn open_requests(path: &Path, n: usize) -> io::Result<serde_json::Value> {
    let mut tls = path.open("open.bench.test")?;
    for _ in 0..n.min(100) {
        get(&mut tls, 1024, Instant::now())?;
    }
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        v.push(get(&mut tls, 1024, Instant::now())?.1 * 1e3);
    }
    let (p50, p95) = summary(v);
    Ok(serde_json::json!({"request_us_p50": round3(p50), "request_us_p95": round3(p95)}))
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

/// `mb` MiB in one response on a warm connection: first byte and total ms, MB/s, CPU ms per MB.
fn large(path: &Path, mb: usize) -> io::Result<serde_json::Value> {
    let mut tls = path.open("large.bench.test")?;
    let cpu0 = cpu_s();
    let (ttfb, total) = get(&mut tls, mb << 20, Instant::now())?;
    let cpu = cpu0.zip(cpu_s()).map(|(a, b)| round3((b - a) * 1e3 / mb as f64));
    Ok(serde_json::json!({
        "ttfb_ms": round3(ttfb), "total_ms": round3(total),
        "mb_s": round3(mb as f64 / (total / 1e3)), "cpu_ms_per_mb": cpu,
    }))
}

fn measure(path: &Path, a: &Args) -> io::Result<serde_json::Value> {
    let cold = connects(path, a.connects, |i| format!("c{i}.bench.test"))?;
    // The first connection to `warm.bench.test` makes its leaf; the measured ones reuse it.
    path.open("warm.bench.test")?;
    let warm = connects(path, a.connects, |_| "warm.bench.test".to_owned())?;
    Ok(serde_json::json!({
        "cold": cold,
        "warm": warm,
        "open": open_requests(path, a.requests)?,
        "large": large(path, a.mb)?,
    }))
}

fn run() -> Result<(), String> {
    let a = args()?;
    let certs = origin_certs()?;
    let origin = serve(&certs)?;
    let dir = std::env::temp_dir().join(format!("simee-proxy-bench-tls-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let conf = dir.join("profile.conf");
    std::fs::write(&conf, Profile::default().to_conf()).map_err(|e| format!("{}: {e}", conf.display()))?;
    let result = (|| {
        let ca = Arc::new(Ca::load_or_create(&dir.join("ca"))?);
        let proxy = Proxy::start(conf.clone()).map_err(|e| format!("proxy: {e}"))?;
        let direct = measure(&Path::new(None, &certs.root, origin)?, &a).map_err(|e| format!("direct: {e}"))?;
        let tunnel = measure(&Path::new(Some(proxy.port), &certs.root, origin)?, &a).map_err(|e| format!("tunnel: {e}"))?;
        let mut roots = RootCertStore::empty();
        roots.add(certs.root.clone()).map_err(|e| e.to_string())?;
        let inspector = Arc::new(Inspector::with_roots(ca.clone(), BODY_LIMIT, roots));
        proxy.set_inspector(Some(inspector.clone()));
        let inspected = measure(&Path::new(Some(proxy.port), ca.der(), origin)?, &a).map_err(|e| format!("inspected: {e}"))?;
        // A decrypted exchange is logged as a flow, a tunnel as one row: let the last ones land.
        std::thread::sleep(Duration::from_millis(100));
        Ok::<_, String>(serde_json::json!({
            "direct": direct,
            "tunnel": tunnel,
            "inspected": inspected,
            "leaves_made": inspector.cached_leaves(),
            "flows_logged": proxy.flows().len(),
            "args": {"connects": a.connects, "requests": a.requests, "mb": a.mb},
        }))
    })();
    std::fs::remove_dir_all(&dir).ok();
    println!("{}", result?);
    Ok(())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("proxy_bench_tls: {e}");
        std::process::exit(1);
    }
}
