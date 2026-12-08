//! What the camera feed ([`crate::feed`]) runs over: a Unix socket where the host has them, an
//! owner-only named pipe on Windows (`sim_winpipe::pipe`), the same pair of types the display link
//! uses (`emu_avd::display_link`). The protocol above them is the same on both.
//!
//! What a pipe can't do that a socket can, and what the feed does about it:
//!
//! - Poll for a closed peer: [`peer_gone`] answers `false` on Windows, so a reader that leaves
//!   while its source is failing to open or silent is noticed at the next frame write (or when the
//!   feed stops), not within [`crate::feed::POLL`].
//! - Time a write out: [`set_write_timeout`] does nothing there. A reader that stops reading blocks
//!   its own thread only, and dropping the feed cancels the write ([`sim_winpipe::pipe::Stream::shutdown`]).
//! - Wake a blocking accept: [`wake`] connects to the pipe once, which the accept loop sees stop.
//! - Surfaces (version 2 of the wire) are a macOS Mach feature; no Windows reader asks for them.
//!
//! The pipe's name is made from the device directory and the feed's name ([`pipe_endpoint`]), so
//! the server and a reader that name the same device agree without a file to read.

use std::io;
use std::path::Path;
#[cfg(any(windows, test))]
use std::path::PathBuf;
use std::time::Duration;

#[cfg(unix)]
pub use sim_core::net::{UnixListener as Listener, UnixStream as Stream};
#[cfg(windows)]
pub use sim_winpipe::pipe::{Listener, Stream};

/// Opens the feed's client end at `path`.
pub fn connect(path: &Path) -> io::Result<Stream> {
    Stream::connect(path)
}

/// Whether something accepts connections at `path` now. A stale socket file nobody accepts on is
/// not; a pipe has no stale state.
pub fn is_served(path: &Path) -> bool {
    #[cfg(unix)]
    {
        path.exists() && connect(path).is_ok()
    }
    #[cfg(windows)]
    {
        connect(path).is_ok()
    }
}

/// Gives each read on `stream` at most `timeout`.
pub fn set_read_timeout(stream: &Stream, timeout: Duration) -> io::Result<()> {
    stream.set_read_timeout(Some(timeout))
}

/// Gives each write on `stream` at most `timeout`; a pipe has no write deadline (see the module).
pub fn set_write_timeout(stream: &Stream, timeout: Duration) -> io::Result<()> {
    #[cfg(unix)]
    {
        stream.set_write_timeout(Some(timeout))
    }
    #[cfg(windows)]
    {
        let _ = (stream, timeout);
        Ok(())
    }
}

/// Whether the reader closed its end: a nonblocking read that finds the end of the stream. (The
/// reader sends nothing after its hello, so any byte it did send is discarded, not a close.)
/// Always `false` for a pipe, which can't be polled without blocking.
pub fn peer_gone(stream: &Stream) -> bool {
    #[cfg(unix)]
    {
        use std::io::{ErrorKind, Read as _};
        if stream.set_nonblocking(true).is_err() {
            return true;
        }
        let mut byte = [0u8; 1];
        let gone = match (&*stream).read(&mut byte) {
            Ok(n) => n == 0,
            Err(e) => !matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted),
        };
        let _ = stream.set_nonblocking(false);
        gone
    }
    #[cfg(windows)]
    {
        let _ = stream;
        false
    }
}

/// Ends the connection for every handle on it, waking a read blocked on another.
pub fn shutdown(stream: &Stream) -> io::Result<()> {
    stream.shutdown(std::net::Shutdown::Both)
}

/// Makes a blocked [`accept`] return so the accept loop sees the feed stop. A socket's accept is
/// nonblocking and polls, so there is nothing to do.
pub fn wake(path: &Path) {
    #[cfg(windows)]
    {
        let _ = connect(path);
    }
    #[cfg(unix)]
    {
        let _ = path;
    }
}

/// Waits for the next reader: a nonblocking accept (an `Err` the caller sleeps on) on a socket,
/// blocking on a pipe.
pub fn accept(listener: &Listener) -> io::Result<Stream> {
    let (stream, _) = listener.accept()?;
    // Some platforms hand the accepted socket the listener's nonblocking flag.
    #[cfg(unix)]
    stream.set_nonblocking(false)?;
    Ok(stream)
}

/// The pipe the feed `name` of the device directory `dir` listens on:
/// `\\.\pipe\simee-camera-<hash of dir>-<name>`. The hash is of the directory as Windows compares
/// paths (case, separators and a `\\?\` prefix don't matter), so the server and a reader that
/// spell the directory differently agree. `name` keeps its letters, digits, `-`, `_` and `.`.
#[cfg(any(windows, test))]
pub fn pipe_endpoint(dir: &Path, name: &str) -> PathBuf {
    let key = {
        let text = dir.to_string_lossy();
        let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
        text.replace('/', "\\").trim_end_matches('\\').to_lowercase()
    };
    let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3));
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect();
    PathBuf::from(format!(r"\\.\pipe\simee-camera-{hash:016x}-{name}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pipe_is_named_for_the_device_directory_however_it_is_spelled() {
        let a = pipe_endpoint(Path::new(r"C:\Users\Ann\.android\avd\Pixel.avd\simee"), "cam-back.sock");
        assert_eq!(a, pipe_endpoint(Path::new(r"\\?\c:\users\ann\.android\avd\pixel.avd\simee\"), "cam-back.sock"));
        assert_eq!(a, pipe_endpoint(Path::new("C:/Users/Ann/.android/avd/Pixel.avd/simee"), "cam-back.sock"));
        assert_ne!(a, pipe_endpoint(Path::new(r"C:\Users\Ann\.android\avd\Other.avd\simee"), "cam-back.sock"));
        assert_ne!(a, pipe_endpoint(Path::new(r"C:\Users\Ann\.android\avd\Pixel.avd\simee"), "cam-front.sock"), "one pipe per camera");
        let text = a.to_string_lossy();
        assert!(text.starts_with(r"\\.\pipe\simee-camera-") && text.ends_with("-cam-back.sock"), "{text}");
        assert!(sim_core::pipe::resolve(a.as_os_str()).is_ok(), "a name the API's pipe rules accept: {text}");
    }

    #[test]
    fn a_feed_name_cannot_add_path_parts_to_the_pipe() {
        let p = pipe_endpoint(Path::new("/d"), r"..\x/y z");
        let text = p.to_string_lossy();
        assert!(text.ends_with("-.._x_y_z"), "{text}");
        assert_eq!(text.matches('\\').count(), 4, "only the prefix's separators: {text}");
        assert!(sim_core::pipe::resolve(p.as_os_str()).is_ok());
    }
}
