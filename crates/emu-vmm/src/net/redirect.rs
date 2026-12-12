//! Inbound port forwarding, the console's `redir` (#3149): a socket on the host's loopback per
//! redirection, whose connections (TCP) and datagrams (UDP) the NAT carries to the guest at
//! 10.0.2.15.
//!
//! The console binds the listener itself, so a port in use is refused in its reply, as stock's
//! is; the NAT thread then polls it with its flows. Each connection it accepts becomes a
//! smoltcp connection from the gateway, 10.0.2.2, at the host client's port (as slirp shows a
//! loopback client), to the guest's port, and data moves as it does for the guest's own
//! connections. `redir del` closes the listener; connections already open stay until either
//! side closes them, as on stock. Redirections outlive a guest reset and end with the process.
//!
//! UDP: a socket bound to the host port. Each datagram a host client sends there reaches the
//! guest's port from 10.0.2.2 at the client's port (another gateway port when a guest-started flow has that pair), and what the guest sends back to that
//! address goes to the client from the host port, until the pair is idle for a minute.
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use sim_core::redir::{Proto, Redir};

use super::{Shared, lock};

/// Where every redirection goes, as stock's console hard-codes it.
pub const GUEST: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);

/// Why [`Redirects::add`] refused.
#[derive(Debug)]
pub enum AddError {
    /// The protocol and host port are redirected already.
    Active,
    /// The host port couldn't be opened (in use, or not allowed).
    Bind(io::Error),
    /// The machine has no NAT to serve redirections (no eth0, or it is gone): a client would
    /// connect and hang.
    NoNat,
}

/// How long a listener whose `accept` fails for lack of descriptors is left alone.
pub(super) const ACCEPT_BACKOFF: Duration = Duration::from_millis(250);

/// How long `del` waits for the NAT to let go of the deleted listener.
const RELEASE_WAIT: Duration = Duration::from_millis(100);

/// A redirection's host socket (shared with the NAT thread while it polls it).
#[derive(Clone)]
pub(super) enum Sock {
    Tcp(Arc<TcpListener>),
    Udp(Arc<UdpSocket>),
}

struct Entry {
    rule: Redir,
    sock: Sock,
}

/// The device's redirections: the console adds and removes them, eth0's NAT serves them.
#[derive(Default)]
pub struct Redirects {
    table: Mutex<Vec<Entry>>,
    /// The table changed since the NAT last took it.
    changed: AtomicBool,
    /// The NAT that serves them, rung on a change.
    nat: Mutex<Service>,
    /// Counts deletions (bumped under the table's lock).
    deleted: Mutex<u64>,
    /// The deletions the NAT has let go of the listeners of, and its change.
    released: Mutex<u64>,
    released_cv: Condvar,
    /// The NAT's engine has taken the table at least once: it is running, so it will pass.
    running: AtomicBool,
}

/// Whether a NAT serves the table.
#[derive(Default)]
enum Service {
    /// The machine is still being built: a NAT may yet attach, and takes what was added.
    #[default]
    Pending,
    /// The NAT that serves them; once it is gone nothing does.
    Attached(Weak<Shared>),
    /// The machine has no NAT at all (no eth0, or it couldn't start).
    Absent,
}

impl std::fmt::Debug for Redirects {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.list()).finish()
    }
}

/// What the NAT polls for one redirection.
pub(super) struct Listener {
    pub guest_port: u16,
    pub sock: Sock,
    /// It polled readable: connections wait to be accepted, or datagrams to be read.
    pub ready: bool,
    /// `accept` found no descriptors: the listener isn't polled until then.
    pub paused_until: Option<Instant>,
    /// The pause was logged (until an accept succeeds again).
    logged: bool,
}

impl Listener {
    pub(super) fn new(guest_port: u16, sock: Sock) -> Self {
        Listener { guest_port, sock, ready: false, paused_until: None, logged: false }
    }

    /// Whether the listener is left alone at `now`.
    pub(super) fn paused(&self, now: Instant) -> bool {
        self.paused_until.is_some_and(|t| t > now)
    }

    /// An `accept` failed. Out of descriptors (EMFILE, ENFILE) leaves the connection in the
    /// backlog, so the listener would poll readable at once, forever: pause it. True when this
    /// should be logged (once until an accept succeeds).
    pub(super) fn accept_failed(&mut self, e: &io::Error, now: Instant) -> bool {
        if !out_of_descriptors(e) {
            return false;
        }
        self.paused_until = Some(now + ACCEPT_BACKOFF);
        !std::mem::replace(&mut self.logged, true)
    }

    /// An `accept` succeeded.
    pub(super) fn accepted(&mut self) {
        self.logged = false;
    }
}

/// EMFILE or ENFILE (on Windows, WSAEMFILE).
fn out_of_descriptors(e: &io::Error) -> bool {
    #[cfg(unix)]
    const CODES: &[i32] = &[23, 24];
    #[cfg(windows)]
    const CODES: &[i32] = &[10024];
    e.raw_os_error().is_some_and(|c| CODES.contains(&c))
}

impl Redirects {
    /// Opens `rule`'s host port on the loopback and hands it to the NAT.
    pub fn add(&self, rule: Redir) -> Result<(), AddError> {
        if self.unserved() {
            return Err(AddError::NoNat);
        }
        let mut table = lock(&self.table);
        if table.iter().any(|e| e.rule.proto == rule.proto && e.rule.host_port == rule.host_port) {
            return Err(AddError::Active);
        }
        let at = SocketAddr::from((Ipv4Addr::LOCALHOST, rule.host_port));
        let sock = match rule.proto {
            Proto::Tcp => {
                let l = TcpListener::bind(at).map_err(AddError::Bind)?;
                l.set_nonblocking(true).map_err(AddError::Bind)?;
                Sock::Tcp(Arc::new(l))
            }
            Proto::Udp => {
                let u = UdpSocket::bind(at).map_err(AddError::Bind)?;
                u.set_nonblocking(true).map_err(AddError::Bind)?;
                Sock::Udp(Arc::new(u))
            }
        };
        table.push(Entry { rule, sock });
        drop(table);
        self.ring();
        Ok(())
    }

    /// Removes the redirection of `proto` from `host_port`; false when there is none. The NAT
    /// lets go of its listener at its next pass (it is rung now) and this waits for that, up to
    /// 100 ms, so the port is free when it returns, as stock's `del` closes the socket itself.
    pub fn del(&self, proto: Proto, host_port: u16) -> bool {
        let mut table = lock(&self.table);
        let before = table.len();
        table.retain(|e| !(e.rule.proto == proto && e.rule.host_port == host_port));
        let removed = table.len() != before;
        let generation = removed.then(|| {
            let mut d = lock(&self.deleted);
            *d += 1;
            *d
        });
        drop(table);
        if let Some(g) = generation {
            self.ring();
            self.await_release(g);
        }
        removed
    }

    /// Waits until the NAT has passed deletion `generation`, when one serves the table.
    fn await_release(&self, generation: u64) {
        let serving = match &*lock(&self.nat) {
            Service::Attached(w) => w.strong_count() > 0,
            _ => false,
        };
        // A NAT that exists but whose engine hasn't started (the machine is still coming up)
        // holds no listener to wait for.
        if !serving || !self.running.load(Ordering::Acquire) {
            return;
        }
        let released = lock(&self.released);
        // A timeout leaves the port busy a little longer: the add that follows answers as before.
        let _ = self.released_cv.wait_timeout_while(released, RELEASE_WAIT, |r| *r < generation);
    }

    /// The NAT dropped the listeners of deletions up to `generation` (from `take_changed`).
    pub(super) fn release(&self, generation: u64) {
        let mut r = lock(&self.released);
        if generation > *r {
            *r = generation;
            self.released_cv.notify_all();
        }
    }

    /// No NAT serves these, nor will one: the machine has none, or the one it had is gone. Not
    /// while the machine is still coming up (the NAT takes the table when it attaches).
    fn unserved(&self) -> bool {
        match &*lock(&self.nat) {
            Service::Pending => false,
            Service::Attached(w) => w.strong_count() == 0,
            Service::Absent => true,
        }
    }

    /// The machine has no NAT (link only): `add` refuses from now on.
    pub fn no_nat(&self) {
        *lock(&self.nat) = Service::Absent;
    }

    /// The machine is being reset: its NAT goes and a new one attaches to this table. Until it
    /// does, `add` is kept for it instead of answering `NO_NAT` (nothing but a reset calls
    /// this; a stop that ends the machine leaves the dead NAT answering `NO_NAT`).
    pub fn detach(&self) {
        let mut nat = lock(&self.nat);
        if matches!(*nat, Service::Attached(_)) {
            *nat = Service::Pending;
        }
    }

    /// The redirections, in the order added.
    pub fn list(&self) -> Vec<Redir> {
        lock(&self.table).iter().map(|e| e.rule).collect()
    }

    /// The NAT that serves these from now on; it takes the table at its first pass.
    pub(super) fn attach(&self, nat: &Arc<Shared>) {
        *lock(&self.nat) = Service::Attached(Arc::downgrade(nat));
        self.changed.store(true, Ordering::Release);
    }

    /// The listeners to poll, when the table changed since the last call (one atomic read
    /// when it didn't).
    /// With the deletions it reflects: pass them to [`Redirects::release`] once the old
    /// listeners are dropped.
    pub(super) fn take_changed(&self) -> Option<(Vec<Listener>, u64)> {
        if !self.changed.swap(false, Ordering::AcqRel) {
            return None;
        }
        self.running.store(true, Ordering::Release);
        let table = lock(&self.table);
        let generation = *lock(&self.deleted);
        Some((table.iter().map(|e| Listener::new(e.rule.guest_port, e.sock.clone())).collect(), generation))
    }

    fn ring(&self) {
        self.changed.store(true, Ordering::Release);
        if let Service::Attached(w) = &*lock(&self.nat)
            && let Some(nat) = w.upgrade()
        {
            nat.wake();
        }
    }
}
