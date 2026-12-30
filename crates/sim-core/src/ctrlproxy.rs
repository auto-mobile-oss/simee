//! CtrlProxy's WebSocket protocol, as pure logic: the request envelope, the replies and push events
//! that come back, and which message types exist (`spec`, generated from the Kotlin protocol module by `scripts/gen-ctrlproxy-spec.py`).
//!
//! A request is a JSON object with a `type`, an optional `requestId` and the type's own fields;
//! a reply echoes the `requestId`. The transport lives in `sim-android`'s `ctrlproxy`.
//! `ios` is the iOS runner on a simulator (#2458): its `.xctestrun`, environment, `/health` and record.

use serde_json::{Map, Value};

pub mod android;
pub mod artifact;
pub mod gesture;
pub mod ime;
pub mod ios;
pub mod ios_launch;
mod ios_spec;
pub mod ios_wire;
pub mod runner_artifact;
mod spec;

pub use spec::{REQUESTS, RESPONSES};

/// The device-side port CtrlProxy listens on (`WebSocketServer`'s default), path [`PATH`].
pub const DEFAULT_PORT: u16 = 8765;

/// The WebSocket path CtrlProxy serves.
pub const PATH: &str = "/ws";

/// The JSON type a required field must have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Str,
    Int,
    Num,
    Bool,
    Array,
    Object,
    /// Any JSON value, `null` included: a nullable Kotlin parameter without a default (present, maybe
    /// `null`), a Kotlin `String` with a custom serializer (`perfTiming`, an interaction's
    /// `event`) travels as an embedded object, and an enum or class from another file as its own shape.
    Any,
}

impl Kind {
    fn matches(self, v: &Value) -> bool {
        match self {
            Kind::Str => v.is_string(),
            Kind::Int => v.is_i64() || v.is_u64(),
            Kind::Num => v.is_number(),
            Kind::Bool => v.is_boolean(),
            Kind::Array => v.is_array(),
            Kind::Object => v.is_object(),
            Kind::Any => true,
        }
    }
}

/// One message type and the fields its Kotlin class declares without a default.
#[derive(Debug, PartialEq, Eq)]
pub struct MessageSpec {
    pub name: &'static str,
    /// Carries a `requestId` (every request does; a response only when it answers one).
    pub correlated: bool,
    pub required: &'static [(&'static str, Kind)],
}

impl MessageSpec {
    fn check(&self, fields: &Map<String, Value>) -> Result<(), ProtocolError> {
        for &(name, kind) in self.required {
            match fields.get(name) {
                None => return Err(ProtocolError::MissingField { message: self.name.into(), field: name }),
                Some(v) if !kind.matches(v) => return Err(ProtocolError::WrongType { message: self.name.into(), field: name, want: kind }),
                Some(_) => {}
            }
        }
        Ok(())
    }
}

/// The spec of request type `name`.
pub fn request_spec(name: &str) -> Option<&'static MessageSpec> {
    REQUESTS.iter().find(|s| s.name == name)
}

/// The spec of response or event type `name`.
pub fn response_spec(name: &str) -> Option<&'static MessageSpec> {
    RESPONSES.iter().find(|s| s.name == name)
}

/// A message that can't be built or understood.
#[derive(Debug, PartialEq, Eq)]
pub enum ProtocolError {
    UnknownRequest(String),
    MissingField {
        message: String,
        field: &'static str,
    },
    WrongType {
        message: String,
        field: &'static str,
        want: Kind,
    },
    /// Not JSON, not an object, or no string `type`.
    Malformed(String),
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtocolError::UnknownRequest(t) => write!(f, "`{t}` is not a CtrlProxy request type"),
            ProtocolError::MissingField { message, field } => write!(f, "`{message}` needs the field `{field}`"),
            ProtocolError::WrongType { message, field, want } => write!(f, "`{message}`'s field `{field}` must be {want:?}"),
            ProtocolError::Malformed(why) => write!(f, "malformed CtrlProxy message: {why}"),
        }
    }
}

impl std::error::Error for ProtocolError {}

/// A request: its type, an optional id and its fields. `Request::new` checks the type and the
/// required fields, so what [`Request::encode`] returns is what the service decodes.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub kind: &'static str,
    pub request_id: Option<String>,
    pub fields: Map<String, Value>,
}

impl Request {
    /// A request of type `kind` with `fields` (a JSON object; anything else is no fields).
    pub fn new(kind: &str, fields: Value) -> Result<Request, ProtocolError> {
        let spec = request_spec(kind).ok_or_else(|| ProtocolError::UnknownRequest(kind.into()))?;
        let fields = match fields {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        spec.check(&fields)?;
        let request_id = fields.get("requestId").and_then(Value::as_str).map(str::to_owned);
        let mut fields = fields;
        fields.remove("requestId");
        fields.remove("type");
        Ok(Request { kind: spec.name, request_id, fields })
    }

    /// The same request with correlation id `id`.
    pub fn with_id(mut self, id: impl Into<String>) -> Request {
        self.request_id = Some(id.into());
        self
    }

    /// The JSON text of the request.
    pub fn encode(&self) -> String {
        let mut m = Map::new();
        m.insert("type".into(), Value::from(self.kind));
        if let Some(id) = &self.request_id {
            m.insert("requestId".into(), Value::from(id.as_str()));
        }
        for (k, v) in &self.fields {
            m.insert(k.clone(), v.clone());
        }
        Value::Object(m).to_string()
    }

    /// Reads a request back from its JSON text (the other half of a round trip).
    pub fn decode(text: &str) -> Result<Request, ProtocolError> {
        let (kind, fields) = split(text)?;
        Request::new(&kind, Value::Object(fields))
    }
}

/// Whether the response or event in `text` has the fields its Kotlin class requires. A type this
/// build doesn't know passes.
pub fn check_response(text: &str) -> Result<(), ProtocolError> {
    let (kind, body) = split(text)?;
    response_spec(&kind).map_or(Ok(()), |spec| spec.check(&body))
}

/// A message from CtrlProxy.
#[derive(Clone, Debug, PartialEq)]
pub enum Incoming {
    /// Sent once on connect: the connection id and the request types this build understands.
    Connected { id: i64, supported_commands: Vec<String> },
    /// The protocol-boundary error: a request that failed to decode or a handler that threw.
    Error { request_id: Option<String>, error: String },
    /// Any other message, a reply when `request_id` is set, otherwise a push event.
    Message { kind: String, request_id: Option<String>, body: Map<String, Value> },
}

impl Incoming {
    /// Parses one text frame. Types this client doesn't know still parse as [`Incoming::Message`],
    /// and so does a known type missing a field (see [`check_response`]): a newer or older APK's
    /// message never fails the call that is waiting on another reply. Only a frame that isn't a JSON
    /// object with a string `type` is an error.
    pub fn parse(text: &str) -> Result<Incoming, ProtocolError> {
        let (kind, mut body) = split(text)?;
        // `prototype_request` and its cancel are the device's own requests to the host: their id is
        // the device's, and matches no call made here.
        let own = kind.starts_with("prototype_request");
        let request_id = body.get("requestId").and_then(Value::as_str).filter(|_| !own).map(str::to_owned);
        Ok(match kind.as_str() {
            "connected" => Incoming::Connected {
                id: body.get("id").and_then(Value::as_i64).unwrap_or_default(),
                supported_commands: body
                    .get("supportedCommands")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                    .unwrap_or_default(),
            },
            "error" => Incoming::Error { request_id, error: body.get("error").and_then(Value::as_str).unwrap_or_default().to_owned() },
            _ => {
                body.remove("type");
                Incoming::Message { kind, request_id, body }
            }
        })
    }

    /// The `requestId` this message answers, if it answers one.
    pub fn request_id(&self) -> Option<&str> {
        match self {
            Incoming::Error { request_id, .. } | Incoming::Message { request_id, .. } => request_id.as_deref(),
            Incoming::Connected { .. } => None,
        }
    }

    /// The failure a reply reports: an `error` message, or a result with `success: false`.
    pub fn failure(&self) -> Option<String> {
        match self {
            Incoming::Error { error, .. } => Some(error.clone()),
            Incoming::Message { body, .. } if body.get("success") == Some(&Value::Bool(false)) => {
                Some(body.get("error").and_then(Value::as_str).unwrap_or("the request failed").to_owned())
            }
            _ => None,
        }
    }
}

fn split(text: &str) -> Result<(String, Map<String, Value>), ProtocolError> {
    let Value::Object(mut m) = serde_json::from_str(text).map_err(|e| ProtocolError::Malformed(e.to_string()))? else {
        return Err(ProtocolError::Malformed("not a JSON object".into()));
    };
    match m.get("type").and_then(Value::as_str).map(str::to_owned) {
        Some(t) => {
            m.remove("type");
            Ok((t, m))
        }
        None => Err(ProtocolError::Malformed("no string `type`".into())),
    }
}

#[cfg(test)]
mod tests;
