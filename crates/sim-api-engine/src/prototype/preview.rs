//! `prototype {action: serve}`: a web server on 127.0.0.1 that shows a device's prototypes in a browser and
//! loads a page again on each show and patch (#2533). `sim_prototype::web_preview` says what it lets in and
//! answers; here are its sockets. One server a device, kept in the device's [`State`]. It lives on threads of
//! this process, so it ends with it, and before that on `stop` or after [`IDLE`] with no page open.

use std::io::{Read as _, Write as _};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::error_detail::coded;
use sim_prototype::web_page::{PageImage, image_ids, render_page};
use sim_prototype::web_preview::{Answer, Route, Site, events_head, index, live, page, refusal, revision_event, waiting};

use super::{State, device_state, lock, store_key};

/// How long the server stays with no request and no page open (AutoMobile's default).
const IDLE: Duration = Duration::from_secs(30 * 60);
/// How often an open page is sent a comment, which finds one that has gone.
const KEEPALIVE: Duration = Duration::from_secs(15);
/// How long a browser may take to send its request, and to take each piece of an answer.
const PATIENCE: Duration = Duration::from_secs(10);
const MAX_HEAD: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 32;

/// A running preview server.
pub(super) struct Preview {
    site: Site,
    life: Arc<Life>,
}

/// What a server's threads share.
struct Life {
    now: Mutex<Now>,
    changed: Condvar,
}

struct Now {
    stopped: bool,
    /// Shows and patches since it started.
    changes: u64,
    connections: usize,
    used: Instant,
}

impl Preview {
    /// Tells the open pages that a prototype may have changed.
    pub(super) fn changed(&self) {
        lock(&self.life.now).changes += 1;
        self.life.changed.notify_all();
    }

    fn running(&self) -> bool {
        !lock(&self.life.now).stopped
    }
}

impl Life {
    /// Ends the server: its open pages' streams, then the listener, which `port` wakes.
    fn stop(&self, port: u16) {
        lock(&self.now).stopped = true;
        self.changed.notify_all();
        let _ = TcpStream::connect((Ipv4Addr::LOCALHOST, port));
    }

    /// Waits up to [`KEEPALIVE`] for a change after the `seen`th. False once the server has stopped.
    fn wait(&self, seen: u64) -> bool {
        let same = |now: &mut Now| !now.stopped && now.changes == seen;
        let (now, _) = self.changed.wait_timeout_while(lock(&self.now), KEEPALIVE, same).unwrap_or_else(PoisonError::into_inner);
        !now.stopped
    }

    /// Stops the server at `port` once nothing has used it for `idle`.
    fn watch(&self, port: u16, idle: Duration) {
        let mut now = lock(&self.now);
        while !now.stopped {
            let left = idle.saturating_sub(now.used.elapsed());
            if left.is_zero() && now.connections == 0 {
                drop(now);
                return self.stop(port);
            }
            // With a page open, look again after as long as a server may be idle.
            let wait = if left.is_zero() { idle } else { left };
            now = self.changed.wait_timeout(now, wait).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

/// `serve`: the device's server, started unless one runs.
pub(super) fn serve(state: &mut State, device: &str, id: Option<&str>) -> Result<Value, String> {
    let site = match state.preview.as_ref().filter(|p| p.running()) {
        Some(running) => running.site.clone(),
        None => start(state, device, IDLE)?,
    };
    let mut out = json!({"running": true, "url": site.url(None), "port": site.port});
    if let Some(id) = id {
        out["page_url"] = json!(site.url(Some(id)));
    }
    Ok(json!({"preview": out}))
}

/// `stop`: ends the device's server, if one runs.
pub(super) fn stop(state: &mut State) -> Value {
    if let Some(preview) = state.preview.take() {
        preview.life.stop(preview.site.port);
    }
    json!({"preview": {"running": false}})
}

pub(super) fn start(state: &mut State, device: &str, idle: Duration) -> Result<Site, String> {
    let failed = |e: std::io::Error| coded("host_resource", format!("prototype: the preview server can't start: {e}"));
    let token = sim_core::entropy::hex(16).map_err(failed)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(failed)?;
    let site = Site { port: listener.local_addr().map_err(failed)?.port(), token };
    let life = Arc::new(Life {
        now: Mutex::new(Now { stopped: false, changes: 0, connections: 0, used: Instant::now() }),
        changed: Condvar::new(),
    });
    let server = Arc::new(Server { site: site.clone(), life: life.clone(), state: device_state(device), device: device.to_owned() });
    std::thread::spawn(move || accept(&listener, &server));
    let (watched, port) = (life.clone(), site.port);
    std::thread::spawn(move || watched.watch(port, idle));
    state.preview = Some(Preview { site: site.clone(), life });
    Ok(site)
}

struct Server {
    site: Site,
    life: Arc<Life>,
    state: Arc<Mutex<State>>,
    device: String,
}

fn accept(listener: &TcpListener, server: &Arc<Server>) {
    for stream in listener.incoming() {
        {
            let mut now = lock(&server.life.now);
            if now.stopped {
                return;
            }
            now.used = Instant::now();
            if now.connections < MAX_CONNECTIONS && stream.is_ok() {
                now.connections += 1;
            } else {
                drop(now);
                // Out of files, or of room: the ones open now need a moment to go.
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        }
        let server = server.clone();
        std::thread::spawn(move || {
            let _open = Open(&server.life);
            if let Ok(stream) = stream {
                // A browser that went away needs no answer.
                let _ = server.connection(stream);
            }
        });
    }
}

/// An open connection; dropped with its thread, however that ends.
struct Open<'a>(&'a Life);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        let mut now = lock(&self.0.now);
        now.connections -= 1;
        now.used = Instant::now();
    }
}

impl Server {
    fn connection(&self, mut stream: TcpStream) -> std::io::Result<()> {
        stream.set_read_timeout(Some(PATIENCE))?;
        stream.set_write_timeout(Some(PATIENCE))?;
        let Some(head) = read_head(&mut stream)? else {
            return stream.write_all(refusal("431 Request Header Fields Too Large", "The request is too long").0.as_bytes());
        };
        let Answer(text) = match self.site.route(&String::from_utf8_lossy(&head)) {
            Err(refused) => refused,
            Ok(Route::Index) => {
                let prefix = store_key(&self.device, "");
                let state = lock(&self.state);
                index(state.revisions.ids().into_iter().filter_map(|key| key.strip_prefix(&prefix)))
            }
            Ok(Route::Live { id, frame }) => live(&id, frame.as_deref()),
            Ok(Route::Page { id, frame }) => self.page(&id, frame.as_deref()),
            Ok(Route::Events { id }) => return self.events(&mut stream, &id),
        };
        stream.write_all(text.as_bytes())
    }

    fn page(&self, id: &str, frame: Option<&str>) -> Answer {
        let (spec, images) = {
            let state = lock(&self.state);
            match state.revisions.revision(&store_key(&self.device, id), None, None) {
                Ok(latest) => {
                    let named = image_ids(&latest.spec);
                    // Only the ones it names: a page has room for few.
                    let images: Vec<_> = state.images.iter().filter(|(id, ..)| named.contains(id)).cloned().collect();
                    (latest.spec.clone(), images)
                }
                Err(_) => return waiting(id),
            }
        };
        let images: Vec<PageImage<'_>> = images.iter().map(|(id, mime, bytes)| PageImage { id, mime, bytes }).collect();
        match render_page(&spec, frame, &images) {
            Ok(drawn) => page(&drawn.html),
            Err(e) => refusal("400 Bad Request", &e.to_string()),
        }
    }

    /// The prototype's revision now and at each change, until the page or the server goes.
    fn events(&self, stream: &mut TcpStream, id: &str) -> std::io::Result<()> {
        stream.write_all(events_head().as_bytes())?;
        let mut sent = None;
        loop {
            // Counted before the revision is read, so a change in between is sent on the next round.
            let seen = lock(&self.life.now).changes;
            // 0 for one that wasn't shown yet: its page says so.
            let revision = lock(&self.state).revisions.revision(&store_key(&self.device, id), None, None).map_or(0, |r| r.revision);
            if sent == Some(revision) {
                stream.write_all(b":\n\n")?;
            } else {
                stream.write_all(revision_event(revision).as_bytes())?;
                sent = Some(revision);
            }
            if !self.life.wait(seen) {
                return Ok(());
            }
        }
    }
}

/// A request up to its empty line; `None` when that doesn't come within [`MAX_HEAD`].
fn read_head(stream: &mut TcpStream) -> std::io::Result<Option<Vec<u8>>> {
    let (started, mut head, mut chunk) = (Instant::now(), Vec::new(), [0; 2048]);
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk)?;
        if n == 0 || started.elapsed() > PATIENCE {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        head.extend_from_slice(&chunk[..n]);
        if head.len() > MAX_HEAD {
            return Ok(None);
        }
    }
    Ok(Some(head))
}
