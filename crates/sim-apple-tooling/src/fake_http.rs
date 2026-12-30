//! A local HTTP server for tests of the runtime download (feature `testing`): serves fixed
//! bodies by path on 127.0.0.1, honors `Range` unless told not to, keeps the requests it saw with their headers, and
//! answers a path's next requests as a test says: a status, a redirect, a transfer cut short, one that stalls or trickles.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;
/// Paths whose next answers stop after so many bytes of the body they announced.
type Cuts = Arc<Mutex<HashMap<String, VecDeque<usize>>>>;

/// The next answers of a path, as written.
type Answers = Arc<Mutex<HashMap<String, VecDeque<Vec<u8>>>>>;

/// How a file is sent when it isn't sent at once.
#[derive(Clone, Copy, Debug)]
pub enum Slow {
    /// Nothing, not even a status, until the client hangs up.
    Silent,
    /// This many bytes, then nothing until the client hangs up.
    StopsAfter(usize),
    /// `piece` bytes at a time, with a wait of `every` after each.
    Trickles { piece: usize, every: std::time::Duration },
}

/// How a path's next requests are sent.
type Slows = Arc<Mutex<HashMap<String, VecDeque<Slow>>>>;

/// A request as it came.
#[derive(Clone, Debug)]
pub struct Seen {
    pub path: String,
    headers: Vec<(String, String)>,
}

impl Seen {
    /// The header `name` (lower case).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

/// What the connections share.
#[derive(Clone, Default)]
struct Shared {
    log: Arc<Mutex<Vec<Seen>>>,
    files: Files,
    cuts: Cuts,
    slows: Slows,
    answers: Answers,
    no_ranges: Arc<AtomicBool>,
}

/// A running server; it stops when dropped.
pub struct Server {
    pub base: String,
    shared: Shared,
    stop: Arc<AtomicBool>,
}

impl Server {
    /// Serves `files` (path, body) until dropped.
    pub fn start(files: Vec<(String, Vec<u8>)>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        listener.set_nonblocking(true).expect("nonblocking");
        let shared = Shared { files: Arc::new(Mutex::new(files.into_iter().collect())), ..Shared::default() };
        let stop = Arc::new(AtomicBool::new(false));
        let (s, served) = (stop.clone(), shared.clone());
        std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((conn, _)) => {
                        // A BSD socket (macOS) inherits the listener's O_NONBLOCK, Linux's doesn't:
                        // a nonblocking read before the request arrives looks like a hang-up, and
                        // the client gets an empty reply.
                        conn.set_nonblocking(false).expect("blocking");
                        let shared = served.clone();
                        std::thread::spawn(move || serve(conn, &shared));
                    }
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                }
            }
        });
        Server { base, shared, stop }
    }

    /// Serves `body` at `path` from now on.
    pub fn set(&self, path: &str, body: Vec<u8>) {
        self.shared.files.lock().expect("files").insert(path.to_owned(), body);
    }

    /// Drops the connection of the next request for `path` after `bytes` of its body; several calls count in turn.
    pub fn cut(&self, path: &str, bytes: usize) {
        self.shared.cuts.lock().expect("cuts").entry(path.to_owned()).or_default().push_back(bytes);
    }

    /// Answers a `Range` with the whole file from now on.
    pub fn no_ranges(&self) {
        self.shared.no_ranges.store(true, Ordering::Relaxed);
    }

    /// Sends the next request for `path` its file this way; several calls count in turn.
    pub fn slow(&self, path: &str, how: Slow) {
        self.shared.slows.lock().expect("slows").entry(path.to_owned()).or_default().push_back(how);
    }

    /// Answers a request for `path` with this once, before its file; several answer in turn.
    pub fn answer(&self, path: &str, status: u16, headers: &[(&str, &str)], body: &str) {
        let headers: String = headers.iter().map(|(n, v)| format!("{n}: {v}\r\n")).collect();
        let answer = format!("HTTP/1.1 {status} Said\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n{body}", body.len());
        self.shared.answers.lock().expect("answers").entry(path.to_owned()).or_default().push_back(answer.into_bytes());
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// The paths requested so far, in order.
    pub fn requests(&self) -> Vec<String> {
        self.seen().into_iter().map(|r| r.path).collect()
    }

    /// The requests so far, in order.
    pub fn seen(&self) -> Vec<Seen> {
        self.shared.log.lock().expect("log").clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn serve(conn: TcpStream, shared: &Shared) {
    let mut reader = BufReader::new(conn.try_clone().expect("clone"));
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let mut from = 0usize;
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
            break;
        }
        if let Some(r) = h.to_ascii_lowercase().strip_prefix("range: bytes=") {
            from = r.trim().trim_end_matches('-').parse().unwrap_or(0);
        }
        if let Some((n, v)) = h.split_once(':') {
            headers.push((n.to_ascii_lowercase(), v.trim().to_owned()));
        }
    }
    shared.log.lock().expect("log").push(Seen { path: path.clone(), headers });
    let mut out = conn;
    let answer = shared.answers.lock().expect("answers").get_mut(&path).and_then(VecDeque::pop_front);
    if let Some(answer) = answer {
        let _ = out.write_all(&answer);
        return;
    }
    let body = shared.files.lock().expect("files").get(path.split('?').next().unwrap_or(&path)).cloned();
    let Some(body) = body else {
        let _ = out.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    };
    let slow = shared.slows.lock().expect("slows").get_mut(&path).and_then(VecDeque::pop_front);
    // The read ends when the client hangs up.
    let mut until_hung_up = move || {
        let _ = std::io::copy(&mut reader, &mut std::io::sink());
    };
    if matches!(slow, Some(Slow::Silent)) {
        return until_hung_up();
    }
    let from = if shared.no_ranges.load(Ordering::Relaxed) { 0 } else { from.min(body.len()) };
    let (status, extra) = if from > 0 {
        ("206 Partial Content", format!("Content-Range: bytes {from}-{}/{}\r\n", body.len() - 1, body.len()))
    } else {
        ("200 OK", String::new())
    };
    let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n", body.len() - from);
    let _ = out.write_all(head.as_bytes());
    match slow {
        Some(Slow::StopsAfter(bytes)) => {
            let _ = out.write_all(&body[from..(from + bytes).min(body.len())]);
            return until_hung_up();
        }
        Some(Slow::Trickles { piece, every }) => {
            for part in body[from..].chunks(piece.max(1)) {
                if out.write_all(part).is_err() {
                    return;
                }
                std::thread::sleep(every);
            }
            return;
        }
        Some(Slow::Silent) | None => {}
    }
    let cut = shared.cuts.lock().expect("cuts").get_mut(&path).and_then(VecDeque::pop_front);
    let end = cut.map_or(body.len(), |n| (from + n).min(body.len()));
    let _ = out.write_all(&body[from..end]);
}
