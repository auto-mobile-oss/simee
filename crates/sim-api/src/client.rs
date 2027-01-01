//! The API's client as front ends name it. The connection and its handshake are
//! `simee-api-engine`'s; the handshake reads the method table, so this registers it first: a
//! client is often the first thing a process does with this crate (#2633).

use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::time::Duration;

use sim_api_engine::Client as Connection;

use crate::table::register_table;
use crate::transport::Stream;

/// A connection to a running server.
pub struct Client(Connection);

impl Client {
    /// Connects to the server on `path`. A missing or stale socket (nothing listening) fails at
    /// once rather than waiting; a path too long for a socket says so, as the server does.
    pub fn connect(path: &Path) -> std::io::Result<Client> {
        register_table();
        Connection::connect(path).map(Client)
    }

    pub fn from_stream(stream: Stream) -> Client {
        register_table();
        Client(Connection::from_stream(stream))
    }

    /// Connects and checks that the server is this build with this environment, within `timeout`.
    pub fn handshake(path: &Path, timeout: Duration) -> Result<Client, String> {
        register_table();
        Connection::handshake(path, timeout).map(Client)
    }

    /// [`Client::handshake`] for another simee program of this build (the desktop window, `simee
    /// serve`), whose executable differs.
    pub fn handshake_peer(path: &Path, timeout: Duration) -> Result<Client, String> {
        register_table();
        Connection::handshake_peer(path, timeout).map(Client)
    }
}

impl Deref for Client {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.0
    }
}

impl DerefMut for Client {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.0
    }
}
