//! The Android Auto projection protocol's head unit side (#2244). See `MAP.md`.

#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod control;
pub mod credentials;
pub mod discovery;
pub mod frame;
pub mod proto;
#[cfg(feature = "tls")]
pub mod session;
#[cfg(feature = "tls")]
pub mod tls;

/// Why a frame, a message or the connection was refused.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// The peer sent bytes that don't follow the protocol.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// The phone speaks a protocol version this head unit doesn't.
    #[error("the phone refused protocol version {major}.{minor}")]
    VersionMismatch { major: u16, minor: u16 },
    /// The TLS handshake or a record failed (the phone didn't accept the certificate, usually).
    #[error("TLS: {0}")]
    Tls(String),
    /// The stream ended.
    #[error("the phone closed the connection")]
    Closed,
}

pub(crate) fn protocol(msg: impl Into<String>) -> Error {
    Error::Protocol(msg.into())
}
