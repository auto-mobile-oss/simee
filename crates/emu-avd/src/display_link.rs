//! What an AVD's display link runs over, one pair of types for the emulator's display server
//! (`apps/emu`) and its clients (`sim-android`): a Unix socket at `<avd>/simee/display.sock` where
//! the host has them, an owner-only named pipe on Windows (`sim_winpipe::pipe`, named from the
//! AVD by [`sim_core::pipe::display_endpoint`]). The protocol above them (`sim_core::stream`) is
//! the same on both.

#[cfg(unix)]
pub use sim_core::net::{UnixListener as Listener, UnixStream as Stream};
#[cfg(windows)]
pub use sim_winpipe::pipe::{Listener, Stream};

use std::path::{Path, PathBuf};

/// Where the display server of the AVD in `avd_dir` listens: the socket's path, or the pipe's name.
pub fn endpoint(avd_dir: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        crate::state_dir(avd_dir).join("display.sock")
    }
    #[cfg(windows)]
    {
        PathBuf::from(sim_core::pipe::display_endpoint(avd_dir))
    }
}

/// Ends a connection for every handle on it, waking a read blocked on another: `shutdown(Both)`
/// on a socket, [`Stream::shutdown`] on a pipe.
pub fn shutdown(stream: &Stream) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        stream.shutdown(std::net::Shutdown::Both)
    }
    #[cfg(windows)]
    {
        stream.shutdown()
    }
}

/// Gives each read on `stream` at most `timeout`: `set_read_timeout` on a socket, a watchdog on a
/// pipe ([`Stream::set_read_timeout`]).
pub fn set_read_timeout(stream: &Stream, timeout: Option<std::time::Duration>) -> std::io::Result<()> {
    stream.set_read_timeout(timeout)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Write as _};

    use super::*;

    #[test]
    fn the_endpoint_serves_a_line_and_answers_it() {
        // `$TMPDIR` can be long enough to push the socket's path past `sun_path` (104 bytes on
        // macOS, with its NUL), so the Unix socket goes under `/tmp`, as sim-core's segment tests do.
        let base = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
        let dir = base.join(format!("emu-avd-display-link-{}.avd", std::process::id()));
        std::fs::create_dir_all(crate::state_dir(&dir)).expect("dir");
        let endpoint = endpoint(&dir);
        #[cfg(windows)]
        assert!(endpoint.to_string_lossy().starts_with(r"\\.\pipe\simee-display-"), "{endpoint:?}");
        let listener = Listener::bind(&endpoint).expect("bind");
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let mut line = String::new();
            BufReader::new(conn.try_clone().expect("clone")).read_line(&mut line).expect("read");
            conn.write_all(format!("got {line}").as_bytes()).expect("write");
        });
        let mut client = Stream::connect(&endpoint).expect("connect");
        client.write_all(b"hello\n").expect("send");
        let mut answer = String::new();
        BufReader::new(&mut client).read_line(&mut answer).expect("answer");
        assert_eq!(answer, "got hello\n");
        server.join().expect("server");
        shutdown(&client).expect("shutdown");
        std::fs::remove_dir_all(&dir).ok();
    }
}
