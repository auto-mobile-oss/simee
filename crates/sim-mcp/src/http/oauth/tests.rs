//! The OAuth resource server: tokens signed with keys made here, a JWKS file of their public halves.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{KeyPair as RsaKeyPair, KeySize};
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair, RSA_PKCS1_SHA256};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use serde_json::{Value, json};

use super::*;

pub(in crate::http) const RESOURCE: &str = "https://mcp.example.test:8377/mcp";
pub(in crate::http) const ISSUER: &str = "https://auth.example.test";

pub(in crate::http) fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_secs()
}

/// An authorization server's signing key: ES256, or RS256 for the RSA path.
pub(in crate::http) enum Signer {
    Ec(EcdsaKeyPair),
    Rsa(RsaKeyPair),
}

/// The modulus and exponent of a DER `RSAPublicKey` (`SEQUENCE { INTEGER n, INTEGER e }`), without
/// leading zeros.
fn rsa_components(der: &[u8]) -> (Vec<u8>, Vec<u8>) {
    fn element(der: &[u8]) -> (&[u8], &[u8]) {
        let (len, skip) = match der[1] {
            l if l < 0x80 => (usize::from(l), 2),
            0x81 => (usize::from(der[2]), 3),
            0x82 => (usize::from(der[2]) << 8 | usize::from(der[3]), 4),
            other => panic!("DER length form {other:#x}"),
        };
        (&der[skip..skip + len], &der[skip + len..])
    }
    let (sequence, _) = element(der);
    let (n, rest) = element(sequence);
    let (e, _) = element(rest);
    let strip = |v: &[u8]| v.iter().skip_while(|b| **b == 0).copied().collect();
    (strip(n), strip(e))
}

pub(in crate::http) struct Issuer {
    pub kid: String,
    pub signer: Signer,
}

impl Issuer {
    pub(in crate::http) fn ec(kid: &str) -> Issuer {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).expect("generate");
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref()).expect("key");
        Issuer { kid: kid.into(), signer: Signer::Ec(key) }
    }

    pub(in crate::http) fn rsa(kid: &str) -> Issuer {
        Issuer { kid: kid.into(), signer: Signer::Rsa(RsaKeyPair::generate(KeySize::Rsa2048).expect("generate")) }
    }

    pub(in crate::http) fn alg(&self) -> &'static str {
        match self.signer {
            Signer::Ec(_) => "ES256",
            Signer::Rsa(_) => "RS256",
        }
    }

    /// The public key as a JWK.
    pub(in crate::http) fn jwk(&self) -> Value {
        match &self.signer {
            Signer::Ec(key) => {
                let point = key.public_key().as_ref();
                json!({"kty": "EC", "crv": "P-256", "use": "sig", "kid": self.kid,
                       "x": B64.encode(&point[1..33]), "y": B64.encode(&point[33..65])})
            }
            Signer::Rsa(key) => {
                let (n, e) = rsa_components(key.public_key().as_ref());
                json!({"kty": "RSA", "use": "sig", "kid": self.kid,
                       "n": B64.encode(&n),
                       "e": B64.encode(&e)})
            }
        }
    }

    fn sign(&self, message: &str) -> Vec<u8> {
        let rng = SystemRandom::new();
        match &self.signer {
            Signer::Ec(key) => key.sign(&rng, message.as_bytes()).expect("sign").as_ref().to_vec(),
            Signer::Rsa(key) => {
                let mut signature = vec![0; key.public_modulus_len()];
                key.sign(&RSA_PKCS1_SHA256, &rng, message.as_bytes(), &mut signature).expect("sign");
                signature
            }
        }
    }

    /// A signed token with these header and claims.
    pub(in crate::http) fn token_with(&self, header: &Value, claims: &Value) -> String {
        let signed = format!("{}.{}", B64.encode(header.to_string()), B64.encode(claims.to_string()));
        format!("{signed}.{}", B64.encode(self.sign(&signed)))
    }

    pub(in crate::http) fn token(&self, claims: &Value) -> String {
        self.token_with(&json!({"alg": self.alg(), "typ": "at+jwt", "kid": self.kid}), claims)
    }
}

/// Claims a good token carries; `with` overrides.
pub(in crate::http) fn claims(with: &Value) -> Value {
    let mut claims = json!({"iss": ISSUER, "aud": RESOURCE, "sub": "user-1", "exp": now() + 600, "scope": "mcp"});
    for (k, v) in with.as_object().expect("object") {
        if v.is_null() {
            claims.as_object_mut().expect("object").remove(k);
        } else {
            claims[k] = v.clone();
        }
    }
    claims
}

pub(in crate::http) fn jwks(issuers: &[&Issuer]) -> String {
    json!({"keys": issuers.iter().map(|i| i.jwk()).collect::<Vec<_>>()}).to_string()
}

pub(in crate::http) struct Scratch(pub PathBuf);

impl Scratch {
    pub(in crate::http) fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("simee-mcp-oauth-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(in crate::http) fn config(jwks: &Path) -> OAuth {
    OAuth {
        resource: RESOURCE.into(),
        issuer: ISSUER.into(),
        authorization_servers: Vec::new(),
        jwks: jwks.into(),
        scopes: vec!["mcp".into()],
    }
}

fn bearer(token: &str) -> Option<String> {
    Some(format!("Bearer {token}"))
}

struct Rig {
    _scratch: Scratch,
    validator: Validator,
    path: PathBuf,
}

impl Rig {
    fn new(tag: &str, issuers: &[&Issuer]) -> Rig {
        let scratch = Scratch::new(tag);
        let path = scratch.0.join("jwks.json");
        std::fs::write(&path, jwks(issuers)).expect("jwks");
        let validator = Validator::new(&config(&path)).expect("validator");
        Rig { _scratch: scratch, validator, path }
    }

    fn check(&self, token: &str) -> Result<Grant, Refusal> {
        self.validator.check(bearer(token).as_deref())
    }
}

fn invalid(r: Result<Grant, Refusal>) -> String {
    match r {
        Err(Refusal::Invalid(why)) => why,
        other => panic!("expected an invalid token, got {other:?}"),
    }
}

#[test]
fn an_es256_and_an_rs256_token_from_the_issuer_are_accepted() {
    let (ec, rsa) = (Issuer::ec("ec-1"), Issuer::rsa("rsa-1"));
    let rig = Rig::new("good", &[&ec, &rsa]);
    for issuer in [&ec, &rsa] {
        let grant = rig.check(&issuer.token(&claims(&json!({})))).expect("accepted");
        assert_eq!(grant.principal, format!("oauth:{ISSUER}:user-1"));
    }
    // Without a `kid` in the header any key of the algorithm is tried.
    let token = ec.token_with(&json!({"alg": "ES256", "typ": "at+jwt"}), &claims(&json!({})));
    rig.check(&token).expect("no kid");
}

#[test]
fn a_token_signed_by_another_key_or_with_a_tampered_payload_is_refused() {
    let (ours, theirs) = (Issuer::ec("k"), Issuer::ec("k"));
    let rig = Rig::new("forged", &[&ours]);
    assert!(invalid(rig.check(&theirs.token(&claims(&json!({}))))).contains("signature"));
    let good = ours.token(&claims(&json!({})));
    let parts: Vec<&str> = good.split('.').collect();
    let evil = B64.encode(claims(&json!({"sub": "admin"})).to_string());
    assert!(invalid(rig.check(&format!("{}.{evil}.{}", parts[0], parts[2]))).contains("signature"));
    // An RS256 token can't be checked with an EC key, nor the reverse.
    let rsa = Issuer::rsa("k");
    assert!(invalid(rig.check(&rsa.token(&claims(&json!({}))))).contains("signature"));
}

#[test]
fn none_hmac_and_critical_headers_are_refused() {
    let ec = Issuer::ec("k");
    let rig = Rig::new("alg", &[&ec]);
    let unsigned = format!("{}.{}.", B64.encode(json!({"alg": "none"}).to_string()), B64.encode(claims(&json!({})).to_string()));
    assert!(invalid(rig.check(&unsigned)).contains("`none`"));
    // HS256 keyed with the public point: the classic confusion.
    let hs = ec.token_with(&json!({"alg": "HS256", "typ": "at+jwt", "kid": "k"}), &claims(&json!({})));
    assert!(invalid(rig.check(&hs)).contains("HS256"));
    let crit = ec.token_with(&json!({"alg": "ES256", "typ": "at+jwt", "kid": "k", "crit": ["x"], "x": 1}), &claims(&json!({})));
    assert!(invalid(rig.check(&crit)).contains("critical"));
}

#[test]
fn a_token_for_another_audience_issuer_or_time_is_refused() {
    let ec = Issuer::ec("k");
    let rig = Rig::new("claims", &[&ec]);
    let t = now();
    let cases = [
        (json!({"aud": "https://other.example.test/mcp"}), "aud"),
        (json!({"aud": null}), "aud"),
        (json!({"aud": ["https://other.example.test/mcp"]}), "aud"),
        (json!({"iss": "https://evil.example.test"}), "issuer"),
        (json!({"exp": t - 3600}), "expired"),
        (json!({"exp": null}), "exp"),
        (json!({"nbf": t + 3600}), "nbf"),
        (json!({"sub": null}), "sub"),
    ];
    for (with, needle) in cases {
        let why = invalid(rig.check(&ec.token(&claims(&with))));
        assert!(why.contains(needle), "{with}: {why}");
    }
    // The audience may be one of several; a little clock skew is forgiven.
    rig.check(&ec.token(&claims(&json!({"aud": ["x", RESOURCE], "exp": t - 5, "nbf": t + 5})))).expect("listed audience, skew");
}

#[test]
fn required_scopes_are_checked_in_scope_and_scp() {
    let ec = Issuer::ec("k");
    let rig = Rig::new("scope", &[&ec]);
    rig.check(&ec.token(&claims(&json!({"scope": "other mcp"})))).expect("scope string");
    rig.check(&ec.token(&claims(&json!({"scope": null, "scp": ["mcp"]})))).expect("scp array");
    assert_eq!(rig.check(&ec.token(&claims(&json!({"scope": "other"})))).expect_err("scope"), Refusal::Scope(vec!["mcp".into()]));
    assert_eq!(rig.check(&ec.token(&claims(&json!({"scope": null})))).expect_err("no scope").status(), 403);
}

#[test]
fn not_a_jwt_or_no_token_is_a_plain_refusal() {
    let ec = Issuer::ec("k");
    let rig = Rig::new("junk", &[&ec]);
    assert_eq!(rig.validator.check(None).expect_err("none"), Refusal::Missing);
    assert_eq!(rig.validator.check(Some("Basic abc")).expect_err("basic"), Refusal::Missing);
    for junk in ["abc", "a.b", "a.b.c.d", "!!.!!.!!", &"x".repeat(MAX_TOKEN + 1)] {
        invalid(rig.check(junk));
    }
}

#[test]
fn a_rotated_key_file_is_picked_up_and_a_broken_one_keeps_the_last_good_keys() {
    let (old, new) = (Issuer::ec("old"), Issuer::ec("new"));
    let rig = Rig::new("rotate", &[&old]);
    let token = |i: &Issuer| i.token(&claims(&json!({})));
    rig.check(&token(&old)).expect("old key");
    invalid(rig.check(&token(&new)));
    // A different length makes the change visible whatever the file system's timestamp grain.
    std::fs::write(&rig.path, format!("{}  ", jwks(&[&new, &old]))).expect("rewrite");
    rig.check(&token(&new)).expect("new key");
}

#[test]
fn a_reload_replaces_the_key_set_so_a_revoked_key_stops_working() {
    let (old, new) = (Issuer::ec("old"), Issuer::ec("new"));
    let token = |i: &Issuer| i.token(&claims(&json!({})));
    let unusable = [
        ("deleted", None),
        ("an empty set", Some(r#"{"keys":[]}"#.to_owned())),
        ("only keys it can't use", Some(r#"{"keys":[{"kty":"oct","k":"AAAA"},{"kty":"EC","crv":"P-384","x":"AA","y":"AA"}]}"#.to_owned())),
        ("not JSON", Some("{ not json".to_owned())),
        ("no keys member", Some("{}".to_owned())),
    ];
    for (what, content) in unusable {
        let rig = Rig::new("revoke", &[&old, &new]);
        rig.check(&token(&old)).expect("trusted before");
        match content {
            None => std::fs::remove_file(&rig.path).expect("delete"),
            Some(text) => std::fs::write(&rig.path, text).expect("rewrite"),
        }
        assert!(rig.check(&token(&old)).is_err(), "{what}: the old key is still trusted");
        assert!(rig.check(&token(&new)).is_err(), "{what}: no key is trusted");
        // A good file brings trust back (the same length as before is the awkward case for a stamp).
        std::fs::write(&rig.path, jwks(&[&new])).expect("restore");
        rig.check(&token(&new)).unwrap_or_else(|e| panic!("{what}: a good file is read again: {e:?}"));
        assert!(rig.check(&token(&old)).is_err(), "{what}: the key left out stays revoked");
    }
    // Dropping one key from a set that stays good revokes just that key.
    let rig = Rig::new("drop", &[&old, &new]);
    std::fs::write(&rig.path, jwks(&[&new])).expect("rewrite");
    assert!(rig.check(&token(&old)).is_err());
    rig.check(&token(&new)).expect("the other");
}

#[test]
fn the_token_type_must_be_an_access_token() {
    let ec = Issuer::ec("k");
    let rig = Rig::new("typ", &[&ec]);
    let with = |typ: Option<&str>| {
        let mut header = json!({"alg": "ES256", "kid": "k"});
        if let Some(typ) = typ {
            header["typ"] = json!(typ);
        }
        rig.check(&ec.token_with(&header, &claims(&json!({}))))
    };
    for ok in ["at+jwt", "AT+JWT", "application/at+jwt", "Application/AT+JWT"] {
        with(Some(ok)).unwrap_or_else(|e| panic!("{ok}: {e:?}"));
    }
    for bad in [Some("JWT"), Some("id+jwt"), Some("application/jwt"), Some(""), None] {
        let why = invalid(with(bad));
        assert!(why.contains("access token"), "{bad:?}: {why}");
    }
}

#[test]
fn the_validator_refuses_a_config_that_cannot_work() {
    let scratch = Scratch::new("config");
    let path = scratch.0.join("jwks.json");
    let e = Validator::new(&config(&path)).err().expect("no file");
    assert!(e.to_string().contains("jwks.json"), "{e}");
    std::fs::write(&path, r#"{"keys": [{"kty": "oct", "k": "AAAA"}]}"#).expect("write");
    assert!(Validator::new(&config(&path)).err().expect("no usable key").to_string().contains("no RSA or P-256"));
    let ec = Issuer::ec("k");
    std::fs::write(&path, jwks(&[&ec])).expect("write");
    for resource in
        ["http://mcp.example.test/mcp", "mcp.example.test/mcp", "https://mcp.example.test/mcp#x", "ftp://h/mcp", "https://u@h/mcp"]
    {
        let bad = OAuth { resource: resource.into(), ..config(&path) };
        assert!(Validator::new(&bad).is_err(), "{resource}");
    }
    let http_loopback = OAuth { resource: "http://127.0.0.1:8377/mcp".into(), ..config(&path) };
    Validator::new(&http_loopback).expect("loopback may be plain http");
    assert!(Validator::new(&OAuth { issuer: "auth".into(), ..config(&path) }).is_err());
}

#[test]
fn the_metadata_names_the_resource_its_servers_and_where_it_lives() {
    let path = PathBuf::from("/nonexistent");
    let oauth = config(&path);
    assert_eq!(oauth.metadata_path().expect("path"), "/.well-known/oauth-protected-resource/mcp");
    assert_eq!(oauth.metadata_url().expect("url"), "https://mcp.example.test:8377/.well-known/oauth-protected-resource/mcp");
    let doc = oauth.metadata();
    assert_eq!(doc["resource"], RESOURCE);
    assert_eq!(doc["authorization_servers"], json!([ISSUER]));
    assert_eq!(doc["bearer_methods_supported"], json!(["header"]));
    assert_eq!(doc["scopes_supported"], json!(["mcp"]));
    let root = OAuth {
        resource: "https://h.example.test".into(),
        authorization_servers: vec!["https://a.example.test".into()],
        scopes: vec![],
        ..oauth
    };
    assert_eq!(root.metadata_path().expect("path"), METADATA_PREFIX);
    assert_eq!(root.metadata()["authorization_servers"], json!(["https://a.example.test"]));
    assert!(root.metadata().get("scopes_supported").is_none());
}

#[test]
fn challenges_point_at_the_metadata_and_say_why() {
    let url = "https://h/.well-known/oauth-protected-resource/mcp";
    assert_eq!(Refusal::Missing.challenge(Some(url)), format!("Bearer realm=\"simee\", resource_metadata=\"{url}\""));
    let c = Refusal::Invalid("expired \"now\"\r\n".into()).challenge(Some(url));
    assert!(c.ends_with("error=\"invalid_token\", error_description=\"expired now\""), "{c}");
    let c = Refusal::Scope(vec!["a".into(), "b".into()]).challenge(Some(url));
    assert!(c.ends_with("error=\"insufficient_scope\", scope=\"a b\""), "{c}");
    assert_eq!((Refusal::Missing.status(), Refusal::Scope(vec![]).status()), (401, 403));
}

#[test]
fn a_jwk_set_skips_keys_it_cannot_use() {
    let ec = Issuer::ec("k");
    let set = json!({"keys": [
        {"kty": "RSA", "use": "enc", "kid": "e", "n": "AQAB", "e": "AQAB"},
        {"kty": "EC", "crv": "P-384", "x": "AA", "y": "AA"},
        {"kty": "EC", "crv": "P-256", "x": "AA", "y": "AA"},
        ec.jwk(),
    ]});
    let keys = parse_jwks(&set.to_string()).expect("one key");
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].kid(), Some("k"));
    assert!(parse_jwks("[]").is_err());
}
