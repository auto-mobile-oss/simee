//! A local S3-compatible store for tests of a runtime cache that is written to (feature `testing`): objects, multipart
//! uploads and `If-None-Match` on 127.0.0.1, as S3 answers them. It checks that a request is signed and that its body has the digest it names (not the
//! signature itself), keeps what it was asked, and fails, changes or loses a request's answer as a test says.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::runtime_fetch::hash_bytes;

/// What happens to the next request whose `METHOD /path?query` contains a text.
#[derive(Clone, Debug)]
pub enum Fault {
    /// It is answered with this status and error code, and nothing else happens.
    Refuse(u16, &'static str),
    /// It is done, and the connection closes without an answer.
    LoseAnswer,
    /// It is done, and answered only after this time.
    AnswerAfter(Duration),
    /// Just before it, another host stores this object.
    After(String, Vec<u8>),
}

#[derive(Default)]
struct State {
    objects: BTreeMap<String, Vec<u8>>,
    /// Unfinished multipart uploads by id: the object's path and the parts.
    uploads: BTreeMap<String, (String, BTreeMap<u32, Vec<u8>>)>,
    started: u32,
    log: Vec<String>,
    keys: Vec<String>,
    faults: VecDeque<(String, Fault)>,
    read_only: bool,
    ignores_conditions: bool,
}

/// A running store; it stops when dropped.
pub struct Store {
    pub base: String,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
}

/// A request as it came.
struct Asked {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Asked {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    fn param(&self, name: &str) -> Option<&str> {
        self.query.split('&').filter_map(|p| p.split_once('=')).find(|(n, _)| *n == name).map(|(_, v)| v)
    }
}

/// A status, headers and a body.
type Answer = (u16, Vec<(&'static str, String)>, Vec<u8>);

fn error(status: u16, code: &str) -> Answer {
    // The message is what a real store could say about the request, and nobody may repeat.
    (status, Vec::new(), format!("<?xml version=\"1.0\"?><Error><Code>{code}</Code><Message>s3cret</Message></Error>").into_bytes())
}

fn tag(body: &[u8]) -> String {
    format!("\"{}\"", &hash_bytes(body)[..32])
}

impl Store {
    /// An empty store.
    pub fn start() -> Store {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        listener.set_nonblocking(true).expect("nonblocking");
        let (state, stop) = (Arc::new(Mutex::new(State::default())), Arc::new(AtomicBool::new(false)));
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
        Store { base, state, stop }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("state")
    }

    /// Puts `body` at `path` (`/bucket/key`, encoded).
    pub fn set(&self, path: &str, body: Vec<u8>) {
        self.state().objects.insert(path.to_owned(), body);
    }

    pub fn object(&self, path: &str) -> Option<Vec<u8>> {
        self.state().objects.get(path).cloned()
    }

    pub fn remove(&self, path: &str) {
        self.state().objects.remove(path);
    }

    /// The paths of the objects, sorted.
    pub fn objects(&self) -> Vec<String> {
        self.state().objects.keys().cloned().collect()
    }

    /// How many multipart uploads are unfinished.
    pub fn unfinished(&self) -> usize {
        self.state().uploads.len()
    }

    /// The requests so far, in order: `METHOD /path?query`.
    pub fn log(&self) -> Vec<String> {
        self.state().log.clone()
    }

    /// The access key each request was signed with, in the order of [`Store::log`].
    pub fn keys(&self) -> Vec<String> {
        self.state().keys.clone()
    }

    /// Refuses every write with a 403 from now on.
    pub fn read_only(&self) {
        self.state().read_only = true;
    }

    /// Answers a write with a condition with 501 from now on, as a store without them.
    pub fn knows_no_conditions(&self) {
        self.state().ignores_conditions = true;
    }

    /// The next request whose `METHOD /path?query` contains `what` fares as `fault` says; several count in turn.
    pub fn fault(&self, what: &str, fault: Fault) {
        self.state().faults.push_back((what.to_owned(), fault));
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Reads a request; `None` when the client hung up before its end.
fn read(conn: &TcpStream) -> Option<Asked> {
    let mut reader = BufReader::new(conn.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut words = line.split_whitespace();
    let (method, target) = (words.next()?.to_owned(), words.next()?.to_owned());
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let mut headers = Vec::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).ok()? == 0 {
            return None;
        }
        match h.trim().split_once(':') {
            Some((n, v)) => headers.push((n.to_ascii_lowercase(), v.trim().to_owned())),
            None => break,
        }
    }
    let mut asked = Asked { method, path: path.to_owned(), query: query.to_owned(), headers, body: Vec::new() };
    if asked.header("expect").is_some() {
        (&*conn).write_all(b"HTTP/1.1 100 Continue\r\n\r\n").ok()?;
    }
    asked.body = vec![0; asked.header("content-length").map_or(Some(0), |n| n.parse().ok())?];
    reader.read_exact(&mut asked.body).ok()?;
    Some(asked)
}

fn serve(conn: TcpStream, state: &Mutex<State>) {
    let Some(asked) = read(&conn) else { return };
    let mut s = state.lock().expect("state");
    let line = if asked.query.is_empty() {
        format!("{} {}", asked.method, asked.path)
    } else {
        format!("{} {}?{}", asked.method, asked.path, asked.query)
    };
    let fault = s.faults.iter().position(|(what, _)| line.contains(what.as_str())).and_then(|at| s.faults.remove(at)).map(|(_, f)| f);
    s.log.push(line);
    let key = asked.header("authorization").and_then(|a| a.split_once("Credential=")?.1.split('/').next());
    s.keys.push(key.unwrap_or_default().to_owned());
    let (status, headers, body) = match fault {
        Some(Fault::Refuse(status, code)) => error(status, code),
        Some(Fault::LoseAnswer) => {
            answer(&mut s, &asked);
            return;
        }
        Some(Fault::AnswerAfter(late)) => {
            let done = answer(&mut s, &asked);
            drop(s);
            std::thread::sleep(late);
            s = state.lock().expect("state");
            done
        }
        Some(Fault::After(path, body)) => {
            s.objects.insert(path, body);
            answer(&mut s, &asked)
        }
        None => answer(&mut s, &asked),
    };
    drop(s);
    let headers: String = headers.iter().map(|(n, v)| format!("{n}: {v}\r\n")).collect();
    let head = format!("HTTP/1.1 {status} Said\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n", body.len());
    let mut conn = conn;
    let _ = conn.write_all(head.as_bytes());
    if asked.method != "HEAD" {
        let _ = conn.write_all(&body);
    }
}

fn answer(s: &mut State, asked: &Asked) -> Answer {
    let writes = matches!(asked.method.as_str(), "PUT" | "POST");
    if !asked.header("authorization").is_some_and(|a| a.starts_with("AWS4-HMAC-SHA256 ")) || (s.read_only && writes) {
        return error(403, "AccessDenied");
    }
    if writes && asked.header("content-length").is_none() {
        return error(411, "MissingContentLength");
    }
    if asked.header("x-amz-content-sha256") != Some(&hash_bytes(&asked.body)) {
        return error(400, "XAmzContentSHA256Mismatch");
    }
    let id = asked.param("uploadId").map(str::to_owned);
    match (asked.method.as_str(), id) {
        ("GET" | "HEAD", None) => {
            let Some(body) = s.objects.get(&asked.path) else { return error(404, "NoSuchKey") };
            let from = asked.header("range").and_then(|r| r.strip_prefix("bytes=")?.strip_suffix('-')?.parse().ok()).unwrap_or(0);
            match body.get(from..) {
                Some(_) if from == 0 => (200, vec![("ETag", tag(body))], body.clone()),
                Some(rest) => {
                    let range = format!("bytes {from}-{}/{}", body.len() - 1, body.len());
                    (206, vec![("Content-Range", range)], rest.to_vec())
                }
                None => error(416, "InvalidRange"),
            }
        }
        ("PUT", None) => {
            if asked.header("if-none-match") == Some("*") {
                if s.ignores_conditions {
                    return error(501, "NotImplemented");
                }
                if s.objects.contains_key(&asked.path) {
                    return error(412, "PreconditionFailed");
                }
            }
            s.objects.insert(asked.path.clone(), asked.body.clone());
            (200, vec![("ETag", tag(&asked.body))], Vec::new())
        }
        ("POST", None) if asked.query == "uploads=" => {
            s.started += 1;
            // Characters a query can't have as they are.
            let id = format!("up/{}+=", s.started);
            s.uploads.insert(id.replace('/', "%2F").replace('+', "%2B").replace('=', "%3D"), (asked.path.clone(), BTreeMap::new()));
            let xml = format!(
                "<?xml version=\"1.0\"?><InitiateMultipartUploadResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Bucket>farm</Bucket><UploadId>{id}</UploadId></InitiateMultipartUploadResult>"
            );
            (200, Vec::new(), xml.into_bytes())
        }
        (method, Some(id)) => {
            let Some((_, parts)) = s.uploads.get_mut(&id).filter(|(path, _)| *path == asked.path) else {
                return error(404, "NoSuchUpload");
            };
            match (method, asked.param("partNumber").and_then(|n| n.parse().ok())) {
                ("PUT", Some(n)) => {
                    parts.insert(n, asked.body.clone());
                    (200, vec![("ETag", tag(&asked.body))], Vec::new())
                }
                ("DELETE", None) => {
                    s.uploads.remove(&id);
                    (204, Vec::new(), Vec::new())
                }
                ("POST", None) => {
                    let named: String = parts
                        .iter()
                        .map(|(n, body)| format!("<Part><PartNumber>{n}</PartNumber><ETag>{}</ETag></Part>", tag(body)))
                        .collect();
                    if parts.is_empty() || !String::from_utf8_lossy(&asked.body).contains(&format!(">{named}</CompleteMultipartUpload>")) {
                        return error(400, "InvalidPart");
                    }
                    let whole: Vec<u8> = parts.values().flatten().copied().collect();
                    s.uploads.remove(&id);
                    s.objects.insert(asked.path.clone(), whole);
                    (200, Vec::new(), b"<CompleteMultipartUploadResult><ETag>x</ETag></CompleteMultipartUploadResult>".to_vec())
                }
                _ => error(405, "MethodNotAllowed"),
            }
        }
        _ => error(405, "MethodNotAllowed"),
    }
}
