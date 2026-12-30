//! A local instance metadata service for tests of `runtime_fetch::instance_role`, on 127.0.0.1: version 2, which refuses a
//! request without a token it gave. It keeps what it was asked, and answers a path as a test says.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) const TOKEN: &str = "/latest/api/token";
pub(crate) const ROLES: &str = "/latest/meta-data/iam/security-credentials/";
pub(crate) const ROLE: &str = "/latest/meta-data/iam/security-credentials/farm-role";
pub(crate) const REGION: &str = "/latest/meta-data/placement/region";

/// Parts of every secret it gives: no message, argument or file may have one.
pub(crate) const HIDDEN: [&str; 4] = ["ROLEKEY", "r0lesecret", "r0letoken", "m3tatoken"];

#[derive(Clone)]
struct Said {
    status: u16,
    headers: String,
    body: String,
}

#[derive(Default)]
struct State {
    log: Vec<String>,
    tokens: Vec<String>,
    /// The number and the end of the credentials it gives, one after the other; the last ones stay.
    gives: VecDeque<(u32, SystemTime)>,
    says: HashMap<String, Said>,
    waits: HashMap<String, Duration>,
}

/// A running service; it stops when dropped.
pub(crate) struct Metadata {
    pub(crate) base: String,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
}

/// The access key of credentials `n`.
pub(crate) fn key(n: u32) -> String {
    format!("ROLEKEY{n}")
}

/// The answer that has credentials `n`.
pub(crate) fn credentials(n: u32, expires: SystemTime) -> String {
    let ms = expires.duration_since(UNIX_EPOCH).expect("after 1970").as_millis();
    let expires = sim_core::clock::iso8601(ms.try_into().expect("ms"));
    let expires = expires.split('.').next().expect("seconds");
    format!(
        "{{\n  \"Code\" : \"Success\",\n  \"LastUpdated\" : \"2026-12-30T00:00:00Z\",\n  \"Type\" : \"AWS-HMAC\",\n  \"AccessKeyId\" : \"{}\",\n  \
         \"SecretAccessKey\" : \"r0lesecret{n}\",\n  \"Token\" : \"r0letoken{n}\",\n  \"Expiration\" : \"{expires}Z\"\n}}",
        key(n)
    )
}

impl Metadata {
    /// An instance in ap-south-1 with the role `farm-role`, whose credentials are these in turn.
    pub(crate) fn start(gives: &[(u32, SystemTime)]) -> Metadata {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        listener.set_nonblocking(true).expect("nonblocking");
        let state = Arc::new(Mutex::new(State { gives: gives.iter().copied().collect(), ..State::default() }));
        let stop = Arc::new(AtomicBool::new(false));
        let (shared, ends) = (state.clone(), stop.clone());
        std::thread::spawn(move || {
            while !ends.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((conn, _)) => {
                        // As in `fake_http`: macOS hands the listener's O_NONBLOCK on.
                        conn.set_nonblocking(false).expect("blocking");
                        let shared = shared.clone();
                        std::thread::spawn(move || serve(conn, &shared));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        Metadata { base, state, stop }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("state")
    }

    /// Answers `path` with this from now on.
    pub(crate) fn say(&self, path: &str, status: u16, headers: &[(&str, &str)], body: &str) {
        let headers = headers.iter().map(|(n, v)| format!("{n}: {v}\r\n")).collect();
        self.state().says.insert(path.to_owned(), Said { status, headers, body: body.to_owned() });
    }

    /// Answers `path` as an instance does again.
    pub(crate) fn unsay(&self, path: &str) {
        self.state().says.remove(path);
    }

    /// Answers `path` this much later from now on.
    pub(crate) fn wait(&self, path: &str, late: Duration) {
        self.state().waits.insert(path.to_owned(), late);
    }

    /// The requests so far, in order: `METHOD /path`.
    pub(crate) fn log(&self) -> Vec<String> {
        self.state().log.clone()
    }

    /// How many times credentials were asked for.
    pub(crate) fn asked(&self) -> usize {
        self.log().iter().filter(|l| **l == format!("GET {ROLE}")).count()
    }
}

impl Drop for Metadata {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn serve(mut conn: TcpStream, state: &Mutex<State>) {
    let mut reader = BufReader::new(conn.try_clone().expect("clone"));
    let mut line = String::new();
    let _ = reader.read_line(&mut line);
    let mut words = line.split_whitespace();
    let (Some(method), Some(path)) = (words.next(), words.next()) else { return };
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        let _ = reader.read_line(&mut h);
        let Some((n, v)) = h.trim().split_once(':') else { break };
        headers.insert(n.to_ascii_lowercase(), v.trim().to_owned());
    }
    let (said, late) = {
        let mut s = state.lock().expect("state");
        s.log.push(format!("{method} {path}"));
        (answer(&mut s, method, path, &headers), s.waits.get(path).copied())
    };
    std::thread::sleep(late.unwrap_or_default());
    let Said { status, headers, body } = said;
    let head = format!("HTTP/1.1 {status} Said\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n{body}", body.len());
    let _ = conn.write_all(head.as_bytes());
}

fn answer(s: &mut State, method: &str, path: &str, headers: &HashMap<String, String>) -> Said {
    let plain = |status, body: &str| Said { status, headers: String::new(), body: body.to_owned() };
    if let Some(said) = s.says.get(path) {
        return said.clone();
    }
    if path == TOKEN {
        let secs = headers.get("x-aws-ec2-metadata-token-ttl-seconds").and_then(|t| t.parse::<u32>().ok());
        if method != "PUT" || !secs.is_some_and(|t| (1..=21_600).contains(&t)) {
            return plain(400, "");
        }
        let token = format!("m3tatoken{}==", s.tokens.len());
        s.tokens.push(token.clone());
        return plain(200, &token);
    }
    if method != "GET" || !headers.get("x-aws-ec2-metadata-token").is_some_and(|t| s.tokens.contains(t)) {
        return plain(401, "");
    }
    match path {
        ROLES => plain(200, "farm-role"),
        REGION => plain(200, "ap-south-1"),
        ROLE => {
            let next = if s.gives.len() > 1 { s.gives.pop_front() } else { s.gives.front().copied() };
            next.map_or_else(|| plain(404, ""), |(n, expires)| plain(200, &credentials(n, expires)))
        }
        _ => plain(404, ""),
    }
}
