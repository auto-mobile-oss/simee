//! `prototype_launch` on iOS (#2528): launches an app with AutoMobile's prototype agent
//! inserted (`ondevice/ios/prototype-agent`, an ad-hoc signed simulator dylib that
//! `scripts/ondevice-build.sh ios:prototype-agent` builds), the way `ui_trace` and the in-app shim
//! insert theirs: `DYLD_INSERT_LIBRARIES` in the environment CoreSimulator launches the app with.
//! Each launch gets its own loopback port and token (`sim_core::prototype_agent`); the call then
//! connects to the agent and checks its handshake, so a launch that answers has an agent ready for
//! `prototype`, which connects with the `port` and `token` this process remembers ([`remember`]). The
//! handshake's own connection is closed: the agent keeps listening, for another client too.
//!
//! A viewer (#4052: an app of its own with the agent built in) needs no insertion: it says in its
//! container which port and token its agent has, and the launch reads them there.
//!
//! Simulator only: code signing keeps an injected library out of a physical device's apps. No
//! stock tool inserts a library into a launch and talks to it (`simctl launch` passes
//! `SIMCTL_CHILD_` variables but nothing reads the agent), so `backend: stock` answers
//! `unsupported`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::prototype_agent as agent;

/// How long the agent has to start listening after the launch: it starts from its load-time
/// constructor, so it listens before the app's first frame; a slow first launch of a large app
/// on a busy host still gets this long.
pub(super) const CONNECT_WITHIN: Duration = Duration::from_secs(20);
/// How long the agent has to answer `hello` once connected (AutoMobile's handshake timeout).
const HELLO_WITHIN: Duration = Duration::from_secs(5);

/// What the native path's check found.
pub(super) enum Ready {
    /// An app to insert this dylib into.
    Insert(PathBuf),
    /// A viewer (`agent::VIEWER_EXECUTABLE`), which has the agent built in, and its data container.
    Viewer(PathBuf),
}

/// The native path's check, before anything reaches the device: a target the agent can be
/// injected into and a built agent ([`agent::PATH_ENV`] is this process's: the server's, when a
/// `simee serve` answers the call). The launch always starts a fresh process: dyld inserts the
/// agent only at launch.
/// `data` is the device's data directory.
pub(super) fn check(bundle: &str, data: &Path) -> Result<Ready, String> {
    agent::check_target(bundle)?;
    if is_viewer(bundle, data) {
        let container = crate::containers::find_container(&data.join("Containers/Data/Application"), bundle)
            .ok_or_else(|| format!("{bundle} has no data container on this simulator; install it again"))?;
        return Ok(Ready::Viewer(container));
    }
    let explicit = std::env::var_os(agent::PATH_ENV).map(PathBuf::from);
    Ok(Ready::Insert(find_dylib(explicit, std::env::current_exe().ok().as_deref())?))
}

/// Whether the installed `bundle` is a viewer.
fn is_viewer(bundle: &str, data: &Path) -> bool {
    let app = crate::containers::find_container(&data.join("Containers/Bundle/Application"), bundle)
        .and_then(|dir| std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|e| e == "app")));
    let info = app.and_then(|app| crate::prototype_stamp::ios::read_info(&std::fs::read(app.join("Info.plist")).ok()?).ok());
    info.is_some_and(|i| i.get("CFBundleExecutable").and_then(|v| v.as_str()) == Some(agent::VIEWER_EXECUTABLE))
}

/// The built agent: the newest candidate that is a file (`sim_core::prototype_agent::newest`), made
/// absolute.
fn find_dylib(explicit: Option<PathBuf>, exe: Option<&Path>) -> Result<PathBuf, String> {
    let looked = agent::candidates(explicit.map(|p| std::path::absolute(&p).unwrap_or(p)), exe);
    let found: Vec<(PathBuf, std::time::SystemTime)> = looked
        .iter()
        .filter_map(|p| {
            std::fs::metadata(p).ok().filter(|m| m.is_file()).map(|m| (p.clone(), m.modified().unwrap_or(std::time::UNIX_EPOCH)))
        })
        .collect();
    let found = agent::newest(&found).ok_or_else(|| agent::not_built(&looked))?;
    Ok(std::fs::canonicalize(found).unwrap_or_else(|_| found.to_path_buf()))
}

/// The native path: a port and token for this launch, the agent inserted after whatever `env`
/// already inserts, the launch, then the handshake within `within` ([`CONNECT_WITHIN`]). A viewer
/// picks its own port and token, and the launch reads them from its container. Answers `{pid, prototype}`.
pub(super) fn launch(
    ready: Ready,
    env: &mut Vec<(String, String)>,
    within: Duration,
    start: impl FnOnce(&[(String, String)]) -> Result<i32, String>,
) -> Result<Value, String> {
    let dylib = match ready {
        Ready::Insert(dylib) => dylib,
        Ready::Viewer(container) => return launch_viewer(&container.join(agent::ENDPOINT_FILE), env, within, start),
    };
    // The port stays bound until just before the launch, so the window in which another process
    // can take it is the launch itself.
    let (held, port) = free_port()?;
    let token = sim_core::entropy::hex(16).map_err(|e| e.to_string())?;
    super::insert_library(env, &dylib)?;
    env.extend(agent::launch_env(port, &token));
    drop(held);
    let pid = start(env)?;
    let handshake = handshake(port, &token, within).map_err(|e| format!("the app launched (pid {pid}) but {e}"))?;
    Ok(json!({"pid": pid, "prototype": handshake.to_json(port, &token)}))
}

/// [`launch`] for a viewer, whose agent writes `endpoint` when it listens.
fn launch_viewer(
    endpoint: &Path,
    env: &[(String, String)],
    within: Duration,
    start: impl FnOnce(&[(String, String)]) -> Result<i32, String>,
) -> Result<Value, String> {
    // The last run's, which a viewer that was killed leaves behind.
    match std::fs::remove_file(endpoint) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{}: {e}", endpoint.display())),
        _ => {}
    }
    let pid = start(env)?;
    let deadline = Instant::now() + within;
    // Written whole (a rename), so a file that is there can be read.
    let text = loop {
        match std::fs::read_to_string(endpoint) {
            Ok(text) => break text,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                return Err(format!(
                    "the app launched (pid {pid}) but its prototype agent didn't say where it listens within {} s ({}: {e}): the app exited \
                     or is still starting",
                    within.as_secs(),
                    endpoint.display()
                ));
            }
        }
    };
    let failed = |e: String| format!("the app launched (pid {pid}) but {e}");
    let (port, token) = agent::parse_endpoint(&text).map_err(failed)?;
    let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_secs(1));
    let handshake = handshake(port, &token, left).map_err(failed)?;
    Ok(json!({"pid": pid, "prototype": handshake.to_json(port, &token)}))
}

/// Tells `prototype` how to reach the agent [`launch`] answered with; `data` is the device's data directory.
pub(super) fn remember(udid: &str, data: &Path, bundle: &str, launched: &Value) {
    let agent = &launched["prototype"];
    if let (Some(port), Some(token)) = (agent["port"].as_u64().and_then(|p| u16::try_from(p).ok()), agent["token"].as_str()) {
        let container = crate::containers::find_container(&data.join("Containers/Data/Application"), bundle);
        let app = crate::prototype::Launched { bundle: bundle.to_owned(), port, token: token.to_owned(), container };
        crate::prototype::launched(udid, app);
    }
}

/// A loopback port nothing listens on now, for the agent to listen on. Simulator apps share the
/// host's network, so the host reaches the agent at `127.0.0.1:<port>`.
/// The listener holds it until the caller drops it.
fn free_port() -> Result<(TcpListener, u16), String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| format!("no loopback port for the prototype agent: {e}"))?;
    let port = listener.local_addr().map(|a| a.port()).map_err(|e| e.to_string())?;
    Ok((listener, port))
}

/// Connects to the agent on `port` until `within` has passed, sends `hello` and reads its
/// `hello_result`.
fn handshake(port: u16, token: &str, within: Duration) -> Result<agent::Handshake, String> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let deadline = Instant::now() + within;
    let mut stream = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match TcpStream::connect_timeout(&addr, left.clamp(Duration::from_millis(50), Duration::from_secs(1))) {
            Ok(s) => break s,
            Err(e) if Instant::now() >= deadline => {
                return Err(format!(
                    "no prototype agent listened on {addr} within {} s ({e}): the agent didn't load in the app, the app exited, or \
                     another process took the port between simee picking it and the agent binding it (launch again for a new port)",
                    within.as_secs()
                ));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    stream.set_read_timeout(Some(HELLO_WITHIN)).map_err(|e| e.to_string())?;
    stream.write_all(agent::hello(token).as_bytes()).map_err(|e| format!("sending the prototype agent its hello: {e}"))?;
    let mut line = String::new();
    let read = BufReader::new(stream.take(agent::MAX_HELLO_BYTES as u64))
        .read_line(&mut line)
        .map_err(|e| format!("the prototype agent didn't answer its hello within {} s: {e}", HELLO_WITHIN.as_secs()))?;
    if read == 0 {
        return Err("the process on the agent's port closed the connection without answering its hello: another process took the port \
             before the agent bound it, or another agent holds it (launch again for a new port)"
            .into());
    }
    agent::parse_hello_result(&line).map_err(|e| format!("{e} (if another process took the agent's port, launch again for a new port)"))
}

/// `backend: stock`'s answer.
pub(super) fn no_stock() -> String {
    crate::observe::coded(
        crate::observe::code::UNSUPPORTED,
        "`prototype_launch` has no stock path on iOS: `simctl launch` can pass the agent's environment but no stock tool builds, \
         inserts or connects to the prototype agent; use backend native or auto"
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake agent on a free port: answers `hello` with `token` by `reply`, else closes.
    fn fake_agent(token: &'static str, reply: &'static str) -> (u16, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let t = std::thread::spawn(move || {
            let (s, _) = listener.accept().expect("accept");
            let mut r = BufReader::new(s.try_clone().expect("clone"));
            let mut line = String::new();
            r.read_line(&mut line).expect("read hello");
            let hello: Value = serde_json::from_str(&line).expect("hello json");
            if hello == json!({"type": "hello", "token": token}) {
                (&s).write_all(reply.as_bytes()).expect("reply");
            }
        });
        (port, t)
    }

    #[test]
    fn the_handshake_reads_the_agents_hello_result() {
        let (port, t) = fake_agent(
            "tok",
            "{\"type\":\"hello_result\",\"agentVersion\":\"0.1.0\",\"protocolVersion\":1,\"capabilities\":[\"show_prototype\"]}\n",
        );
        let h = handshake(port, "tok", Duration::from_secs(5)).expect("handshake");
        assert_eq!((h.agent_version.as_str(), h.capabilities.as_slice()), ("0.1.0", ["show_prototype".to_owned()].as_slice()));
        t.join().expect("agent");
    }

    #[test]
    fn a_wrong_token_is_a_closed_connection_and_says_so() {
        let (port, t) = fake_agent("right", "unused\n");
        let why = handshake(port, "wrong", Duration::from_secs(5)).expect_err("refused");
        assert!(why.contains("closed the connection"), "{why}");
        t.join().expect("agent");
    }

    /// Review of #3321: another process holding the port fails at once, saying so, not after the
    /// 20 s deadline.
    #[test]
    fn another_process_on_the_port_fails_fast_and_says_so() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let t = std::thread::spawn(move || {
            let (s, _) = listener.accept().expect("accept");
            (&s).write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").expect("reply");
        });
        let started = Instant::now();
        let why = handshake(port, "t", Duration::from_secs(20)).expect_err("not an agent");
        assert!(why.contains("another process took the agent's port"), "{why}");
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        t.join().expect("peer");
    }

    #[test]
    fn nothing_listening_is_an_error_after_the_deadline() {
        let port = free_port().expect("port").1;
        let started = Instant::now();
        let why = handshake(port, "t", Duration::from_millis(300)).expect_err("nobody");
        assert!(why.contains("no prototype agent listened") && why.contains(&port.to_string()), "{why}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn the_launch_inserts_the_agent_after_other_libraries_with_its_port_and_token() {
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        let mut env = vec![("DYLD_INSERT_LIBRARIES".to_owned(), "/shaper.dylib".to_owned())];
        // No agent answers: the launch is made and the handshake's error names its pid.
        let why = launch(Ready::Insert(PathBuf::from("/b/AutoMobilePrototypeAgent.dylib")), &mut env, Duration::from_millis(200), |e| {
            seen_tx.send(e.to_vec()).expect("send");
            Ok(42)
        })
        .expect_err("no agent");
        assert!(why.starts_with("the app launched (pid 42) but no prototype agent listened"), "{why}");
        let seen = seen_rx.recv().expect("launched");
        let get = |k: &str| seen.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).expect(k);
        assert_eq!(get("DYLD_INSERT_LIBRARIES"), "/shaper.dylib:/b/AutoMobilePrototypeAgent.dylib");
        assert!(get(agent::PORT_ENV).parse::<u16>().is_ok_and(|p| p > 0));
        assert_eq!(get(agent::TOKEN_ENV).len(), 32);
    }

    /// Review of #3321: an app with a mic source keeps simee's in-app shim under the agent, shim
    /// first, and the shim is built only when one of its modules applies.
    #[test]
    fn the_in_app_shim_stays_inserted_before_the_agent() {
        let mut env = Vec::new();
        let shim_env = vec![("SIMEE_APP_SHIM_MIC_DIR".to_owned(), "/d/mic".to_owned())];
        super::super::add_app_shim(&mut env, shim_env, || Ok(PathBuf::from("/c/app_shim.dylib"))).expect("shim");
        let (tx, rx) = std::sync::mpsc::channel();
        let ready = Ready::Insert(PathBuf::from("/b/AutoMobilePrototypeAgent.dylib"));
        launch(ready, &mut env, Duration::from_millis(100), |e| {
            tx.send(e.to_vec()).expect("send");
            Ok(7)
        })
        .expect_err("no agent answers");
        let seen = rx.recv().expect("launched");
        let get = |k: &str| seen.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).expect(k);
        assert_eq!(get("DYLD_INSERT_LIBRARIES"), "/c/app_shim.dylib:/b/AutoMobilePrototypeAgent.dylib");
        assert_eq!(get("SIMEE_APP_SHIM_MIC_DIR"), "/d/mic");
        // No module applies: nothing is built or inserted.
        let mut none = Vec::new();
        super::super::add_app_shim(&mut none, Vec::new(), || panic!("built with nothing to insert")).expect("nothing");
        assert!(none.is_empty());
    }

    #[test]
    fn the_check_refuses_system_apps() {
        assert!(check("com.apple.Preferences", Path::new("/nonexistent")).err().expect("system").contains("system apps"));
    }

    #[test]
    fn a_viewer_is_told_by_its_executable_and_reached_through_its_endpoint_file() {
        let data = sim_core::scratch::Scratch::new("simee-viewer");
        let plist = |path: PathBuf, key: &str, value: &str| {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            use crate::prefs::plist::{Plist, encode};
            let entries = vec![(key.to_owned(), Plist::String(value.to_owned()))];
            std::fs::write(path, encode(&Plist::Dict(entries)).expect("a plist")).expect("write");
        };
        let meta = ".com.apple.mobile_container_manager.metadata.plist";
        let (apps, containers) = (data.path().join("Containers/Bundle/Application"), data.path().join("Containers/Data/Application"));
        for (id, exe) in [("a.viewer", agent::VIEWER_EXECUTABLE), ("a.plain", "Plain")] {
            plist(apps.join(id).join(meta), "MCMMetadataIdentifier", id);
            plist(apps.join(id).join("X.app/Info.plist"), "CFBundleExecutable", exe);
            plist(containers.join(id).join(meta), "MCMMetadataIdentifier", id);
        }
        assert!(!is_viewer("a.plain", data.path()) && !is_viewer("a.none", data.path()));
        let Ok(Ready::Viewer(container)) = check("a.viewer", data.path()) else { panic!("not a viewer") };
        assert_eq!(container, containers.join("a.viewer"));

        // A run that was killed left its endpoint: the launch waits for the new one.
        let endpoint = container.join(agent::ENDPOINT_FILE);
        std::fs::create_dir_all(endpoint.parent().expect("parent")).expect("dir");
        std::fs::write(&endpoint, "{\"port\":1,\"token\":\"old\"}").expect("old");
        let why =
            launch(Ready::Viewer(container.clone()), &mut Vec::new(), Duration::from_millis(100), |_| Ok(5)).expect_err("nobody wrote it");
        assert!(why.contains("pid 5") && why.contains("didn't say where it listens"), "{why}");
        let (port, served) =
            fake_agent("t0ken", r#"{"type":"hello_result","agentVersion":"1","protocolVersion":1,"capabilities":["show"]}"#);
        let mut env = Vec::new();
        let out = launch(Ready::Viewer(container), &mut env, Duration::from_secs(5), |_| {
            std::fs::write(&endpoint, json!({"port": port, "token": "t0ken"}).to_string()).map_err(|e| e.to_string())?;
            Ok(6)
        })
        .expect("connected");
        served.join().expect("served");
        assert_eq!((&out["pid"], &out["prototype"]["port"]), (&json!(6), &json!(port)));
        assert!(env.is_empty(), "nothing is inserted");
    }

    #[test]
    fn a_missing_agent_names_the_build_command() {
        let why = find_dylib(Some(PathBuf::from("/nonexistent/agent.dylib")), None).expect_err("missing");
        assert!(why.contains("ondevice-build.sh ios:prototype-agent") && why.contains("/nonexistent/agent.dylib"), "{why}");
    }

    #[test]
    fn stock_is_unsupported_and_says_what_is_missing() {
        let why = no_stock();
        assert!(why.starts_with("unsupported: ") && why.contains("simctl launch"), "{why}");
    }
}
