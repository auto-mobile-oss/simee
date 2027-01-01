//! Android key attestation (#3437): the extension (OID 1.3.6.1.4.1.11129.2.1.17) in the leaf of a
//! certificate chain, read. `parse` reports what the chain says: the versions, the security levels,
//! the challenge, the attested app (package names, versions, signature digests), the root of trust
//! and the chain's subjects and issuers in order. It checks that each certificate's issuer is the
//! next one's subject, and never verifies a signature.

use base64::Engine as _;
use serde_json::{Value, json};
use sim_core::cert::{self, Cert};

/// The extension's OID, DER contents.
const OID: [u8; 10] = [0x2b, 0x06, 0x01, 0x04, 0x01, 0xd6, 0x79, 0x02, 0x01, 0x11];
/// `[704]`, the authorization list's root of trust, and `[709]`, its application id.
const TAG_ROOT_OF_TRUST: u32 = 704;
const TAG_APPLICATION_ID: u32 = 709;

/// Where a key lives or a statement was made (`SecurityLevel` in the attestation schema).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecurityLevel {
    Software,
    TrustedEnvironment,
    StrongBox,
    /// A value the schema doesn't name.
    Other(u64),
}

impl SecurityLevel {
    fn from_code(code: u64) -> SecurityLevel {
        match code {
            0 => SecurityLevel::Software,
            1 => SecurityLevel::TrustedEnvironment,
            2 => SecurityLevel::StrongBox,
            n => SecurityLevel::Other(n),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SecurityLevel::Software => "software",
            SecurityLevel::TrustedEnvironment => "trusted_environment",
            SecurityLevel::StrongBox => "strongbox",
            SecurityLevel::Other(_) => "other",
        }
    }
}

/// The device's boot state as the bootloader reported it (`VerifiedBootState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifiedBootState {
    Verified,
    SelfSigned,
    Unverified,
    Failed,
    Other(u64),
}

impl VerifiedBootState {
    fn from_code(code: u64) -> VerifiedBootState {
        match code {
            0 => VerifiedBootState::Verified,
            1 => VerifiedBootState::SelfSigned,
            2 => VerifiedBootState::Unverified,
            3 => VerifiedBootState::Failed,
            n => VerifiedBootState::Other(n),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            VerifiedBootState::Verified => "verified",
            VerifiedBootState::SelfSigned => "self_signed",
            VerifiedBootState::Unverified => "unverified",
            VerifiedBootState::Failed => "failed",
            VerifiedBootState::Other(_) => "other",
        }
    }
}

/// The attested key's root of trust.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootOfTrust {
    /// The verified boot key, lowercase hex.
    pub verified_boot_key: String,
    pub device_locked: bool,
    pub verified_boot_state: VerifiedBootState,
    /// The verified boot hash, lowercase hex (attestation version 3 and later).
    pub verified_boot_hash: Option<String>,
}

/// One package in `attestationApplicationId`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub version: u64,
}

/// `attestationApplicationId`: the apps that can use the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppId {
    pub packages: Vec<Package>,
    /// SHA-256 digests of the signing certificates, lowercase hex.
    pub signature_digests: Vec<String>,
}

/// One certificate of the chain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub subject: String,
    pub issuer: String,
}

/// What the leaf's attestation extension says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attestation {
    pub attestation_version: u64,
    pub attestation_security_level: SecurityLevel,
    pub keymaster_version: u64,
    pub keymaster_security_level: SecurityLevel,
    /// The challenge the caller gave, lowercase hex.
    pub challenge: String,
    pub unique_id: String,
    pub app_id: Option<AppId>,
    pub root_of_trust: Option<RootOfTrust>,
    /// Leaf first.
    pub chain: Vec<Link>,
}

impl Attestation {
    /// The attestation as `keystore {action: attestation}` answers it. A level or state the schema
    /// doesn't name is `other`; `app` and `root_of_trust` are null when the leaf has none.
    pub fn to_json(&self) -> Value {
        json!({
            "attestation_version": self.attestation_version,
            "attestation_security_level": self.attestation_security_level.as_str(),
            "keymaster_version": self.keymaster_version,
            "keymaster_security_level": self.keymaster_security_level.as_str(),
            "challenge": self.challenge,
            "app": self.app_id.as_ref().map(|a| json!({
                "packages": a.packages.iter().map(|p| json!({"name": p.name, "version": p.version})).collect::<Vec<_>>(),
                "signature_digests": a.signature_digests,
            })),
            "root_of_trust": self.root_of_trust.as_ref().map(|r| json!({
                "verified_boot_key": r.verified_boot_key,
                "device_locked": r.device_locked,
                "verified_boot_state": r.verified_boot_state.as_str(),
                "verified_boot_hash": r.verified_boot_hash,
            })),
            "chain": self.chain.iter().map(|l| json!({"subject": l.subject, "issuer": l.issuer})).collect::<Vec<_>>(),
        })
    }
}

/// Reads a chain of base64 DER certificates (leaf first), as CtrlProxy exports it.
pub fn parse_base64<S: AsRef<str>>(chain: &[S]) -> Result<Attestation, String> {
    let ders = chain
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let text: String = c.as_ref().split_whitespace().collect();
            base64::engine::general_purpose::STANDARD.decode(text).map_err(|e| format!("certificate {i}: not base64: {e}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    parse(&ders)
}

/// Reads a chain of DER certificates, leaf first.
pub fn parse(chain: &[Vec<u8>]) -> Result<Attestation, String> {
    if chain.is_empty() {
        return Err("empty chain: give the leaf and the certificates above it".into());
    }
    let certs = chain
        .iter()
        .enumerate()
        .map(|(i, der)| Cert::from_der(der).map_err(|e| format!("certificate {i}: {e} (truncated or not DER)")))
        .collect::<Result<Vec<_>, _>>()?;
    for (i, pair) in certs.windows(2).enumerate() {
        if pair[0].issuer != pair[1].subject {
            return Err(format!(
                "chain out of order: certificate {i} is issued by \"{}\" but certificate {} is \"{}\"",
                pair[0].issuer,
                i + 1,
                pair[1].subject
            ));
        }
    }
    let value = extension(&chain[0]).ok_or("the leaf has no key attestation extension (1.3.6.1.4.1.11129.2.1.17)")?;
    let mut out = key_description(value).ok_or("the key attestation extension is malformed")?;
    out.chain = certs.iter().map(|c| Link { subject: c.subject.clone(), issuer: c.issuer.clone() }).collect();
    Ok(out)
}

/// The extension's value (the contents of its OCTET STRING) in `cert`.
fn extension(cert: &[u8]) -> Option<&[u8]> {
    let (0x30, list, _, _) = cert::element(cert::tbs(cert)?.extensions?)? else { return None };
    for (_, ext, _, _) in cert::elements(list)? {
        let parts = cert::elements(ext)?;
        if parts.first().is_some_and(|(t, oid, _, _)| *t == 0x06 && *oid == OID) {
            return parts.iter().rev().find(|(t, ..)| *t == 0x04).map(|(_, v, _, _)| *v);
        }
    }
    None
}

fn key_description(value: &[u8]) -> Option<Attestation> {
    let (0x30, seq, _, _) = cert::element(value)? else { return None };
    let f = cert::elements(seq)?;
    if f.len() < 8 || f[6].0 != 0x30 || f[7].0 != 0x30 {
        return None;
    }
    let level = |i: usize| (f[i].0 == 0x0a).then(|| integer(f[i].1)).flatten().map(SecurityLevel::from_code);
    // softwareEnforced, then teeEnforced: what each says, the TEE's first.
    let lists = [f[7].1, f[6].1];
    let find = |tag: u32| lists.iter().find_map(|l| tagged(l, tag));
    Some(Attestation {
        attestation_version: integer(f[0].1)?,
        attestation_security_level: level(1)?,
        keymaster_version: integer(f[2].1)?,
        keymaster_security_level: level(3)?,
        challenge: cert::hex(f[4].1),
        unique_id: cert::hex(f[5].1),
        app_id: find(TAG_APPLICATION_ID).and_then(app_id),
        root_of_trust: find(TAG_ROOT_OF_TRUST).and_then(root_of_trust),
        chain: Vec::new(),
    })
}

/// The contents of `[tag]` in an authorization list, which is the explicit wrapper's value.
fn tagged(mut list: &[u8], want: u32) -> Option<&[u8]> {
    while !list.is_empty() {
        let (tag, contents, rest) = context_element(list)?;
        if tag == want {
            return Some(contents);
        }
        list = rest;
    }
    None
}

/// One context-specific constructed element: its tag number, contents and what follows it.
/// Authorization-list tags run past 30, so the tag takes more than one byte.
fn context_element(b: &[u8]) -> Option<(u32, &[u8], &[u8])> {
    let (&first, mut rest) = b.split_first()?;
    if first & 0xe0 != 0xa0 {
        return None;
    }
    let mut tag = u32::from(first & 0x1f);
    if tag == 0x1f {
        tag = 0;
        loop {
            let (&x, r) = rest.split_first()?;
            rest = r;
            tag = tag.checked_mul(128)?.checked_add(u32::from(x & 0x7f))?;
            if x & 0x80 == 0 {
                break;
            }
        }
    }
    let (&l0, after) = rest.split_first()?;
    let (len, after) = if l0 < 0x80 {
        (usize::from(l0), after)
    } else {
        let n = usize::from(l0 & 0x7f);
        if n == 0 || n > 4 || after.len() < n {
            return None;
        }
        (after[..n].iter().fold(0usize, |a, &x| (a << 8) | usize::from(x)), &after[n..])
    };
    (after.len() >= len).then(|| (tag, &after[..len], &after[len..]))
}

/// A DER INTEGER or ENUMERATED's value, `None` when it is negative or wider than 64 bits.
fn integer(b: &[u8]) -> Option<u64> {
    if b.first().is_none_or(|x| x & 0x80 != 0) {
        return None;
    }
    let b = &b[b.iter().take_while(|x| **x == 0).count().min(b.len() - 1)..];
    if b.len() > 8 {
        return None;
    }
    Some(b.iter().fold(0u64, |a, &x| (a << 8) | u64::from(x)))
}

/// `[704]`'s contents: `[ OCTET key, BOOLEAN locked, ENUMERATED state, OCTET hash ]`.
fn root_of_trust(wrapped: &[u8]) -> Option<RootOfTrust> {
    let (0x30, seq, _, _) = cert::element(wrapped)? else { return None };
    let f = cert::elements(seq)?;
    if f.len() < 3 || f[0].0 != 0x04 || f[1].0 != 0x01 || f[2].0 != 0x0a {
        return None;
    }
    Some(RootOfTrust {
        verified_boot_key: cert::hex(f[0].1),
        device_locked: f[1].1.first().is_some_and(|b| *b != 0),
        verified_boot_state: VerifiedBootState::from_code(integer(f[2].1)?),
        verified_boot_hash: f.get(3).filter(|e| e.0 == 0x04).map(|e| cert::hex(e.1)),
    })
}

/// `[709]`'s contents: an OCTET STRING holding
/// `SEQUENCE { SET OF SEQUENCE { OCTET name, INTEGER version }, SET OF OCTET digest }`.
fn app_id(wrapped: &[u8]) -> Option<AppId> {
    let (0x04, inner, _, _) = cert::element(wrapped)? else { return None };
    let (0x30, seq, _, _) = cert::element(inner)? else { return None };
    let f = cert::elements(seq)?;
    if f.len() < 2 || f[0].0 != 0x31 || f[1].0 != 0x31 {
        return None;
    }
    let packages = cert::elements(f[0].1)?
        .into_iter()
        .map(|(_, info, _, _)| {
            let p = cert::elements(info)?;
            let name = p.first().filter(|e| e.0 == 0x04)?;
            Some(Package { name: String::from_utf8(name.1.to_vec()).ok()?, version: integer(p.get(1)?.1)? })
        })
        .collect::<Option<Vec<_>>>()?;
    let signature_digests = cert::elements(f[1].1)?.into_iter().map(|(_, d, _, _)| cert::hex(d)).collect();
    Some(AppId { packages, signature_digests })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// Captured 2026-11-04 on an API 35 emulator (`testdata/attestation/provenance.jsonc`).
    const CHAIN: &str = include_str!("../testdata/attestation/emulator-api35-attestation-chain.json");

    fn chain() -> Vec<Vec<u8>> {
        let v: serde_json::Value = serde_json::from_str(CHAIN).unwrap();
        v["chainBase64Der"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| base64::engine::general_purpose::STANDARD.decode(c.as_str().unwrap()).unwrap())
            .collect()
    }

    // The expected values below were read once with `openssl asn1parse -inform der -in leaf.der`
    // and `-strparse` at the extension's OCTET STRING.
    #[test]
    fn captured_chain_decodes_field_by_field() {
        let a = parse(&chain()).unwrap();
        assert_eq!(a.attestation_version, 300);
        assert_eq!(a.attestation_security_level, SecurityLevel::Software);
        assert_eq!(a.keymaster_version, 300);
        assert_eq!(a.keymaster_security_level, SecurityLevel::Software);
        assert_eq!(a.challenge, "be3b86ecbcf4f3643a6ec807dd42a4bcc4ff59aa0075654077eaed41c260afc7");
        assert_eq!(a.unique_id, "");
        let app = a.app_id.unwrap();
        assert_eq!(app.packages, [Package { name: "dev.jasonpearson.automobile.ctrlproxy".into(), version: 1 }]);
        assert_eq!(app.signature_digests, ["74a1088f89062386e0c1e8221c4753a0b4f48fee6e5ebe5f67358d9204ceddfb"]);
        let rot = a.root_of_trust.unwrap();
        assert_eq!(rot.verified_boot_key, "00".repeat(32));
        assert!(!rot.device_locked);
        assert_eq!(rot.verified_boot_state, VerifiedBootState::Unverified);
        assert_eq!(rot.verified_boot_hash, Some("00".repeat(32)));
    }

    #[test]
    fn captured_chain_lists_subjects_and_issuers_in_order() {
        let a = parse(&chain()).unwrap();
        let got: Vec<(&str, &str)> = a.chain.iter().map(|l| (l.subject.as_str(), l.issuer.as_str())).collect();
        let tee = "CN=e434ec9389878934dfe5810c02773c2f, O=TEE";
        let ca = "O=Google Test LLC, CN=Droid Unregistered Device CA";
        assert_eq!(got, [("CN=Android Keystore Key", tee), (tee, ca), (ca, ca)]);
    }

    #[test]
    fn the_captured_chain_as_json() {
        let v = parse(&chain()).unwrap().to_json();
        assert_eq!((&v["attestation_version"], &v["attestation_security_level"]), (&json!(300), &json!("software")));
        assert_eq!((&v["keymaster_version"], &v["keymaster_security_level"]), (&json!(300), &json!("software")));
        assert_eq!(v["app"]["packages"], json!([{"name": "dev.jasonpearson.automobile.ctrlproxy", "version": 1}]));
        assert_eq!(v["root_of_trust"]["verified_boot_state"], "unverified");
        assert_eq!(v["root_of_trust"]["device_locked"], false);
        assert_eq!(v["chain"][0]["subject"], "CN=Android Keystore Key");
        assert_eq!(v["chain"].as_array().map(Vec::len), Some(3));
    }

    #[test]
    fn base64_form_agrees() {
        let v: serde_json::Value = serde_json::from_str(CHAIN).unwrap();
        let text: Vec<&str> = v["chainBase64Der"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect();
        assert_eq!(parse_base64(&text).unwrap(), parse(&chain()).unwrap());
        assert!(parse_base64(&["***"]).unwrap_err().contains("not base64"));
    }

    #[test]
    fn a_reordered_chain_is_refused() {
        let mut c = chain();
        c.swap(1, 2);
        let e = parse(&c).unwrap_err();
        assert!(e.contains("chain out of order") && e.contains("certificate 0"), "{e}");
    }

    #[test]
    fn a_truncated_certificate_is_refused() {
        let mut c = chain();
        let n = c[1].len();
        c[1].truncate(n - 10);
        let e = parse(&c).unwrap_err();
        assert!(e.contains("certificate 1") && e.contains("truncated"), "{e}");
    }

    #[test]
    fn a_leaf_without_the_extension_is_refused() {
        // The intermediate carries no attestation extension, so as a leaf it has none to read.
        let c = chain()[1..].to_vec();
        let e = parse(&c).unwrap_err();
        assert!(e.contains("no key attestation extension"), "{e}");
    }

    #[test]
    fn an_empty_chain_is_refused() {
        assert!(parse(&[]).unwrap_err().contains("empty chain"));
    }

    #[test]
    fn a_single_leaf_reads_without_links_to_check() {
        let a = parse(&chain()[..1]).unwrap();
        assert_eq!(a.chain.len(), 1);
    }

    #[test]
    fn tag_numbers_past_thirty_read() {
        // [704] = 0xbf 0x85 0x40, length 3, contents.
        assert_eq!(context_element(&[0xbf, 0x85, 0x40, 0x03, 1, 2, 3, 9]), Some((704, &[1u8, 2, 3][..], &[9u8][..])));
        assert_eq!(context_element(&[0xa1, 0x00]), Some((1, &[][..], &[][..])));
        assert_eq!(context_element(&[0xbf, 0x85, 0x40, 0x03, 1]), None);
        assert_eq!(context_element(&[0x30, 0x00]), None);
    }

    #[test]
    fn integers_read_as_unsigned() {
        assert_eq!(integer(&[0x01, 0x2c]), Some(300));
        assert_eq!(integer(&[0x00, 0xff]), Some(255));
        assert_eq!(integer(&[0xff]), None);
        assert_eq!(integer(&[]), None);
        assert_eq!(integer(&[1; 9]), None);
        assert_eq!(integer(&[0, 0, 0x7f]), Some(127));
    }
}
