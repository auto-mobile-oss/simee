//! The settings agent (#2603): `settings`' native path on Android. `native/SimeeSettings.java`
//! calls the settings provider directly as the shell user (the provider's `call`, as the stock
//! `settings` command does), so a get, put, delete or list is one exchange on a guest socket, with
//! no `adb shell` per call. It never takes UiAutomation, so it runs beside `observe`'s server
//! ([`crate::ui`]), uiautomator and instrumentation tests.
//!
//! It is carried, pushed and run like the UI server: simee's own `native/SimeeSettings.dex`, built by
//! `native/build.sh` and cached by the hash of the source and that dex ([`dex`]; a checkout whose source changed since
//! compiles it with `javac` and `d8`), pushed to `/data/local/tmp`, run detached as shell
//! (`CLASSPATH=<dex> setsid app_process /system/bin SimeeSettings <version>`). One runs per device,
//! started by the first call that finds none and reused by every later one; [`Adb::settings_agent_stop`]
//! stops it. Each call is one connection to `localabstract:simee-settings`: over simee's own adb
//! client ([`crate::adb::native::NativeAdb::exchange`]) where the device has it, else through an
//! `adb forward`. The wire is `sim_guest::settings_provider`'s `agent_*`.
//!
//! The same agent carries `intent` and `app_links`' native path (#2617): a typed intent sent
//! through the binder calls `am` makes, and `DomainVerificationManager`, as shell, with no second
//! process on the device ([`Adb::agent_request`]; the requests are `sim_guest::intent`'s and
//! `sim_guest::app_links`'). And `content`'s (#2775): a provider's query, insert, update, delete and
//! call through its `IContentProvider`, as the `content` command makes them
//! (`sim_guest::content_provider`'s request). And `ime`'s (#2770): `IInputMethodManager`'s lists and
//! the input_method service's shell command, as `ime` makes them (`sim_guest::device_ime`'s request).
//! And `app_ops` and `notification_policy`'s (#2472): the appops, notification and package
//! services' own shell commands and dumps, as `appops`, `cmd notification`, `pm` and `dumpsys` run
//! them (`sim_guest::app_ops::Command`'s request). And `system` and `clock`'s (#2661): `cmd
//! notification set_dnd` and `cmd alarm set-time` the same way, and `{"op": "clock"}`, the guest's
//! wall clock and zone. And `notification_post`'s channel and action buttons (#2471), through
//! `INotificationManager`. And `wait_idle`'s jank criterion (#4556): the activity service's dump for
//! the app in front, and the app's `gfxinfo` report and its reset.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_guest::settings_provider::{self as provider, AGENT_SOCKET, AgentError, Namespace, User};

use crate::Android;
use crate::adb::OpError;
use crate::adb::native::{DROPPED, dropped};
use crate::apps::{Adb, failure};
use crate::ui::{self, Embedded, Program};

/// The agent's Java source.
pub const SOURCE: &str = include_str!("../native/SimeeSettings.java");
const CLASS: &str = "SimeeSettings";
static EMBEDDED: Embedded = Embedded::new(include_bytes!("../native/SimeeSettings.dex"), include_str!("../native/SimeeSettings.sha256"));
const DEVICE_TMP: &str = "/data/local/tmp";
/// Written by the agent once it serves: `<pid> <version>`.
const PID_FILE: &str = "/data/local/tmp/simee-settings.pid";
/// The running agent's log: each start writes its own and the one that serves is moved here.
const LOG: &str = "/data/local/tmp/simee-settings.log";
/// How long the agent gets to start: a JVM on a loaded guest.
const START_LIMIT: Duration = Duration::from_secs(20);
/// How long a stopped agent gets to exit.
const STOP_LIMIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(50);
/// The least time an exchange's `adb forward` gets.
const FORWARD_LEAST: Duration = Duration::from_secs(1);
/// The lowest API the agent runs on: the provider's DELETE_ and LIST_ calls are Android 11's.
pub const MIN_API: u32 = 30;

/// The agent's version: the hash of its source and of simee's own dex, in its dex's name, on its command line and in every
/// request, so a device never answers from a stale build.
pub fn version() -> String {
    static VERSION: LazyLock<String> = LazyLock::new(|| ui::program_version(SOURCE, &EMBEDDED));
    VERSION.clone()
}

/// The dex's file name, on the host and on the device.
pub fn dex_name() -> String {
    format!("simee-settings-{}.dex", version())
}

fn program() -> Program {
    Program { class: CLASS, source: SOURCE, dex: dex_name(), embedded: &EMBEDDED }
}

/// Whether the agent's checked-in dex is its source's, so this host builds nothing.
pub fn embedded() -> bool {
    EMBEDDED.is_of(SOURCE)
}

/// Writes the agent's dex to the cache, or builds it when its source changed, and returns its path on the host (beside the UI server's).
pub fn dex(sdk_root: Option<&Path>) -> Result<PathBuf, String> {
    ui::dex_of(&program(), &ui::cache_dir(), sdk_root)
}

/// The dex `android` pushes: its [`Android::settings_agent_dex`], else simee's own.
pub fn local_dex(android: &Android) -> Result<PathBuf, String> {
    match &android.settings_agent_dex {
        Some(dex) => Ok(dex.clone()),
        None => dex(android.env.sdk_root.as_deref()),
    }
}

/// Whether this host can supply the agent: its dex is given, or simee's own is in the cache (written there now, so a
/// cache that can't be written says so here and not inside the action), or a build of a changed source is, or the
/// toolchain that builds it is here. Touches no device, so `backend: auto` can fall back to stock when it can't.
pub fn available(android: &Android) -> Result<(), String> {
    if let Some(dex) = &android.settings_agent_dex {
        return if dex.is_file() { Ok(()) } else { Err(format!("the settings agent's dex {} isn't a file", dex.display())) };
    }
    available_in(&ui::cache_dir(), android.env.sdk_root.as_deref())
}

fn available_in(cache: &Path, sdk_root: Option<&Path>) -> Result<(), String> {
    if embedded() {
        return ui::dex_of(&program(), cache, sdk_root).map(drop).map_err(|e| format!("the settings agent: {e}"));
    }
    if cache.join(dex_name()).is_file() {
        return Ok(());
    }
    ui::toolchain(&program(), sdk_root).map(drop).map_err(|e| e.replace("the UI server", "the settings agent"))
}

/// One provider call: what the agent's reply carries.
#[derive(Clone, Copy, Debug)]
pub struct Call<'a> {
    pub op: &'a str,
    pub namespace: Namespace,
    pub user: Option<&'a User>,
    pub key: Option<&'a str>,
    pub value: Option<&'a str>,
}

/// The probe's shell line: the API level, whether this version's dex is on the device (one of 0 bytes
/// was never written out before the guest stopped, so it isn't), and the
/// pid file's pid when that process is an agent.
fn probe_script() -> String {
    format!(
        "echo api $(getprop ro.build.version.sdk); [ -s {DEVICE_TMP}/{dex} ] && echo pushed; \
         if [ -f {PID_FILE} ]; then read p v < {PID_FILE}; \
         cat /proc/$p/cmdline 2>/dev/null | tr '\\0' ' ' | grep -q {CLASS} && echo pid $p; fi; true",
        dex = dex_name()
    )
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Probe {
    api: u32,
    pushed: bool,
    pid: Option<u32>,
}

fn parse_probe(out: &str) -> Probe {
    let mut probe = Probe::default();
    for line in out.lines() {
        let mut words = line.split_whitespace();
        match words.next() {
            Some("api") => probe.api = words.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            Some("pushed") => probe.pushed = true,
            Some("pid") => probe.pid = words.next().and_then(|v| v.parse().ok()),
            _ => {}
        }
    }
    probe
}

/// What a start's log says: `None` while it says nothing yet, else the pid or why not.
fn parse_start(log: &str) -> Option<Result<u32, String>> {
    for line in log.lines() {
        if let Some(rest) = line.strip_prefix("simee-settings ready ") {
            let pid = rest.split_whitespace().find_map(|w| w.strip_prefix("pid=")?.parse().ok());
            return Some(pid.ok_or_else(|| format!("the settings agent's ready line is malformed: {line}")));
        }
        if let Some(rest) = line.strip_prefix("simee-settings error ") {
            return Some(Err(rest.to_owned()));
        }
    }
    None
}

/// A name no other start uses: `<pid>-<ns>`.
fn unique() -> String {
    let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    format!("{}-{ns}", std::process::id())
}

/// Moves a pushed dex into place in one rename, then removes other versions' dexes.
fn install_dex_script(pushed: &str) -> String {
    let name = dex_name();
    format!(
        "fsync {pushed} 2>/dev/null; mv -f {pushed} {DEVICE_TMP}/{name} && {{ cd {DEVICE_TMP} && for f in simee-settings-*.dex; do [ \"$f\" = {name} ] || rm -f \"$f\"; done; true; }}"
    )
}

/// What an agent request's error says when the agent answered a dead binder (#4183) even after it
/// was restarted: the service ran nothing, so another path may run the call.
pub const STALE: &str = "the settings agent's binders are dead: ";

/// Whether an agent request's error says the agent never ran the request: it didn't start
/// ([`START_FAILED`]) or its binders stayed dead after a restart ([`STALE`]). Another path may run it.
pub fn nothing_ran(error: &str) -> bool {
    error.contains(START_FAILED) || error.contains(STALE)
}

/// What an agent request's error starts with when the agent couldn't be started on the device:
/// nothing was sent, so no request has run.
pub const START_FAILED: &str = "the settings agent did not start: ";

/// One request's life: `send` it (`None` when nothing listens), `start` the agent when none
/// serves, replace another version once, and restart an agent whose binders died once and send
/// the request again (#4183). A dead binder ran nothing, so the retry can't apply a change twice.
/// A connection that drops before the reply ends (#4276: adbd hangs up its whole transport) is
/// sent again once, on a new connection, and so is one the agent closed with no answer (it died
/// with the framework), only when the request is `repeatable`
/// ([`provider::agent_repeatable`]): the agent may have run it.
pub(crate) fn exchange(
    send: &mut dyn FnMut() -> Result<Option<Vec<u8>>, String>,
    start: &mut dyn FnMut() -> Result<(), String>,
    stop: &mut dyn FnMut() -> Result<(), String>,
    repeatable: bool,
) -> Result<Value, String> {
    let mut started = false;
    let mut restarted = false;
    let mut resent = false;
    loop {
        let sent = match send() {
            Err(e) if repeatable && !resent && e.contains(DROPPED) => {
                resent = true;
                continue;
            }
            // The agent took the request and died before it answered, as with the framework.
            Ok(Some(reply)) if reply.is_empty() => {
                if repeatable && !resent {
                    resent = true;
                    continue;
                }
                return Err("the settings agent closed the connection before it answered; the request may have run".into());
            }
            sent => sent?,
        };
        let Some(reply) = sent else {
            if started {
                return Err(format!("{START_FAILED}it started but nothing serves its socket"));
            }
            start().map_err(|e| format!("{START_FAILED}{e}"))?;
            started = true;
            continue;
        };
        match provider::agent_reply(&String::from_utf8_lossy(&reply)) {
            Ok(v) => return Ok(v),
            // Another version acted on nothing: replace it once.
            Err(AgentError::Version(_)) if !started => {
                stop().map_err(|e| format!("{START_FAILED}{e}"))?;
                start().map_err(|e| format!("{START_FAILED}{e}"))?;
                started = true;
            }
            // Its binders died with the system server: a new agent looks the services up again.
            Err(e) if e.is_stale() && !restarted => {
                let why = e.to_string();
                stop().map_err(|e| format!("{START_FAILED}restarting after `{why}`: {e}"))?;
                start().map_err(|e| format!("{START_FAILED}restarting after `{why}`: {e}"))?;
                restarted = true;
                started = true;
            }
            Err(e) if e.is_stale() => return Err(format!("{STALE}{e}")),
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// [`Adb::settings_agent_ready`] over a ping's `send`. An agent answers a ping whatever its version,
/// so its answer's `version` says whether to replace it.
fn ready(
    send: &mut dyn FnMut() -> Result<Option<Vec<u8>>, String>,
    start: &mut dyn FnMut() -> Result<(), String>,
    stop: &mut dyn FnMut() -> Result<(), String>,
    starting: &mut Duration,
) -> Result<(), String> {
    let mut start = || {
        let begun = Instant::now();
        let started = start();
        *starting += begun.elapsed();
        started
    };
    let current = |reply: &Value| reply.get("version").and_then(Value::as_str) == Some(version().as_str());
    if current(&exchange(send, &mut start, stop, true)?) {
        return Ok(());
    }
    stop().and_then(|()| start()).map_err(|e| format!("{START_FAILED}{e}"))?;
    if current(&exchange(send, &mut start, stop, true)?) {
        return Ok(());
    }
    Err(format!("{START_FAILED}another version of it still answers"))
}

impl Adb {
    /// One exchange with the guest socket `name`: `request` written, the reply read until the
    /// guest closes. `None` when nothing listens there (nothing reached the guest). Over simee's
    /// own adb client where the device has one, else through an `adb forward` removed after.
    pub fn abstract_exchange(&self, name: &str, request: &[u8], limit: Duration) -> Result<Option<Vec<u8>>, String> {
        if let Some(native) = &self.native {
            match native.exchange(&format!("localabstract:{name}"), request, limit) {
                Ok(reply) => return Ok(reply),
                Err(OpError::NotRun(_)) if native.fallback => {}
                Err(e) => return Err(e.message()),
            }
        }
        let begun = Instant::now();
        // A forward stopped halfway may be left on the host, so a short `limit` still gives it a moment.
        let port = self.forward_abstract_within(name, limit.max(FORWARD_LEAST))?;
        let limit = limit.saturating_sub(begun.elapsed()).max(Duration::from_millis(1));
        let ran = (|| -> std::io::Result<Vec<u8>> {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
            stream.set_write_timeout(Some(limit))?;
            stream.set_read_timeout(Some(limit))?;
            stream.write_all(request)?;
            let mut out = Vec::new();
            stream.read_to_end(&mut out)?;
            Ok(out)
        })();
        let _ = self.remove_forward(port);
        // adb's forward accepts the connection and closes it when nothing listens on the device.
        ran.map(|out| (!out.is_empty()).then_some(out)).map_err(|e| {
            let how = if dropped(&e) { format!("{DROPPED} ({e})") } else { e.to_string() };
            format!("the guest socket @{name} through adb's port {port}: {how}")
        })
    }

    /// One provider call through the settings agent, starting it first when none serves, or
    /// restarting it when the one that serves is another version: its reply's fields.
    pub fn settings_agent_call(&self, local_dex: &dyn Fn() -> Result<PathBuf, String>, call: &Call<'_>) -> Result<Value, String> {
        let line = provider::agent_request(call.op, call.namespace, call.user, call.key, call.value, &version());
        self.agent_line(local_dex, &line, self.deadlines.query, provider::agent_repeatable(&json!({"op": call.op})))
    }

    /// Any other request of the agent (`intent` and `app_links`' `{"op": "intent"|"links", ..}`,
    /// #2617): `request` (an object, without `v`) sent to this version of the agent, started or
    /// replaced first as [`Adb::settings_agent_call`] does, with `limit` for its answer.
    pub fn agent_request(
        &self,
        local_dex: &dyn Fn() -> Result<PathBuf, String>,
        request: &Value,
        limit: Duration,
    ) -> Result<Value, String> {
        let repeatable = provider::agent_repeatable(request);
        let mut request = request.clone();
        let fields = request.as_object_mut().ok_or("an agent request is an object")?;
        fields.insert("v".into(), json!(version()));
        self.agent_line(local_dex, &format!("{request}\n"), limit, repeatable)
    }

    /// Has this version of the agent serving, started or replaced when it isn't, and adds the time
    /// that took to `starting`, whether or not it worked. `limit` is for its answer, not its start.
    pub fn settings_agent_ready(
        &self,
        local_dex: &dyn Fn() -> Result<PathBuf, String>,
        limit: Duration,
        starting: &mut Duration,
    ) -> Result<(), String> {
        let line = format!("{}\n", json!({"op": "ping", "v": version()}));
        ready(
            &mut || self.abstract_exchange(AGENT_SOCKET, line.as_bytes(), limit),
            &mut || self.settings_agent_start(local_dex).map(drop),
            &mut || self.settings_agent_stop().map(drop),
            starting,
        )
    }

    /// [`agent_request`](Self::agent_request)'s line: the agent started on demand, and a start that
    /// fails says [`START_FAILED`], having sent nothing. An agent that answers a dead binder
    /// ([`AgentError::is_stale`]: the framework restarted under it) is stopped, started and asked
    /// again once; one that still answers it, or won't restart, says [`STALE`] or [`START_FAILED`].
    /// A `repeatable` request whose connection drops is sent once more ([`exchange`]).
    fn agent_line(
        &self,
        local_dex: &dyn Fn() -> Result<PathBuf, String>,
        line: &str,
        limit: Duration,
        repeatable: bool,
    ) -> Result<Value, String> {
        exchange(
            &mut || self.abstract_exchange(AGENT_SOCKET, line.as_bytes(), limit),
            &mut || self.settings_agent_start(local_dex).map(drop),
            &mut || self.settings_agent_stop().map(drop),
            repeatable,
        )
    }

    /// Starts this version of the agent: pushes its dex (from `local_dex`, asked only when the
    /// device lacks it) and launches it, and waits for it to serve: its pid. Another start that
    /// won the socket is left to serve (the next call checks its version).
    pub fn settings_agent_start(&self, local_dex: &dyn Fn() -> Result<PathBuf, String>) -> Result<u32, String> {
        let query = self.deadlines.query;
        let probe = parse_probe(&self.shell(&probe_script(), query)?);
        if probe.api != 0 && probe.api < MIN_API {
            return Err(format!("the settings agent needs API {MIN_API} or later; this device is API {}", probe.api));
        }
        if !probe.pushed {
            let local = local_dex()?;
            let pushed = format!("{DEVICE_TMP}/.{}.{}", dex_name(), unique());
            let (ok, text) = self.run(&["push", &local.to_string_lossy(), &pushed], self.deadlines.start)?;
            if !ok {
                let _ = self.shell(&format!("rm -f {pushed}"), query);
                return Err(failure("adb push", &text));
            }
            self.shell(&install_dex_script(&pushed), query)?;
        }
        let log = format!("{DEVICE_TMP}/simee-settings-start-{}.log", unique());
        let start = format!(
            "find {DEVICE_TMP} -maxdepth 1 \\( -name 'simee-settings-start-*.log' -o -name '.simee-settings-*.dex.*' \\) -cmin +1 -delete >/dev/null 2>&1; \
             CLASSPATH={DEVICE_TMP}/{dex} setsid app_process /system/bin {CLASS} {version} </dev/null >{log} 2>&1 &",
            dex = dex_name(),
            version = version()
        );
        self.shell(&start, query)?;
        let deadline = Instant::now() + START_LIMIT;
        loop {
            let text = self.shell(&format!("cat {log} 2>/dev/null; true"), query)?;
            match parse_start(&text) {
                Some(Ok(pid)) => {
                    let _ = self.shell(&format!("mv -f {log} {LOG}"), query);
                    return Ok(pid);
                }
                // Another start's agent holds the socket: it serves.
                Some(Err(why)) if why.starts_with("socket") => {
                    let _ = self.shell(&format!("rm -f {log}"), query);
                    return Ok(parse_probe(&self.shell(&probe_script(), query)?).pid.unwrap_or(0));
                }
                Some(Err(why)) => {
                    let _ = self.shell(&format!("rm -f {log}"), query);
                    return Err(format!("the settings agent couldn't start: {why}"));
                }
                None if Instant::now() >= deadline => {
                    let _ = self.shell(&format!("rm -f {log}"), query);
                    let tail: Vec<&str> = text.lines().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect();
                    return Err(format!(
                        "the settings agent didn't start within {START_LIMIT:?}; its log: {}",
                        if tail.is_empty() { "(empty)".to_owned() } else { tail.join(" | ") }
                    ));
                }
                None => std::thread::sleep(POLL),
            }
        }
    }

    /// Asks the launcher to pin a widget of `provider` (#3050) in a process of the app's own `uid`,
    /// from this version's dex, which a running agent has put on the device.
    pub fn pin_widget(&self, provider: &sim_guest::android_widgets::Component, uid: u32) -> Result<(), String> {
        let script = sim_guest::android_widgets::pin_script(provider, uid, &format!("{DEVICE_TMP}/{}", dex_name()), CLASS);
        sim_guest::android_widgets::pin_answer(&self.shell_output(&script, self.deadlines.start)?.1, provider)
    }

    /// Stops the settings agent if one runs: asks it to quit, kills it when it doesn't answer (only
    /// the process its pid file names, and only if it is the agent), and waits for it to exit.
    /// `true` when one was running.
    pub fn settings_agent_stop(&self) -> Result<bool, String> {
        let query = self.deadlines.query;
        let quit = format!("{}\n", json!({"op": "quit"}));
        let answered = self.abstract_exchange(AGENT_SOCKET, quit.as_bytes(), query);
        let pid = match &answered {
            Ok(Some(reply)) => provider::agent_reply(&String::from_utf8_lossy(reply)).ok().and_then(|v| v["pid"].as_u64()),
            _ => None,
        };
        let pid = match pid {
            Some(pid) => u32::try_from(pid).ok(),
            None => {
                let probe = parse_probe(&self.shell(&probe_script(), query)?);
                if let Some(pid) = probe.pid {
                    self.shell(
                        &format!("cat /proc/{pid}/cmdline 2>/dev/null | tr '\\0' ' ' | grep -q {CLASS} && kill {pid}; true"),
                        query,
                    )?;
                }
                probe.pid
            }
        };
        let Some(pid) = pid else {
            let _ = self.shell(&format!("rm -f {PID_FILE}"), query);
            return Ok(matches!(answered, Ok(Some(_))));
        };
        let deadline = Instant::now() + STOP_LIMIT;
        while Instant::now() < deadline {
            let alive = self.shell(
                &format!("[ -d /proc/{pid} ] && cat /proc/{pid}/cmdline 2>/dev/null | tr '\\0' ' ' | grep -q {CLASS} && echo alive; true"),
                query,
            )?;
            if !alive.contains("alive") {
                let _ = self.shell(&format!("rm -f {PID_FILE}"), query);
                return Ok(true);
            }
            std::thread::sleep(POLL);
        }
        Err(format!("the settings agent (pid {pid}) didn't exit within {STOP_LIMIT:?}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_names_the_dex_and_follows_the_source() {
        assert_eq!(version().len(), 16);
        assert_eq!(dex_name(), format!("simee-settings-{}.dex", version()));
        assert_ne!(version(), crate::ui::version(), "its own build, not the UI server's");
        assert!(SOURCE.contains("public final class SimeeSettings"), "the class app_process runs");
        assert!(!SOURCE.contains("UiAutomation;") && !SOURCE.contains("import android.app.UiAutomation"), "it never takes UiAutomation");
        assert!(SOURCE.contains(&format!("\"{AGENT_SOCKET}\"")), "it serves the socket the host connects to");
    }

    /// Every service command `app_ops`, `notification_policy` and `notification_post` send the
    /// agent is one its `served` list lets through: `notification_post`'s `post` was missing, so
    /// the native path answered "this agent doesn't serve `cmd notification post`" on a device
    /// (#4183) while the test agent, which serves any verb, passed.
    #[test]
    fn the_agent_serves_every_service_command_the_host_sends() {
        use sim_guest::app_ops::Command;
        let commands = [
            Command::OpsGet { package: "p".into(), op: None },
            Command::OpsSet { package: "p".into(), op: "o".into(), mode: "allow".into() },
            Command::Listener { component: "p/.S".into(), allow: true },
            Command::Listener { component: "p/.S".into(), allow: false },
            Command::Dnd { package: "p".into(), allow: true },
            Command::Dnd { package: "p".into(), allow: false },
            Command::Permission { package: "p".into(), grant: true },
            Command::Permission { package: "p".into(), grant: false },
            Command::Post { tag: "t".into(), title: Some("T".into()), text: "x".into(), picture: None },
        ];
        let served = SOURCE.split("static boolean served(").nth(1).and_then(|s| s.split("\n        }\n").next()).expect("served()");
        for c in &commands {
            let req = c.agent_request();
            assert_eq!(req["call"], "shell", "{c:?}");
            let (service, verb) = (req["service"].as_str().expect("service"), req["args"][0].as_str().expect("verb"));
            assert!(served.contains(&format!("case \"{service}\":")), "{c:?}: no case for {service}");
            assert!(served.contains(&format!("args[0].equals(\"{verb}\")")), "{c:?}: `{service} {verb}` isn't served");
        }
        // `wait_idle`'s jank criterion (#4556).
        assert!(served.contains("service.equals(\"gfxinfo\")") && served.contains("args[1].equals(\"reset\")"));
        // `device_resources`' (#2519), whose lines are written out in sim-api.
        let mut lines = vec![("activity", "get-current-user"), ("role", "get-role-holders"), ("package", "list"), ("package", "dump")];
        // `intent`'s dry run (#4966).
        lines.extend(["query-activities", "resolve-activity", "query-services", "query-receivers"].map(|verb| ("package", verb)));
        lines.extend((0..=4).map(|n| ("package", sim_guest::device_resources::enabled_verb(n))));
        for (service, verb) in lines {
            assert!(served.contains(&format!("case \"{service}\":")), "no case for {service}");
            assert!(served.contains(&format!("args[0].equals(\"{verb}\")")), "`{service} {verb}` isn't served");
        }
    }

    /// A post with a channel or buttons (#2471) is an op of its own, which the agent dispatches.
    #[test]
    fn the_agent_serves_a_post_with_a_channel() {
        let look = sim_guest::notifications::Look::parse(&json!({"channel": "a"})).expect("ok").expect("a look");
        let post = sim_guest::app_ops::Command::Notify { tag: "t".into(), title: None, text: "x".into(), picture: None, look };
        let op = post.agent_request()["op"].as_str().expect("op").to_owned();
        assert!(SOURCE.contains(&format!("if (op.equals(\"{op}\"))")), "`{op}` isn't dispatched");
    }

    /// #4556: a ping is answered by any version, so an old agent is replaced before the caller's clock runs.
    #[test]
    fn an_agent_is_ready_once_this_version_answers_and_its_start_is_timed() {
        let answer = |v: &str| Some(json!({"ok": true, "version": v}).to_string());
        let run = |replies: Vec<Option<String>>, start_fails: bool| {
            let mut replies = replies.into_iter();
            let (mut starts, mut stops, mut starting) = (0, 0, Duration::ZERO);
            let out = ready(
                &mut || Ok(replies.next().expect("a scripted reply").map(|r| format!("{r}\n").into_bytes())),
                &mut || {
                    starts += 1;
                    std::thread::sleep(Duration::from_millis(2));
                    if start_fails { Err("no d8".to_owned()) } else { Ok(()) }
                },
                &mut || {
                    stops += 1;
                    Ok(())
                },
                &mut starting,
            );
            (out, starts, stops, starting >= Duration::from_millis(2))
        };
        assert_eq!(run(vec![answer(&version())], false), (Ok(()), 0, 0, false));
        assert_eq!(run(vec![None, answer(&version())], false), (Ok(()), 1, 0, true), "none served");
        assert_eq!(run(vec![answer("old"), answer(&version())], false), (Ok(()), 1, 1, true), "replaced");
        for replies in [vec![None], vec![answer("old")]] {
            let (out, _, _, timed) = run(replies, true);
            assert!(nothing_ran(&out.expect_err("no start")) && timed);
        }
        let (out, starts, ..) = run(vec![answer("old"), answer("old")], false);
        assert!(nothing_ran(&out.expect_err("still old")) && starts == 1);
    }

    /// A scripted guest socket: the replies it gives in order ([`DROP`] for a connection that
    /// drops), the starts and stops it saw.
    fn script(replies: Vec<Option<&str>>, restart_fails: bool) -> (Result<Value, String>, usize, usize, usize) {
        script_for(replies, restart_fails, true)
    }

    /// A connection that dropped under the request, as the native client words it.
    const DROP: &str = "<drop>";
    /// A connection the agent closed with no answer.
    const CLOSED: &str = "";

    fn script_for(replies: Vec<Option<&str>>, restart_fails: bool, repeatable: bool) -> (Result<Value, String>, usize, usize, usize) {
        let mut replies = replies.into_iter();
        let (mut sent, mut starts, mut stops) = (0, 0, 0);
        let out = exchange(
            &mut || {
                sent += 1;
                match replies.next().expect("a scripted reply") {
                    Some(DROP) => {
                        Err(format!("`adb -s emulator-5554 connect localabstract:simee-settings`: {DROPPED} after 0 bytes of the reply"))
                    }
                    Some(CLOSED) => Ok(Some(Vec::new())),
                    r => Ok(r.map(|r| format!("{r}\n").into_bytes())),
                }
            },
            &mut || {
                starts += 1;
                if restart_fails { Err("no d8".to_owned()) } else { Ok(()) }
            },
            &mut || {
                stops += 1;
                Ok(())
            },
            repeatable,
        );
        (out, sent, starts, stops)
    }

    /// #4276: a repeatable request whose connection dropped is sent once more, and answered.
    #[test]
    fn a_dropped_connection_is_sent_again_once_for_a_repeatable_request() {
        let (out, sent, starts, stops) = script_for(vec![Some(DROP), Some(FINE)], false, true);
        assert_eq!(out.expect("answered the second time")["value"], "1");
        assert_eq!((sent, starts, stops), (2, 0, 0), "no restart: the agent was fine");
        // Twice is not retried again: the second drop is the answer.
        let (out, sent, _, _) = script_for(vec![Some(DROP), Some(DROP)], false, true);
        let e = out.expect_err("dropped twice");
        assert!(e.contains(DROPPED) && !nothing_ran(&e), "{e}");
        assert_eq!(sent, 2, "one retry, not a loop");
    }

    /// An agent that died with the request in hand closes the connection with no answer: a repeatable
    /// request is sent again (which starts a new agent), any other says it may have run.
    #[test]
    fn a_connection_the_agent_closed_with_no_answer_is_sent_again_when_repeatable() {
        let (out, sent, starts, _) = script_for(vec![Some(CLOSED), None, Some(FINE)], false, true);
        assert_eq!(out.expect("answered by the new agent")["value"], "1");
        assert_eq!((sent, starts), (3, 1));
        let (out, sent, _, _) = script_for(vec![Some(CLOSED), Some(FINE)], false, false);
        let e = out.expect_err("not retried");
        assert!(e.contains("may have run") && !nothing_ran(&e), "{e}");
        assert_eq!(sent, 1);
    }

    /// The pin: a request that isn't safe to run twice (a notification post, an intent) is never
    /// sent again after a drop, and its error doesn't say nothing ran, so stock won't run it either.
    #[test]
    fn a_dropped_connection_is_not_retried_for_a_request_that_must_run_once() {
        let post = sim_guest::app_ops::Command::Post { tag: "t".into(), title: None, text: "x".into(), picture: None };
        let repeatable = provider::agent_repeatable(&post.agent_request());
        assert!(!repeatable, "a post is not repeatable");
        let (out, sent, starts, stops) = script_for(vec![Some(DROP), Some(FINE)], false, repeatable);
        let e = out.expect_err("not retried");
        assert!(e.contains(DROPPED) && !nothing_ran(&e), "{e}");
        assert_eq!((sent, starts, stops), (1, 0, 0), "sent once");
    }

    const DEAD: &str = r#"{"ok":false,"code":"failed","error":"put: DeadObjectException"}"#;
    const FINE: &str = r#"{"ok":true,"value":"1"}"#;

    #[test]
    fn a_dead_agent_is_restarted_and_the_request_sent_again() {
        let (out, sent, starts, stops) = script(vec![Some(DEAD), Some(FINE)], false);
        assert_eq!(out.expect("retried")["value"], "1");
        assert_eq!((sent, starts, stops), (2, 1, 1));
    }

    #[test]
    fn an_agent_that_is_still_dead_after_one_restart_says_so_and_is_not_restarted_again() {
        let (out, sent, starts, stops) = script(vec![Some(DEAD), Some(DEAD)], false);
        let e = out.expect_err("still dead");
        assert!(e.starts_with(STALE) && e.contains("DeadObjectException"), "{e}");
        assert!(nothing_ran(&e));
        assert_eq!((sent, starts, stops), (2, 1, 1), "once, not in a loop");
    }

    #[test]
    fn an_agent_that_will_not_restart_says_the_start_failed() {
        let (out, sent, _, _) = script(vec![Some(DEAD)], true);
        let e = out.expect_err("no restart");
        assert!(e.starts_with(START_FAILED) && e.contains("no d8") && e.contains("DeadObjectException"), "{e}");
        assert!(nothing_ran(&e));
        assert_eq!(sent, 1, "the request wasn't sent to an agent that couldn't start");
    }

    #[test]
    fn a_dead_binder_after_the_command_ran_is_not_retried() {
        let after = r#"{"ok":false,"code":"failed","error":"set (after the command ran): android.os.DeadObjectException"}"#;
        let (out, sent, starts, stops) = script(vec![Some(after)], false);
        let e = out.expect_err("reported");
        assert!(!nothing_ran(&e) && e.contains("after the command ran"), "{e}");
        assert_eq!((sent, starts, stops), (1, 0, 0), "sent once: the change was made");
    }

    #[test]
    fn other_refusals_are_neither_retried_nor_taken_for_a_dead_agent() {
        let denied = r#"{"ok":false,"code":"failed","error":"put: java.lang.SecurityException: no"}"#;
        let (out, sent, starts, stops) = script(vec![Some(denied)], false);
        let e = out.expect_err("refused");
        assert!(!nothing_ran(&e), "{e}");
        assert_eq!((sent, starts, stops), (1, 0, 0));
        // Nothing listening still starts the agent once, as before.
        let (out, sent, starts, _) = script(vec![None, Some(FINE)], false);
        assert!(out.is_ok());
        assert_eq!((sent, starts), (2, 1));
    }

    #[test]
    fn probes_and_start_logs_are_read() {
        assert_eq!(parse_probe("api 36\npushed\npid 4242\n"), Probe { api: 36, pushed: true, pid: Some(4242) });
        assert_eq!(parse_probe("api 29\n"), Probe { api: 29, pushed: false, pid: None });
        assert_eq!(parse_start(""), None);
        assert_eq!(parse_start("simee-settings ready pid=77 api=36 version=abc\n"), Some(Ok(77)));
        assert_eq!(parse_start("x\nsimee-settings error socket: taken\n"), Some(Err("socket: taken".into())));
        assert!(parse_start("simee-settings ready api=36\n").is_some_and(|r| r.is_err()));
    }

    #[test]
    fn the_install_keeps_only_this_versions_dex() {
        let s = install_dex_script("/data/local/tmp/.x");
        assert!(s.contains(&format!("; mv -f /data/local/tmp/.x /data/local/tmp/{}", dex_name())), "{s}");
        assert!(s.contains("simee-settings-*.dex"), "{s}");
    }

    /// `backend: auto` asks before the action, so a cache that can't take the dex sends it to stock.
    #[test]
    fn a_cache_that_cant_be_written_makes_the_agent_unavailable() {
        let d = sim_core::scratch::Scratch::new("simee-settings-cache");
        let cache = d.join("cache");
        assert_eq!(available_in(&cache, None), Ok(()));
        assert_eq!(std::fs::read(cache.join(dex_name())).expect("written before the action"), EMBEDDED.dex);
        // A file where the cache should be fails for every user, root too.
        std::fs::write(d.join("file"), b"").expect("file");
        let e = available_in(&d.join("file"), None).expect_err("not a directory");
        assert!(e.starts_with("the settings agent: couldn't write") && e.contains(sim_core::dirs::CACHE_ENV), "{e}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = d.join("locked");
            std::fs::create_dir(&locked).expect("dir");
            let mode = |m| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(m)).expect("chmod");
            mode(0o555);
            let root_writes = std::fs::write(locked.join("probe"), b"").is_ok();
            let e = available_in(&locked, None);
            // A read-only cache that already has the dex serves it.
            mode(0o755);
            assert_eq!(available_in(&locked, None), Ok(()));
            mode(0o555);
            let filled = available_in(&locked, None);
            mode(0o755);
            assert!(root_writes || e.is_err_and(|e| e.contains("couldn't write")), "a read-only folder");
            assert_eq!(filled, Ok(()));
        }
    }

    /// Builds the agent with this host's JDK and SDK when it has them (as `ui_tests` builds the UI
    /// server): the source compiles against a current `android.jar` and dexes for API 30.
    #[test]
    fn the_agent_builds_with_this_hosts_toolchain() {
        let sdk = std::env::var_os("ANDROID_HOME").map(PathBuf::from);
        let Ok(tools) = ui::Toolchain::find(sdk.as_deref()) else {
            eprintln!("skipped: no javac, d8 or android.jar on this host");
            return;
        };
        let dir = std::env::temp_dir().join(format!("simee-settings-build-{}", std::process::id()));
        let dex = ui::build_program(&program(), &dir, &tools).expect("build");
        assert!(std::fs::metadata(&dex).is_ok_and(|m| m.len() > 0), "{}", dex.display());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Against a running emulator over simee's own adb client only (no adb binary): the agent
    /// starts on first use, answers, stops cleanly, and starts again on the next call.
    /// `SIMEE_E2E_ADB_PORT=5771 cargo test -p simee-android settings_agent -- --ignored`.
    #[test]
    #[ignore = "needs a running emulator"]
    fn device_start_call_stop_and_restart() {
        let port: u16 = std::env::var("SIMEE_E2E_ADB_PORT").expect("SIMEE_E2E_ADB_PORT").parse().expect("port");
        let serial = format!("emulator-{}", port - 1);
        let native = crate::adb::native::NativeAdb::new(port, &serial, false);
        let adb = Adb { native: Some(native), ..Adb::bound(PathBuf::new(), serial) };
        let sdk = std::env::var_os("ANDROID_HOME").map(PathBuf::from);
        let local = || dex(sdk.as_deref());
        let list = |adb: &Adb| {
            let call = Call { op: "list", namespace: Namespace::Global, user: None, key: None, value: None };
            adb.settings_agent_call(&local, &call)
        };
        let rows = provider::agent_rows(&list(&adb).expect("list")).expect("rows");
        assert!(rows.contains_key("airplane_mode_on"), "{rows:?}");
        assert_eq!(adb.settings_agent_stop(), Ok(true), "it ran");
        assert_eq!(adb.abstract_exchange(AGENT_SOCKET, b"{}\n", Duration::from_secs(5)), Ok(None), "nothing listens once stopped");
        assert_eq!(adb.settings_agent_stop(), Ok(false), "nothing to stop");
        assert!(list(&adb).is_ok(), "the next call starts it again");
        assert_eq!(adb.settings_agent_stop(), Ok(true));
    }
}
