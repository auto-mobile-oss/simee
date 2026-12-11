//! The head unit's connection to a phone over a byte stream (a forwarded adb port, a USB
//! accessory, a test pipe): the version exchange, the TLS handshake carried in control messages,
//! the authentication message, then messages in and out with encrypted frames decrypted one by
//! one. Blocking, one thread; the caller sets the stream's timeouts.

use std::io::{Read, Write};

use rustls::ClientConnection;

use crate::control::{self, Control, Event, id};
use crate::frame::{Assembler, Frame, FrameReader, Message, split};
use crate::tls::Credentials;
use crate::{Error, protocol};

/// A connected, authenticated head unit.
pub struct Connection<T> {
    io: T,
    frames: FrameReader,
    assembler: Assembler,
    tls: ClientConnection,
    established: bool,
}

/// Gives rustls the next bytes of `input`. After a `close_notify` rustls takes nothing more (it
/// returns `Ok(0)`), so bytes that follow one are an error, not something to retry.
fn feed(tls: &mut ClientConnection, input: &mut &[u8]) -> Result<(), Error> {
    if tls.read_tls(input)? == 0 {
        return Err(protocol("bytes after the TLS connection was closed"));
    }
    Ok(())
}

const HUNG_UP: [std::io::ErrorKind; 4] = [
    std::io::ErrorKind::BrokenPipe,
    std::io::ErrorKind::ConnectionReset,
    std::io::ErrorKind::ConnectionAborted,
    std::io::ErrorKind::UnexpectedEof,
];

fn refused(when: &str) -> Error {
    Error::Tls(format!(
        "the phone closed the connection {when}: before the handshake is done, that usually means it didn't accept the certificate"
    ))
}

/// A write that fails because the phone is gone is the same refusal as a read that finds the end.
fn hung_up(e: Error) -> Error {
    match e {
        Error::Io(io) if HUNG_UP.contains(&io.kind()) => refused("during the TLS handshake"),
        e => e,
    }
}

impl<T: Read + Write> Connection<T> {
    /// Offers `version`, runs the TLS handshake with the user's credentials and tells the phone
    /// it's done. Every failure says which step: a phone that doesn't accept the certificate
    /// hangs up during the handshake.
    pub fn connect(io: T, credentials: &Credentials, version: (u16, u16)) -> Result<Self, Error> {
        let mut c =
            Self { io, frames: FrameReader::default(), assembler: Assembler::default(), tls: credentials.client()?, established: false };
        c.send_plain(&control::version_request(version.0, version.1))?;
        let (major, minor, status) = control::parse_version_response(&c.recv_plain("the version response")?)?;
        if status != control::VERSION_MATCH {
            return Err(Error::VersionMismatch { major, minor });
        }
        c.handshake().map_err(hung_up)?;
        c.send_plain(&control::auth_complete(true))?;
        c.established = true;
        Ok(c)
    }

    fn handshake(&mut self) -> Result<(), Error> {
        loop {
            self.flush_handshake()?;
            if !self.tls.is_handshaking() {
                return Ok(());
            }
            let m = self.recv_plain("the TLS handshake")?;
            if m.id()? != id::SSL_HANDSHAKE {
                return Err(protocol(format!("message {:#x} during the TLS handshake", m.id()?)));
            }
            let mut body = m.body();
            while !body.is_empty() {
                feed(&mut self.tls, &mut body)?;
                self.tls.process_new_packets().map_err(|e| Error::Tls(e.to_string()))?;
            }
        }
    }

    fn flush_handshake(&mut self) -> Result<(), Error> {
        let bytes = self.drain_tls()?;
        if bytes.is_empty() {
            return Ok(());
        }
        // The handshake is plain frames; a flight can exceed one frame, so cut it like a message.
        self.send_plain(&control::ssl_handshake(&bytes))
    }

    fn drain_tls(&mut self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::new();
        while self.tls.wants_write() {
            self.tls.write_tls(&mut out)?;
        }
        Ok(out)
    }

    fn write_frames(&mut self, frames: &[Frame]) -> Result<(), Error> {
        let mut wire = Vec::new();
        for f in frames {
            wire.extend_from_slice(&f.encode());
        }
        self.io.write_all(&wire)?;
        self.io.flush()?;
        Ok(())
    }

    fn send_plain(&mut self, m: &Message) -> Result<(), Error> {
        self.write_frames(&split(m))
    }

    /// Sends a message; an encrypted one goes out one TLS record per frame.
    pub fn send(&mut self, m: &Message) -> Result<(), Error> {
        if !m.encrypted() {
            return self.send_plain(m);
        }
        if !self.established {
            return Err(protocol("an encrypted message before the handshake is done"));
        }
        let mut frames = split(m);
        for f in &mut frames {
            self.tls.writer().write_all(&f.payload)?;
            f.payload = self.drain_tls()?;
        }
        self.write_frames(&frames)
    }

    fn read_frame(&mut self, what: &str) -> Result<Frame, Error> {
        loop {
            if let Some(f) = self.frames.next_frame()? {
                return Ok(f);
            }
            let mut buf = [0u8; 16 * 1024];
            let n = self.io.read(&mut buf)?;
            if n == 0 {
                return Err(if self.established { Error::Closed } else { refused(&format!("while waiting for {what}")) });
            }
            self.frames.push(&buf[..n]);
        }
    }

    fn recv_plain(&mut self, what: &str) -> Result<Message, Error> {
        loop {
            let f = self.read_frame(what)?;
            if f.encrypted() {
                return Err(protocol(format!("an encrypted frame while waiting for {what}")));
            }
            if let Some(m) = self.assembler.push(f)? {
                return Ok(m);
            }
        }
    }

    fn decrypt(&mut self, payload: &[u8]) -> Result<Vec<u8>, Error> {
        let mut rest = payload;
        while !rest.is_empty() {
            feed(&mut self.tls, &mut rest)?;
            self.tls.process_new_packets().map_err(|e| Error::Tls(e.to_string()))?;
        }
        let mut plain = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match self.tls.reader().read(&mut buf) {
                Ok(0) => break,
                Ok(n) => plain.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(plain)
    }

    /// The next whole message, decrypted.
    pub fn recv(&mut self) -> Result<Message, Error> {
        loop {
            let mut f = self.read_frame("a message")?;
            // Past the handshake every frame is a TLS record: a plain one would let a peer splice
            // unauthenticated bytes into a message.
            if !f.encrypted() {
                return Err(protocol("a plain frame after the handshake"));
            }
            f.payload = self.decrypt(&f.payload)?;
            if f.payload.is_empty() {
                // A TLS record with no application data (a session ticket, a close_notify).
                continue;
            }
            if let Some(m) = self.assembler.push(f)? {
                return Ok(m);
            }
        }
    }

    /// Answers the phone with `control` until a request changes something worth reporting.
    pub fn pump(&mut self, control: &mut Control) -> Result<Event, Error> {
        loop {
            let m = self.recv()?;
            let reply = control.handle(&m)?;
            for r in &reply.messages {
                self.send(r)?;
            }
            if let Some(event) = reply.event {
                return Ok(event);
            }
        }
    }

    pub fn into_inner(self) -> T {
        self.io
    }
}
