//! What this process does for the prototypes it shows (#2532): a `request` action and a channel with
//! `via: "host"` (the default) reach it as frames on the device's connection, and it makes the call
//! or keeps the channel and answers. The frames, the checks and the limits are
//! `sim_prototype::host`'s; [`net`] makes the connections, and [`mocks`] answers what is addressed to
//! a mock backend.
//!
//! Each call and channel has a thread, which gives what it has to say to [`Host::frames`]; the
//! prototype's own pump (`super::pump`) reads the device's frames and sends these, so nothing here
//! touches the device. What a prototype started ends with it, silently, as does everything when the
//! connection goes: opening a channel again is the device's job.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use sim_prototype::host::{self as wire, Call, FromDevice, Open, Problem};

pub(super) mod mocks;
mod net;

use mocks::Mocks;
use net::{Closed, Command, Net, Tells};

/// Frames kept for the device before a server that sends faster than it reads is made to wait.
const BACKLOG: usize = 64;

/// What a thread has to say about the call or channel it runs.
struct Said {
    /// The number of its entry.
    from: u64,
    frame: String,
    opened: bool,
    last: bool,
}

/// A call or a channel under way.
struct Running {
    /// The device's own id for it.
    id: String,
    prototype: String,
    stop: Arc<AtomicBool>,
    kind: Kind,
}

enum Kind {
    Call,
    Events,
    Socket { opened: bool, commands: Sender<Command> },
}

impl Kind {
    fn is_channel(&self) -> bool {
        !matches!(self, Kind::Call)
    }
}

/// The host's side of one connection to a device.
pub(super) struct Host {
    /// Which connection's this is: a pump ends when it is no longer its own.
    pub serial: u64,
    /// Whether a thread serves this connection between calls.
    pub pumped: bool,
    net: Arc<Net>,
    said: SyncSender<Said>,
    heard: Receiver<Said>,
    running: HashMap<u64, Running>,
    next: u64,
    /// Frames for the device that no thread stands behind.
    ready: VecDeque<String>,
}

impl Drop for Host {
    fn drop(&mut self) {
        self.cancel(|_| true);
    }
}

impl Host {
    pub fn new(mocks: Mocks) -> Host {
        Host::over(Net::new(mocks))
    }

    fn over(net: Net) -> Host {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let (said, heard) = sync_channel(BACKLOG);
        Host {
            serial: SERIAL.fetch_add(1, Ordering::Relaxed),
            pumped: false,
            net: Arc::new(net),
            said,
            heard,
            running: HashMap::new(),
            next: 0,
            ready: VecDeque::new(),
        }
    }

    /// One that reaches the server at `at` under `name`.
    #[cfg(any(test, feature = "testing"))]
    pub fn knowing(name: &str, at: std::net::SocketAddr) -> Host {
        let mut net = Net::new(Mocks::default());
        net.known.insert(name.to_owned(), at);
        Host::over(net)
    }

    /// Whether a call or a channel is under way.
    pub fn busy(&self) -> bool {
        !self.running.is_empty() || !self.ready.is_empty()
    }

    /// Carries out a frame whose type is [`wire::is_for_host`].
    pub fn handle(&mut self, kind: &str, body: &Map<String, Value>) {
        match wire::parse(kind, body) {
            FromDevice::Call(call) => self.call(call),
            FromDevice::CancelCall(id) => self.end(|r| !r.kind.is_channel() && r.id == id),
            FromDevice::Open(open) => self.open(open),
            FromDevice::Send { id, data } => {
                if data.len() <= wire::max_send_bytes()
                    && let Some(Running { kind: Kind::Socket { opened: true, commands }, .. }) = self.channel(&id)
                {
                    let _ = commands.send(Command::Send(data));
                }
            }
            FromDevice::Close { id, code, reason } => self.close(&id, code, reason),
            FromDevice::Refused(answer) => self.ready.push_back(answer),
            FromDevice::Ignored => {}
        }
    }

    fn channel(&self, id: &str) -> Option<&Running> {
        self.running.values().find(|r| r.kind.is_channel() && r.id == id)
    }

    /// Stops what `matches`; nothing more is heard of it.
    fn end(&mut self, matches: impl Fn(&Running) -> bool) {
        self.running.retain(|_, r| {
            let ends = matches(r);
            if ends {
                r.stop.store(true, Ordering::Relaxed);
            }
            !ends
        });
    }

    /// Stops what the prototypes `gone` says are gone had started.
    pub fn cancel(&mut self, gone: impl Fn(&str) -> bool) {
        self.end(|r| gone(&r.prototype));
    }

    fn start(&mut self, id: String, prototype: String, kind: Kind, run: impl FnOnce(&Net, &Speaker) + Send + 'static) {
        let (from, stop) = (self.next, Arc::new(AtomicBool::new(false)));
        self.next += 1;
        self.running.insert(from, Running { id: id.clone(), prototype, stop: stop.clone(), kind });
        let (net, speaker) = (self.net.clone(), Speaker { id, from, said: self.said.clone(), stop });
        std::thread::spawn(move || run(&net, &speaker));
    }

    fn call(&mut self, call: Call) {
        let calls = || self.running.values().filter(|r| !r.kind.is_channel());
        // A second answer to one id would be taken for the first's.
        if calls().any(|r| r.id == call.id) {
            return;
        }
        let most = wire::max_requests_in_flight();
        if calls().count() >= most {
            let problem = Problem::new("too_many_in_flight", format!("At most {most} requests may be in flight per device."));
            return self.ready.push_back(wire::response(&call.id, Err(problem), Duration::ZERO));
        }
        self.start(call.id.clone(), call.prototype.clone(), Kind::Call, move |net, speaker| {
            let started = Instant::now();
            let outcome = net::call(net, &call, &speaker.stop);
            speaker.say(wire::response(&call.id, outcome, started.elapsed()), false, true);
        });
    }

    fn open(&mut self, open: Open) {
        let refuse = |code, message: String| wire::closed(&open.id, None, None, Some(&Problem::new(code, message)));
        if self.channel(&open.id).is_some() {
            return self.ready.push_back(refuse("invalid_request", "That connection id is already open.".into()));
        }
        let most = wire::max_channels_open();
        if self.running.values().filter(|r| r.kind.is_channel()).count() >= most {
            return self.ready.push_back(refuse("too_many_in_flight", format!("At most {most} channels may be open per device.")));
        }
        let (commands, commanded) = channel();
        let kind = if open.events { Kind::Events } else { Kind::Socket { opened: false, commands } };
        self.start(open.id.clone(), open.prototype.clone(), kind, move |net, speaker| {
            let ended = if open.events {
                net::events(net, &open, speaker, &speaker.stop)
            } else {
                net::websocket(net, &open, speaker, &commanded, &speaker.stop)
            };
            let frame = match ended {
                Ok(Closed { code, reason }) => wire::closed(&open.id, code, reason.as_deref(), None),
                Err(problem) => wire::closed(&open.id, None, None, Some(&problem)),
            };
            speaker.say(frame, false, true);
        });
    }

    /// The device closes a channel. An open WebSocket's end is told once the server has answered;
    /// anything else ends here and now.
    fn close(&mut self, id: &str, code: Option<u16>, reason: Option<String>) {
        let code = match self.channel(id).map(|r| &r.kind) {
            Some(Kind::Socket { opened: true, commands }) => {
                let _ = commands.send(Command::Close(code, reason));
                return;
            }
            Some(Kind::Socket { .. }) => code.or(Some(1000)),
            Some(_) => code,
            None => return,
        };
        self.end(|r| r.kind.is_channel() && r.id == id);
        self.ready.push_back(wire::closed(id, code, reason.as_deref(), None));
    }

    /// What there is to send to the device, oldest first.
    pub fn frames(&mut self) -> Vec<String> {
        let mut out: Vec<String> = self.ready.drain(..).collect();
        while let Ok(said) = self.heard.try_recv() {
            // What was stopped has nothing left to say.
            let Some(running) = self.running.get_mut(&said.from) else { continue };
            if let Kind::Socket { opened, .. } = &mut running.kind {
                *opened |= said.opened;
            }
            if said.last {
                self.running.remove(&said.from);
            }
            out.push(said.frame);
        }
        out
    }
}

/// A thread's way to be heard.
struct Speaker {
    id: String,
    from: u64,
    said: SyncSender<Said>,
    stop: Arc<AtomicBool>,
}

impl Speaker {
    /// False when nobody listens any more.
    fn say(&self, frame: String, opened: bool, last: bool) -> bool {
        !self.stop.load(Ordering::Relaxed) && self.said.send(Said { from: self.from, frame, opened, last }).is_ok()
    }
}

impl Tells for Speaker {
    fn opened(&self, protocol: Option<&str>) -> bool {
        self.say(wire::opened(&self.id, protocol), true, false)
    }

    fn message(&self, data: &str, event: Option<&str>, id: Option<&str>) -> bool {
        self.say(wire::message(&self.id, data, event, id), false, false)
    }
}
