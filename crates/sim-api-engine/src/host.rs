//! What the drivers need of the process they run in: the state directory, whether it serves and
//! outlives its calls, where its socket is, and the client of another process's (#2633). The crate
//! root re-exports each.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::params;
#[cfg(any(test, feature = "testing"))]
use crate::perf;
use crate::transport::{self, Stream};

/// A parameter `session_open`, `plan_runs`, `prototype_export` and `farm_status` take from the MCP server for a client
/// limited to some devices: `{devices: [id], create?: bool}`, the only devices the session may take (and
/// whether it may make one), whose runs count, whose prototypes were shown or that `headroom` counts. It only narrows a call; no schema lists it.
pub const WITHIN: &str = "_within";

/// simee's state directory: the folder [`use_state_dir`] gave this process, else
/// `$SIMEE_STATE_DIR`, else `~/Library/Application Support/simee` on macOS,
/// `%LOCALAPPDATA%\simee` on Windows and `$XDG_STATE_HOME/simee` (or `~/.local/state/simee`)
/// elsewhere. Parked devices' ledgers live
/// here (`parked/`), saved finishes and environments, and the MCP server's token, certificate and
/// audit log.
pub fn state_dir() -> Option<PathBuf> {
    sim_core::state_dir::state_dir()
}

/// The user's state directory, as `$SIMEE_STATE_DIR` and the home directory say, whatever this
/// process was given instead ([`state_dir`] is the one to use).
pub fn user_state_dir() -> Option<PathBuf> {
    sim_core::state_dir::user_state_dir()
}

/// Makes `dir` this process's state directory, ahead of `$SIMEE_STATE_DIR` and the home
/// directory, for a run that must not read or write the user's state (a headless desktop run,
/// the desktop's tests; #1565, #1566). Every method resolves it through [`state_dir`]. The first
/// call wins; a later one naming another directory is an error naming the one in use.
pub fn use_state_dir(dir: PathBuf) -> Result<(), PathBuf> {
    sim_core::state_dir::use_state_dir(dir)
}

/// What every private state directory's name starts with: `simee-state-<tag>-<pid>-<random>`.
pub const PRIVATE_PREFIX: &str = "simee-state-";

/// A state directory of one process's own ([`private_state_dir`]): removed when dropped.
#[derive(Debug)]
pub struct PrivateStateDir(PathBuf);

impl PrivateStateDir {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PrivateStateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A new, empty folder only this user can open (0700), under the host's temp directory and named
/// for `tag`, the process and random bytes: a state directory nothing else has written. It goes
/// when the guard drops; one a process left behind (it ended without dropping it: an `_exit`, a
/// crash, a static) goes when a later call finds its process gone.
pub fn private_state_dir(tag: &str) -> std::io::Result<PrivateStateDir> {
    let temp = std::env::temp_dir();
    reap_private_state_dirs(&temp, emu_avd::pid_alive);
    let dir = temp.join(format!("{PRIVATE_PREFIX}{tag}-{}-{}", std::process::id(), sim_core::entropy::hex(6)?));
    // `create`, not `create_all`: a folder already there (planted or not) is an error.
    #[cfg(not(windows))]
    {
        use sim_core::hostfs::DirBuilderExt as _;
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    }
    // Windows: 0700 as an access list of its own, since the temp directory may be shared.
    #[cfg(windows)]
    sim_winpipe::create_dir_with_sddl(&dir, sim_core::hostfs::PRIVATE_DIR_SDDL)?;
    Ok(PrivateStateDir(dir))
}

/// The process a private state directory's name says made it.
pub fn private_owner(name: &str) -> Option<i32> {
    let rest = name.strip_prefix(PRIVATE_PREFIX)?;
    let mut parts = rest.rsplitn(3, '-');
    let (random, pid, tag) = (parts.next()?, parts.next()?, parts.next()?);
    if tag.is_empty() || random.is_empty() || !random.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    pid.parse().ok()
}

/// Removes the private state directories in `temp` whose process `alive` says is gone (never
/// this process's). Another user's can't be removed (0700 in a sticky temp directory) and stay.
pub fn reap_private_state_dirs(temp: &Path, alive: impl Fn(i32) -> bool) {
    let Ok(entries) = std::fs::read_dir(temp) else { return };
    let me = i32::try_from(std::process::id()).unwrap_or(-1);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(private_owner) else { continue };
        if pid != me && !alive(pid) && entry.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Gives this test process a private state directory and, in it, a private performance store,
/// once, and returns the state directory: a test that drives methods writing either (tooling
/// plans, perf records, finishes) then never touches the user's, and runs on a host with no
/// `HOME` (#1580). A static is never dropped: the next process that makes a private directory
/// removes this one once this process is gone.
#[cfg(any(test, feature = "testing"))]
pub fn isolate_for_tests() -> PathBuf {
    static ISOLATED: std::sync::OnceLock<PrivateStateDir> = std::sync::OnceLock::new();
    let dir = ISOLATED.get_or_init(|| {
        let dir = private_state_dir("sim-api-tests").expect("a private state dir for the tests");
        use_state_dir(dir.path().to_owned()).expect("the tests' state dir is the first");
        perf::use_perf_dir(dir.path().join("perf")).expect("the tests' perf store is the first");
        dir
    });
    dir.path().to_owned()
}

/// The Android backend a session over the host's environment uses: [`sim_android::Android::from_env`]
/// in a shipped build; under test one over a private AVD home and discovery directory, so a test
/// never lists, parks or resumes the user's emulators (#3112).
pub fn host_android() -> sim_android::Android {
    #[cfg(any(test, feature = "testing"))]
    {
        let root = isolate_for_tests().join("android");
        let (avd_home, running) = (root.join("avd"), root.join("running"));
        for dir in [&avd_home, &running] {
            std::fs::create_dir_all(dir).expect("a private Android directory for the tests");
        }
        let mut android = sim_android::Android::new(emu_avd::Env { sdk_root: None, avd_home });
        android.running_dir = Some(running);
        android
    }
    #[cfg(not(any(test, feature = "testing")))]
    sim_android::Android::from_env()
}

/// A test's own store, in a directory removed when it drops (#2754): tests that name a
/// directory under `temp_dir()` themselves leave it behind on every run.
#[cfg(any(test, feature = "testing"))]
pub struct TestStore<S> {
    store: S,
    _dir: PrivateStateDir,
}

#[cfg(any(test, feature = "testing"))]
impl<S> TestStore<S> {
    pub fn new(tag: &str, at: impl FnOnce(PathBuf) -> S) -> TestStore<S> {
        let dir = private_state_dir(tag).expect("a private dir for the test");
        TestStore { store: at(dir.path().join("store")), _dir: dir }
    }
}

#[cfg(any(test, feature = "testing"))]
impl<S: AsRef<Path>> AsRef<Path> for TestStore<S> {
    fn as_ref(&self) -> &Path {
        self.store.as_ref()
    }
}

#[cfg(any(test, feature = "testing"))]
impl<S> std::ops::Deref for TestStore<S> {
    type Target = S;
    fn deref(&self) -> &S {
        &self.store
    }
}

/// The iOS device set a call naming none uses now: the process's ([`use_device_set`]), else
/// `$SIMEE_IOS_DEVICE_SET`, else `None` (the default set).
pub fn default_device_set() -> Result<Option<String>, String> {
    params::device_set(&serde_json::Value::Null)
}

/// The default socket path: `$SIMEE_SOCKET`, else `simee.sock` in `$SIMEE_STATE_DIR` when that is
/// set (so servers of different state directories don't share one, #4204), else
/// `$TMPDIR/simee.sock`. On Windows the API is a
/// named pipe: `$SIMEE_SOCKET` is `\\.\pipe\<name>` or a bare `<name>`, and the default is
/// `\\.\pipe\simee-<sid>`, named for the account's SID ([`sim_core::pipe`]).
pub fn default_socket() -> PathBuf {
    if let Some(p) = std::env::var_os("SIMEE_SOCKET") {
        return PathBuf::from(p);
    }
    #[cfg(windows)]
    return PathBuf::from(sim_core::pipe::default_endpoint(
        sim_winpipe::current_user_sid().ok().as_deref(),
        std::env::var("USERNAME").ok().as_deref(),
    ));
    #[cfg(not(windows))]
    socket_in(std::env::var_os("SIMEE_STATE_DIR").as_deref(), &std::env::temp_dir())
}

/// `simee.sock` in the absolute, non-empty `state_dir`, else in `tmp`; a path too long for a Unix
/// socket falls back to `/tmp/simee-<hash of the directory>.sock`, still one per directory.
#[cfg(not(windows))]
pub fn socket_in(state_dir: Option<&std::ffi::OsStr>, tmp: &Path) -> PathBuf {
    match state_dir.map(Path::new).filter(|d| d.is_absolute()) {
        Some(dir) => fit_socket(dir, "simee", Path::new("/tmp")),
        None => tmp.join("simee.sock"),
    }
}

/// Where the desktop window serves the API: `$TMPDIR/simee-desktop.sock`, or on a host where that
/// is too long for a Unix socket (#1206) `/tmp/simee-desktop-<hash of $TMPDIR>.sock`, so every
/// process with the same `$TMPDIR` still agrees on it.
pub fn desktop_socket() -> PathBuf {
    fit_socket(&std::env::temp_dir(), "simee-desktop", Path::new("/tmp"))
}

/// `dir/<name>.sock`, or when that is over the socket path limit `short_dir/<name>-<hash>.sock`,
/// the hash (FNV-1a, stable across releases) of `dir` so different directories keep different
/// sockets. Windows pipes have no such limit.
pub fn fit_socket(dir: &Path, name: &str, short_dir: &Path) -> PathBuf {
    let path = dir.join(format!("{name}.sock"));
    #[cfg(unix)]
    if transport::check_socket_path(&path).is_err() {
        let hash = dir
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
        return short_dir.join(format!("{name}-{hash:08x}.sock"));
    }
    let _ = short_dir;
    path
}

/// Whether process `pid` is running: how the CLI's auto-start (`SIMEE_AUTOSTART`) tells a
/// recorded `simee serve` from a stale record.
pub fn process_alive(pid: u32) -> bool {
    i32::try_from(pid).is_ok_and(emu_avd::pid_alive)
}

/// What [`no_server_error`] starts with.
pub const NO_SERVER: &str = "no simee server at";

/// Where a socket path came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Env,
    Default,
    Flag,
}

pub fn socket_origin(path: &Path, env: Option<&std::ffi::OsStr>, default: &Path) -> Origin {
    match (env, path) {
        (Some(set), p) if set == p.as_os_str() => Origin::Env,
        (_, p) if p == default => Origin::Default,
        _ => Origin::Flag,
    }
}

/// The text for a failed connection to `path`: [`no_server_error`] when nothing serves it, else
/// `path: error`.
pub fn connect_error(path: &Path, error: &std::io::Error) -> String {
    no_server_error(path, error).unwrap_or_else(|| format!("{}: {error}", path.display()))
}

/// For `NotFound` (nothing there) and `ConnectionRefused` (a stale socket file): which path was
/// tried, where it came from, and the command that starts a server on that very path. `None` for
/// any other error.
pub fn no_server_error(path: &Path, error: &std::io::Error) -> Option<String> {
    let origin = socket_origin(path, std::env::var_os("SIMEE_SOCKET").as_deref(), &default_socket());
    no_server_message(path, error, origin)
}

pub fn no_server_message(path: &Path, error: &std::io::Error, origin: Origin) -> Option<String> {
    use std::io::ErrorKind::{ConnectionRefused, NotFound};
    let why = match error.kind() {
        NotFound if cfg!(windows) => "no pipe of that name exists",
        NotFound => "the socket file does not exist",
        ConnectionRefused => "a socket file is there but nothing listens on it (a server that died leaves one)",
        _ => return None,
    };
    let shown = path.display();
    let (from, start) = match origin {
        Origin::Env => ("from SIMEE_SOCKET", format!("SIMEE_SOCKET={shown} simee serve")),
        Origin::Default => ("the default socket", "simee serve".to_owned()),
        Origin::Flag => ("given on the command line", format!("simee serve --socket {shown}")),
    };
    Some(format!("{NO_SERVER} {shown} ({from}): {why}. Start one with `{start}`"))
}

/// Requests are read through a buffer this large, and responses read back through one too.
pub const IO_BUFFER: usize = 64 * 1024;

/// Whether this process serves the API, and so outlives each call: state one call leaves for the
/// next (a pointer button held by `pointer`'s `down`) only means something then.
pub static SERVING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn serving() -> bool {
    SERVING.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether this process runs calls in process and outlives each one (an MCP server's backend),
/// though it serves no socket: what one call holds for the next (a pinch held by `vision`, a
/// pointer button held by `pointer`) means something here too. Set by [`set_long_lived`].
static LONG_LIVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Says this process outlives each call it runs in process (an MCP server), so a held pinch or
/// pointer button may wait for the next call, as on a server.
pub fn set_long_lived() {
    LONG_LIVED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether this process outlives the calls it runs: a server, or [`set_long_lived`]'s.
pub fn long_lived() -> bool {
    serving() || LONG_LIVED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether input one call holds (a pinch, a pointer button) can be let go by a later call: a
/// server, or a long-lived in-process caller ([`set_long_lived`]). The connections `observe` keeps
/// are kept only then too.
pub fn holds_across_calls() -> bool {
    #[cfg(any(test, feature = "testing"))]
    if let Some(pinned) = HOLDS_PIN.with(std::cell::Cell::get) {
        return pinned;
    }
    long_lived()
}

#[cfg(any(test, feature = "testing"))]
thread_local! {
    /// [`pin_holds_on_thread`]'s answer for this thread.
    static HOLDS_PIN: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Pins this thread's [`holds_across_calls`], for a test that must not depend on the process-wide
/// flags another test sets (a crate's tests run as threads of one process under `cargo test` and Bazel).
#[cfg(all(any(test, feature = "testing"), unix))]
pub fn pin_holds_on_thread(holds: bool) {
    HOLDS_PIN.with(|pin| pin.set(Some(holds)));
}

/// `touch`: refuses an `up` with no `down` before it, where a `down` can have been remembered: a
/// server, or a long-lived in-process caller. A one-shot process (each CLI command without a
/// server) can't know, so it lets the `up` through (#4207).
pub fn touch_check(device: &str, phase: sim_core::gesture::Phase) -> Result<(), String> {
    touch_check_if(holds_across_calls(), device, phase)
}

pub fn touch_check_if(holds: bool, device: &str, phase: sim_core::gesture::Phase) -> Result<(), String> {
    if holds { params::touch_check(device, phase) } else { Ok(()) }
}

/// `touch`: notes a sample that reached `device`, where a later call can see it.
pub fn touch_sent(device: &str, phase: sim_core::gesture::Phase) {
    if holds_across_calls() {
        params::touch_sent(device, phase);
    }
}

/// A connection to a running server: one request at a time, each answered before the next.
pub struct Client {
    pub stream: BufReader<Stream>,
    next_id: u64,
    line: Vec<u8>,
}

#[derive(Serialize)]
struct Outgoing<'a> {
    id: u64,
    method: &'a str,
    params: &'a Value,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    binary: bool,
}

impl Client {
    /// Connects to the server on `path`. A missing or stale socket (nothing listening) fails at
    /// once rather than waiting; a path too long for a socket says so, as the server does.
    pub fn connect(path: &Path) -> std::io::Result<Client> {
        transport::check_socket_path(path)?;
        Ok(Client::from_stream(Stream::connect(path)?))
    }

    pub fn from_stream(stream: Stream) -> Client {
        Client { stream: BufReader::with_capacity(IO_BUFFER, stream), next_id: 1, line: Vec::new() }
    }

    /// Calls one method; its result, or the server's error. Bytes in the result are base64.
    pub fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        self.exchange(method, params, false).map(|(result, _)| result)
    }

    /// Calls one method taking a result's bytes raw (a binary reply, docs/api.md): the result,
    /// with its bytes field (`screenshot`'s `png`) holding `{"binary": <len>}`, and those bytes.
    /// A method with no bytes field answers as [`Client::call`] does, with `None`; so does a server
    /// from before binary replies, which leaves the bytes base64 in the result.
    pub fn call_binary(&mut self, method: &str, params: &Value) -> Result<(Value, Option<Vec<u8>>), String> {
        self.exchange(method, params, true)
    }

    fn exchange(&mut self, method: &str, params: &Value, binary: bool) -> Result<(Value, Option<Vec<u8>>), String> {
        let mut request = serde_json::to_vec(&Outgoing { id: self.next_id, method, params, binary }).map_err(|e| e.to_string())?;
        self.next_id += 1;
        request.push(b'\n');
        self.stream.get_mut().write_all(&request).map_err(|e| e.to_string())?;
        self.line.clear();
        self.stream.read_until(b'\n', &mut self.line).map_err(|e| e.to_string())?;
        // Past serde_json's own nesting limit: an `observe` tree is read to depth 100.
        let mut value: Value = sim_a11y::wire::parse_json(&self.line).map_err(|e| format!("bad response: {e}"))?;
        if self.line.capacity() > IO_BUFFER {
            self.line = Vec::new();
        }
        // Read a binary reply's bytes whatever the outcome, so the next reply starts in place.
        let bytes = match value.get("binary").and_then(Value::as_u64) {
            Some(len) => Some(self.read_bytes(len)?),
            None => None,
        };
        match value["ok"] == true {
            true => Ok((value["result"].take(), bytes)),
            false => Err(value["error"].as_str().unwrap_or("error").to_owned()),
        }
    }

    /// The `len` raw bytes after a binary reply's line; an error if the stream ends first.
    fn read_bytes(&mut self, len: u64) -> Result<Vec<u8>, String> {
        use std::io::Read as _;
        // Grown as the bytes arrive past 64 MB, rather than allocated to whatever a reply names.
        let mut bytes = Vec::with_capacity(len.min(64 << 20) as usize);
        (&mut self.stream).take(len).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        if (bytes.len() as u64) < len {
            return Err(format!("the reply ended after {} of {len} bytes", bytes.len()));
        }
        Ok(bytes)
    }
}
