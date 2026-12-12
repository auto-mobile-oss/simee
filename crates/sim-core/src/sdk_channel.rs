//! The AutoMobile SDK channel's wire types (#3322, docs/design/sdk-channel.md): the channel file
//! simee writes into an app's data, the newline-delimited framing, every message, the request kinds
//! with their payload checks, and the decoder for the SDK's event JSON inside `batch`.
//!
//! Pure: no I/O, no clock. The golden lines in `testdata/sdk/` are what the Kotlin and Swift ends
//! read too, so the three implementations can't drift. A `t` this build doesn't know decodes to
//! [`Message::Unknown`], and an event `type` it doesn't know to [`Event::Unknown`]; both keep the
//! original JSON byte for byte and neither is an error.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use serde_json::value::RawValue;

/// The channel's protocol version, the channel file's `v` and `welcome`'s.
pub const VERSION: u32 = 1;
/// The longest line of any message but `res`.
pub const MAX_LINE: usize = 1024 * 1024;
/// The longest `res` line.
pub const MAX_RES_LINE: usize = 4 * 1024 * 1024;
/// Where the channel file lives in an Android app's data directory.
pub const ANDROID_CHANNEL_FILE: &str = "files/simee/sdk-channel.json";
/// Where the channel file lives in an iOS simulator app's data container.
pub const IOS_CHANNEL_FILE: &str = "Library/Application Support/simee/sdk-channel.json";

/// JSON kept exactly as it came (key order, spacing), for what this build doesn't model.
#[derive(Debug, Clone)]
pub struct RawJson(Box<RawValue>);

impl RawJson {
    /// Wrap `text` if it is one JSON value.
    pub fn new(text: &str) -> Result<Self, serde_json::Error> {
        RawValue::from_string(text.to_owned()).map(Self)
    }

    /// The JSON text.
    pub fn get(&self) -> &str {
        self.0.get()
    }

    /// The value, parsed.
    pub fn value(&self) -> Value {
        serde_json::from_str(self.get()).unwrap_or(Value::Null)
    }
}

impl PartialEq for RawJson {
    fn eq(&self, other: &Self) -> bool {
        self.get() == other.get()
    }
}

impl Serialize for RawJson {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

impl<'de> Deserialize<'de> for RawJson {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Box::<RawValue>::deserialize(d).map(Self)
    }
}

// --- the channel file --------------------------------------------------------------------------

/// One place the SDK may dial.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
}

/// `sdk-channel.json`: `{"v":1,"device":..,"token":..,"endpoints":[..]}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelFile {
    pub v: u32,
    pub device: String,
    pub token: String,
    pub endpoints: Vec<Endpoint>,
}

impl ChannelFile {
    /// A version 1 file.
    pub fn new(device: &str, token: &str, endpoints: Vec<Endpoint>) -> Self {
        Self { v: VERSION, device: device.to_owned(), token: token.to_owned(), endpoints }
    }

    /// The file's compact JSON, with no trailing newline.
    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("a channel file is plain data")
    }

    /// Read a file. A newer `v` is refused with its number, not guessed at.
    pub fn parse(text: &str) -> Result<Self, ChannelFileError> {
        #[derive(Deserialize)]
        struct Version {
            v: Option<u32>,
        }
        let version: Version = serde_json::from_str(text).map_err(|e| ChannelFileError::Malformed(e.to_string()))?;
        match version.v {
            Some(VERSION) => {}
            Some(other) => return Err(ChannelFileError::UnsupportedVersion(other)),
            None => return Err(ChannelFileError::Malformed("missing `v`".into())),
        }
        let file: Self = serde_json::from_str(text).map_err(|e| ChannelFileError::Malformed(e.to_string()))?;
        if file.token.is_empty() {
            return Err(ChannelFileError::Malformed("empty `token`".into()));
        }
        if file.endpoints.is_empty() {
            return Err(ChannelFileError::Malformed("no `endpoints`".into()));
        }
        if file.endpoints.iter().any(|e| e.host.is_empty() || e.port == 0) {
            return Err(ChannelFileError::Malformed("an endpoint needs a host and a port".into()));
        }
        Ok(file)
    }
}

/// Why a channel file was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelFileError {
    UnsupportedVersion(u32),
    Malformed(String),
}

impl std::fmt::Display for ChannelFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedVersion(v) => write!(f, "channel file version {v} is not supported (this build speaks version 1)"),
            Self::Malformed(why) => write!(f, "malformed channel file: {why}"),
        }
    }
}

impl std::error::Error for ChannelFileError {}

// --- messages ----------------------------------------------------------------------------------

/// Who the SDK is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdkInfo {
    pub platform: String,
    pub version: String,
}

/// An app's first line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    /// The versions the SDK speaks.
    pub v: Vec<u32>,
    pub token: String,
    pub bundle_id: String,
    pub pid: u32,
    pub process: String,
    pub sdk: SdkInfo,
    /// The capability document, opaque here.
    pub capabilities: Value,
    /// Batches the SDK kept on disk.
    pub pending: u32,
}

fn default_window() -> u32 {
    4
}

fn default_max_requests() -> u32 {
    8
}

/// The host accepts the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub v: u32,
    pub device: String,
    /// Unacked batches allowed.
    #[serde(default = "default_window")]
    pub window: u32,
    #[serde(default = "default_max_requests")]
    pub max_requests: u32,
}

/// `refused`'s reasons.
pub const REFUSED_REASONS: [&str; 4] = ["bad_token", "unknown_bundle", "version", "busy"];

/// A batch's fate. The wire words are the broadcast contract's 1000, 1001 and 1002.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AckResult {
    Accepted,
    QueueFull,
    Invalid,
}

impl AckResult {
    /// `SdkEventBatchBroadcastContract`'s result code.
    pub fn code(self) -> i32 {
        match self {
            Self::Accepted => 1000,
            Self::QueueFull => 1001,
            Self::Invalid => 1002,
        }
    }

    pub fn from_code(code: i32) -> Option<Self> {
        match code {
            1000 => Some(Self::Accepted),
            1001 => Some(Self::QueueFull),
            1002 => Some(Self::Invalid),
            _ => None,
        }
    }
}

/// `res`'s error codes.
pub const ERROR_CODES: [&str; 6] = ["unknown_kind", "not_registered", "invalid_payload", "failed", "busy", "timeout"];

/// A failed request's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResError {
    pub code: String,
    pub message: String,
}

/// One line of the channel. The wire's `t` is the variant's snake_case name.
///
/// Decode with [`Message::decode`]: `Known`'s own `Deserialize` can't carry a `batch`'s raw events.
///
/// Decode with [`Message::decode`]: `Known`'s own `Deserialize` can't carry a `batch`'s raw events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Known {
    Hello(Hello),
    Welcome(Welcome),
    Refused {
        reason: String,
    },
    Batch {
        /// Stable across retries and replay.
        id: String,
        urgent: bool,
        events: Vec<Event>,
    },
    Ack {
        id: String,
        result: AckResult,
    },
    Capabilities {
        capabilities: Value,
    },
    Req {
        id: u64,
        kind: String,
        payload: Value,
        deadline_ms: u64,
    },
    Res {
        id: u64,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<ResError>,
    },
    Ping {
        n: u64,
    },
    Pong {
        n: u64,
    },
    Bye {
        reason: String,
    },
}

/// A decoded line.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    Known(Known),
    /// A `t` this build doesn't know; ignored by a receiver, kept as it came.
    Unknown {
        t: String,
        raw: RawJson,
    },
}

/// The line has no message to decode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineError {
    /// Over the limit: the receiver sends [`LineError::bye`] and closes.
    TooLong {
        limit: usize,
    },
    Malformed(String),
}

impl std::fmt::Display for LineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLong { limit } => write!(f, "line is longer than {limit} bytes"),
            Self::Malformed(why) => write!(f, "malformed line: {why}"),
        }
    }
}

impl std::error::Error for LineError {}

impl LineError {
    /// The `bye` that ends the connection, if this error does.
    pub fn bye(&self) -> Option<Known> {
        match self {
            Self::TooLong { .. } => Some(Known::Bye { reason: "line_too_long".into() }),
            Self::Malformed(_) => None,
        }
    }
}

const KNOWN_TYPES: [&str; 11] = ["hello", "welcome", "refused", "batch", "ack", "capabilities", "req", "res", "ping", "pong", "bye"];

#[derive(Deserialize)]
struct PeekT<'a> {
    #[serde(borrow)]
    t: Option<std::borrow::Cow<'a, str>>,
}

/// Check one line (without its newline) against the limits: 1 MiB, or 4 MiB for a `res`.
pub fn check_line(line: &[u8]) -> Result<(), LineError> {
    if line.len() <= MAX_LINE {
        return Ok(());
    }
    if line.len() <= MAX_RES_LINE
        && let Ok(peek) = serde_json::from_slice::<PeekT>(line)
        && peek.t.as_deref() == Some("res")
    {
        return Ok(());
    }
    Err(LineError::TooLong { limit: if line.len() <= MAX_RES_LINE { MAX_LINE } else { MAX_RES_LINE } })
}

/// What a receive buffer holds.
#[derive(Debug, PartialEq, Eq)]
pub enum Split<'a> {
    /// A whole line (no newline) and what follows it.
    Line(&'a [u8], &'a [u8]),
    /// No newline yet, and room for one.
    Incomplete,
    /// A line over its limit, or an unfinished one already past every limit.
    TooLong(LineError),
}

/// Take the first line off `buf`, checking its length.
pub fn split_line(buf: &[u8]) -> Split<'_> {
    match buf.iter().position(|&b| b == b'\n') {
        Some(end) => match check_line(&buf[..end]) {
            Ok(()) => Split::Line(&buf[..end], &buf[end + 1..]),
            Err(e) => Split::TooLong(e),
        },
        None if buf.len() > MAX_RES_LINE => Split::TooLong(LineError::TooLong { limit: MAX_RES_LINE }),
        None => Split::Incomplete,
    }
}

impl Message {
    /// Decode a line (without its newline), limits included.
    pub fn decode(line: &[u8]) -> Result<Self, LineError> {
        check_line(line)?;
        let text = std::str::from_utf8(line).map_err(|e| LineError::Malformed(e.to_string()))?;
        let peek: PeekT = serde_json::from_str(text).map_err(|e| LineError::Malformed(e.to_string()))?;
        let t = peek.t.ok_or_else(|| LineError::Malformed("missing `t`".into()))?.into_owned();
        if KNOWN_TYPES.contains(&t.as_str()) {
            let known = if t == "batch" {
                // Not through `Known`: its tag buffers the fields, and a buffer can't hold the
                // raw JSON of an event this build doesn't model.
                #[derive(Deserialize)]
                struct Body {
                    id: String,
                    urgent: bool,
                    events: Vec<Event>,
                }
                serde_json::from_str(text).map(|b: Body| Known::Batch { id: b.id, urgent: b.urgent, events: b.events })
            } else {
                serde_json::from_str(text)
            }
            .map_err(|e| LineError::Malformed(format!("`{t}`: {e}")))?;
            return Ok(Self::Known(known));
        }
        let raw = RawJson::new(text).map_err(|e| LineError::Malformed(e.to_string()))?;
        Ok(Self::Unknown { t, raw })
    }

    /// The line's compact JSON, with no newline.
    pub fn encode(&self) -> String {
        match self {
            Self::Known(k) => serde_json::to_string(k).expect("a message is plain data"),
            Self::Unknown { raw, .. } => raw.get().to_owned(),
        }
    }

    /// The line with its newline, ready to write.
    pub fn encode_line(&self) -> String {
        let mut line = self.encode();
        line.push('\n');
        line
    }
}

impl From<Known> for Message {
    fn from(k: Known) -> Self {
        Self::Known(k)
    }
}

// --- the SDK's events ---------------------------------------------------------------------------

/// The device a crash or exception came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub model: String,
    pub manufacturer: String,
    pub os_version: String,
    pub sdk_int: i64,
}

/// The events #2481 serves with a typed model: `protocol/SdkEvent.kt`'s JSON, `type` first,
/// camelCase keys, every field written (`encodeDefaults`, nulls included).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Typed {
    #[serde(rename_all = "camelCase")]
    Navigation {
        timestamp: i64,
        application_id: Option<String>,
        destination: String,
        source: String,
        arguments: Option<BTreeMap<String, String>>,
        metadata: Option<BTreeMap<String, String>>,
    },
    #[serde(rename_all = "camelCase")]
    HandledException {
        timestamp: i64,
        application_id: Option<String>,
        exception_class: String,
        exception_message: Option<String>,
        stack_trace: String,
        custom_message: Option<String>,
        current_screen: Option<String>,
        app_version: Option<String>,
        device_info: Option<DeviceInfo>,
    },
    #[serde(rename_all = "camelCase")]
    NotificationAction { timestamp: i64, application_id: Option<String>, notification_id: String, action_id: String, action_label: String },
    #[serde(rename_all = "camelCase")]
    Crash {
        timestamp: i64,
        application_id: Option<String>,
        exception_class: String,
        exception_message: Option<String>,
        stack_trace: String,
        thread_name: String,
        current_screen: Option<String>,
        app_version: Option<String>,
        device_info: Option<DeviceInfo>,
    },
    #[serde(rename_all = "camelCase")]
    Anr {
        timestamp: i64,
        application_id: Option<String>,
        pid: i64,
        process_name: String,
        importance: String,
        trace: Option<String>,
        reason: String,
        app_version: Option<String>,
        device_info: Option<DeviceInfo>,
    },
}

/// Event types the host reads itself (`network_flows`, `logs`, `frames`, `prefs`, `db`,
/// `app_state`), so #2481 drops them. A host counts them and keeps nothing.
pub const DROPPED_KINDS: [&str; 7] =
    ["network_request", "websocket_frame", "log", "broadcast", "frame_metrics", "storage_changed", "lifecycle"];

/// An event inside `batch`.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Typed(Box<Typed>),
    /// A kind #2481 drops: only its `type` is read. It re-encodes as `{"type":"<kind>"}`.
    Dropped {
        kind: String,
    },
    /// Any other `type` (`interaction`, `hang`, custom events, or one a newer SDK sends), kept
    /// as it came.
    Unknown {
        kind: Option<String>,
        raw: RawJson,
    },
}

impl Event {
    /// The event's `type`.
    pub fn kind(&self) -> Option<&str> {
        match self {
            Self::Typed(t) => Some(match **t {
                Typed::Navigation { .. } => "navigation",
                Typed::HandledException { .. } => "handled_exception",
                Typed::NotificationAction { .. } => "notification_action",
                Typed::Crash { .. } => "crash",
                Typed::Anr { .. } => "anr",
            }),
            Self::Dropped { kind } => Some(kind),
            Self::Unknown { kind, .. } => kind.as_deref(),
        }
    }

    /// Decode one event's JSON.
    pub fn decode(text: &str) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        struct Peek {
            r#type: Option<String>,
        }
        let kind = serde_json::from_str::<Peek>(text).ok().and_then(|p| p.r#type);
        if let Some(k) = &kind {
            if DROPPED_KINDS.contains(&k.as_str()) {
                return Ok(Self::Dropped { kind: k.clone() });
            }
            if matches!(k.as_str(), "navigation" | "handled_exception" | "notification_action" | "crash" | "anr") {
                return serde_json::from_str(text).map(|t| Self::Typed(Box::new(t)));
            }
        }
        Ok(Self::Unknown { kind, raw: RawJson::new(text)? })
    }

    /// The event's compact JSON.
    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("an event is plain data")
    }
}

impl Serialize for Event {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Typed(t) => t.serialize(s),
            Self::Dropped { kind } => {
                #[derive(Serialize)]
                struct Only<'a> {
                    r#type: &'a str,
                }
                Only { r#type: kind }.serialize(s)
            }
            Self::Unknown { raw, .. } => raw.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for Event {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(d)?;
        Self::decode(raw.get()).map_err(serde::de::Error::custom)
    }
}

// --- requests -----------------------------------------------------------------------------------

/// Ids the SDK no longer owns: simee captures, shapes and reads storage from the host.
pub const RESERVED_IDS: [&str; 4] = ["network.capture", "network.control", "storage.read", "storage.mutation"];

/// What `sdk_request` can ask an app for. Closed, except an app's own capability id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestKind {
    Capabilities,
    ScreenIdentity,
    Trigger,
    ObservationSnapshot,
    ObservationAction,
    WebviewSnapshot,
    WebviewAction,
    CarTemplates,
    CarAction,
    AccessibilityFocus,
    AccessibilityMagicTap,
    KeystoreReset,
    /// An app-defined capability id.
    Custom(String),
}

/// Why a kind or its payload was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    BadKind(String),
    Reserved(String),
    NotAnObject { kind: String },
    Field { kind: String, field: &'static str, expected: &'static str },
}

impl std::fmt::Display for RequestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadKind(k) => write!(f, "`{k}` is not a request kind: an app-defined id is 1-128 of a-z, 0-9, `.`, `_`, `-`"),
            Self::Reserved(k) => {
                write!(f, "`{k}` is no longer an SDK feature: simee reads it from the host")
            }
            Self::NotAnObject { kind } => write!(f, "`{kind}` needs an object payload"),
            Self::Field { kind, field, expected } => write!(f, "`{kind}` needs `{field}` ({expected})"),
        }
    }
}

impl std::error::Error for RequestError {}

impl RequestKind {
    /// Parse a wire `kind`.
    pub fn parse(kind: &str) -> Result<Self, RequestError> {
        Ok(match kind {
            "capabilities" => Self::Capabilities,
            "screen_identity" => Self::ScreenIdentity,
            "trigger" => Self::Trigger,
            "observation.snapshot" => Self::ObservationSnapshot,
            "observation.action" => Self::ObservationAction,
            "webview.snapshot" => Self::WebviewSnapshot,
            "webview.action" => Self::WebviewAction,
            "car.templates" => Self::CarTemplates,
            "car.action" => Self::CarAction,
            "accessibility.focus" => Self::AccessibilityFocus,
            "accessibility.magic_tap" => Self::AccessibilityMagicTap,
            "keystore.reset" => Self::KeystoreReset,
            id if RESERVED_IDS.contains(&id) => return Err(RequestError::Reserved(id.into())),
            id if !id.is_empty()
                && id.len() <= 128
                && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)) =>
            {
                Self::Custom(id.into())
            }
            other => return Err(RequestError::BadKind(other.into())),
        })
    }

    /// The wire `kind`.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Capabilities => "capabilities",
            Self::ScreenIdentity => "screen_identity",
            Self::Trigger => "trigger",
            Self::ObservationSnapshot => "observation.snapshot",
            Self::ObservationAction => "observation.action",
            Self::WebviewSnapshot => "webview.snapshot",
            Self::WebviewAction => "webview.action",
            Self::CarTemplates => "car.templates",
            Self::CarAction => "car.action",
            Self::AccessibilityFocus => "accessibility.focus",
            Self::AccessibilityMagicTap => "accessibility.magic_tap",
            Self::KeystoreReset => "keystore.reset",
            Self::Custom(id) => id,
        }
    }

    /// The string fields a payload must carry. Every payload is an object.
    pub fn required_strings(&self) -> &'static [&'static str] {
        match self {
            Self::Trigger => &["trigger"],
            Self::ObservationAction | Self::CarAction => &["action"],
            Self::WebviewSnapshot => &["webview"],
            Self::WebviewAction => &["webview", "action"],
            Self::AccessibilityFocus => &["id"],
            Self::KeystoreReset => &["scope"],
            Self::Capabilities
            | Self::ScreenIdentity
            | Self::ObservationSnapshot
            | Self::CarTemplates
            | Self::AccessibilityMagicTap
            | Self::Custom(_) => &[],
        }
    }

    /// Check a payload's shape before anything is sent.
    pub fn validate(&self, payload: &Value) -> Result<(), RequestError> {
        let kind = self.as_str();
        let Some(map) = payload.as_object() else {
            return Err(RequestError::NotAnObject { kind: kind.into() });
        };
        for field in self.required_strings() {
            if !map.get(*field).is_some_and(|v| v.as_str().is_some_and(|s| !s.is_empty())) {
                return Err(RequestError::Field { kind: kind.into(), field, expected: "a non-empty string" });
            }
        }
        Ok(())
    }
}

/// The longest a request may wait, and how long it waits when it names no deadline.
pub const MAX_DEADLINE_MS: u64 = 30_000;
pub const DEFAULT_DEADLINE_MS: u64 = 5_000;

impl Known {
    /// A `req` whose kind and payload passed [`RequestKind::validate`]; the deadline is clamped
    /// to [`MAX_DEADLINE_MS`] (0 means [`DEFAULT_DEADLINE_MS`]).
    pub fn request(id: u64, kind: &RequestKind, payload: Value, deadline_ms: u64) -> Result<Self, RequestError> {
        kind.validate(&payload)?;
        let deadline_ms = match deadline_ms {
            0 => DEFAULT_DEADLINE_MS,
            n => n.min(MAX_DEADLINE_MS),
        };
        Ok(Self::Req { id, kind: kind.as_str().to_owned(), payload, deadline_ms })
    }
}

pub mod capability;
pub mod conn;
pub mod feed;
pub mod ring;
pub mod view;

#[cfg(test)]
mod tests;
