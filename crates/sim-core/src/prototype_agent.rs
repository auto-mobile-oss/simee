//! The iOS prototype agent's launch contract (#2528): AutoMobile's injected simulator dylib
//! (`ondevice/ios/prototype-agent`, built by `scripts/ondevice-build.sh ios:prototype-agent`),
//! which `prototype_launch` inserts into an app. The app gets a loopback port and a
//! per-launch token in its environment; the agent listens on `127.0.0.1:<port>` and takes
//! newline-delimited JSON. Its first frame must be `{type: "hello", token}`; it answers
//! `hello_result` with its build version, protocol version and the request types it handles, and
//! closes the connection without a reply on a wrong token or any other first frame. AutoMobile's
//! host side is `src/features/prototype/ios/prototypeAgentInjection.ts` and
//! `prototypeAgentClient.ts`; the agent's is `PrototypeAgentProtocol.swift`.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// The agent's port, as the agent reads it from its environment.
pub const PORT_ENV: &str = "AUTOMOBILE_PROTOTYPE_PORT";
/// The token the first frame must carry.
pub const TOKEN_ENV: &str = "AUTOMOBILE_PROTOTYPE_TOKEN";
/// Names the agent dylib to insert instead of the one found beside simee.
pub const PATH_ENV: &str = "SIMEE_PROTOTYPE_AGENT";
/// The capability of an agent that takes a media file by its name in [`MEDIA_DIR`]
/// (`PrototypeAgentProtocol.mediaCommitFileCapability`), so its bytes don't cross the socket (#4053).
pub const COMMIT_FILE: &str = "prototype_media_commit_file_v1";
/// Where in the app's data container the agent keeps media, and where such a file is left for it.
pub const MEDIA_DIR: &str = "Library/Caches/automobile-prototype-media";
/// What the name of a file left for the agent ends with.
pub const LEFT_FILE: &str = ".incoming";
/// The built library's file name.
pub const DYLIB: &str = "AutoMobilePrototypeAgent.dylib";
/// The handshake's protocol version this host speaks (`PrototypeAgentProtocol.protocolVersion`):
/// another is refused, as AutoMobile's host refuses it.
pub const PROTOCOL_VERSION: u64 = 1;
/// The agent's line limit for the handshake reply: a `hello_result` is well under 4 KiB, so a
/// longer line is not one.
pub const MAX_HELLO_BYTES: usize = 64 * 1024;

/// The executable of the viewer (`ondevice/ios/prototype-agent/Viewer`, #4052) and of each app made
/// from it: the agent is built in, so nothing is inserted into its launch.
pub const VIEWER_EXECUTABLE: &str = "PrototypeViewer";
/// The built viewer's name, and what names another one to stamp instead of the one found beside simee.
pub const VIEWER_APP: &str = "PrototypeViewer.app";
pub const VIEWER_ENV: &str = "SIMEE_PROTOTYPE_VIEWER";
/// Where in its data container a viewer says how to reach its agent, once that listens
/// (`PrototypeViewerEndpoint.relativePath`).
pub const ENDPOINT_FILE: &str = "Library/AutoMobile/prototype-endpoint.json";

/// The port and token in a viewer's [`ENDPOINT_FILE`].
pub fn parse_endpoint(text: &str) -> Result<(u16, String), String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("the viewer's {ENDPOINT_FILE} isn't JSON: {e}"))?;
    let port = v["port"].as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0);
    let token = v["token"].as_str().filter(|t| !t.is_empty());
    let (Some(port), Some(token)) = (port, token) else {
        return Err(format!("the viewer's {ENDPOINT_FILE} has no port and token"));
    };
    Ok((port, token.to_owned()))
}

/// What the agent answered in `hello_result`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handshake {
    pub agent_version: String,
    pub protocol_version: u64,
    pub capabilities: Vec<String>,
    /// Stable across reconnects, fresh per app process (newer agents).
    pub app_instance_id: Option<String>,
}

impl Handshake {
    /// The handshake as a result's `prototype` object, with the port and token a client needs to
    /// connect again.
    pub fn to_json(&self, port: u16, token: &str) -> Value {
        let mut v = json!({
            "port": port,
            "token": token,
            "agent_version": self.agent_version,
            "protocol_version": self.protocol_version,
            "capabilities": self.capabilities,
        });
        if let Some(id) = &self.app_instance_id {
            v["app_instance_id"] = json!(id);
        }
        v
    }
}

/// Refuses a target the agent can't be injected into, before anything is launched: SpringBoard
/// and Apple's system apps (`com.apple.*`), as AutoMobile refuses them.
pub fn check_target(bundle_id: &str) -> Result<(), String> {
    if bundle_id.starts_with("com.apple.") {
        return Err(format!(
            "`prototype_launch` can't inject the prototype agent into {bundle_id}: SpringBoard and Apple's system apps \
             can't be injected; launch your own app"
        ));
    }
    Ok(())
}

/// The launch environment that hands the agent its port and token (the library itself is inserted
/// through `DYLD_INSERT_LIBRARIES` beside it).
pub fn launch_env(port: u16, token: &str) -> Vec<(String, String)> {
    vec![(PORT_ENV.to_owned(), port.to_string()), (TOKEN_ENV.to_owned(), token.to_owned())]
}

/// The first frame: `{type: "hello", token}` and its newline.
pub fn hello(token: &str) -> String {
    let mut line = json!({"type": "hello", "token": token}).to_string();
    line.push('\n');
    line
}

/// Parses the agent's reply to [`hello`]: a `hello_result` with this host's protocol version.
pub fn parse_hello_result(line: &str) -> Result<Handshake, String> {
    let v: Value = serde_json::from_str(line.trim()).map_err(|e| format!("the prototype agent's handshake reply isn't JSON: {e}"))?;
    let ty = v.get("type").and_then(Value::as_str);
    if ty != Some("hello_result") {
        return Err(format!(
            "the prototype agent answered the handshake with {} instead of hello_result",
            ty.unwrap_or("a frame with no type")
        ));
    }
    let protocol_version =
        v.get("protocolVersion").and_then(Value::as_u64).ok_or("the prototype agent's hello_result has no protocolVersion")?;
    if protocol_version != PROTOCOL_VERSION {
        return Err(format!(
            "the prototype agent speaks protocol {protocol_version}; this simee speaks {PROTOCOL_VERSION}: rebuild it from this checkout \
             (scripts/ondevice-build.sh ios:prototype-agent)"
        ));
    }
    let agent_version = v.get("agentVersion").and_then(Value::as_str).unwrap_or("unknown").to_owned();
    let capabilities = v
        .get("capabilities")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    let app_instance_id = v.get("appInstanceId").and_then(Value::as_str).map(str::to_owned);
    Ok(Handshake { agent_version, protocol_version, capabilities, app_instance_id })
}

/// Where to look for the agent: `explicit` ([`PATH_ENV`], read from the environment of the process
/// that serves the call: a running `simee serve`'s, not the CLI's) alone when given, else
/// `prototype-agent/` beside the simee executable or one directory up (`target/prototype-agent`
/// for `target/{debug,release}/simee`), then the checkout's `ondevice/out/ios/prototype-agent/`,
/// where `scripts/ondevice-build.sh` writes it, for a simee run from `target/<profile>/`. A simee run
/// through a link is looked around in both places ([`crate::exe::invoked_and_linked`]).
pub fn candidates(explicit: Option<PathBuf>, exe: Option<&Path>) -> Vec<PathBuf> {
    if let Some(path) = explicit {
        return vec![path];
    }
    built("prototype-agent", DYLIB, exe)
}

/// [`candidates`] for the viewer app, the template of `prototype_stamp` on iOS (#4052).
pub fn viewer_candidates(explicit: Option<PathBuf>, exe: Option<&Path>) -> Vec<PathBuf> {
    explicit.map_or_else(|| built("prototype-viewer", VIEWER_APP, exe), |path| vec![path])
}

fn built(dir: &str, name: &str, exe: Option<&Path>) -> Vec<PathBuf> {
    let around = |exe: PathBuf| {
        let mut up = exe.ancestors().skip(1);
        let mut found: Vec<PathBuf> = up.by_ref().take(2).map(|d| d.join(dir).join(name)).collect();
        found.extend(up.next().map(|root| root.join("ondevice/out/ios").join(dir).join(name)));
        found
    };
    exe.map(crate::exe::invoked_and_linked).unwrap_or_default().into_iter().flat_map(around).collect()
}

/// Which of the built agents found (each with its modification time) to insert: the newest, so a
/// fresh `scripts/ondevice-build.sh` build beats an older copy beside the executable; on a tie,
/// the first in [`candidates`]' order.
pub fn newest(found: &[(PathBuf, std::time::SystemTime)]) -> Option<&Path> {
    let mut best: Option<&(PathBuf, std::time::SystemTime)> = None;
    for f in found {
        if best.is_none_or(|b| f.1 > b.1) {
            best = Some(f);
        }
    }
    best.map(|(p, _)| p.as_path())
}

/// The error when no candidate is a file: how to build the agent and where simee looked.
pub fn not_built(looked: &[PathBuf]) -> String {
    let looked: Vec<String> = looked.iter().map(|p| p.display().to_string()).collect();
    format!(
        "the iOS prototype agent isn't built: run `scripts/ondevice-build.sh ios:prototype-agent` (it writes \
         ondevice/out/ios/prototype-agent/{DYLIB}), or set {PATH_ENV} to a built {DYLIB} in the environment of the process serving the call (a running `simee serve`'s); \
         looked for {}",
        if looked.is_empty() { "nothing (this executable's path is unknown)".to_owned() } else { looked.join(", ") }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_frame_is_a_hello_line_with_the_token() {
        let line = hello("t-1");
        assert!(line.ends_with('\n') && line.matches('\n').count() == 1, "{line:?}");
        assert_eq!(serde_json::from_str::<Value>(&line).expect("json"), json!({"type": "hello", "token": "t-1"}));
    }

    #[test]
    fn a_hello_result_parses_and_keeps_the_connect_details() {
        let reply = r#"{"type":"hello_result","agentVersion":"0.1.0","protocolVersion":1,"capabilities":["show_prototype","dismiss_prototype"],"appInstanceId":"a1"}"#;
        let h = parse_hello_result(reply).expect("parsed");
        assert_eq!(h.agent_version, "0.1.0");
        assert_eq!(h.capabilities, ["show_prototype", "dismiss_prototype"]);
        let v = h.to_json(40123, "tok");
        assert_eq!(v["port"], 40123);
        assert_eq!(v["token"], "tok");
        assert_eq!(v["protocol_version"], 1);
        assert_eq!(v["app_instance_id"], "a1");
        // An older agent has no instance id: the field is left out, not null.
        let older =
            parse_hello_result(r#"{"type":"hello_result","agentVersion":"0.0.9","protocolVersion":1,"capabilities":[]}"#).expect("older");
        assert!(older.to_json(1, "t").get("app_instance_id").is_none());
    }

    #[test]
    fn a_viewers_endpoint_is_a_port_and_a_token() {
        assert_eq!(parse_endpoint(r#"{"port":40123,"token":"t"}"#), Ok((40123, "t".to_owned())));
        for bad in [r#"{"port":0,"token":"t"}"#, r#"{"port":70000,"token":"t"}"#, r#"{"port":1,"token":""}"#, r#"{"port":1}"#, "[]"] {
            assert!(parse_endpoint(bad).expect_err(bad).contains("no port and token"), "{bad}");
        }
        assert!(parse_endpoint("").expect_err("empty").contains("isn't JSON"));
        let exe = Some(Path::new("/r/target/debug/simee"));
        assert_eq!(viewer_candidates(None, exe).last(), Some(&PathBuf::from("/r/ondevice/out/ios/prototype-viewer").join(VIEWER_APP)));
        assert_eq!(viewer_candidates(Some("/x.app".into()), exe), [PathBuf::from("/x.app")]);
    }

    #[test]
    fn another_protocol_or_frame_is_refused() {
        let other =
            parse_hello_result(r#"{"type":"hello_result","agentVersion":"9","protocolVersion":2,"capabilities":[]}"#).expect_err("v2");
        assert!(other.contains("protocol 2") && other.contains("ondevice-build.sh"), "{other}");
        assert!(parse_hello_result(r#"{"type":"prototype_result"}"#).expect_err("type").contains("prototype_result"));
        assert!(parse_hello_result("not json").expect_err("json").contains("isn't JSON"));
        assert!(parse_hello_result(r#"{"type":"hello_result","capabilities":[]}"#).expect_err("no version").contains("protocolVersion"));
    }

    #[test]
    fn apple_system_apps_are_refused_and_others_pass() {
        let why = check_target("com.apple.Preferences").expect_err("system app");
        assert!(why.contains("com.apple.Preferences") && why.contains("system apps"), "{why}");
        check_target("dev.example.app").expect("own app");
        // Only the prefix counts: an app id that merely contains it is the developer's.
        check_target("dev.com.apple.clone").expect("not a system app");
    }

    #[test]
    fn the_environment_carries_the_port_and_token_by_the_agents_names() {
        assert_eq!(
            launch_env(5000, "abc"),
            [("AUTOMOBILE_PROTOTYPE_PORT".to_owned(), "5000".to_owned()), ("AUTOMOBILE_PROTOTYPE_TOKEN".to_owned(), "abc".to_owned())]
        );
    }

    #[test]
    fn the_newest_build_wins_and_a_tie_keeps_the_search_order() {
        use std::time::{Duration, SystemTime};
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let (beside, out) = (PathBuf::from("/r/target/prototype-agent/a.dylib"), PathBuf::from("/r/ondevice/out/a.dylib"));
        // A fresh ondevice/out build beats a stale copy beside the binary.
        assert_eq!(newest(&[(beside.clone(), t), (out.clone(), t + Duration::from_secs(5))]), Some(out.as_path()));
        assert_eq!(newest(&[(beside.clone(), t + Duration::from_secs(5)), (out.clone(), t)]), Some(beside.as_path()));
        assert_eq!(newest(&[(beside.clone(), t), (out, t)]), Some(beside.as_path()));
        assert_eq!(newest(&[]), None);
    }

    #[test]
    fn candidates_are_the_explicit_path_alone_else_beside_the_executable_and_the_checkout() {
        let explicit = PathBuf::from("/x/agent.dylib");
        assert_eq!(candidates(Some(explicit.clone()), Some(Path::new("/r/target/debug/simee"))), [explicit]);
        let found = candidates(None, Some(Path::new("/r/target/debug/simee")));
        assert_eq!(
            found,
            [
                PathBuf::from("/r/target/debug/prototype-agent").join(DYLIB),
                PathBuf::from("/r/target/prototype-agent").join(DYLIB),
                PathBuf::from("/r/ondevice/out/ios/prototype-agent").join(DYLIB),
            ]
        );
        assert!(candidates(None, None).is_empty());
        let why = not_built(&found);
        // Each place looked is named as the platform displays it (backslashes after the root on Windows).
        assert!(
            why.contains("ondevice-build.sh ios:prototype-agent")
                && why.contains(PATH_ENV)
                && found.iter().all(|p| why.contains(&p.display().to_string())),
            "{why}"
        );
        assert!(not_built(&[]).contains("path is unknown"));
    }
}
