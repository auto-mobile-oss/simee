//! The spec's platform root blocks (`channels`, `auth`, `commerce`, `location`, `sensors`,
//! `notifications`, `media` with its queues, `videoPlayer`, `map`, `webView`, captions,
//! `castButton`, `cameraPreview` and `requires`), checked in AutoMobile's `ROOT_BLOCK_CHECKS`
//! order with its paths and wording.

use serde_json::{Value, json};
use simee_prototype::{ValidationOptions, validate_value};

fn base(requires: Value, root: Value) -> Value {
    json!({"id": "blocks", "window": {"placement": {"type": "fullscreen"}}, "requires": requires, "root": root})
}

fn with(mut spec: Value, key: &str, value: Value) -> Value {
    spec[key] = value;
    spec
}

fn text() -> Value {
    json!({"type": "text", "text": "Hi"})
}

fn column(children: Value) -> Value {
    json!({"type": "column", "children": children})
}

fn check(spec: &Value) -> Result<(), (String, String)> {
    validate_value(spec, &ValidationOptions::default()).map_err(|e| (e.path, e.message))
}

fn refused(spec: &Value) -> (String, String) {
    check(spec).expect_err("refused")
}

fn err(path: &str, message: &str) -> (String, String) {
    (path.into(), message.into())
}

fn realtime(channel: Value) -> Value {
    let spec = base(json!({"platform": ["realtime"]}), text());
    let spec = with(spec, "state", json!({"status": "idle", "count": 0}));
    with(spec, "channels", json!({"chat": channel}))
}

fn socket(extra: Value) -> Value {
    let mut channel = json!({"kind": "websocket", "url": "wss://chat.example.com/rooms"});
    for (key, value) in extra.as_object().expect("object") {
        channel[key] = value.clone();
    }
    channel
}

#[test]
fn a_valid_channel_is_accepted() {
    let channel = socket(json!({
        "protocols": ["chat.v1"],
        "headers": {"Authorization": "Bearer x", "X-Count": {"value": 3}},
        "statusKey": "status",
        "reconnect": {"maxAttempts": 3, "initialDelayMs": 500, "maxDelayMs": 30000},
        "routes": [{"actions": [{"type": "increment", "key": "count"}]}],
        "onOpen": [{"type": "setState", "key": "status", "value": "open"}]
    }));
    assert_eq!(check(&realtime(channel)), Ok(()));
    let sse = json!({"kind": "sse", "url": "https://feed.example.com/events", "routes": [{"when": {"event": "tick"}, "actions": [{"type": "increment", "key": "count"}]}]});
    assert_eq!(check(&realtime(sse)), Ok(()));
}

#[test]
fn channels_need_realtime_declared() {
    let spec = with(base(json!({"platform": ["haptics"]}), text()), "channels", json!({"chat": socket(json!({}))}));
    assert_eq!(refused(&spec), err("channels", "Channels require realtime in requires.platform"));
}

#[test]
fn a_channel_url_is_an_absolute_url_of_its_kind() {
    let cases = [
        ("websocket", "https://chat.example.com", "A websocket channel url must use ws or wss"),
        ("websocket", "ws:chat.example.com", "A websocket channel url must be an absolute ws or wss URL"),
        ("websocket", "wss:/a.example.com/x", "A websocket channel url must be an absolute ws or wss URL"),
        ("websocket", "wss://", "A websocket channel url must be an absolute ws or wss URL"),
        ("websocket", "wss:\\\\example.com", "A websocket channel url must be an absolute ws or wss URL"),
        ("websocket", "ws:{host}/x", "A templated websocket channel url must start with a literal ws:// or wss://"),
        ("sse", "wss://example.com", "A request url must be an absolute http or https URL"),
        ("sse", "\thttps://example.com", "A request url must be an absolute http or https URL"),
        // A URL parser reads only the radix's digits in an IPv4 part, never a sign.
        ("websocket", "wss://+1.2.3.4/x", "A websocket channel url must be an absolute ws or wss URL"),
        ("websocket", "wss://0x+f.1/x", "A websocket channel url must be an absolute ws or wss URL"),
        ("sse", "https://+1.2.3.4/x", "A request url must be an absolute http or https URL"),
    ];
    for (kind, url, message) in cases {
        let spec = realtime(json!({"kind": kind, "url": url}));
        assert_eq!(refused(&spec), err("channels.chat.url", message), "{kind} {url:?}");
    }
    for url in
        ["wss://chat.example.com:8443/x?y=1", "ws://10.0.2.2/x", "wss://[::1]:9000/", "wss://chat.example.com/{room}", "wss://1.2.3.+4/x"]
    {
        assert_eq!(check(&realtime(socket(json!({"url": url})))), Ok(()), "{url}");
    }
}

#[test]
fn channel_headers_follow_the_request_rules_plus_the_handshake_ones() {
    let cases = [
        (json!({"Sec-WebSocket-Key": "x"}), "channels.chat.headers[\"Sec-WebSocket-Key\"]", "Forbidden channel header"),
        (json!({"Last-Event-ID": "x"}), "channels.chat.headers[\"Last-Event-ID\"]", "Forbidden channel header"),
        (json!({"Host": "x"}), "channels.chat.headers.Host", "Forbidden request header"),
        (json!({"Proxy-X": "x"}), "channels.chat.headers[\"Proxy-X\"]", "Forbidden request header"),
        (json!({"Bad Header": "x"}), "channels.chat.headers[\"Bad Header\"]", "Invalid header name"),
        (json!({"X": "a", "x": "b"}), "channels.chat.headers.x", "Duplicate header name (names are case-insensitive)"),
        (json!({"X": "a\r\nb"}), "channels.chat.headers.X", "CR/LF in header value"),
    ];
    for (headers, path, message) in cases {
        let spec = realtime(socket(json!({"headers": headers})));
        assert_eq!(refused(&spec), err(path, message), "{headers}");
    }
}

#[test]
fn protocols_are_unique_tokens_on_websocket_channels_only() {
    let spec = realtime(json!({"kind": "sse", "url": "https://example.com/e", "protocols": ["a"]}));
    assert_eq!(refused(&spec), err("channels.chat.protocols", "protocols are only available for websocket channels"));
    for protocols in [json!(["a", "a"]), json!(["a,b"]), json!(["a b"])] {
        let spec = realtime(socket(json!({"protocols": protocols})));
        assert_eq!(refused(&spec), err("channels.chat.protocols", "protocols must be unique RFC 7230 tokens of 1 to 64 characters"));
    }
}

#[test]
fn channel_callbacks_cannot_request_navigate_or_connect() {
    let request = json!({"type": "request", "url": "https://example.com"});
    let spec = realtime(socket(json!({"onOpen": [request]})));
    assert_eq!(refused(&spec), err("channels.chat.onOpen[0].type", "Channel callbacks cannot request, navigate or connect"));
    let connect = json!({"type": "platform", "call": "realtime.connect", "args": {"channel": "chat"}});
    let nested = json!({"type": "startTimer", "id": "retry", "afterMs": 100, "actions": [connect]});
    let spec = realtime(socket(json!({"onError": [nested]})));
    assert_eq!(refused(&spec), err("channels.chat.onError[0].actions[0].call", "Channel callbacks cannot request, navigate or connect"));
}

#[test]
fn a_channel_status_key_reconnect_and_routes_are_checked() {
    let spec = realtime(socket(json!({"statusKey": "missing"})));
    assert_eq!(refused(&spec), err("channels.chat.statusKey", "statusKey must name a declared state key"));
    let spec = realtime(socket(json!({"statusKey": "count"})));
    assert_eq!(refused(&spec), err("channels.chat.statusKey", "statusKey requires a string state key"));
    let spec = realtime(socket(json!({"reconnect": {"maxAttempts": 1, "initialDelayMs": 5000, "maxDelayMs": 1000}})));
    assert_eq!(refused(&spec), err("channels.chat.reconnect.initialDelayMs", "initialDelayMs must not exceed maxDelayMs"));
    let routes = json!([{"when": {"event": "tick"}, "actions": [{"type": "increment", "key": "count"}]}]);
    let spec = realtime(socket(json!({"routes": routes})));
    assert_eq!(refused(&spec), err("channels.chat.routes[0].when.event", "Event name matchers are only available for sse channels"));
    let routes = json!([{"actions": [{"type": "emit", "name": "got"}]}]);
    let spec = realtime(socket(json!({"routes": routes})));
    assert_eq!(refused(&spec), err("channels.chat.routes[0].actions[0].type", "Channel routes only allow state and data actions"));
}

#[test]
fn auth_commerce_location_sensors_and_notifications_blocks_need_their_modules() {
    let auth = json!({"provider": "fake", "accounts": [{"id": "u1", "name": "Ada", "email": "ada@example.test"}, {"id": "u1", "name": "Grace", "email": "grace@example.test"}]});
    let spec = with(base(json!({"platform": ["battery"]}), text()), "auth", auth.clone());
    assert_eq!(refused(&spec), err("auth", "The auth block requires auth in requires.platform"));
    let spec = with(base(json!({"platform": ["auth"]}), text()), "auth", auth);
    assert_eq!(refused(&spec), err("auth.accounts[1].id", "Duplicate account id"));

    let price = json!({"amount": "0.99", "currency": "USD"});
    let commerce = json!({"backend": "fake", "products": [
        {"id": "coins", "title": "Coins", "kind": "consumable", "price": price, "period": "P1M"}
    ]});
    let spec = with(base(json!({"platform": ["commerce"]}), text()), "commerce", commerce);
    assert_eq!(refused(&spec), err("commerce.products[0].period", "Only a subscription has a period"));

    let location = json!({"accuracy": "approximate", "minIntervalMs": 5000, "minDistanceM": 25});
    let spec = with(base(json!({"platform": ["location"]}), text()), "location", location);
    assert_eq!(refused(&spec), err("location", "The location block requires permission location in requires.permissions"));

    let spec = with(base(json!({"platform": ["sensors"]}), text()), "sensors", json!({"steps": {}}));
    assert_eq!(refused(&spec), err("sensors.steps", "steps requires permission motion in requires.permissions"));

    let channels = json!({"channels": [{"id": "m", "name": "M", "importance": "high"}, {"id": "m", "name": "N", "importance": "low"}]});
    let spec = with(base(json!({"platform": ["haptics"]}), text()), "notifications", channels.clone());
    assert_eq!(refused(&spec), err("notifications", "The notifications block requires notifications in requires.platform"));
    let spec = with(base(json!({"platform": ["notifications"]}), text()), "notifications", channels);
    assert_eq!(refused(&spec), err("notifications.channels[1].id", "Duplicate channel id"));
}

fn media(players: Value, root: Value) -> Value {
    with(base(json!({"platform": ["media"]}), root), "media", json!({"players": players}))
}

#[test]
fn media_players_and_their_queues() {
    let players = json!({"main": {"kind": "video", "source": {"asset": "trailer"}}});
    let spec = with(base(json!({"platform": ["haptics"]}), text()), "media", json!({"players": players}));
    assert_eq!(refused(&spec), err("media", "Media players require media in requires.platform"));

    let spec = media(json!({"pod": {"kind": "audio"}}), text());
    assert_eq!(refused(&spec), err("media.players.pod", "A media player needs exactly one of source or queue"));
    let spec = media(json!({"pod": {"kind": "audio", "queue": "/data"}}), text());
    assert_eq!(refused(&spec), err("media.players.pod.queue", "queue must point to a /data array"));
    let episodes = json!([{"id": "e1", "title": "One", "source": {"sample": "tone440"}}, {"id": "e1", "title": "Two", "source": {"sample": "silence"}}]);
    let spec = with(media(json!({"pod": {"kind": "audio", "queue": "/data/eps"}}), text()), "data", json!({"eps": episodes}));
    assert_eq!(refused(&spec), err("data.eps[1].id", "Duplicate queue item id"));
}

#[test]
fn video_players_cast_buttons_and_captions() {
    let players = json!({"main": {"kind": "video", "source": {"asset": "trailer"}}});
    let video = |node: Value| media(players.clone(), column(json!([node])));
    let spec = video(json!({"type": "videoPlayer", "player": "other"}));
    assert_eq!(refused(&spec), err("root.children[0].player", "Unknown media player"));
    let spec = video(json!({"type": "videoPlayer", "player": "main", "source": {"sample": "countdown"}}));
    assert_eq!(refused(&spec), err("root.children[0]", "A videoPlayer needs exactly one of player or source"));
    let spec = video(json!({"type": "videoPlayer", "id": "main", "source": {"sample": "countdown"}}));
    assert_eq!(refused(&spec), err("root.children[0].id", "An inline videoPlayer id cannot repeat a declared player"));
    let spec = video(json!({"type": "videoPlayer", "id": "clip", "source": {"sample": "countdown"}, "visibleThreshold": 0.5}));
    assert_eq!(refused(&spec), err("root.children[0].visibleThreshold", "visibleThreshold needs autoplay whenVisible"));

    let captions = json!([{"id": "hls:en", "language": "en", "label": "English", "source": {"asset": "subs"}}]);
    let spec = video(json!({"type": "videoPlayer", "player": "main", "captions": captions}));
    assert_eq!(refused(&spec), err("root.children[0].captions[0].id", "Caption ids starting with hls: are reserved"));
    let captions = json!([{"id": "en", "language": "en", "label": "English", "source": {"data": "/data/cues"}}]);
    let spec = video(json!({"type": "videoPlayer", "player": "main", "captions": captions}));
    let spec = with(spec, "data", json!({"cues": [{"startMs": 10, "endMs": 10, "text": "Hi"}]}));
    assert_eq!(refused(&spec), err("data.cues[0].endMs", "A caption cue must end after it starts"));
    // Every captioned player is checked, not only the first.
    let clean = json!({"type": "videoPlayer", "player": "main", "captions": [{"id": "en", "language": "en", "label": "English", "source": {"asset": "subs"}}]});
    let dup = json!([{"id": "en", "language": "en", "label": "English", "source": {"asset": "subs"}}, {"id": "en", "language": "fr", "label": "French", "source": {"asset": "subs"}}]);
    let spec = media(players.clone(), column(json!([clean, {"type": "videoPlayer", "player": "main", "captions": dup}])));
    assert_eq!(refused(&spec), err("root.children[1].captions[1].id", "Duplicate caption id"));

    let spec = video(json!({"type": "castButton", "player": "main"}));
    assert_eq!(refused(&spec), err("root.children[0]", "castButton requires cast in requires.platform"));
}

#[test]
fn map_web_view_and_camera_preview_nodes() {
    let map = json!({"type": "map", "id": "m", "showUserLocation": true});
    let spec = base(json!({"platform": ["map"]}), column(json!([map])));
    assert_eq!(refused(&spec), err("root.children[0].showUserLocation", "showUserLocation requires location in requires.platform"));
    // Every map is checked: a clean first map does not hide a second that breaks a rule.
    let spec = base(json!({"platform": ["map"]}), column(json!([{"type": "map", "id": "a"}, map])));
    assert_eq!(refused(&spec), err("root.children[1].showUserLocation", "showUserLocation requires location in requires.platform"));

    let web = |node: Value| with(base(json!({"platform": ["webview"]}), column(json!([node]))), "state", json!({"nav": 1}));
    let spec = web(json!({"type": "webView", "id": "w", "url": "https://example.com/a", "allowedOrigins": ["https://10.0.0.1"]}));
    assert_eq!(
        refused(&spec),
        err("root.children[0].allowedOrigins[0]", "allowedOrigins must name a DNS host, not localhost or an IP address")
    );
    let spec = web(json!({"type": "webView", "id": "w", "url": "https://other.example.com/a", "allowedOrigins": ["https://example.com"]}));
    assert_eq!(refused(&spec), err("root.children[0].url", "webView url origin must be one of allowedOrigins"));
    let spec = web(
        json!({"type": "webView", "id": "w", "url": "https://example.com:443/a", "allowedOrigins": ["https://example.com"], "navigationStateKey": "nav"}),
    );
    assert_eq!(refused(&spec), err("root.children[0].navigationStateKey", "navigationStateKey must name a declared string state key"));
    // Every webView is checked, not only the first.
    let clean = json!({"type": "webView", "id": "a", "url": "https://example.com/a", "allowedOrigins": ["https://example.com"]});
    let local = json!({"type": "webView", "id": "b", "url": "https://example.com/b", "allowedOrigins": ["https://localhost"]});
    let spec = with(base(json!({"platform": ["webview"]}), column(json!([clean.clone(), local]))), "state", json!({}));
    assert_eq!(
        refused(&spec),
        err("root.children[1].allowedOrigins[0]", "allowedOrigins must name a DNS host, not localhost or an IP address")
    );
    let other = json!({"type": "webView", "id": "b", "url": "https://other.example.com/b", "allowedOrigins": ["https://example.com"]});
    let spec = with(base(json!({"platform": ["webview"]}), column(json!([clean, other]))), "state", json!({}));
    assert_eq!(refused(&spec), err("root.children[1].url", "webView url origin must be one of allowedOrigins"));

    let camera = |id: &str| json!({"type": "cameraPreview", "id": id});
    let declared = json!({"platform": ["camera"], "permissions": [{"name": "camera", "purpose": "Scan"}]});
    let spec = base(json!({"platform": ["camera"]}), column(json!([camera("vf")])));
    assert_eq!(refused(&spec), err("root.children[0]", "cameraPreview requires permission camera in requires.permissions"));
    let spec = base(declared.clone(), column(json!([camera("vf-1")])));
    assert_eq!(refused(&spec), err("root.children[0]", "A cameraPreview needs an id that is a state key"));
    let spec = base(declared, column(json!([camera("a"), camera("b")])));
    assert_eq!(refused(&spec), err("root.children[1]", "At most one cameraPreview per prototype"));
}

#[test]
fn requires_names_known_modules_and_unique_permissions() {
    let spec = base(json!({"platform": ["nope"]}), text());
    assert_eq!(refused(&spec), err("requires.platform[0]", "Unknown platform module"));
    let spec = base(json!({"permissions": [{"name": "camera", "purpose": "Scan"}, {"name": "camera", "purpose": "Again"}]}), text());
    assert_eq!(refused(&spec), err("requires.permissions[1].name", "Duplicate permission"));
}

#[test]
fn root_blocks_run_in_automobile_order_around_secure_storage() {
    // Channels come before secure storage, which comes before the location block.
    let location = json!({"accuracy": "approximate", "minIntervalMs": 5000, "minDistanceM": 25});
    let storage = json!({"version": 1, "keys": ["state:token"], "secure": ["state:token"]});
    let spec = with(with(base(json!({"platform": ["haptics"]}), text()), "location", location), "storage", storage);
    let spec = with(spec, "state", json!({"token": ""}));
    assert_eq!(refused(&spec), err("storage.secure", "storage.secure requires secureStorage in requires.platform"));
    let spec = with(spec, "channels", json!({"chat": socket(json!({}))}));
    assert_eq!(refused(&spec), err("channels", "Channels require realtime in requires.platform"));
}
