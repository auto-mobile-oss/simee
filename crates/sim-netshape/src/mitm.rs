//! The decrypting side of a `CONNECT` tunnel while inspection is on (#182).
//!
//! 1. The device's ClientHello is read (and kept, so the tunnel can still pass it on unchanged).
//!    Traffic that isn't TLS, an ALPN that isn't HTTP, or a host that refused simee before passes
//!    through as it is.
//! 2. simee opens its own TLS to the origin, offering the device's HTTP ALPNs (`h2`,
//!    `http/1.1`) and checking the origin's certificate against the public roots. When that
//!    fails, the device's hello goes to a fresh connection and the tunnel passes through, so the
//!    device sees the origin's real certificate and decides for itself.
//! 3. The device gets a certificate for the host it named, signed by the simee CA, and the
//!    origin's ALPN choice. When the device answers with a TLS alert (it refuses the certificate:
//!    pinning), the host is marked pinned: this connection fails once, and later ones to the host
//!    pass through. A connection that closes without an alert, before or after the handshake
//!    (Chrome's speculative preconnect), marks nothing by itself; a host whose connections keep
//!    closing right after the handshake with no request (OkHttp's pinner) is pinned after a few.
//! 4. The decrypted bytes are relayed both ways, shaped, while the HTTP/1.1 or HTTP/2 watcher
//!    logs each request.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rustls::pki_types::ServerName;
use rustls::server::Acceptor;
use rustls::{ClientConfig, ClientConnection, Connection, ServerConfig};

use crate::capture::Watcher;
use crate::inspect::{Fixed, Inspector};
use crate::proxy::{Flow, Later, Mocking, Shared, Watch, dial, turnaround};

/// How long the device and the origin each get to finish their handshakes.
const HANDSHAKE: Duration = Duration::from_secs(15);
/// The most hello bytes read before giving up on finding a ClientHello.
const MAX_HELLO: usize = 64 * 1024;

/// A device that closes a decrypted connection this soon after its handshake, with no request,
/// may have refused the certificate after the handshake (as OkHttp's pinner does): a strike
/// against the host, which is pinned after [`Inspector::strike`]'s threshold. One alone is a
/// speculative preconnect.
const PIN_CLOSE: Duration = Duration::from_secs(2);

const PROTOCOLS: [&[u8]; 2] = [b"h2", b"http/1.1"];

/// Decrypts, relays and logs one tunnel; `rest` is what the device sent past its `CONNECT` head.
/// `generation` is the inspector's: when inspection goes off (or changes) the connection is
/// closed and nothing more of it is logged.
#[allow(clippy::too_many_arguments)]
pub(crate) fn intercept(
    s: &Shared,
    ins: &Inspector,
    generation: u64,
    mut client: TcpStream,
    upstream: TcpStream,
    started: Instant,
    flow: Flow,
    rest: Vec<u8>,
) {
    let host = flow.host.clone();
    if ins.is_pinned(&host) {
        return passthrough(s, client, upstream, started, flow, &rest, "pinned", format!("{host} refused simee's certificate earlier"));
    }
    let _ = client.set_read_timeout(Some(HANDSHAKE));
    // 1. The device's hello.
    let mut hello = rest;
    let mut acceptor = Acceptor::default();
    let mut fed = 0;
    let mut buf = [0u8; 16 * 1024];
    let accepted = loop {
        if hello.len() > fed {
            if hello[0] != 0x16 {
                return passthrough(s, client, upstream, started, flow, &hello, "passthrough", "not TLS".into());
            }
            let mut slice = &hello[fed..];
            while !slice.is_empty() {
                if acceptor.read_tls(&mut slice).is_err() {
                    return passthrough(s, client, upstream, started, flow, &hello, "passthrough", "a TLS hello simee can't read".into());
                }
            }
            fed = hello.len();
            match acceptor.accept() {
                Ok(Some(a)) => break a,
                Ok(None) => {}
                Err((e, _)) => {
                    return passthrough(
                        s,
                        client,
                        upstream,
                        started,
                        flow,
                        &hello,
                        "passthrough",
                        format!("a TLS hello simee can't read: {e}"),
                    );
                }
            }
        }
        let n = match client.read(&mut buf) {
            Ok(0) | Err(_) => return closed(s, started, flow, "the app closed the tunnel before its TLS hello"),
            Ok(n) => n,
        };
        hello.extend_from_slice(&buf[..n]);
        if hello.len() > MAX_HELLO {
            return passthrough(s, client, upstream, started, flow, &hello, "passthrough", "no TLS hello in the first 64 KiB".into());
        }
    };
    let (sni, offered) = {
        let ch = accepted.client_hello();
        (ch.server_name().map(str::to_owned), ch.alpn().map(|it| it.map(<[u8]>::to_vec).collect::<Vec<_>>()))
    };
    let alpn: Vec<Vec<u8>> = offered.iter().flatten().filter(|p| PROTOCOLS.contains(&p.as_slice())).cloned().collect();
    if let Some(offered) = offered.as_ref().filter(|o| !o.is_empty() && alpn.is_empty()) {
        let names: Vec<String> = offered.iter().map(|p| String::from_utf8_lossy(p).into_owned()).collect();
        return passthrough(
            s,
            client,
            upstream,
            started,
            flow,
            &hello,
            "passthrough",
            format!("the app speaks {}, not HTTP", names.join(", ")),
        );
    }
    let name = sni.clone().unwrap_or_else(|| host.clone());
    // 2. simee's own TLS to the origin.
    let origin = match origin_tls(ins, &name, alpn, upstream) {
        Ok(o) => o,
        Err(why) => {
            let fresh = match dial(&host, flow.port) {
                Ok(f) => f,
                Err(e) => return closed(s, started, flow, &format!("reconnecting to pass the tunnel through: {e}")),
            };
            return passthrough(s, client, fresh, started, flow, &hello, "passthrough", why);
        }
    };
    let (up_conn, up_tcp) = origin;
    let chosen = up_conn.alpn_protocol().map(<[u8]>::to_vec);
    // 3. The device's TLS, with simee's certificate for the host it named.
    let leaf = match ins.leaf(&name) {
        Ok(l) => l,
        Err(e) => return closed(s, started, flow, &e),
    };
    let config = ServerConfig::builder_with_provider(ins.provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map(|b| b.with_no_client_auth().with_cert_resolver(Arc::new(Fixed(leaf))));
    let mut config = match config {
        Ok(c) => c,
        Err(e) => return closed(s, started, flow, &e.to_string()),
    };
    config.alpn_protocols = chosen.iter().cloned().collect();
    let mut conn = match accepted.into_connection(Arc::new(config)) {
        Ok(c) => c,
        Err((e, mut alert)) => {
            let _ = alert.write_all(&mut client);
            return refused(s, ins, started, flow, &e.to_string(), false);
        }
    };
    while conn.is_handshaking() {
        if let Err(e) = conn.complete_io(&mut client) {
            return refused(s, ins, started, flow, &e.to_string(), is_alert(&e));
        }
    }
    let _ = client.set_read_timeout(None);
    let _ = up_tcp.set_read_timeout(None);
    // 4. The relay, ended (both sockets shut) when inspection goes off.
    let Some(_live) = s.live(generation, &[&client, &up_tcp]) else {
        crate::proxy::end(&client);
        return;
    };
    let _relay = s.open_relay(&host, &client, &up_tcp);
    let limit = ins.body_limit;
    let watcher: Box<dyn Watcher> = match chosen.as_deref() {
        Some(b"h2") => Box::new(crate::h2::H2::new(limit).with_budget(s.budget.clone())),
        _ => Box::new(crate::h1::H1::new("https", limit).with_budget(s.budget.clone())),
    };
    let watch = Watch::new(watcher, &host, flow.port, "decrypted", generation).with_origin(&flow);
    // Mock rules (#708) and breakpoints (#709) apply to connections opened while there are some.
    // The connection says when its app goes away, so what it holds ends then (#1824); over
    // HTTP/1.1 a held request stops the relay reading the app, so a reader takes over meanwhile.
    let h2 = chosen.as_deref() == Some(b"h2");
    let app = crate::breakpoint::Conn::new(s.breakpoints.clone(), !h2);
    let bps = crate::breakpoint::Source::Conn(app.clone());
    let mocking = (!s.mocks.rules().is_empty() || !s.breakpoints.rules().is_empty()).then(|| {
        Mocking::new(if h2 {
            Box::new(crate::mock_h2::MockH2::with_breakpoints(bps)) as Box<dyn crate::mock::Mocker>
        } else {
            Box::new(crate::mock_h1::MockH1::with_breakpoints(bps))
        })
    });
    let shook = Instant::now();
    let mocking = mocking.as_ref().map(|m| (m, &*app));
    let (up, down) = relay(s, &host, Connection::Server(conn), client, Connection::Client(up_conn), up_tcp, &watch, mocking);
    let now = Instant::now();
    if watch.finish(s, now) > 0 || watch.stale(s) {
        return;
    }
    let mut flow = flow;
    (flow.bytes_up, flow.bytes_down, flow.millis) = (up, down, started.elapsed().as_millis() as u64);
    flow.inspect = Some("decrypted".into());
    if up == 0 && now.duration_since(shook) < PIN_CLOSE && ins.strike(&host, now) {
        flow.outcome = "failed: the app closed the connection right after the TLS handshake".into();
        flow.inspect = Some("pinned".into());
        flow.inspect_note =
            Some(format!("the app closed several connections without a request (pinning?): later tunnels to {host} pass through"));
    } else if up == 0 {
        flow.inspect_note = Some("no HTTP request was read on this connection (a speculative preconnect closes like this)".into());
    }
    s.record(flow);
}

/// Opens the tunnel and fails the app's TLS handshake (#4769): with an alert, or with a certificate
/// nobody trusts where the inspector says so. `rest` is what the app sent past its `CONNECT`,
/// and `opened` what says its tunnel is open.
pub(crate) fn fail_handshake(ins: &Inspector, client: &mut TcpStream, rest: &[u8], host: &str, opened: &[u8]) {
    let _ = client.set_read_timeout(Some(HANDSHAKE));
    if client.write_all(opened).is_err() {
        return;
    }
    if ins.untrusted {
        // The app's refusal is the point: how the handshake ended is nothing to report.
        let _ = show_stranger(ins, client, rest, host);
    } else {
        let mut hello = [0u8; 16 * 1024];
        if !rest.is_empty() || client.read(&mut hello).is_ok_and(|n| n > 0) {
            let _ = client.write_all(&[21, 3, 3, 0, 2, 2, 40]);
        }
    }
    crate::proxy::end(client);
}

/// Handshakes with a self-signed certificate until the app gives up on it.
fn show_stranger(ins: &Inspector, client: &mut TcpStream, mut rest: &[u8], host: &str) -> Result<(), String> {
    let config = ServerConfig::builder_with_provider(ins.provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(Fixed(ins.stranger(host)?)));
    let mut conn = rustls::ServerConnection::new(Arc::new(config)).map_err(|e| e.to_string())?;
    while !rest.is_empty() {
        conn.read_tls(&mut rest).map_err(|e| e.to_string())?;
        conn.process_new_packets().map_err(|e| e.to_string())?;
    }
    while conn.is_handshaking() {
        conn.complete_io(client).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// simee's TLS to the origin over `tcp`, checked against the inspector's roots.
fn origin_tls(ins: &Inspector, name: &str, alpn: Vec<Vec<u8>>, mut tcp: TcpStream) -> Result<(ClientConnection, TcpStream), String> {
    let mut config = ClientConfig::builder_with_provider(ins.provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| e.to_string())?
        .with_root_certificates(ins.roots.clone())
        .with_no_client_auth();
    config.alpn_protocols = alpn;
    let server = ServerName::try_from(name.to_owned()).map_err(|e| format!("`{name}` isn't a server name: {e}"))?;
    let mut conn = ClientConnection::new(Arc::new(config), server).map_err(|e| e.to_string())?;
    let _ = tcp.set_read_timeout(Some(HANDSHAKE));
    while conn.is_handshaking() {
        conn.complete_io(&mut tcp).map_err(|e| format!("the origin's TLS failed: {e}"))?;
    }
    Ok((conn, tcp))
}

/// Tunnels as it is, replaying what the device sent so far.
#[allow(clippy::too_many_arguments)]
fn passthrough(
    s: &Shared,
    client: TcpStream,
    mut upstream: TcpStream,
    started: Instant,
    mut flow: Flow,
    replay: &[u8],
    inspect: &str,
    note: String,
) {
    if !replay.is_empty() && upstream.write_all(replay).is_err() {
        return closed(s, started, flow, "the origin closed before the tunnel opened");
    }
    let _ = client.set_read_timeout(None);
    let host = flow.host.clone();
    let (up, down) = crate::proxy::tunnel(s, client, upstream, &host, None);
    (flow.bytes_up, flow.bytes_down, flow.millis) = (up + replay.len() as u64, down, started.elapsed().as_millis() as u64);
    flow.inspect = Some(inspect.to_owned());
    flow.inspect_note = Some(note);
    s.record(flow);
}

/// Logs a tunnel that ended before it carried anything.
fn closed(s: &Shared, started: Instant, mut flow: Flow, why: &str) {
    flow.outcome = format!("failed: {why}");
    flow.millis = started.elapsed().as_millis() as u64;
    flow.inspect = Some("passthrough".into());
    flow.inspect_note = Some(why.to_owned());
    s.record(flow);
}

/// Whether a handshake error is the device's own TLS alert (it refused simee's certificate), as
/// opposed to a connection that merely ended.
fn is_alert(e: &io::Error) -> bool {
    matches!(e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>()), Some(rustls::Error::AlertReceived(_)))
}

/// The device's handshake with simee failed. Only when it sent a TLS `alert` does the host pass
/// through from now on; a connection that just closed (a speculative preconnect) pins nothing.
fn refused(s: &Shared, ins: &Inspector, started: Instant, mut flow: Flow, why: &str, alert: bool) {
    let host = flow.host.clone();
    flow.millis = started.elapsed().as_millis() as u64;
    if alert {
        ins.pin(&host);
        flow.outcome = format!("failed: the app refused simee's certificate ({why})");
        flow.inspect = Some("pinned".into());
        flow.inspect_note = Some(format!("the app sent a TLS alert ({why}): later tunnels to {host} pass through undecrypted"));
    } else {
        flow.outcome = format!("failed: the TLS handshake with the app didn't finish ({why})");
        flow.inspect = Some("passthrough".into());
        flow.inspect_note = Some(format!("the handshake ended without a TLS alert ({why}), so {host} isn't taken for pinned"));
    }
    s.record(flow);
}

/// One TLS end of the relay: its connection state and its socket's writing half.
struct End {
    conn: Mutex<Connection>,
    wr: Mutex<TcpStream>,
}

/// Writes what `g` has queued to its socket. The socket's lock is taken before the connection's
/// is let go, so records reach the socket in the order they were made, and the (possibly
/// blocking) write happens without holding the connection.
fn flush(end: &End, mut g: MutexGuard<'_, Connection>) -> io::Result<()> {
    let mut out = Vec::new();
    while g.wants_write() {
        g.write_tls(&mut out)?;
    }
    if out.is_empty() {
        return Ok(());
    }
    let mut w = end.wr.lock().map_err(|_| io::Error::other("poisoned"))?;
    drop(g);
    w.write_all(&out)
}

/// Relays decrypted bytes between the device's end and the origin's until both close: shaped as a
/// tunnel is, and shown to `watch`; through `mocking`'s rules when there are some. Returns the
/// plaintext bytes moved (up, down).
#[allow(clippy::too_many_arguments)]
fn relay(
    s: &Shared,
    host: &str,
    device: Connection,
    device_tcp: TcpStream,
    origin: Connection,
    origin_tcp: TcpStream,
    watch: &Watch,
    mocking: Option<(&Mocking, &crate::breakpoint::Conn)>,
) -> (u64, u64) {
    let _ = device_tcp.set_nodelay(true);
    let _ = origin_tcp.set_nodelay(true);
    let (Ok(device_rd), Ok(origin_rd), Ok(reader_rd)) = (device_tcp.try_clone(), origin_tcp.try_clone(), device_tcp.try_clone()) else {
        return (0, 0);
    };
    let (mocking, app) = (mocking.map(|(m, _)| m), mocking.map(|(_, c)| c));
    let mut device = device;
    let mut origin = origin;
    device.set_buffer_limit(None);
    origin.set_buffer_limit(None);
    let d = End { conn: Mutex::new(device), wr: Mutex::new(device_tcp) };
    let o = End { conn: Mutex::new(origin), wr: Mutex::new(origin_tcp) };
    let last_up = AtomicBool::new(true);
    // Answers due after a rule's delay and holds that end on their own, resolved by one timer thread.
    let (tx, rx) = std::sync::mpsc::channel::<Tick>();
    let tx = Mutex::new(Some(tx));
    let later = |l: Later| {
        let Ok(g) = tx.lock() else { return };
        let Some(tx) = g.as_ref() else { return };
        // The device side stays open for the answer or the hold: `Mocking::release` and
        // `Mocking::release_hold` let it go.
        if let Some(m) = mocking {
            m.hold();
        }
        if let Later::Hold(h) = &l {
            // A release ends the wait at once.
            let wake = tx.clone();
            h.on_release(Box::new(move || {
                let _ = wake.send(Tick::Wake);
            }));
        }
        if tx.send(Tick::Add(Instant::now(), l)).is_err()
            && let Some(m) = mocking
        {
            m.unhold();
        }
    };
    let ends = Ends { device: &d, origin: &o };
    let later: &(dyn Fn(Later) + Sync) = &later;
    let mocked: Option<Mocked<'_, '_>> = mocking.map(|m| (m, &ends, later));
    let stash = Mutex::new(Stash::default());
    let side = app.map(|conn| AppSide { conn, stash: &stash });
    std::thread::scope(|scope| {
        let txr = &tx;
        if let Some((m, ends, _)) = mocked {
            scope.spawn(move || timers(s, host, m, watch, rx, txr, ends));
        }
        if let Some(side) = side {
            let d = &d;
            scope.spawn(move || take_over(side, d, reader_rd));
        }
        let up = scope.spawn(|| pump(s, host, &d, device_rd, &o, true, &last_up, watch, mocked, side));
        let down = pump(s, host, &o, origin_rd, &d, false, &last_up, watch, mocked, None);
        let up = up.join().unwrap_or(0);
        // The pumps are done: the timer thread is told to end, the reader ends with its
        // connection. Told, not left to the channel's close: a hold's waker keeps a sender, and
        // the connection keeps its holds until the relay returns, so the channel would never
        // close and the watcher would never log the streams still open (#1840).
        if let Ok(mut tx) = tx.lock()
            && let Some(tx) = tx.take()
        {
            let _ = tx.send(Tick::Done);
        }
        if let Some(side) = side {
            side.conn.shut();
        }
        (up, down)
    })
}

/// The app's side of a relay whose breakpoints hear when the app goes away (#1824): its
/// connection, and what a reader took from the app while a held request kept the relay from it.
#[derive(Clone, Copy)]
struct AppSide<'a> {
    conn: &'a crate::breakpoint::Conn,
    stash: &'a Mutex<Stash>,
}

/// What the reader decrypted for the relay while it had the app's side.
#[derive(Default)]
struct Stash {
    plain: Vec<u8>,
    /// The app ended its side.
    eof: bool,
}

/// The most plaintext the reader takes from the app during one hold: past it, the app waits
/// (its upload stays in the socket) and an app that goes away then is noticed when the hold ends.
const STASH_MAX: usize = 256 * 1024;

/// Reads the app's side while a held request keeps the relay from it (HTTP/1.1 waits for its
/// holds in the relay's own thread), so an app that closes the connection meanwhile ends the hold
/// at once (#1824). What it reads is decrypted into the stash for the relay, which waits for the
/// reader to give the side back before it reads again, so only one of them reads at a time.
fn take_over(side: AppSide<'_>, d: &End, mut rd: TcpStream) {
    let mut buf = vec![0u8; 16 * 1024];
    while let Some(hold) = side.conn.next_stalled() {
        loop {
            // A hold that ended before the reader took it (the relay held the next pipelined
            // request and let it go while the reader was still on the one before) goes straight
            // back: reading would wait for the app, which waits for the relay.
            if hold.ended() {
                break;
            }
            let n = rd.read(&mut buf).unwrap_or(0);
            let mut eof = n == 0;
            if n > 0 {
                let Ok(mut g) = d.conn.lock() else { break };
                let mut slice = &buf[..n];
                let mut st = side.stash.lock().unwrap_or_else(|p| p.into_inner());
                while !slice.is_empty() && !eof {
                    if g.read_tls(&mut slice).is_err() || g.process_new_packets().is_err() {
                        eof = true;
                    }
                    drain(&mut g, &mut st.plain, &mut eof);
                }
                // An alert for a bad record goes back to the app, as the relay's own read sends it.
                let _ = flush(d, g);
                st.eof |= eof;
                if !eof && (hold.ended() || st.plain.len() >= STASH_MAX) {
                    break;
                }
            } else {
                side.stash.lock().unwrap_or_else(|p| p.into_inner()).eof = true;
            }
            if eof {
                side.conn.closed(crate::breakpoint::CLOSED);
                break;
            }
        }
        side.conn.resumed();
    }
}

/// Both TLS ends, for what a mocker sends either way.
struct Ends<'a> {
    device: &'a End,
    origin: &'a End,
}

impl Ends<'_> {
    /// Writes plaintext to `end` and flushes it; false once it can't.
    fn write(end: &End, b: &[u8]) -> bool {
        let Ok(mut g) = end.conn.lock() else { return false };
        g.writer().write_all(b).is_ok() && flush(end, g).is_ok()
    }

    /// Ends both sides at once: the mocker can't go on.
    fn abort(&self) {
        for end in [self.device, self.origin] {
            if let Ok(w) = end.wr.lock() {
                crate::proxy::end(&w);
            }
        }
    }
}

/// What a connection's timer thread is told.
enum Tick {
    /// Something to do later: its delay counts from the instant given.
    Add(Instant, Later),
    /// A hold was released: look at them again.
    Wake,
    /// The relay is over.
    Done,
}

/// Sends each delayed answer when it is due, and goes on after each hold that ended (released, or
/// past its timeout), until the channel closes.
fn timers(
    s: &Shared,
    host: &str,
    m: &Mocking,
    watch: &Watch,
    rx: std::sync::mpsc::Receiver<Tick>,
    tx: &Mutex<Option<std::sync::mpsc::Sender<Tick>>>,
    ends: &Ends<'_>,
) {
    use std::sync::mpsc::RecvTimeoutError::{Disconnected, Timeout};
    enum Item {
        Answer(u32),
        Hold(Arc<crate::breakpoint::Hold>),
    }
    let mut due: Vec<(Instant, Item)> = Vec::new();
    let device = |b: &[u8]| Ends::write(ends.device, b);
    let origin = |b: &[u8]| Ends::write(ends.origin, b);
    loop {
        // What is ready now. Resolving a hold can make more to do.
        let now = Instant::now();
        let mut ready = Vec::new();
        let mut waiting = Vec::new();
        for (t, item) in due.drain(..) {
            match item {
                Item::Answer(stream) if t <= now => ready.push((stream, None)),
                Item::Hold(h) => match h.poll() {
                    Some(o) => ready.push((h.key, Some((h, o)))),
                    None => waiting.push((h.deadline(), Item::Hold(h))),
                },
                item => waiting.push((t, item)),
            }
        }
        due = waiting;
        let more = std::cell::RefCell::new(Vec::new());
        let later = |l: Later| more.borrow_mut().push(l);
        for (stream, hold) in ready {
            match hold {
                None => m.release(s, Some(watch), stream, &device),
                Some((h, o)) => {
                    if !m.release_hold(s, host, Some(watch), &h, o, &device, &origin, &later) {
                        ends.abort();
                    }
                }
            }
        }
        for l in more.into_inner() {
            // Made here, not by a pump: the device side stays open for it too.
            m.hold();
            match l {
                Later::Answer(d, stream) => due.push((Instant::now() + d, Item::Answer(stream))),
                Later::Hold(h) => {
                    // A release ends its wait at once, as for a hold the pumps made.
                    if let Ok(g) = tx.lock()
                        && let Some(tx) = g.as_ref()
                    {
                        let wake = tx.clone();
                        h.on_release(Box::new(move || {
                            let _ = wake.send(Tick::Wake);
                        }));
                    }
                    due.push((h.deadline(), Item::Hold(h)));
                }
            }
        }
        let next = due.iter().map(|(t, _)| *t).min();
        let got = match next {
            Some(t) => rx.recv_timeout(t.saturating_duration_since(Instant::now())),
            None => rx.recv().map_err(|_| Disconnected),
        };
        match got {
            Ok(Tick::Add(at, Later::Answer(d, stream))) => due.push((at + d, Item::Answer(stream))),
            Ok(Tick::Add(_, Later::Hold(h))) => due.push((h.deadline(), Item::Hold(h))),
            Ok(Tick::Wake) | Err(Timeout) => {}
            Ok(Tick::Done) | Err(Disconnected) => {
                // The connection is over: what it still held goes on (nobody is left to hear).
                for (_, item) in due {
                    if let Item::Hold(h) = item {
                        s.breakpoints.close(&h);
                    }
                }
                return;
            }
        }
    }
}

/// A pump's mocker, both ends, and where delayed answers go.
type Mocked<'a, 'b> = (&'a Mocking, &'a Ends<'b>, &'a (dyn Fn(Later) + Sync));

/// Reads one end's records, decrypts them and writes the plaintext to the other end (or hands it
/// to the mocker, which writes what it makes of it).
#[allow(clippy::too_many_arguments)]
fn pump(
    s: &Shared,
    host: &str,
    from: &End,
    mut rd: TcpStream,
    to: &End,
    up: bool,
    last_up: &AtomicBool,
    watch: &Watch,
    mocked: Option<Mocked<'_, '_>>,
    side: Option<AppSide<'_>>,
) -> u64 {
    let mut buf = vec![0u8; 16 * 1024];
    let mut plain = Vec::new();
    let mut total = 0u64;
    // The first pass reads nothing: what came in with the handshake (an app's first request can
    // ride with its Finished, an origin's first frames with its own) is already decrypted, and
    // goes first. Left in the connection, it would wait for bytes that never come.
    let mut first = true;
    'relay: loop {
        // What a reader took from the app while a hold kept this thread from it comes first.
        let mut handed_eof = false;
        if let Some(side) = side {
            side.conn.wait_resumed();
            let mut st = side.stash.lock().unwrap_or_else(|p| p.into_inner());
            plain.append(&mut st.plain);
            handed_eof = std::mem::take(&mut st.eof);
        }
        let n = if std::mem::take(&mut first) || handed_eof || !plain.is_empty() {
            0
        } else {
            match rd.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            }
        };
        let mut eof = handed_eof;
        {
            let Ok(mut g) = from.conn.lock() else { break };
            let mut slice = &buf[..n];
            while !slice.is_empty() {
                if g.read_tls(&mut slice).is_err() {
                    eof = true;
                    break;
                }
                if g.process_new_packets().is_err() {
                    // Its alert goes back to the side that sent the bad record.
                    let _ = flush(from, g);
                    break 'relay;
                }
                drain(&mut g, &mut plain, &mut eof);
            }
            drain(&mut g, &mut plain, &mut eof);
            if flush(from, g).is_err() {
                break;
            }
        }
        if !plain.is_empty() {
            turnaround(s, host, up, last_up);
            if let Some((m, ends, later)) = mocked {
                let device = |b: &[u8]| Ends::write(ends.device, b);
                let origin = |b: &[u8]| Ends::write(ends.origin, b);
                let go = if up {
                    if let Some(side) = side {
                        mark_held(side.conn, watch);
                    }
                    watch.feed(s, true, &plain, Instant::now());
                    m.up(s, host, Some(watch), &plain, &device, &origin, later)
                } else {
                    m.down(s, host, Some(watch), &plain, &device, &origin, later)
                };
                total += plain.len() as u64;
                plain.clear();
                if !go {
                    ends.abort();
                    break;
                }
            } else {
                watch.feed(s, up, &plain, Instant::now());
                s.pace(plain.len(), up, host);
                let Ok(mut t) = to.conn.lock() else { break };
                if t.writer().write_all(&plain).is_err() || flush(to, t).is_err() {
                    break;
                }
                total += plain.len() as u64;
                plain.clear();
            }
        }
        if eof {
            break;
        }
    }
    // The app is done with the connection: what it holds ends (#1824).
    if let Some(side) = side {
        mark_held(side.conn, watch);
        side.conn.closed(crate::breakpoint::CLOSED);
    }
    // What the mocker queued for the device goes out before the device hears this side is done.
    if let Some((m, ends, _)) = mocked.filter(|_| !up) {
        let device = |b: &[u8]| Ends::write(ends.device, b);
        m.origin_closed(s, Some(watch), &device);
        m.settle();
    }
    // This side is done: the other end hears so, as a TLS close and then a TCP one.
    if let Ok(mut t) = to.conn.lock() {
        t.send_close_notify();
        let _ = flush(to, t);
    }
    if let Ok(w) = to.wr.lock() {
        let _ = w.shutdown(Shutdown::Write);
    }
    total
}

/// Marks the flows of holds `conn` opened that are still undecided, before the watcher sees more of
/// the app's bytes: a flow that ends while held says so.
fn mark_held(conn: &crate::breakpoint::Conn, watch: &Watch) {
    conn.mark_opened(|key, note| watch.mark(key, crate::capture::Mark::Held(note)));
}

/// Takes the plaintext a connection decrypted; a clean TLS close sets `eof`.
fn drain(g: &mut Connection, plain: &mut Vec<u8>, eof: &mut bool) {
    let mut tmp = [0u8; 16 * 1024];
    loop {
        match g.reader().read(&mut tmp) {
            Ok(0) => {
                *eof = true;
                break;
            }
            Ok(k) => plain.extend_from_slice(&tmp[..k]),
            Err(_) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
    use rustls::RootCertStore;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

    use super::*;
    use crate::Profile;
    use crate::h2::tests::{block, frame};
    use crate::inspect::Ca;
    use crate::proxy::Proxy;

    /// A test origin's own CA and a certificate for `localhost` and 127.0.0.1 signed by it.
    struct Origin {
        root: CertificateDer<'static>,
        chain: Vec<CertificateDer<'static>>,
        key: Vec<u8>,
    }

    fn origin_certs() -> Origin {
        let ca_key = KeyPair::generate().expect("key");
        let mut ca = CertificateParams::default();
        ca.distinguished_name.push(DnType::CommonName, "test origin CA");
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let root = ca.self_signed(&ca_key).expect("root");
        let issuer = Issuer::new(ca, ca_key);
        let key = KeyPair::generate().expect("leaf key");
        let leaf = CertificateParams::new(vec!["localhost".to_owned(), "127.0.0.1".to_owned()])
            .expect("params")
            .signed_by(&key, &issuer)
            .expect("leaf");
        Origin { root: root.der().clone(), chain: vec![leaf.der().clone()], key: key.serialize_der() }
    }

    /// A TLS origin on loopback: HTTP/1.1 answers each request with a JSON body; HTTP/2 answers
    /// each stream's HEADERS with a 200 and a body. Returns its port.
    fn serve(o: &Origin, alpn: &[&[u8]]) -> u16 {
        serve_with(o, alpn, Serve::Answer)
    }

    /// How a test origin behaves.
    #[derive(Clone, Copy, PartialEq)]
    enum Serve {
        /// As [`serve`] says.
        Answer,
        /// Closes each connection as soon as it is set up, as one does an idle connection.
        IdleClose,
        /// As `Answer`, but HTTP/2's preface (SETTINGS) comes late, as from an origin far away.
        LatePreface,
        /// A WebSocket: upgrades the first request, reads one frame and answers a text frame and a
        /// close frame.
        WebSocket,
    }

    /// [`serve`], with the origin behaving as `mode` says.
    fn serve_with(o: &Origin, alpn: &[&[u8]], mode: Serve) -> u16 {
        let mut config = ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .expect("versions")
            .with_no_client_auth()
            .with_single_cert(o.chain.clone(), PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(o.key.clone())))
            .expect("config");
        config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
        let config = Arc::new(config);
        let l = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = l.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for tcp in l.incoming().flatten() {
                let config = config.clone();
                std::thread::spawn(move || {
                    let Ok(conn) = rustls::ServerConnection::new(config) else { return };
                    let mut tls = rustls::StreamOwned::new(conn, tcp);
                    let _ = tls.conn.complete_io(&mut tls.sock);
                    if mode == Serve::IdleClose {
                        // Nothing to say: the close below is all the proxy hears, once the app's
                        // request is in.
                        std::thread::sleep(Duration::from_millis(150));
                    } else if mode == Serve::WebSocket {
                        ws_origin(&mut tls);
                    } else if tls.conn.alpn_protocol() == Some(b"h2") {
                        h2_origin(&mut tls, mode == Serve::LatePreface);
                    } else {
                        h1_origin(&mut tls);
                    }
                    tls.conn.send_close_notify();
                    let _ = tls.flush();
                });
            }
        });
        port
    }

    /// What [`Serve::WebSocket`] sends after its `101`: a text frame and a close frame.
    const WS_ANSWER: &[u8] = b"\x81\x07pong-me\x88\x02\x03\xe8";

    fn ws_origin(tls: &mut impl ReadWrite) {
        let mut got = Vec::new();
        let mut b = [0u8; 4096];
        while !got.windows(4).any(|w| w == b"\r\n\r\n") {
            match tls.read(&mut b) {
                Ok(0) | Err(_) => return,
                Ok(n) => got.extend_from_slice(&b[..n]),
            }
        }
        let head = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n";
        if tls.write_all(head).and_then(|()| tls.flush()).is_err() {
            return;
        }
        // One masked text frame of 7 bytes (13 on the wire), then the answer.
        let mut frame = Vec::new();
        while frame.len() < 13 {
            match tls.read(&mut b) {
                Ok(0) | Err(_) => return,
                Ok(n) => frame.extend_from_slice(&b[..n]),
            }
        }
        let _ = tls.write_all(WS_ANSWER).and_then(|()| tls.flush());
        // Until the app closes.
        while matches!(tls.read(&mut b), Ok(n) if n > 0) {}
    }

    fn h1_origin(tls: &mut impl ReadWrite) {
        let mut got = Vec::new();
        let mut b = [0u8; 4096];
        loop {
            while let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&got[..end]).into_owned();
                got.drain(..end + 4);
                let path = head.split(' ').nth(1).unwrap_or("/").to_owned();
                let body = format!(r#"{{"path":"{path}"}}"#);
                let reply = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                if tls.write_all(reply.as_bytes()).and_then(|()| tls.flush()).is_err() {
                    return;
                }
                if head.to_ascii_lowercase().contains("connection: close") {
                    return;
                }
            }
            match tls.read(&mut b) {
                Ok(0) | Err(_) => return,
                Ok(n) => got.extend_from_slice(&b[..n]),
            }
        }
    }

    fn h2_origin(tls: &mut impl ReadWrite, late_preface: bool) {
        let mut got = Vec::new();
        let mut b = [0u8; 4096];
        let mut preface = false;
        if late_preface {
            std::thread::sleep(Duration::from_millis(300));
        }
        let _ = tls.write_all(&frame(4, 0, 0, &[])).and_then(|()| tls.flush());
        loop {
            if !preface && got.len() >= 24 {
                got.drain(..24);
                preface = true;
            }
            while preface && got.len() >= 9 {
                let len = (usize::from(got[0]) << 16) | (usize::from(got[1]) << 8) | usize::from(got[2]);
                if got.len() < 9 + len {
                    break;
                }
                let f: Vec<u8> = got.drain(..9 + len).collect();
                let stream = u32::from_be_bytes([f[5], f[6], f[7], f[8]]);
                match f[3] {
                    4 if f[4] & 1 == 0 => {
                        let _ = tls.write_all(&frame(4, 1, 0, &[]));
                    }
                    1 => {
                        let mut out = frame(1, 0x4, stream, &block(&[(":status", "200"), ("content-type", "application/json")]));
                        out.extend(frame(0, 0x1, stream, br#"{"h2":true}"#));
                        let _ = tls.write_all(&out).and_then(|()| tls.flush());
                    }
                    _ => {}
                }
            }
            match tls.read(&mut b) {
                Ok(0) | Err(_) => return,
                Ok(n) => got.extend_from_slice(&b[..n]),
            }
        }
    }

    trait ReadWrite: Read + Write {}
    impl<T: Read + Write> ReadWrite for T {}

    /// The proxy (inspecting with `inspector`) and an app that opens a tunnel through it to the
    /// origin and speaks TLS trusting `roots` with `alpn`.
    fn tunnel_tls(
        proxy: u16,
        origin: u16,
        roots: &[CertificateDer<'static>],
        alpn: &[&[u8]],
    ) -> io::Result<rustls::StreamOwned<ClientConnection, TcpStream>> {
        let mut tcp = TcpStream::connect(("127.0.0.1", proxy))?;
        tcp.write_all(format!("CONNECT 127.0.0.1:{origin} HTTP/1.1\r\nHost: 127.0.0.1:{origin}\r\n\r\n").as_bytes())?;
        let mut head = [0u8; 39];
        tcp.read_exact(&mut head)?;
        let mut store = RootCertStore::empty();
        for r in roots {
            store.add(r.clone()).map_err(io::Error::other)?;
        }
        let mut config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .map_err(io::Error::other)?
            .with_root_certificates(store)
            .with_no_client_auth();
        config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
        let conn = ClientConnection::new(Arc::new(config), ServerName::try_from("localhost").map_err(io::Error::other)?)
            .map_err(io::Error::other)?;
        let mut tls = rustls::StreamOwned::new(conn, tcp);
        while tls.conn.is_handshaking() {
            tls.conn.complete_io(&mut tls.sock)?;
        }
        Ok(tls)
    }

    struct Rig {
        proxy: Proxy,
        dir: std::path::PathBuf,
        ca: Arc<Ca>,
        origin: Origin,
    }

    fn rig(tag: &str, limit: usize, trust_origin: bool) -> Rig {
        let dir = std::env::temp_dir().join(format!("sim-netshape-mitm-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let conf = dir.join("p.conf");
        std::fs::write(&conf, Profile::default().to_conf()).expect("conf");
        let ca = Arc::new(Ca::load_or_create(&dir.join("ca")).expect("ca"));
        let origin = origin_certs();
        let mut roots = RootCertStore::empty();
        if trust_origin {
            roots.add(origin.root.clone()).expect("root");
        }
        let proxy = Proxy::start(conf).expect("proxy");
        proxy.set_inspector(Some(Arc::new(Inspector::with_roots(ca.clone(), limit, roots))));
        Rig { proxy, dir, ca, origin }
    }

    fn settle(proxy: &Proxy, n: usize) -> Vec<Flow> {
        for _ in 0..100 {
            let f = proxy.flows_since(0, true);
            if f.len() >= n {
                return f;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        proxy.flows_since(0, true)
    }

    /// The log once every decrypted connection's relay has returned: `intercept` drops its
    /// `live` guard only after the watcher's last rows and any tunnel row, so a row logged late
    /// (twice for one exchange, or the tunnel's own) shows up here. A relay that never returns
    /// (#1840) fails here, not at a guessed wait.
    fn finished(r: &Rig) -> Vec<Flow> {
        let until = Instant::now() + Duration::from_secs(10);
        while r.proxy.live_connections() > 0 {
            assert!(Instant::now() < until, "a relay never returned: {:?}", r.proxy.flows_since(0, false));
            std::thread::sleep(Duration::from_millis(10));
        }
        r.proxy.flows_since(0, true)
    }

    fn ca_der(ca: &Ca) -> CertificateDer<'static> {
        CertificateDer::from(ca.der().to_vec())
    }

    /// A decrypted request replayed (#648): sent again through the inspecting proxy (so the
    /// client trusts the simee CA), answered by the origin, and logged as a new flow.
    #[test]
    fn a_decrypted_request_replays_through_the_inspecting_proxy() {
        let r = rig("replay", 1 << 20, true);
        let port = serve(&r.origin, &[b"http/1.1"]);
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("tls");
        tls.write_all(format!("GET /orig?q=1 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\n\r\n").as_bytes())
            .expect("request");
        let mut got = Vec::new();
        let mut b = [0u8; 1024];
        while !got.ends_with(b"\"}") {
            let n = tls.read(&mut b).expect("response");
            got.extend_from_slice(&b[..n]);
        }
        let flows = settle(&r.proxy, 1);
        let req = crate::replay::Request::from_flow(&flows[0]).expect("replayable");
        assert_eq!(req.url(), format!("https://127.0.0.1:{port}/orig?q=1"));
        let opts = crate::replay::Options {
            body_limit: 1 << 20,
            timeout: Duration::from_secs(10),
            tls: Some(crate::replay::tls_client(&[r.ca.der()]).expect("client")),
        };
        let replayed = crate::replay::send(r.proxy.port, &req, &opts);
        assert_eq!((replayed.status, replayed.outcome.as_str()), (Some(200), "ok"), "{replayed:?}");
        assert_eq!(replayed.response_body.expect("body").data, r#"{"path":"/orig?q=1"}"#);
        let flows = settle(&r.proxy, 2);
        assert_eq!((flows.len(), flows[1].path.as_deref()), (2, Some("/orig?q=1")), "the replay is logged too");
        // A client that doesn't trust the simee CA is refused by TLS, and says so.
        let strict = crate::replay::Options { tls: Some(crate::replay::tls_client(&[]).expect("client")), ..opts };
        let refused = crate::replay::send(r.proxy.port, &req, &strict);
        assert!(refused.status.is_none() && refused.outcome.contains("TLS"), "{refused:?}");
        std::fs::remove_dir_all(&r.dir).ok();
    }

    #[test]
    fn http1_requests_are_decrypted_one_by_one_and_still_shaped() {
        let r = rig("h1", 8, true);
        let port = serve(&r.origin, &[b"http/1.1"]);
        std::fs::write(r.dir.join("p.conf"), Profile { latency_ms: 150, ..Profile::default() }.to_conf()).expect("conf");
        std::thread::sleep(Duration::from_millis(300));
        let t = Instant::now();
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"h2", b"http/1.1"]).expect("the app trusts simee's CA");
        assert_eq!(tls.conn.alpn_protocol(), Some(&b"http/1.1"[..]), "the origin's choice reaches the app");
        for path in ["/one", "/two?x=1"] {
            tls.write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nAccept: application/json\r\n\r\n").as_bytes())
                .expect("request");
            let mut got = Vec::new();
            let mut b = [0u8; 1024];
            while !got.ends_with(b"\"}") {
                let n = tls.read(&mut b).expect("response");
                got.extend_from_slice(&b[..n]);
            }
            assert!(String::from_utf8_lossy(&got).contains(&format!(r#"{{"path":"{path}"}}"#)));
        }
        assert!(t.elapsed() >= Duration::from_millis(300), "latency still applies: {:?}", t.elapsed());
        let flows = settle(&r.proxy, 2);
        assert_eq!(flows.len(), 2, "{flows:?}");
        let f = &flows[1];
        assert_eq!(
            (f.method.as_str(), f.status, f.path.as_deref(), f.protocol.as_deref()),
            ("GET", Some(200), Some("/two?x=1"), Some("http/1.1"))
        );
        assert_eq!(
            (f.inspect.as_deref(), f.host.as_str(), f.url.as_deref()),
            (Some("decrypted"), "localhost", Some(&*format!("https://localhost:{port}/two?x=1")))
        );
        assert_eq!(f.content_type.as_deref(), Some("application/json"));
        assert!(f.request_headers.contains(&("Accept".to_owned(), "application/json".to_owned())));
        let body = f.response_body.as_ref().expect("body");
        assert_eq!((body.data.len(), body.truncated, f.response_body_size), (8, true, Some(19)), "cut at the limit");
        assert!(f.ttfb_ms.is_some());
        assert_eq!(r.proxy.flows()[1].response_body, None, "a listing leaves bodies out");
        std::fs::remove_dir_all(&r.dir).ok();
    }

    #[test]
    fn http2_streams_are_decrypted_as_requests() {
        let r = rig("h2", 1024, true);
        let port = serve(&r.origin, &[b"h2", b"http/1.1"]);
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"h2", b"http/1.1"]).expect("tls");
        assert_eq!(tls.conn.alpn_protocol(), Some(&b"h2"[..]));
        let mut out = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        out.extend(frame(4, 0, 0, &[]));
        out.extend(frame(
            1,
            0x5,
            1,
            &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", "/feed"), ("user-agent", "test")]),
        ));
        tls.write_all(&out).expect("request");
        let mut got = Vec::new();
        let mut b = [0u8; 1024];
        while !got.windows(11).any(|w| w == br#"{"h2":true}"#) {
            let n = tls.read(&mut b).expect("response");
            assert!(n > 0);
            got.extend_from_slice(&b[..n]);
        }
        let flows = settle(&r.proxy, 1);
        let f = &flows[0];
        assert_eq!((f.method.as_str(), f.path.as_deref(), f.status, f.protocol.as_deref()), ("GET", Some("/feed"), Some(200), Some("h2")));
        assert_eq!(f.request_headers, [("user-agent".to_owned(), "test".to_owned())]);
        assert_eq!(f.response_body.as_ref().map(|b| b.data.as_str()), Some(r#"{"h2":true}"#));
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// Turning inspection off ends a long-lived decrypted h2 session at once (the app sees it
    /// close), logs nothing more of it, drops the bodies kept, and the next tunnel isn't
    /// decrypted. Credential headers are redacted in a listing that doesn't reveal them.
    #[test]
    fn turning_inspection_off_ends_live_decrypted_sessions() {
        let r = rig("off", 1024, true);
        let port = serve(&r.origin, &[b"h2", b"http/1.1"]);
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"h2"]).expect("tls");
        let mut out = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        out.extend(frame(4, 0, 0, &[]));
        let req = block(&[(":method", "GET"), (":path", "/a"), (":authority", "localhost"), ("authorization", "Bearer s3cret")]);
        out.extend(frame(1, 0x5, 1, &req));
        tls.write_all(&out).expect("request");
        let mut got = Vec::new();
        let mut b = [0u8; 1024];
        while !got.windows(11).any(|w| w == br#"{"h2":true}"#) {
            let n = tls.read(&mut b).expect("response");
            got.extend_from_slice(&b[..n]);
        }
        let flows = settle(&r.proxy, 1);
        assert!(flows[0].request_headers.contains(&("authorization".to_owned(), "Bearer s3cret".to_owned())));
        let shown = flows[0].redacted();
        assert!(shown.request_headers.contains(&("authorization".to_owned(), crate::capture::REDACTED.to_owned())));
        assert!(shown.response_body.is_none() && !format!("{shown:?}").contains("s3cret"));
        assert_eq!(r.proxy.live_connections(), 2, "the session's two sockets");
        assert!(r.proxy.held_bytes() > 0);
        // Off, with the session still open: it ends, and its bodies go.
        r.proxy.set_inspector(None);
        let _ = tls.sock.set_read_timeout(Some(Duration::from_secs(5)));
        let t = Instant::now();
        let ended = loop {
            match tls.read(&mut b) {
                Ok(0) | Err(_) => break true,
                Ok(_) if t.elapsed() > Duration::from_secs(5) => break false,
                Ok(_) => {}
            }
        };
        assert!(ended && t.elapsed() < Duration::from_secs(4), "closed at once: {:?}", t.elapsed());
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(r.proxy.live_connections(), 0);
        let after = r.proxy.flows_since(0, true);
        assert_eq!(after.len(), 1, "nothing more logged: {after:?}");
        // What the log still holds is the flow's header lists (redacted), and nothing else.
        let lists = crate::hpack::list_size(&after[0].request_headers) + crate::hpack::list_size(&after[0].response_headers);
        assert!(after[0].response_body.is_none() && r.proxy.held_bytes() == lists, "bodies dropped: {} held", r.proxy.held_bytes());
        assert!(!r.proxy.inspecting() && r.proxy.pinned().is_empty(), "and the host isn't taken for pinned");
        std::fs::remove_dir_all(&r.dir).ok();
    }

    #[test]
    fn a_pinned_app_fails_once_then_its_host_passes_through() {
        let r = rig("pin", 1024, true);
        let port = serve(&r.origin, &[b"http/1.1"]);
        // The app trusts only the origin's CA (as a pinning app does): simee's certificate is refused.
        assert!(tunnel_tls(r.proxy.port, port, std::slice::from_ref(&r.origin.root), &[b"http/1.1"]).is_err());
        let flows = settle(&r.proxy, 1);
        assert_eq!(flows[0].inspect.as_deref(), Some("pinned"), "{:?}", flows[0]);
        assert!(flows[0].outcome.starts_with("failed: the app refused simee's certificate"));
        assert_eq!(r.proxy.pinned(), ["127.0.0.1"]);
        // The next tunnel to that host passes through: the app sees the origin's own certificate.
        let mut tls = tunnel_tls(r.proxy.port, port, std::slice::from_ref(&r.origin.root), &[b"http/1.1"]).expect("passes through");
        tls.write_all(b"GET /p HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").expect("request");
        let mut got = String::new();
        let _ = tls.read_to_string(&mut got);
        assert!(got.contains(r#"{"path":"/p"}"#), "{got}");
        drop(tls);
        let flows = settle(&r.proxy, 2);
        assert_eq!((flows[1].method.as_str(), flows[1].inspect.as_deref(), flows[1].status), ("CONNECT", Some("pinned"), None));
        std::fs::remove_dir_all(&r.dir).ok();
    }

    #[test]
    fn a_preconnect_closed_without_a_request_pins_nothing_and_a_later_request_is_decrypted() {
        let r = rig("preconnect", 1024, true);
        let port = serve(&r.origin, &[b"http/1.1"]);
        // Closed before any hello: the tunnel opens and the app goes away.
        let mut raw = TcpStream::connect(("127.0.0.1", r.proxy.port)).expect("proxy");
        raw.write_all(format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes()).expect("connect");
        let mut head = [0u8; 39];
        raw.read_exact(&mut head).expect("head");
        drop(raw);
        // Closed right after a finished handshake, with no data (Chrome's speculative preconnect).
        let tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("handshake");
        drop(tls);
        let flows = settle(&r.proxy, 2);
        assert_eq!(flows.len(), 2, "{flows:?}");
        assert!(r.proxy.pinned().is_empty(), "no alert, no pin: {:?}", r.proxy.pinned());
        // Another early close is still short of the threshold.
        drop(tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("handshake"));
        settle(&r.proxy, 3);
        assert!(r.proxy.pinned().is_empty());
        assert!(flows.iter().all(|f| f.inspect.as_deref() != Some("pinned")), "{flows:?}");
        // The next tunnel to the host is still decrypted and its request logged.
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("tls");
        tls.write_all(b"GET /later HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").expect("request");
        let mut got = String::new();
        let _ = tls.read_to_string(&mut got);
        assert!(got.contains(r#"{"path":"/later"}"#), "{got}");
        drop(tls);
        // The tunnel that carried a request logs the request, not a row of its own: four rows.
        let flows = settle(&r.proxy, 4);
        assert_eq!(flows.len(), 4, "{flows:?}");
        assert!(flows.iter().any(|f| f.path.as_deref() == Some("/later") && f.inspect.as_deref() == Some("decrypted")), "{flows:?}");
        // The request cleared the strikes: two more early closes still pin nothing.
        for _ in 0..2 {
            drop(tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("handshake"));
        }
        assert_eq!(settle(&r.proxy, 6).len(), 6);
        assert!(r.proxy.pinned().is_empty());
        std::fs::remove_dir_all(&r.dir).ok();
    }

    #[test]
    fn a_request_on_a_connection_still_open_clears_the_strikes() {
        let r = rig("keepalive", 1024, true);
        let port = serve(&r.origin, &[b"http/1.1"]);
        let preconnect = || drop(tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("handshake"));
        for n in 1..=2 {
            preconnect();
            settle(&r.proxy, n);
        }
        // A request is answered and its connection stays open, as a browser keeps it.
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("tls");
        tls.write_all(b"GET /kept HTTP/1.1\r\nHost: localhost\r\n\r\n").expect("request");
        let mut got = Vec::new();
        let mut b = [0u8; 1024];
        while !got.ends_with(b"\"}") {
            let n = tls.read(&mut b).expect("response");
            got.extend_from_slice(&b[..n]);
        }
        assert_eq!(settle(&r.proxy, 3).len(), 3);
        for n in 4..=5 {
            preconnect();
            assert_eq!(settle(&r.proxy, n).len(), n);
        }
        assert!(r.proxy.pinned().is_empty(), "two closes since a decrypted request: {:?}", r.proxy.pinned());
        drop(tls);
        std::fs::remove_dir_all(&r.dir).ok();
    }

    #[test]
    fn an_app_that_keeps_closing_right_after_the_handshake_is_pinned_after_a_few() {
        let r = rig("postpin", 1024, true);
        let port = serve(&r.origin, &[b"http/1.1"]);
        for n in 1..=3 {
            drop(tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("handshake"));
            settle(&r.proxy, n);
            assert_eq!(r.proxy.pinned().len(), usize::from(n == 3), "after {n}");
        }
        let flows = settle(&r.proxy, 3);
        assert_eq!(flows[2].inspect.as_deref(), Some("pinned"), "{:?}", flows[2]);
        // Now the host passes through: the app sees the origin's own certificate.
        let mut tls = tunnel_tls(r.proxy.port, port, std::slice::from_ref(&r.origin.root), &[b"http/1.1"]).expect("passes through");
        tls.write_all(b"GET /p HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").expect("request");
        let mut got = String::new();
        let _ = tls.read_to_string(&mut got);
        assert!(got.contains(r#"{"path":"/p"}"#), "{got}");
        std::fs::remove_dir_all(&r.dir).ok();
    }

    #[test]
    fn an_origin_simee_cant_verify_and_traffic_that_isnt_tls_pass_through() {
        // simee trusts no root here, so the origin can't be verified: the app sees the origin's
        // real certificate, and decides for itself (it trusts the origin's CA, so it proceeds).
        let r = rig("verify", 1024, false);
        let port = serve(&r.origin, &[b"http/1.1"]);
        let mut tls = tunnel_tls(r.proxy.port, port, std::slice::from_ref(&r.origin.root), &[b"http/1.1"]).expect("passes through");
        tls.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").expect("request");
        let mut got = String::new();
        let _ = tls.read_to_string(&mut got);
        assert!(got.contains("200 OK"));
        drop(tls);
        let flows = settle(&r.proxy, 1);
        assert_eq!(flows[0].inspect.as_deref(), Some("passthrough"));
        assert!(flows[0].inspect_note.as_deref().is_some_and(|n| n.starts_with("the origin's TLS failed")), "{:?}", flows[0]);
        assert!(r.proxy.pinned().is_empty());
        // Plain bytes in a tunnel aren't TLS: passed through to an echo origin.
        let echo = TcpListener::bind("127.0.0.1:0").expect("echo");
        let echo_port = echo.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            if let Some(Ok(mut s)) = echo.incoming().next() {
                let mut b = [0u8; 5];
                if s.read_exact(&mut b).is_ok() {
                    let _ = s.write_all(&b);
                }
            }
        });
        let mut c = TcpStream::connect(("127.0.0.1", r.proxy.port)).expect("proxy");
        c.write_all(format!("CONNECT 127.0.0.1:{echo_port} HTTP/1.1\r\n\r\nhello").as_bytes()).expect("connect");
        let mut head = [0u8; 39];
        c.read_exact(&mut head).expect("head");
        let mut back = [0u8; 5];
        c.read_exact(&mut back).expect("echo");
        assert_eq!(&back, b"hello");
        drop(c);
        let flows = settle(&r.proxy, 2);
        assert_eq!((flows[1].inspect.as_deref(), flows[1].inspect_note.as_deref()), (Some("passthrough"), Some("not TLS")));
        std::fs::remove_dir_all(&r.dir).ok();
    }

    #[test]
    fn plain_http_requests_are_logged_one_by_one_while_inspecting() {
        let r = rig("plain", 1024, true);
        let origin = TcpListener::bind("127.0.0.1:0").expect("origin");
        let origin_port = origin.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            if let Some(Ok(mut s)) = origin.incoming().next() {
                h1_origin(&mut s);
            }
        });
        let mut c = TcpStream::connect(("127.0.0.1", r.proxy.port)).expect("proxy");
        for path in ["/a", "/b"] {
            c.write_all(format!("GET http://127.0.0.1:{origin_port}{path} HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\n\r\n").as_bytes())
                .expect("request");
            let mut got = Vec::new();
            let mut b = [0u8; 1024];
            while !got.ends_with(b"\"}") {
                let n = c.read(&mut b).expect("response");
                got.extend_from_slice(&b[..n]);
            }
        }
        drop(c);
        let flows = settle(&r.proxy, 2);
        assert_eq!(flows.len(), 2);
        assert_eq!((flows[0].path.as_deref(), flows[0].inspect.as_deref(), flows[0].status), (Some("/a"), Some("plain"), Some(200)));
        assert_eq!(flows[1].url.as_deref(), Some(&*format!("http://127.0.0.1:{origin_port}/b")));
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// WebSocket frames over a decrypted tunnel (`wss://`): the app gets the origin's bytes as the
    /// origin sent them, and the flow, logged at the upgrade, holds both ways' frames while it is open and after.
    #[test]
    fn websocket_frames_are_logged_over_a_decrypted_tunnel() {
        let r = rig("wss", 1024, true);
        let port = serve_with(&r.origin, &[b"http/1.1"], Serve::WebSocket);
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("tls");
        let key = [9u8, 8, 7, 6];
        let mut frame = vec![0x81, 0x87];
        frame.extend(key);
        frame.extend(b"ping-me".iter().enumerate().map(|(i, b)| b ^ key[i % 4]));
        let request = b"GET /socket HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n";
        tls.write_all(request).expect("upgrade");
        let mut got = read_until(&mut tls, |g| has(g, b"\r\n\r\n"));
        tls.write_all(&frame).expect("first frame");
        got.extend(read_until(&mut tls, |g| g.ends_with(WS_ANSWER)));
        let mut sent = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n".to_vec();
        sent.extend_from_slice(WS_ANSWER);
        assert_eq!(got, sent, "the relay passes the origin's bytes through unchanged");
        // The flow is there, with its frames, before the socket closes.
        let until = Instant::now() + Duration::from_secs(10);
        let open = loop {
            let flows = r.proxy.flows_since(0, true);
            if let Some(f) = flows.into_iter().find(|f| f.status == Some(101) && f.ws_frames.len() == 3) {
                break f;
            }
            assert!(Instant::now() < until, "no frames while open: {:?}", r.proxy.flows_since(0, false));
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(open.ws_open);
        drop(tls);
        let flows = finished(&r);
        let f = flows.iter().find(|f| f.status == Some(101)).expect("the upgrade's flow");
        let seen: Vec<(&str, &str, Option<&str>)> =
            f.ws_frames.iter().map(|w| (w.dir.as_str(), w.opcode.as_str(), w.body.as_ref().map(|b| b.data.as_str()))).collect();
        assert_eq!(seen, [("up", "text", Some("ping-me")), ("down", "text", Some("pong-me")), ("down", "close", None)]);
        assert_eq!(f.ws_frames[2].close_code, Some(1000));
        assert_eq!((f.path.as_deref(), f.inspect.as_deref(), f.ws_open), (Some("/socket"), Some("decrypted"), false));
        // A listing without bodies keeps the frames' shape and leaves their payloads out.
        let listed = r.proxy.flows_since(0, false);
        let l = listed.iter().find(|f| f.status == Some(101)).expect("listed");
        assert!(l.ws_frames.len() == 3 && l.ws_frames.iter().all(|w| w.body.is_none()));
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// Writes mock rules beside the rig and points its proxy at them.
    fn mocks(r: &Rig, rules: serde_json::Value) {
        let path = r.dir.join("mocks.json");
        std::fs::write(&path, rules.to_string()).expect("mocks");
        r.proxy.set_mocks(Some(path)).expect("rules");
    }

    /// Reads from `tls` until `done` says what came is enough.
    fn read_until(tls: &mut impl Read, done: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        let mut got = Vec::new();
        let mut b = [0u8; 4096];
        while !done(&got) {
            let n = tls.read(&mut b).expect("read");
            assert!(n > 0, "closed early: {}", String::from_utf8_lossy(&got));
            got.extend_from_slice(&b[..n]);
        }
        got
    }

    fn has(got: &[u8], what: &[u8]) -> bool {
        got.windows(what.len()).any(|w| w == what)
    }

    /// #708: over decrypted HTTP/1.1 a rule answers without the origin, another rewrites the
    /// origin's answer, and the rest pass; each flow says which rule decided it.
    #[test]
    fn mock_rules_answer_and_rewrite_decrypted_http1() {
        let r = rig("mock-h1", 1024, true);
        let port = serve(&r.origin, &[b"http/1.1"]);
        mocks(
            &r,
            serde_json::json!([
                {"id": "gone", "match": {"path": "/mocked"}, "respond": {"status": 404, "body": "nope"}},
                {"id": "rw", "match": {"path": "/rewritten"}, "rewrite_response": {"set_headers": [["x-rw", "1"]], "body": "changed"}},
            ]),
        );
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("tls");
        tls.write_all(b"GET /mocked HTTP/1.1\r\nHost: localhost\r\n\r\n").expect("request");
        let got = read_until(&mut tls, |g| g.ends_with(b"nope"));
        assert!(has(&got, b"HTTP/1.1 404 Not Found\r\n"), "{}", String::from_utf8_lossy(&got));
        tls.write_all(b"GET /rewritten HTTP/1.1\r\nHost: localhost\r\n\r\n").expect("request");
        let got = read_until(&mut tls, |g| g.ends_with(b"changed"));
        assert!(has(&got, b"x-rw: 1\r\n") && has(&got, b"content-length: 7\r\n"), "{}", String::from_utf8_lossy(&got));
        tls.write_all(b"GET /plain HTTP/1.1\r\nHost: localhost\r\n\r\n").expect("request");
        read_until(&mut tls, |g| has(g, br#"{"path":"/plain"}"#));
        let flows = settle(&r.proxy, 3);
        let seen: Vec<_> = flows.iter().map(|f| (f.path.as_deref(), f.status, f.mocked.as_deref())).collect();
        assert_eq!(
            seen,
            [(Some("/mocked"), Some(404), Some("gone")), (Some("/rewritten"), Some(200), Some("rw")), (Some("/plain"), Some(200), None)]
        );
        assert_eq!(flows[1].response_body.as_ref().map(|b| b.data.as_str()), Some("changed"), "the log shows what the app got");
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #4769: a `fail: tls` rule ends the handshake with an alert, once; the next one succeeds, and
    /// a `limit` lets a request rule's host answer again.
    #[test]
    fn a_failed_handshake_and_a_spent_rule_let_the_next_call_through() {
        let r = rig("mock-fail", 1024, true);
        let port = serve(&r.origin, &[b"http/1.1"]);
        mocks(
            &r,
            serde_json::json!([
                {"id": "hs", "match": {"host": "127.0.0.1"}, "fail": "tls", "limit": 1},
                {"id": "once", "respond": {"status": 503, "body": "down"}, "limit": 1},
            ]),
        );
        let Err(why) = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]) else { panic!("the handshake went through") };
        let why = why.to_string();
        assert!(why.contains("HandshakeFailure"), "{why}");
        assert!(tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).is_err(), "the call's own retry");
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("the next handshake");
        tls.write_all(b"GET /a HTTP/1.1\r\nHost: localhost\r\n\r\n").expect("request");
        read_until(&mut tls, |g| g.ends_with(b"down"));
        tls.write_all(b"GET /b HTTP/1.1\r\nHost: localhost\r\n\r\n").expect("request");
        read_until(&mut tls, |g| has(g, br#"{"path":"/b"}"#));
        let seen: Vec<_> = settle(&r.proxy, 4).iter().map(|f| (f.status, f.mocked.clone())).collect();
        assert_eq!(seen, [(None, Some("hs".into())), (None, Some("hs".into())), (Some(503), Some("once".into())), (Some(200), None)]);
        assert_eq!(r.proxy.mocks().0.hits(), [("hs", 1, true), ("once", 1, true)]);
        // Android's way: a certificate nobody trusts, and no retry to allow for.
        let ins = Inspector::with_roots(r.ca.clone(), 1024, RootCertStore::empty()).failing_untrusted(true);
        r.proxy.set_inspector(Some(Arc::new(ins)));
        mocks(&r, serde_json::json!([{"id": "hs", "fail": "tls", "limit": 1}]));
        let Err(why) = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]) else { panic!("the handshake went through") };
        assert!(why.to_string().contains("certificate"), "{why}");
        assert_eq!(r.proxy.mocks().0.hits(), [("hs", 1, true)]);
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #708: over decrypted HTTP/2 a delayed answer holds only its own stream, the origin answers
    /// the other, and the answered stream is logged as mocked.
    #[test]
    fn mock_rules_answer_decrypted_http2_streams() {
        let r = rig("mock-h2", 1024, true);
        let port = serve(&r.origin, &[b"h2", b"http/1.1"]);
        mocks(&r, serde_json::json!([{"id": "slow", "match": {"path": "/slow"}, "delay_ms": 300, "respond": {"body": {"mock": 1}}}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"h2"]).expect("tls");
        let mut out = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        out.extend(frame(4, 0, 0, &[]));
        out.extend(frame(1, 0x5, 1, &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", "/slow")])));
        out.extend(frame(1, 0x5, 3, &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", "/feed")])));
        let t = Instant::now();
        tls.write_all(&out).expect("request");
        let got = read_until(&mut tls, |g| has(g, br#"{"h2":true}"#) && has(g, br#"{"mock":1}"#));
        assert!(t.elapsed() >= Duration::from_millis(300), "the answer waited its delay");
        let at = |w: &[u8]| got.windows(w.len()).position(|x| x == w).unwrap_or(usize::MAX);
        assert!(at(br#"{"h2":true}"#) < at(br#"{"mock":1}"#), "the origin's stream wasn't held");
        let flows = settle(&r.proxy, 2);
        let mut seen: Vec<_> = flows.iter().map(|f| (f.path.clone(), f.status, f.mocked.clone())).collect();
        seen.sort();
        assert_eq!(seen, [(Some("/feed".into()), Some(200), None), (Some("/slow".into()), Some(200), Some("slow".into()))]);
        let slow = flows.iter().find(|f| f.mocked.is_some()).expect("mocked");
        assert_eq!(slow.content_type.as_deref(), Some("application/json"));
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #1811: curl and Safari send their request with the preface and expect the server's
    /// SETTINGS as the first frame back. An answer simee has before the origin's preface waits
    /// for it.
    #[test]
    fn a_mock_answer_follows_the_origins_preface() {
        let r = rig("mock-h2-preface", 1024, true);
        let port = serve_with(&r.origin, &[b"h2"], Serve::LatePreface);
        mocks(&r, serde_json::json!([{"id": "m", "match": {"path": "/anything/*"}, "respond": {"status": 200, "body": "mocked"}}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"h2"]).expect("tls");
        let mut out = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        out.extend(frame(4, 0, 0, &[]));
        out.extend(frame(
            1,
            0x5,
            1,
            &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", "/anything/z")]),
        ));
        tls.write_all(&out).expect("request");
        let got = read_until(&mut tls, |g| has(g, b"mocked"));
        assert_eq!(&got[3..5], [4, 0], "the first frame is the server's SETTINGS: {got:?}");
        assert_eq!(&got[5..9], [0, 0, 0, 0]);
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #708: plain HTTP through the proxy meets the rules too, and new rules close connections
    /// open before them so the app's next requests meet them.
    #[test]
    fn mock_rules_answer_plain_http_and_close_older_connections() {
        let r = rig("mock-plain", 1024, true);
        let origin = TcpListener::bind("127.0.0.1:0").expect("origin");
        let origin_port = origin.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for mut s in origin.incoming().flatten() {
                std::thread::spawn(move || h1_origin(&mut s));
            }
        });
        let get = |c: &mut TcpStream, path: &str, end: &[u8]| {
            c.write_all(format!("GET http://127.0.0.1:{origin_port}{path} HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\n\r\n").as_bytes())
                .expect("request");
            read_until(c, |g| g.ends_with(end))
        };
        let mut old = TcpStream::connect(("127.0.0.1", r.proxy.port)).expect("proxy");
        get(&mut old, "/before", b"\"}");
        mocks(&r, serde_json::json!([{"id": "p", "match": {"method": "GET", "path": "/m*"}, "respond": {"status": 503}}]));
        let mut b = [0u8; 16];
        let _ = old.set_read_timeout(Some(Duration::from_secs(5)));
        assert!(matches!(old.read(&mut b), Ok(0) | Err(_)), "the connection from before the rules closed");
        let mut c = TcpStream::connect(("127.0.0.1", r.proxy.port)).expect("proxy");
        let got = get(&mut c, "/mock", b"content-length: 0\r\n\r\n");
        assert!(got.starts_with(b"HTTP/1.1 503 Service Unavailable\r\n"));
        get(&mut c, "/other", b"\"}");
        drop(c);
        let flows = settle(&r.proxy, 3);
        let tail: Vec<_> =
            flows[flows.len() - 2..].iter().map(|f| (f.path.as_deref(), f.status, f.mocked.as_deref(), f.inspect.as_deref())).collect();
        assert_eq!(tail, [(Some("/mock"), Some(503), Some("p"), Some("plain")), (Some("/other"), Some(200), None, Some("plain"))]);
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// A plain origin that keeps each request line it gets and answers `{"origin":name,"path":…}`.
    fn named_origin(name: &'static str) -> (u16, Arc<Mutex<Vec<String>>>) {
        let l = TcpListener::bind("127.0.0.1:0").expect("origin");
        let port = l.local_addr().expect("addr").port();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let kept = seen.clone();
        std::thread::spawn(move || {
            for mut s in l.incoming().flatten() {
                let kept = kept.clone();
                std::thread::spawn(move || {
                    let mut got = Vec::new();
                    let mut b = [0u8; 4096];
                    loop {
                        while let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&got[..end]).into_owned();
                            got.drain(..end + 4);
                            let line = head.split("\r\n").next().unwrap_or_default().to_owned();
                            let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
                            kept.lock().expect("seen").push(line);
                            let body = format!(r#"{{"origin":"{name}","path":"{path}"}}"#);
                            let reply = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                            if s.write_all(reply.as_bytes()).is_err() {
                                return;
                            }
                        }
                        match s.read(&mut b) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => got.extend_from_slice(&b[..n]),
                        }
                    }
                });
            }
        });
        (port, seen)
    }

    fn plain_get(port: u16, path: &str) -> String {
        format!("GET http://127.0.0.1:{port}{path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")
    }

    /// #1823: while inspecting, plain requests to two origins on one kept-alive connection reach
    /// their own origins in origin form, and each flow's URL names the origin it went to.
    #[test]
    fn plain_requests_to_two_origins_on_one_connection_while_inspecting() {
        let r = rig("plain-two", 1024, true);
        let (a, a_seen) = named_origin("a");
        let (b, b_seen) = named_origin("b");
        let mut c = TcpStream::connect(("127.0.0.1", r.proxy.port)).expect("proxy");
        c.write_all(format!("{}{}", plain_get(a, "/one"), plain_get(b, "/two")).as_bytes()).expect("requests");
        let got = read_until(&mut c, |g| has(g, br#""path":"/two"}"#));
        assert!(
            has(&got, br#"{"origin":"a","path":"/one"}"#) && has(&got, br#"{"origin":"b","path":"/two"}"#),
            "{}",
            String::from_utf8_lossy(&got)
        );
        drop(c);
        assert_eq!(*a_seen.lock().expect("a"), ["GET /one HTTP/1.1"]);
        assert_eq!(*b_seen.lock().expect("b"), ["GET /two HTTP/1.1"]);
        let flows = settle(&r.proxy, 2);
        let urls: Vec<_> = flows.iter().map(|f| (f.url.clone(), f.port, f.status)).collect();
        assert_eq!(
            urls,
            [(Some(format!("http://127.0.0.1:{a}/one")), a, Some(200)), (Some(format!("http://127.0.0.1:{b}/two")), b, Some(200))]
        );
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #1823: a `Host` that names another host than the absolute URI is rewritten to the URI's
    /// authority, so the flow logs the origin the request went to.
    #[test]
    fn a_plain_flow_names_the_uri_authority_not_a_stray_host() {
        let r = rig("plain-host", 1024, true);
        let (a, a_seen) = named_origin("a");
        let mut c = TcpStream::connect(("127.0.0.1", r.proxy.port)).expect("proxy");
        c.write_all(format!("GET http://127.0.0.1:{a}/h HTTP/1.1\r\nHost: elsewhere.test\r\n\r\n").as_bytes()).expect("request");
        read_until(&mut c, |g| has(g, br#""path":"/h"}"#));
        drop(c);
        assert_eq!(*a_seen.lock().expect("a"), ["GET /h HTTP/1.1"]);
        let flows = settle(&r.proxy, 1);
        assert_eq!((flows[0].host.as_str(), flows[0].url.clone()), ("127.0.0.1", Some(format!("http://127.0.0.1:{a}/h"))));
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #1823: a mock rule that matches only the second request answers it, and the requests on
    /// either side still reach the origins they name; each flow says where it went.
    #[test]
    fn a_mock_rule_for_the_second_origin_on_one_plain_connection() {
        let r = rig("plain-mock-two", 1024, true);
        let (a, a_seen) = named_origin("a");
        let (b, b_seen) = named_origin("b");
        mocks(&r, serde_json::json!([{"id": "m", "match": {"path": "/two"}, "respond": {"status": 404, "body": "nope"}}]));
        let mut c = TcpStream::connect(("127.0.0.1", r.proxy.port)).expect("proxy");
        c.write_all(format!("{}{}{}", plain_get(a, "/one"), plain_get(b, "/two"), plain_get(b, "/three")).as_bytes()).expect("requests");
        let got = read_until(&mut c, |g| has(g, br#""path":"/three"}"#));
        let at = |w: &[u8]| got.windows(w.len()).position(|x| x == w).unwrap_or(usize::MAX);
        assert!(
            at(br#"{"origin":"a","path":"/one"}"#) < at(b"HTTP/1.1 404 Not Found")
                && at(b"nope") < at(br#"{"origin":"b","path":"/three"}"#),
            "{}",
            String::from_utf8_lossy(&got)
        );
        drop(c);
        assert_eq!(*a_seen.lock().expect("a"), ["GET /one HTTP/1.1"]);
        assert_eq!(*b_seen.lock().expect("b"), ["GET /three HTTP/1.1"], "the mocked request never reached the origin");
        let flows = settle(&r.proxy, 3);
        let seen: Vec<_> = flows.iter().map(|f| (f.url.clone(), f.port, f.status, f.mocked.as_deref())).collect();
        assert_eq!(
            seen,
            [
                (Some(format!("http://127.0.0.1:{a}/one")), a, Some(200), None),
                (Some(format!("http://127.0.0.1:{b}/two")), b, Some(404), Some("m")),
                (Some(format!("http://127.0.0.1:{b}/three")), b, Some(200), None),
            ]
        );
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #1140: an origin that closes the connection while a rule's delay holds an answer doesn't
    /// take the answer from the app: the relay keeps the device side open for it, over decrypted
    /// HTTP/2 (a timer sends it) and HTTP/1.1 (the request's thread waits). Without the relay's
    /// `settle()` the app sees the close first.
    #[test]
    fn a_delayed_mock_answer_outlives_an_origin_that_closes() {
        for (alpn, tag) in [(&b"h2"[..], "h2"), (&b"http/1.1"[..], "h1")] {
            let r = rig(&format!("mock-late-{tag}"), 1024, true);
            let port = serve_with(&r.origin, &[alpn], Serve::IdleClose);
            mocks(&r, serde_json::json!([{"id": "slow", "match": {"path": "/slow"}, "delay_ms": 400, "respond": {"body": {"mock": 1}}}]));
            let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[alpn]).expect("tls");
            if alpn == b"h2" {
                let mut out = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
                out.extend(frame(4, 0, 0, &[]));
                out.extend(frame(
                    1,
                    0x5,
                    1,
                    &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", "/slow")]),
                ));
                tls.write_all(&out).expect("request");
            } else {
                tls.write_all(b"GET /slow HTTP/1.1\r\nHost: localhost\r\n\r\n").expect("request");
            }
            let got = read_until(&mut tls, |g| has(g, br#"{"mock":1}"#));
            assert!(has(&got, br#"{"mock":1}"#), "{tag}");
            std::fs::remove_dir_all(&r.dir).ok();
        }
    }

    /// #1140: the same for plain HTTP through the proxy (`crate::plain`).
    #[test]
    fn a_delayed_mock_answer_outlives_a_plain_origin_that_closes() {
        let r = rig("mock-late-plain", 1024, true);
        let origin = TcpListener::bind("127.0.0.1:0").expect("origin");
        let origin_port = origin.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for s in origin.incoming().flatten() {
                std::thread::sleep(Duration::from_millis(150));
                drop(s);
            }
        });
        mocks(&r, serde_json::json!([{"id": "slow", "match": {"path": "/slow"}, "delay_ms": 400, "respond": {"body": "late"}}]));
        let mut c = TcpStream::connect(("127.0.0.1", r.proxy.port)).expect("proxy");
        c.write_all(format!("GET http://127.0.0.1:{origin_port}/slow HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\n\r\n").as_bytes())
            .expect("request");
        let got = read_until(&mut c, |g| g.ends_with(b"late"));
        assert!(got.starts_with(b"HTTP/1.1 200 OK\r\n"), "{}", String::from_utf8_lossy(&got));
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// Sets breakpoints on the rig's proxy.
    fn breakpoints(r: &Rig, rules: serde_json::Value) {
        let list = serde_json::from_value(rules).expect("breakpoints");
        r.proxy.set_breakpoints(crate::breakpoint::Breakpoints::new(list).expect("checked"));
    }

    /// Waits until `n` exchanges are held.
    fn wait_held(r: &Rig, n: usize) -> Vec<Arc<crate::breakpoint::Hold>> {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let held = r.proxy.paused();
            if held.len() == n {
                return held;
            }
            assert!(Instant::now() < until, "{} held, wanted {n}", held.len());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn edit(v: serde_json::Value) -> Option<crate::breakpoint::Edit> {
        Some(serde_json::from_value(v).expect("edit"))
    }

    /// #709: over decrypted HTTP/1.1 a request breakpoint holds the request away from the origin
    /// until it is released, and the origin answers the edited request.
    #[test]
    fn a_request_breakpoint_holds_decrypted_http1_until_released_with_an_edit() {
        let r = rig("bp-req-h1", 1024, true);
        let port = serve(&r.origin, &[b"http/1.1"]);
        breakpoints(&r, serde_json::json!([{"id": "pay", "match": {"path": "/pay"}}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("tls");
        tls.write_all(b"GET /pay HTTP/1.1\r\nHost: localhost\r\n\r\n").expect("request");
        let held = wait_held(&r, 1);
        assert_eq!(
            (held[0].stage, held[0].method.as_str(), held[0].target.as_str(), held[0].host.as_str()),
            (crate::breakpoint::Stage::Request, "GET", "/pay", "localhost")
        );
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(r.proxy.paused().len(), 1, "still held: nothing went to the origin");
        r.proxy.release(&held[0].id, edit(serde_json::json!({"rewrite_request": {"path": "/edited"}}))).expect("release");
        let got = read_until(&mut tls, |g| has(g, br#"{"path":"/edited"}"#));
        assert!(has(&got, b"HTTP/1.1 200 OK"), "{}", String::from_utf8_lossy(&got));
        let flows = settle(&r.proxy, 1);
        assert_eq!(flows[0].mocked.as_deref(), Some("bp:pay"));
        assert!(
            flows[0].breakpoint.as_deref().is_some_and(|b| b.contains("`pay`") && b.contains("then edited")),
            "{:?}",
            flows[0].breakpoint
        );
        assert!(r.proxy.paused().is_empty());
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #709: a hold nobody releases ends at its timeout and the request goes on as it was, and the
    /// flow says so.
    #[test]
    fn a_forgotten_breakpoint_times_out_and_the_request_goes_on_unchanged() {
        let r = rig("bp-timeout", 1024, true);
        let port = serve(&r.origin, &[b"http/1.1"]);
        breakpoints(&r, serde_json::json!([{"id": "forgot", "timeout_ms": 400}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("tls");
        let t = Instant::now();
        tls.write_all(b"GET /late HTTP/1.1\r\nHost: localhost\r\n\r\n").expect("request");
        read_until(&mut tls, |g| has(g, br#"{"path":"/late"}"#));
        assert!(t.elapsed() >= Duration::from_millis(400), "held for its timeout: {:?}", t.elapsed());
        let flows = settle(&r.proxy, 1);
        assert!(flows[0].breakpoint.as_deref().is_some_and(|b| b.contains("timeout ran out")), "{:?}", flows[0].breakpoint);
        assert_eq!(flows[0].mocked, None, "nothing was edited");
        assert!(r.proxy.paused().is_empty());
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #709: a response breakpoint holds the origin's answer, and the app gets the edited one.
    #[test]
    fn a_response_breakpoint_holds_decrypted_http1_and_the_app_gets_the_edit() {
        let r = rig("bp-resp-h1", 1024, true);
        let port = serve(&r.origin, &[b"http/1.1"]);
        breakpoints(&r, serde_json::json!([{"id": "me", "on": "response", "match": {"path": "/me"}}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("tls");
        tls.write_all(b"GET /me HTTP/1.1\r\nHost: localhost\r\n\r\n").expect("request");
        let held = wait_held(&r, 1);
        assert_eq!((held[0].stage, held[0].status), (crate::breakpoint::Stage::Response, Some(200)));
        r.proxy.release(&held[0].id, edit(serde_json::json!({"rewrite_response": {"status": 418, "body": "swapped"}}))).expect("release");
        let got = read_until(&mut tls, |g| g.ends_with(b"swapped"));
        assert!(has(&got, b"HTTP/1.1 418"), "{}", String::from_utf8_lossy(&got));
        let flows = settle(&r.proxy, 1);
        assert_eq!(flows[0].response_body.as_ref().map(|b| b.data.as_str()), Some("swapped"));
        assert!(flows[0].breakpoint.as_deref().is_some_and(|b| b.contains("then edited")));
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #709: over decrypted HTTP/2 a response breakpoint holds one stream while another goes on.
    #[test]
    fn a_response_breakpoint_holds_one_http2_stream_while_another_goes_on() {
        let r = rig("bp-resp-h2", 1024, true);
        let port = serve(&r.origin, &[b"h2", b"http/1.1"]);
        breakpoints(&r, serde_json::json!([{"id": "slow", "on": "response", "match": {"path": "/slow"}}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"h2"]).expect("tls");
        let mut out = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        out.extend(frame(4, 0, 0, &[]));
        out.extend(frame(1, 0x5, 1, &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", "/slow")])));
        out.extend(frame(1, 0x5, 3, &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", "/feed")])));
        tls.write_all(&out).expect("request");
        let held = wait_held(&r, 1);
        assert_eq!((held[0].key, held[0].stage), (1, crate::breakpoint::Stage::Response));
        let got = read_until(&mut tls, |g| has(g, br#"{"h2":true}"#));
        assert!(has(&got, br#"{"h2":true}"#), "the other stream's response came while stream 1 was held");
        r.proxy.release(&held[0].id, edit(serde_json::json!({"rewrite_response": {"body": "swapped"}}))).expect("release");
        let got = read_until(&mut tls, |g| has(g, b"swapped"));
        assert!(has(&got, b"swapped"));
        let flows = settle(&r.proxy, 2);
        let slow = flows.iter().find(|f| f.path.as_deref() == Some("/slow")).expect("slow");
        assert!(slow.breakpoint.as_deref().is_some_and(|b| b.contains("then edited")), "{:?}", slow.breakpoint);
        let feed = flows.iter().find(|f| f.path.as_deref() == Some("/feed")).expect("feed");
        assert_eq!(feed.breakpoint, None);
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #709: over decrypted HTTP/2 a request breakpoint holds the request, and one that is
    /// forgotten is released at its timeout without anyone's call.
    #[test]
    fn a_request_breakpoint_on_http2_is_released_by_its_timeout() {
        let r = rig("bp-req-h2", 1024, true);
        let port = serve(&r.origin, &[b"h2", b"http/1.1"]);
        breakpoints(&r, serde_json::json!([{"id": "held", "match": {"path": "/held"}, "timeout_ms": 400}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"h2"]).expect("tls");
        let mut out = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        out.extend(frame(4, 0, 0, &[]));
        out.extend(frame(1, 0x5, 1, &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", "/held")])));
        let t = Instant::now();
        tls.write_all(&out).expect("request");
        read_until(&mut tls, |g| has(g, br#"{"h2":true}"#));
        assert!(t.elapsed() >= Duration::from_millis(400), "held until its timeout: {:?}", t.elapsed());
        let flows = settle(&r.proxy, 1);
        assert!(flows[0].breakpoint.as_deref().is_some_and(|b| b.contains("timeout ran out")), "{:?}", flows[0].breakpoint);
        assert!(r.proxy.paused().is_empty());
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #709: plain HTTP through the proxy meets breakpoints too, and clearing them lets go of
    /// what is held.
    #[test]
    fn breakpoints_hold_plain_http_and_clearing_them_lets_go() {
        let r = rig("bp-plain", 1024, true);
        let origin = TcpListener::bind("127.0.0.1:0").expect("origin");
        let origin_port = origin.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for mut s in origin.incoming().flatten() {
                std::thread::spawn(move || h1_origin(&mut s));
            }
        });
        breakpoints(&r, serde_json::json!([{"id": "p"}]));
        let mut c = TcpStream::connect(("127.0.0.1", r.proxy.port)).expect("proxy");
        c.write_all(format!("GET http://127.0.0.1:{origin_port}/plain HTTP/1.1\r\nHost: 127.0.0.1:{origin_port}\r\n\r\n").as_bytes())
            .expect("request");
        wait_held(&r, 1);
        r.proxy.set_breakpoints(crate::breakpoint::Breakpoints::default());
        let got = read_until(&mut c, |g| g.ends_with(b"\"}"));
        assert!(has(&got, br#"{"path":"/plain"}"#));
        drop(c);
        let flows = settle(&r.proxy, 1);
        assert!(flows[0].breakpoint.as_deref().is_some_and(|b| b.contains("breakpoints changed")), "{:?}", flows[0].breakpoint);
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #709: clearing the breakpoints reaches connections already open: over HTTP/2, the next
    /// request on the same connection isn't held.
    #[test]
    fn clearing_breakpoints_reaches_an_open_http2_connection() {
        let r = rig("bp-clear-h2", 1024, true);
        let port = serve(&r.origin, &[b"h2", b"http/1.1"]);
        breakpoints(&r, serde_json::json!([{"id": "all", "timeout_ms": 60000}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"h2"]).expect("tls");
        let mut out = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        out.extend(frame(4, 0, 0, &[]));
        out.extend(frame(1, 0x5, 1, &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", "/held")])));
        tls.write_all(&out).expect("request");
        wait_held(&r, 1);
        breakpoints(&r, serde_json::json!([]));
        // What was held goes on as it was, and the connection is still open for the next request.
        read_until(&mut tls, |g| has(g, br#"{"h2":true}"#));
        assert!(r.proxy.paused().is_empty());
        let next = frame(1, 0x5, 3, &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", "/next")]));
        tls.write_all(&next).expect("next");
        let got = read_until(&mut tls, |g| has(g, br#"{"h2":true}"#));
        assert!(has(&got, br#"{"h2":true}"#));
        assert!(r.proxy.paused().is_empty(), "the next request was not held by the cleared rules");
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #709: over HTTP/2 a request held behind one the timer thread just released can be released
    /// at once, not only at its own timeout.
    #[test]
    fn a_request_held_behind_a_released_one_can_be_released_too() {
        let r = rig("bp-chain-h2", 1024, true);
        let port = serve(&r.origin, &[b"h2", b"http/1.1"]);
        breakpoints(&r, serde_json::json!([{"id": "all", "timeout_ms": 60000}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"h2"]).expect("tls");
        let mut out = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        out.extend(frame(4, 0, 0, &[]));
        for (id, path) in [(1, "/a"), (3, "/b")] {
            out.extend(frame(
                1,
                0x5,
                id,
                &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", path)]),
            ));
        }
        tls.write_all(&out).expect("requests");
        let first = wait_held(&r, 1);
        assert_eq!(first[0].key, 1);
        let t = Instant::now();
        r.proxy.release(&first[0].id, None).expect("release first");
        // The second is held once the first is out; it is the timer thread that registered it.
        let until = Instant::now() + Duration::from_secs(10);
        let second = loop {
            let held = r.proxy.paused();
            if let Some(h) = held.iter().find(|h| h.key == 3) {
                break h.clone();
            }
            assert!(Instant::now() < until, "stream 3 was never held");
            std::thread::sleep(Duration::from_millis(10));
        };
        r.proxy.release(&second.id, None).expect("release second");
        read_until(&mut tls, |g| g.windows(11).filter(|w| *w == br#"{"h2":true}"#.as_slice()).count() >= 2);
        assert!(t.elapsed() < Duration::from_secs(20), "released at once, not at its 60 s timeout: {:?}", t.elapsed());
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// Waits until nothing is held, well before any hold's own timeout.
    fn wait_unheld(r: &Rig) {
        let until = Instant::now() + Duration::from_secs(10);
        while !r.proxy.paused().is_empty() {
            assert!(Instant::now() < until, "still held: {:?}", r.proxy.paused());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// #1824: over decrypted HTTP/2 a held request whose stream the app resets leaves
    /// `network_paused` at once, its release says the app is gone, and its flow says it went away
    /// while held; the request held after it on the same connection still releases normally.
    #[test]
    fn a_held_http2_request_whose_stream_the_app_resets_leaves_the_paused_list() {
        let r = rig("bp-reset-h2", 1024, true);
        let port = serve(&r.origin, &[b"h2", b"http/1.1"]);
        breakpoints(&r, serde_json::json!([{"id": "all", "timeout_ms": 60000}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"h2"]).expect("tls");
        let mut out = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        out.extend(frame(4, 0, 0, &[]));
        out.extend(frame(1, 0x5, 1, &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", "/gone")])));
        tls.write_all(&out).expect("request");
        let held = wait_held(&r, 1);
        assert_eq!(held[0].key, 1);
        let t = Instant::now();
        // The app gives up on it (Safari's HTTPS upgrade does, NO_ERROR) and asks for another.
        let mut out = frame(3, 0, 1, &0u32.to_be_bytes());
        out.extend(frame(1, 0x5, 3, &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", "/next")])));
        tls.write_all(&out).expect("reset");
        let until = Instant::now() + Duration::from_secs(10);
        let next = loop {
            let held = r.proxy.paused();
            if let Some(h) = held.iter().find(|h| h.key == 3) {
                break h.clone();
            }
            assert!(Instant::now() < until, "stream 3 was never held: {held:?}");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(t.elapsed() < Duration::from_secs(20), "not at its 60 s timeout");
        assert_eq!(r.proxy.paused().len(), 1, "only stream 3 is held");
        let err = r.proxy.release(&held[0].id, None).expect_err("its app is gone");
        assert!(err.contains("the app went away") && err.contains("reset the stream"), "{err}");
        r.proxy.release(&next.id, None).expect("a live hold releases normally");
        read_until(&mut tls, |g| has(g, br#"{"h2":true}"#));
        drop(tls);
        let flows = settle(&r.proxy, 2);
        let gone = flows.iter().find(|f| f.path.as_deref() == Some("/gone")).expect("the reset flow");
        assert!(
            gone.breakpoint.as_deref().is_some_and(|b| b.contains("`all`") && b.contains("the app went away")),
            "{:?}",
            gone.breakpoint
        );
        let next = flows.iter().find(|f| f.path.as_deref() == Some("/next")).expect("the next flow");
        assert!(next.breakpoint.as_deref().is_some_and(|b| b.contains("released as it was")), "{:?}", next.breakpoint);
        // #1840: the relay ends with the connection, and logs no second row for the reset stream.
        let flows = finished(&r);
        assert_eq!(flows.iter().filter(|f| f.path.as_deref() == Some("/gone")).count(), 1, "{flows:?}");
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #1824: over decrypted HTTP/1.1 a hold whose app closes the connection leaves
    /// `network_paused` at once and its release says the app is gone: a held request (the relay
    /// waits for it, so a reader notices the close), with and without the app's TLS close_notify,
    /// and a held response.
    #[test]
    fn an_http1_hold_whose_app_closes_the_connection_leaves_the_paused_list() {
        for (tag, on, notify) in [("req", "request", false), ("req-notify", "request", true), ("resp", "response", false)] {
            let r = rig(&format!("bp-close-h1-{tag}"), 1024, true);
            let port = serve(&r.origin, &[b"http/1.1"]);
            breakpoints(&r, serde_json::json!([{"id": "h1", "on": on, "timeout_ms": 60000}]));
            let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("tls");
            tls.write_all(b"GET /left HTTP/1.1\r\nHost: localhost\r\n\r\n").expect("request");
            let held = wait_held(&r, 1);
            let t = Instant::now();
            if notify {
                tls.conn.send_close_notify();
                let _ = tls.flush();
            }
            let _ = tls.sock.shutdown(Shutdown::Both);
            drop(tls);
            wait_unheld(&r);
            assert!(t.elapsed() < Duration::from_secs(20), "{tag}: not at its 60 s timeout");
            let err = r.proxy.release(&held[0].id, None).expect_err("its app is gone");
            assert!(err.contains("the app went away") && err.contains("closed the connection"), "{tag}: {err}");
            let flows = settle(&r.proxy, 1);
            assert!(
                flows[0].breakpoint.as_deref().is_some_and(|b| b.contains("the app went away (it closed the connection)")),
                "{tag}: {:?}",
                flows[0].breakpoint
            );
            // A held request is answered locally, to nobody: its flow names that answer, not an edit.
            let mocked = if on == "request" { Some("bp:h1:app-gone") } else { None };
            assert_eq!(flows[0].mocked.as_deref(), mocked, "{tag}");
            assert_eq!(finished(&r).len(), 1, "{tag}: one row (#1840)");
            std::fs::remove_dir_all(&r.dir).ok();
        }
    }

    /// #1840: over decrypted HTTP/2 a held request whose app closes the TCP connection (no
    /// RST_STREAM, no GOAWAY) leaves `network_paused` at once, its release says the app closed
    /// the connection, and exactly one flow row says it was held until the app went away.
    #[test]
    fn an_http2_hold_whose_app_closes_the_connection_logs_its_flow() {
        let r = rig("bp-close-h2", 1024, true);
        let port = serve(&r.origin, &[b"h2", b"http/1.1"]);
        breakpoints(&r, serde_json::json!([{"id": "all", "timeout_ms": 60000}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"h2"]).expect("tls");
        let mut out = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        out.extend(frame(4, 0, 0, &[]));
        out.extend(frame(1, 0x5, 1, &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", "/left")])));
        tls.write_all(&out).expect("request");
        let held = wait_held(&r, 1);
        let t = Instant::now();
        let _ = tls.sock.shutdown(Shutdown::Both);
        drop(tls);
        wait_unheld(&r);
        assert!(t.elapsed() < Duration::from_secs(20), "not at its 60 s timeout");
        let err = r.proxy.release(&held[0].id, None).expect_err("its app is gone");
        assert!(err.contains("the app went away") && err.contains("closed the connection"), "{err}");
        let flows = settle(&r.proxy, 1);
        let left: Vec<_> = flows.iter().filter(|f| f.path.as_deref() == Some("/left")).collect();
        assert_eq!(left.len(), 1, "one row for the held stream: {flows:?}");
        assert!(
            left[0]
                .breakpoint
                .as_deref()
                .is_some_and(|b| b.contains("`all`") && b.contains("the app went away (it closed the connection)")),
            "{:?}",
            left[0].breakpoint
        );
        let flows = finished(&r);
        assert_eq!(flows.len(), 1, "no second row, and no row for the tunnel: {flows:?}");
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// The app's side of an HTTP/2 connection: the preface, SETTINGS and a GET on each of
    /// `streams` (stream id, path).
    fn h2_gets(streams: &[(u32, &str)]) -> Vec<u8> {
        let mut out = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        out.extend(frame(4, 0, 0, &[]));
        for &(id, path) in streams {
            out.extend(frame(
                1,
                0x5,
                id,
                &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", path)]),
            ));
        }
        out
    }

    /// #1850: over decrypted HTTP/2 a connection that once had a hold, released normally, still
    /// ends when its app closes it (#1849: the hold's waker kept the relay's timer thread alive):
    /// the relay returns, the stream's flow is logged once, and no tunnel row joins it (a
    /// connection whose exchanges were logged has none).
    #[test]
    fn an_http2_connection_whose_hold_was_released_ends_when_its_app_closes_it() {
        let r = rig("bp-released-close-h2", 1024, true);
        let port = serve(&r.origin, &[b"h2", b"http/1.1"]);
        breakpoints(&r, serde_json::json!([{"id": "all", "timeout_ms": 60000}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"h2"]).expect("tls");
        tls.write_all(&h2_gets(&[(1, "/once")])).expect("request");
        let held = wait_held(&r, 1);
        r.proxy.release(&held[0].id, None).expect("release");
        read_until(&mut tls, |g| has(g, br#"{"h2":true}"#));
        let flows = settle(&r.proxy, 1);
        assert_eq!(flows.len(), 1, "{flows:?}");
        let _ = tls.sock.shutdown(Shutdown::Both);
        drop(tls);
        let flows = finished(&r);
        assert_eq!(flows.len(), 1, "the stream's row once, and no row for the tunnel: {flows:?}");
        assert_eq!(flows[0].path.as_deref(), Some("/once"));
        assert!(flows[0].breakpoint.as_deref().is_some_and(|b| b.contains("released as it was")), "{:?}", flows[0].breakpoint);
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #1850: two streams held on one HTTP/2 connection whose app closes it: each leaves
    /// `network_paused` and logs one row saying it was held until the app went away.
    #[test]
    fn two_http2_holds_whose_app_closes_the_connection_log_a_row_each() {
        let r = rig("bp-two-close-h2", 1024, true);
        let port = serve(&r.origin, &[b"h2", b"http/1.1"]);
        breakpoints(&r, serde_json::json!([{"id": "all", "on": "response", "timeout_ms": 60000}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"h2"]).expect("tls");
        tls.write_all(&h2_gets(&[(1, "/a"), (3, "/b")])).expect("requests");
        let held = wait_held(&r, 2);
        let t = Instant::now();
        let _ = tls.sock.shutdown(Shutdown::Both);
        drop(tls);
        wait_unheld(&r);
        assert!(t.elapsed() < Duration::from_secs(20), "not at their 60 s timeout");
        for h in &held {
            let err = r.proxy.release(&h.id, None).expect_err("its app is gone");
            assert!(err.contains("the app went away") && err.contains("closed the connection"), "{err}");
        }
        let flows = finished(&r);
        assert_eq!(flows.len(), 2, "a row for each held stream, none for the tunnel: {flows:?}");
        for path in ["/a", "/b"] {
            let rows: Vec<_> = flows.iter().filter(|f| f.path.as_deref() == Some(path)).collect();
            assert_eq!(rows.len(), 1, "{path}: {flows:?}");
            assert!(
                rows[0].breakpoint.as_deref().is_some_and(|b| b.contains("the app went away (it closed the connection)")),
                "{path}: {:?}",
                rows[0].breakpoint
            );
        }
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #1850: a response held on an HTTP/2 connection whose app closes it: one row, saying it was
    /// held until the app went away.
    #[test]
    fn an_http2_response_hold_whose_app_closes_the_connection_logs_its_flow() {
        let r = rig("bp-resp-close-h2", 1024, true);
        let port = serve(&r.origin, &[b"h2", b"http/1.1"]);
        breakpoints(&r, serde_json::json!([{"id": "resp", "on": "response", "timeout_ms": 60000}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"h2"]).expect("tls");
        tls.write_all(&h2_gets(&[(1, "/left")])).expect("request");
        let held = wait_held(&r, 1);
        assert_eq!(held[0].stage, crate::breakpoint::Stage::Response);
        let t = Instant::now();
        let _ = tls.sock.shutdown(Shutdown::Both);
        drop(tls);
        wait_unheld(&r);
        assert!(t.elapsed() < Duration::from_secs(20), "not at its 60 s timeout");
        let err = r.proxy.release(&held[0].id, None).expect_err("its app is gone");
        assert!(err.contains("the app went away") && err.contains("closed the connection"), "{err}");
        let flows = finished(&r);
        assert_eq!(flows.len(), 1, "one row, none for the tunnel: {flows:?}");
        assert_eq!(flows[0].path.as_deref(), Some("/left"));
        assert!(
            flows[0]
                .breakpoint
                .as_deref()
                .is_some_and(|b| b.contains("`resp`") && b.contains("the app went away (it closed the connection)")),
            "{:?}",
            flows[0].breakpoint
        );
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #1824: a GOAWAY(NO_ERROR) from the app ends no hold (RFC 9113 §6.8: its last-stream-id is
    /// about the origin's streams): the held request stays in `network_paused` and is answered
    /// once released.
    #[test]
    fn a_held_http2_request_survives_the_apps_goaway() {
        let r = rig("bp-goaway-h2", 1024, true);
        let port = serve(&r.origin, &[b"h2", b"http/1.1"]);
        breakpoints(&r, serde_json::json!([{"id": "all", "timeout_ms": 60000}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"h2"]).expect("tls");
        tls.sock.set_read_timeout(Some(Duration::from_secs(20))).expect("timeout");
        let mut out = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        out.extend(frame(4, 0, 0, &[]));
        out.extend(frame(1, 0x5, 1, &block(&[(":method", "GET"), (":scheme", "https"), (":authority", "localhost"), (":path", "/kept")])));
        tls.write_all(&out).expect("request");
        let held = wait_held(&r, 1);
        // A graceful GOAWAY: last-stream-id 0 (no pushes), NO_ERROR.
        tls.write_all(&frame(7, 0, 0, &[0; 8])).expect("goaway");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(r.proxy.paused().len(), 1, "still held after the GOAWAY");
        r.proxy.release(&held[0].id, None).expect("released");
        read_until(&mut tls, |g| has(g, br#"{"h2":true}"#));
        drop(tls);
        let flows = settle(&r.proxy, 1);
        assert!(flows[0].breakpoint.as_deref().is_some_and(|b| b.contains("released as it was")), "{:?}", flows[0].breakpoint);
        std::fs::remove_dir_all(&r.dir).ok();
    }

    /// #1824: two pipelined HTTP/1.1 requests that both meet a breakpoint are both answered, in
    /// order, once released; the reader that watches the app during the holds hands the app's side
    /// back to the relay, so the requests after them on the connection are answered too.
    #[test]
    fn pipelined_held_http1_requests_are_answered_in_order() {
        let r = rig("bp-pipe-h1", 1024, true);
        let port = serve(&r.origin, &[b"http/1.1"]);
        breakpoints(&r, serde_json::json!([{"id": "bp", "match": {"path": "/bp/*"}, "timeout_ms": 60000}]));
        let mut tls = tunnel_tls(r.proxy.port, port, &[ca_der(&r.ca)], &[b"http/1.1"]).expect("tls");
        tls.sock.set_read_timeout(Some(Duration::from_secs(20))).expect("timeout");
        tls.write_all(b"GET /bp/1 HTTP/1.1\r\nHost: localhost\r\n\r\nGET /bp/2 HTTP/1.1\r\nHost: localhost\r\n\r\n").expect("requests");
        let first = wait_held(&r, 1);
        assert_eq!(first[0].target, "/bp/1");
        r.proxy.release(&first[0].id, None).expect("released");
        let until = Instant::now() + Duration::from_secs(10);
        let second = loop {
            if let Some(h) = r.proxy.paused().into_iter().find(|h| h.target == "/bp/2") {
                break h;
            }
            assert!(Instant::now() < until, "the second request was never held");
            std::thread::sleep(Duration::from_millis(10));
        };
        r.proxy.release(&second.id, None).expect("released");
        let got = read_until(&mut tls, |g| has(g, br#"{"path":"/bp/2"}"#));
        let (one, two) = (got.windows(14).position(|w| w == br#"{"path":"/bp/1"#), got.windows(14).position(|w| w == br#"{"path":"/bp/2"#));
        assert!(one.is_some() && one < two, "in order: {}", String::from_utf8_lossy(&got));
        // Unheld requests after them go through one at a time: nothing else reads the app's side.
        for n in 0..3 {
            let path = format!("/free/{n}");
            tls.write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes()).expect("request");
            read_until(&mut tls, |g| has(g, format!(r#"{{"path":"{path}"}}"#).as_bytes()));
        }
        drop(tls);
        let flows = settle(&r.proxy, 5);
        assert_eq!(flows.iter().filter(|f| f.breakpoint.as_deref().is_some_and(|b| b.contains("released as it was"))).count(), 2);
        std::fs::remove_dir_all(&r.dir).ok();
    }
}
