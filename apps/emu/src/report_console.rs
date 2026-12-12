//! `-report-console <socket>` (#3594): sends the bound console port to the script that asked, the
//! way stock does, before the guest starts (`emu_proto::report_console` parses the value and holds
//! stock's texts). Builds and tests on any host; `unix:` is refused on Windows when parsed.
use std::io::Write;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

use emu_proto::report_console::{self as spec, Spec, Target};
use sim_core::net::{UnixListener, UnixStream};

/// The pause between client attempts, stock's `sleep_ms(1000)`.
const RETRY: Duration = Duration::from_secs(1);

/// How many times a `server` socket's accept is tried before it gives up (stock's `tries = 3`).
const ACCEPT_TRIES: u32 = 3;

/// Sends `console_port` as `spec` says, or returns stock's error text for the step that failed.
/// A client connects up to `spec.tries` times, `RETRY` apart; a server waits for one connection,
/// as long as it takes (stock sets no limit there either).
pub fn report(spec: &Spec, console_port: u16) -> Result<(), String> {
    report_with(spec, console_port, RETRY)
}

fn report_with(spec: &Spec, console_port: u16, retry: Duration) -> Result<(), String> {
    let mut stream: Box<dyn Write> = if spec.server { accept(spec)? } else { connect(spec, retry)? };
    let text = spec::message(console_port);
    stream
        .write_all(text.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| spec::send_failed(e.raw_os_error().unwrap_or(0), &e.to_string()))
}

fn loopback(spec: &Spec, port: u16) -> SocketAddr {
    if spec.ipv6 { (Ipv6Addr::LOCALHOST, port).into() } else { (Ipv4Addr::LOCALHOST, port).into() }
}

fn connect(spec: &Spec, retry: Duration) -> Result<Box<dyn Write>, String> {
    for _ in 0..spec.tries {
        let stream: std::io::Result<Box<dyn Write>> = match &spec.target {
            Target::Tcp(port) => TcpStream::connect(loopback(spec, *port)).map(|s| Box::new(s) as Box<dyn Write>),
            Target::Unix(path) => UnixStream::connect(path).map(|s| Box::new(s) as Box<dyn Write>),
        };
        if let Ok(s) = stream {
            return Ok(s);
        }
        // Stock sleeps after every failed attempt, the last included.
        std::thread::sleep(retry);
    }
    Err(spec::connect_failed(spec))
}

fn accept(spec: &Spec) -> Result<Box<dyn Write>, String> {
    let bind_failed = |e: std::io::Error| spec::bind_failed(spec, &e.to_string());
    let mut last = None;
    match &spec.target {
        Target::Tcp(port) => {
            let listener = TcpListener::bind(loopback(spec, *port)).map_err(bind_failed)?;
            for _ in 0..ACCEPT_TRIES {
                match listener.accept() {
                    Ok((s, _)) => return Ok(Box::new(s)),
                    Err(e) => last = Some(e),
                }
            }
        }
        Target::Unix(path) => {
            let listener = UnixListener::bind(path).map_err(bind_failed)?;
            for _ in 0..ACCEPT_TRIES {
                match listener.accept() {
                    Ok((s, _)) => return Ok(Box::new(s)),
                    Err(e) => last = Some(e),
                }
            }
        }
    }
    Err(spec::accept_failed(&last.map(|e| e.to_string()).unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    fn parse(v: &str) -> Spec {
        spec::parse(v).expect("valid value")
    }

    /// A script listening on TCP gets the bare port, and the connection is closed after it.
    #[test]
    fn a_tcp_listener_reads_the_port_then_end_of_file() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let reader = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let mut got = String::new();
            s.read_to_string(&mut got).expect("read");
            got
        });
        report_with(&parse(&format!("tcp:{port}")), 5554, Duration::ZERO).expect("reported");
        assert_eq!(reader.join().expect("reader"), "5554");
    }

    /// Nothing listening: every attempt is made, then stock's time-out text.
    #[test]
    fn no_listener_fails_after_the_tries_with_stocks_text() {
        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind").local_addr().expect("addr").port();
        let e = report_with(&parse(&format!("tcp:{free},max=2")), 5554, Duration::ZERO).expect_err("refused");
        assert_eq!(e, format!("could not connect to server on TCP:{free}: Operation timed out"));
        let e = report_with(&parse(&format!("tcp:{free},max=0")), 5554, Duration::ZERO).expect_err("no tries");
        assert!(e.starts_with("could not connect to server"), "{e}");
    }

    /// `server`: emu listens and the script connects.
    #[test]
    fn a_server_sends_to_the_first_connection() {
        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind").local_addr().expect("addr").port();
        let s = parse(&format!("tcp:{free},server"));
        let sender = std::thread::spawn(move || report_with(&s, 5560, Duration::ZERO));
        let mut got = String::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut stream = loop {
            match TcpStream::connect((Ipv4Addr::LOCALHOST, free)) {
                Ok(s) => break s,
                Err(e) if std::time::Instant::now() >= deadline => panic!("no server: {e}"),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        stream.read_to_string(&mut got).expect("read");
        sender.join().expect("sender").expect("reported");
        assert_eq!(got, "5560");
    }

    #[cfg(unix)]
    #[test]
    fn a_unix_listener_reads_the_port() {
        let dir = std::env::temp_dir().join(format!("emu-rc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("r.sock");
        let listener = UnixListener::bind(&path).expect("bind");
        let reader = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept");
            let mut got = String::new();
            s.read_to_string(&mut got).expect("read");
            got
        });
        report_with(&parse(&format!("unix:{}", path.display())), 5584, Duration::ZERO).expect("reported");
        assert_eq!(reader.join().expect("reader"), "5584");
        let missing = dir.join("none.sock");
        let e = report_with(&parse(&format!("unix:{},max=1", missing.display())), 5584, Duration::ZERO).expect_err("missing");
        assert_eq!(e, format!("could not connect to unix socket on '{}': Operation timed out", missing.display()));
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }
}
