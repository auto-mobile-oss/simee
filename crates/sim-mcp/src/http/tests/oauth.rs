//! OAuth over the transport: the metadata a client discovers, the challenge it follows, and tokens
//! from an authorization server (a key made in the test) opening sessions.

use super::super::oauth::tests::{ISSUER, Issuer, RESOURCE, Scratch as Keys, claims, config, jwks, now};
use super::*;

const METADATA: &str = "/.well-known/oauth-protected-resource/mcp";

struct Oauth {
    rig: Rig,
    issuer: Issuer,
    _keys: Keys,
}

impl Oauth {
    fn new(tag: &str, adjust: impl FnOnce(&mut Config)) -> Oauth {
        let keys = Keys::new(tag);
        let issuer = Issuer::ec("k1");
        let path = keys.0.join("jwks.json");
        std::fs::write(&path, jwks(&[&issuer])).expect("jwks");
        let rig = Rig::with(|c| {
            c.no_auth = false;
            c.oauth = Some(config(&path));
            adjust(c);
        });
        Oauth { rig, issuer, _keys: keys }
    }

    fn get(&self, path: &str, extra: &str) -> String {
        let request = format!("GET {path} HTTP/1.1\r\nHost: {}\r\n{extra}Connection: close\r\n\r\n", self.rig.running.addr());
        raw_exchange(self.rig.running.addr(), request.as_bytes(), Duration::from_secs(2))
    }
}

#[test]
fn the_metadata_is_public_and_names_the_resource_and_its_authorization_server() {
    let oauth = Oauth::new("metadata", |_| {});
    let reply = oauth.get(METADATA, "");
    assert!(reply.starts_with("HTTP/1.1 200 OK"), "{reply}");
    let doc: Value = serde_json::from_str(reply.split("\r\n\r\n").nth(1).expect("body")).expect("JSON");
    assert_eq!(doc["resource"], RESOURCE);
    assert_eq!(doc["authorization_servers"], json!([ISSUER]));
    assert_eq!(doc["bearer_methods_supported"], json!(["header"]));
    assert_eq!(oauth.rig.running.oauth_metadata_url(), Some("https://mcp.example.test:8377/.well-known/oauth-protected-resource/mcp"));
    // Only GET; another path is not the metadata; a foreign origin is still refused.
    let post = raw_exchange(
        oauth.rig.running.addr(),
        format!("POST {METADATA} HTTP/1.1\r\nHost: {}\r\nContent-Length: 0\r\n\r\n", oauth.rig.running.addr()).as_bytes(),
        Duration::from_secs(2),
    );
    assert!(post.starts_with("HTTP/1.1 405"), "{post}");
    assert!(oauth.get("/.well-known/oauth-protected-resource", "").starts_with("HTTP/1.1 404"));
    assert!(oauth.get(METADATA, "Origin: https://evil.example\r\n").starts_with("HTTP/1.1 403"));
}

#[test]
fn a_request_without_a_token_is_challenged_with_the_metadata_and_a_bad_one_says_why() {
    let oauth = Oauth::new("challenge", |_| {});
    let mut client = oauth.rig.client();
    let (reply, _) = client.request("server/discover", json!({}));
    let challenge = reply.header("www-authenticate").expect("a challenge");
    assert_eq!(reply.status, 401, "{reply:?}");
    assert!(
        challenge.starts_with(
            "Bearer realm=\"simee\", resource_metadata=\"https://mcp.example.test:8377/.well-known/oauth-protected-resource/mcp\""
        ),
        "{challenge}"
    );
    assert!(!challenge.contains("error="), "no credentials is no error: {challenge}");
    client.reconnect();
    client.token = Some(oauth.issuer.token(&claims(&json!({"exp": now() - 3600}))));
    let (reply, _) = client.request("server/discover", json!({}));
    assert_eq!(reply.status, 401, "{reply:?}");
    assert!(reply.header("www-authenticate").expect("challenge").contains("error=\"invalid_token\""), "{reply:?}");
    client.reconnect();
    client.token = Some(oauth.issuer.token(&claims(&json!({"scope": "read"}))));
    let (reply, _) = client.request("server/discover", json!({}));
    assert_eq!(reply.status, 403, "{reply:?}");
    assert!(reply.header("www-authenticate").expect("challenge").contains("error=\"insufficient_scope\", scope=\"mcp\""), "{reply:?}");
}

#[test]
fn a_valid_access_token_opens_a_session_that_belongs_to_its_subject() {
    let oauth = Oauth::new("session", |_| {});
    let mut alice = oauth.rig.client();
    alice.token = Some(oauth.issuer.token(&claims(&json!({"sub": "alice"}))));
    let init = alice.initialize(LEGACY[0]);
    assert!(init["result"]["serverInfo"].is_object(), "{init}");
    assert_eq!(oauth.rig.running.sessions(), 1);
    // Another subject presents the same session id and gets nothing.
    let mut bob = oauth.rig.client();
    bob.token = Some(oauth.issuer.token(&claims(&json!({"sub": "bob"}))));
    bob.session = alice.session.clone();
    let reply = bob.post_raw(json!({"jsonrpc": "2.0", "id": 9, "method": "tools/list"}).to_string().as_bytes(), &[]);
    assert_eq!(reply.status, 404, "{reply:?}");
    // Alice, with a fresh token for the same subject, still has hers.
    alice.token = Some(oauth.issuer.token(&claims(&json!({"sub": "alice"}))));
    assert_eq!(alice.call("tools/list", json!({}))["result"]["tools"].as_array().map(Vec::is_empty), Some(false));
}

#[test]
fn a_token_file_and_oauth_are_both_accepted_when_both_are_set() {
    let scratch = Scratch::new("both");
    let path = scratch.0.join("state/mcp-token");
    let oauth = Oauth::new("both", |c| c.token_file = Some(path.clone()));
    let file_token = std::fs::read_to_string(&path).expect("token").trim().to_owned();
    for token in [file_token, oauth.issuer.token(&claims(&json!({})))] {
        let mut client = oauth.rig.client();
        client.token = Some(token);
        assert_eq!(client.call("server/discover", json!({}))["result"]["supportedVersions"][0], MODERN);
    }
}

#[test]
fn oauth_alone_makes_no_token_file_and_contradicts_no_auth() {
    let scratch = Scratch::new("alone");
    let keys = Keys::new("alone");
    let issuer = Issuer::ec("k");
    let path = keys.0.join("jwks.json");
    std::fs::write(&path, jwks(&[&issuer])).expect("jwks");
    let mut cfg = Config::new("127.0.0.1:0".parse().expect("addr"));
    cfg.oauth = Some(config(&path));
    let from_state_dir = || Ok(scratch.0.join("state/mcp-token"));
    assert!(prepare_auth(&cfg, from_state_dir).expect("ok").is_none(), "no token file");
    assert!(!scratch.0.join("state").exists(), "nothing written");
    cfg.no_auth = true;
    assert!(prepare_auth(&cfg, from_state_dir).err().expect("contradiction").to_string().contains("contradict"));
}
