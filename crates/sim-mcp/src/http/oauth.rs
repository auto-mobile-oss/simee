//! OAuth 2.1 for the HTTP transport, as a resource server (the MCP authorization spec, 2025-06-18):
//! a client on another machine gets an access token from an authorization server of its own and
//! sends it as `Authorization: Bearer`. This server publishes where to get one and checks it.
//!
//! - Protected resource metadata (RFC 9728) at `/.well-known/oauth-protected-resource<path>`,
//!   without authentication, naming the resource and its authorization servers; a 401 points at it
//!   with `WWW-Authenticate: Bearer resource_metadata="…"` (RFC 6750 §3).
//! - Access tokens are JWTs (RFC 9068, RFC 8725) checked offline: signature (RS256 or ES256) against
//!   a JWKS file the operator keeps (no call to the authorization server: nothing here makes an
//!   outbound request), `iss`, an `aud` naming this resource (RFC 8707: a token minted for another
//!   server is refused), `typ` `at+jwt` (RFC 9068), `exp`, `nbf`, and the scopes the operator requires (403 `insufficient_scope`).
//!   `alg: none` and the HMAC algorithms are refused, so a token can't be forged with the public key.
//!
//! Not here: introspection (RFC 7662), dynamic client registration and the authorization server
//! itself, and fetching a JWKS by URL. The signature check needs the `tls` feature's crypto
//! (aws-lc-rs); without it, asking for OAuth is an error that says so.

use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{Value, json};

/// The well-known prefix of protected resource metadata (RFC 9728 §3).
pub const METADATA_PREFIX: &str = "/.well-known/oauth-protected-resource";

/// The largest access token read: a JWT is a few hundred bytes to a few KiB.
const MAX_TOKEN: usize = 8 << 10;

/// The largest JWKS file read.
const MAX_JWKS: u64 = 1 << 20;

/// Seconds of clock difference between this host and the authorization server that `exp` and `nbf`
/// forgive.
const LEEWAY: u64 = 30;

/// What `--oauth-*` configures.
#[derive(Clone, Debug)]
pub struct OAuth {
    /// The URL clients know this server by, the MCP endpoint (`https://host:8377/mcp`): the
    /// resource identifier, which a token's `aud` must name. `https`, or `http` on loopback.
    pub resource: String,
    /// The `iss` of the tokens accepted.
    pub issuer: String,
    /// The authorization servers the metadata names for clients (default: the issuer).
    pub authorization_servers: Vec<String>,
    /// The issuer's public keys, a JWK Set in a file (re-read when it changes: a rotated key is a
    /// rewritten file; a deleted, empty or unusable file trusts no key).
    pub jwks: PathBuf,
    /// Scopes every token needs (also advertised in the metadata).
    pub scopes: Vec<String>,
}

impl OAuth {
    /// The metadata document's path on this server: RFC 9728 inserts the well-known segment between
    /// the resource's host and its path.
    pub fn metadata_path(&self) -> io::Result<String> {
        let (_, _, path) = split_url(&self.resource)?;
        Ok(format!("{METADATA_PREFIX}{}", if path == "/" { "" } else { path }))
    }

    /// The metadata's URL, as a 401 names it.
    pub fn metadata_url(&self) -> io::Result<String> {
        let (scheme, authority, _) = split_url(&self.resource)?;
        Ok(format!("{scheme}://{authority}{}", self.metadata_path()?))
    }

    /// The protected resource metadata document (RFC 9728 §2).
    pub fn metadata(&self) -> Value {
        let servers = if self.authorization_servers.is_empty() { vec![self.issuer.clone()] } else { self.authorization_servers.clone() };
        let mut doc = json!({
            "resource": self.resource,
            "authorization_servers": servers,
            "bearer_methods_supported": ["header"],
            "resource_name": "simee",
        });
        if !self.scopes.is_empty() {
            doc["scopes_supported"] = json!(self.scopes);
        }
        doc
    }

    /// Refuses a configuration that could not work, before the server starts.
    pub fn check(&self) -> io::Result<()> {
        let bad = |why: String| Err(io::Error::new(io::ErrorKind::InvalidInput, why));
        let (scheme, authority, _) = split_url(&self.resource)?;
        let host = super::host_of(authority);
        if scheme == "http" && !super::loopback_host(host) {
            return bad(format!(
                "--oauth-resource {}: a non-loopback resource must be https (a token sent over http crosses the network in the clear)",
                self.resource
            ));
        }
        if self.resource.contains('#') || self.resource.contains('?') {
            return bad(format!("--oauth-resource {}: a resource identifier has no query or fragment (RFC 8707)", self.resource));
        }
        if self.issuer.is_empty() {
            return bad("--oauth-issuer is empty".into());
        }
        for server in self.authorization_servers.iter().chain([&self.issuer]) {
            if !(server.starts_with("https://") || server.starts_with("http://")) {
                return bad(format!("{server}: an authorization server is an http(s) URL"));
            }
        }
        Ok(())
    }
}

/// `(scheme, authority, path)` of an absolute http(s) URL; the path is `/` when empty.
fn split_url(url: &str) -> io::Result<(&str, &str, &str)> {
    let invalid =
        || io::Error::new(io::ErrorKind::InvalidInput, format!("{url}: expected an absolute http(s) URL such as https://host:8377/mcp"));
    let (scheme, rest) = url.split_once("://").ok_or_else(invalid)?;
    if scheme != "https" && scheme != "http" {
        return Err(invalid());
    }
    let end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    if authority.is_empty() || authority.contains('@') {
        return Err(invalid());
    }
    Ok((scheme, authority, if path.is_empty() { "/" } else { path }))
}

/// Why a request's token is not accepted: what the `WWW-Authenticate` challenge says.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No bearer token at all: a challenge with no error code (RFC 6750 §3.1).
    Missing,
    /// A token that is wrong, expired or for another resource: 401 `invalid_token`.
    Invalid(String),
    /// A good token without the scopes this server needs: 403 `insufficient_scope`.
    Scope(Vec<String>),
    /// A session-scoped token whose session ended, as the `session_ended:` error that says why (#5465).
    Ended(String),
}

impl Refusal {
    pub fn status(&self) -> u16 {
        if matches!(self, Refusal::Scope(_)) { 403 } else { 401 }
    }

    /// The `WWW-Authenticate` value, pointing at the metadata where there is some. Without it, only an
    /// ended session is told from a token that never was.
    pub fn challenge(&self, metadata_url: Option<&str>) -> String {
        let realm = "Bearer realm=\"simee\"";
        let base = metadata_url.map_or_else(|| realm.to_owned(), |url| format!("{realm}, resource_metadata=\"{url}\""));
        match self {
            Refusal::Missing => base,
            Refusal::Invalid(_) | Refusal::Scope(_) if metadata_url.is_none() => base,
            Refusal::Invalid(why) | Refusal::Ended(why) => {
                format!("{base}, error=\"invalid_token\", error_description=\"{}\"", quoted(why))
            }
            Refusal::Scope(scopes) => format!("{base}, error=\"insufficient_scope\", scope=\"{}\"", quoted(&scopes.join(" "))),
        }
    }

    pub fn message(&self) -> String {
        match self {
            Refusal::Missing => "a bearer token is required".into(),
            Refusal::Invalid(why) => format!("the access token is not accepted: {why}"),
            Refusal::Ended(why) => why.clone(),
            Refusal::Scope(scopes) => format!("the access token needs the scope {}", scopes.join(" ")),
        }
    }
}

/// Text safe inside a quoted-string: no quote, backslash or control character.
fn quoted(text: &str) -> String {
    text.chars().filter(|c| !c.is_control() && *c != '"' && *c != '\\').collect()
}

/// A token whose signature verified, its claims checked: who it names.
#[derive(Debug, PartialEq, Eq)]
pub struct Grant {
    /// `iss` and `sub`: what a session belongs to.
    pub principal: String,
}

/// Checks what a verified token claims against what this server needs.
pub fn check_claims(config: &OAuth, claims: &Value, now: u64) -> Result<Grant, Refusal> {
    let invalid = |why: &str| Refusal::Invalid(why.to_owned());
    if claims.get("iss").and_then(Value::as_str) != Some(config.issuer.as_str()) {
        return Err(invalid("issued by another issuer"));
    }
    let audience = match claims.get("aud") {
        Some(Value::String(one)) => vec![one.as_str()],
        Some(Value::Array(many)) => many.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    if !audience.contains(&config.resource.as_str()) {
        return Err(invalid("not issued for this server (aud)"));
    }
    match claims.get("exp").and_then(Value::as_u64) {
        None => return Err(invalid("no expiry (exp)")),
        Some(exp) if exp.saturating_add(LEEWAY) <= now => return Err(invalid("expired")),
        Some(_) => {}
    }
    if claims.get("nbf").and_then(Value::as_u64).is_some_and(|nbf| nbf > now.saturating_add(LEEWAY)) {
        return Err(invalid("not valid yet (nbf)"));
    }
    let Some(sub) = claims.get("sub").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Err(invalid("no subject (sub)"));
    };
    let granted: Vec<&str> = match (claims.get("scope"), claims.get("scp")) {
        (Some(Value::String(s)), _) | (None, Some(Value::String(s))) => s.split_ascii_whitespace().collect(),
        (None, Some(Value::Array(a))) => a.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let missing: Vec<String> = config.scopes.iter().filter(|s| !granted.contains(&s.as_str())).cloned().collect();
    if !missing.is_empty() {
        return Err(Refusal::Scope(missing));
    }
    Ok(Grant { principal: format!("oauth:{}:{sub}", config.issuer) })
}

/// A JWT's three parts, decoded: header and claims as JSON, the signature's bytes, and the signed
/// text (`header.payload`).
struct Parts<'a> {
    header: Value,
    claims: Value,
    signature: Vec<u8>,
    signed: &'a str,
}

fn parts(token: &str) -> Result<Parts<'_>, &'static str> {
    if token.len() > MAX_TOKEN {
        return Err("too large");
    }
    let mut it = token.split('.');
    let (Some(h), Some(p), Some(s), None) = (it.next(), it.next(), it.next(), it.next()) else {
        return Err("not a JWT");
    };
    let decode = |part: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(part).map_err(|_| "not a JWT (base64url)");
    let json = |bytes: Vec<u8>| serde_json::from_slice::<Value>(&bytes).ok().filter(Value::is_object).ok_or("not a JWT (JSON)");
    Ok(Parts { header: json(decode(h)?)?, claims: json(decode(p)?)?, signature: decode(s)?, signed: &token[..h.len() + 1 + p.len()] })
}

/// A key from the JWKS: its id, algorithm and public components.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Key {
    Rsa {
        kid: Option<String>,
        n: Vec<u8>,
        e: Vec<u8>,
    },
    /// P-256: the uncompressed point `04 || x || y`.
    Ec {
        kid: Option<String>,
        point: Vec<u8>,
    },
}

impl Key {
    fn kid(&self) -> Option<&str> {
        match self {
            Key::Rsa { kid, .. } | Key::Ec { kid, .. } => kid.as_deref(),
        }
    }

    fn alg(&self) -> &'static str {
        match self {
            Key::Rsa { .. } => "RS256",
            Key::Ec { .. } => "ES256",
        }
    }
}

/// The usable keys of a JWK Set (RFC 7517): RSA and P-256 signature keys. Others are skipped, so a
/// set that also lists an encryption key works.
pub(super) fn parse_jwks(text: &str) -> Result<Vec<Key>, String> {
    let set: Value = serde_json::from_str(text).map_err(|e| format!("not JSON: {e}"))?;
    let keys = set.get("keys").and_then(Value::as_array).ok_or("no `keys` array")?;
    let b64 = |key: &Value, name: &str| {
        key.get(name).and_then(Value::as_str).and_then(|v| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(v).ok())
    };
    let mut out = Vec::new();
    for key in keys {
        if key.get("use").and_then(Value::as_str).is_some_and(|u| u != "sig") {
            continue;
        }
        let kid = key.get("kid").and_then(Value::as_str).map(str::to_owned);
        match key.get("kty").and_then(Value::as_str) {
            Some("RSA") => {
                if let (Some(n), Some(e)) = (b64(key, "n"), b64(key, "e")) {
                    out.push(Key::Rsa { kid, n, e });
                }
            }
            Some("EC") if key.get("crv").and_then(Value::as_str) == Some("P-256") => {
                if let (Some(x), Some(y)) = (b64(key, "x"), b64(key, "y"))
                    && x.len() == 32
                    && y.len() == 32
                {
                    let mut point = vec![4];
                    point.extend_from_slice(&x);
                    point.extend_from_slice(&y);
                    out.push(Key::Ec { kid, point });
                }
            }
            _ => {}
        }
    }
    if out.is_empty() {
        return Err("no RSA or P-256 signature key in it".into());
    }
    Ok(out)
}

/// Whether `signature` is `key`'s over `signed`.
#[cfg(feature = "tls")]
fn verify(key: &Key, signed: &str, signature: &[u8]) -> bool {
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED, RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents, UnparsedPublicKey};
    match key {
        Key::Rsa { n, e, .. } => RsaPublicKeyComponents { n, e }.verify(&RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), signature).is_ok(),
        Key::Ec { point, .. } => UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point).verify(signed.as_bytes(), signature).is_ok(),
    }
}

#[cfg(not(feature = "tls"))]
fn verify(_: &Key, _: &str, _: &[u8]) -> bool {
    false
}

/// The JWKS file, re-read when it changes.
struct KeyFile {
    stamp: Option<(Option<SystemTime>, u64)>,
    keys: Vec<Key>,
    error: Option<String>,
}

/// Checks bearer tokens against one OAuth configuration.
pub(super) struct Validator {
    config: OAuth,
    metadata_url: String,
    metadata_path: String,
    keys: Mutex<KeyFile>,
}

impl Validator {
    /// Starts checking: the configuration must hold together and the JWKS must hold a key now.
    pub(super) fn new(config: &OAuth) -> io::Result<Validator> {
        if !cfg!(feature = "tls") {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "this build of simee has no OAuth (built with `--no-default-features`): build it with `--features tls`",
            ));
        }
        config.check()?;
        let validator = Validator {
            metadata_url: config.metadata_url()?,
            metadata_path: config.metadata_path()?,
            config: config.clone(),
            keys: Mutex::new(KeyFile { stamp: None, keys: Vec::new(), error: None }),
        };
        let mut file = validator.keys.lock().unwrap_or_else(|e| e.into_inner());
        validator.refresh(&mut file);
        if file.keys.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {}", config.jwks.display(), file.error.as_deref().unwrap_or("no key")),
            ));
        }
        drop(file);
        Ok(validator)
    }

    fn refresh(&self, file: &mut KeyFile) {
        let meta = std::fs::metadata(&self.config.jwks).ok();
        let stamp = meta.as_ref().map(|m| (m.modified().ok(), m.len()));
        if stamp.is_some() && stamp == file.stamp {
            return;
        }
        let read = || -> Result<Vec<Key>, String> {
            let meta = meta.as_ref().ok_or("cannot be read")?;
            if meta.len() > MAX_JWKS {
                return Err("larger than a key set".into());
            }
            let text = std::fs::read_to_string(&self.config.jwks).map_err(|e| e.to_string())?;
            parse_jwks(&text)
        };
        match read() {
            Ok(keys) => {
                file.keys = keys;
                file.error = None;
                file.stamp = stamp;
            }
            Err(e) => {
                // Fail closed: a reload replaces the key set whatever the file now holds, so a
                // deleted file, an empty set or one of key types we can't use revokes every key
                // (the old ones must not stay trusted). The file is read again on the next request
                // until it is good, so a rewrite in progress costs a few 401s, not a restart.
                if file.error.as_ref() != Some(&e) {
                    sim_core::serve_log::warn(
                        "sim_mcp",
                        &format!("simee mcp: {}: {e}; trusting no OAuth token until it is fixed", self.config.jwks.display()),
                    );
                    file.error = Some(e);
                }
                file.keys.clear();
                file.stamp = None;
            }
        }
    }

    /// The path the metadata document is served at.
    pub(super) fn metadata_path(&self) -> &str {
        &self.metadata_path
    }

    pub(super) fn metadata_url(&self) -> &str {
        &self.metadata_url
    }

    pub(super) fn metadata(&self) -> String {
        self.config.metadata().to_string()
    }

    /// Checks an `Authorization` header's bearer token.
    pub(super) fn check(&self, authorization: Option<&str>) -> Result<Grant, Refusal> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        self.check_at(authorization, now)
    }

    fn check_at(&self, authorization: Option<&str>, now: u64) -> Result<Grant, Refusal> {
        let token = authorization.and_then(super::bearer).ok_or(Refusal::Missing)?;
        let invalid = |why: &str| Refusal::Invalid(why.to_owned());
        let parts = parts(token).map_err(|why| Refusal::Invalid(why.to_owned()))?;
        let alg = parts.header.get("alg").and_then(Value::as_str).unwrap_or("");
        if alg != "RS256" && alg != "ES256" {
            return Err(Refusal::Invalid(format!("the signature algorithm `{}` is not accepted (RS256 and ES256 are)", quoted(alg))));
        }
        // RFC 9068 §4: an access token's `typ` is `at+jwt` (or `application/at+jwt`), which keeps an
        // ID token or another JWT the issuer signs with the same key from passing as one.
        let typ = parts.header.get("typ").and_then(Value::as_str).unwrap_or("");
        if !(typ.eq_ignore_ascii_case("at+jwt") || typ.eq_ignore_ascii_case("application/at+jwt")) {
            return Err(Refusal::Invalid(format!("the token type `{}` is not an access token (typ: at+jwt)", quoted(typ))));
        }
        if parts.header.get("crit").is_some() {
            return Err(invalid("a critical header is not understood"));
        }
        let kid = parts.header.get("kid").and_then(Value::as_str);
        let mut file = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        self.refresh(&mut file);
        // A named key is the one; with no `kid`, any key of the algorithm.
        let verified = file
            .keys
            .iter()
            .filter(|k| k.alg() == alg && (kid.is_none() || k.kid() == kid))
            .any(|k| verify(k, parts.signed, &parts.signature));
        drop(file);
        if !verified {
            return Err(invalid("the signature does not verify"));
        }
        check_claims(&self.config, &parts.claims, now)
    }
}

#[cfg(all(test, feature = "tls"))]
pub(super) mod tests;
