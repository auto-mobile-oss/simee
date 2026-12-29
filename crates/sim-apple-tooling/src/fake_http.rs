//! A local HTTP server for tests of the runtime download (feature `testing`): serves fixed
//! bodies by path on 127.0.0.1, honors `Range`, and counts the requests it saw.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;
/// Paths whose next answer stops after so many bytes of the body it announced.
type Cuts = Arc<Mutex<HashMap<String, usize>>>;

/// A running server; it stops when dropped.
pub struct Server {
    pub base: String,
    log: Arc<Mutex<Vec<String>>>,
    files: Files,
    cuts: Cuts,
    stop: Arc<AtomicBool>,
}

impl Server {
    /// Serves `files` (path, body) until dropped.
    pub fn start(files: Vec<(String, Vec<u8>)>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        listener.set_nonblocking(true).expect("nonblocking");
        let files: Files = Arc::new(Mutex::new(files.into_iter().collect()));
        let log = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let cuts = Cuts::default();
        let (l, s, served, cut) = (log.clone(), stop.clone(), files.clone(), cuts.clone());
        std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((conn, _)) => {
                        // A BSD socket (macOS) inherits the listener's O_NONBLOCK, Linux's doesn't:
                        // a nonblocking read before the request arrives looks like a hang-up, and
                        // the client gets an empty reply.
                        conn.set_nonblocking(false).expect("blocking");
                        let (files, cuts, log) = (served.clone(), cut.clone(), l.clone());
                        std::thread::spawn(move || serve(conn, &files, &cuts, &log));
                    }
                    Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
                }
            }
        });
        Server { base, log, files, cuts, stop }
    }

    /// Serves `body` at `path` from now on.
    pub fn set(&self, path: &str, body: Vec<u8>) {
        self.files.lock().expect("files").insert(path.to_owned(), body);
    }

    /// Drops the connection of the next request for `path` after `bytes` of its body.
    pub fn cut(&self, path: &str, bytes: usize) {
        self.cuts.lock().expect("cuts").insert(path.to_owned(), bytes);
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// The paths requested so far, in order.
    pub fn requests(&self) -> Vec<String> {
        self.log.lock().expect("log").clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn serve(conn: TcpStream, files: &Files, cuts: &Cuts, log: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(conn.try_clone().expect("clone"));
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let mut from = 0usize;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
            break;
        }
        if let Some(r) = h.to_ascii_lowercase().strip_prefix("range: bytes=") {
            from = r.trim().trim_end_matches('-').parse().unwrap_or(0);
        }
    }
    log.lock().expect("log").push(path.clone());
    let mut out = conn;
    let body = files.lock().expect("files").get(path.split('?').next().unwrap_or(&path)).cloned();
    let Some(body) = body else {
        let _ = out.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    };
    let from = from.min(body.len());
    let (status, extra) = if from > 0 {
        ("206 Partial Content", format!("Content-Range: bytes {from}-{}/{}\r\n", body.len() - 1, body.len()))
    } else {
        ("200 OK", String::new())
    };
    let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n", body.len() - from);
    let _ = out.write_all(head.as_bytes());
    let end = cuts.lock().expect("cuts").remove(&path).map_or(body.len(), |n| (from + n).min(body.len()));
    let _ = out.write_all(&body[from..end]);
}
