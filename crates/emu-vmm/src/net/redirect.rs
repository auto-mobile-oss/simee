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
//! guest's port from 10.0.2.2 at the client's port, and what the guest sends back to that
//! address goes to the client from the host port, until the pair is idle for a minute.
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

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
}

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
    nat: Mutex<Option<Weak<Shared>>>,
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
}

impl Redirects {
    /// Opens `rule`'s host port on the loopback and hands it to the NAT.
    pub fn add(&self, rule: Redir) -> Result<(), AddError> {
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

    /// Removes the redirection of `proto` from `host_port`; false when there is none. Its
    /// listener closes once the NAT lets go of it, at its next pass (it is rung now).
    pub fn del(&self, proto: Proto, host_port: u16) -> bool {
        let mut table = lock(&self.table);
        let before = table.len();
        table.retain(|e| !(e.rule.proto == proto && e.rule.host_port == host_port));
        let removed = table.len() != before;
        drop(table);
        if removed {
            self.ring();
        }
        removed
    }

    /// The redirections, in the order added.
    pub fn list(&self) -> Vec<Redir> {
        lock(&self.table).iter().map(|e| e.rule).collect()
    }

    /// The NAT that serves these from now on; it takes the table at its first pass.
    pub(super) fn attach(&self, nat: &Arc<Shared>) {
        *lock(&self.nat) = Some(Arc::downgrade(nat));
        self.changed.store(true, Ordering::Release);
    }

    /// The listeners to poll, when the table changed since the last call (one atomic read
    /// when it didn't).
    pub(super) fn take_changed(&self) -> Option<Vec<Listener>> {
        if !self.changed.swap(false, Ordering::AcqRel) {
            return None;
        }
        Some(lock(&self.table).iter().map(|e| Listener { guest_port: e.rule.guest_port, sock: e.sock.clone(), ready: false }).collect())
    }

    fn ring(&self) {
        self.changed.store(true, Ordering::Release);
        if let Some(nat) = lock(&self.nat).as_ref().and_then(Weak::upgrade) {
            nat.wake();
        }
    }
}
