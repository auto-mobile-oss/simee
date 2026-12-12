//! The named-pipe streams the API (`sim-api`'s `transport`) and the display link (`emu_avd::display_link`)
//! run over, safe and blocking: [`Stream`] is one connection, [`Listener`] the server's end. The
//! pipe is open to the account that made it and nobody else ([`sim_core::pipe::owner_only_sddl`]),
//! and a client checks who serves it before it sends a byte ([`Stream::connect`]).
//!
//! What a pipe can't do that a socket can: wait with a deadline, or close one direction.
//! [`Stream::set_read_timeout`] gives a read a deadline with a watchdog, and [`Stream::shutdown`] ends the connection for every clone, and wakes a read another thread is
//! blocked in.

use std::io::{self, Read, Write};
use std::os::windows::io::AsHandle as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use interprocess::os::windows::named_pipe::{DuplexPipeStream, PipeListener, PipeListenerOptions, pipe_mode};
use interprocess::os::windows::security_descriptor::SecurityDescriptor;
use widestring::U16CString;

/// The pipe's type, for the code that has to name it (a test that impersonates a client).
pub type Pipe = DuplexPipeStream<pipe_mode::Bytes>;

/// `ERROR_OPERATION_ABORTED`: what a read answers when [`Stream::shutdown`] cancelled it.
const OPERATION_ABORTED: i32 = 995;

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

struct Shared {
    pipe: Pipe,
    /// Set by [`Stream::shutdown`]: reads end and writes fail from then on.
    closed: AtomicBool,
    /// Reads that passed the `closed` check and have not returned: [`Stream::shutdown`] cancels
    /// until there are none, so a read about to block is not missed.
    reading: AtomicUsize,
    /// [`Stream::set_read_timeout`], in milliseconds; 0 for none.
    read_timeout_ms: AtomicU64,
}

/// One connection. Clones share the pipe, as a socket's `try_clone` does: the serve loop
/// reads on one and writes on the other.
#[derive(Clone)]
pub struct Stream(Arc<Shared>);

impl std::fmt::Debug for Stream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Stream")
    }
}

impl Stream {
    fn new(pipe: Pipe) -> Stream {
        Stream(Arc::new(Shared { pipe, closed: AtomicBool::new(false), reading: AtomicUsize::new(0), read_timeout_ms: AtomicU64::new(0) }))
    }

    /// Opens the pipe `path` names ([`sim_core::pipe::resolve`]) and checks its server. A pipe
    /// nobody serves is `NotFound` at once; one whose server is busy waits for it, briefly; one
    /// served by, or owned by, another account is `PermissionDenied`.
    pub fn connect(path: impl AsRef<Path>) -> io::Result<Stream> {
        let name = sim_core::pipe::resolve(path.as_ref().as_os_str()).map_err(invalid)?;
        let handle = crate::connect(&name, Duration::from_secs(5))?;
        let pipe = Pipe::try_from(handle).map_err(io::Error::from)?;
        let (server, ours) = (crate::server_user_sid(pipe.as_handle())?, crate::current_user_sid()?);
        let owner = crate::owner_sid(pipe.as_handle())?;
        if owner != ours {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("the pipe {name} is owned by {owner}, not by this account ({ours}): nothing was sent"),
            ));
        }
        if server != ours {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("the server on {name} runs as {server}, not as this account ({ours}): nothing was sent"),
            ));
        }
        Ok(Stream::new(pipe))
    }

    pub fn try_clone(&self) -> io::Result<Stream> {
        Ok(self.clone())
    }

    /// Ends the connection for every clone of this stream: reads return the end of the stream
    /// (one blocked on another thread is woken), writes fail, and the other end sees the pipe
    /// close once the last clone drops. The argument is a socket's `shutdown(how)`; a pipe ends
    /// both directions. A read that is between its check and its wait when this runs is
    /// cancelled by a later pass: this waits (at most 5 s) until no read is in flight.
    pub fn shutdown(&self, _how: std::net::Shutdown) -> io::Result<()> {
        self.0.closed.store(true, Ordering::SeqCst);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match crate::cancel_io(self.0.pipe.as_handle()) {
                // Nothing was in flight.
                Err(e) if e.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_NOT_FOUND as i32) => {}
                Err(e) => return Err(e),
                Ok(()) => {}
            }
            if self.0.reading.load(Ordering::SeqCst) == 0 || std::time::Instant::now() >= deadline {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Gives each read on this stream (and its clones) at most `timeout` (none: as long as it
    /// takes), after which it fails with `TimedOut`. A pipe has no deadline of its own: a read
    /// with one has a watchdog thread that cancels it ([`crate::cancel_io`]), so a read that
    /// times out also cancels a write another thread has waiting.
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        let ms = match timeout {
            None => 0,
            Some(t) if t.is_zero() => return Err(io::Error::new(io::ErrorKind::InvalidInput, "a read timeout of zero")),
            Some(t) => u64::try_from(t.as_millis()).unwrap_or(u64::MAX).max(1),
        };
        self.0.read_timeout_ms.store(ms, Ordering::Release);
        Ok(())
    }

    /// One read, cancelled after the read timeout if it is still waiting.
    fn read_with_deadline(&self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let shared = self.0.clone();
        let watchdog = std::thread::Builder::new().name("pipe-read-timeout".into()).spawn(move || {
            // Disconnected when the read returns: nothing to cancel.
            if wait.recv_timeout(timeout) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                let _ = crate::cancel_io(shared.pipe.as_handle());
                return true;
            }
            false
        })?;
        let mut pipe: &Pipe = &self.0.pipe;
        let read = pipe.read(buf);
        drop(done);
        let timed_out = watchdog.join().unwrap_or(false);
        match read {
            Err(e) if timed_out && e.raw_os_error() == Some(OPERATION_ABORTED) => {
                Err(io::Error::new(io::ErrorKind::TimedOut, "the pipe's read timed out"))
            }
            other => eof(other),
        }
    }

    /// The pipe, for the test that has its server impersonate the client.
    #[cfg(any(test, feature = "testing"))]
    pub fn pipe(&self) -> &Pipe {
        &self.0.pipe
    }
}

/// A pipe whose other end closed, or that was shut down here, reads as the end of the stream, as
/// a socket's does.
fn eof(read: io::Result<usize>) -> io::Result<usize> {
    match read {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe || e.raw_os_error() == Some(OPERATION_ABORTED) => Ok(0),
        other => other,
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // Registered before the check: `shutdown` sets `closed`, then cancels until no read is
        // registered, so a read either sees `closed` or is cancelled.
        self.0.reading.fetch_add(1, Ordering::SeqCst);
        let read = self.read_registered(buf);
        self.0.reading.fetch_sub(1, Ordering::SeqCst);
        read
    }
}

impl Stream {
    fn read_registered(&self, buf: &mut [u8]) -> io::Result<usize> {
        if self.0.closed.load(Ordering::SeqCst) {
            return Ok(0);
        }
        match self.0.read_timeout_ms.load(Ordering::Acquire) {
            0 => {
                let mut pipe: &Pipe = &self.0.pipe;
                eof(pipe.read(buf))
            }
            ms => self.read_with_deadline(buf, Duration::from_millis(ms)),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.0.closed.load(Ordering::Acquire) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        let mut pipe: &Pipe = &self.0.pipe;
        pipe.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.pipe.flush()
    }
}

/// The server's end: makes a pipe instance for each client that connects.
pub struct Listener(PipeListener<pipe_mode::Bytes, pipe_mode::Bytes>);

impl Listener {
    /// Creates the pipe `path` names, open to the account running this process and nobody
    /// else. `AddrInUse` when a server already has the name.
    pub fn bind(path: impl AsRef<Path>) -> io::Result<Listener> {
        let sddl = sim_core::pipe::owner_only_sddl(&crate::current_user_sid()?).map_err(io::Error::other)?;
        Self::bind_sddl(path, &sddl)
    }

    /// `bind` with the security descriptor `sddl` instead of the owner-only one.
    #[cfg(any(test, feature = "testing"))]
    pub fn bind_with(path: impl AsRef<Path>, sddl: &str) -> io::Result<Listener> {
        Self::bind_sddl(path, sddl)
    }

    fn bind_sddl(path: impl AsRef<Path>, sddl: &str) -> io::Result<Listener> {
        let name = sim_core::pipe::resolve(path.as_ref().as_os_str()).map_err(invalid)?;
        let sddl = U16CString::from_str(sddl).map_err(|e| io::Error::other(e.to_string()))?;
        let listener = PipeListenerOptions::new()
            .path(name)
            .security_descriptor(Some(SecurityDescriptor::deserialize(&sddl)?))
            .create_duplex::<pipe_mode::Bytes>()
            .map_err(|e| match e.kind() {
                // `FILE_FLAG_FIRST_PIPE_INSTANCE` on a name that exists.
                io::ErrorKind::PermissionDenied => io::Error::new(io::ErrorKind::AddrInUse, format!("the pipe is in use: {e}")),
                _ => e,
            })?;
        Ok(Listener(listener))
    }

    /// Waits for a client.
    pub fn accept(&self) -> io::Result<(Stream, ())> {
        Ok((Stream::new(self.0.accept()?), ()))
    }

    pub fn incoming(&self) -> Incoming<'_> {
        Incoming(self)
    }
}

pub struct Incoming<'a>(&'a Listener);

impl Iterator for Incoming<'_> {
    type Item = io::Result<Stream>;

    fn next(&mut self) -> Option<Self::Item> {
        Some(self.0.accept().map(|(stream, ())| stream))
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader};

    use super::*;

    fn name(tag: &str) -> String {
        format!(r"\\.\pipe\simee-test-winpipe-{tag}-{}", std::process::id())
    }

    #[test]
    fn bytes_cross_in_both_directions_and_a_closed_end_reads_as_the_end() {
        let path = name("echo");
        let listener = Listener::bind(&path).expect("bind");
        let server = std::thread::spawn(move || {
            let (mut conn, ()) = listener.accept().expect("accept");
            let mut line = String::new();
            BufReader::new(conn.try_clone().expect("clone")).read_line(&mut line).expect("read");
            conn.write_all(line.to_uppercase().as_bytes()).expect("write");
        });
        let mut client = Stream::connect(&path).expect("connect");
        client.write_all(b"hello\n").expect("send");
        let mut back = String::new();
        client.read_to_string(&mut back).expect("until the server closes");
        assert_eq!(back, "HELLO\n");
        server.join().expect("server");
    }

    #[test]
    fn a_second_server_on_a_name_in_use_is_refused() {
        let path = name("twice");
        let _first = Listener::bind(&path).expect("bind");
        let error = Listener::bind(&path).err().expect("a second bind fails");
        assert_eq!(error.kind(), io::ErrorKind::AddrInUse, "{error}");
    }

    #[test]
    fn a_read_with_a_deadline_times_out_and_the_stream_goes_on() {
        let path = name("deadline");
        let listener = Listener::bind(&path).expect("bind");
        let mut client = Stream::connect(&path).expect("connect");
        let (mut server, ()) = listener.accept().expect("accept");
        client.set_read_timeout(Some(Duration::from_millis(100))).expect("timeout");
        let start = std::time::Instant::now();
        let error = client.read(&mut [0u8; 1]).expect_err("nobody writes");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
        server.write_all(b"x").expect("write");
        let mut byte = [0u8; 1];
        assert_eq!(client.read(&mut byte).expect("a read in time"), 1);
        assert!(client.set_read_timeout(Some(Duration::ZERO)).is_err());
    }

    /// A shutdown that lands as the other thread is about to block in its read must still end it:
    /// many rounds with no sleep, so some land between the check and the wait.
    #[test]
    fn a_shutdown_racing_a_read_never_leaves_it_waiting() {
        let path = name("race");
        let listener = Listener::bind(&path).expect("bind");
        for _ in 0..200 {
            let client = Stream::connect(&path).expect("connect");
            let (_held, ()) = listener.accept().expect("accept");
            let mut reader = client.try_clone().expect("clone");
            let reading = std::thread::spawn(move || reader.read(&mut [0u8; 1]));
            client.shutdown(std::net::Shutdown::Both).expect("shutdown");
            assert_eq!(reading.join().expect("reader").expect("read"), 0);
        }
    }

    #[test]
    fn shutdown_wakes_a_read_blocked_on_another_clone() {
        let path = name("shutdown");
        let listener = Listener::bind(&path).expect("bind");
        let client = Stream::connect(&path).expect("connect");
        let (_held, ()) = listener.accept().expect("accept");
        let mut reader = client.try_clone().expect("clone");
        let reading = std::thread::spawn(move || {
            let mut byte = [0u8; 1];
            reader.read(&mut byte)
        });
        // Long enough for the read to be waiting; the test passes either way if it isn't yet,
        // because a shut down stream reads as ended.
        std::thread::sleep(Duration::from_millis(200));
        client.shutdown(std::net::Shutdown::Both).expect("shutdown");
        assert_eq!(reading.join().expect("reader").expect("read"), 0);
        let mut client = client;
        assert_eq!(client.write(b"x").expect_err("closed").kind(), io::ErrorKind::BrokenPipe);
    }
}
