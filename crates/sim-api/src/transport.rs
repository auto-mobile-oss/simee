//! What the API's connections run over: a Unix socket where the host has them, a named pipe on
//! Windows (#246). [`Stream`] and [`Listener`] are the one pair of types the server, the client
//! and the handshake use; the wire protocol above them (a JSON line each way, the binary replies
//! after the line) is the same on both, byte for byte.
//!
//! **Unix.** They are `UnixStream` and `UnixListener`, unchanged.
//!
//! **Windows.** A named pipe, `\\.\pipe\simee-<SID>` by default (`SIMEE_SOCKET` and `--socket`
//! take another name: [`sim_core::pipe`]). Chosen over loopback TCP with a token: a pipe is
//! reached by name and checked by the kernel against a security descriptor, so the server need
//! not store a secret, a port, or a file only its user can read, and it takes no firewall prompt.
//! The pipe is made with an access list of one entry, the account that started the server
//! ([`sim_core::pipe::owner_only_sddl`]): another user of the machine is refused when they open
//! it, and so are other machines (`accept_remote` is off). The pipe is created with
//! `FILE_FLAG_FIRST_PIPE_INSTANCE`, so a second server on a name in use fails to bind. A server
//! leaves nothing behind when it exits, where a socket file would be stale.
//!
//! Pipe names are global, so a local account could create a pipe named like yours before your
//! server starts. A client therefore opens its end at `SECURITY_IDENTIFICATION` (the server can
//! see who connected but can't act as it) and, before it sends a byte, checks that the process
//! serving the pipe runs as the same account and that the pipe's owner is this account too
//! (`sim-winpipe`). The owner is the creator's, set when the pipe is made, so it holds even if
//! Windows reports another process as the server. All three are in [`Stream::connect`], so
//! every client has them, `simee call` included.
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

/// The longest path a Unix socket can have here, in bytes: `sockaddr_un`'s `sun_path` (104 on
/// macOS and the BSDs, 108 on Linux) less the NUL that ends it.
#[cfg(unix)]
pub const MAX_SOCKET_PATH: usize = if cfg!(any(target_os = "linux", target_os = "android")) { 107 } else { 103 };

/// Refuses a socket path longer than [`MAX_SOCKET_PATH`], saying so and what to do (#725), where
/// `bind` and `connect` would fail with only "path must be shorter than SUN_LEN". The server and
/// the client both check, so `simee serve`, the desktop and every CLI command say the same.
#[cfg(unix)]
pub fn check_socket_path(path: &std::path::Path) -> std::io::Result<()> {
    let len = path.as_os_str().len();
    if len <= MAX_SOCKET_PATH {
        return Ok(());
    }
    Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, socket_path_too_long(len)))
}

/// Why a socket path of `len` bytes can't be used, and a shorter one to use instead.
#[cfg(unix)]
fn socket_path_too_long(len: usize) -> String {
    format!(
        "the socket path is {len} bytes, longer than the {MAX_SOCKET_PATH} a Unix socket's path can have on this host: \
         set SIMEE_SOCKET (or --socket) to a shorter path, such as /tmp/simee.sock"
    )
}

/// A pipe name has no such limit.
#[cfg(windows)]
pub fn check_socket_path(_: &std::path::Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(windows)]
mod pipe {
    use std::io::{self, Read, Write};
    use std::os::windows::io::AsHandle as _;
    use std::path::Path;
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
        /// Opens the pipe `path` names ([`sim_core::pipe::resolve`]) and checks its server. A pipe
        /// nobody serves is `NotFound` at once; one whose server is busy waits for it, briefly; one
        /// served by, or owned by, another account is `PermissionDenied`.
        pub fn connect(path: impl AsRef<Path>) -> io::Result<Stream> {
            let name = sim_core::pipe::resolve(path.as_ref().as_os_str()).map_err(invalid)?;
            let handle = sim_winpipe::connect(&name, Duration::from_secs(5))?;
            let pipe = Pipe::try_from(handle).map_err(io::Error::from)?;
            let (server, ours) = (sim_winpipe::server_user_sid(pipe.as_handle())?, sim_winpipe::current_user_sid()?);
            let owner = sim_winpipe::owner_sid(pipe.as_handle())?;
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
            Ok(Stream(Arc::new(pipe)))
        }

        pub fn try_clone(&self) -> io::Result<Stream> {
            Ok(self.clone())
        }

        /// The pipe, for the test that has its server impersonate the client.
        #[cfg(test)]
        pub(super) fn pipe(&self) -> &Pipe {
            &self.0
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
            let sddl = sim_core::pipe::owner_only_sddl(&sim_winpipe::current_user_sid()?).map_err(io::Error::other)?;
            Self::bind_with(path, &sddl)
        }

        /// `bind` with the security descriptor `sddl` instead of the owner-only one.
        pub(super) fn bind_with(path: impl AsRef<Path>, sddl: &str) -> io::Result<Listener> {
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

#[cfg(all(test, windows))]
mod tests {
    use std::io::{self, Read as _, Write as _};
    use std::os::windows::io::AsHandle as _;
    use std::path::PathBuf;
    use std::sync::mpsc::channel;

    use interprocess::os::windows::named_pipe::{DuplexPipeStream, pipe_mode};

    use super::*;

    /// `ERROR_BAD_IMPERSONATION_LEVEL`: what a token that only identifies its owner answers when
    /// something is opened with it.
    const BAD_LEVEL: i32 = 1346;

    /// Serves one client that connects with `connect`, has the server impersonate it, and has the
    /// server open this test's own executable (which the account can read) while it does. The
    /// result is that open's.
    fn server_opens_a_file_as(
        tag: &str,
        connect: fn(&std::path::Path) -> Box<dyn std::io::Write + Send>,
    ) -> std::io::Result<std::fs::File> {
        let path = PathBuf::from(format!(r"\\.\pipe\simee-test-impersonation-{tag}-{}", std::process::id()));
        let listener = Listener::bind(&path)?;
        let (done, wait) = channel::<()>();
        let client = std::thread::spawn(move || {
            let mut client = connect(&path);
            client.write_all(b"x").expect("write");
            client.flush().expect("flush");
            // Held open while the server impersonates it.
            let _ = wait.recv();
        });
        let (server, _) = listener.accept()?;
        // A server may only impersonate a client it has read from.
        let mut byte = [0u8; 1];
        let mut pipe = server.pipe();
        pipe.read_exact(&mut byte)?;
        let opened = {
            let _impersonating = server.pipe().impersonate_client()?;
            std::fs::File::open(std::env::current_exe()?)
        };
        drop(done);
        client.join().expect("the client ends");
        opened
    }

    /// `ERROR_INVALID_OWNER`: the token may not make that SID an object's owner.
    const INVALID_OWNER: i32 = 1307;

    #[test]
    fn a_pipe_another_account_owns_is_refused_and_ours_is_not() {
        let me = sim_winpipe::current_user_sid().expect("sid");
        let path = PathBuf::from(format!(r"\\.\pipe\simee-test-owner-{}", std::process::id()));
        let ours = Listener::bind(&path).expect("bind");
        let client = Stream::connect(&path).expect("a pipe this account owns is accepted");
        assert_eq!(sim_winpipe::owner_sid(client.pipe().as_handle()).expect("owner"), me);
        drop((client, ours));

        // The nearest to another account's pipe a test can make: a pipe whose owner is the
        // Administrators group (`BA`), which an elevated token may assign (CI's runner is elevated)
        // and the account's own SID is not. A real second account needs a second logon.
        let foreign = format!("O:BAD:P(A;;GA;;;{me})");
        let path = PathBuf::from(format!(r"\\.\pipe\simee-test-owner-foreign-{}", std::process::id()));
        let _squatter = match Listener::bind_with(&path, &foreign) {
            Ok(listener) => listener,
            Err(e) if e.raw_os_error() == Some(INVALID_OWNER) => {
                eprintln!("skipped: this token can't make the Administrators group a pipe's owner (not elevated): {e}");
                return;
            }
            Err(e) => panic!("bind: {e}"),
        };
        let error = Stream::connect(&path).expect_err("a pipe the Administrators group owns is refused");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        assert!(error.to_string().contains("S-1-5-32-544"), "names the owner: {error}");
    }

    #[test]
    fn a_server_that_impersonates_a_client_gets_a_token_that_only_identifies_it() {
        // The control: a pipe opened the default way (what `CreateFile` does when asked for nothing
        // else) lets its server act as the client, so this test can tell the difference.
        let default = server_opens_a_file_as("default", |path| {
            Box::new(DuplexPipeStream::<pipe_mode::Bytes>::connect_by_path(path).expect("connect"))
        });
        assert!(default.is_ok(), "an impersonating server opens the file as the client: {default:?}");
        let ours = server_opens_a_file_as("identification", |path| Box::new(Stream::connect(path).expect("connect")));
        let error = ours.expect_err("an identification-level token can't open a file");
        assert_eq!(error.raw_os_error(), Some(BAD_LEVEL), "{error}");
    }
}
