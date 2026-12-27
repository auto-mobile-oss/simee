//! One namespace for a job's simee (#4243): `SIMEE_NAMESPACE=<name>` (or `--namespace`) derives a
//! private socket, state directory, Android console-port block and iOS device set, so a CI job or
//! test worker sets one value instead of four that must agree. Any of the existing variables still
//! overrides its part. The pure half: the derivation, the port-block choice and the shared-server
//! guard. The CLI's `namespace.rs` does the file I/O (port claims) and applies the result.

use std::ffi::OsString;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The environment variable that names the namespace.
pub const ENV: &str = "SIMEE_NAMESPACE";
/// The environment variable (also `--allow-shared`) that lets an isolated client reach the default server.
pub const ALLOW_SHARED_ENV: &str = "SIMEE_ALLOW_SHARED";
/// Set by the CLI once it has applied the namespace to its environment, so the re-executed
/// process doesn't derive again.
pub const APPLIED_ENV: &str = "SIMEE_NAMESPACE_APPLIED";

/// Console ports one namespace owns: eight emulators, a console and an adb port each.
pub const BLOCK: u16 = 16;
/// The console ports namespaces draw blocks from: 32 blocks, clear of stock's 5554-5682 where the
/// default server's devices live.
pub const POOL: RangeInclusive<u16> = 6000..=6511;

/// The iOS device set's directory in a namespace's state directory.
pub const DEVICE_SET: &str = "ios-set";

/// A socket path the longest platform limit allows (macOS: 103 bytes).
const SOCKET_LIMIT: usize = 103;

/// What a namespace names, one field per existing variable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Derived {
    pub name: String,
    /// The first 10 hex digits of the name's SHA-256: the suffix of the socket.
    pub hash: String,
    pub socket: PathBuf,
    pub state_dir: PathBuf,
    /// The iOS device set's directory, inside the state directory.
    pub device_set: PathBuf,
    /// The console ports, as `SIMEE_EMU_PORTS` takes them.
    pub ports: RangeInclusive<u16>,
}

impl Derived {
    /// The variables this namespace sets, each only where `is_set` says the caller left it alone.
    pub fn env(&self, is_set: impl Fn(&str) -> bool) -> Vec<(&'static str, OsString)> {
        let all: [(&'static str, OsString); 4] = [
            ("SIMEE_SOCKET", self.socket.clone().into_os_string()),
            ("SIMEE_STATE_DIR", self.state_dir.clone().into_os_string()),
            ("SIMEE_IOS_DEVICE_SET", self.device_set.clone().into_os_string()),
            ("SIMEE_EMU_PORTS", format!("{}-{}", self.ports.start(), self.ports.end()).into()),
        ];
        all.into_iter().filter(|(k, _)| !is_set(k)).collect()
    }
}

/// A name that is safe in a file name: 1 to 64 of letters, digits, `.`, `_` and `-`, not starting with a dot.
pub fn check_name(name: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("{ENV}={name:?}: {why}; use 1 to 64 letters, digits, '.', '_' or '-'"));
    if name.is_empty() || name.len() > 64 {
        return bad("the name's length is out of range");
    }
    if name.starts_with('.') {
        return bad("the name starts with a dot");
    }
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) {
        return bad("the name has other characters");
    }
    Ok(())
}

/// The name's stable hash: 10 hex digits.
pub fn hash10(name: &str) -> String {
    Sha256::digest(name.as_bytes()).iter().take(5).map(|b| format!("{b:02x}")).collect()
}

/// The block of [`POOL`] a name starts probing at: a stable hash of the name.
pub fn preferred_block(name: &str, blocks: usize) -> usize {
    let d = Sha256::digest(name.as_bytes());
    let n = u64::from_be_bytes(d[..8].try_into().expect("a digest has 32 bytes"));
    (n % blocks.max(1) as u64) as usize
}

/// The console ports of the first block, from the name's preferred one on and wrapping, that
/// `taken` (a block's first port) doesn't hold. `None` when every block is taken.
pub fn port_block(name: &str, pool: &RangeInclusive<u16>, taken: &dyn Fn(u16) -> bool) -> Option<RangeInclusive<u16>> {
    let blocks = (u32::from(*pool.end()) + 1 - u32::from(*pool.start())) / u32::from(BLOCK);
    let blocks = usize::try_from(blocks).ok().filter(|b| *b > 0)?;
    let start = preferred_block(name, blocks);
    (0..blocks).map(|i| (start + i) % blocks).find_map(|b| {
        let first = pool.start() + u16::try_from(b).ok()? * BLOCK;
        (!taken(first)).then_some(first..=first + BLOCK - 1)
    })
}

/// The socket for a namespace: `<tmp>/simee-<hash>.sock`, or under `short` when `tmp` is too deep
/// for a unix socket, so a deep `$TMPDIR` or state directory never pushes it over the limit.
pub fn socket_path(tmp: &Path, short: &Path, hash: &str) -> PathBuf {
    let file = format!("simee-{hash}.sock");
    let path = tmp.join(&file);
    if path.as_os_str().len() > SOCKET_LIMIT { short.join(file) } else { path }
}

/// Derives a namespace. `user_state` is the user's state directory (the namespace's goes under it),
/// `ports` the block chosen with [`port_block`].
pub fn derive(name: &str, tmp: &Path, short: &Path, user_state: Option<&Path>, ports: RangeInclusive<u16>) -> Result<Derived, String> {
    check_name(name)?;
    let hash = hash10(name);
    let state_dir = match user_state {
        Some(base) => base.join("namespaces").join(name),
        None => tmp.join(format!("simee-{hash}")),
    };
    Ok(Derived {
        name: name.to_owned(),
        socket: socket_path(tmp, short, &hash),
        device_set: state_dir.join(DEVICE_SET),
        state_dir,
        hash,
        ports,
    })
}

/// The shared-server guard: a client in an isolated environment (a namespace, or `SIMEE_STATE_DIR`)
/// that would reach the default socket's server refuses, unless `allow_shared`.
pub fn guard(isolated_by: Option<&str>, socket: &Path, default_socket: &Path, allow_shared: bool) -> Result<(), String> {
    match isolated_by {
        Some(by) if !allow_shared && socket == default_socket => Err(format!(
            "{by} is set, but this command would reach the default simee server at {}, which other jobs share. \
             Set SIMEE_NAMESPACE=<name> (or SIMEE_SOCKET) to use a server of your own, or pass --allow-shared \
             (SIMEE_ALLOW_SHARED=1) to use the shared one",
            socket.display()
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn d(name: &str, ports: RangeInclusive<u16>) -> Derived {
        derive(name, Path::new("/tmp"), Path::new("/tmp"), Some(Path::new("/s")), ports).unwrap()
    }

    #[test]
    fn names_are_checked() {
        for ok in ["job-1", "a.b_c", "X"] {
            assert!(check_name(ok).is_ok(), "{ok}");
        }
        for bad in ["", ".hidden", "a/b", "a b", &"x".repeat(65)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn two_namespaces_share_no_socket_state_set_or_ports() {
        let a = d("a", 6000..=6015);
        let b = d("b", 6016..=6031);
        assert_ne!(a.socket, b.socket);
        assert_ne!(a.state_dir, b.state_dir);
        assert_ne!(a.device_set, b.device_set);
        assert_ne!(a.ports, b.ports);
        assert_eq!(a.hash.len(), 10);
        assert_eq!(a.socket, PathBuf::from(format!("/tmp/simee-{}.sock", a.hash)));
        assert_eq!(a.device_set, PathBuf::from("/s/namespaces/a/ios-set"));
        assert_eq!(a, d("a", 6000..=6015), "stable");
    }

    #[test]
    fn a_deep_tmpdir_moves_the_socket_to_the_short_root() {
        let deep = PathBuf::from("/var/folders").join("x".repeat(120));
        let s = derive("a", &deep, Path::new("/tmp"), None, 6000..=6015).unwrap();
        assert!(s.socket.starts_with("/tmp") && s.socket.as_os_str().len() < 40, "{:?}", s.socket);
        assert!(s.state_dir.starts_with(&deep), "no user state: under the temp dir");
    }

    #[test]
    fn existing_variables_win() {
        let a = d("a", 6000..=6015);
        let env = a.env(|k| k == "SIMEE_SOCKET" || k == "SIMEE_EMU_PORTS");
        let keys: Vec<_> = env.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, ["SIMEE_STATE_DIR", "SIMEE_IOS_DEVICE_SET"]);
        assert_eq!(a.env(|_| false).len(), 4);
        assert_eq!(a.env(|_| false)[3].1, "6000-6015");
    }

    #[test]
    fn ports_hash_into_the_pool_and_a_collision_moves_on() {
        let free = port_block("a", &POOL, &|_| false).unwrap();
        assert_eq!(free, port_block("a", &POOL, &|_| false).unwrap(), "stable");
        assert!(POOL.contains(free.start()) && free.end() - free.start() == BLOCK - 1 && free.start().is_multiple_of(2));
        let next = port_block("a", &POOL, &|p| p == *free.start()).unwrap();
        assert_ne!(next, free);
        assert_eq!(next.start() - free.start(), BLOCK, "the next block, wrapping at the end");
        assert_eq!(port_block("a", &POOL, &|_| true), None, "every block taken");
        assert_eq!(port_block("a", &(6000..=6010), &|_| false), None, "a pool under one block");
    }

    #[test]
    fn wrapping_probe_stays_in_the_pool() {
        let last = 6000 + 31 * BLOCK;
        for n in 0..50 {
            let name = format!("n{n}");
            let b = port_block(&name, &POOL, &|p| p != last).unwrap();
            assert_eq!(*b.start(), last);
        }
    }

    #[test]
    fn the_guard_refuses_the_default_socket_when_isolated() {
        let def = Path::new("/tmp/simee.sock");
        assert!(guard(Some("SIMEE_STATE_DIR"), def, def, false).unwrap_err().contains("--allow-shared"));
        assert!(guard(Some("SIMEE_STATE_DIR"), def, def, true).is_ok());
        assert!(guard(Some("SIMEE_STATE_DIR"), Path::new("/tmp/mine.sock"), def, false).is_ok());
        assert!(guard(None, def, def, false).is_ok());
    }
}
