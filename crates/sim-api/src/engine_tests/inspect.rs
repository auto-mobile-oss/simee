//! `simee-api-engine`'s `inspect::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use serde::{Deserialize, Serialize};
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_api_core::owner_files::write_owner_only;
    pub(super) use sim_api_core::process::alive;
    pub(super) use sim_api_engine::inspect::*;
    pub(super) use sim_netshape::proxy::Proxy;
    pub(super) use std::collections::{HashMap, HashSet};
    pub(super) use std::path::PathBuf;
    pub(super) use std::sync::{Mutex, PoisonError};
}

#[test]
fn body_limits_and_listings() {
    use serde_json::json;
    assert_eq!(sim_api_engine::inspect::body_limit(&json!({})), Ok(1 << 20));
    assert_eq!(sim_api_engine::inspect::body_limit(&json!({"body_limit": 4096})), Ok(4096));
    assert!(sim_api_engine::inspect::body_limit(&json!({"body_limit": 10})).is_err());
    assert!(sim_api_engine::inspect::body_limit(&json!({"body_limit": "big"})).is_err());
    assert_eq!(sim_api_engine::inspect::flows("none-such", &json!({}), "no proxy"), Err("no proxy".into()));
    assert!(
        sim_api_engine::inspect::flows("none-such", &json!({"bodies": true}), "no proxy").expect_err("bodies").contains("reveal: true")
    );
    assert_eq!(sim_api_engine::inspect::state("none-such"), (false, Vec::new()));
    assert!(!sim_api_engine::inspect::stop("none-such"));
    sim_api_engine::inspect::set_owned("k", true);
    assert!(sim_api_engine::inspect::owned("k"));
    sim_api_engine::inspect::set_owned("k", false);
    assert!(!sim_api_engine::inspect::owned("k"));
    assert!(sim_api_engine::inspect::reveals_secrets("network_flows", &json!({"reveal": true})));
    assert!(!sim_api_engine::inspect::reveals_secrets("network_flows", &json!({"reveal": false, "seq": 3})));
    assert!(!sim_api_engine::inspect::reveals_secrets("network_state", &json!({"reveal": true})));
    assert!(sim_api_engine::inspect::reveals_secrets("recording", &json!({"reveal": true})));
    assert!(!sim_api_engine::inspect::reveals_secrets("recording", &json!({"keep": true})));
    assert!(sim_api_engine::inspect::reveals_secrets("network_har", &json!({"bodies": true})));
    assert!(sim_api_engine::inspect::reveals_secrets("network_har", &json!({"reveal": true})));
    assert!(!sim_api_engine::inspect::reveals_secrets("network_har", &json!({"path": "/tmp/x.har", "bodies": false})));
}

/// `network_mock` checks rules, writes them where the proxy follows them, and `network_mocks`
/// lists them; a file the caller keeps works the same, and `[]` clears.
#[test]
fn mock_rules_are_set_listed_and_cleared() {
    use serde_json::json;
    let dir = sim_core::scratch::Scratch::new("sa-inspect-mock");
    std::fs::create_dir_all(&dir).expect("dir");
    let px = sim_netshape::proxy::Proxy::start(dir.join("p.conf")).expect("proxy");
    sim_api_engine::inspect::with_proxies(|m| m.insert("mock-dev".into(), px));
    let err = |p: serde_json::Value| sim_api_engine::inspect::mock("mock-dev", &p, "no proxy").expect_err("refused");
    assert!(err(json!({})).contains("`rules`"));
    assert!(err(json!({"rules": [], "file": "/x"})).contains("not both"));
    assert!(err(json!({"file": "rel.json"})).contains("absolute"));
    assert!(err(json!({"rules": [{"id": "a"}]})).contains("say what it does"));
    assert!(err(json!({"rules": [{"id": "a", "respond": {"body_file": "b.json"}}]})).contains("absolute"));
    assert!(err(json!({"rules": "nope"})).contains("list of mock rules"));
    assert_eq!(sim_api_engine::inspect::mock("none-such", &json!({"rules": []}), "no proxy"), Err("no proxy".into()));
    let rules = json!([{"id": "a", "match": {"path": "/x"}, "respond": {"status": 503}}]);
    let out = sim_api_engine::inspect::mock("mock-dev", &json!({"rules": rules}), "no proxy").expect("set");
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
        sim_api_engine::inspect::mock("mock-dev", &json!({"rules": rules}), "no proxy").expect("again");
        assert_eq!(mode(&file), 0o600);
    }
    let listed = sim_api_engine::inspect::mocks("mock-dev", "no proxy").expect("list");
    assert_eq!(listed["rules"], rules);
    assert!(listed["error"].is_null());
    // A file the caller keeps.
    let own = dir.join("mine.json");
    std::fs::write(&own, json!([{"id": "b", "delay_ms": 5}]).to_string()).expect("write");
    let out = sim_api_engine::inspect::mock("mock-dev", &json!({"file": own}), "no proxy").expect("file");
    assert_eq!(out["rules"], 1);
    assert_eq!(sim_api_engine::inspect::mocks("mock-dev", "no proxy").expect("list")["rules"][0]["id"], "b");
    let out = sim_api_engine::inspect::mock("mock-dev", &json!({"rules": []}), "no proxy").expect("clear");
    assert_eq!((out["rules"].as_u64(), out["file"].is_null()), (Some(0), true));
    assert_eq!(sim_api_engine::inspect::mocks("mock-dev", "no proxy").expect("list")["rules"], json!([]));
    // `expect` is a compare-and-set: a list built from rules the proxy no longer follows is
    // refused and writes nothing, one built from the current rules goes through.
    let seen = sim_api_engine::inspect::mocks("mock-dev", "no proxy").expect("list")["rules"].clone();
    let a = json!({"id": "a", "respond": {"status": 500}});
    sim_api_engine::inspect::mock("mock-dev", &json!({"rules": [a], "expect": seen}), "no proxy").expect("fresh listing");
    let stale = sim_api_engine::inspect::mock("mock-dev", &json!({"rules": [], "expect": seen}), "no proxy").expect_err("stale listing");
    assert!(stale.contains("changed since"), "{stale}");
    assert_eq!(
        sim_api_engine::inspect::mocks("mock-dev", "no proxy").expect("list")["rules"],
        json!([a]),
        "a refused set leaves the rules"
    );
    assert!(err(json!({"expect": []})).contains("goes with `rules`"));
    sim_api_engine::inspect::mock("mock-dev", &json!({"rules": [], "expect": [a]}), "no proxy").expect("clear against what is there");
    // `/dev/zero` as the rules file is refused, not read without end.
    #[cfg(unix)]
    {
        let err = err(json!({"file": "/dev/zero"}));
        assert!(err.contains("not a regular file"), "{err}");
    }
    sim_api_engine::inspect::with_proxies(|m| m.remove("mock-dev"));
}

/// `network_breakpoints` checks and sets rules, `network_paused` lists them with what is held,
/// and `network_release` refuses what it can't name or a malformed edit before it touches a hold.
#[test]
fn breakpoints_are_set_listed_released_and_cleared() {
    use serde_json::json;
    let dir = sim_core::scratch::Scratch::new("sa-inspect-bp");
    std::fs::create_dir_all(&dir).expect("dir");
    let px = sim_netshape::proxy::Proxy::start(dir.join("p.conf")).expect("proxy");
    sim_api_engine::inspect::with_proxies(|m| m.insert("bp-dev".into(), px));
    let err = |p: serde_json::Value| sim_api_engine::inspect::breakpoints("bp-dev", &p, "no proxy").expect_err("refused");
    assert!(err(json!({})).contains("`rules`"));
    assert!(err(json!({"rules": "nope"})).contains("list of breakpoints"));
    assert!(err(json!({"rules": [{"id": "a", "timeout_ms": 0}]})).contains("a hold always ends"));
    assert!(err(json!({"rules": [{"id": "a", "timeout_ms": 999_999}]})).contains("timeout_ms"));
    assert!(err(json!({"rules": [{"id": "a"}, {"id": "a"}]})).contains("unique"));
    assert_eq!(sim_api_engine::inspect::breakpoints("none-such", &json!({"rules": []}), "no proxy"), Err("no proxy".into()));
    let rules = json!([{"id": "pay", "match": {"path": "/pay"}, "on": "response", "timeout_ms": 5000}]);
    let out = sim_api_engine::inspect::breakpoints("bp-dev", &json!({"rules": rules}), "no proxy").expect("set");
    assert_eq!((out["rules"].as_u64(), out["inspecting"].as_bool()), (Some(1), Some(false)));
    assert!(out["note"].as_str().is_some_and(|n| n.contains("network_inspect")));
    let listed = sim_api_engine::inspect::paused("bp-dev", "no proxy").expect("list");
    assert_eq!(listed["paused"], json!([]));
    assert_eq!((listed["breakpoints"][0]["id"].clone(), listed["breakpoints"][0]["timeout_ms"].clone()), (json!("pay"), json!(5000)));
    let release = |p: serde_json::Value| sim_api_engine::inspect::release("bp-dev", &p, "no proxy").expect_err("refused");
    assert!(release(json!({})).contains("id"));
    assert!(release(json!({"id": "p1"})).contains("nothing is held as `p1`"));
    assert!(release(json!({"id": "p1", "edit": {"nope": 1}})).contains("edit must be"));
    let out = sim_api_engine::inspect::breakpoints("bp-dev", &json!({"rules": []}), "no proxy").expect("clear");
    assert_eq!(out["rules"], 0);
    assert_eq!(sim_api_engine::inspect::paused("bp-dev", "no proxy").expect("list")["breakpoints"], json!([]));
    sim_api_engine::inspect::with_proxies(|m| m.remove("bp-dev"));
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
    sim_api_engine::inspect::with_proxies(|m| m.insert("redact".into(), px));
    let listed = sim_api_engine::inspect::flows("redact", &json!({}), "none").expect("list");
    let text = listed.to_string();
    assert!(!text.contains("s3cret") && !text.contains("sid=abc") && !text.contains(r#"\"t\""#), "{text}");
    assert_eq!(listed[0]["request_headers"][0], json!(["Authorization", "[redacted]"]));
    assert_eq!(listed[0]["request_headers"][1], json!(["Accept", "*/*"]));
    let one = sim_api_engine::inspect::flows("redact", &json!({"seq": 1}), "none").expect("one");
    assert!(one[0].get("response_body").is_none() && !one.to_string().contains("s3cret"), "{one}");
    let revealed = sim_api_engine::inspect::flows("redact", &json!({"seq": 1, "reveal": true}), "none").expect("reveal");
    assert_eq!(revealed[0]["request_headers"][0], json!(["Authorization", "Bearer s3cret"]));
    assert_eq!(revealed[0]["response_body"]["data"], json!(r#"{"t":"x"}"#));
    let all = sim_api_engine::inspect::flows("redact", &json!({"bodies": true, "reveal": true}), "none").expect("bodies");
    assert!(all[0].get("response_body").is_some());
    sim_api_engine::inspect::with_proxies(|m| m.remove("redact"));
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
    sim_api_engine::inspect::with_proxies(|m| m.insert("page".into(), px));
    let list = |p: serde_json::Value| sim_api_engine::inspect::flows("page", &p, "none").expect("flows");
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
    assert!(sim_api_engine::inspect::flows("page", &json!({"host": ""}), "none").is_err());
    sim_api_engine::inspect::with_proxies(|m| m.remove("page"));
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
    f.ws_frames = (0..3).map(|n| WsFrame { at_ms: n, dir: "down".into(), opcode: "text".into(), size: 1, ..WsFrame::default() }).collect();
    px.record_flow(f);
    sim_api_engine::inspect::with_proxies(|m| m.insert("ws-open".into(), px));
    let first = sim_api_engine::inspect::flows("ws-open", &json!({}), "none").expect("list");
    assert_eq!(
        (first[0]["ws_open"].clone(), first[0]["ws_frames"].as_array().map(Vec::len), first[0]["ws_next"].clone()),
        (json!(true), Some(3), json!(7))
    );
    let next = sim_api_engine::inspect::flows("ws-open", &json!({"seq": 1, "frames_after": 6}), "none").expect("next");
    let at: Vec<_> = next[0]["ws_frames"].as_array().expect("frames").iter().map(|f| f["at_ms"].clone()).collect();
    assert_eq!((at, next[0]["ws_next"].clone(), next[0]["ws_dropped"].clone()), (vec![json!(2)], json!(7), json!(4)));
    let none = sim_api_engine::inspect::flows("ws-open", &json!({"seq": 1, "frames_after": 7}), "none").expect("none");
    assert!(none[0].get("ws_frames").is_none() && none[0]["ws_next"] == json!(7), "{none}");
    sim_api_engine::inspect::with_proxies(|m| m.remove("ws-open"));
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
    sim_api_engine::inspect::with_proxies(|m| m.insert("har".into(), px));
    let path = dir.join("out.har");
    // A file already there, readable by anyone: replaced by one only its owner can read.
    std::fs::write(&path, "old").expect("old");
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o644)).expect("chmod");
    let p = json!({"path": path.to_str()});
    let out = sim_api_engine::inspect::har("har", "dev", &p, "no proxy").expect("har");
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
    let out =
        sim_api_engine::inspect::har("har", "dev", &json!({"path": path.to_str(), "bodies": true, "reveal": true}), "x").expect("har");
    assert_eq!((out["bodies"].as_bool(), out["reveal"].as_bool()), (Some(true), Some(true)));
    let har: Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
    assert_eq!(har["log"]["entries"][0]["response"]["content"]["text"], "body");
    assert_eq!(har["log"]["entries"][0]["request"]["headers"][0]["value"], "Bearer s3cret");
    // A copy for checking the file against a HAR validator by hand (docs/api.md "HAR export").
    if let Some(sample) = std::env::var_os("SIMEE_HAR_SAMPLE") {
        std::fs::copy(&path, sample).expect("sample");
    }
    // No proxy, no path, a directory: errors, and no file left behind.
    assert_eq!(sim_api_engine::inspect::har("none-such", "dev", &p, "no proxy"), Err("no proxy".into()));
    assert!(sim_api_engine::inspect::har("har", "dev", &json!({}), "x").is_err());
    // A relative path would land in the server's working directory; bodies need reveal, as network_flows' do.
    let rel = sim_api_engine::inspect::har("har", "dev", &json!({"path": "x.har"}), "x").expect_err("relative");
    assert!(rel.contains("absolute"), "{rel}");
    assert!(!std::path::Path::new("x.har").exists());
    let bodies = sim_api_engine::inspect::har("har", "dev", &json!({"path": path.to_str(), "bodies": true}), "x").expect_err("bodies");
    assert!(bodies.contains("reveal: true"), "{bodies}");
    assert!(sim_api_engine::inspect::har("har", "dev", &json!({"path": dir.to_str()}), "x").expect_err("dir").contains("directory"));
    let names: Vec<String> =
        std::fs::read_dir(&dir).expect("dir").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert!(names.iter().all(|n| !n.ends_with(".tmp")), "{names:?}");
    sim_api_engine::inspect::with_proxies(|m| m.remove("har"));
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
    sim_api_engine::inspect::with_proxies(|m| m.insert("replay".into(), px));
    let out = sim_api_engine::inspect::replay("replay", &json!({"flow": 1}), "none").expect("replay");
    assert_eq!((out["status"].as_u64(), out["status_text"].as_str(), out["outcome"].as_str()), (Some(200), Some("OK"), Some("ok")));
    assert!(out["response_body"].is_null(), "no body without reveal: {out}");
    assert_eq!(out["response_body_size"], 14);
    assert_eq!(out["response_headers"][0], json!(["Set-Cookie", "[redacted]"]));
    assert_eq!(out["url"], format!("http://127.0.0.1:{port}/p?token=[redacted]"));
    assert!(out["error"].is_null() && out["millis"].is_u64());
    let shown = sim_api_engine::inspect::replay("replay", &json!({"flow": 1, "reveal": true}), "none").expect("replay");
    assert_eq!(shown["response_headers"][0], json!(["Set-Cookie", "sid=x"]));
    assert_eq!(shown["response_body"]["data"], "pong auth=true", "sent with the captured credentials");
    // The replays went through the proxy: its log has each, marked, and the answers name them.
    let flows = sim_api_engine::inspect::with_proxies(|m| m["replay"].flows());
    assert_eq!(flows.iter().map(|f| f.replay_of).collect::<Vec<_>>(), [None, None, Some(1), Some(1)]);
    assert_eq!((&out["new_flow"], &shown["new_flow"]), (&json!(flows[2].seq), &json!(flows[3].seq)));
    let err = |p: serde_json::Value| sim_api_engine::inspect::replay("replay", &p, "no proxy").expect_err("refused");
    assert!(err(json!({"flow": 2})).contains("tunnel"));
    assert!(err(json!({"flow": 99})).contains("no flow 99"));
    assert!(err(json!({})).contains("flow"));
    assert!(err(json!({"flow": 1, "timeout_s": 0})).contains("timeout_s"));
    assert_eq!(sim_api_engine::inspect::replay("none-such", &json!({"flow": 1}), "no proxy"), Err("no proxy".into()));
    sim_api_engine::inspect::with_proxies(|m| m.remove("replay"));
}

/// A clock step between the record and the check moves a live owner's start time by what
/// `ps` derives it from; that is still the same process. A different time is another.
#[test]
fn start_times_are_compared_with_a_tolerance() {
    let t = "Thu Jan  1 00:10:00 1970";
    assert!(sim_api_engine::inspect::same_start(t, t) && sim_api_engine::inspect::same_start(t, "Thu Jan 1 00:10:00 1970"));
    assert!(
        sim_api_engine::inspect::same_start(t, "Thu Jan  1 00:10:03 1970")
            && sim_api_engine::inspect::same_start(t, "Thu Jan  1 00:09:57 1970")
    );
    assert!(sim_api_engine::inspect::same_start("Wed Dec 31 23:59:59 1969", "Thu Jan  1 00:00:02 1970"), "across midnight");
    assert!(sim_api_engine::inspect::same_start("Fri Feb 28 23:59:59 2025", "Sat Mar  1 00:00:02 2025"), "across a month");
    assert!(
        !sim_api_engine::inspect::same_start(t, "Thu Jan  1 00:10:30 1970")
            && !sim_api_engine::inspect::same_start(t, "Thu Jan  1 01:10:00 1970")
    );
    assert!(!sim_api_engine::inspect::same_start(t, "Fri Jan  2 00:10:00 1970"));
    // What doesn't parse is compared as text, as before.
    assert!(sim_api_engine::inspect::same_start("unreadable", "unreadable") && !sim_api_engine::inspect::same_start("unreadable", t));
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
    sim_api_engine::inspect::with_proxies(|m| m.insert("precise".into(), px));
    let listed = sim_api_engine::inspect::flows("precise", &json!({}), "none").expect("list");
    assert_eq!(
        listed[0]["url"],
        json!("https://api.test/p?author=ann&sort_key=n&session_id=[redacted]&sid=[redacted]&ticket=[redacted]&next=[redacted]&code=US")
    );
    assert_eq!(listed[0]["request_headers"], json!([["X-Goog-AuthUser", "1"], ["WWW-Authenticate", "Bearer"]]));
    sim_api_engine::inspect::with_proxies(|m| m.remove("precise"));
}

/// A record is written, merged with what an older one still lists, read back by any
/// process, and judged a leftover once its process is gone.
#[cfg(unix)]
#[test]
fn records_survive_their_process_and_are_leftovers_once_it_is_gone() {
    let key = "android:rec-test";
    sim_api_engine::inspect::remove_record(key);
    assert_eq!(sim_api_engine::inspect::read_record(key), None);
    let mut r = sim_api_engine::inspect::Record::begin(key, "android", "rec-test");
    r.add_sha("AB".repeat(32).as_str());
    r.add_android_name("1a2b3c4d.0");
    sim_api_engine::inspect::write_record(key, &r).expect("write");
    assert_eq!(sim_api_engine::inspect::read_record(key).as_ref(), Some(&r));
    // A new turn-on keeps what the device may still trust.
    let mut again = sim_api_engine::inspect::Record::begin(key, "android", "rec-test");
    again.add_sha(&"ab".repeat(32));
    assert_eq!(again.ca_sha256, vec!["ab".repeat(32)], "the same sha, whatever its case");
    assert_eq!(again.android_names, ["1a2b3c4d.0"]);
    // Written by this process, which isn't inspecting: a leftover.
    assert!(sim_api_engine::inspect::state_json(key).get("stale").is_some());
    // Written by a process that is alive: not ours to call stale.
    let ppid = std::os::unix::process::parent_id();
    let parent = sim_api_engine::inspect::Record {
        pid: ppid,
        pid_start: sim_api_engine::inspect::process_start(ppid).unwrap_or_default(),
        ..r.clone()
    };
    sim_api_engine::inspect::write_record(key, &parent).expect("write");
    assert!(sim_api_engine::inspect::state_json(key).get("stale").is_none());
    assert_eq!(sim_api_engine::inspect::state_json(key)["inspected_by"], serde_json::json!(parent.pid));
    // Written by a process that is alive under that pid, but started at another time: a
    // reused pid, so the record is a leftover.
    let reused = sim_api_engine::inspect::Record { pid_start: "Thu Jan  1 00:00:00 1970".into(), ..parent.clone() };
    sim_api_engine::inspect::write_record(key, &reused).expect("write");
    assert_eq!(sim_api_engine::inspect::state_json(key)["stale"]["pid"], serde_json::json!(parent.pid));
    // Its own start time: still it.
    sim_api_engine::inspect::write_record(key, &parent).expect("write");
    assert!(sim_api_engine::inspect::state_json(key).get("stale").is_none());
    // Written by one that has exited.
    let mut child = std::process::Command::new("/bin/sh").args(["-c", "exit 0"]).spawn().expect("child");
    let gone = child.id();
    child.wait().expect("wait");
    sim_api_engine::inspect::write_record(key, &sim_api_engine::inspect::Record { pid: gone, ..r }).expect("write");
    assert_eq!(sim_api_engine::inspect::state_json(key)["stale"]["pid"], serde_json::json!(gone));
    sim_api_engine::inspect::remove_record(key);
    assert_eq!(sim_api_engine::inspect::read_record(key), None);
}
