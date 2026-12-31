//! The platform root blocks, ported from AutoMobile's `prototypePlatform.ts` `ROOT_BLOCK_CHECKS`
//! in its order: realtime `channels` (`prototypeChannels.ts`, with `prototypeRequest.ts`'s URL,
//! header and `statusKey` rules), the `auth`, `commerce`, secure storage, `location`, `sensors`
//! and `notifications` blocks, `media` and its queues (`prototypeMedia.ts`,
//! `prototypeMediaQueue.ts`), `videoPlayer`, `map`, `webView`, captions
//! (`prototypeMediaCaptions.ts`), `castButton` and `cameraPreview` nodes, then `requires`.
//!
//! Object members are visited in this crate's key order (serde_json's sorted map) where AutoMobile
//! uses insertion order; it sorts channel ids and header names itself. A literal URL is checked
//! against the WHATWG URL host rules `new URL` applies to `http` and `https` (empty host, port
//! range, forbidden host code points, IPv4 numbers, IPv6 literals); international domain names are
//! accepted without IDNA mapping.

use crate::contract::{Rule, contract};
use crate::json::{cmp_utf16, key_path};
use crate::pointer::{is_data_pointer, pointer_tokens, resolve_pointer};
use crate::semantic::walk_nodes;
use crate::validate::{Failure, check_value, fail};
use serde_json::{Map, Value};

type Raw = Map<String, Value>;

fn record(value: Option<&Value>) -> Option<&Raw> {
    value.and_then(Value::as_object)
}

fn list(value: Option<&Value>) -> &[Value] {
    value.and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()
}

/// What the spec's `requires` declares.
struct Requires<'a> {
    platform: Option<&'a [Value]>,
    permissions: &'a [Value],
}

impl<'a> Requires<'a> {
    fn of(spec: &'a Raw) -> Self {
        let requires = record(spec.get("requires"));
        let field = |name: &str| requires.and_then(|r| r.get(name)).and_then(Value::as_array).map(Vec::as_slice);
        Requires { platform: field("platform"), permissions: field("permissions").unwrap_or_default() }
    }

    fn module(&self, name: &str) -> bool {
        self.platform.unwrap_or_default().iter().any(|m| m.as_str() == Some(name))
    }

    fn permission(&self, name: &str) -> bool {
        self.permissions.iter().any(|p| record(Some(p)).and_then(|p| p.get("name")).and_then(Value::as_str) == Some(name))
    }
}

/// JavaScript's `typeof` for a member that may be missing.
fn type_of(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::String(_)) => "string",
        Some(Value::Number(_)) => "number",
        Some(Value::Bool(_)) => "boolean",
        Some(_) => "object",
    }
}

/// Set membership with JavaScript's SameValueZero: primitives by value, objects never equal.
pub(crate) fn same_value(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(Value::Number(x)), Some(Value::Number(y))) => x.as_f64() == y.as_f64(),
        (Some(x @ (Value::Null | Value::Bool(_) | Value::String(_))), Some(y)) => x == y,
        _ => false,
    }
}

/// The first index whose `id` repeats an earlier one.
pub(crate) fn duplicate_id(items: &[Value]) -> Option<usize> {
    let ids: Vec<Option<&Value>> = items.iter().map(|item| record(Some(item)).and_then(|i| i.get("id"))).collect();
    (0..ids.len()).find(|&i| ids[..i].iter().any(|seen| same_value(*seen, ids[i])))
}

fn state_key(text: &str) -> bool {
    contract().pattern_matches("stateKey", text)
}

/// `prototypeDataPathPointer`: the pointer of a `/data/<pointer>` path.
pub(crate) fn data_path_pointer(path: Option<&Value>) -> Option<&str> {
    let text = path?.as_str()?;
    text.strip_prefix("/data").filter(|p| text.starts_with("/data/") && is_data_pointer(p))
}

/// The first root-block error, in AutoMobile's `ROOT_BLOCK_CHECKS` order.
pub(crate) fn root_block_errors(spec: &Value) -> Failure {
    let empty = Raw::new();
    let root = spec.as_object().unwrap_or(&empty);
    channels_error(root)
        .or_else(|| auth_error(root))
        .or_else(|| commerce_error(root))
        .or_else(|| crate::policy::secure_storage_errors(spec))
        .or_else(|| location_error(root))
        .or_else(|| sensors_error(root))
        .or_else(|| notifications_error(root))
        .or_else(|| media_error(root))
        .or_else(|| media_queue_error(root))
        .or_else(|| video_player_error(root, spec))
        .or_else(|| map_error(root, spec))
        .or_else(|| web_view_error(root, spec))
        .or_else(|| media_captions_error(root, spec))
        .or_else(|| cast_button_error(root, spec))
        .or_else(|| camera_preview_error(root, spec))
        .or_else(|| requires_error(root))
}

// Realtime channels (`prototypeChannels.ts`).

fn channels_error(root: &Raw) -> Failure {
    let channels = record(root.get("channels"))?;
    if !Requires::of(root).module("realtime") {
        return Some(fail("channels", "Channels require realtime in requires.platform"));
    }
    let mut ids: Vec<&String> = channels.keys().collect();
    ids.sort_by(|a, b| cmp_utf16(a, b));
    let empty = Raw::new();
    ids.into_iter().find_map(|id| channel_error(record(channels.get(id)).unwrap_or(&empty), &key_path("channels", id), root))
}

fn channel_error(channel: &Raw, at: &str, root: &Raw) -> Failure {
    if let Some(message) = channel_url_error(channel) {
        return Some(fail(format!("{at}.url"), message));
    }
    channel_headers_error(channel, at)
        .or_else(|| channel_protocols_error(channel, at))
        .or_else(|| ["onOpen", "onClose", "onError"].iter().find_map(|name| callback_error(channel.get(*name), &format!("{at}.{name}"))))
        .or_else(|| status_key_error(channel, at, root))
        .or_else(|| reconnect_error(channel, at))
        .or_else(|| routes_error(channel, at))
}

fn is_websocket(channel: &Raw) -> bool {
    channel.get("kind").and_then(Value::as_str) == Some("websocket")
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// `prototypeChannelUrlError`: the request URL rules after mapping `ws`/`wss` to `http`/`https`.
fn channel_url_error(channel: &Raw) -> Option<String> {
    let raw = match channel.get("url") {
        Some(Value::String(text)) => text.clone(),
        Some(other) => crate::json::stringify(other),
        None => "undefined".to_owned(),
    };
    let websocket = is_websocket(channel);
    let ws_scheme = starts_with_ignore_case(&raw, "ws:") || starts_with_ignore_case(&raw, "wss:");
    if websocket && !ws_scheme {
        return Some("A websocket channel url must use ws or wss".into());
    }
    let absolute = ["ws://", "wss://", "http://", "https://"].iter().any(|scheme| starts_with_ignore_case(&raw, scheme));
    if !absolute {
        return Some(match (raw.contains('{'), websocket) {
            (true, true) => "A templated websocket channel url must start with a literal ws:// or wss://".into(),
            (true, false) => "A templated request url must start with a literal http:// or https://".into(),
            (false, true) => "A websocket channel url must be an absolute ws or wss URL".into(),
            (false, false) => "A request url must be an absolute http or https URL".into(),
        });
    }
    let url = if websocket {
        let secure = starts_with_ignore_case(&raw, "wss:");
        let rest = &raw[if secure { 4 } else { 3 }..];
        format!("{}:{rest}", if secure { "https" } else { "http" })
    } else {
        raw
    };
    let error = request_url_error(&url)?;
    Some(if websocket {
        error.replacen("request", "websocket channel", 1).replacen("http or https", "ws or wss", 1).replacen(
            "http:// or https://",
            "ws:// or wss://",
            1,
        )
    } else {
        error.to_owned()
    })
}

/// `prototypeRequestUrlError`.
fn request_url_error(url: &str) -> Option<&'static str> {
    if url.contains('{') {
        let literal = starts_with_ignore_case(url, "http://") || starts_with_ignore_case(url, "https://");
        return (!literal).then_some("A templated request url must start with a literal http:// or https://");
    }
    (!http_url_parses(url)).then_some("A request url must be an absolute http or https URL")
}

/// Whether `new URL(url)` succeeds with an `http:` or `https:` protocol.
fn http_url_parses(url: &str) -> bool {
    let trimmed = url.trim_matches(|c: char| c <= ' ');
    let input: String = trimmed.chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect();
    let Some((scheme, rest)) = input.split_once(':') else { return false };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return false;
    }
    let rest = rest.trim_start_matches(['/', '\\']);
    let authority = rest.split(['/', '\\', '?', '#']).next().unwrap_or_default();
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let (host, port) = if host_port.starts_with('[') {
        let Some(end) = host_port.find(']') else { return false };
        let after = &host_port[end + 1..];
        if !(after.is_empty() || after.starts_with(':')) {
            return false;
        }
        if host_port[1..end].parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        (&host_port[..=end], after.strip_prefix(':'))
    } else {
        match host_port.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (host_port, None),
        }
    };
    let port_ok =
        port.is_none_or(|p| p.is_empty() || (p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u32>().is_ok_and(|n| n <= 65535)));
    port_ok && !host.is_empty() && (host.starts_with('[') || domain_host_valid(host))
}

/// A domain host: no forbidden code point, and a valid IPv4 address when it ends in a number.
fn domain_host_valid(host: &str) -> bool {
    let Some(decoded) = percent_decode(host) else { return false };
    let host = decoded.to_lowercase();
    let forbidden = |c: char| c <= ' ' || c == '\u{7f}' || "#%/:<>?@[\\]^|".contains(c);
    if host.is_empty() || host.chars().any(forbidden) {
        return false;
    }
    let mut labels: Vec<&str> = host.split('.').collect();
    if labels.len() > 1 && labels.last() == Some(&"") {
        labels.pop();
    }
    let last = labels.last().copied().unwrap_or_default();
    let numeric = !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit());
    let hex = last.strip_prefix("0x").is_some_and(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
    !(numeric || hex) || ipv4_valid(&labels)
}

pub(crate) fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        if bytes[i] == b'%'
            && let (Some(Some(high)), Some(Some(low))) = (bytes.get(i + 1).map(|b| hex(*b)), bytes.get(i + 2).map(|b| hex(*b)))
        {
            out.push((high * 16 + low) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// The WHATWG IPv4 parser: up to four decimal, octal or hex parts, the last filling the rest.
fn ipv4_valid(labels: &[&str]) -> bool {
    if labels.is_empty() || labels.len() > 4 {
        return false;
    }
    let mut numbers = Vec::with_capacity(labels.len());
    for label in labels {
        let lower = label.to_ascii_lowercase();
        let (digits, radix) = if let Some(h) = lower.strip_prefix("0x") {
            (h, 16)
        } else if lower.len() > 1 && lower.starts_with('0') {
            (&lower[1..], 8)
        } else {
            (lower.as_str(), 10)
        };
        if label.is_empty() {
            return false;
        }
        // `from_str_radix` takes a leading `+`; the URL parser takes only the radix's digits.
        if !digits.chars().all(|c| c.is_digit(radix)) {
            return false;
        }
        let number = if digits.is_empty() { Some(0) } else { u64::from_str_radix(digits, radix).ok() };
        let Some(number) = number else { return false };
        numbers.push(number);
    }
    let (last, rest) = numbers.split_last().expect("one part");
    rest.iter().all(|n| *n <= 255) && *last < 256u64.pow(5 - u32::try_from(numbers.len()).unwrap_or(4))
}

const FORBIDDEN_HEADERS: [&str; 11] =
    ["host", "connection", "upgrade", "transfer-encoding", "content-length", "te", "trailer", "keep-alive", "cookie", "origin", "expect"];

fn header_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn channel_headers_error(channel: &Raw, at: &str) -> Failure {
    let empty = Raw::new();
    let headers = record(channel.get("headers")).unwrap_or(&empty);
    let mut names: Vec<&String> = headers.keys().collect();
    names.sort_by(|a, b| cmp_utf16(a, b));
    let base = format!("{at}.headers");
    if let Some(name) = names.iter().find(|name| {
        let lower = name.to_lowercase();
        lower.starts_with("sec-websocket-") || lower == "last-event-id"
    }) {
        return Some(fail(key_path(&base, name), "Forbidden channel header"));
    }
    // `prototypeRequestEntryError` for headers.
    let mut seen: Vec<String> = Vec::new();
    for name in names {
        let path = key_path(&base, name);
        let lower = name.to_lowercase();
        if FORBIDDEN_HEADERS.contains(&lower.as_str()) || lower.starts_with("proxy-") {
            return Some(fail(path, "Forbidden request header"));
        }
        if !header_name(name) {
            return Some(fail(path, "Invalid header name"));
        }
        if seen.contains(&lower) {
            return Some(fail(path, "Duplicate header name (names are case-insensitive)"));
        }
        seen.push(lower);
        let value = &headers[name.as_str()];
        let literal = value.as_object().and_then(|v| v.get("value"));
        let text = value.as_str().or_else(|| literal.and_then(Value::as_str));
        if text.is_some_and(|t| t.contains(['\r', '\n'])) {
            return Some(fail(path, "CR/LF in header value"));
        }
        if value.as_object().is_some_and(|v| v.contains_key("value"))
            && !matches!(literal, Some(Value::String(_) | Value::Number(_) | Value::Bool(_)))
        {
            return Some(fail(format!("{path}.value"), "A header or query literal must be a string, number or boolean"));
        }
    }
    None
}

fn channel_protocols_error(channel: &Raw, at: &str) -> Failure {
    let protocols = channel.get("protocols")?;
    let path = format!("{at}.protocols");
    if !is_websocket(channel) {
        return Some(fail(path, "protocols are only available for websocket channels"));
    }
    let protocols: Vec<&str> = list(Some(protocols)).iter().filter_map(Value::as_str).collect();
    let token = |p: &str| (1..=64).contains(&crate::json::utf16_len(p)) && header_name(p);
    let unique = protocols.iter().enumerate().all(|(i, p)| !protocols[..i].contains(p));
    (!unique || !protocols.iter().all(|p| token(p))).then(|| fail(path, "protocols must be unique RFC 7230 tokens of 1 to 64 characters"))
}

const CALLBACK_REFUSED: [&str; 7] = ["request", "push", "replace", "pop", "popToRoot", "dismiss", "setPage"];

fn callback_error(value: Option<&Value>, path: &str) -> Failure {
    let actions = value?.as_array()?;
    let empty = Raw::new();
    for (index, raw) in actions.iter().enumerate() {
        let action = raw.as_object().unwrap_or(&empty);
        let at = format!("{path}[{index}]");
        let kind = action.get("type").and_then(Value::as_str);
        let platform = kind == Some("platform");
        if kind.is_some_and(|k| CALLBACK_REFUSED.contains(&k))
            || (platform && action.get("call").and_then(Value::as_str) == Some("realtime.connect"))
        {
            let field = if platform { "call" } else { "type" };
            return Some(fail(format!("{at}.{field}"), "Channel callbacks cannot request, navigate or connect"));
        }
        if let Some(error) =
            ["actions", "onSuccess", "onError"].iter().find_map(|key| callback_error(action.get(*key), &format!("{at}.{key}")))
        {
            return Some(error);
        }
    }
    None
}

/// `prototypeRequestStatusKeyError` for a channel, which it checks as a request.
fn status_key_error(channel: &Raw, at: &str, root: &Raw) -> Failure {
    let key = channel.get("statusKey")?.as_str()?;
    let path = format!("{at}.statusKey");
    match record(root.get("state")).and_then(|state| state.get(key)) {
        None => Some(fail(path, "statusKey must name a declared state key")),
        Some(value) => (!value.is_string()).then(|| fail(path, "statusKey requires a string state key")),
    }
}

fn reconnect_error(channel: &Raw, at: &str) -> Failure {
    let reconnect = record(channel.get("reconnect"))?;
    let number = |name: &str| reconnect.get(name).and_then(Value::as_f64).unwrap_or(f64::NAN);
    (number("initialDelayMs") > number("maxDelayMs"))
        .then(|| fail(format!("{at}.reconnect.initialDelayMs"), "initialDelayMs must not exceed maxDelayMs"))
}

const ROUTE_ACTIONS: [&str; 9] =
    ["setState", "toggle", "increment", "decrement", "setData", "appendData", "prependData", "upsertData", "removeData"];

fn routes_error(channel: &Raw, at: &str) -> Failure {
    let sse = channel.get("kind").and_then(Value::as_str) == Some("sse");
    for (index, route) in list(channel.get("routes")).iter().enumerate() {
        let route = route.as_object();
        let path = format!("{at}.routes[{index}]");
        if !sse && record(route.and_then(|r| r.get("when"))).is_some_and(|w| w.contains_key("event")) {
            return Some(fail(format!("{path}.when.event"), "Event name matchers are only available for sse channels"));
        }
        for (action_index, action) in list(route.and_then(|r| r.get("actions"))).iter().enumerate() {
            let kind = action.get("type").and_then(Value::as_str).unwrap_or_default();
            if !ROUTE_ACTIONS.contains(&kind) {
                return Some(fail(format!("{path}.actions[{action_index}].type"), "Channel routes only allow state and data actions"));
            }
        }
    }
    None
}

// The auth, commerce, location, sensors and notifications blocks.

fn auth_error(root: &Raw) -> Failure {
    let auth = record(root.get("auth"))?;
    if !Requires::of(root).module("auth") {
        return Some(fail("auth", "The auth block requires auth in requires.platform"));
    }
    if let Some(index) = duplicate_id(list(auth.get("accounts"))) {
        return Some(fail(format!("auth.accounts[{index}].id"), "Duplicate account id"));
    }
    auth_provider_error(auth)
}

/// What an `oauth` provider names and the fake one must not.
const OAUTH_FIELDS: [&str; 5] = ["authorizationEndpoint", "tokenEndpoint", "clientId", "scopes", "tokenAudience"];

/// The fake provider lists accounts and names no server; `oauth` names a server and lists no accounts (#4094).
fn auth_provider_error(auth: &Raw) -> Failure {
    let fail_at = |field: &str, message: &str| Some(fail(format!("auth.{field}"), message));
    if auth.get("provider").and_then(Value::as_str) == Some("oauth") {
        if auth.contains_key("accounts") {
            return fail_at("accounts", "The oauth provider lists no accounts");
        }
        let missing = ["authorizationEndpoint", "tokenEndpoint", "clientId", "tokenAudience"].into_iter().find(|f| !auth.contains_key(*f));
        return missing.and_then(|f| fail_at(f, &format!("The oauth provider needs {f}")));
    }
    if !auth.contains_key("accounts") {
        return fail_at("accounts", "The fake provider needs accounts");
    }
    OAUTH_FIELDS.into_iter().find(|f| auth.contains_key(*f)).and_then(|f| fail_at(f, &format!("{f} is only for the oauth provider")))
}

fn commerce_error(root: &Raw) -> Failure {
    let commerce = record(root.get("commerce"))?;
    if !Requires::of(root).module("commerce") {
        return Some(fail("commerce", "The commerce block requires commerce in requires.platform"));
    }
    let products = list(commerce.get("products"));
    let empty = Raw::new();
    for (index, entry) in products.iter().enumerate() {
        let product = entry.as_object().unwrap_or(&empty);
        let at = format!("commerce.products[{index}]");
        if duplicate_id(&products[..=index]) == Some(index) {
            return Some(fail(format!("{at}.id"), "Duplicate product id"));
        }
        let period = ["period", "trialPeriod"].into_iter().find(|field| product.contains_key(*field));
        if let Some(period) = period
            && product.get("kind").and_then(Value::as_str) != Some("subscription")
        {
            return Some(fail(format!("{at}.{period}"), "Only a subscription has a period"));
        }
    }
    None
}

fn location_error(root: &Raw) -> Failure {
    record(root.get("location"))?;
    let requires = Requires::of(root);
    if !requires.module("location") {
        return Some(fail("location", "The location block requires location in requires.platform"));
    }
    (!requires.permission("location")).then(|| fail("location", "The location block requires permission location in requires.permissions"))
}

fn sensors_error(root: &Raw) -> Failure {
    let sensors = record(root.get("sensors"))?;
    let requires = Requires::of(root);
    if !requires.module("sensors") {
        return Some(fail("sensors", "The sensors block requires sensors in requires.platform"));
    }
    (sensors.contains_key("steps") && !requires.permission("motion"))
        .then(|| fail("sensors.steps", "steps requires permission motion in requires.permissions"))
}

fn notifications_error(root: &Raw) -> Failure {
    let block = record(root.get("notifications"))?;
    if !Requires::of(root).module("notifications") {
        return Some(fail("notifications", "The notifications block requires notifications in requires.platform"));
    }
    duplicate_id(list(block.get("channels"))).map(|index| fail(format!("notifications.channels[{index}].id"), "Duplicate channel id"))
}

// Media players, queues, video players, cast buttons and captions.

fn players(root: &Raw) -> Option<&Raw> {
    record(record(root.get("media")).and_then(|m| m.get("players")))
}

fn media_error(root: &Raw) -> Failure {
    record(root.get("media"))?;
    (!Requires::of(root).module("media")).then(|| fail("media", "Media players require media in requires.platform"))
}

/// Walks a `/data` array a `queue` or caption `data` path names, checking each item against a
/// contract definition; `item` adds the per-item rule.
fn data_array_error(
    root: &Raw,
    path_value: Option<&Value>,
    path: &str,
    message: &str,
    definition: &str,
    mut item: impl FnMut(&Value, &str) -> Failure,
) -> Failure {
    let pointer = data_path_pointer(path_value);
    let items = pointer.and_then(|p| resolve_pointer(root.get("data").unwrap_or(&Value::Null), p)).and_then(Value::as_array);
    let (Some(pointer), Some(items)) = (pointer, items) else {
        return Some(fail(path, message));
    };
    let base = pointer_tokens(pointer).iter().fold("data".to_owned(), |path, token| key_path(&path, token));
    let rule = Rule::parse(&serde_json::json!({"kind": "ref", "name": definition}));
    items.iter().enumerate().find_map(|(index, value)| {
        let at = format!("{base}[{index}]");
        check_value(value, &rule, &at).or_else(|| item(value, &at))
    })
}

fn media_queue_error(root: &Raw) -> Failure {
    let empty = Raw::new();
    for (id, raw) in players(root).into_iter().flatten() {
        let player = raw.as_object().unwrap_or(&empty);
        let path = key_path("media.players", id);
        if player.contains_key("source") == player.contains_key("queue") {
            return Some(fail(path, "A media player needs exactly one of source or queue"));
        }
        if player.contains_key("queue") {
            let mut seen: Vec<Option<Value>> = Vec::new();
            let error = data_array_error(
                root,
                player.get("queue"),
                &format!("{path}.queue"),
                "queue must point to a /data array",
                "mediaQueueItem",
                |item, at| {
                    let id = item.get("id");
                    if seen.iter().any(|s| same_value(s.as_ref(), id)) {
                        return Some(fail(format!("{at}.id"), "Duplicate queue item id"));
                    }
                    seen.push(id.cloned());
                    None
                },
            );
            if error.is_some() {
                return error;
            }
        }
    }
    None
}

fn nodes_of<'a>(root: &'a Value, kind: &str) -> Vec<(&'a Raw, String)> {
    walk_nodes(root).into_iter().filter(|(node, _)| node.get("type").and_then(Value::as_str) == Some(kind)).collect()
}

fn video_player_error(root: &Raw, spec: &Value) -> Failure {
    let declared: Vec<&String> = players(root).map(|p| p.keys().collect()).unwrap_or_default();
    let media = Requires::of(root).module("media");
    let state = record(root.get("state"));
    for (node, path) in nodes_of(spec, "videoPlayer") {
        if !media {
            return Some(fail(path, "videoPlayer requires media in requires.platform"));
        }
        if node.contains_key("player") == node.contains_key("source") {
            return Some(fail(path, "A videoPlayer needs exactly one of player or source"));
        }
        if let Some(player) = node.get("player").and_then(Value::as_str)
            && !declared.iter().any(|d| d.as_str() == player)
        {
            return Some(fail(format!("{path}.player"), "Unknown media player"));
        }
        if node.contains_key("source") {
            let Some(id) = node.get("id").and_then(Value::as_str).filter(|id| state_key(id)) else {
                return Some(fail(path, "An inline videoPlayer needs an id that is a state key"));
            };
            if declared.iter().any(|d| d.as_str() == id) {
                return Some(fail(format!("{path}.id"), "An inline videoPlayer id cannot repeat a declared player"));
            }
        }
        if let Some(key) = node.get("positionKey").and_then(Value::as_str)
            && type_of(state.and_then(|s| s.get(key))) != "number"
        {
            return Some(fail(format!("{path}.positionKey"), "positionKey must name a declared number state key"));
        }
        if node.get("autoplay").and_then(Value::as_str) != Some("whenVisible")
            && let Some(field) = ["visibleThreshold", "resumePosition"].into_iter().find(|name| node.contains_key(*name))
        {
            return Some(fail(format!("{path}.{field}"), format!("{field} needs autoplay whenVisible")));
        }
    }
    None
}

/// The first caption rule any `videoPlayer` node breaks, in walk order.
fn media_captions_error(root: &Raw, spec: &Value) -> Failure {
    nodes_of(spec, "videoPlayer")
        .into_iter()
        .filter(|(node, _)| node.get("captions").is_some_and(Value::is_array))
        .find_map(|(node, path)| player_captions_error(root, node, &path))
}

fn player_captions_error(root: &Raw, node: &Raw, path: &str) -> Failure {
    let captions = list(node.get("captions"));
    let empty = Raw::new();
    for (index, raw) in captions.iter().enumerate() {
        let caption = raw.as_object().unwrap_or(&empty);
        let at = format!("{path}.captions[{index}]");
        if caption.get("id").and_then(Value::as_str).is_some_and(|id| id.starts_with("hls:")) {
            return Some(fail(format!("{at}.id"), "Caption ids starting with hls: are reserved"));
        }
        if duplicate_id(&captions[..=index]) == Some(index) {
            return Some(fail(format!("{at}.id"), "Duplicate caption id"));
        }
        let Some(data) = record(caption.get("source")).and_then(|s| s.get("data")) else { continue };
        let error = data_array_error(
            root,
            Some(data),
            &format!("{at}.source.data"),
            "Caption data must point to a /data array",
            "mediaCaptionCue",
            |cue, at| {
                let (start, end) = (cue.get("startMs").and_then(Value::as_f64), cue.get("endMs").and_then(Value::as_f64));
                matches!((start, end), (Some(s), Some(e)) if e <= s)
                    .then(|| fail(format!("{at}.endMs"), "A caption cue must end after it starts"))
            },
        );
        if error.is_some() {
            return error;
        }
    }
    None
}

fn cast_button_error(root: &Raw, spec: &Value) -> Failure {
    let cast = Requires::of(root).module("cast");
    let mut known: Vec<&str> = players(root).map(|p| p.keys().map(String::as_str).collect()).unwrap_or_default();
    let videos = nodes_of(spec, "videoPlayer");
    known.extend(
        videos.iter().filter(|(node, _)| node.contains_key("source")).filter_map(|(node, _)| node.get("id").and_then(Value::as_str)),
    );
    for (node, path) in nodes_of(spec, "castButton") {
        if !cast {
            return Some(fail(path, "castButton requires cast in requires.platform"));
        }
        if let Some(player) = node.get("player").and_then(Value::as_str)
            && !known.contains(&player)
        {
            return Some(fail(format!("{path}.player"), "Unknown media player"));
        }
    }
    None
}

// Map, webView and cameraPreview nodes.

fn map_error(root: &Raw, spec: &Value) -> Failure {
    let requires = Requires::of(root);
    let scope = (requires.module("map"), requires.module("location"), requires.permission("location"));
    nodes_of(spec, "map").into_iter().find_map(|(node, path)| map_node_error(node, &path, scope))
}

fn map_node_error(node: &Raw, path: &str, (map, location, permission): (bool, bool, bool)) -> Failure {
    if !map {
        return Some(fail(path, "map requires map in requires.platform"));
    }
    let shows_location = node.get("showUserLocation") == Some(&Value::Bool(true));
    if shows_location && !location {
        return Some(fail(format!("{path}.showUserLocation"), "showUserLocation requires location in requires.platform"));
    }
    if shows_location && !permission {
        return Some(fail(format!("{path}.showUserLocation"), "showUserLocation requires permission location in requires.permissions"));
    }
    let into = record(node.get("onCameraIdle")).and_then(|idle| idle.get("into"));
    if into.is_some() && data_path_pointer(into).is_none() {
        return Some(fail(format!("{path}.onCameraIdle.into"), "onCameraIdle.into must be a /data/<pointer> path"));
    }
    marker_tap_context_error(node.get("onMarkerTap"), &format!("{path}.onMarkerTap"))
}

fn marker_tap_context_error(actions: Option<&Value>, path: &str) -> Failure {
    let actions = actions?.as_array()?;
    let reserved: Vec<&str> =
        list(contract().raw.pointer("/platformModules/map/events/markerTap/emitContext")).iter().filter_map(Value::as_str).collect();
    for (index, action) in actions.iter().enumerate() {
        let at = format!("{path}[{index}]");
        let context = (action.get("type").and_then(Value::as_str) == Some("emit")).then(|| record(action.get("context"))).flatten();
        if let Some(name) = reserved.iter().find(|name| context.is_some_and(|c| c.contains_key(**name))) {
            return Some(fail(
                format!("{at}.context.{name}"),
                format!("{name} is reserved in an onMarkerTap emit context: the runtime sets it to the tapped marker's id"),
            ));
        }
        if let Some(error) =
            ["onSuccess", "onError", "actions"].iter().find_map(|list| marker_tap_context_error(action.get(*list), &format!("{at}.{list}")))
        {
            return Some(error);
        }
    }
    None
}

/// `localhost`, a `.localhost` name, or a host whose last label a URL parser reads as a number.
fn private_host(host: &str) -> bool {
    let last = &host[host.rfind('.').map_or(0, |i| i + 1)..];
    let numeric = !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit());
    let hex = last.strip_prefix("0x").is_some_and(|h| h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    host == "localhost" || host.ends_with(".localhost") || numeric || hex
}

/// The `https://authority` of a URL whose authority is literal, lowercased, without `:443`.
fn literal_origin(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    if authority.contains('{') {
        return None;
    }
    let lower = authority.to_lowercase();
    Some(format!("https://{}", lower.strip_suffix(":443").unwrap_or(&lower)))
}

const WEB_VIEW_KEYS: [(&str, &str); 3] = [("navigationStateKey", "string"), ("titleKey", "string"), ("canGoBackKey", "boolean")];

fn web_view_error(root: &Raw, spec: &Value) -> Failure {
    let webview = Requires::of(root).module("webview");
    let state = record(root.get("state"));
    nodes_of(spec, "webView").into_iter().find_map(|(node, path)| web_view_node_error(node, &path, webview, state))
}

fn web_view_node_error(node: &Raw, path: &str, webview: bool, state: Option<&Raw>) -> Failure {
    if !webview {
        return Some(fail(path, "webView requires webview in requires.platform"));
    }
    let origins: Vec<String> = list(node.get("allowedOrigins"))
        .iter()
        .map(|origin| origin.as_str().map_or_else(|| crate::json::stringify(origin), str::to_owned))
        .collect();
    let host = |origin: &str| origin.get("https://".len()..).unwrap_or_default().split(':').next().unwrap_or_default().to_owned();
    if let Some(index) = origins.iter().position(|origin| private_host(&host(origin))) {
        return Some(fail(
            format!("{path}.allowedOrigins[{index}]"),
            "allowedOrigins must name a DNS host, not localhost or an IP address",
        ));
    }
    if let Some(origin) = node.get("url").and_then(Value::as_str).and_then(literal_origin)
        && !origins.contains(&origin)
    {
        return Some(fail(format!("{path}.url"), "webView url origin must be one of allowedOrigins"));
    }
    state_keys_error(node, path, state, &WEB_VIEW_KEYS)
}

fn state_keys_error(node: &Raw, path: &str, state: Option<&Raw>, keys: &[(&str, &str)]) -> Failure {
    keys.iter().find_map(|(field, kind)| {
        let key = node.get(*field)?.as_str()?;
        (type_of(state.and_then(|s| s.get(key))) != *kind)
            .then(|| fail(format!("{path}.{field}"), format!("{field} must name a declared {kind} state key")))
    })
}

const CAMERA_KEYS: [(&str, &str); 3] = [("lensKey", "string"), ("flashKey", "string"), ("zoomKey", "number")];

fn camera_preview_error(root: &Raw, spec: &Value) -> Failure {
    let requires = Requires::of(root);
    let state = record(root.get("state"));
    for (index, (node, path)) in nodes_of(spec, "cameraPreview").into_iter().enumerate() {
        if index > 0 {
            return Some(fail(path, "At most one cameraPreview per prototype"));
        }
        if !requires.module("camera") {
            return Some(fail(path, "cameraPreview requires camera in requires.platform"));
        }
        if !requires.permission("camera") {
            return Some(fail(path, "cameraPreview requires permission camera in requires.permissions"));
        }
        if !node.get("id").and_then(Value::as_str).is_some_and(state_key) {
            return Some(fail(path, "A cameraPreview needs an id that is a state key"));
        }
        if let Some(error) = state_keys_error(node, &path, state, &CAMERA_KEYS) {
            return Some(error);
        }
    }
    None
}

// `requires`.

fn requires_error(root: &Raw) -> Failure {
    let requires = Requires::of(root);
    let modules = contract().raw.get("platformModules").and_then(Value::as_object);
    for (index, name) in requires.platform.unwrap_or_default().iter().enumerate() {
        if let Some(name) = name.as_str()
            && !modules.is_some_and(|m| m.contains_key(name))
        {
            return Some(fail(format!("requires.platform[{index}]"), "Unknown platform module"));
        }
    }
    let names: Vec<Option<&Value>> = requires.permissions.iter().map(|p| record(Some(p)).and_then(|p| p.get("name"))).collect();
    (0..names.len())
        .find(|&i| names[..i].iter().any(|seen| same_value(*seen, names[i])))
        .map(|index| fail(format!("requires.permissions[{index}].name"), "Duplicate permission"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_urls_follow_the_whatwg_host_rules() {
        for url in [
            "https://example.com",
            "http://a.b.c:8080/x",
            "https://[::1]/",
            "https:///example.com",
            "https://1.2.3.4",
            "https://0x7f.1",
            "https://u:p@host/",
        ] {
            assert!(http_url_parses(url), "{url}");
        }
        for url in [
            "https://",
            "https://:80",
            "https://a:99999",
            "https://a b",
            "https://1.2.3.256",
            "https://a.1",
            "https://[::1",
            "ftp://x",
            "https://a%zz<",
        ] {
            assert!(!http_url_parses(url), "{url}");
        }
    }

    #[test]
    fn private_hosts_are_localhost_or_numeric() {
        assert!(private_host("localhost") && private_host("a.localhost") && private_host("10.0.0.1") && private_host("x.0x"));
        assert!(!private_host("example.com") && !private_host("0x.example"));
    }
}

#[cfg(test)]
mod auth_tests {
    use serde_json::json;

    /// The contract's fields are the same for both providers, so the rules say which takes which (#4094).
    #[test]
    fn each_provider_takes_its_own_fields() {
        let at = |auth: serde_json::Value| {
            let spec = json!({"id": "a", "window": {"placement": {"type": "fullscreen"}}, "root": {"type": "text", "text": "hi"},
                "requires": {"platform": ["auth"]}, "auth": auth});
            crate::validate_value(&spec, &crate::ValidationOptions::default()).err().map(|e| e.path)
        };
        let id = "https://id.example.test";
        let oauth = json!({"provider": "oauth", "clientId": "a", "authorizationEndpoint": id, "tokenEndpoint": id, "tokenAudience": [id]});
        assert_eq!(at(oauth.clone()), None);
        let with = |key: &str, value: serde_json::Value| {
            let mut auth = oauth.clone();
            auth[key] = value;
            at(auth)
        };
        assert_eq!(with("clientSecret", json!("s")), Some("auth.clientSecret".into()));
        assert_eq!(with("tokenEndpoint", json!("http://id.example.test/token")), Some("auth.tokenEndpoint".into()));
        assert_eq!(with("tokenAudience", json!(["http://10.0.2.2:80"])), Some("auth.tokenAudience[0]".into()));
        let account = json!([{"id": "u", "name": "U", "email": "u@example.test"}]);
        assert_eq!(with("accounts", account.clone()), Some("auth.accounts".into()));
        assert_eq!(at(json!({"provider": "oauth"})), Some("auth.authorizationEndpoint".into()));
        assert_eq!(at(json!({"provider": "fake"})), Some("auth.accounts".into()));
        assert_eq!(at(json!({"provider": "fake", "accounts": account, "clientId": "a"})), Some("auth.clientId".into()));
    }
}
