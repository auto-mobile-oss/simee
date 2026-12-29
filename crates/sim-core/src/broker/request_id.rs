//! `session_open`'s `request_id` (#5478, docs/design/session-broker.md "Delivery on replay"): which ids
//! are taken, and the digests the broker keeps instead of them. Whoever knows an id gets its session
//! back, a scoped token included, so an id must be one nobody guesses, and is never stored or shown.

use serde_json::Value;
use sha2::{Digest, Sha256};

/// 26 base32 characters carry 130 bits.
const MIN_BASE32: usize = 26;
const MAX_BASE32: usize = 128;
/// Fewer different characters than this in an id isn't randomness: under 1 random id in 10^11 has so few.
const MIN_DISTINCT: usize = 6;

/// Whether `id` can carry the 122 random bits an id needs: a version 4 UUID, or 26 or more characters
/// of base32 (`A`-`Z`, `2`-`7`). A ULID (80 random bits) and a name are neither.
pub fn check(id: &str) -> Result<(), String> {
    let id = id.to_ascii_lowercase();
    let shape = uuid_v4(&id) || (MIN_BASE32..=MAX_BASE32).contains(&id.len()) && id.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'));
    let distinct = id.bytes().collect::<std::collections::BTreeSet<u8>>().len();
    if shape && distinct >= MIN_DISTINCT {
        return Ok(());
    }
    Err("request_id needs at least 122 random bits, since it gives its session to whoever has it: a version 4 UUID, or 26 or more \
         random base32 characters (A-Z, 2-7)"
        .into())
}

fn uuid_v4(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            14 => b == b'4',
            19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
            _ => b.is_ascii_hexdigit(),
        })
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// What is kept of an id. An id is random enough that a plain digest can't be searched.
pub fn digest(id: &str) -> String {
    hex(id.to_ascii_lowercase().as_bytes())
}

/// What is kept of the parameters an id came with, to tell a retry from another request. A null is a
/// parameter that isn't given, and the order of keys is nothing.
pub fn params_digest(params: &Value) -> String {
    fn plain(v: &Value) -> Value {
        match v {
            Value::Object(fields) => {
                let mut kept: Vec<_> = fields.iter().filter(|(_, v)| !v.is_null()).collect();
                kept.sort_by_key(|(k, _)| k.as_str());
                Value::Array(kept.into_iter().map(|(k, v)| Value::Array(vec![k.as_str().into(), plain(v)])).collect())
            }
            Value::Array(items) => Value::Array(items.iter().map(plain).collect()),
            other => other.clone(),
        }
    }
    let mut params = params.clone();
    if let Some(fields) = params.as_object_mut() {
        fields.remove("request_id");
        fields.remove("reissue");
    }
    hex(plain(&params).to_string().as_bytes())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const UUID: &str = "3f2b8c1e-7a4d-4e9b-9c61-5d0a8e7f2b34";

    #[test]
    fn an_id_needs_the_bits_of_a_random_uuid() {
        for good in [UUID, &UUID.to_uppercase(), "K7QX2MZP4RWTA6YHN3BVCJ5DGE", "k7qx2mzp4rwta6yhn3bvcj5dgesf2l"] {
            assert_eq!(check(good), Ok(()), "{good}");
        }
        for bad in [
            "",
            "retry-1",
            "checkout-test-run-of-tuesday-morning",
            // A version 1 UUID, a UUID without its dashes and a ULID.
            "3f2b8c1e-7a4d-1e9b-9c61-5d0a8e7f2b34",
            "3f2b8c1e7a4d4e9b9c615d0a8e7f2b34",
            "01ARZ3NDEKTSV4RRFFQ69G5FAV",
            // One character short, and the right shape with nothing random in it.
            "K7QX2MZP4RWTA6YHN3BVCJ5DG",
            "AAAAAAAAAAAAAAAAAAAAAAAAAA",
            "00000000-0000-4000-8000-000000000000",
        ] {
            let why = check(bad).expect_err(bad);
            assert!(why.contains("122 random bits") && (bad.is_empty() || !why.contains(bad)), "{why}");
        }
    }

    #[test]
    fn a_digest_is_of_the_id_whatever_its_case_and_holds_none_of_it() {
        assert_eq!(digest(UUID), digest(&UUID.to_uppercase()));
        assert_eq!(digest(UUID).len(), 64);
        assert!(!digest(UUID).contains(&UUID[..8]));
    }

    #[test]
    fn the_same_parameters_have_one_digest() {
        let p = json!({"requirements": {"platform": "android", "os": {"major": 16}}, "timeout_s": 60});
        let mut same = json!({"timeout_s": 60, "requirements": {"os": {"major": 16}, "platform": "android"}, "label": null});
        (same["request_id"], same["reissue"]) = (json!(UUID), json!(true));
        assert_eq!(params_digest(&p), params_digest(&same));
        for other in [
            json!({"requirements": {"platform": "android", "os": {"major": 15}}, "timeout_s": 60}),
            json!({"requirements": {"platform": "android", "os": {"major": 16}}}),
            json!({"requirements": {"platform": "android", "os": {"major": 16}}, "timeout_s": 60, "label": "a"}),
        ] {
            assert_ne!(params_digest(&p), params_digest(&other), "{other}");
        }
    }
}
