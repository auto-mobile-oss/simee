//! Resources: what a client can read without calling a tool. Devices, runtimes and form factors
//! as JSON; for each device its info, its screen (agent-sized) and screenshot (full size), its
//! apps, logs, processes and UI tree; an app's details, its preferences and a query of one of its SQLite
//! databases by template; its failures, recorded performance and losses; device links, all of
//! them or one device's; and the device view's page. Each is a read of the same API method a tool calls, so a client can subscribe to
//! it ([`crate::watch`]) instead of calling the tool again.

use std::collections::hash_map::DefaultHasher;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};

use serde_json::{Value, json};

use crate::app;
use crate::backend::Backend;
use crate::prototype_exports::{self, PrototypeExport};
use crate::prototype_guide;
use crate::rpc::{INTERNAL_ERROR, RpcError};
use crate::tools::{self, Toolsets};

const SCHEME: &str = "simee://";
pub const DEVICES: &str = "simee://devices";
pub const RUNTIMES: &str = "simee://runtimes";
pub const DEVICE_TYPES: &str = "simee://device-types";
pub const FORM_FACTORS: &str = "simee://form-factors";
pub const CAMERA_SOURCES: &str = "simee://camera/sources";
pub const LINKS: &str = "simee://links";
pub const SESSIONS: &str = "simee://sessions";

/// How many of a device's newest log lines the `logs` resource holds.
pub const LOG_TAIL_LINES: usize = 200;
/// How far back the `logs` resource reaches. It reads through the device's log stream (started by
/// the first read), which answers a window only once it has run that long and while its ring still
/// holds it: a just-booted device fills the ring in about half a minute. A subscription reads once
/// a second, so a longer window makes every one of its first reads (and, on a busy device, all of
/// them) a `log show` on the device. Keep it at 5 s or less.
const LOG_WINDOW: &str = "5s";

/// What a resource URI names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Devices,
    Runtimes,
    DeviceTypes,
    FormFactors,
    /// `simee://camera/sources`: what a camera can link to (`camera_sources`).
    CameraSources,
    /// `simee://links`: every device link, its state derived now (`links`).
    Links,
    /// `simee://devices/{device}/links`: the links `device` is in (`links {device}`).
    DeviceLinks(String),
    /// `simee://devices/{device}`: the device's info.
    Device(String),
    /// `simee://devices/{device}/screen`: the screen, shrunk to what an agent needs.
    Screen(String),
    /// `simee://devices/{device}/screenshot`: the screen at the device's own size.
    Screenshot(String),
    /// `simee://devices/{device}/logs`: the newest [`LOG_TAIL_LINES`] lines of the last `LOG_WINDOW`.
    Logs(String),
    /// `simee://devices/{device}/network`: the device's logged requests, without bodies.
    Network(String),
    /// `simee://devices/{device}/network/{errors|slow}`: the requests that failed, or were slow.
    NetworkPart(String, Part),
    /// `simee://devices/{device}/network/stats`: the log summed (`network_stats`).
    NetworkStats(String),
    /// `simee://devices/{device}/apps`
    Apps(String),
    /// `simee://devices/{device}/apps/{bundle_id}`: one app's versions, entry points and links (`app_info`).
    App {
        device: String,
        bundle_id: String,
    },
    /// `simee://devices/{device}/tree`: every window's accessibility tree (`observe`).
    Tree(String),
    /// `simee://devices/{device}/processes`
    Processes(String),
    /// `simee://devices/{device}/prefs/{bundle_id}` (every store) or `.../{store}` (one).
    Prefs {
        device: String,
        bundle_id: String,
        store: Option<String>,
    },
    /// `simee://devices/{device}/failures`: the newest crash reports (`crash_reports`), followed by `failures_watch`.
    Failures(String),
    /// `simee://devices/{device}/perf`: the last minute of its metrics (`perf_series`), followed by `perf_watch`.
    Perf(String),
    /// `simee://sessions` or `simee://sessions/{session}`: the broker's sessions (`sessions`), followed by `session_watch`.
    Sessions(Option<String>),
    /// `simee://devices/{device}/incidents`: how the device was lost (`device_incidents`).
    Incidents(String),
    /// `simee://devices/{device}/sdk-events/{bundle_id}`: the app's SDK events (`sdk_events`).
    SdkEvents {
        device: String,
        bundle_id: String,
    },
    /// `simee://devices/{device}/db/{bundle_id}/{path}?sql=…&limit=…`: one query of an app's
    /// database (`db_query`), its schema when no `sql` is given. `path` is as `db_list` lists it.
    Db(DbQuery),
    /// `simee://prototype/guide`: what a prototype spec can say, printed from the contract.
    PrototypeGuide,
    /// `simee://prototype/starters/{name}`: a starter spec (`name` is one of `prototype_guide::STARTERS`).
    PrototypeStarter(String),
    /// `simee://prototype/icons?query=…`: the icon names that contain `query`.
    PrototypeIcons(String),
    /// `simee://prototype/{id}/{web|embed|compose|swiftui}`: a shown prototype in that format (`prototype_export`).
    PrototypeExport(PrototypeExport),
    /// The device view's page.
    View,
}

/// Which requests a part of the network feed keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Errors,
    Slow,
}

/// The most crash reports a failures resource holds: each is a report's whole text on Android.
const REPORTS: usize = 20;

/// A slow request: AutoMobile's default threshold.
const SLOW_MS: u64 = 2000;

impl Part {
    fn as_str(self) -> &'static str {
        match self {
            Part::Errors => "network/errors",
            Part::Slow => "network/slow",
        }
    }

    /// `network_flows`' parameters for this part of `device`'s log.
    fn params(part: Option<Part>, device: &str) -> Value {
        match part {
            None => json!({"device": device}),
            Some(Part::Errors) => json!({"device": device, "status": "failed"}),
            Some(Part::Slow) => json!({"device": device, "min_ms": SLOW_MS}),
        }
    }
}

/// What a database resource reads: `db_query`'s parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbQuery {
    pub device: String,
    pub bundle_id: String,
    /// As `db_list` lists it (`data/user/0/<package>/databases/<name>`), `/` and all.
    pub path: String,
    pub sql: Option<String>,
    pub limit: Option<u64>,
}

/// What a database resource with no `sql` reads: the database's tables and views.
pub const DB_SCHEMA_SQL: &str =
    "SELECT type, name, sql FROM sqlite_master WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name";

impl DbQuery {
    /// `db_query`'s parameters, `if_changed` when a token is given.
    pub fn params(&self, if_changed: Option<&str>) -> Value {
        let mut p = json!({"device": self.device, "bundle_id": self.bundle_id, "path": self.path,
            "sql": self.sql.as_deref().unwrap_or(DB_SCHEMA_SQL)});
        if let Some(limit) = self.limit {
            p["limit"] = limit.into();
        }
        if let Some(token) = if_changed {
            p["if_changed"] = token.into();
        }
        p
    }
}

impl Target {
    /// The API method this resource reads through. A server serves the resource only if it serves
    /// that tool, so a resource is never a way around a toolset.
    fn method(&self) -> &'static str {
        match self {
            Target::Devices => "devices",
            Target::Runtimes => "runtimes",
            Target::DeviceTypes => "device_types",
            Target::FormFactors => "form_factors",
            Target::CameraSources => "camera_sources",
            Target::Links | Target::DeviceLinks(_) => "links",
            Target::Sessions(_) => "sessions",
            Target::Device(_) => "info",
            Target::Screen(_) | Target::Screenshot(_) => "screenshot",
            Target::Logs(_) => "logs",
            Target::Network(_) | Target::NetworkPart(..) => "network_flows",
            Target::NetworkStats(_) => "network_stats",
            Target::Apps(_) => "apps",
            Target::App { .. } => "app_info",
            Target::Tree(_) => "observe",
            Target::Processes(_) => "processes",
            Target::Prefs { .. } => "prefs_read",
            Target::Failures(_) => "crash_reports",
            Target::Perf(_) => "perf_series",
            Target::Incidents(_) => "device_incidents",
            Target::SdkEvents { .. } => "sdk_events",
            Target::Db(_) => "db_query",
            Target::PrototypeGuide | Target::PrototypeStarter(_) | Target::PrototypeIcons(_) => "prototype",
            Target::PrototypeExport(_) => "prototype_export",
            Target::View => tools::VIEW_TOOL,
        }
    }

    /// The one spelling of the URI: `simee://devices/…`, percent-encoded as [`device_uri`] does.
    fn uri(&self) -> String {
        let leaf = |device: &str, leaf: &str| device_uri(device, leaf);
        match self {
            Target::Devices => DEVICES.into(),
            Target::Runtimes => RUNTIMES.into(),
            Target::DeviceTypes => DEVICE_TYPES.into(),
            Target::FormFactors => FORM_FACTORS.into(),
            Target::CameraSources => CAMERA_SOURCES.into(),
            Target::Links => LINKS.into(),
            Target::Sessions(None) => SESSIONS.into(),
            Target::Sessions(Some(session)) => format!("{SESSIONS}/{}", encode(session)),
            Target::DeviceLinks(d) => leaf(d, "links"),
            Target::PrototypeGuide => prototype_guide::GUIDE.into(),
            Target::PrototypeStarter(name) => format!("{}{name}", prototype_guide::STARTER_PREFIX),
            Target::PrototypeExport(export) => export.uri(),
            Target::PrototypeIcons(query) if query.is_empty() => prototype_guide::ICONS.into(),
            Target::PrototypeIcons(query) => format!("{}?query={}", prototype_guide::ICONS, encode(query)),
            Target::View => app::URI.into(),
            Target::Device(d) => leaf(d, ""),
            Target::Screen(d) => leaf(d, "screen"),
            Target::Screenshot(d) => leaf(d, "screenshot"),
            Target::Logs(d) => leaf(d, "logs"),
            Target::Network(d) => leaf(d, "network"),
            Target::NetworkPart(d, part) => leaf(d, part.as_str()),
            Target::NetworkStats(d) => leaf(d, "network/stats"),
            Target::Apps(d) => leaf(d, "apps"),
            Target::App { device, bundle_id } => leaf(device, &format!("apps/{}", encode(bundle_id))),
            Target::Tree(d) => leaf(d, "tree"),
            Target::Processes(d) => leaf(d, "processes"),
            Target::Prefs { device, bundle_id, store } => {
                let base = leaf(device, &format!("prefs/{}", encode(bundle_id)));
                store.as_ref().map_or(base.clone(), |s| format!("{base}/{}", encode(s)))
            }
            Target::Failures(d) => leaf(d, "failures"),
            Target::Perf(d) => leaf(d, "perf"),
            Target::Incidents(d) => leaf(d, "incidents"),
            Target::SdkEvents { device, bundle_id } => leaf(device, &format!("sdk-events/{}", encode(bundle_id))),
            Target::Db(q) => {
                let mut uri = leaf(&q.device, &format!("db/{}/{}", encode(&q.bundle_id), encode(&q.path)));
                let mut sep = '?';
                if let Some(sql) = &q.sql {
                    let _ = write!(uri, "{sep}sql={}", encode(sql));
                    sep = '&';
                }
                if let Some(limit) = q.limit {
                    let _ = write!(uri, "{sep}limit={limit}");
                }
                uri
            }
        }
    }
}

/// Refuses a resource whose tool `toolsets` doesn't serve, naming the toolset that has it.
fn gate(target: &Target, toolsets: &Toolsets, uri: &str) -> Result<(), RpcError> {
    let method = target.method();
    if toolsets.contains(method) {
        return Ok(());
    }
    let (set, label) = (tools::toolset_of(method), toolsets.label());
    Err(RpcError::invalid_params(format!(
        "Resource `{uri}` isn't served here: it reads through the `{method}` tool, which is in the `{set}` toolset, and this server serves \
         `{label}`. {}Start it with {}={label},{set} (or all)",
        tools::turn_on_hint(method, toolsets),
        tools::TOOLSETS_ENV
    ))
    .with_data(json!({"uri": uri, "tool": method, "toolset": set, "enabled": label})))
}

/// The URI `uri` names in the one spelling every alias shares (`None` for one that isn't ours).
/// Subscriptions are keyed on it, so two spellings of a resource are one read.
pub fn spelling(uri: &str) -> Option<String> {
    parse(uri).map(|target| target.uri())
}

/// [`spelling`], for a resource `toolsets` serves; `None` for any other.
pub fn canonical(uri: &str, toolsets: &Toolsets) -> Option<String> {
    let target = parse(uri)?;
    toolsets.contains(target.method()).then(|| target.uri())
}

/// Percent-encodes everything but unreserved characters, so a device name is one path segment.
pub(crate) fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub(crate) fn decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub fn device_uri(device: &str, leaf: &str) -> String {
    let base = format!("{DEVICES}/{}", encode(device));
    if leaf.is_empty() { base } else { format!("{base}/{leaf}") }
}

/// The target a URI names, or `None` for one that isn't this server's. `simee://device/{id}` is
/// read as `simee://devices/{id}`, so either spelling of a device's URI works (a subscription
/// is announced under the spelling the client gave).
pub fn parse(uri: &str) -> Option<Target> {
    if uri == app::URI {
        return Some(Target::View);
    }
    // Before the icons, whose name an id can start with.
    if let Some(export) = prototype_exports::parse(uri) {
        return Some(Target::PrototypeExport(export));
    }
    if let Some(rest) = uri.strip_prefix(prototype_guide::ICONS).or_else(|| uri.strip_prefix(prototype_guide::ICONS_ALIAS)) {
        let query = match rest {
            "" => String::new(),
            _ => decode(rest.strip_prefix("?query=").filter(|q| !q.contains('&'))?)?,
        };
        return Some(Target::PrototypeIcons(query));
    }
    let (path, query) = match uri.strip_prefix(SCHEME)?.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (uri.strip_prefix(SCHEME)?, None),
    };
    match path {
        "devices" => return Some(Target::Devices),
        "runtimes" => return Some(Target::Runtimes),
        "device-types" => return Some(Target::DeviceTypes),
        "form-factors" => return Some(Target::FormFactors),
        "camera/sources" => return Some(Target::CameraSources),
        "links" => return Some(Target::Links),
        "sessions" => return Some(Target::Sessions(None)),
        "prototype/guide" => return Some(Target::PrototypeGuide),
        _ => {}
    }
    if let Some(name) = path.strip_prefix("prototype/starters/") {
        let starter = prototype_guide::STARTERS.iter().find(|s| s.name == name)?;
        return query.is_none().then(|| Target::PrototypeStarter(starter.name.into()));
    }
    if let Some(session) = path.strip_prefix("sessions/") {
        let plain = query.is_none() && !session.is_empty() && !session.contains('/');
        return plain.then(|| decode(session).map(|s| Target::Sessions(Some(s)))).flatten();
    }
    let rest = path.strip_prefix("devices/").or_else(|| path.strip_prefix("device/"))?;
    let mut parts = rest.split('/');
    let segment = |part: Option<&str>| part.filter(|p| !p.is_empty()).and_then(decode);
    let device = segment(parts.next())?;
    let Some(leaf) = parts.next() else { return Some(Target::Device(device)) };
    let target = match leaf {
        "screen" => Target::Screen(device),
        "screenshot" => Target::Screenshot(device),
        "logs" => Target::Logs(device),
        "network" => match parts.next() {
            None => Target::Network(device),
            Some("errors") => Target::NetworkPart(device, Part::Errors),
            Some("slow") => Target::NetworkPart(device, Part::Slow),
            Some("stats") => Target::NetworkStats(device),
            Some(_) => return None,
        },
        "apps" => match parts.next() {
            None => Target::Apps(device),
            Some(bundle_id) => Target::App { device, bundle_id: segment(Some(bundle_id))? },
        },
        "tree" => Target::Tree(device),
        "processes" => Target::Processes(device),
        "links" => Target::DeviceLinks(device),
        "failures" => Target::Failures(device),
        "perf" => Target::Perf(device),
        "incidents" => Target::Incidents(device),
        "prefs" => {
            let bundle_id = segment(parts.next())?;
            let store = match parts.next() {
                None => None,
                Some(store) => Some(segment(Some(store))?),
            };
            Target::Prefs { device, bundle_id, store }
        }
        "sdk-events" => Target::SdkEvents { device, bundle_id: segment(parts.next())? },
        "db" => {
            let bundle_id = segment(parts.next())?;
            // The path is one encoded segment, or its own segments as they are.
            let path = parts.map(|p| segment(Some(p))).collect::<Option<Vec<_>>>()?.join("/");
            if path.is_empty() {
                return None;
            }
            let (sql, limit) = db_query_string(query.unwrap_or(""))?;
            return Some(Target::Db(DbQuery { device, bundle_id, path, sql, limit }));
        }
        _ => return None,
    };
    (parts.next().is_none() && query.is_none()).then_some(target)
}

/// A database resource's query string: `sql` and `limit`, each at most once, nothing else. `+` is
/// a plus sign (RFC 3986), not a space: percent-encode a space.
fn db_query_string(query: &str) -> Option<(Option<String>, Option<u64>)> {
    let (mut sql, mut limit) = (None, None);
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=')?;
        match key {
            "sql" if sql.is_none() => sql = Some(decode(value)?).filter(|s| !s.trim().is_empty()),
            "limit" if limit.is_none() => limit = Some(value.parse::<u64>().ok().filter(|n| *n > 0)?),
            _ => return None,
        }
    }
    Some((sql, limit))
}

/// `resources/templates/list`: the per-device resources as URI templates, those `toolsets` serves.
pub fn templates(toolsets: &Toolsets) -> Value {
    let all = json!([
        {"uriTemplate": "simee://devices/{device}", "name": "device", "title": "Device info", "mimeType": "application/json",
         "description": "A device's paths, identity and profile (the `info` method). `device` is a UDID or an AVD name."},
        {"uriTemplate": "simee://devices/{device}/screen", "name": "screen", "title": "Screen", "mimeType": "image/png",
         "description": "The device's screen now, shrunk so its longest side is at most 1024 px: what an agent reads. Subscribe to \
                         be told when it changes, at most once a second unless SIMEE_MCP_SCREEN_FPS says more (a booted device)."},
        {"uriTemplate": "simee://devices/{device}/screenshot", "name": "screenshot", "title": "Screenshot", "mimeType": "image/png",
         "description": "The device's screen now at the device's own size, as a PNG (a booted device)."},
        {"uriTemplate": "simee://devices/{device}/logs", "name": "logs", "title": "Device logs", "mimeType": "text/plain",
         "description": "The newest 200 lines of the last 5 seconds of the device's log (the `logs` method: the unified log on iOS, logcat on Android). A \
                         subscription says when new lines arrived, once a second at most."},
        {"uriTemplate": "simee://devices/{device}/network", "name": "network", "title": "Device requests", "mimeType": "application/json",
         "description": "The requests the device's inspection or shaping proxy has logged, newest last, without bodies and with credential \
                         headers redacted (the `network_flows` method, as it answers by default; iOS and Android). A subscription \
                         says when a request was logged, once a second at most: read `network_flows` with `since` (the last `seq` you \
                         saw) for what is new, and with `seq` for one request's bodies. When the proxy restarts its numbers start again: \
                         after an update, if the proxy's `proxy_id` is not the one you last saw (a restart, even one that has \
                         logged more requests than you hold), read `network_flows` from 0."},
        {"uriTemplate": "simee://devices/{device}/network/errors", "name": "network-errors", "title": "Failed requests", "mimeType": "application/json",
         "description": "The device's logged requests that weren't answered, or were with a 4xx or 5xx (`network_flows` with `status: \
                         failed`). A subscription says when another one was logged."},
        {"uriTemplate": "simee://devices/{device}/network/slow", "name": "network-slow", "title": "Slow requests", "mimeType": "application/json",
         "description": "The device's logged requests that took 2 s or more (`network_flows` with `min_ms: 2000`). A subscription says \
                         when another one was logged."},
        {"uriTemplate": "simee://devices/{device}/network/stats", "name": "network-stats", "title": "Request statistics", "mimeType": "application/json",
         "description": "The device's logged requests summed by host and endpoint: counts, error rate, median and 95th percentile times \
                         (the `network_stats` method). A subscription says when a request was logged."},
        {"uriTemplate": "simee://devices/{device}/apps", "name": "apps", "title": "Installed apps", "mimeType": "application/json",
         "description": "The device's installed third-party apps, by bundle id or package name (the `apps` method)."},
        {"uriTemplate": "simee://devices/{device}/apps/{bundle_id}", "name": "app", "title": "App details", "mimeType": "application/json",
         "description": "One installed app's version and build, signing, entry points and deep links (the `app_info` method). `bundle_id` \
                         is the app's bundle id or package name."},
        {"uriTemplate": "simee://devices/{device}/tree", "name": "tree", "title": "UI tree", "mimeType": "application/json",
         "description": "Every window's accessibility tree now, as the `observe` method answers (a booted device). A subscription says when \
                         what is on the screen changed (a window, a node, the focus), once a second at most."},
        {"uriTemplate": "simee://devices/{device}/processes", "name": "processes", "title": "Device processes", "mimeType": "application/json",
         "description": "The device's processes with CPU and memory (the `processes` method). A subscription says when a \
                         process starts or exits, not when its CPU moves."},
        {"uriTemplate": "simee://devices/{device}/failures", "name": "failures", "title": "Device failures", "mimeType": "application/json",
         "description": "The device's 20 newest crash reports, newest first (the `crash_reports` method; Android's ANRs and native crashes too). A \
                         subscription says when another failure is filed, within a few seconds (macOS files a simulator's some 20 s after \
                         the crash): read `failures_watch` with a cursor for just the new ones."},
        {"uriTemplate": "simee://devices/{device}/perf", "name": "perf", "title": "Device performance", "mimeType": "application/json",
         "description": "The last minute of the device's recorded frame rate, CPU and memory (the `perf_series` method). A subscription samples \
                         the device once a second and says when samples arrived: read `perf_watch` with a cursor for just the new ones."},
        {"uriTemplate": "simee://devices/{device}/incidents", "name": "incidents", "title": "Device losses", "mimeType": "application/json",
         "description": "The times this device's emulator went away without simee stopping it, newest first: its exit code, the end of its log and \
                         its last kept frame (the `device_incidents` method). A subscription says when it is lost again."},
        {"uriTemplate": "simee://sessions/{session}", "name": "session", "title": "Broker session", "mimeType": "application/json",
         "description": "One broker session, open or ended (the `sessions` method with `session`). A subscription says when it ends or its lease \
                         is recovered, within a second or two: read `session_watch` with a cursor for the events themselves."},
        {"uriTemplate": "simee://devices/{device}/links", "name": "device-links", "title": "Device links", "mimeType": "application/json",
         "description": "The links the device is in (a watch and its phone, a headset and its phone), each with its kind, members and \
                         state derived now (the `links` method with `device`). A subscription says when a link goes active, pending or broken."},
        {"uriTemplate": "simee://devices/{device}/prefs/{bundle_id}", "name": "prefs", "title": "App preferences", "mimeType": "application/json",
         "description": "Every key of an app's preference stores, typed (the `prefs_read` method, read fresh). `bundle_id` is the app's \
                         bundle id or package name. A subscription says when a key of any of them changes, within a second, from \
                         the app's change feed (`prefs_watch`)."},
        {"uriTemplate": "simee://devices/{device}/prefs/{bundle_id}/{store}", "name": "prefs-store", "title": "App preference store",
         "mimeType": "application/json",
         "description": "One preference store of an app (a `store` id from `prefs_stores`). A subscription says when a key changes, \
                         within a second, from the app's change feed (`prefs_watch`); with `_meta` `simee/reset` when changes may \
                         have been lost, so re-read it."},
        {"uriTemplate": "simee://devices/{device}/sdk-events/{bundle_id}", "name": "sdk-events", "title": "App SDK events",
         "mimeType": "application/json",
         "description": "The events the AutoMobile SDK in an app sent over its channel (the `sdk_events` method, without a cursor): the \
                         oldest 1000 the log still holds, as {events, cursor, dropped, connected}; read `sdk_events` with `cursor` \
                         for what follows. A subscription says when the log changes, once a second at most; `dropped` above 0 \
                         means events were evicted before they were read, so re-read."},
        {"uriTemplate": "simee://devices/{device}/db/{bundle_id}/{path}{?sql,limit}", "name": "db-query", "title": "App database query",
         "mimeType": "application/json",
         "description": "One read-only query of an app's SQLite database (the `db_query` method): `path` as `db_list` lists it, \
                         percent-encoded as one segment; `sql` percent-encoded (the database's tables and views when it is left \
                         out); `limit` rows (500 unless given). A subscription polls the database's change token once a second \
                         (a few `stat`s on the device, no query) and re-runs the query only when the app committed, announcing \
                         it when the query's rows differ (Android: a debuggable build)."},
        {"uriTemplate": "simee://prototype/icons{?query}", "name": "prototype-icons", "title": "Prototype icon lookup",
         "mimeType": "application/json",
         "description": "The icon names a prototype spec can use that contain `query` in any case: at most 100, with how many there are \
                         in all. Also read as `automobile:prototype/icons?query=…`, the name validation errors give."},
    ]);
    let exports = prototype_exports::templates();
    let served = |t: &Value| {
        let sample = t["uriTemplate"]
            .as_str()
            .unwrap_or("")
            .replace("{device}", "d")
            .replace("{bundle_id}", "b")
            .replace("{store}", "s")
            .replace("{path}", "p")
            .replace("{session}", "s")
            .replace("{?sql,limit}", "")
            .replace("{?query}", "?query=home")
            .replace("{id}", "p")
            .replace("{?device,frame,revision}", "")
            .replace("{?device,revision}", "");
        parse(&sample).is_some_and(|target| toolsets.contains(target.method()))
    };
    Value::Array(
        all.as_array().into_iter().flatten().chain(&exports).filter(|t| served(t)).cloned().chain([crate::outputs::template()]).collect(),
    )
}

/// `resources/list`: the fixed resources, then each device's. A screen is listed for a booted
/// device, with its tree, logs and processes; its apps too, and those of an iOS one that is off.
/// Preferences are by template only: every app has some. Only what `toolsets`
/// serves is listed.
pub fn list(backend: &dyn Backend, toolsets: &Toolsets) -> Vec<Value> {
    let mut out = vec![
        json!({"uri": DEVICES, "name": "devices", "title": "Devices", "mimeType": "application/json",
            "description": "Every device on both platforms: UDID, name, state, platform, form factor."}),
        json!({"uri": RUNTIMES, "name": "runtimes", "title": "Runtimes", "mimeType": "application/json",
            "description": "Installed runtimes: iOS runtimes and Android system images."}),
        json!({"uri": DEVICE_TYPES, "name": "device-types", "title": "Device types", "mimeType": "application/json",
            "description": "iOS device types a simulator can be created from."}),
        json!({"uri": FORM_FACTORS, "name": "form-factors", "title": "Form factors", "mimeType": "application/json",
            "description": "Every form factor on every platform, with its inputs, or why it is unsupported."}),
        json!({"uri": CAMERA_SOURCES, "name": "camera-sources", "title": "Camera sources", "mimeType": "application/json",
            "description": "Every source a device camera can link to (the host's cameras, synthetic sources) and the host's camera permission."}),
        json!({"uri": LINKS, "name": "links", "title": "Device links", "mimeType": "application/json",
            "description": "Every link between devices (watch and phone, headset and phone), with its members and state (the `links` method)."}),
        json!({"uri": SESSIONS, "name": "sessions", "title": "Broker sessions", "mimeType": "application/json",
            "description": "The broker's open sessions (the `sessions` method). A subscription says when one opens, is closed, lapses or loses its device."}),
        app::listing(),
        json!({"uri": prototype_guide::GUIDE, "name": "prototype-guide", "title": "Prototype authoring guide", "mimeType": "text/markdown",
            "description": "What a prototype spec can say (fields, nodes, actions, events, platform modules and which runtime serves each, limits), \
                            printed from the validator's contract, and how to show and simulate one with the `prototype` tool."}),
    ];
    for s in prototype_guide::STARTERS {
        out.push(json!({"uri": prototype_guide::starter_uri(s), "name": format!("prototype-starter-{}", s.name), "title": s.title,
            "mimeType": "application/json", "description": format!("{}. A valid spec to show with `prototype`.", s.description)}));
    }
    // Without the `devices` tool the server doesn't say which devices there are, and so lists none.
    let devices =
        if toolsets.contains("devices") { backend.call("devices", &json!({"brief": true})).unwrap_or(Value::Null) } else { Value::Null };
    for d in devices.as_array().into_iter().flatten() {
        let (Some(udid), name) = (d["udid"].as_str(), d["name"].as_str().unwrap_or("device")) else { continue };
        let platform = d["platform"].as_str().unwrap_or("");
        let booted = d["state"] == "Booted";
        let label = |what: &str| format!("{name} {what} ({platform})");
        out.push(json!({"uri": device_uri(udid, ""), "name": label("info"), "mimeType": "application/json",
            "description": format!("{name}: state {}", d["state"].as_str().unwrap_or("unknown"))}));
        if booted {
            out.push(json!({"uri": device_uri(udid, "screen"), "name": label("screen"), "mimeType": "image/png",
                "description": format!("{name}'s screen, agent-sized")}));
            out.push(json!({"uri": device_uri(udid, "screenshot"), "name": label("screenshot"), "mimeType": "image/png"}));
        }
        if booted {
            out.push(json!({"uri": device_uri(udid, "network"), "name": label("requests"), "mimeType": "application/json",
                "description": format!("{name}'s logged requests, without bodies")}));
        }
        if booted {
            out.push(json!({"uri": device_uri(udid, "tree"), "name": label("UI tree"), "mimeType": "application/json",
                "description": format!("{name}'s windows and their accessibility trees")}));
            out.push(json!({"uri": device_uri(udid, "logs"), "name": label("logs"), "mimeType": "text/plain"}));
            out.push(json!({"uri": device_uri(udid, "failures"), "name": label("failures"), "mimeType": "application/json"}));
            out.push(json!({"uri": device_uri(udid, "perf"), "name": label("performance"), "mimeType": "application/json"}));
            out.push(json!({"uri": device_uri(udid, "processes"), "name": label("processes"), "mimeType": "application/json"}));
        }
        // A simulator's apps are on the host's disk; an emulator that is off has nobody to ask.
        if booted || platform == "ios" {
            out.push(json!({"uri": device_uri(udid, "apps"), "name": label("apps"), "mimeType": "application/json"}));
        }
    }
    out.retain(|r| r["uri"].as_str().is_some_and(|uri| canonical(uri, toolsets).is_some()));
    out
}

/// A method's failure as a resource error: a device or a resource its platform lacks is not found;
/// anything else (a device that isn't running) is the server's to report.
pub(crate) fn failed(uri: &str, message: String) -> RpcError {
    if message.contains("no device matches") || message.contains("isn't available on") || message.contains("not yet available on") {
        RpcError::invalid_params("Resource not found").with_data(json!({"uri": uri, "reason": message}))
    } else {
        RpcError::new(INTERNAL_ERROR, message).with_data(json!({"uri": uri}))
    }
}

fn json_text(uri: &str, value: &Value) -> Value {
    json!({"uri": uri, "mimeType": "application/json", "text": serde_json::to_string_pretty(value).unwrap_or_default()})
}

/// A resource's read of a device: passive (`sim_api::PASSIVE`), so it never unparks a parked
/// device (#653). A read the host answers (info, processes, the screen) still answers; one that
/// needs the device running (apps, logs, preferences) fails saying the device is parked. Nobody
/// asked for it to run: a client reads a resource, or a subscription polls it, every second or two.
/// A listing names no device and is read as it is.
pub(crate) fn passive_call(backend: &dyn Backend, method: &str, mut params: Value) -> Result<Value, String> {
    if params.get("device").is_some() {
        params[sim_api::PASSIVE] = Value::Bool(true);
    }
    backend.call(method, &params)
}

/// A device's screenshot at its own size, base64.
fn screenshot_png(backend: &dyn Backend, uri: &str, device: &str) -> Result<String, RpcError> {
    let shot = passive_call(backend, "screenshot", json!({"device": device})).map_err(|e| failed(uri, e))?;
    shot["png"].as_str().map(str::to_owned).ok_or_else(|| RpcError::new(INTERNAL_ERROR, "the screenshot has no image"))
}

/// A device's log lines as one text, the newest [`LOG_TAIL_LINES`].
fn log_tail(backend: &dyn Backend, uri: &str, device: &str) -> Result<String, RpcError> {
    let params = json!({"device": device, "last": LOG_WINDOW, "stream": true});
    let logs = passive_call(backend, "logs", params).map_err(|e| failed(uri, e))?;
    // Android's answer is an object holding the `lines`; iOS and older answers are the list itself.
    let logs = match &logs {
        Value::Object(o) if matches!(o.get("lines"), Some(Value::Array(_) | Value::String(_))) => &o["lines"],
        other => other,
    };
    let text = match logs {
        Value::String(s) => s.clone(),
        Value::Array(lines) if lines.iter().all(Value::is_string) => lines.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"),
        other => return Ok(serde_json::to_string_pretty(other).unwrap_or_default()),
    };
    let lines: Vec<&str> = text.lines().collect();
    Ok(lines[lines.len().saturating_sub(LOG_TAIL_LINES)..].join("\n"))
}

/// The method call a prefs resource reads.
fn prefs_call(backend: &dyn Backend, uri: &str, device: &str, bundle_id: &str, store: Option<&str>) -> Result<Value, RpcError> {
    let mut params = json!({"device": device, "bundle_id": bundle_id, "fresh": true});
    if let Some(store) = store {
        params["store"] = store.into();
    }
    passive_call(backend, "prefs_read", params).map_err(|e| failed(uri, e))
}

fn not_found(uri: &str) -> RpcError {
    RpcError::invalid_params("Resource not found").with_data(json!({"uri": uri}))
}

/// Whether `uri` names a resource this server serves: not found if it isn't one of ours, refused
/// if `toolsets` doesn't serve what it reads through.
pub fn check(uri: &str, toolsets: &Toolsets) -> Result<(), RpcError> {
    gate(&parse(uri).ok_or_else(|| not_found(uri))?, toolsets, uri)
}

/// `resources/read`: the contents of `uri`, if `toolsets` serves what it reads through.
pub fn read(backend: &dyn Backend, toolsets: &Toolsets, uri: &str) -> Result<Vec<Value>, RpcError> {
    let target = parse(uri).ok_or_else(|| not_found(uri))?;
    gate(&target, toolsets, uri)?;
    fetch(backend, target, uri)
}

/// The contents of a resource, whatever the server serves.
fn fetch(backend: &dyn Backend, target: Target, uri: &str) -> Result<Vec<Value>, RpcError> {
    let call = |method: &str, params: Value| passive_call(backend, method, params).map_err(|e| failed(uri, e));
    let content = match target {
        Target::View => app::contents(),
        Target::PrototypeGuide => json!({"uri": uri, "mimeType": "text/markdown", "text": prototype_guide::guide()}),
        Target::PrototypeStarter(name) => {
            let starter = prototype_guide::STARTERS.iter().find(|s| s.name == name).ok_or_else(|| not_found(uri))?;
            json!({"uri": uri, "mimeType": "application/json", "text": starter.spec})
        }
        Target::PrototypeExport(export) => export.contents(backend, uri)?,
        Target::PrototypeIcons(query) => json_text(uri, &prototype_guide::icons(&query)),
        Target::Devices => json_text(uri, &call("devices", json!({}))?),
        Target::Runtimes => json_text(uri, &call("runtimes", json!({}))?),
        Target::DeviceTypes => json_text(uri, &call("device_types", json!({}))?),
        Target::FormFactors => json_text(uri, &call("form_factors", json!({}))?),
        Target::CameraSources => json_text(uri, &call("camera_sources", json!({}))?),
        Target::Links => json_text(uri, &call("links", json!({}))?),
        Target::Sessions(session) => json_text(uri, &call("sessions", session.map_or_else(|| json!({}), |s| json!({"session": s})))?),
        Target::DeviceLinks(d) => json_text(uri, &call("links", json!({"device": d}))?),
        Target::Device(d) => json_text(uri, &call("info", json!({"device": d}))?),
        Target::Network(d) => json_text(uri, &call("network_flows", Part::params(None, &d))?),
        Target::NetworkPart(d, part) => json_text(uri, &call("network_flows", Part::params(Some(part), &d))?),
        Target::NetworkStats(d) => json_text(uri, &call("network_stats", json!({"device": d}))?),
        Target::Apps(d) => json_text(uri, &call("apps", json!({"device": d}))?),
        Target::App { device, bundle_id } => json_text(uri, &call("app_info", json!({"device": device, "bundle_id": bundle_id}))?),
        Target::Tree(d) => json_text(uri, &call("observe", json!({"device": d}))?),
        Target::Processes(d) => json_text(uri, &call("processes", json!({"device": d}))?),
        Target::Prefs { device, bundle_id, store } => json_text(uri, &prefs_call(backend, uri, &device, &bundle_id, store.as_deref())?),
        Target::Failures(d) => {
            let mut reports = call("crash_reports", json!({"device": d}))?;
            if let Some(list) = reports.as_array_mut() {
                list.truncate(REPORTS);
            }
            json_text(uri, &reports)
        }
        Target::Perf(d) => {
            json_text(uri, &call("perf_series", json!({"device": d, "metrics": ["frames.fps", "cpu.pct", "mem.footprint"], "last_s": 60}))?)
        }
        Target::Incidents(d) => json_text(uri, &call("device_incidents", json!({"device": d}))?),
        Target::SdkEvents { device, bundle_id } => json_text(uri, &call("sdk_events", json!({"device": device, "bundle_id": bundle_id}))?),
        Target::Db(q) => json_text(uri, &call("db_query", q.params(None))?),
        Target::Screenshot(d) => json!({"uri": uri, "mimeType": "image/png", "blob": screenshot_png(backend, uri, &d)?}),
        Target::Screen(d) => {
            let png = screenshot_png(backend, uri, &d)?;
            let small = sim_api::shrink_png_base64(&png, sim_api::AGENT_MAX_SIDE)
                .map_err(|e| RpcError::new(INTERNAL_ERROR, e).with_data(json!({"uri": uri})))?;
            json!({"uri": uri, "mimeType": "image/png", "blob": small})
        }
        Target::Logs(d) => json!({"uri": uri, "mimeType": "text/plain", "text": log_tail(backend, uri, &d)?}),
    };
    Ok(vec![content])
}

fn hash_of(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// Where a network feed has read to: the newest request's `seq` and the `proxy_id` of the proxy
/// instance that logged it. Flow numbers restart with the proxy, so the number alone can't say
/// whether a request is the one seen before; with the instance id a restart is exactly a new id
/// (`proxy_id` is 0 from a proxy that predates it, and then only the number is compared).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    pub seq: u64,
    pub proxy_id: u64,
}

impl Cursor {
    fn of(flow: &Value) -> Option<Cursor> {
        Some(Cursor { seq: flow["seq"].as_u64()?, proxy_id: flow["proxy_id"].as_u64().unwrap_or(0) })
    }

    /// Whether `flow` came from the proxy instance this cursor was read from.
    fn same_proxy(&self, flow: &Cursor) -> bool {
        self.proxy_id == 0 || flow.proxy_id == 0 || self.proxy_id == flow.proxy_id
    }
}

/// What a poll of a network feed found past its cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Nothing new.
    None,
    /// Requests were logged after the cursor.
    Newer,
    /// The proxy restarted: numbers began again, so what a subscriber holds is stale.
    Reset,
}

impl Change {
    pub fn changed(self) -> bool {
        self != Change::None
    }
}

/// The device of a network feed and the part of it `target` is.
pub fn feed(target: &Target) -> Option<(&str, Option<Part>)> {
    match target {
        Target::Network(device) => Some((device, None)),
        Target::NetworkPart(device, part) => Some((device, Some(*part))),
        _ => None,
    }
}

fn newest(flows: &Value) -> Option<Cursor> {
    flows.as_array()?.iter().filter_map(Cursor::of).max_by_key(|c| c.seq)
}

/// A device's network feed past `cursor`, the newest request already seen: `Some((new cursor,
/// what changed))`, or `None` when the flows can't be read (no proxy: inspection is off). With no
/// cursor the whole log is read once, to learn where it ends, and nothing counts as new; with
/// one, only the flows after it are asked for. Flow numbers restart at 1 with the proxy, so each
/// flow names its proxy instance (`proxy_id`) and the cursor keeps it: a flow from another
/// instance is a restart ([`Change::Reset`]), however long the log or the request that was in
/// flight, and a log that merely aged past the cursor is not one. An empty answer is checked by
/// asking for `seq: cursor`, and then for the whole log when that request is gone, to learn the
/// instance. A cursor of 0 has seen nothing, and one from a proxy without ids (`proxy_id` 0) has no instance to check: neither asks more.
/// With `part`, only its requests count, and the instance is checked on the whole log.
pub fn network_poll(backend: &dyn Backend, device: &str, part: Option<Part>, cursor: Option<Cursor>) -> Option<(Cursor, Change)> {
    let mut params = Part::params(part, device);
    if let Some(seen) = cursor {
        params["since"] = json!(seen.seq);
    }
    let latest = newest(&passive_call(backend, "network_flows", params).ok()?);
    match (cursor, latest) {
        (Some(seen), Some(n)) if n.seq > seen.seq => {
            Some((n, if seen.seq > 0 && !seen.same_proxy(&n) { Change::Reset } else { Change::Newer }))
        }
        (Some(seen), _) if seen.seq > 0 && seen.proxy_id != 0 => {
            let known = passive_call(backend, "network_flows", json!({"device": device, "seq": seen.seq})).ok()?;
            if newest(&known).is_some_and(|flow| seen.same_proxy(&flow)) {
                return Some((seen, Change::None));
            }
            let end = newest(&passive_call(backend, "network_flows", json!({"device": device})).ok()?);
            Some(match end {
                // The log is empty: the proxy restarted and has logged nothing yet.
                None => (Cursor::default(), Change::None),
                // It restarted, and what it logged since isn't of this part.
                Some(e) if part.is_some() && !seen.same_proxy(&e) && latest.is_none() => {
                    let kept = newest(&passive_call(backend, "network_flows", Part::params(part, device)).ok()?);
                    kept.map_or((Cursor::default(), Change::None), |e| (e, Change::Reset))
                }
                Some(e) if !seen.same_proxy(&e) => (e, Change::Reset),
                // The same proxy, its log aged past the cursor, and nothing came after it.
                Some(_) => (seen, Change::None),
            })
        }
        (Some(seen), _) => Some((seen, Change::None)),
        (None, n) => Some((n.unwrap_or_default(), Change::None)),
    }
}

/// What one `prefs_watch` poll of a preferences feed said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrefsPoll {
    /// The cursor to poll with next; `None` once the feed has ended (the device stopped), when the
    /// next poll starts a new one.
    pub cursor: Option<String>,
    /// A key changed since the cursor polled (or changes were dropped unread, or the feed restarted).
    pub changed: bool,
    /// What a subscriber holds may be stale beyond the changes the feed lists: the feed restarted,
    /// or it dropped changes unread. The client re-reads the store.
    pub reset: bool,
}

/// One `prefs_watch` call for a preferences resource, never waiting: with no `cursor` it starts
/// (or joins) the app's feed for `store` (every store when `None`) and nothing counts as changed;
/// with one it answers whether a key changed since. `None` when the feed can't be had (the device
/// isn't running, its platform has no feed, too many feeds run), and the caller re-reads instead.
pub fn prefs_poll(backend: &dyn Backend, device: &str, bundle_id: &str, store: Option<&str>, cursor: Option<&str>) -> Option<PrefsPoll> {
    let mut params = json!({"device": device, "bundle_id": bundle_id, "wait_ms": 0});
    if let Some(store) = store {
        params["store"] = store.into();
    }
    if let Some(cursor) = cursor {
        params["cursor"] = cursor.into();
    }
    let answer = passive_call(backend, "prefs_watch", params).ok()?;
    let next = answer["cursor"].as_str()?.to_owned();
    let events = answer["events"].as_array().is_some_and(|e| !e.is_empty());
    let missed = answer["missed"].as_u64().is_some_and(|n| n > 0);
    // A cursor of a feed that has gone: changes in between may be lost.
    let reset = cursor.is_some() && (answer["reset"] == true || missed);
    let ended = answer["ended"] == true;
    Some(PrefsPoll { cursor: (!ended).then_some(next), changed: cursor.is_some() && (events || reset), reset })
}

/// A feed a resource is followed through by its method's own cursor.
#[derive(Clone, Copy, Debug)]
pub struct CursorFeed<'a> {
    method: &'static str,
    /// What it is of: `device`, `bundle_id`, `session`.
    of: [Option<(&'static str, &'a str)>; 2],
    /// The answer's list of what is new.
    items: &'static str,
    /// The cursor says by itself where the reading stands, whatever happens to the host or the
    /// device, so it outlives a poll that fails.
    lasting: bool,
}

/// The feed `target` is followed through, for a resource with one.
pub fn cursor_feed(target: &Target) -> Option<CursorFeed<'_>> {
    let feed = |method, device, items| CursorFeed { method, of: [Some(("device", device)), None], items, lasting: true };
    match target {
        Target::SdkEvents { device, bundle_id } => Some(CursorFeed {
            of: [Some(("device", device)), Some(("bundle_id", bundle_id))],
            lasting: false,
            ..feed("sdk_events", device, "events")
        }),
        Target::Failures(device) => Some(feed("failures_watch", device, "failures")),
        Target::Perf(device) => Some(feed("perf_watch", device, "samples")),
        Target::Sessions(session) => Some(CursorFeed {
            method: "session_watch",
            of: [session.as_deref().map(|s| ("session", s)), None],
            items: "events",
            lasting: true,
        }),
        _ => None,
    }
}

/// What one poll of a [`CursorFeed`] said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CursorPoll {
    /// The cursor to poll with next; `None` when the feed can't be read.
    pub cursor: Option<String>,
    /// Something arrived since the cursor (or was dropped unread, or the feed restarted).
    pub changed: bool,
    /// What a subscriber holds may be stale: something was dropped unread, or the feed started over.
    pub reset: bool,
}

/// One call of a feed's method, never waiting. With no `cursor` it reads where the feed stands and
/// nothing counts as changed (the baseline); with one it answers whether anything came after it,
/// however many pages the feed has grown by. A cursor of an older SDK log (the host restarted), or
/// items dropped unread, are a reset. `None` when the feed can't be read.
pub fn cursor_poll(backend: &dyn Backend, feed: CursorFeed, cursor: Option<&str>) -> Option<CursorPoll> {
    let mut params = json!({"wait_ms": 0});
    for (key, value) in feed.of.into_iter().flatten() {
        params[key] = value.into();
    }
    if let Some(cursor) = cursor {
        params["cursor"] = cursor.into();
    }
    match passive_call(backend, feed.method, params) {
        Ok(answer) => {
            let next = answer["cursor"].as_str().map(str::to_owned);
            let items = answer[feed.items].as_array().is_some_and(|e| !e.is_empty());
            let dropped = answer["dropped"].as_u64().is_some_and(|n| n > 0) || answer["missed_possible"] == true;
            let reset = cursor.is_some() && dropped;
            Some(CursorPoll { cursor: next, changed: cursor.is_some() && (items || reset), reset })
        }
        // A cursor of an older log: start over from the log as it is now.
        Err(e) if cursor.is_some() && e.contains("older log") => {
            let again = cursor_poll(backend, feed, None)?;
            Some(CursorPoll { changed: true, reset: true, ..again })
        }
        Err(_) if feed.lasting => Some(CursorPoll { cursor: cursor.map(str::to_owned), changed: false, reset: false }),
        Err(_) => None,
    }
}

/// What one poll of a database resource found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DbPoll {
    /// The database's token is the one given: nothing was queried.
    Unchanged,
    /// The query ran: its rows as a number ([`db_rows_print`]) and the token to poll with next
    /// (`None` when the device can't stamp the files, and every poll queries).
    Read { print: u64, token: Option<String> },
}

/// A `db_query` answer's rows and columns as a number: what a subscriber sees change, without
/// the token (a commit to another table moves it and leaves these alone).
pub fn db_rows_print(answer: &Value) -> u64 {
    let mut rest = answer.clone();
    if let Some(o) = rest.as_object_mut() {
        o.remove("token");
    }
    hash_of(&rest.to_string())
}

/// One poll of a database resource: `db_query` with `if_changed: token` when one is held, which
/// stamps the files and queries only when they moved. `None` when it can't be read (the device
/// isn't running, the database is gone).
pub fn db_poll(backend: &dyn Backend, q: &DbQuery, token: Option<&str>) -> Option<DbPoll> {
    let answer = passive_call(backend, "db_query", q.params(token)).ok()?;
    if token.is_some() && answer["unchanged"] == true {
        return Some(DbPoll::Unchanged);
    }
    Some(DbPoll::Read { print: db_rows_print(&answer), token: answer["token"].as_str().map(str::to_owned) })
}

/// Stops a preferences feed now (`prefs_watch` with `stop` and its cursor), rather than leaving it
/// to end after 5 minutes nobody reads it. Best effort: a feed that has already gone needs nothing.
pub fn prefs_stop(backend: &dyn Backend, device: &str, bundle_id: &str, store: Option<&str>, cursor: &str) {
    let mut params = json!({"device": device, "bundle_id": bundle_id, "cursor": cursor, "stop": true});
    if let Some(store) = store {
        params["store"] = store.into();
    }
    let _ = passive_call(backend, "prefs_watch", params);
}

/// A resource's contents as a number that changes when what a subscriber cares about does
/// (`None` when it can't be read). Most resources change with their bytes. The others skip what
/// moves without meaning: a screen is compared as the device made it, so an unchanged frame is
/// never shrunk; logs by their newest line, so lines aging out of the window say nothing; the network feed by its newest request; the
/// processes by who is running, not by how busy they are.
pub fn fingerprint(backend: &dyn Backend, uri: &str) -> Option<u64> {
    match parse(uri)? {
        // The device's side hashes the pixels, so no image is encoded or sent to learn that nothing changed.
        Target::Screen(d) | Target::Screenshot(d) => {
            let shot = passive_call(backend, "screenshot", json!({"device": d, "format": "hash"})).ok()?;
            shot["hash"].as_str().map(hash_of)
        }
        Target::Logs(d) => log_tail(backend, uri, &d).ok().map(|text| hash_of(text.lines().rev().find(|l| !l.is_empty()).unwrap_or(""))),
        // A feed is watched through `network_poll`'s cursor; with none, the newest request.
        Target::NetworkPart(d, part) => network_poll(backend, &d, Some(part), None).map(|(cursor, _)| hash_of(&format!("{cursor:?}"))),
        Target::NetworkStats(d) => {
            passive_call(backend, "network_stats", json!({"device": d})).ok().map(|sums| hash_of(&sums["next_seq"].to_string()))
        }
        Target::Network(d) => network_poll(backend, &d, None, None).map(|(cursor, _)| hash_of(&format!("{cursor:?}"))),
        // A database by its rows, not its token.
        Target::Db(q) => match db_poll(backend, &q, None)? {
            DbPoll::Read { print, .. } => Some(print),
            DbPoll::Unchanged => None,
        },
        // The tree by what is on the screen, not by when it was read or how long that took.
        Target::Tree(d) => {
            let frame = passive_call(backend, "observe", json!({"device": d})).ok()?;
            Some(hash_of(&json!([frame["displays"], frame["focus"], frame["windows"]]).to_string()))
        }
        Target::Processes(d) => {
            let list = passive_call(backend, "processes", json!({"device": d})).ok()?;
            let Some(rows) = list.as_array() else { return Some(hash_of(&list.to_string())) };
            let mut who: Vec<String> = rows
                .iter()
                .map(|p| format!("{} {}", p["pid"], p["path"].as_str().unwrap_or_else(|| p["name"].as_str().unwrap_or(""))))
                .collect();
            who.sort();
            Some(hash_of(&who.join("\n")))
        }
        // A prototype by its revision, so no page is drawn to learn that nothing changed.
        Target::PrototypeExport(export) => export.revision(backend).map(|at| hash_of(&at)),
        // The devices without their leases' countdowns: a lease taken or ended is a change, a second passing isn't.
        Target::Devices => {
            let mut rows = passive_call(backend, "devices", json!({})).ok()?;
            for lease in rows.as_array_mut().into_iter().flatten().filter_map(|r| r.get_mut("lease")?.as_object_mut()) {
                lease.remove("expires_in_s");
            }
            Some(hash_of(&rows.to_string()))
        }
        other => fetch(backend, other, uri).ok().map(|contents| hash_of(&Value::Array(contents).to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::fake::Fake;

    #[test]
    fn the_logs_window_is_short_enough_for_the_stream_to_answer_every_read_of_a_subscription() {
        // The stream answers a window only after running that long, and a just-booted device's
        // ring holds half a minute: a subscription reading once a second falls back to `log show`
        // for every read of a window near that.
        let seconds: u64 = LOG_WINDOW.strip_suffix('s').and_then(|n| n.parse().ok()).expect("a window in seconds");
        assert!((1..=5).contains(&seconds), "{LOG_WINDOW}");
    }

    /// A real PNG of `width` x `height`, base64, as `screenshot` answers it.
    fn png(width: u32, height: u32) -> String {
        use base64::Engine as _;
        let frame = sim_core::frame::Frame { width, height, rgba: vec![0x40; width as usize * height as usize * 4] };
        base64::engine::general_purpose::STANDARD.encode(sim_core::frame::encode_png(&frame).expect("png"))
    }

    const IPHONE: &str = "0000AAAA-BBBB-CCCC-DDDD-EEEEFFFF0000";

    #[test]
    fn uris_round_trip_and_junk_is_refused() {
        for (device, leaf, target) in [
            ("phone", "", Target::Device("phone".into())),
            (IPHONE, "screenshot", Target::Screenshot(IPHONE.into())),
            (IPHONE, "screen", Target::Screen(IPHONE.into())),
            ("My Phone/2", "logs", Target::Logs("My Phone/2".into())),
            ("é", "apps", Target::Apps("é".into())),
            ("phone", "processes", Target::Processes("phone".into())),
            ("phone", "tree", Target::Tree("phone".into())),
            ("phone", "failures", Target::Failures("phone".into())),
            ("phone", "perf", Target::Perf("phone".into())),
            ("phone", "incidents", Target::Incidents("phone".into())),
        ] {
            let uri = device_uri(device, leaf);
            assert!(!uri[SCHEME.len()..].contains(' ') && uri.matches('/').count() == 3 + usize::from(!leaf.is_empty()), "{uri}");
            assert_eq!(parse(&uri), Some(target), "{uri}");
        }
        let prefs = |store: Option<&str>| Target::Prefs {
            device: "p".into(),
            bundle_id: "com.example.app".into(),
            store: store.map(str::to_owned),
        };
        assert_eq!(
            parse("simee://devices/p/sdk-events/com.example.app"),
            Some(Target::SdkEvents { device: "p".into(), bundle_id: "com.example.app".into() })
        );
        assert_eq!(parse("simee://devices/p/sdk-events"), None);
        let app = Target::App { device: "My Phone".into(), bundle_id: "com.example.app".into() };
        assert_eq!(app.uri(), "simee://devices/My%20Phone/apps/com.example.app");
        assert_eq!(parse(&app.uri()), Some(app));
        assert_eq!(parse("simee://devices/p/sdk-events/a/b"), None);
        assert_eq!(parse("simee://devices/p/prefs/com.example.app"), Some(prefs(None)));
        assert_eq!(parse("simee://devices/p/prefs/com.example.app/group%2Fa%20b"), Some(prefs(Some("group/a b"))));
        // The singular spelling is the same resource.
        assert_eq!(parse("simee://device/p"), Some(Target::Device("p".into())));
        assert_eq!(parse("simee://device/p/screen"), Some(Target::Screen("p".into())));
        assert_eq!(parse("simee://device/p/prefs/com.example.app"), Some(prefs(None)));
        assert_eq!(parse(DEVICES), Some(Target::Devices));
        assert_eq!(parse(RUNTIMES), Some(Target::Runtimes));
        assert_eq!(parse(DEVICE_TYPES), Some(Target::DeviceTypes));
        assert_eq!(parse(FORM_FACTORS), Some(Target::FormFactors));
        assert_eq!(parse(CAMERA_SOURCES), Some(Target::CameraSources));
        assert_eq!(parse(LINKS), Some(Target::Links));
        assert_eq!(parse("simee://devices/My%20Watch/links"), Some(Target::DeviceLinks("My Watch".into())));
        assert_eq!(device_uri("My Watch", "links"), "simee://devices/My%20Watch/links");
        assert_eq!(parse("simee://devices/w/links/x"), None);
        assert_eq!(parse(app::URI), Some(Target::View));
        for junk in [
            "",
            "simee://",
            "simee://devices/",
            "simee://device/",
            "simee://devices/x/nope",
            "simee://devices/x/logs/more",
            "simee://devices/x/tree/more",
            "simee://devices/x/apps/",
            "simee://devices/x/apps/b/more",
            "simee://devices/x/processes/1",
            "simee://devices/x/prefs",
            "simee://devices/x/prefs/",
            "simee://devices/x/prefs/b/",
            "simee://devices/x/prefs/b/s/more",
            "simee://devices/x/prefs/%zz",
            "simee://devices/%zz",
            "file:///x",
            "simee://other",
        ] {
            assert_eq!(parse(junk), None, "{junk}");
        }
    }

    #[test]
    fn the_prototype_guide_and_every_starter_are_listed_and_read() {
        let fake = Fake::with_devices();
        let all = Toolsets::all();
        let listed = list(&fake, &all);
        let guide = listed.iter().find(|r| r["uri"] == prototype_guide::GUIDE).expect("the guide is listed");
        assert_eq!(guide["mimeType"], "text/markdown");
        let text = read(&fake, &all, prototype_guide::GUIDE).expect("guide").remove(0);
        assert_eq!(text["text"], prototype_guide::guide());
        for s in prototype_guide::STARTERS {
            let uri = prototype_guide::starter_uri(s);
            assert!(listed.iter().any(|r| r["uri"] == uri.as_str()), "{uri} is listed");
            let body = read(&fake, &all, &uri).expect(&uri).remove(0);
            assert_eq!((body["text"].as_str(), body["mimeType"].as_str()), (Some(s.spec), Some("application/json")));
            assert_eq!(spelling(&uri), Some(uri.clone()));
        }
        assert!(parse("simee://prototype/starters/nope").is_none());
        assert!(parse("simee://prototype/starters/chat?x=1").is_none());
        assert!(parse("simee://prototype/guide/more").is_none());
        // They read through the `prototype` tool: a server without it doesn't serve them.
        assert!(canonical(prototype_guide::GUIDE, &all).is_some());
        let core = Toolsets::default();
        let core_list = list(&fake, &core);
        assert!(!core_list.iter().any(|r| r["uri"].as_str().is_some_and(|u| u.starts_with("simee://prototype/"))));
        for uri in [prototype_guide::GUIDE.to_owned(), prototype_guide::starter_uri(&prototype_guide::STARTERS[0])] {
            assert!(canonical(&uri, &core).is_none(), "{uri}");
            assert!(read(&fake, &core, &uri).is_err(), "{uri}");
        }
    }

    /// #4964: an agent that follows the validator's unknown icon error finds the names.
    #[test]
    fn the_icon_lookup_an_unknown_icon_error_names_is_served() {
        let (fake, all) = (Fake::with_devices(), Toolsets::all());
        let spec = json!({"id": "p", "root": {"type": "icon", "name": "arrow_nowhere"}});
        let error = format!("{:?}", sim_prototype::validate_value(&spec, &sim_prototype::ValidationOptions::default()));
        let named = format!("{}?query=<substring>", prototype_guide::ICONS_ALIAS);
        assert!(error.contains(&named), "{error}");
        let look = |uri: &str| -> Value {
            let c = read(&fake, &all, uri).expect(uri).remove(0);
            assert_eq!((c["uri"].as_str(), c["mimeType"].as_str()), (Some(uri), Some("application/json")));
            serde_json::from_str(c["text"].as_str().expect("text")).expect("JSON")
        };
        let found = look(&named.replace("<substring>", "ARROW_back"));
        assert_eq!((found["query"].as_str(), found["truncated"].as_bool()), (Some("ARROW_back"), Some(false)));
        assert!(found["names"].as_array().is_some_and(|n| n.contains(&json!("arrow_back"))), "{found}");
        assert_eq!(look("simee://prototype/icons?query=arrow%5Fback")["names"], found["names"]);
        let many = look("simee://prototype/icons?query=a");
        assert_eq!((many["names"].as_array().map(Vec::len), many["truncated"].as_bool()), (Some(100), Some(true)));
        assert!(many["total"].as_u64().is_some_and(|n| n > 100));
        for none in ["simee://prototype/icons", "simee://prototype/icons?query=%20"] {
            assert_eq!(look(none)["total"], 0, "{none}");
        }
        assert_eq!(spelling("automobile:prototype/icons?query=home").as_deref(), Some("simee://prototype/icons?query=home"));
        for junk in [
            "simee://prototype/icons/home",
            "automobile:prototype/icons?q=home",
            "simee://prototype/icons?query=a&query=b",
            "automobile:prototype",
        ] {
            assert!(parse(junk).is_none(), "{junk}");
        }
        assert!(read(&fake, &Toolsets::default(), "automobile:prototype/icons?query=home").is_err(), "read through the `prototype` tool");
    }

    #[test]
    fn the_list_has_the_fixed_resources_and_each_devices() {
        let fake = Fake::with_devices();
        let list = list(&fake, &Toolsets::all());
        let uris: Vec<&str> = list.iter().filter_map(|r| r["uri"].as_str()).collect();
        for fixed in [DEVICES, RUNTIMES, DEVICE_TYPES, FORM_FACTORS, CAMERA_SOURCES, LINKS, app::URI] {
            assert!(uris.contains(&fixed), "{fixed}");
        }
        // The booted Android device has them all.
        for leaf in ["", "/screen", "/screenshot", "/tree", "/logs", "/apps", "/processes", "/failures", "/perf"] {
            assert!(uris.contains(&format!("simee://devices/phone{leaf}").as_str()), "{leaf}");
        }
        // The shut-down iPhone: info and apps, but nothing that needs it running.
        assert!(
            uris.contains(&format!("simee://devices/{IPHONE}").as_str())
                && uris.contains(&format!("simee://devices/{IPHONE}/apps").as_str())
        );
        for leaf in ["screen", "screenshot", "tree", "logs", "processes", "failures", "perf"] {
            assert!(!uris.contains(&format!("simee://devices/{IPHONE}/{leaf}").as_str()), "{leaf}");
        }
        assert!(list.iter().all(|r| r["name"].is_string() && r["uri"].is_string()));
        // An emulator that is off has nobody to list its apps; a booted iPhone has them all.
        fake.answer(
            "devices",
            Ok(json!([{"udid": IPHONE, "name": "iPhone 17", "state": "Booted", "platform": "ios"},
            {"udid": "off", "name": "off", "state": "Shutdown", "platform": "android"}])),
        );
        let booted = super::list(&fake, &Toolsets::all());
        let uris: Vec<&str> = booted.iter().filter_map(|r| r["uri"].as_str()).collect();
        assert!(uris.contains(&"simee://devices/off") && !uris.contains(&"simee://devices/off/apps"));
        for leaf in ["", "/screen", "/screenshot", "/tree", "/logs", "/apps", "/processes", "/failures", "/perf"] {
            assert!(uris.contains(&format!("simee://devices/{IPHONE}{leaf}").as_str()), "{leaf}");
        }
        // No devices (or a failing listing) is just the fixed ones: eight, the prototype guide and its starters.
        let none = Fake::default();
        none.answer("devices", Err("boom".into()));
        assert_eq!(super::list(&none, &Toolsets::all()).len(), 8 + 1 + prototype_guide::STARTERS.len());
    }

    #[test]
    fn failures_performance_and_losses_read_through_their_methods() {
        let (fake, all) = (Fake::with_devices(), Toolsets::all());
        fake.answer("crash_reports", Ok(json!((0..30).map(|n| format!("report {n}")).collect::<Vec<_>>())));
        fake.answer("perf_series", Ok(json!({"series": []})));
        fake.answer("device_incidents", Ok(json!({"incidents": []})));
        let body = |leaf: &str| -> Value {
            let c = read(&fake, &all, &device_uri("phone", leaf)).expect(leaf).remove(0);
            serde_json::from_str(c["text"].as_str().expect("text")).expect("JSON")
        };
        let reports = body("failures");
        assert_eq!((reports.as_array().map(Vec::len), &reports[0]), (Some(REPORTS), &json!("report 0")), "the newest");
        assert_eq!((body("perf"), body("incidents")), (json!({"series": []}), json!({"incidents": []})));
        assert_eq!(fake.called("perf_series")[0]["last_s"], 60);
        assert_eq!(fake.called("device_incidents")[0]["device"], "phone");
    }

    /// #5461: a session's URI, and the feed its subscription polls.
    #[test]
    fn sessions_are_read_and_followed() {
        for (uri, target) in [(SESSIONS, Target::Sessions(None)), ("simee://sessions/ses_1", Target::Sessions(Some("ses_1".into())))] {
            assert_eq!((parse(uri).as_ref(), target.uri().as_str()), (Some(&target), uri));
        }
        assert!(parse("simee://sessions/").is_none() && parse("simee://sessions/a/b").is_none());
        let fake = Fake::default();
        fake.answer("sessions", Ok(json!({"sessions": []})));
        read(&fake, &Toolsets::all(), "simee://sessions/ses_1").expect("reads");
        assert_eq!(fake.called("sessions"), [json!({"session": "ses_1"})]);
        fake.answer("session_watch", Ok(json!({"cursor": "s1|7", "events": [{"event": "closed"}]})));
        let one = Target::Sessions(Some("ses_1".into()));
        let polled = cursor_poll(&fake, cursor_feed(&one).expect("a feed"), Some("s1|5")).expect("polled");
        assert_eq!((polled.cursor.as_deref(), polled.changed), (Some("s1|7"), true));
        assert_eq!(fake.called("session_watch"), [json!({"session": "ses_1", "cursor": "s1|5", "wait_ms": 0})]);
    }

    #[test]
    fn templates_cover_the_per_device_resources() {
        let templates = templates(&Toolsets::all());
        let names: Vec<&str> = templates.as_array().expect("array").iter().filter_map(|t| t["name"].as_str()).collect();
        assert_eq!(
            names,
            [
                "device",
                "screen",
                "screenshot",
                "logs",
                "network",
                "network-errors",
                "network-slow",
                "network-stats",
                "apps",
                "app",
                "tree",
                "processes",
                "failures",
                "perf",
                "incidents",
                "session",
                "device-links",
                "prefs",
                "prefs-store",
                "sdk-events",
                "db-query",
                "prototype-icons",
                "prototype-web",
                "prototype-embed",
                "prototype-compose",
                "prototype-swiftui",
                "output"
            ]
        );
        // An output is read by the server that kept it, not from a device.
        for t in templates.as_array().expect("array").iter().filter(|t| t["name"] != "output") {
            let uri = t["uriTemplate"]
                .as_str()
                .expect("template")
                .replace("{device}", "d")
                .replace("{session}", "s")
                .replace("{bundle_id}", "b")
                .replace("{store}", "s")
                .replace("{path}", "p")
                .replace("{?sql,limit}", "?sql=SELECT%201&limit=5")
                .replace("{?query}", "?query=home")
                .replace("{id}", "home")
                .replace("{?device,frame,revision}", "?device=d&frame=pixel-9&revision=2")
                .replace("{?device,revision}", "?device=d&revision=2");
            assert!(parse(&uri).is_some() || crate::outputs::is(&uri), "{uri}");
        }
    }

    #[test]
    fn reading_calls_the_method_and_shapes_the_contents() {
        let fake = Fake::with_devices();
        fake.answer("runtimes", Ok(json!([{"name": "Android 16"}])));
        fake.answer("info", Ok(json!({"udid": "phone", "profile": {}})));
        fake.answer("screenshot", Ok(json!({"width": 2, "height": 1, "png": "iVBOR"})));
        fake.answer("logs", Ok(json!(["line one", "line two"])));
        fake.answer("apps", Ok(json!(["com.example.app"])));
        fake.answer("processes", Ok(json!([{"pid": 1, "path": "/sbin/launchd", "cpu": 0.5}])));
        fake.answer("prefs_read", Ok(json!({"store": "com.example.app", "values": {"theme": {"type": "string", "value": "dark"}}})));
        let read1 = |uri: &str| read(&fake, &Toolsets::all(), uri).expect(uri).remove(0);
        let devices = read1(DEVICES);
        assert_eq!(devices["mimeType"], "application/json");
        assert!(devices["text"].as_str().is_some_and(|t| t.contains("iPhone 17")));
        assert!(read1(RUNTIMES)["text"].as_str().is_some_and(|t| t.contains("Android 16")));
        assert_eq!(fake.called("info").len(), 0);
        let info = read1("simee://devices/phone");
        assert!(info["text"].as_str().is_some_and(|t| t.contains("profile")));
        // Every read of a device is passive: it never unparks one (#653).
        assert_eq!(fake.called("info"), [json!({"device": "phone", sim_api::PASSIVE: true})]);
        // The full-size screenshot passes the API's bytes through untouched.
        assert_eq!(
            read1("simee://devices/phone/screenshot"),
            json!({"uri": "simee://devices/phone/screenshot", "mimeType": "image/png", "blob": "iVBOR"})
        );
        assert_eq!(read1("simee://devices/phone/logs")["text"], "line one\nline two");
        // Through the device's log stream, so a poll doesn't spawn a `log show` each time.
        assert_eq!(fake.called("logs"), [json!({"device": "phone", "last": "5s", "stream": true, sim_api::PASSIVE: true})]);
        assert!(read1("simee://devices/phone/apps")["text"].as_str().is_some_and(|t| t.contains("com.example.app")));
        let procs = read1("simee://devices/phone/processes");
        assert!(procs["text"].as_str().is_some_and(|t| t.contains("/sbin/launchd")) && procs["mimeType"] == "application/json");
        assert_eq!(fake.called("processes"), [json!({"device": "phone", sim_api::PASSIVE: true})]);
        let prefs = read1("simee://devices/phone/prefs/com.example.app");
        assert!(prefs["text"].as_str().is_some_and(|t| t.contains("\"theme\"")));
        read1("simee://devices/phone/prefs/com.example.app/group.x");
        assert_eq!(
            fake.called("prefs_read"),
            [
                json!({"device": "phone", "bundle_id": "com.example.app", "fresh": true, sim_api::PASSIVE: true}),
                json!({"device": "phone", "bundle_id": "com.example.app", "fresh": true, "store": "group.x", sim_api::PASSIVE: true})
            ]
        );
        let page = read1(app::URI);
        assert_eq!((page["mimeType"].clone(), page["uri"].clone()), (json!(app::MIME), json!(app::URI)));
        assert_eq!(read1(FORM_FACTORS)["mimeType"], "application/json");
        assert_eq!(read1(DEVICE_TYPES)["mimeType"], "application/json");
        fake.answer("camera_sources", Ok(json!({"permission": {"status": "authorized"}, "sources": [{"source": "qr:hello"}]})));
        // Links read through `links`: all of them, or one device's (#427).
        fake.answer("links", Ok(json!([{"id": "lnk-00000001", "kind": "watch-phone", "state": "active"}])));
        assert!(read1(LINKS)["text"].as_str().is_some_and(|t| t.contains("lnk-00000001")));
        assert_eq!(read1("simee://devices/wear/links")["uri"], "simee://devices/wear/links");
        assert_eq!(fake.called("links"), [json!({}), json!({"device": "wear", sim_api::PASSIVE: true})]);
        let sources = read1(CAMERA_SOURCES);
        assert_eq!((sources["uri"].clone(), sources["mimeType"].clone()), (json!(CAMERA_SOURCES), json!("application/json")));
        assert!(sources["text"].as_str().is_some_and(|t| t.contains("qr:hello")));
        assert_eq!(fake.called("camera_sources"), [json!({})]);
        // Logs that aren't lines are shown as JSON.
        fake.answer("logs", Ok(json!({"lines": 2})));
        assert!(read1("simee://devices/phone/logs")["text"].as_str().is_some_and(|t| t.contains("\"lines\": 2")));
    }

    #[test]
    fn the_screen_is_agent_sized_and_the_screenshot_is_not() {
        let fake = Fake::with_devices();
        let full = png(1206, 2622);
        fake.answer("screenshot", Ok(json!({"width": 1206, "height": 2622, "png": full})));
        let screen = read(&fake, &Toolsets::all(), "simee://device/phone/screen").expect("screen").remove(0);
        assert_eq!((screen["uri"].clone(), screen["mimeType"].clone()), (json!("simee://device/phone/screen"), json!("image/png")));
        let blob = screen["blob"].as_str().expect("blob");
        assert!(blob.len() < full.len() / 4, "{} bytes of {}", blob.len(), full.len());
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD.decode(blob).expect("base64");
        assert_eq!(sim_core::frame::png_size(&bytes), Some((402, 874)));
        let shot = read(&fake, &Toolsets::all(), "simee://devices/phone/screenshot").expect("screenshot").remove(0);
        assert_eq!(shot["blob"], json!(full));
        let passive = json!({"device": "phone", sim_api::PASSIVE: true});
        assert_eq!(fake.called("screenshot"), [passive.clone(), passive]);
        // Not a PNG: the server's error, not an empty image.
        fake.answer("screenshot", Ok(json!({"png": "iVBOR"})));
        assert_eq!(read(&fake, &Toolsets::all(), "simee://devices/phone/screen").expect_err("garbage").code, INTERNAL_ERROR);
    }

    #[test]
    fn logs_are_the_newest_lines() {
        let fake = Fake::with_devices();
        let lines: Vec<String> = (0..LOG_TAIL_LINES + 50).map(|n| format!("line {n}")).collect();
        fake.answer("logs", Ok(json!(lines)));
        let text =
            read(&fake, &Toolsets::all(), "simee://devices/phone/logs").expect("logs").remove(0)["text"].as_str().expect("text").to_owned();
        let got: Vec<&str> = text.lines().collect();
        assert_eq!((got.len(), got[0], got[got.len() - 1]), (LOG_TAIL_LINES, "line 50", "line 249"));
        // Android's object answer reads the same, from its `lines`.
        fake.answer("logs", Ok(json!({"lines": lines, "buffers": ["main"], "cleared": false, "backend_used": "native"})));
        let object =
            read(&fake, &Toolsets::all(), "simee://devices/phone/logs").expect("logs").remove(0)["text"].as_str().expect("text").to_owned();
        assert_eq!(object, text);
        // A text answer is cut the same way, and a short one is whole.
        fake.answer("logs", Ok(json!("a\nb\nc")));
        assert_eq!(read(&fake, &Toolsets::all(), "simee://devices/phone/logs").expect("logs").remove(0)["text"], "a\nb\nc");
    }

    #[test]
    fn a_resource_that_is_not_there_is_invalid_params_and_other_failures_internal() {
        let fake = Fake::default();
        fake.answer("info", Err("no device matches `ghost`".into()));
        fake.answer("logs", Err("`logs` isn't available on Android devices (it works on iOS)".into()));
        fake.answer("screenshot", Err("phone isn't running; boot it first".into()));
        fake.answer("prefs_read", Err("app preferences (`prefs_*`) are not yet available on Android devices".into()));
        let err = read(&fake, &Toolsets::all(), "simee://devices/ghost").expect_err("missing");
        assert_eq!((err.code, err.message.as_str()), (crate::rpc::INVALID_PARAMS, "Resource not found"));
        assert_eq!(err.data.as_ref().map(|d| d["uri"].clone()), Some(json!("simee://devices/ghost")));
        assert_eq!(read(&fake, &Toolsets::all(), "simee://devices/phone/logs").expect_err("android").code, crate::rpc::INVALID_PARAMS);
        assert_eq!(
            read(&fake, &Toolsets::all(), "simee://devices/phone/prefs/a.b").expect_err("android prefs").code,
            crate::rpc::INVALID_PARAMS
        );
        for leaf in ["screenshot", "screen"] {
            let down = read(&fake, &Toolsets::all(), &format!("simee://devices/phone/{leaf}")).expect_err("stopped");
            assert_eq!((down.code, down.message.as_str()), (INTERNAL_ERROR, "phone isn't running; boot it first"));
        }
        assert_eq!(read(&fake, &Toolsets::all(), "simee://nope").expect_err("not ours").code, crate::rpc::INVALID_PARAMS);
        // A screenshot written to a path has no image to return.
        fake.answer("screenshot", Ok(json!({"path": "/tmp/x.png"})));
        assert_eq!(read(&fake, &Toolsets::all(), "simee://devices/phone/screenshot").expect_err("no png").code, INTERNAL_ERROR);
    }

    #[test]
    fn what_a_subscriber_cares_about_is_what_changes_the_fingerprint() {
        let fake = Fake::with_devices();
        let print = |uri: &str| fingerprint(&fake, uri);
        // Logs: a line aging out of the window is nothing; a new one is something.
        fake.answer("logs", Ok(json!(["a", "b", "c"])));
        let before = print("simee://devices/phone/logs");
        fake.answer("logs", Ok(json!(["b", "c"])));
        assert_eq!(print("simee://devices/phone/logs"), before);
        fake.answer("logs", Ok(json!(["b", "c", "d"])));
        assert_ne!(print("simee://devices/phone/logs"), before);
        // The devices: a lease counting down is nothing; one taken or ended is something.
        let row = |lease: Value| json!([{"udid": "phone", "state": "Booted", "lease": lease}]);
        fake.answer("devices", Ok(row(json!({"owner": "a", "expires_in_s": 30}))));
        let before = print("simee://devices");
        fake.answer("devices", Ok(row(json!({"owner": "a", "expires_in_s": 29}))));
        assert!(before.is_some() && print("simee://devices") == before);
        fake.answer("devices", Ok(row(Value::Null)));
        assert_ne!(print("simee://devices"), before);
        // Processes: busier is nothing; one more, or a different one, is something.
        fake.answer("processes", Ok(json!([{"pid": 1, "path": "/a", "cpu": 1.0, "rss_kb": 10}, {"pid": 2, "path": "/b", "cpu": 2.0}])));
        let before = print("simee://devices/phone/processes");
        fake.answer("processes", Ok(json!([{"pid": 2, "path": "/b", "cpu": 9.0}, {"pid": 1, "path": "/a", "cpu": 0.0, "rss_kb": 99}])));
        assert_eq!(print("simee://devices/phone/processes"), before);
        fake.answer("processes", Ok(json!([{"pid": 1, "path": "/a"}, {"pid": 3, "path": "/b"}])));
        assert_ne!(print("simee://devices/phone/processes"), before);
        // The tree: a later read of the same screen is nothing; a text or a window is something.
        let frame = |seq: u64, label: &str| json!({"seq": seq, "read_ms": seq, "displays": [], "focus": null, "windows": [{"root": {"label": label}}]});
        fake.answer("observe", Ok(frame(1, "Wi-Fi")));
        let before = print("simee://devices/phone/tree");
        fake.answer("observe", Ok(frame(2, "Wi-Fi")));
        assert!(before.is_some() && print("simee://devices/phone/tree") == before);
        fake.answer("observe", Ok(frame(3, "Bluetooth")));
        assert_ne!(print("simee://devices/phone/tree"), before);
        // A screen is the device's frame: the same pixels are the same, and no image is made to say so.
        fake.answer("screenshot", Ok(json!({"hash": "AAAA"})));
        let before = print("simee://devices/phone/screen");
        assert!(before.is_some() && print("simee://devices/phone/screen") == before);
        assert_eq!(print("simee://devices/phone/screenshot"), before);
        assert!(fake.called("screenshot").iter().all(|p| p["format"] == "hash"));
        fake.answer("screenshot", Ok(json!({"hash": "BBBB"})));
        assert_ne!(print("simee://devices/phone/screen"), before);
        // Anything else changes with its bytes; what can't be read has none.
        fake.answer("apps", Ok(json!(["a"])));
        let before = print("simee://devices/phone/apps");
        fake.answer("apps", Ok(json!(["a", "b"])));
        assert_ne!(print("simee://devices/phone/apps"), before);
        fake.answer("apps", Err("gone".into()));
        assert_eq!(print("simee://devices/phone/apps"), None);
        assert_eq!(print("simee://nope"), None);
    }

    #[test]
    fn a_resource_is_served_only_with_the_toolset_of_the_tool_it_reads_through() {
        let fake = Fake::with_devices();
        fake.answer("processes", Ok(json!([{"pid": 1, "path": "/a"}])));
        fake.answer("prefs_read", Ok(json!({"values": {"token": {"type": "string", "value": "secret"}}})));
        fake.answer("camera_sources", Ok(json!({})));
        let core = Toolsets::default();
        let secrets = [format!("simee://devices/{IPHONE}/processes"), "simee://devices/phone/prefs/com.bank.app".to_owned()];
        for uri in secrets.iter().map(String::as_str).chain(["simee://device/phone/prefs/com.bank.app/s", CAMERA_SOURCES, RUNTIMES]) {
            let err = read(&fake, &core, uri).expect_err(uri);
            assert_eq!(err.code, crate::rpc::INVALID_PARAMS, "{uri}");
            assert!(err.message.contains("isn't served here") && err.message.contains("SIMEE_MCP_TOOLSETS=core,"), "{}", err.message);
            assert_eq!(check(uri, &core).expect_err(uri).message, err.message);
            assert_eq!(canonical(uri, &core), None, "{uri}");
        }
        assert_eq!(
            fake.called("processes").len() + fake.called("prefs_read").len() + fake.called("camera_sources").len(),
            0,
            "never called"
        );
        let err = read(&fake, &core, "simee://devices/phone/prefs/b").expect_err("prefs");
        assert_eq!(err.data.as_ref().map(|d| (d["toolset"].clone(), d["tool"].clone())), Some((json!("prefs"), json!("prefs_read"))));
        // What core serves reads, and the toolset that has the rest unlocks it.
        for uri in
            [DEVICES, "simee://devices/phone", "simee://devices/phone/screen", "simee://devices/phone/apps", "simee://devices/phone/logs"]
        {
            assert_eq!(canonical(uri, &core).as_deref(), Some(uri));
        }
        assert!(read(&fake, &Toolsets::parse("core,debug").expect("sets"), &secrets[0]).is_ok());
        assert!(read(&fake, &Toolsets::parse("core,debug").expect("sets"), &secrets[1]).is_err());
        assert!(read(&fake, &Toolsets::parse("core,prefs").expect("sets"), &secrets[1]).is_ok());
        // Nor are they listed or offered as templates.
        let uris =
            |sets: &Toolsets| -> Vec<String> { list(&fake, sets).iter().filter_map(|r| r["uri"].as_str().map(str::to_owned)).collect() };
        fake.answer("devices", Ok(json!([{"udid": IPHONE, "name": "iPhone 17", "state": "Booted", "platform": "ios"}])));
        assert!(!uris(&core).iter().any(|u| u.ends_with("/processes") || u == RUNTIMES || u == CAMERA_SOURCES || u == FORM_FACTORS));
        assert!(uris(&core).contains(&format!("simee://devices/{IPHONE}/logs")));
        assert!(uris(&Toolsets::parse("core,debug").expect("sets")).contains(&format!("simee://devices/{IPHONE}/processes")));
        let names = |sets: &Toolsets| -> Vec<String> {
            templates(sets).as_array().expect("array").iter().filter_map(|t| t["name"].as_str().map(str::to_owned)).collect()
        };
        // `links` is `lifecycle`'s, so a core server serves neither link resource (#427), nor the tree and app details.
        assert_eq!(names(&core), ["device", "screen", "screenshot", "logs", "apps", "output"]);
        assert_eq!(names(&Toolsets::all()).len(), 27);
        // A database query reads through `db_query`, the `files` toolset's.
        let db = "simee://devices/phone/db/com.a/data%2Fuser%2F0%2Fcom.a%2Fdatabases%2Fn.db";
        assert!(read(&fake, &core, db).is_err() && canonical(db, &core).is_none());
        assert!(names(&Toolsets::parse("core,files").expect("sets")).contains(&"db-query".to_owned()));
        assert!(!uris(&core).iter().any(|u| u == LINKS));
        assert!(uris(&Toolsets::parse("core,lifecycle").expect("sets")).iter().any(|u| u == LINKS));
        // Without `devices` no device is named at all, and the device calls aren't made.
        let none = Fake::with_devices();
        let blind = Toolsets::parse("debug").expect("sets");
        assert!(list(&none, &blind).iter().all(|r| r["uri"].as_str().is_some_and(|u| !u.contains("/devices/"))));
        assert!(none.called("devices").is_empty());
    }

    const DB_PATH: &str = "data/user/0/com.a/databases/n.db";

    #[test]
    fn a_database_query_uri_round_trips_and_junk_is_refused() {
        let q = |sql: Option<&str>, limit: Option<u64>| {
            Target::Db(DbQuery {
                device: "phone".into(),
                bundle_id: "com.a".into(),
                path: DB_PATH.into(),
                sql: sql.map(str::to_owned),
                limit,
            })
        };
        let one = "simee://devices/phone/db/com.a/data%2Fuser%2F0%2Fcom.a%2Fdatabases%2Fn.db";
        assert_eq!(parse(one), Some(q(None, None)));
        assert_eq!(parse(one).map(|t| t.uri()).as_deref(), Some(one));
        // The path's own segments, and the singular spelling, are the same resource.
        assert_eq!(spelling(&format!("simee://device/phone/db/com.a/{DB_PATH}")).as_deref(), Some(one));
        let sql = "SELECT count(*) AS n FROM t WHERE a + 1 > 2";
        let full = Target::uri(&q(Some(sql), Some(20)));
        assert_eq!(full, format!("{one}?sql=SELECT%20count%28%2A%29%20AS%20n%20FROM%20t%20WHERE%20a%20%2B%201%20%3E%202&limit=20"));
        assert_eq!(parse(&full), Some(q(Some(sql), Some(20))));
        // Either order, and `+` is a plus sign.
        assert_eq!(parse(&format!("{one}?limit=3&sql=a+b")), Some(q(Some("a+b"), Some(3))));
        assert_eq!(parse(&format!("{one}?sql=")), Some(q(None, None)), "an empty sql is the schema");
        for junk in [
            format!("{one}?limit=0"),
            format!("{one}?limit=x"),
            format!("{one}?sql=a&sql=b"),
            format!("{one}?other=1"),
            format!("{one}?sql=%ZZ"),
            "simee://devices/phone/db/com.a".to_owned(),
            "simee://devices/phone/db/com.a/".to_owned(),
            "simee://devices/phone/apps?sql=x".to_owned(),
            "simee://devices/phone/prefs/com.a?sql=x".to_owned(),
        ] {
            assert_eq!(parse(&junk), None, "{junk}");
        }
    }

    #[test]
    fn a_database_query_reads_db_query_and_changes_with_its_rows_not_its_token() {
        let fake = Fake::with_devices();
        let uri = format!("simee://devices/phone/db/com.a/data%2Fuser%2F0%2Fcom.a%2Fdatabases%2Fn.db?sql={}", encode("SELECT n FROM t"));
        fake.answer("db_query", Ok(json!({"columns": ["n"], "rows": [[1]], "row_count": 1, "truncated": false, "token": "v1-a"})));
        let contents = read(&fake, &Toolsets::all(), &uri).expect("read");
        assert_eq!(contents[0]["mimeType"], "application/json");
        assert!(contents[0]["text"].as_str().is_some_and(|t| t.contains("\"token\": \"v1-a\"")), "{contents:?}");
        let called = fake.called("db_query");
        assert_eq!(
            called[0],
            json!({"device": "phone", "bundle_id": "com.a", "path": DB_PATH, "sql": "SELECT n FROM t", sim_api::PASSIVE: true})
        );
        // The schema when no sql is given, and a limit passed on.
        let schema = parse("simee://devices/phone/db/com.a/n.db?limit=7").expect("uri");
        let Target::Db(schema) = schema else { panic!("a database") };
        assert_eq!(
            schema.params(Some("v1-a")),
            json!({"device": "phone", "bundle_id": "com.a", "path": "n.db",
            "sql": DB_SCHEMA_SQL, "limit": 7, "if_changed": "v1-a"})
        );

        let Some(Target::Db(q)) = parse(&uri) else { panic!("a database") };
        let first = db_poll(&fake, &q, None).expect("read");
        let DbPoll::Read { print, token } = first else { panic!("a read") };
        assert_eq!(token.as_deref(), Some("v1-a"));
        // A new token over the same rows: the same print.
        fake.answer("db_query", Ok(json!({"columns": ["n"], "rows": [[1]], "row_count": 1, "truncated": false, "token": "v1-b"})));
        assert_eq!(db_poll(&fake, &q, Some("v1-a")), Some(DbPoll::Read { print, token: Some("v1-b".into()) }));
        assert_eq!(fake.called("db_query").last().map(|p| p["if_changed"].clone()), Some(json!("v1-a")));
        fake.answer("db_query", Ok(json!({"unchanged": true, "token": "v1-b"})));
        assert_eq!(db_poll(&fake, &q, Some("v1-b")), Some(DbPoll::Unchanged));
        fake.answer("db_query", Err("no such database: databases/n.db".into()));
        assert_eq!(db_poll(&fake, &q, Some("v1-b")), None);
    }

    #[test]
    fn a_devices_network_feed_reads_network_flows_without_bodies_and_changes_with_its_newest_flow() {
        let fake = Fake::with_devices();
        let uri = "simee://devices/phone/network";
        assert_eq!(parse(uri), Some(Target::Network("phone".into())));
        assert_eq!(parse("simee://device/phone/network"), Some(Target::Network("phone".into())));
        assert_eq!(parse("simee://devices/phone/network/more"), None);
        assert_eq!(device_uri("phone", "network"), uri);
        // The read is the flow log as `network_flows` lists it by default: no bodies, no secrets.
        fake.answer("network_flows", Ok(json!([{"seq": 1, "method": "GET", "host": "a.test"}])));
        let read1 = read(&fake, &Toolsets::all(), uri).expect("read").remove(0);
        assert_eq!(read1["mimeType"], "application/json");
        assert!(read1["text"].as_str().is_some_and(|t| t.contains("a.test")));
        assert_eq!(fake.called("network_flows"), [json!({"device": "phone", sim_api::PASSIVE: true})]);
        // A new flow is a change; the same newest flow (a log that only aged) is not.
        let print = || fingerprint(&fake, uri);
        let before = print();
        assert!(before.is_some());
        fake.answer("network_flows", Ok(json!([{"seq": 1, "host": "a.test"}, {"seq": 2, "host": "b.test"}])));
        assert_ne!(print(), before);
        let two = print();
        fake.answer("network_flows", Ok(json!([{"seq": 2, "host": "b.test"}])));
        assert_eq!(print(), two);
        // No proxy yet is a state, not an error.
        fake.answer("network_flows", Err("no shaping proxy for this device".into()));
        assert_eq!(print(), None);
        // It is listed by template and per booted device, and served only with the tool's toolset.
        assert!(templates(&Toolsets::all()).as_array().expect("array").iter().any(|t| t["name"] == "network"));
        assert!(list(&fake, &Toolsets::all()).iter().any(|r| r["uri"] == uri));
        let core = Toolsets::default();
        assert_eq!(canonical(uri, &core).is_some(), core.contains("network_flows"));
    }

    fn at(seq: u64, proxy_id: u64) -> Cursor {
        Cursor { seq, proxy_id }
    }

    fn flow(seq: u64, proxy_id: u64) -> Value {
        json!({"seq": seq, "proxy_id": proxy_id})
    }

    #[test]
    fn a_part_of_the_feed_polls_only_its_own_requests() {
        for (uri, target, params) in [
            (
                "simee://devices/phone/network/errors",
                Target::NetworkPart("phone".into(), Part::Errors),
                json!({"device": "phone", "status": "failed"}),
            ),
            (
                "simee://devices/phone/network/slow",
                Target::NetworkPart("phone".into(), Part::Slow),
                json!({"device": "phone", "min_ms": 2000}),
            ),
        ] {
            assert_eq!((parse(uri), target.uri()), (Some(target.clone()), uri.to_owned()));
            let Target::NetworkPart(_, part) = target else { unreachable!() };
            assert_eq!(Part::params(Some(part), "phone"), params);
        }
        assert_eq!(parse("simee://devices/phone/network/stats"), Some(Target::NetworkStats("phone".into())));
        assert_eq!(parse("simee://devices/phone/network/other"), None);
        let flow = |seq: u64, proxy: u64| json!({"seq": seq, "proxy_id": proxy});
        let fake = Fake::default();
        let poll = |cursor| network_poll(&fake, "phone", Some(Part::Errors), cursor);
        fake.answer("network_flows", Ok(json!([flow(3, 7)])));
        let (seen, change) = poll(None).expect("read");
        assert_eq!((seen.seq, change), (3, Change::None));
        assert_eq!(fake.called("network_flows")[0]["status"], "failed");
        // Nothing more failed, and the proxy is the same one.
        fake.answer("network_flows", Ok(json!([])));
        fake.answer_with_param("network_flows", "seq", Ok(json!([flow(3, 7)])));
        assert_eq!(poll(Some(seen)), Some((seen, Change::None)));
        fake.answer("network_flows", Ok(json!([flow(9, 7)])));
        assert_eq!(poll(Some(seen)).map(|(c, change)| (c.seq, change)), Some((9, Change::Newer)));
    }

    #[test]
    fn a_network_poll_reports_only_flows_past_its_cursor() {
        let fake = Fake::with_devices();
        fake.answer("network_flows", Ok(json!([flow(3, 7), flow(5, 7)])));
        assert_eq!(network_poll(&fake, "phone", None, None), Some((at(5, 7), Change::None)));
        assert_eq!(network_poll(&fake, "phone", None, Some(at(5, 7))), Some((at(5, 7), Change::None)));
        assert_eq!(network_poll(&fake, "phone", None, Some(at(3, 7))), Some((at(5, 7), Change::Newer)));
        fake.answer("network_flows", Ok(json!([])));
        assert_eq!(network_poll(&fake, "phone", None, None), Some((Cursor::default(), Change::None)));
        fake.answer_with_param("network_flows", "seq", Ok(json!([flow(5, 7)])));
        assert_eq!(network_poll(&fake, "phone", None, Some(at(5, 7))), Some((at(5, 7), Change::None)));
        fake.answer("network_flows", Err("no shaping proxy for this device".into()));
        assert_eq!(network_poll(&fake, "phone", None, Some(at(5, 7))), None);
        let asked = fake.called("network_flows");
        assert_eq!(asked[1]["since"], 5);
        assert!(asked[0].get("since").is_none());
    }

    #[test]
    fn a_network_poll_treats_a_new_proxy_instance_as_a_restart() {
        let fake = Fake::with_devices();
        // The restarted proxy logged 2 flows: numbers are back at 1, 2, below the cursor 5, and
        // flow 5 doesn't exist.
        fake.answer("network_flows", Ok(json!([flow(1, 8), flow(2, 8)])));
        fake.answer_with_param("network_flows", "since", Ok(json!([])));
        fake.answer_with_param("network_flows", "seq", Ok(json!([])));
        assert_eq!(network_poll(&fake, "phone", None, Some(at(5, 7))), Some((at(2, 8), Change::Reset)));
        // As many flows as the cursor: flow 1 exists, but from another instance.
        fake.answer("network_flows", Ok(json!([flow(1, 8)])));
        fake.answer_with_param("network_flows", "seq", Ok(json!([flow(1, 8)])));
        assert_eq!(network_poll(&fake, "phone", None, Some(at(1, 7))), Some((at(1, 8), Change::Reset)));
        // More flows than the cursor: `since` returns them, and they name the new instance.
        fake.answer_with_param("network_flows", "since", Ok(json!([flow(3, 8), flow(4, 8)])));
        assert_eq!(network_poll(&fake, "phone", None, Some(at(2, 7))), Some((at(4, 8), Change::Reset)));
        // A restart with nothing logged yet resets the cursor and reports no change.
        let empty = Fake::with_devices();
        empty.answer("network_flows", Ok(json!([])));
        assert_eq!(network_poll(&empty, "phone", None, Some(at(5, 7))), Some((Cursor::default(), Change::None)));
        // Flow 5 still exists from the same instance and nothing came after it: the cursor stays.
        empty.answer_with_param("network_flows", "seq", Ok(json!([flow(5, 7)])));
        assert_eq!(network_poll(&empty, "phone", None, Some(at(5, 7))), Some((at(5, 7), Change::None)));
    }

    /// A long request began before the cursor's request and ended after it: it is logged with a
    /// higher `seq` and an earlier start. The proxy is the same, so this is no reset.
    #[test]
    fn a_long_request_past_the_cursor_is_not_a_reset() {
        let fake = Fake::with_devices();
        fake.answer("network_flows", Ok(json!([{"seq": 6, "proxy_id": 7, "started_ms": 10}])));
        fake.answer_with_param("network_flows", "seq", Ok(json!([{"seq": 5, "proxy_id": 7, "started_ms": 50}])));
        assert_eq!(network_poll(&fake, "phone", None, Some(at(5, 7))), Some((at(6, 7), Change::Newer)));
    }

    /// The proxy restarted and logged past the 500-flow log, so its oldest flow is numbered past
    /// the cursor and started later: start times call that an aged-out log. Its instance differs.
    #[test]
    fn a_restart_whose_log_rolled_past_the_cursor_is_a_reset() {
        let fake = Fake::with_devices();
        fake.answer("network_flows", Ok(json!([flow(600, 8), flow(1100, 8)])));
        fake.answer_with_param("network_flows", "seq", Ok(json!([])));
        assert_eq!(network_poll(&fake, "phone", None, Some(at(5, 7))), Some((at(1100, 8), Change::Reset)));
    }

    #[test]
    fn a_network_poll_tells_a_cursor_that_aged_out_of_the_log_from_a_restart() {
        let fake = Fake::with_devices();
        // Heavy traffic: the log now holds 40..=60, so the cursor's flow 5 is gone, but the
        // instance is the same. Not a reset.
        fake.answer("network_flows", Ok(json!([flow(40, 7), flow(60, 7)])));
        fake.answer_with_param("network_flows", "seq", Ok(json!([])));
        assert_eq!(network_poll(&fake, "phone", None, Some(at(5, 7))), Some((at(60, 7), Change::Newer)));
        // Aged out with nothing after it: the cursor stays.
        fake.answer_with_param("network_flows", "since", Ok(json!([])));
        fake.answer("network_flows", Ok(json!([flow(3, 7)])));
        assert_eq!(network_poll(&fake, "phone", None, Some(at(5, 7))), Some((at(5, 7), Change::None)));
        // A proxy with no instance id is judged by the number alone, with no extra read.
        let plain = Fake::with_devices();
        plain.answer("network_flows", Ok(json!([{"seq": 4}])));
        assert_eq!(network_poll(&plain, "phone", None, Some(at(2, 0))), Some((at(4, 0), Change::Newer)));
        assert_eq!(plain.called("network_flows").len(), 1);
    }

    #[test]
    fn a_network_poll_with_nothing_seen_asks_nothing_more_when_the_log_is_empty() {
        let fake = Fake::with_devices();
        fake.answer("network_flows", Ok(json!([])));
        assert_eq!(network_poll(&fake, "phone", None, Some(Cursor::default())), Some((Cursor::default(), Change::None)));
        assert_eq!(fake.called("network_flows").len(), 1);
    }

    #[test]
    fn every_spelling_of_a_resource_has_one_canonical_form() {
        let all = Toolsets::all();
        assert_eq!(canonical("simee://device/My%20Phone/screen", &all).as_deref(), Some("simee://devices/My%20Phone/screen"));
        assert_eq!(canonical("simee://devices/My%20Phone/screen", &all).as_deref(), Some("simee://devices/My%20Phone/screen"));
        assert_eq!(canonical("simee://devices/%41/prefs/a%2Eb/g%2Fx", &all).as_deref(), Some("simee://devices/A/prefs/a.b/g%2Fx"));
        for uri in [DEVICES, RUNTIMES, CAMERA_SOURCES, app::URI, "simee://devices/x/processes", "simee://devices/x/prefs/b"] {
            assert_eq!(spelling(uri).as_deref(), Some(uri));
        }
        assert_eq!(spelling("simee://nope"), None);
    }
}
