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

/// The most bytes a Unix socket's path can have: `sockaddr_un.sun_path` less its NUL, 104 on
/// macOS and 108 on Linux.
pub const SOCKET_PATH_LIMIT: usize = if cfg!(target_os = "macos") { 103 } else { 107 };

/// Where the display server of the AVD in `avd_dir` listens: the socket's path, or the pipe's name.
///
/// `<avd>/simee/display.sock` when that fits a socket address ([`SOCKET_PATH_LIMIT`]); under a deep
/// AVD home (a farm's or CI's work directory), or on a file system without sockets (exFAT), a short path no deeper than `/tmp/simee-<uid>/`,
/// named by a hash of the AVD's canonical path so emu and every client agree without a file to
/// read ([`short_endpoint`]). Only a name: [`prepare`] makes the directory the short path needs.
pub fn endpoint(avd_dir: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        // Decided on the canonical path on both sides, so `/var/...` and `/private/var/...`
        // spellings of one AVD agree near the limit.
        let canonical = canonical(avd_dir);
        if own_place(&canonical) { own_socket(&canonical) } else { short_endpoint(&canonical) }
    }
    #[cfg(windows)]
    {
        PathBuf::from(sim_core::pipe::display_endpoint(avd_dir))
    }
}

#[cfg(unix)]
fn own_socket(canonical: &Path) -> PathBuf {
    crate::state_dir(canonical).join("display.sock")
}

/// Whether the socket can be in the AVD's own directory. Told from the path and the file system's
/// type alone, so emu and its clients agree without trying.
#[cfg(unix)]
fn own_place(canonical: &Path) -> bool {
    fits(&own_socket(canonical)) && !crate::volume::no_sockets(canonical)
}

/// Whether `path` fits a Unix socket address.
#[cfg(unix)]
pub fn fits(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    path.as_os_str().as_bytes().len() <= SOCKET_PATH_LIMIT
}

/// The short socket for an AVD whose own path is too deep: `/tmp/simee-<uid>/<hash>.sock`, the
/// hash being 64-bit FNV-1a of the AVD directory's canonical path.
#[cfg(unix)]
pub fn short_endpoint(avd_dir: &Path) -> PathBuf {
    let hash = sim_core::pipe::fnv1a(canonical(avd_dir).to_string_lossy().as_bytes());
    // `-display` keeps it apart from sim-camera's `<hash>.sock` and `<hash>-cam*.sock` in this directory.
    short_dir().join(format!("{hash:016x}-display.sock"))
}

#[cfg(unix)]
fn canonical(avd_dir: &Path) -> PathBuf {
    std::fs::canonicalize(avd_dir).unwrap_or_else(|_| avd_dir.to_path_buf())
}

#[cfg(unix)]
fn short_dir() -> PathBuf {
    sim_core::dirs::short_socket_dir().unwrap_or_else(|| PathBuf::from(format!("/tmp/simee-{}", rustix::process::geteuid().as_raw())))
}

/// Makes what `endpoint(avd_dir)` needs to bind: the user's private directory for a short
/// socket, nothing for a socket in `<avd>/simee/` (made by [`crate::private::private_state_dir`]).
pub fn prepare(avd_dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    if !own_place(&canonical(avd_dir)) {
        return crate::private::private_dir(&short_dir());
    }
    let _ = avd_dir;
    Ok(())
}

/// What to add to a failed connection to `endpoint` when the cause is the path's length: empty
/// when the path fits (or on Windows, whose pipes have no such limit).
pub fn length_note(endpoint: &Path) -> String {
    #[cfg(unix)]
    if !fits(endpoint) {
        return format!(" (the path is {} bytes; a Unix socket's is limited to {SOCKET_PATH_LIMIT})", endpoint.as_os_str().len());
    }
    let _ = endpoint;
    String::new()
}

/// Ends a connection for every handle on it, waking a read blocked on another: `shutdown(Both)`
/// on a socket, [`Stream::shutdown`] on a pipe.
pub fn shutdown(stream: &Stream) -> std::io::Result<()> {
    stream.shutdown(std::net::Shutdown::Both)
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

    #[cfg(unix)]
    #[test]
    fn a_deep_avd_home_gets_a_short_socket_that_binds() {
        let shallow = Path::new("/tmp/a.avd");
        assert_eq!(endpoint(shallow), shallow.join("simee").join("display.sock"));
        let deep = PathBuf::from(format!("/tmp/{}/avd/x.avd", "deep-directory-name".repeat(8)));
        assert!(!fits(&deep.join("simee").join("display.sock")));
        let short = endpoint(&deep);
        assert_eq!(short, short_endpoint(&deep));
        assert!(fits(&short), "{short:?}");
        assert!(short.to_string_lossy().starts_with("/tmp/simee-"), "{short:?}");
        assert_ne!(short, endpoint(&PathBuf::from(format!("/tmp/{}/avd/y.avd", "deep-directory-name".repeat(8)))));
        prepare(&deep).expect("prepare");
        let _ = std::fs::remove_file(&short);
        let listener = Listener::bind(&short).expect("bind the short path");
        drop(Stream::connect(&short).expect("connect"));
        drop(listener);
        std::fs::remove_file(&short).ok();
        assert!(length_note(&deep.join("simee").join("display.sock")).contains("limited to"));
        assert_eq!(length_note(&short), "");
        assert!(short.to_string_lossy().ends_with("-display.sock"), "{short:?}");
    }

    #[cfg(unix)]
    #[test]
    fn two_spellings_of_one_avd_home_agree_on_the_socket() {
        let root = PathBuf::from(format!("/tmp/dl-spell-{}", std::process::id()));
        // The real directory's own socket path is 1 byte over the limit once `<root>/` is counted;
        // the link's is short: the decision must follow the canonical path on both spellings.
        let real = root.join("r".repeat(SOCKET_PATH_LIMIT - root.as_os_str().len() - "/simee/display.sock".len()) + "x.avd");
        std::fs::create_dir_all(&real).expect("real");
        let link = root.join("l.avd");
        std::os::unix::fs::symlink(&real, &link).expect("link");
        let canonical_real = std::fs::canonicalize(&real).expect("canonical");
        let fits_real = fits(&crate::state_dir(&canonical_real).join("display.sock"));
        assert_eq!(endpoint(&real), endpoint(&link), "one AVD, one socket");
        assert!(fits(&endpoint(&link)));
        assert_eq!(endpoint(&link).starts_with(&canonical_real), fits_real);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn the_endpoint_serves_a_line_and_answers_it() {
        // Under /tmp on unix: the socket path must fit a unix socket address (104 bytes on macOS).
        let root = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
        let dir = root.join(format!("emu-avd-dl-{}.avd", std::process::id()));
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
        // The server has hung up: a socket answers `NotConnected` on macOS. It must not panic.
        let _ = shutdown(&client);
        std::fs::remove_dir_all(&dir).ok();
    }
}
