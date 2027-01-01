//! Android's firewall rules and data usage, done by the kernel's nftables in the container's network
//! namespace, which the supervisor shares ([`crate::nft`]).

use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

use rustix::net::{AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType, netlink, recv, send, socket_with, sockopt};

use crate::errno::{Errno, Result};
use crate::nft;
use crate::rules::Policies;
use crate::table::Table;
use crate::usage::{Count, Usage, Way};

/// How old the counts may be for a reader that goes from entry to entry.
const FRESH: Duration = Duration::from_millis(50);

pub struct Traffic {
    /// None where the kernel has no nftables: the rules are kept and do nothing.
    socket: Option<OwnedFd>,
    policies: Policies,
    generation: u32,
    usage: Usage,
    read: Option<Instant>,
}

impl Traffic {
    pub fn new() -> Traffic {
        let socket = open().inspect_err(|e| {
            eprintln!("simee-supervisor: app firewall rules and data usage do nothing: nftables (CONFIG_NF_TABLES_INET): errno {}", e.0)
        });
        Traffic { socket: socket.ok(), policies: Policies::default(), generation: 0, usage: Usage::default(), read: None }
    }

    /// Puts the rules in Android's maps in force, if they changed.
    pub fn apply(&mut self, table: &mut Table) {
        let Some(socket) = &self.socket else { return };
        let new = Policies::read(table);
        if new == self.policies {
            return;
        }
        let generation = self.generation.wrapping_add(1);
        // The kernel took all of it or nothing: what it refused is tried again with the next change.
        match ask(socket, &nft::replace(&self.policies, &new, generation), Way::Out) {
            Ok(_) => (self.policies, self.generation) = (new, generation),
            Err(e) => eprintln!("simee-supervisor: the app firewall's rules were refused: errno {}", e.0),
        }
    }

    /// Brings Android's usage maps up to date; `now`: however new they are.
    pub fn count(&mut self, table: &mut Table, now: bool) {
        let Some(socket) = &self.socket else { return };
        if !now && self.read.is_some_and(|r| r.elapsed() < FRESH) {
            return;
        }
        for way in [Way::In, Way::Out] {
            match ask(socket, &nft::read(way), way) {
                Ok(counts) => self.usage.add(table, &counts),
                Err(e) => eprintln!("simee-supervisor: reading data usage: errno {}", e.0),
            }
        }
        self.read = Some(Instant::now());
    }
}

fn open() -> Result<OwnedFd> {
    let socket = socket_with(AddressFamily::NETLINK, SocketType::RAW, SocketFlags::CLOEXEC, Some(netlink::NETFILTER))?;
    // Android waits while the supervisor does: it must never wait for good.
    sockopt::set_socket_timeout(&socket, sockopt::Timeout::Recv, Some(Duration::from_secs(5)))?;
    ask(&socket, &nft::setup(), Way::Out)?;
    Ok(socket)
}

/// Sends a request and takes the answers up to the last.
fn ask(socket: &OwnedFd, request: &[u8], way: Way) -> Result<Vec<Count>> {
    // Whatever an earlier request left behind.
    while recv(socket, &mut [0; 1], RecvFlags::DONTWAIT | RecvFlags::TRUNC).is_ok() {}
    send(socket, request, SendFlags::empty())?;
    let (mut counts, mut room) = (Vec::new(), vec![0; 64 << 10]);
    loop {
        let (_, len) = recv(socket, &mut room[..], RecvFlags::empty())?;
        let answer = nft::answer(&room[..len.min(room.len())], way);
        counts.extend(answer.counts);
        match answer.end {
            Some(0) => return Ok(counts),
            Some(e) => return Err(Errno(e)),
            None => {}
        }
    }
}
