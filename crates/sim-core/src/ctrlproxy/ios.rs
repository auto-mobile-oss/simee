//! CtrlProxy's iOS runner on a simulator (#2458), as pure logic: the `ctrlproxy` method's actions,
//! what a `.xctestrun` (`scripts/ondevice-build.sh ios`) says about the runner, the copy of it that
//! carries the runner's environment, `xcodebuild test-without-building`'s arguments, the runner's
//! `/health` answer, the host port it listens on, and the record simee keeps of a started runner.
//!
//! A simulator shares the host's network, so the runner's WebSocket server is the host's
//! `127.0.0.1:<port>`, and two simulators' runners need two ports. `xcodebuild` doesn't pass its own
//! environment to the runner: the only way in is the test target's `EnvironmentVariables` in the
//! `.xctestrun`, as AutoMobile's `IosCtrlProxyLaunch.ts` writes it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The runner's test that serves CtrlProxy until it is stopped (`-only-testing`).
pub const RUN_SERVICE: &str = "CtrlProxyUITests/CtrlProxyUITests/testRunService";

/// The runner's port (`CtrlProxyUITests.getPort`).
pub const PORT_ENV: &str = "CTRL_PROXY_IOS_PORT";
/// How long the runner serves, in seconds (`getTimeout`; 86400 when unset).
pub const TIMEOUT_ENV: &str = "CTRL_PROXY_IOS_TIMEOUT";
/// The app the runner drives by default (`getBundleId`).
pub const BUNDLE_ENV: &str = "CTRL_PROXY_IOS_BUNDLE_ID";
/// The device id `/health` answers with (`WebSocketConnection.currentDeviceId`).
pub const DEVICE_ENV: &str = "AUTOMOBILE_DEVICE_ID";

/// The first port tried when none is asked for: the runner's own default.
pub const FIRST_PORT: u16 = super::DEFAULT_PORT;
/// How many ports from [`FIRST_PORT`] are tried.
pub const PORT_SPAN: u16 = 100;

/// The runner serves this long when the caller doesn't say: a day, AutoMobile's default.
pub const SERVE_S: u64 = 86_400;

/// The request a `/health` probe sends.
pub const HEALTH_REQUEST: &str = "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";

/// What a `ctrlproxy` call does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Installs the runner and the app it hosts.
    Install,
    /// Installs them when missing, starts the runner and waits for `/health`.
    Start,
    /// Whether they are installed and the runner answers.
    Status,
    /// Stops the runner.
    Stop,
}

impl Action {
    /// The choices, for messages and the method table.
    pub const CHOICES: &'static str = "install|start|status|stop";

    /// Reads `action` (`status` when absent).
    pub fn parse(text: Option<&str>) -> Result<Action, String> {
        Ok(match text.unwrap_or("status") {
            "install" => Action::Install,
            "start" => Action::Start,
            "status" => Action::Status,
            "stop" => Action::Stop,
            other => return Err(format!("action must be one of {} (got `{other}`)", Action::CHOICES)),
        })
    }

    /// Whether it needs the `.xctestrun` (install and start do).
    pub fn needs_xctestrun(self) -> bool {
        matches!(self, Action::Install | Action::Start)
    }
}

/// What a `.xctestrun` says about the runner's test target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Runner {
    /// The UI-test runner app (`TestHostPath`), `__TESTROOT__` resolved.
    pub runner_app: PathBuf,
    /// Its bundle id (`TestHostBundleIdentifier`).
    pub runner_bundle_id: String,
    /// The app the UI tests drive (`UITargetAppPath`), when the target names one.
    pub host_app: Option<PathBuf>,
}

/// The test target the runner is (`RUN_SERVICE`'s first part).
fn target_name() -> &'static str {
    RUN_SERVICE.split('/').next().unwrap_or(RUN_SERVICE)
}

/// Reads the runner's target from a `.xctestrun`'s XML (format 1: targets keyed by name at the top;
/// format 2: `TestConfigurations[].TestTargets[]`). `dir` is the file's directory, `__TESTROOT__`.
pub fn runner(xml: &str, dir: &Path) -> Result<Runner, String> {
    let doc = crate::plist::xml_to_json(xml).ok_or("the .xctestrun isn't an XML property list")?;
    let name = target_name();
    let target = doc
        .get(name)
        .filter(|t| t.get("TestHostPath").is_some())
        .or_else(|| {
            let configs = doc.get("TestConfigurations")?.as_array()?;
            configs
                .iter()
                .filter_map(|c| c.get("TestTargets")?.as_array())
                .flatten()
                .find(|t| t.get("BlueprintName").and_then(|b| b.as_str()) == Some(name))
        })
        .ok_or_else(|| format!("the .xctestrun has no `{name}` test target (build it with scripts/ondevice-build.sh ios)"))?;
    let field = |key: &str| target.get(key).and_then(|v| v.as_str()).filter(|s| !s.is_empty());
    let resolve = |text: &str| -> Result<PathBuf, String> {
        let rest = text.strip_prefix("__TESTROOT__/").ok_or_else(|| format!("`{text}` isn't under __TESTROOT__"))?;
        Ok(dir.join(rest))
    };
    let runner_app = resolve(field("TestHostPath").ok_or("the runner target has no TestHostPath")?)?;
    let runner_bundle_id = field("TestHostBundleIdentifier").ok_or("the runner target has no TestHostBundleIdentifier")?.to_owned();
    let host_app = field("UITargetAppPath").map(resolve).transpose()?;
    Ok(Runner { runner_app, runner_bundle_id, host_app })
}

/// The runner's environment for one start.
pub fn runner_env(port: u16, serve_s: u64, udid: &str, bundle_id: Option<&str>) -> Vec<(&'static str, String)> {
    let mut env = vec![(PORT_ENV, port.to_string()), (TIMEOUT_ENV, serve_s.to_string()), (DEVICE_ENV, udid.to_owned())];
    if let Some(b) = bundle_id {
        env.push((BUNDLE_ENV, b.to_owned()));
    }
    env
}

/// `xml` with `env` added to the runner target's `EnvironmentVariables`, which `xcodebuild` hands
/// the runner. Refuses a `.xctestrun` that already sets one of them (it would be ambiguous which
/// one the runner reads).
pub fn with_env(xml: &str, env: &[(&str, String)]) -> Result<String, String> {
    let options = roxmltree::ParsingOptions { allow_dtd: true, ..roxmltree::ParsingOptions::default() };
    let doc = roxmltree::Document::parse_with_options(xml, options).map_err(|e| format!("the .xctestrun: {e}"))?;
    let name = target_name();
    let target = doc
        .descendants()
        .filter(|n| n.has_tag_name("dict"))
        .find(|d| {
            value_of(*d, "TestHostPath").is_some()
                && (value_of(*d, "BlueprintName").and_then(|b| b.text()) == Some(name)
                    || d.prev_sibling_element().is_some_and(|k| k.has_tag_name("key") && k.text() == Some(name)))
        })
        .ok_or_else(|| format!("the .xctestrun has no `{name}` test target"))?;
    let entries: String = env.iter().map(|(k, v)| format!("<key>{}</key><string>{}</string>", escape(k), escape(v))).collect();
    let Some(vars) = value_of(target, "EnvironmentVariables") else {
        // No dict yet: add the key and the dict just before the target's TestHostPath.
        let key = value_of(target, "TestHostPath").and_then(|v| v.prev_sibling_element()).ok_or("the runner target has no TestHostPath")?;
        let at = key_offset(xml, &doc, key, "TestHostPath")?;
        return Ok(splice(xml, at..at, &format!("<key>EnvironmentVariables</key><dict>{entries}</dict>")));
    };
    if !vars.has_tag_name("dict") {
        return Err("the runner target's EnvironmentVariables isn't a dict".into());
    }
    for (k, _) in env {
        if value_of(vars, k).is_some() {
            return Err(format!("the .xctestrun already sets {k}; simee sets it per start"));
        }
    }
    let key = vars.prev_sibling_element().ok_or("the .xctestrun's EnvironmentVariables has no key")?;
    let at = key_offset(xml, &doc, key, "EnvironmentVariables")? + "<key>EnvironmentVariables</key>".len();
    // The dict's opening tag follows its key: `<dict>` takes the entries after it, `<dict/>`
    // becomes a dict holding them.
    let open = xml[at..].find('<').map(|i| at + i).ok_or("the .xctestrun ends after EnvironmentVariables")?;
    let close = xml[open..].find('>').map(|i| open + i + 1).ok_or("the .xctestrun ends inside a tag")?;
    let tag: String = xml[open..close].chars().filter(|c| !c.is_whitespace()).collect();
    match tag.as_str() {
        "<dict/>" => Ok(splice(xml, open..close, &format!("<dict>{entries}</dict>"))),
        "<dict>" => Ok(splice(xml, close..close, &entries)),
        _ => Err("the runner target's EnvironmentVariables isn't a dict".into()),
    }
}

/// The value after `<key>{key}</key>` among a dict's children.
fn value_of<'a, 'i>(dict: roxmltree::Node<'a, 'i>, key: &str) -> Option<roxmltree::Node<'a, 'i>> {
    let kids: Vec<_> = dict.children().filter(roxmltree::Node::is_element).collect();
    kids.iter().position(|k| k.has_tag_name("key") && k.text() == Some(key)).and_then(|i| kids.get(i + 1).copied())
}

/// Where `key` (a `<key>{text}</key>` element of `doc`) starts in `xml`: the n-th
/// `<key>{text}</key>` of the text, n being its place among the document's keys with that text.
/// Refuses a file whose text and document disagree (a key spelled with spaces, one in a comment).
fn key_offset(xml: &str, doc: &roxmltree::Document<'_>, key: roxmltree::Node<'_, '_>, text: &str) -> Result<usize, String> {
    let same: Vec<_> = doc.descendants().filter(|n| n.has_tag_name("key") && n.text() == Some(text)).collect();
    let spelled = format!("<key>{text}</key>");
    let offsets: Vec<usize> = xml.match_indices(&spelled).map(|(i, _)| i).collect();
    if offsets.len() != same.len() {
        return Err(format!("the .xctestrun writes `{text}` in a way simee can't edit (as {spelled})"));
    }
    let nth = same.iter().position(|n| *n == key).ok_or("the key isn't in the document")?;
    Ok(offsets[nth])
}

fn splice(xml: &str, range: std::ops::Range<usize>, with: &str) -> String {
    let mut out = String::with_capacity(xml.len() + with.len());
    out.push_str(&xml[..range.start]);
    out.push_str(with);
    out.push_str(&xml[range.end..]);
    out
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The name of the per-device copy of a `.xctestrun`, written beside it (`__TESTROOT__` is its
/// directory, so it can live nowhere else).
pub fn env_copy_name(udid: &str) -> String {
    format!("simee-ctrlproxy-{udid}.xctestrun")
}

/// `xcodebuild`'s arguments to run the runner's service on the simulator `udid`.
pub fn xcodebuild_args(xctestrun: &str, udid: &str) -> Vec<String> {
    vec![
        "test-without-building".into(),
        "-xctestrun".into(),
        xctestrun.into(),
        "-destination".into(),
        format!("platform=iOS Simulator,id={udid}"),
        format!("-only-testing:{RUN_SERVICE}"),
    ]
}

/// What `/health` answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Health {
    /// `ok` from a serving runner.
    pub status: String,
    /// The port the runner says it bound.
    pub port: Option<u16>,
    /// The device the runner runs on (`AUTOMOBILE_DEVICE_ID`, else `SIMULATOR_UDID`).
    pub device_id: Option<String>,
}

impl Health {
    /// Whether this is a serving runner on `udid` (a runner that names no device is taken at its word).
    pub fn serves(&self, udid: &str) -> bool {
        self.status == "ok" && self.device_id.as_deref().is_none_or(|d| d.eq_ignore_ascii_case(udid))
    }
}

/// Reads an HTTP response to [`HEALTH_REQUEST`].
pub fn health(response: &str) -> Result<Health, String> {
    let (head, body) = response.split_once("\r\n\r\n").ok_or("no HTTP response")?;
    let status_line = head.lines().next().unwrap_or_default();
    if status_line.split_whitespace().nth(1) != Some("200") {
        return Err(format!("/health answered `{status_line}`"));
    }
    let v: serde_json::Value = serde_json::from_str(body.trim()).map_err(|e| format!("/health's body isn't JSON: {e}"))?;
    let status = v.get("status").and_then(|s| s.as_str()).ok_or("/health's body has no status")?.to_owned();
    let port = v.get("port").and_then(serde_json::Value::as_u64).and_then(|p| u16::try_from(p).ok());
    let device_id = v.get("deviceId").and_then(|d| d.as_str()).map(str::to_owned);
    Ok(Health { status, port, device_id })
}

/// The port a start uses: `requested`, else the first port from [`FIRST_PORT`] that `free` says
/// nothing holds.
pub fn pick_port(requested: Option<u16>, mut free: impl FnMut(u16) -> bool) -> Result<u16, String> {
    if let Some(p) = requested {
        return if p == 0 { Err("port must be 1 to 65535".into()) } else { Ok(p) };
    }
    (FIRST_PORT..FIRST_PORT.saturating_add(PORT_SPAN))
        .find(|p| free(*p))
        .ok_or_else(|| format!("no free port in {FIRST_PORT}..{}: name one with `port`", FIRST_PORT.saturating_add(PORT_SPAN) - 1))
}

/// What simee keeps of a runner it started, per device (`<state>/ctrlproxy/<udid>.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// `xcodebuild`'s pid, the leader of its own process group.
    pub pid: u32,
    pub port: u16,
    /// The `.xctestrun` copy that carries the runner's environment (removed at stop).
    pub xctestrun: String,
    /// Where `xcodebuild`'s output goes.
    pub log: String,
    pub runner_bundle_id: String,
    pub host_bundle_id: Option<String>,
    /// When it started, milliseconds since the Unix epoch.
    pub started_ms: u64,
}

impl Record {
    /// The record as JSON text.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Reads a record; `None` for one that doesn't parse (an older or damaged file is no runner).
    pub fn parse(text: &str) -> Option<Record> {
        serde_json::from_str(text).ok()
    }
}

/// The last `lines` lines of `log`, for an error that names why a start failed.
pub fn log_tail(log: &str, lines: usize) -> String {
    let all: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

#[cfg(test)]
mod tests;
