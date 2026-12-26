//! HTTPS inspection (#182), the part both platforms share: the shaping proxies (one per device,
//! owned by this long-running process, which `network_shape` on iOS and `network_inspect` on both
//! platforms start), the host's simee CA, the record of what each device was made to trust, and
//! `network_flows`' listing.
//!
//! Inspection is off by default and per device. Turning it on gives the device's proxy an
//! inspector and makes the device trust the CA (each platform's own way, in `ios.rs` and
//! `android_net.rs`); turning it off, or `network_clear`, takes both away. The CA lives in
//! simee's state directory (`inspect/`), its key readable only by its owner, and never leaves the
//! host: devices get only the certificate. Bodies stay in the proxy's memory, never on disk.
//!
//! **The record.** Before a device is changed, what is about to change is written to
//! `inspect/devices/<device>.json` ([`Record`]): the fingerprint of the CA certificate it is given
//! (from the very file or text installed), its Android store name, the proxy setting, and this
//! process. Off and `network_clear` undo what the record says, so they clean up after a process
//! that died while inspecting (a crash, a one-shot `simee call`) even though this one never held
//! that proxy, and `network_state` reports such a leftover as `stale`.
//!
//! **Listings redact.** `network_flows` replaces every credential header's value
//! (`Authorization`, `Cookie`, `Set-Cookie`, API keys and tokens: [`sim_netshape::capture::secret_header`])
//! with `[redacted]` and leaves bodies out, unless the call passes `reveal: true` (which the MCP
//! server classes as more than a read and confirms).
//!
//! **HAR export.** `network_har` (#710) writes the log as a HAR 1.2 file
//! ([`sim_netshape::har`]): the one place bodies leave memory, so they are written only with
//! `bodies: true`, credential headers only with `reveal: true` (both make the MCP server confirm),
//! and the file is made only its owner can read (0600).
//!
//! **Replay.** `network_replay` (#648) sends a captured request again from the host through the
//! device's proxy ([`sim_netshape::replay`]), so its shaping profile applies, and returns the
//! answer: status, timings, headers (credentials redacted unless `reveal: true`) and the body cut
//! at `body_limit`.
//!
//! **Mock rules.** `network_mock` (#708) gives the device's proxy rules that answer matching
//! requests with a canned response, delay them, or rewrite them on the way
//! ([`sim_netshape::mock`]): written to `inspect/mocks/<device>.json`, or a file the caller keeps,
//! which the proxy re-reads when it changes. They act on what inspection decrypts or watches, and
//! inspection off (or `network_clear`) drops them.
//! `network_mocks` lists them; each flow a rule decided says so (`mocked`).
//!
//! **Breakpoints.** `network_breakpoints` (#709) gives the proxy rules that hold a matching request
//! or response ([`sim_netshape::breakpoint`]) until `network_release` lets it go, with an edit or
//! as it was, or its timeout (30 s unless the rule says, 120 s at most) does. `network_paused`
//! lists what is held, credentials redacted. They act on what inspection decrypts or watches, are
//! kept in memory only, and inspection off (or `network_clear`) drops them and lets go of what
//! they hold.
//!
//! Decrypting needs sim-netshape's `inspect` feature (this crate's `inspect`); a build without it
//! answers `network_inspect {on: true}` with [`unavailable`], and still cleans up what a record
//! says.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sim_netshape::proxy::Proxy;

/// Shaping proxies, one per device (an iOS UDID, or `android:<avd>`), owned by this process.
static PROXIES: Mutex<Option<HashMap<String, Proxy>>> = Mutex::new(None);

/// Why `fail` is refused while inspecting: apps then reach only the proxy.
pub(crate) const FAIL_INSPECTED: &str = "`network_shape` can't fail connections while network_inspect is on: apps connect to its proxy, not \
     to their servers. Turn it off, or use a `network_mock` rule's `fail` (timeout, tls)";

/// The proxies `network_inspect` started rather than `network_shape`: turning inspection off
/// stops them and points the device away.
static OWNED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

pub(crate) fn with_proxies<T>(f: impl FnOnce(&mut HashMap<String, Proxy>) -> T) -> T {
    let mut guard = PROXIES.lock().unwrap_or_else(PoisonError::into_inner);
    f(guard.get_or_insert_with(Default::default))
}

/// Whether `network_inspect` started the proxy for `key`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn owned(key: &str) -> bool {
    OWNED.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|s| s.contains(key))
}

pub(crate) fn set_owned(key: &str, own: bool) {
    let mut guard = OWNED.lock().unwrap_or_else(PoisonError::into_inner);
    let set = guard.get_or_insert_with(Default::default);
    if own {
        set.insert(key.to_owned());
    } else {
        set.remove(key);
    }
}

/// Why a build without the feature can't inspect.
#[cfg_attr(feature = "inspect", allow(dead_code))]
pub(crate) fn unavailable() -> String {
    "this simee was built without HTTPS inspection (`--no-default-features`): build it with `--features inspect` (on in the default build and the desktop)".into()
}

/// The body bytes kept per body: `body_limit` (1 KiB to 16 MiB), else 1 MiB.
pub(crate) fn body_limit(p: &Value) -> Result<usize, String> {
    match p.get("body_limit") {
        None | Some(Value::Null) => Ok(sim_netshape::capture::DEFAULT_BODY_LIMIT),
        Some(v) => v
            .as_u64()
            .filter(|n| (1024..=16 << 20).contains(n))
            .map(|n| n as usize)
            .ok_or_else(|| "body_limit must be a whole number of bytes from 1024 to 16777216".into()),
    }
}

/// Whether the proxy for `key` is inspecting, and the hosts that refused simee's certificate.
pub(crate) fn state(key: &str) -> (bool, Vec<String>) {
    with_proxies(|m| m.get(key).map(|px| (px.inspecting(), px.pinned()))).unwrap_or_default()
}

/// Whether a call asks for secrets: a `network_flows` listing of decrypted bodies and credential
/// headers as they were sent (`reveal: true`), or a `network_har` that writes either to a file
/// (`bodies: true` or `reveal: true`), or a `recording_events` with `reveal: true`. The MCP server classes such a call as more than a read, and
/// asks it through this one rule (`catalog::call_effect`), so a new secret-bearing parameter is added here.
pub fn reveals_secrets(method: &str, p: &Value) -> bool {
    let set = |k: &str| p.get(k).is_some_and(|v| v != &Value::Bool(false) && !v.is_null());
    match method {
        "network_flows" => set("reveal"),
        "network_har" => set("reveal") || set("bodies"),
        // A recording's rows as they were recorded: arguments typed, log messages, credential headers.
        "recording_events" => set("reveal"),
        "recording_export" => set("reveal"),
        // The journal's priors and applied values can be user data (#2462).
        "journal" => set("reveal"),
        _ => false,
    }
}

/// Joins the proxy at `key`'s open connections to the processes that opened them (#650): each
/// one's client port against the device's `connections`, read (a socket scan) only when some open
/// connection is still unnamed. A socket is open while its tunnel runs, so this is when it can
/// match; the flow copies the owner from its connection when it is logged. `connections` answers
/// `None` when the scan failed. `app` is the app a process belongs to. A flow logged before
/// any listing named its connection stays unnamed.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn attribute(
    key: &str,
    connections: impl FnOnce() -> Option<Vec<sim_debug::net::Connection>>,
    app: impl Fn(i32) -> Option<String>,
) {
    let Some((port, pending)) = with_proxies(|m| m.get(key).map(|px| (px.port, px.pending_owners()))) else { return };
    if pending.is_empty() {
        return;
    }
    // A scan that failed (the device's processes unreadable) uses up no connection's tries.
    let Some(connections) = connections() else { return };
    let ports: Vec<u16> = pending.iter().map(|(_, p)| *p).collect();
    let found = sim_debug::net::owners(&ports, port, &connections);
    // One process often has many connections: its app is looked up once.
    let mut apps = std::collections::HashMap::new();
    let mut owner = |o: sim_debug::net::Owner| sim_netshape::proxy::FlowOwner {
        bundle_id: apps.entry(o.pid).or_insert_with(|| app(o.pid)).clone(),
        pid: o.pid,
        process: o.process,
    };
    let owners: Vec<_> = pending.iter().zip(found).filter_map(|((id, _), o)| o.map(|o| (*id, owner(o)))).collect();
    if !owners.is_empty() {
        with_proxies(|m| {
            if let Some(px) = m.get(key) {
                px.set_owners(&owners);
            }
        });
    }
}

/// `network_flows` for the proxy at `key`: every flow, or those after `since`, or the one `seq`
/// names. `host` and `process` keep only the flows of that host (and its subdomains) or process.
/// Credential headers are redacted and bodies left out unless `reveal: true`; with it,
/// `seq` (one flow) and `bodies: true` (a listing) carry the bodies. `missing` is the error when
/// the device has no proxy.
///
/// The answer is the list of flows. With `page: true` it is `{flows, first_seq, next_seq,
/// dropped}` instead (the oldest seq the log still holds, the seq the next flow takes, and how many
/// flows after `since` fell out of the 500-flow log unseen), and a `seq` the log doesn't hold says
/// `seq_status` `dropped` or `not_yet`.
pub(crate) fn flows(key: &str, p: &Value, missing: &str) -> Result<Value, String> {
    let since = crate::params::opt_u64(p, "since").unwrap_or(0);
    let bodies = crate::params::opt_bool(p, "bodies")?.unwrap_or(false);
    let reveal = crate::params::opt_bool(p, "reveal")?.unwrap_or(false);
    let page = crate::params::opt_bool(p, "page")?.unwrap_or(false);
    let seq = crate::params::opt_u64(p, "seq");
    let after = crate::params::opt_u64(p, "frames_after");
    let filter = flow_filter(p)?;
    let limit = whole_from_one(p, "limit")?.unwrap_or(usize::MAX);
    if bodies && !reveal {
        return Err("`bodies: true` returns decrypted bodies, which may hold secrets: pass `reveal: true` with it (an MCP client \
                    confirms that)"
            .into());
    }
    with_proxies(|m| {
        let px = m.get(key).ok_or_else(|| missing.to_owned())?;
        let (window, flows) = px.read_flows(seq, since, if seq.is_some() { reveal } else { bodies });
        let mut flows: Vec<sim_netshape::proxy::Flow> = flows.into_iter().filter(|f| filter.keeps(f)).collect();
        // The newest ones.
        flows.drain(..flows.len().saturating_sub(limit));
        let mut flows: Vec<_> = if reveal { flows } else { flows.iter().map(sim_netshape::proxy::Flow::redacted).collect() };
        for f in &mut flows {
            f.ws_cursor(after);
        }
        let flows = serde_json::to_value(flows).map_err(|e| e.to_string())?;
        if !page {
            return Ok(flows);
        }
        let mut out = json!({
            "flows": flows, "first_seq": window.first, "next_seq": window.next,
            "dropped": if seq.is_some() { 0 } else { window.dropped_since(since) },
        });
        if let Some(n) = seq
            && let Some(why) = window.missing(n)
        {
            out["seq_status"] = match window.lookup(n) {
                sim_netshape::flowpage::Lookup::Dropped => "dropped",
                _ => "not_yet",
            }
            .into();
            out["note"] = why.into();
        }
        Ok(out)
    })
}

/// A count from 1, or `None` when it isn't given.
fn whole_from_one(p: &Value, key: &str) -> Result<Option<usize>, String> {
    let read = |v: &Value| v.as_u64().and_then(|n| usize::try_from(n).ok()).filter(|n| *n > 0);
    p.get(key).filter(|v| !v.is_null()).map(|v| read(v).ok_or_else(|| format!("`{key}` is a count from 1, not {v}"))).transpose()
}

/// The flows a listing or a summary keeps: `host`, `process`, `bundle_id`, `method`, `status` and `min_ms`.
fn flow_filter(p: &Value) -> Result<sim_netshape::flowpage::Filter, String> {
    let text = |k: &str| {
        let read = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        p.get(k).filter(|v| !v.is_null()).map(|v| read(v).ok_or_else(|| format!("{k} must be a non-empty string"))).transpose()
    };
    let status = match text("status")? {
        None => None,
        Some(s) => Some(
            sim_netshape::flowpage::Status::parse(&s)
                .ok_or_else(|| format!("status is one (\"404\"), a class (\"5xx\") or \"failed\", not `{s}`"))?,
        ),
    };
    Ok(sim_netshape::flowpage::Filter {
        host: text("host")?,
        process: text("process")?,
        bundle_id: text("bundle_id")?,
        method: text("method")?,
        status,
        min_ms: crate::params::opt_u64(p, "min_ms"),
    })
}

/// `network_stats` for the proxy at `key` (#4782): its log summed by host and endpoint. `dropped` is
/// what fell out of the log after `since`, which the sums miss.
pub(crate) fn stats(key: &str, p: &Value, missing: &str) -> Result<Value, String> {
    let since = crate::params::opt_u64(p, "since").unwrap_or(0);
    let filter = flow_filter(p)?;
    let min_requests = whole_from_one(p, "min_requests")?.unwrap_or(1);
    with_proxies(|m| {
        let px = m.get(key).ok_or_else(|| missing.to_owned())?;
        let (window, flows) = px.read_flows(None, since, false);
        let kept = flows.iter().filter(|f| filter.keeps(f));
        let mut out = serde_json::to_value(sim_netshape::flowstats::stats(kept, min_requests)).map_err(|e| e.to_string())?;
        out["next_seq"] = window.next.into();
        out["dropped"] = window.dropped_since(since).into();
        Ok(out)
    })
}

/// `network_har` for the proxy at `key` (the device `device`): writes its log to `path` as a HAR
/// 1.2 file only its owner can read, and says what it holds and what the log had already dropped.
/// `path` must be absolute. Bodies only with `bodies: true` (which needs `reveal: true`, as
/// `network_flows` does), credential headers as sent only with `reveal: true`.
pub(crate) fn har(key: &str, device: &str, p: &Value, missing: &str) -> Result<Value, String> {
    let path = crate::params::need_str(p, "path")?;
    if !std::path::Path::new(path).is_absolute() {
        return Err(format!("path must be an absolute path: `{path}`"));
    }
    let opts = sim_netshape::har::Options {
        bodies: crate::params::opt_bool(p, "bodies")?.unwrap_or(false),
        reveal: crate::params::opt_bool(p, "reveal")?.unwrap_or(false),
    };
    if opts.bodies && !opts.reveal {
        return Err("`bodies: true` writes decrypted bodies, which may hold secrets: pass `reveal: true` with it (an MCP client \
                    confirms that), as network_flows does"
            .into());
    }
    let (flows, stats) = with_proxies(|m| m.get(key).map(|px| px.export(opts.bodies))).ok_or_else(|| missing.to_owned())?;
    let har = sim_netshape::har::build(&flows, &stats, device, env!("CARGO_PKG_VERSION"), opts);
    // The bodies are held once more by the proxy's export and by the HAR: free the export, and
    // serialize into the file instead of a third copy in memory.
    drop(flows);
    let bytes = write_owner_only(std::path::Path::new(path), &har, true)?;
    let s = &har.log.simee;
    let mut out = json!({
        "path": path, "bytes": bytes, "entries": s.entries, "tunnels_skipped": s.tunnels_skipped,
        "flows_dropped": s.flows_dropped, "bodies_dropped": s.bodies_dropped, "headers_dropped": s.headers_dropped,
        "bodies_truncated": s.bodies_truncated, "bodies": opts.bodies, "reveal": opts.reveal,
    });
    if !har.log.comment.is_empty() {
        out["note"] = har.log.comment.clone().into();
    }
    Ok(out)
}

/// `network_replay` for the proxy at `key`: sends flow `flow` (its `seq`) again through that
/// proxy and returns the answer. The proxy's lock is held only to read the flow, never while the
/// request is out.
pub(crate) fn replay(key: &str, p: &Value, missing: &str) -> Result<Value, String> {
    let o = replay_options(p)?;
    let seq = crate::params::opt_u64(p, "flow")
        .ok_or("missing number parameter `flow`: the seq of the request to send again (network_flows lists them)")?;
    let (port, flow, replays) =
        with_proxies(|m| m.get(key).map(|px| (px.port, px.flow(seq), px.replays()))).ok_or_else(|| missing.to_owned())?;
    let flow = flow.ok_or_else(|| format!("no flow {seq} in the device's log (it keeps the newest 500; network_flows lists them)"))?;
    let req = sim_netshape::replay::Request::from_flow(&flow)?;
    let opts = sim_netshape::replay::Options {
        body_limit: o.body_limit,
        timeout: std::time::Duration::from_secs(o.timeout_s),
        #[cfg(feature = "inspect")]
        tls: match req.scheme.as_str() {
            "https" => Some(sim_netshape::replay::tls_client(&[on::ca()?.der()])?),
            _ => None,
        },
    };
    let mut from = None;
    let got = sim_netshape::replay::send_from(port, &req, &opts, &mut |ours| {
        replays.begin(ours, seq);
        from = Some(ours);
    });
    let mut out = replay_json(seq, &req, &got, o.reveal);
    out["new_flow"] = json!(from.and_then(|ours| replays.end(ours, REPLAY_LOGGED)));
    Ok(out)
}

/// How long a replay waits for the proxy to log it, once it has the answer.
const REPLAY_LOGGED: std::time::Duration = std::time::Duration::from_secs(1);

/// `network_replay`'s options: what it reveals, the body bytes it keeps, and how long it waits.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReplayOptions {
    pub reveal: bool,
    pub body_limit: usize,
    pub timeout_s: u64,
}

/// Reads `network_replay`'s options: `reveal` (false), `body_limit` (1 MiB), `timeout_s` (30, from
/// 1 to 300).
pub(crate) fn replay_options(p: &Value) -> Result<ReplayOptions, String> {
    let timeout_s = crate::params::opt_u64(p, "timeout_s").unwrap_or(30);
    if !(1..=300).contains(&timeout_s) {
        return Err("timeout_s must be from 1 to 300 seconds".into());
    }
    Ok(ReplayOptions { reveal: crate::params::opt_bool(p, "reveal")?.unwrap_or(false), body_limit: body_limit(p)?, timeout_s })
}

/// What `network_replay` returns of the answer `got` to `req` (replayed from flow `seq`):
/// credential headers and secret query values redacted, and the body left out (its size stays),
/// unless `reveal`, as a `network_flows` listing does.
fn replay_json(seq: u64, req: &sim_netshape::replay::Request, got: &sim_netshape::proxy::Flow, reveal: bool) -> Value {
    let url = req.url();
    let (url, headers) = if reveal {
        (url, got.response_headers.clone())
    } else {
        (sim_netshape::capture::redact_url(&url), sim_netshape::capture::redact(&got.response_headers))
    };
    let error = got.outcome.strip_prefix("failed: ").map(str::to_owned);
    json!({
        "flow": seq, "method": req.method, "url": url, "protocol": "http/1.1",
        "status": got.status, "status_text": got.status.map(sim_netshape::har::reason),
        "outcome": got.outcome, "error": error, "millis": got.millis, "ttfb_ms": got.ttfb_ms,
        "request_body_size": req.body.len(), "response_headers": headers,
        "response_body_size": got.response_body_size, "content_type": got.content_type,
        "response_body": if reveal { got.response_body.clone() } else { None },
        "trailers_dropped": req.trailers_dropped,
    })
}

/// `network_mock` for the proxy at `key`: `rules` (a list, `[]` clears) are checked and written
/// to simee's own file for the device, or `file` names one the caller keeps; the proxy follows it
/// from now on. Connections open now close when there are rules, so the app meets them.
///
/// `expect` (with `rules`) makes the set a compare-and-set: the rules the caller built its list
/// from. When the proxy follows other rules by now (another client changed them, or the caller's
/// listing was stale), nothing is written and the answer says to list them again.
pub(crate) fn mock(key: &str, p: &Value, missing: &str) -> Result<Value, String> {
    let file = p.get("file").and_then(Value::as_str);
    let rules = p.get("rules").filter(|v| !v.is_null());
    let expect = p.get("expect").filter(|v| !v.is_null());
    if expect.is_some() && rules.is_none() {
        return Err("`expect` goes with `rules`: the rules the new list was built from".into());
    }
    let (path, checked) = match (file, rules) {
        (Some(_), Some(_)) => return Err("give `rules` or `file`, not both".into()),
        (Some(f), None) => {
            let path = PathBuf::from(f);
            if !path.is_absolute() {
                return Err(format!("file must be an absolute path: `{f}`"));
            }
            (Some(path), None)
        }
        (None, Some(v)) => {
            let list: Vec<sim_netshape::mock::Rule> =
                serde_json::from_value(v.clone()).map_err(|e| format!("rules must be a list of mock rules: {e}"))?;
            let checked = sim_netshape::mock::Rules::new(list, None)?;
            if let Some(r) = checked.rules.iter().find(|r| mock_files(r).any(|f| f.is_relative())) {
                return Err(format!("rule `{}`: a body_file given inline must be an absolute path", r.id));
            }
            let path = if checked.is_empty() { None } else { Some(mocks_path(key)?) };
            (path, Some(checked))
        }
        (None, None) => return Err("give `rules` (a list of mock rules; [] clears them) or `file` (a rules file simee follows)".into()),
    };
    with_proxies(|m| {
        let px = m.get(key).ok_or_else(|| missing.to_owned())?;
        // Under the proxies' lock, so the check and the write see the same rules.
        if let Some(want) = expect
            && serde_json::to_value(&px.mocks().0.rules).map_err(|e| e.to_string())? != *want
        {
            return Err("the mock rules changed since they were read: list them again (network_mocks) and redo the change".into());
        }
        if let (Some(path), Some(checked)) = (&path, &checked) {
            if let Some(d) = path.parent() {
                std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
            }
            // Rules can carry credentials in their answers: owner-only, like a HAR file.
            write_owner_only(path, &checked.rules, true)?;
        }
        let rules = px.set_mocks(path.clone())?;
        let mut out = json!({"rules": rules.rules.len(), "file": path, "inspecting": px.inspecting()});
        if !px.inspecting() && !rules.is_empty() {
            out["note"] = "the rules act on what inspection decrypts or watches: they apply once network_inspect is on".into();
        }
        Ok(out)
    })
}

/// `network_breakpoints` for the proxy at `key`: `rules` (a list, `[]` clears) are checked and
/// followed from now on. What was held goes on as it was, and connections open now close, so the
/// app's next requests meet the new rules.
pub(crate) fn breakpoints(key: &str, p: &Value, missing: &str) -> Result<Value, String> {
    let v = p.get("rules").filter(|v| !v.is_null()).ok_or("give `rules` (a list of breakpoints; [] clears them)")?;
    let list: Vec<sim_netshape::breakpoint::Breakpoint> =
        serde_json::from_value(v.clone()).map_err(|e| format!("rules must be a list of breakpoints: {e}"))?;
    let checked = sim_netshape::breakpoint::Breakpoints::new(list)?;
    with_proxies(|m| {
        let px = m.get(key).ok_or_else(|| missing.to_owned())?;
        let rules = px.set_breakpoints(checked);
        let mut out = json!({"rules": rules.rules.len(), "inspecting": px.inspecting()});
        if !px.inspecting() && !rules.is_empty() {
            out["note"] = "breakpoints act on what inspection decrypts or watches: they apply once network_inspect is on".into();
        }
        Ok(out)
    })
}

/// One hold as `network_paused` lists it: credentials redacted.
fn hold_json(h: &sim_netshape::breakpoint::Hold) -> Value {
    let held_ms = h.held_ms();
    let mut out = json!({
        "id": h.id, "breakpoint": h.breakpoint, "stage": h.stage.name(), "method": h.method, "host": h.host, "path": h.target,
        "request_headers": sim_netshape::capture::redact(&h.headers),
        "started_ms": h.started_ms, "held_ms": held_ms, "timeout_ms": h.timeout.as_millis() as u64,
        "remaining_ms": (h.timeout.as_millis() as u64).saturating_sub(held_ms),
    });
    if let Some(s) = h.status {
        out["status"] = s.into();
        out["response_headers"] = json!(sim_netshape::capture::redact(&h.response_headers));
    }
    out
}

/// `network_paused` for the proxy at `key`: what its breakpoints hold now, and the breakpoints.
pub(crate) fn paused(key: &str, missing: &str) -> Result<Value, String> {
    with_proxies(|m| {
        let px = m.get(key).ok_or_else(|| missing.to_owned())?;
        let held: Vec<Value> = px.paused().iter().map(|h| hold_json(h)).collect();
        Ok(json!({"paused": held, "breakpoints": px.breakpoints().rules, "inspecting": px.inspecting()}))
    })
}

/// `network_release` for the proxy at `key`: lets go of hold `id` (a request, to the origin; a
/// response, to the app), changed by `edit` when there is one.
pub(crate) fn release(key: &str, p: &Value, missing: &str) -> Result<Value, String> {
    let id = crate::params::need_str(p, "id")?;
    let edit = match p.get("edit").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(serde_json::from_value::<sim_netshape::breakpoint::Edit>(v.clone()).map_err(|e| {
            format!("edit must be {{respond?, rewrite_request?}} for a request or {{rewrite_response?}} for a response: {e}")
        })?),
    };
    let edited = edit.as_ref().is_some_and(|e| *e != sim_netshape::breakpoint::Edit::default());
    with_proxies(|m| {
        let px = m.get(key).ok_or_else(|| missing.to_owned())?;
        let hold = px.release(id, edit)?;
        Ok(json!({"released": hold.id, "breakpoint": hold.breakpoint, "stage": hold.stage.name(), "edited": edited,
                  "held_ms": hold.held_ms()}))
    })
}

/// The files a rule reads its bodies from.
fn mock_files(r: &sim_netshape::mock::Rule) -> impl Iterator<Item = &std::path::Path> {
    r.respond
        .as_ref()
        .and_then(|x| x.body_file.as_deref())
        .into_iter()
        .chain(r.rewrite_response.as_ref().and_then(|x| x.body_file.as_deref()))
}

/// `network_mocks` for the proxy at `key`: its rules, the file they come from, and why the file's
/// latest edit couldn't be read.
pub(crate) fn mocks(key: &str, missing: &str) -> Result<Value, String> {
    with_proxies(|m| {
        let px = m.get(key).ok_or_else(|| missing.to_owned())?;
        let (rules, file, error) = px.mocks();
        let hits: Vec<Value> = rules.hits().into_iter().map(|(id, hits, ended)| json!({"id": id, "hits": hits, "ended": ended})).collect();
        Ok(json!({"rules": rules.rules, "hits": hits, "file": file, "error": error, "inspecting": px.inspecting()}))
    })
}

/// simee's own rules file for a device: under `inspect/mocks/`, named as its record is.
fn mocks_path(key: &str) -> Result<PathBuf, String> {
    let record = record_path(key)?;
    let name = record.file_name().map(std::ffi::OsStr::to_os_string).unwrap_or_default();
    Ok(dir()?.join("mocks").join(name))
}

/// Writes `data` to `path` through a new file only its owner can read (0600), renamed into place:
/// a file already at `path` is replaced, never written through with its own (wider) mode, and
/// a reader never sees half a file. `value` is serialized straight into the file; the result is
/// the file's size. With `replace: false` a file already at `path` is refused (`already exists`),
/// never renamed over, even when it appears while this one is written. Windows has no creation
/// modes ([`sim_core::hostfs`]): there the file has the access its directory gives new files.
pub(crate) fn write_owner_only(path: &std::path::Path, value: &impl serde::Serialize, replace: bool) -> Result<u64, String> {
    write_file_owner_only(path, replace, |w| serde_json::to_writer_pretty(w, value).map_err(std::io::Error::from))
}

/// [`write_owner_only`] for bytes already built.
pub(crate) fn write_bytes_owner_only(path: &std::path::Path, bytes: &[u8], replace: bool) -> Result<u64, String> {
    write_file_owner_only(path, replace, |w| std::io::Write::write_all(w, bytes))
}

/// A temp name beside `path` no other call in any process uses: pid and a per-process counter.
/// Open it with `create_new` and never delete one first, so concurrent writers to one `path`
/// can't touch each other's half-written file.
pub(crate) fn temp_beside(path: &std::path::Path) -> Result<std::path::PathBuf, String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut name = path.file_name().ok_or_else(|| format!("{}: name the file to write", path.display()))?.to_os_string();
    name.push(format!(".{}.{}.tmp", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    Ok(path.with_file_name(name))
}

/// Puts the finished `tmp` at `path`: renamed over what is there, or with `replace: false` linked
/// there (which fails if anything is, atomically) and `tmp` removed.
pub(crate) fn publish(tmp: &std::path::Path, path: &std::path::Path, replace: bool) -> std::io::Result<()> {
    if replace {
        return std::fs::rename(tmp, path);
    }
    std::fs::hard_link(tmp, path)?;
    let _ = std::fs::remove_file(tmp);
    Ok(())
}

/// Refuses an existing `path` for a write that must not replace it.
pub(crate) fn refuse_existing(path: &std::path::Path, replace: bool) -> Result<(), String> {
    if !replace && path.symlink_metadata().is_ok() {
        return Err(format!("{} already exists: pick another name, or pass `replace: true`", path.display()));
    }
    Ok(())
}

/// Writes `path` (readable by its owner only) through `fill`, beside it first and renamed over it
/// when whole: an error leaves nothing at `path`. Its size.
pub(crate) fn write_file_owner_only(
    path: &std::path::Path,
    replace: bool,
    fill: impl FnOnce(&mut std::io::BufWriter<std::fs::File>) -> std::io::Result<()>,
) -> Result<u64, String> {
    use sim_core::hostfs::OpenOptionsExt as _;
    use std::io::Write as _;
    if path.is_dir() {
        return Err(format!("{} is a directory: name the file to write", path.display()));
    }
    refuse_existing(path, replace)?;
    let tmp = temp_beside(path)?;
    let done = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|f| {
            let mut w = std::io::BufWriter::new(f);
            fill(&mut w)?;
            w.flush()?;
            let f = w.into_inner().map_err(std::io::IntoInnerError::into_error)?;
            f.sync_all()?;
            f.metadata().map(|m| m.len())
        })
        .and_then(|len| publish(&tmp, path, replace).map(|()| len));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done.map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists if !replace => {
            format!("{} already exists: pick another name, or pass `replace: true`", path.display())
        }
        _ => format!("writing {}: {e}", path.display()),
    })
}

/// Stops inspecting on `key`'s proxy (its decrypted connections close, its bodies and its mock
/// rules go); whether it was.
pub(crate) fn stop(key: &str) -> bool {
    with_proxies(|m| {
        let Some(px) = m.get(key) else { return false };
        let was = px.inspecting();
        let _ = px.set_mocks(None);
        let _ = px.set_breakpoints(sim_netshape::breakpoint::Breakpoints::default());
        #[cfg(feature = "inspect")]
        px.set_inspector(None);
        was
    })
}

/// Where the CA and the records live: simee's state directory's `inspect/` (a test's own
/// directory under test).
pub(crate) fn dir() -> Result<PathBuf, String> {
    #[cfg(test)]
    if let Some(d) = tests::ca_dir() {
        return Ok(d);
    }
    crate::state_dir()
        .map(|d| d.join("inspect"))
        .ok_or_else(|| "no state directory for the simee CA: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR".into())
}

/// What a device was made to trust and point at while inspecting, so any simee process can undo
/// it: written before each change, removed once off has undone all of it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Record {
    /// `ios` or `android`.
    pub platform: String,
    /// The device's UDID (iOS) or AVD name (Android).
    pub device: String,
    /// The process that turned inspection on (its proxy lives and dies with it).
    pub pid: u32,
    /// The process's start time as `ps` prints it, so a reused pid isn't taken for it; empty
    /// when it couldn't be read (the pid alone is trusted then).
    #[serde(default)]
    pub pid_start: String,
    /// Unix milliseconds when it did.
    pub since_ms: u64,
    /// SHA-256 (hex) of each CA certificate the device was given and not yet shown to be removed:
    /// more than one when the CA was renewed (or replaced) in between.
    #[serde(default)]
    pub ca_sha256: Vec<String>,
    /// Android: each system-store file inspection wrote (a CA already there, `cert_install`'s,
    /// isn't listed: off leaves it).
    #[serde(default)]
    pub android_names: Vec<String>,
    /// Android: the guest's boot id when `android_names` were written. The system store's tmpfs
    /// and APEX binds don't survive a reboot, so under another boot (or none recorded) those
    /// names are stale and off never unmounts on their say-so; the user store's names stay.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub android_boot: String,
    /// Android: each user-store file inspection wrote (#873), as `android_names`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub android_user_names: Vec<String>,
    /// Android: the certificate was left in the guest's Download folder for a manual install
    /// (`trust: "manual"` on an image without root), so off removes that file and says the CA
    /// the person installed stays theirs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub android_manual: bool,
    /// Android: the CA was declared through emu's system image (#713), so off withdraws the
    /// declaration (the guest drops it at its next boot).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub android_image: bool,
    /// The host port of the proxy it pointed the device at.
    #[serde(default)]
    pub proxy_port: Option<u16>,
    /// iOS: inspection (not shaping) set the device's proxy, so off clears it.
    #[serde(default)]
    pub device_proxy: bool,
    /// Android: the guest's global HTTP proxy as set (`10.0.2.2:<port>`).
    #[serde(default)]
    pub guest_proxy: Option<String>,
    /// Why the device doesn't trust the CA yet and how to make it (the manual path), while
    /// inspection is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_note: Option<String>,
}

impl Record {
    /// A record of this process for `device` on `platform`, keeping what an older one says
    /// the device still trusts.
    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    pub(crate) fn begin(key: &str, platform: &str, device: &str) -> Record {
        let old = read_record(key).unwrap_or_default();
        Record {
            platform: platform.to_owned(),
            device: device.to_owned(),
            pid: std::process::id(),
            pid_start: process_start(std::process::id()).unwrap_or_default(),
            since_ms: sim_netshape::capture::now_ms(),
            ca_sha256: old.ca_sha256,
            android_names: old.android_names,
            android_boot: old.android_boot,
            android_user_names: old.android_user_names,
            android_manual: old.android_manual,
            android_image: old.android_image,
            device_proxy: old.device_proxy,
            ..Record::default()
        }
    }

    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    pub(crate) fn add_sha(&mut self, sha: &str) {
        if !self.ca_sha256.iter().any(|s| s.eq_ignore_ascii_case(sha)) {
            self.ca_sha256.push(sha.to_ascii_lowercase());
        }
    }

    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    pub(crate) fn add_android_name(&mut self, name: &str) {
        if !self.android_names.iter().any(|n| n == name) {
            self.android_names.push(name.to_owned());
        }
    }

    #[cfg_attr(not(feature = "inspect"), allow(dead_code))]
    pub(crate) fn add_android_user_name(&mut self, name: &str) {
        if !self.android_user_names.iter().any(|n| n == name) {
            self.android_user_names.push(name.to_owned());
        }
    }
}

/// Hands the Android file `name` in `store` over to `cert_install` (which found the CA there
/// already): inspection's record stops listing it, so inspection off leaves it.
pub(crate) fn disown_android(key: &str, store: sim_core::cert::Store, name: &str) {
    let Some(mut r) = read_record(key) else { return };
    let names = match store {
        sim_core::cert::Store::System => &mut r.android_names,
        sim_core::cert::Store::User => &mut r.android_user_names,
    };
    let before = names.len();
    names.retain(|n| n != name);
    if names.len() != before {
        let _ = write_record(key, &r);
    }
}

/// A record's file: the device key with anything but `[A-Za-z0-9._-]` as `_`.
fn record_path(key: &str) -> Result<PathBuf, String> {
    let name: String = key.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect();
    Ok(dir()?.join("devices").join(format!("{name}.json")))
}

/// The record for `key`, if there is one (a file that doesn't parse counts as none).
pub(crate) fn read_record(key: &str) -> Option<Record> {
    let text = std::fs::read_to_string(record_path(key).ok()?).ok()?;
    serde_json::from_str(&text).ok()
}

/// Writes `key`'s record (to a temporary file of this process, then renamed into place).
pub(crate) fn write_record(key: &str, r: &Record) -> Result<(), String> {
    let path = record_path(key)?;
    let parent = path.parent().ok_or("no record directory")?;
    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let text = serde_json::to_string_pretty(r).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &path)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("recording inspection in {}: {e}", path.display())
    })
}

/// Removes `key`'s record: off undid all of it.
pub(crate) fn remove_record(key: &str) {
    if let Ok(p) = record_path(key) {
        let _ = std::fs::remove_file(p);
    }
}

/// Puts `key`'s record back as it was before a turn-on that failed: `prior`, or none.
#[cfg_attr(not(feature = "inspect"), allow(dead_code))]
pub(crate) fn restore_record(key: &str, prior: Option<&Record>) {
    match prior {
        Some(r) => {
            let _ = write_record(key, r);
        }
        None => remove_record(key),
    }
}

pub(crate) use sim_api_core::process::alive;

/// When process `pid` started, as `ps -o lstart=` prints it (the C locale, so it reads the same
/// from any process); `None` when `ps` can't say.
fn process_start(pid: u32) -> Option<String> {
    #[cfg(unix)]
    {
        let out = std::process::Command::new("ps")
            .args(["-o", "lstart=", "-p", &pid.to_string()])
            .env("LC_ALL", "C")
            .env("TZ", "UTC0")
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        let s = String::from_utf8_lossy(&out.stdout).split_whitespace().collect::<Vec<_>>().join(" ");
        (out.status.success() && !s.is_empty()).then_some(s)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        None
    }
}

/// Whether the process a record names is still running: its pid exists and, when the record has
/// its start time, started then (a reused pid is another process).
pub(crate) fn record_alive(r: &Record) -> bool {
    alive(r.pid) && (r.pid_start.is_empty() || process_start(r.pid).is_none_or(|now| same_start(&r.pid_start, &now)))
}

/// How far apart two readings of one process's start may be: a clock step (or NTP slew) between
/// them moves what `ps` derives from the boot time. A reused pid starts after its predecessor
/// is gone, far outside this.
const START_TOLERANCE_SECS: u64 = 10;

/// Whether two `ps -o lstart=` readings are one process's: equal, or (when both parse) within
/// [`START_TOLERANCE_SECS`].
fn same_start(recorded: &str, now: &str) -> bool {
    recorded == now
        || match (lstart_secs(recorded), lstart_secs(now)) {
            (Some(a), Some(b)) => a.abs_diff(b) <= START_TOLERANCE_SECS,
            _ => false,
        }
}

/// Seconds since the Unix epoch of an `lstart` reading (`Thu Jan  1 00:10:00 1970`, UTC: `ps` is
/// asked in `TZ=UTC0`); `None` when it isn't one.
fn lstart_secs(s: &str) -> Option<i64> {
    let mut it = s.split_whitespace();
    let (_weekday, month, day, time, year) = (it.next()?, it.next()?, it.next()?, it.next()?, it.next()?);
    if it.next().is_some() {
        return None;
    }
    let month =
        1 + ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"].iter().position(|m| *m == month)?;
    let (day, year): (i64, i64) = (day.parse().ok()?, year.parse().ok()?);
    let mut hms = time.split(':').map(|p| p.parse::<i64>().ok());
    let (h, m, sec) = (hms.next()??, hms.next()??, hms.next()??);
    if hms.next().is_some() || !(1..=31).contains(&day) || h > 23 || m > 59 || sec > 60 {
        return None;
    }
    // Days from 1970-01-01 to the civil date (Howard Hinnant's algorithm).
    let (y, mo) = if month <= 2 { (year - 1, month as i64 + 9) } else { (year, month as i64 - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * mo + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + m * 60 + sec)
}

/// The SHA-256s of the simee CAs a device may still trust: the record's, the CA this process
/// loaded, and the one on disk. None is made here.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn known_shas(rec: Option<&Record>) -> Vec<String> {
    #[cfg_attr(not(feature = "inspect"), allow(unused_mut))]
    let mut v: Vec<String> = rec.map(|r| r.ca_sha256.clone()).unwrap_or_default();
    #[cfg(feature = "inspect")]
    for sha in on::existing_shas() {
        if !v.iter().any(|s| s.eq_ignore_ascii_case(&sha)) {
            v.push(sha);
        }
    }
    v
}

#[cfg(all(feature = "inspect", target_os = "macos"))]
pub(crate) use on::stage_cert;
#[cfg(feature = "inspect")]
pub(crate) use on::{ca, ca_info, start};

#[cfg(feature = "inspect")]
mod on {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, PoisonError};

    use serde_json::{Value, json};
    use sim_netshape::inspect::{CA_CERT, Ca, Inspector, pem_sha256};

    /// The CA loaded, and the directory it came from.
    static CA: Mutex<Option<(PathBuf, Arc<Ca>)>> = Mutex::new(None);

    /// The host's simee CA, made on first use, and made again when it nears its expiry.
    pub(crate) fn ca() -> Result<Arc<Ca>, String> {
        let dir = super::dir()?;
        let mut guard = CA.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((d, ca)) = guard.as_ref()
            && *d == dir
            && !ca.needs_renewal()
        {
            return Ok(ca.clone());
        }
        let ca = Arc::new(Ca::load_or_create(&dir)?);
        *guard = Some((dir, ca.clone()));
        Ok(ca)
    }

    /// The SHA-256s of the CA this process holds and the one on disk, without making one.
    pub(crate) fn existing_shas() -> Vec<String> {
        let mut v: Vec<String> = CA.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|(_, c)| c.sha256()).into_iter().collect();
        if let Some(sha) = disk_pem().as_deref().and_then(pem_sha256)
            && !v.contains(&sha)
        {
            v.push(sha);
        }
        v
    }

    fn disk_pem() -> Option<String> {
        std::fs::read_to_string(super::dir().ok()?.join(CA_CERT)).ok()
    }

    /// Writes the certificate `pem` (the CA this process signs with) to a file of its own for a
    /// device to be given, and reads its SHA-256 back from that file: what is installed and what
    /// is recorded (and later removed) are the same certificate.
    #[cfg(target_os = "macos")]
    pub(crate) fn stage_cert(key: &str, pem: &str) -> Result<(PathBuf, String), String> {
        let devices = super::dir()?.join("devices");
        std::fs::create_dir_all(&devices).map_err(|e| format!("{}: {e}", devices.display()))?;
        let name: String = key.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect();
        let file = devices.join(format!("{name}.{}.pem", std::process::id()));
        std::fs::write(&file, pem).map_err(|e| format!("{}: {e}", file.display()))?;
        let written = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let sha = pem_sha256(&written).ok_or_else(|| format!("{} isn't a certificate", file.display()))?;
        Ok((file, sha))
    }

    /// What a result says of the CA: never its key.
    pub(crate) fn ca_info(ca: &Ca) -> Value {
        // `label` and `subject` (the whole distinguished name) as `inspect_ca` and `certs` say them.
        let subject = sim_core::cert::Cert::parse(ca.pem().as_bytes()).map_or_else(|_| format!("CN={}", ca.subject()), |c| c.subject);
        json!({
            "label": ca.subject(), "subject": subject, "sha256": ca.sha256(), "not_after": ca.not_after(), "certificate": ca.cert_path()
        })
    }

    /// Starts inspecting on `key`'s proxy (which must be running) with `ca`, keeping `limit`
    /// bytes of each body.
    pub(crate) fn start(key: &str, ca: Arc<Ca>, limit: usize) -> Result<(), String> {
        super::with_proxies(|m| {
            let px = m.get(key).ok_or("no shaping proxy for this device")?;
            px.set_inspector(Some(Arc::new(Inspector::new(ca, limit).failing_untrusted(key.starts_with("android:")))));
            Ok(())
        })
    }
}

/// What a device's network state says of inspection: `inspecting` and `pinned`, plus
/// `inspected_by` (a pid) when another live simee process is inspecting it, and `stale` (what
/// its record says) when a simee that exited left it trusting the CA or pointed at its proxy.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn state_json(key: &str) -> Value {
    let (inspecting, pinned) = state(key);
    let mut v = json!({"inspecting": inspecting, "pinned": pinned});
    if inspecting && let Some(note) = read_record(key).and_then(|r| r.trust_note) {
        v["trust_note"] = note.into();
    }
    if !inspecting && let Some(r) = read_record(key) {
        if r.pid != std::process::id() && record_alive(&r) {
            v["inspected_by"] = r.pid.into();
        } else {
            v["stale"] = stale_json(&r);
        }
    }
    v
}

/// A leftover record as `network_state`'s `stale`.
pub(crate) fn stale_json(r: &Record) -> Value {
    json!({
        "pid": r.pid, "since_ms": r.since_ms, "ca_sha256": r.ca_sha256, "proxy_port": r.proxy_port,
        "note": "a simee process that has exited left this device inspected: call network_inspect {on: false} (or network_clear) to remove its CA and proxy setting",
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

    /// The CA directory tests use: one per test process, inside the tests' private state directory (removed with it).
    pub(crate) fn ca_dir() -> Option<PathBuf> {
        let mut d = DIR.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(d.get_or_insert_with(|| crate::isolate_for_tests().join("inspect-ca")).clone())
    }

    #[test]
    fn body_limits_and_listings() {
        use serde_json::json;
        assert_eq!(super::body_limit(&json!({})), Ok(1 << 20));
        assert_eq!(super::body_limit(&json!({"body_limit": 4096})), Ok(4096));
        assert!(super::body_limit(&json!({"body_limit": 10})).is_err());
        assert!(super::body_limit(&json!({"body_limit": "big"})).is_err());
        assert_eq!(super::flows("none-such", &json!({}), "no proxy"), Err("no proxy".into()));
        assert!(super::flows("none-such", &json!({"bodies": true}), "no proxy").expect_err("bodies").contains("reveal: true"));
        assert_eq!(super::state("none-such"), (false, Vec::new()));
        assert!(!super::stop("none-such"));
        super::set_owned("k", true);
        assert!(super::owned("k"));
        super::set_owned("k", false);
        assert!(!super::owned("k"));
        assert!(super::reveals_secrets("network_flows", &json!({"reveal": true})));
        assert!(!super::reveals_secrets("network_flows", &json!({"reveal": false, "seq": 3})));
        assert!(!super::reveals_secrets("network_state", &json!({"reveal": true})));
        assert!(super::reveals_secrets("network_har", &json!({"bodies": true})));
        assert!(super::reveals_secrets("network_har", &json!({"reveal": true})));
        assert!(!super::reveals_secrets("network_har", &json!({"path": "/tmp/x.har", "bodies": false})));
    }

    /// `network_mock` checks rules, writes them where the proxy follows them, and `network_mocks`
    /// lists them; a file the caller keeps works the same, and `[]` clears.
    #[test]
    fn mock_rules_are_set_listed_and_cleared() {
        use serde_json::json;
        let dir = sim_core::scratch::Scratch::new("sa-inspect-mock");
        std::fs::create_dir_all(&dir).expect("dir");
        let px = sim_netshape::proxy::Proxy::start(dir.join("p.conf")).expect("proxy");
        super::with_proxies(|m| m.insert("mock-dev".into(), px));
        let err = |p: serde_json::Value| super::mock("mock-dev", &p, "no proxy").expect_err("refused");
        assert!(err(json!({})).contains("`rules`"));
        assert!(err(json!({"rules": [], "file": "/x"})).contains("not both"));
        assert!(err(json!({"file": "rel.json"})).contains("absolute"));
        assert!(err(json!({"rules": [{"id": "a"}]})).contains("say what it does"));
        assert!(err(json!({"rules": [{"id": "a", "respond": {"body_file": "b.json"}}]})).contains("absolute"));
        assert!(err(json!({"rules": "nope"})).contains("list of mock rules"));
        assert_eq!(super::mock("none-such", &json!({"rules": []}), "no proxy"), Err("no proxy".into()));
        let rules = json!([{"id": "a", "match": {"path": "/x"}, "respond": {"status": 503}}]);
        let out = super::mock("mock-dev", &json!({"rules": rules}), "no proxy").expect("set");
        assert_eq!((out["rules"].as_u64(), out["inspecting"].as_bool()), (Some(1), Some(false)));
        assert!(out["note"].as_str().is_some_and(|n| n.contains("network_inspect")));
        let file = std::path::PathBuf::from(out["file"].as_str().expect("file"));
        assert!(file.ends_with("mocks/mock-dev.json") && file.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |f: &std::path::Path| std::fs::metadata(f).expect("file").permissions().mode() & 0o777;
            assert_eq!(mode(&file), 0o600, "answers can carry credentials");
            // A file already there with a wider mode is replaced, not written through.
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("chmod");
            super::mock("mock-dev", &json!({"rules": rules}), "no proxy").expect("again");
            assert_eq!(mode(&file), 0o600);
        }
        let listed = super::mocks("mock-dev", "no proxy").expect("list");
        assert_eq!(listed["rules"], rules);
        assert!(listed["error"].is_null());
        // A file the caller keeps.
        let own = dir.join("mine.json");
        std::fs::write(&own, json!([{"id": "b", "delay_ms": 5}]).to_string()).expect("write");
        let out = super::mock("mock-dev", &json!({"file": own}), "no proxy").expect("file");
        assert_eq!(out["rules"], 1);
        assert_eq!(super::mocks("mock-dev", "no proxy").expect("list")["rules"][0]["id"], "b");
        let out = super::mock("mock-dev", &json!({"rules": []}), "no proxy").expect("clear");
        assert_eq!((out["rules"].as_u64(), out["file"].is_null()), (Some(0), true));
        assert_eq!(super::mocks("mock-dev", "no proxy").expect("list")["rules"], json!([]));
        // `expect` is a compare-and-set: a list built from rules the proxy no longer follows is
        // refused and writes nothing, one built from the current rules goes through.
        let seen = super::mocks("mock-dev", "no proxy").expect("list")["rules"].clone();
        let a = json!({"id": "a", "respond": {"status": 500}});
        super::mock("mock-dev", &json!({"rules": [a], "expect": seen}), "no proxy").expect("fresh listing");
        let stale = super::mock("mock-dev", &json!({"rules": [], "expect": seen}), "no proxy").expect_err("stale listing");
        assert!(stale.contains("changed since"), "{stale}");
        assert_eq!(super::mocks("mock-dev", "no proxy").expect("list")["rules"], json!([a]), "a refused set leaves the rules");
        assert!(err(json!({"expect": []})).contains("goes with `rules`"));
        super::mock("mock-dev", &json!({"rules": [], "expect": [a]}), "no proxy").expect("clear against what is there");
        // `/dev/zero` as the rules file is refused, not read without end.
        #[cfg(unix)]
        {
            let err = err(json!({"file": "/dev/zero"}));
            assert!(err.contains("not a regular file"), "{err}");
        }
        super::with_proxies(|m| m.remove("mock-dev"));
    }

    /// `network_breakpoints` checks and sets rules, `network_paused` lists them with what is held,
    /// and `network_release` refuses what it can't name or a malformed edit before it touches a hold.
    #[test]
    fn breakpoints_are_set_listed_released_and_cleared() {
        use serde_json::json;
        let dir = sim_core::scratch::Scratch::new("sa-inspect-bp");
        std::fs::create_dir_all(&dir).expect("dir");
        let px = sim_netshape::proxy::Proxy::start(dir.join("p.conf")).expect("proxy");
        super::with_proxies(|m| m.insert("bp-dev".into(), px));
        let err = |p: serde_json::Value| super::breakpoints("bp-dev", &p, "no proxy").expect_err("refused");
        assert!(err(json!({})).contains("`rules`"));
        assert!(err(json!({"rules": "nope"})).contains("list of breakpoints"));
        assert!(err(json!({"rules": [{"id": "a", "timeout_ms": 0}]})).contains("a hold always ends"));
        assert!(err(json!({"rules": [{"id": "a", "timeout_ms": 999_999}]})).contains("timeout_ms"));
        assert!(err(json!({"rules": [{"id": "a"}, {"id": "a"}]})).contains("unique"));
        assert_eq!(super::breakpoints("none-such", &json!({"rules": []}), "no proxy"), Err("no proxy".into()));
        let rules = json!([{"id": "pay", "match": {"path": "/pay"}, "on": "response", "timeout_ms": 5000}]);
        let out = super::breakpoints("bp-dev", &json!({"rules": rules}), "no proxy").expect("set");
        assert_eq!((out["rules"].as_u64(), out["inspecting"].as_bool()), (Some(1), Some(false)));
        assert!(out["note"].as_str().is_some_and(|n| n.contains("network_inspect")));
        let listed = super::paused("bp-dev", "no proxy").expect("list");
        assert_eq!(listed["paused"], json!([]));
        assert_eq!((listed["breakpoints"][0]["id"].clone(), listed["breakpoints"][0]["timeout_ms"].clone()), (json!("pay"), json!(5000)));
        let release = |p: serde_json::Value| super::release("bp-dev", &p, "no proxy").expect_err("refused");
        assert!(release(json!({})).contains("id"));
        assert!(release(json!({"id": "p1"})).contains("nothing is held as `p1`"));
        assert!(release(json!({"id": "p1", "edit": {"nope": 1}})).contains("edit must be"));
        let out = super::breakpoints("bp-dev", &json!({"rules": []}), "no proxy").expect("clear");
        assert_eq!(out["rules"], 0);
        assert_eq!(super::paused("bp-dev", "no proxy").expect("list")["breakpoints"], json!([]));
        super::with_proxies(|m| m.remove("bp-dev"));
    }

    /// A listing redacts credential headers and leaves bodies out; `reveal: true` returns them.
    #[test]
    fn listings_redact_secrets_unless_revealed() {
        use serde_json::json;
        use sim_netshape::capture::Body;
        use sim_netshape::proxy::{Flow, Proxy};
        let dir = sim_core::scratch::Scratch::new("sa-inspect-redact");
        std::fs::create_dir_all(&dir).expect("dir");
        let px = Proxy::start(dir.join("p.conf")).expect("proxy");
        let mut f = Flow::connection("GET", "api.test", 443);
        f.request_headers = vec![("Authorization".into(), "Bearer s3cret".into()), ("Accept".into(), "*/*".into())];
        f.response_headers = vec![("Set-Cookie".into(), "sid=abc".into())];
        f.response_body = Some(Body { size: 9, encoding: "utf8".into(), data: r#"{"t":"x"}"#.into(), ..Body::default() });
        px.record_flow(f);
        super::with_proxies(|m| m.insert("redact".into(), px));
        let listed = super::flows("redact", &json!({}), "none").expect("list");
        let text = listed.to_string();
        assert!(!text.contains("s3cret") && !text.contains("sid=abc") && !text.contains(r#"\"t\""#), "{text}");
        assert_eq!(listed[0]["request_headers"][0], json!(["Authorization", "[redacted]"]));
        assert_eq!(listed[0]["request_headers"][1], json!(["Accept", "*/*"]));
        let one = super::flows("redact", &json!({"seq": 1}), "none").expect("one");
        assert!(one[0].get("response_body").is_none() && !one.to_string().contains("s3cret"), "{one}");
        let revealed = super::flows("redact", &json!({"seq": 1, "reveal": true}), "none").expect("reveal");
        assert_eq!(revealed[0]["request_headers"][0], json!(["Authorization", "Bearer s3cret"]));
        assert_eq!(revealed[0]["response_body"]["data"], json!(r#"{"t":"x"}"#));
        let all = super::flows("redact", &json!({"bodies": true, "reveal": true}), "none").expect("bodies");
        assert!(all[0].get("response_body").is_some());
        super::with_proxies(|m| m.remove("redact"));
    }

    /// `page: true` says where the log starts and how many flows fell out of it past the cursor,
    /// names a dropped seq, and `host`/`process` keep only the app's flows.
    #[test]
    fn a_page_reports_drops_and_filters_keep_the_apps_flows() {
        use serde_json::json;
        use sim_netshape::proxy::{Flow, MAX_FLOWS, Proxy};
        let dir = sim_core::scratch::Scratch::new("sa-inspect-page");
        std::fs::create_dir_all(&dir).expect("dir");
        let px = Proxy::start(dir.join("p.conf")).expect("proxy");
        for i in 0..MAX_FLOWS + 20 {
            let mut f = Flow::connection("GET", if i % 10 == 0 { "app.example.com" } else { "daemon.test" }, 443);
            f.process = Some(if i % 10 == 0 { "MobileSafari" } else { "nsurlsessiond" }.into());
            px.record_flow(f);
        }
        super::with_proxies(|m| m.insert("page".into(), px));
        let list = |p: serde_json::Value| super::flows("page", &p, "none").expect("flows");
        // The default answer stays a list.
        assert_eq!(list(json!({})).as_array().map(Vec::len), Some(MAX_FLOWS));
        let page = list(json!({"page": true, "since": 5}));
        assert_eq!((page["first_seq"].as_u64(), page["next_seq"].as_u64(), page["dropped"].as_u64()), (Some(21), Some(521), Some(15)));
        assert_eq!(page["flows"].as_array().map(Vec::len), Some(MAX_FLOWS));
        assert_eq!(list(json!({"page": true, "since": 100}))["dropped"], 0);
        // MCP clients check `structuredContent` against the declared schema: both answers must fit.
        let declared = crate::outputs::output_schema("network_flows").expect("schema");
        let alts = declared["anyOf"].as_array().expect("a list or a page");
        let fits = |v: &serde_json::Value| match v {
            serde_json::Value::Array(_) => alts.iter().any(|a| a["type"] == "array"),
            serde_json::Value::Object(o) => alts.iter().any(|a| {
                let props = a["properties"].as_object();
                let required = a["required"].as_array().into_iter().flatten().filter_map(|k| k.as_str());
                props.is_some_and(|p| o.keys().all(|k| p.contains_key(k))) && required.into_iter().all(|k| o.contains_key(k))
            }),
            _ => false,
        };
        for answer in [list(json!({})), page.clone(), list(json!({"page": true, "seq": 3}))] {
            assert!(fits(&answer), "{answer} does not fit {declared}");
        }
        let dropped = list(json!({"page": true, "seq": 3}));
        assert_eq!((dropped["seq_status"].as_str(), dropped["flows"].as_array().map(Vec::len)), (Some("dropped"), Some(0)));
        assert!(dropped["note"].as_str().is_some_and(|n| n.contains("dropped")), "{dropped}");
        assert_eq!(list(json!({"page": true, "seq": 9999}))["seq_status"], "not_yet");
        assert!(list(json!({"page": true, "seq": 30})).get("seq_status").is_none());
        // Filters.
        let mine = list(json!({"host": "example.com"}));
        assert!(mine.as_array().is_some_and(|a| !a.is_empty() && a.iter().all(|f| f["host"] == "app.example.com")), "{mine}");
        let safari = list(json!({"process": "safari", "page": true}));
        assert_eq!(safari["flows"].as_array().map(Vec::len), Some(50));
        assert_eq!(safari["dropped"], 20, "filters don't hide that flows fell out of the log");
        assert!(super::flows("page", &json!({"host": ""}), "none").is_err());
        super::with_proxies(|m| m.remove("page"));
    }

    /// A WebSocket's flow is listed while it is open, with the frames so far and the cursor for
    /// the next read: `frames_after` returns only the frames numbered from it.
    #[test]
    fn an_open_websocket_lists_its_frames_and_a_cursor_reads_only_the_new_ones() {
        use serde_json::json;
        use sim_netshape::proxy::{Flow, Proxy};
        use sim_netshape::ws::WsFrame;
        let dir = sim_core::scratch::Scratch::new("sa-inspect-ws");
        std::fs::create_dir_all(&dir).expect("dir");
        let px = Proxy::start(dir.join("p.conf")).expect("proxy");
        let mut f = Flow::connection("GET", "chat.test", 443);
        f.status = Some(101);
        f.ws_open = true;
        f.ws_dropped = 4;
        f.ws_frames =
            (0..3).map(|n| WsFrame { at_ms: n, dir: "down".into(), opcode: "text".into(), size: 1, ..WsFrame::default() }).collect();
        px.record_flow(f);
        super::with_proxies(|m| m.insert("ws-open".into(), px));
        let first = super::flows("ws-open", &json!({}), "none").expect("list");
        assert_eq!(
            (first[0]["ws_open"].clone(), first[0]["ws_frames"].as_array().map(Vec::len), first[0]["ws_next"].clone()),
            (json!(true), Some(3), json!(7))
        );
        let next = super::flows("ws-open", &json!({"seq": 1, "frames_after": 6}), "none").expect("next");
        let at: Vec<_> = next[0]["ws_frames"].as_array().expect("frames").iter().map(|f| f["at_ms"].clone()).collect();
        assert_eq!((at, next[0]["ws_next"].clone(), next[0]["ws_dropped"].clone()), (vec![json!(2)], json!(7), json!(4)));
        let none = super::flows("ws-open", &json!({"seq": 1, "frames_after": 7}), "none").expect("none");
        assert!(none[0].get("ws_frames").is_none() && none[0]["ws_next"] == json!(7), "{none}");
        super::with_proxies(|m| m.remove("ws-open"));
    }

    /// `network_har` writes a HAR 1.2 file only its owner can read: requests without bodies or
    /// credentials by default, with them when asked, and says what the log had dropped.
    #[test]
    fn har_exports_are_private_and_hold_secrets_only_when_asked() {
        use serde_json::{Value, json};
        use sim_netshape::capture::Body;
        use sim_netshape::proxy::{Flow, MAX_FLOWS, Proxy};
        let dir = sim_core::scratch::Scratch::new("sa-inspect-har");
        std::fs::create_dir_all(&dir).expect("dir");
        let px = Proxy::start(dir.join("p.conf")).expect("proxy");
        // One tunnel, then more requests than the log keeps: the oldest go.
        px.record_flow(Flow::connection("CONNECT", "pinned.test", 443));
        for i in 0..MAX_FLOWS + 2 {
            let mut f = Flow::connection("GET", "api.test", 443);
            f.url = Some(format!("https://api.test/item/{i}?token=t0k"));
            f.status = Some(200);
            f.request_headers = vec![("Authorization".into(), "Bearer s3cret".into())];
            f.response_body = Some(Body { size: 4, encoding: "utf8".into(), data: "body".into(), ..Body::default() });
            px.record_flow(f);
        }
        super::with_proxies(|m| m.insert("har".into(), px));
        let path = dir.join("out.har");
        // A file already there, readable by anyone: replaced by one only its owner can read.
        std::fs::write(&path, "old").expect("old");
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o644)).expect("chmod");
        let p = json!({"path": path.to_str()});
        let out = super::har("har", "dev", &p, "no proxy").expect("har");
        assert_eq!((out["entries"].as_u64(), out["flows_dropped"].as_u64()), (Some(MAX_FLOWS as u64), Some(3)));
        assert!(out["note"].as_str().is_some_and(|n| n.contains("3 older flows had already left the log")), "{out}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&path).expect("file").permissions().mode() & 0o777, 0o600);
        }
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(!text.contains("s3cret") && !text.contains("t0k") && !text.contains("\"text\": \"body\""), "no secrets by default");
        let har: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(har["log"]["version"], "1.2");
        assert_eq!(har["log"]["entries"][0]["request"]["url"], "https://api.test/item/2?token=[redacted]");
        assert_eq!(har["log"]["_simee"]["flows_dropped"], 3);
        // Asked for: bodies and credentials as sent.
        let out = super::har("har", "dev", &json!({"path": path.to_str(), "bodies": true, "reveal": true}), "x").expect("har");
        assert_eq!((out["bodies"].as_bool(), out["reveal"].as_bool()), (Some(true), Some(true)));
        let har: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(har["log"]["entries"][0]["response"]["content"]["text"], "body");
        assert_eq!(har["log"]["entries"][0]["request"]["headers"][0]["value"], "Bearer s3cret");
        // A copy for checking the file against a HAR validator by hand (docs/api.md "HAR export").
        if let Some(sample) = std::env::var_os("SIMEE_HAR_SAMPLE") {
            std::fs::copy(&path, sample).expect("sample");
        }
        // No proxy, no path, a directory: errors, and no file left behind.
        assert_eq!(super::har("none-such", "dev", &p, "no proxy"), Err("no proxy".into()));
        assert!(super::har("har", "dev", &json!({}), "x").is_err());
        // A relative path would land in the server's working directory; bodies need reveal, as network_flows' do.
        let rel = super::har("har", "dev", &json!({"path": "x.har"}), "x").expect_err("relative");
        assert!(rel.contains("absolute"), "{rel}");
        assert!(!std::path::Path::new("x.har").exists());
        let bodies = super::har("har", "dev", &json!({"path": path.to_str(), "bodies": true}), "x").expect_err("bodies");
        assert!(bodies.contains("reveal: true"), "{bodies}");
        assert!(super::har("har", "dev", &json!({"path": dir.to_str()}), "x").expect_err("dir").contains("directory"));
        let names: Vec<String> =
            std::fs::read_dir(&dir).expect("dir").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(names.iter().all(|n| !n.ends_with(".tmp")), "{names:?}");
        super::with_proxies(|m| m.remove("har"));
    }

    /// `network_replay` sends a logged request again through the device's proxy and answers with
    /// what came back; credentials in the answer are redacted unless revealed, and what can't be
    /// replayed says why.
    #[test]
    fn replays_go_through_the_proxy_and_answer() {
        use std::io::{Read as _, Write as _};

        use serde_json::json;
        use sim_netshape::capture::Body;
        use sim_netshape::proxy::{Flow, Proxy};
        let origin = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = origin.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            for mut c in origin.incoming().flatten() {
                let mut got = Vec::new();
                let mut b = [0u8; 4096];
                while !got.ends_with(b"ping") {
                    match c.read(&mut b) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => got.extend_from_slice(&b[..n]),
                    }
                }
                let auth = String::from_utf8_lossy(&got).contains("Authorization: Bearer s3cret");
                let body = format!("pong auth={auth}");
                let reply = format!("HTTP/1.1 200 OK\r\nSet-Cookie: sid=x\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                let _ = c.write_all(reply.as_bytes());
            }
        });
        let dir = sim_core::scratch::Scratch::new("sa-inspect-replay");
        std::fs::create_dir_all(&dir).expect("dir");
        let px = Proxy::start(dir.join("p.conf")).expect("proxy");
        let mut f = Flow::connection("POST", "127.0.0.1", port);
        f.url = Some(format!("http://127.0.0.1:{port}/p?token=t0k"));
        f.request_headers = vec![("Authorization".into(), "Bearer s3cret".into())];
        f.request_body_size = Some(4);
        f.request_body = Some(Body { size: 4, encoding: "utf8".into(), data: "ping".into(), ..Body::default() });
        px.record_flow(f);
        px.record_flow(Flow::connection("CONNECT", "tunnel.test", 443));
        super::with_proxies(|m| m.insert("replay".into(), px));
        let out = super::replay("replay", &json!({"flow": 1}), "none").expect("replay");
        assert_eq!((out["status"].as_u64(), out["status_text"].as_str(), out["outcome"].as_str()), (Some(200), Some("OK"), Some("ok")));
        assert!(out["response_body"].is_null(), "no body without reveal: {out}");
        assert_eq!(out["response_body_size"], 14);
        assert_eq!(out["response_headers"][0], json!(["Set-Cookie", "[redacted]"]));
        assert_eq!(out["url"], format!("http://127.0.0.1:{port}/p?token=[redacted]"));
        assert!(out["error"].is_null() && out["millis"].is_u64());
        let shown = super::replay("replay", &json!({"flow": 1, "reveal": true}), "none").expect("replay");
        assert_eq!(shown["response_headers"][0], json!(["Set-Cookie", "sid=x"]));
        assert_eq!(shown["response_body"]["data"], "pong auth=true", "sent with the captured credentials");
        // The replays went through the proxy: its log has each, marked, and the answers name them.
        let flows = super::with_proxies(|m| m["replay"].flows());
        assert_eq!(flows.iter().map(|f| f.replay_of).collect::<Vec<_>>(), [None, None, Some(1), Some(1)]);
        assert_eq!((&out["new_flow"], &shown["new_flow"]), (&json!(flows[2].seq), &json!(flows[3].seq)));
        let err = |p: serde_json::Value| super::replay("replay", &p, "no proxy").expect_err("refused");
        assert!(err(json!({"flow": 2})).contains("tunnel"));
        assert!(err(json!({"flow": 99})).contains("no flow 99"));
        assert!(err(json!({})).contains("flow"));
        assert!(err(json!({"flow": 1, "timeout_s": 0})).contains("timeout_s"));
        assert_eq!(super::replay("none-such", &json!({"flow": 1}), "no proxy"), Err("no proxy".into()));
        super::with_proxies(|m| m.remove("replay"));
    }

    /// A clock step between the record and the check moves a live owner's start time by what
    /// `ps` derives it from; that is still the same process. A different time is another.
    #[test]
    fn start_times_are_compared_with_a_tolerance() {
        let t = "Thu Jan  1 00:10:00 1970";
        assert!(super::same_start(t, t) && super::same_start(t, "Thu Jan 1 00:10:00 1970"));
        assert!(super::same_start(t, "Thu Jan  1 00:10:03 1970") && super::same_start(t, "Thu Jan  1 00:09:57 1970"));
        assert!(super::same_start("Wed Dec 31 23:59:59 1969", "Thu Jan  1 00:00:02 1970"), "across midnight");
        assert!(super::same_start("Fri Feb 28 23:59:59 2025", "Sat Mar  1 00:00:02 2025"), "across a month");
        assert!(!super::same_start(t, "Thu Jan  1 00:10:30 1970") && !super::same_start(t, "Thu Jan  1 01:10:00 1970"));
        assert!(!super::same_start(t, "Fri Jan  2 00:10:00 1970"));
        // What doesn't parse is compared as text, as before.
        assert!(super::same_start("unreadable", "unreadable") && !super::same_start("unreadable", t));
    }

    /// A listing shows what isn't a credential and hides what is, by header and by query value.
    #[test]
    fn listings_redact_what_is_secret_and_show_what_is_not() {
        use serde_json::json;
        use sim_netshape::proxy::{Flow, Proxy};
        let dir = sim_core::scratch::Scratch::new("sa-inspect-precise");
        std::fs::create_dir_all(&dir).expect("dir");
        let px = Proxy::start(dir.join("p.conf")).expect("proxy");
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln";
        let mut f = Flow::connection("GET", "api.test", 443);
        f.url = Some(format!("https://api.test/p?author=ann&sort_key=n&session_id=s3&sid=7&ticket=t&next={jwt}&code=US"));
        f.request_headers = vec![("X-Goog-AuthUser".into(), "1".into()), ("WWW-Authenticate".into(), "Bearer".into())];
        px.record_flow(f);
        super::with_proxies(|m| m.insert("precise".into(), px));
        let listed = super::flows("precise", &json!({}), "none").expect("list");
        assert_eq!(
            listed[0]["url"],
            json!(
                "https://api.test/p?author=ann&sort_key=n&session_id=[redacted]&sid=[redacted]&ticket=[redacted]&next=[redacted]&code=US"
            )
        );
        assert_eq!(listed[0]["request_headers"], json!([["X-Goog-AuthUser", "1"], ["WWW-Authenticate", "Bearer"]]));
        super::with_proxies(|m| m.remove("precise"));
    }

    /// A record is written, merged with what an older one still lists, read back by any
    /// process, and judged a leftover once its process is gone.
    #[cfg(unix)]
    #[test]
    fn records_survive_their_process_and_are_leftovers_once_it_is_gone() {
        let key = "android:rec-test";
        super::remove_record(key);
        assert_eq!(super::read_record(key), None);
        let mut r = super::Record::begin(key, "android", "rec-test");
        r.add_sha("AB".repeat(32).as_str());
        r.add_android_name("1a2b3c4d.0");
        super::write_record(key, &r).expect("write");
        assert_eq!(super::read_record(key).as_ref(), Some(&r));
        // A new turn-on keeps what the device may still trust.
        let mut again = super::Record::begin(key, "android", "rec-test");
        again.add_sha(&"ab".repeat(32));
        assert_eq!(again.ca_sha256, vec!["ab".repeat(32)], "the same sha, whatever its case");
        assert_eq!(again.android_names, ["1a2b3c4d.0"]);
        // Written by this process, which isn't inspecting: a leftover.
        assert!(super::state_json(key).get("stale").is_some());
        // Written by a process that is alive: not ours to call stale.
        let ppid = std::os::unix::process::parent_id();
        let parent = super::Record { pid: ppid, pid_start: super::process_start(ppid).unwrap_or_default(), ..r.clone() };
        super::write_record(key, &parent).expect("write");
        assert!(super::state_json(key).get("stale").is_none());
        assert_eq!(super::state_json(key)["inspected_by"], serde_json::json!(parent.pid));
        // Written by a process that is alive under that pid, but started at another time: a
        // reused pid, so the record is a leftover.
        let reused = super::Record { pid_start: "Thu Jan  1 00:00:00 1970".into(), ..parent.clone() };
        super::write_record(key, &reused).expect("write");
        assert_eq!(super::state_json(key)["stale"]["pid"], serde_json::json!(parent.pid));
        // Its own start time: still it.
        super::write_record(key, &parent).expect("write");
        assert!(super::state_json(key).get("stale").is_none());
        // Written by one that has exited.
        let mut child = std::process::Command::new("/bin/sh").args(["-c", "exit 0"]).spawn().expect("child");
        let gone = child.id();
        child.wait().expect("wait");
        super::write_record(key, &super::Record { pid: gone, ..r }).expect("write");
        assert_eq!(super::state_json(key)["stale"]["pid"], serde_json::json!(gone));
        super::remove_record(key);
        assert_eq!(super::read_record(key), None);
    }
}
