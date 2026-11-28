//! What the API's connections run over: a Unix socket where the host has them, a named pipe on
//! Windows (#246). [`Stream`] and [`Listener`] are the one pair of types the server, the client
//! and the handshake use; the wire protocol above them (a JSON line each way, the binary replies
//! after the line) is the same on both, byte for byte.
//!
//! **Unix.** They are `UnixStream` and `UnixListener`, unchanged.
//!
//! **Windows.** A named pipe, `\\.\pipe\simee-<user>` by default (`SIMEE_SOCKET` and `--socket`
//! take another name: [`sim_core::pipe`]). Chosen over loopback TCP with a token: a pipe is
//! reached by name and checked by the kernel against a security descriptor, so the server need
//! not store a secret, a port, or a file only its user can read, and it takes no firewall prompt.
//! The pipe is made with an access list of one entry, the account that started the server
//! ([`sim_core::pipe::owner_only_sddl`]): another user of the machine is refused when they open
//! it, and so are other machines (`accept_remote` is off). The pipe is created with
//! `FILE_FLAG_FIRST_PIPE_INSTANCE`, so a second server on a name in use fails to bind. A server
//! leaves nothing behind when it exits, where a socket file would be stale.
//!
//! What a pipe can't do that a socket can: wait with a deadline (so [`set_timeouts`] does nothing
//! there, and the handshake bounds its own wait), or close one direction.

#[cfg(unix)]
pub use sim_core::net::{UnixListener as Listener, UnixStream as Stream};

#[cfg(windows)]
pub use pipe::{Listener, Stream};

/// Gives each read and write on `stream` at most `timeout` (none: as long as it takes). On
/// Windows a pipe has no deadline, so this does nothing: a caller that needs one bounds the wait
/// itself (`Client::handshake` runs on a thread it stops waiting for).
pub fn set_timeouts(stream: &Stream, timeout: Option<std::time::Duration>) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        stream.set_read_timeout(timeout)?;
        stream.set_write_timeout(timeout)
    }
    #[cfg(windows)]
    {
        let _ = (stream, timeout);
        Ok(())
    }
}

#[cfg(windows)]
mod pipe {
    use std::io::{self, Read, Write};
    use std::path::Path;
    use std::process::Command;
    use std::sync::Arc;
    use std::time::Duration;

    use interprocess::os::windows::named_pipe::{DuplexPipeStream, PipeListener, PipeListenerOptions, pipe_mode};
    use interprocess::os::windows::security_descriptor::SecurityDescriptor;
    use widestring::U16CString;

    type Pipe = DuplexPipeStream<pipe_mode::Bytes>;

    fn invalid(message: String) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidInput, message)
    }

    /// One connection. Clones share the pipe, as a socket's `try_clone` does: the serve loop
    /// reads on one and writes on the other.
    #[derive(Clone, Debug)]
    pub struct Stream(Arc<Pipe>);

    impl Stream {
        /// Opens the pipe `path` names ([`sim_core::pipe::resolve`]). A pipe nobody serves is
        /// `NotFound` at once; one whose server is busy waits for it, briefly.
        pub fn connect(path: impl AsRef<Path>) -> io::Result<Stream> {
            let name = sim_core::pipe::resolve(path.as_ref().as_os_str()).map_err(invalid)?;
            let pipe = Pipe::connect_by_path_with_wait_mode(name, interprocess::ConnectWaitMode::Timeout(Duration::from_secs(5)))?;
            Ok(Stream(Arc::new(pipe)))
        }

        pub fn try_clone(&self) -> io::Result<Stream> {
            Ok(self.clone())
        }
    }

    /// A pipe whose other end closed reads as the end of the stream, as a socket's does.
    fn eof(read: io::Result<usize>) -> io::Result<usize> {
        match read {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(0),
            other => other,
        }
    }

    impl Read for Stream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut pipe: &Pipe = &self.0;
            eof(pipe.read(buf))
        }
    }

    impl Write for Stream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut pipe: &Pipe = &self.0;
            pipe.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.0.flush()
        }
    }

    /// The server's end: makes a pipe instance for each client that connects.
    pub struct Listener(PipeListener<pipe_mode::Bytes, pipe_mode::Bytes>);

    impl Listener {
        /// Creates the pipe `path` names, open to the account running this process and nobody
        /// else. `AddrInUse` when a server already has the name.
        pub fn bind(path: impl AsRef<Path>) -> io::Result<Listener> {
            let name = sim_core::pipe::resolve(path.as_ref().as_os_str()).map_err(invalid)?;
            let sddl = sim_core::pipe::owner_only_sddl(&current_sid()?).map_err(io::Error::other)?;
            let sddl = U16CString::from_str(&sddl).map_err(|e| io::Error::other(e.to_string()))?;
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
            Ok((Stream(Arc::new(self.0.accept()?)), ()))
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

    /// The SID of the account this process runs as, from `whoami` (System32's, by its full path:
    /// not whatever the search path finds first). Binding a pipe without it is an error, never a
    /// pipe with a looser access list.
    fn current_sid() -> io::Result<String> {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let out = Command::new(Path::new(&root).join("System32").join("whoami.exe")).args(["/user", "/fo", "csv", "/nh"]).output()?;
        let text = String::from_utf8_lossy(&out.stdout);
        match sim_core::pipe::sid_from_whoami(&text) {
            Some(sid) if out.status.success() => Ok(sid),
            _ => Err(io::Error::other(format!(
                "can't tell which account this is, to make its pipe private: `whoami /user` gave {}",
                text.trim()
            ))),
        }
    }
}

/// An endpoint for a test: a socket path under the temp dir when it fits a `sockaddr_un` (104
/// bytes on macOS), else under `/tmp`, since build wrappers point `TMPDIR` at long private
/// directories; a pipe name on Windows. Nothing serves it yet.
#[cfg(test)]
pub(crate) fn test_endpoint(name: &str) -> std::path::PathBuf {
    #[cfg(unix)]
    {
        let path = std::env::temp_dir().join(name);
        let path = if path.as_os_str().len() < 100 { path } else { std::path::PathBuf::from("/tmp").join(name) };
        std::fs::remove_file(&path).ok();
        path
    }
    #[cfg(windows)]
    {
        std::path::PathBuf::from(format!(r"\\.\pipe\simee-test-{name}"))
    }
}

/// Two connected streams, as a socket pair is.
#[cfg(test)]
pub(crate) fn pair() -> (Stream, Stream) {
    #[cfg(unix)]
    {
        Stream::pair().expect("pair")
    }
    #[cfg(windows)]
    {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = test_endpoint(&format!("pair-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let listener = Listener::bind(&path).expect("bind");
        let ours = Stream::connect(&path).expect("connect");
        (ours, listener.accept().expect("accept").0)
    }
}
