//! AWS Signature Version 4 for a `GET`, as request headers: pure, with the time passed in.
//!
//! What is signed is the host, the path, the time, the empty body's digest and a session token.
//! `Range` isn't: curl adds it when it resumes, and a store accepts an unsigned one.

use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use super::aws_credentials::Credentials;
use super::{hash_bytes, hex};

const ALGORITHM: &str = "AWS4-HMAC-SHA256";

/// What a signature covers, apart from the headers.
struct Scope<'a> {
    /// `20130524T000000Z`.
    time: &'a str,
    region: &'a str,
    service: &'a str,
}

impl Scope<'_> {
    fn day(&self) -> &str {
        self.time.get(..8).unwrap_or(self.time)
    }

    fn text(&self) -> String {
        format!("{}/{}/{}/aws4_request", self.day(), self.region, self.service)
    }
}

fn mac(key: &[u8], text: &str) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    m.update(text.as_bytes());
    m.finalize().into_bytes().to_vec()
}

fn signing_key(secret: &str, scope: &Scope<'_>) -> Vec<u8> {
    let day = mac(format!("AWS4{secret}").as_bytes(), scope.day());
    mac(&mac(&mac(&day, scope.region), scope.service), "aws4_request")
}

/// The `Authorization` header's value for a `GET` with an empty body. `path` and `query` are
/// encoded already; `headers` have lower-case names and are all signed.
fn authorization(credentials: &Credentials, scope: &Scope<'_>, path: &str, query: &str, headers: &[(&str, &str)]) -> String {
    let mut headers = headers.to_vec();
    headers.sort_unstable();
    let names = headers.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(";");
    let lines: String = headers.iter().map(|(n, v)| format!("{n}:{v}\n")).collect();
    let request = format!("GET\n{path}\n{query}\n{lines}\n{names}\n{}", hash_bytes(b""));
    let to_sign = format!("{ALGORITHM}\n{}\n{}\n{}", scope.time, scope.text(), hash_bytes(request.as_bytes()));
    let signature = hex(&mac(&signing_key(credentials.secret_key.expose(), scope), &to_sign));
    format!("{ALGORITHM} Credential={}/{}, SignedHeaders={names}, Signature={signature}", credentials.access_key, scope.text())
}

/// `20130524T000000Z`.
fn time_text(at: SystemTime) -> String {
    let ms = at.duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let iso = sim_core::clock::iso8601(ms);
    let seconds = iso.split(['.', 'Z']).next().unwrap_or_default();
    format!("{}Z", seconds.replace(['-', ':'], ""))
}

/// The headers (`name: value`) that sign a `GET` of `path` and `query` on the S3 store `host`, which
/// has its port when that isn't the scheme's own. `path` and `query` are encoded already, and the
/// query's parameters are in the order of their names.
pub(super) fn s3_get(credentials: &Credentials, host: &str, path: &str, query: &str, region: &str, at: SystemTime) -> Vec<String> {
    let (time, body) = (time_text(at), hash_bytes(b""));
    let mut signed = vec![("host", host), ("x-amz-content-sha256", body.as_str()), ("x-amz-date", time.as_str())];
    if let Some(token) = &credentials.token {
        signed.push(("x-amz-security-token", token.expose()));
    }
    let scope = Scope { time: &time, region, service: "s3" };
    let authorization = authorization(credentials, &scope, path, query, &signed);
    // curl sends `Host` itself.
    let mut out: Vec<String> = signed.iter().skip(1).map(|(n, v)| format!("{n}: {v}")).collect();
    out.push(format!("authorization: {authorization}"));
    out
}

/// The vectors marked "published" are AWS's: the S3 API reference's "Examples: Signature
/// Calculations" and the general Signature Version 4 examples. Each was also computed with
/// Python's `hmac`.
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const TIME: &str = "20130524T000000Z";

    fn s3_example() -> Credentials {
        Credentials::new("AKIAIOSFODNN7EXAMPLE", "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", None).expect("credentials")
    }

    fn suite_example() -> Credentials {
        Credentials::new("AKIDEXAMPLE", "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY", None).expect("credentials")
    }

    fn at() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_369_353_600)
    }

    #[test]
    fn the_time_is_utc_without_separators() {
        assert_eq!(time_text(at()), TIME);
        assert_eq!(time_text(UNIX_EPOCH + Duration::from_millis(1_440_938_160_999)), "20150830T123600Z");
    }

    #[test]
    fn the_published_signing_key() {
        let scope = Scope { time: "20150830T123600Z", region: "us-east-1", service: "iam" };
        let key = signing_key("wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY", &scope);
        assert_eq!(hex(&key), "c4afb1cc5771d871763a393e44b703571b55cc28424d1a5e86da6ed3c154a4b9");
    }

    #[test]
    fn the_published_get_vanilla() {
        let scope = Scope { time: "20150830T123600Z", region: "us-east-1", service: "service" };
        let got =
            authorization(&suite_example(), &scope, "/", "", &[("x-amz-date", "20150830T123600Z"), ("host", "example.amazonaws.com")]);
        assert_eq!(
            got,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, \
             Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
        );
    }

    #[test]
    fn the_published_s3_gets() {
        let scope = Scope { time: TIME, region: "us-east-1", service: "s3" };
        let base = [("host", "examplebucket.s3.amazonaws.com"), ("x-amz-content-sha256", EMPTY), ("x-amz-date", TIME)];
        let mut ranged = base.to_vec();
        ranged.push(("range", "bytes=0-9"));
        for (path, query, headers, signature) in [
            ("/test.txt", "", ranged.as_slice(), "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"),
            ("/", "lifecycle=", &base, "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543"),
            ("/", "max-keys=2&prefix=J", &base, "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"),
        ] {
            let got = authorization(&s3_example(), &scope, path, query, headers);
            assert!(got.ends_with(&format!("Signature={signature}")), "{path}?{query}: {got}");
        }
    }

    /// Not a published one: the expected value is from Python's `hmac` alone.
    #[test]
    fn a_session_token_and_a_port_are_signed() {
        let credentials = Credentials::new("AKIAIOSFODNN7EXAMPLE", "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", Some("TOKEN/EXAMPLE=="));
        let got = s3_get(&credentials.expect("credentials"), "127.0.0.1:9000", "/farm/ios%2B1/m.json", "", "eu-west-1", at());
        assert_eq!(
            got,
            [
                format!("x-amz-content-sha256: {EMPTY}"),
                format!("x-amz-date: {TIME}"),
                "x-amz-security-token: TOKEN/EXAMPLE==".into(),
                "authorization: AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/eu-west-1/s3/aws4_request, \
                 SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token, \
                 Signature=cf1f6ac92af910431072e1c143f168df8d939fb9fe60f39decd203302f2fb751"
                    .into(),
            ]
        );
    }
}
