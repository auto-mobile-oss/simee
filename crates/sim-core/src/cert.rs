//! Certificates as a device's trust store holds them (#685): PEM or DER in, what a person reads
//! out (subject, issuer, expiry, whether it is a CA) and how stores name it (the SHA-256 that
//! iOS's trust store and simee's API key it by, Android's `<subject_hash_old>.<n>` file name).
//!
//! Only what listing and installing need is read: the TBSCertificate's names, validity and basic
//! constraints. Nothing here verifies a signature; the device does that when it uses a root.

use base64::Engine as _;
use sha2::Digest as _;

/// Which of a device's trust stores a CA is in: the system's (the image's or runtime's own, and
/// on Android what simee added over it), or the user's (added roots).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Store {
    System,
    User,
}

impl Store {
    pub fn as_str(self) -> &'static str {
        match self {
            Store::System => "system",
            Store::User => "user",
        }
    }
}

/// One certificate, read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cert {
    /// The certificate, DER.
    pub der: Vec<u8>,
    /// SHA-256 of the DER, lowercase hex.
    pub sha256: String,
    /// The subject as RFC 4514 writes it, most specific first (`CN=Example Root CA, O=Example, C=US`).
    pub subject: String,
    /// The subject's common name, when it has one.
    pub common_name: Option<String>,
    /// The subject's organization, when it has one.
    pub organization: Option<String>,
    /// The issuer, as `subject` is written.
    pub issuer: String,
    /// Unix seconds it is valid from and until.
    pub not_before: i64,
    pub not_after: i64,
    /// Whether it may sign others: basic constraints say `cA`, or (a version 1 certificate, as
    /// some old roots are) it has none and signed itself.
    pub is_ca: bool,
    /// Whether its issuer is its subject (a root).
    pub self_signed: bool,
    /// Its subject Name, DER: what Android's file name hashes.
    subject_der: Vec<u8>,
}

impl Cert {
    /// The first certificate in `bytes`: PEM text (anything around the block is ignored) or DER.
    pub fn parse(bytes: &[u8]) -> Result<Cert, String> {
        if let Some(der) = std::str::from_utf8(bytes).ok().and_then(|t| pem_blocks(t).into_iter().next()) {
            return Cert::from_der(&der);
        }
        if bytes.first() == Some(&0x30) {
            return Cert::from_der(bytes);
        }
        Err("not a certificate: give a PEM block (-----BEGIN CERTIFICATE-----) or DER".into())
    }

    /// What `cert_install` is given: PEM text, DER, or base64 DER with any whitespace.
    pub fn parse_text(text: &str) -> Result<Cert, String> {
        Cert::parse(text.as_bytes()).or_else(|e| {
            let der =
                base64::engine::general_purpose::STANDARD.decode(text.split_whitespace().collect::<String>()).map_err(|_| e.clone())?;
            Cert::from_der(&der).map_err(|_| e)
        })
    }

    /// The certificate `der` (exactly one element, nothing after it).
    pub fn from_der(der: &[u8]) -> Result<Cert, String> {
        let bad = |what: &str| format!("not a certificate: {what}");
        let (_, _, rest, whole) = element(der).ok_or_else(|| bad("not DER"))?;
        if !rest.is_empty() {
            return Err(bad("bytes after the certificate"));
        }
        let t = tbs(whole).ok_or_else(|| bad("no TBSCertificate"))?;
        let (not_before, not_after) = validity(t.validity).ok_or_else(|| bad("unreadable validity"))?;
        let subject = name(t.subject).ok_or_else(|| bad("unreadable subject"))?;
        let issuer = name(t.issuer).ok_or_else(|| bad("unreadable issuer"))?;
        let attr = |key: &str| subject.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        let self_signed = t.subject == t.issuer;
        let is_ca = match t.extensions.and_then(basic_constraints) {
            Some(ca) => ca,
            None => t.version == 0 && self_signed,
        };
        Ok(Cert {
            der: whole.to_vec(),
            sha256: hex(&sha2::Sha256::digest(whole)),
            common_name: attr("CN"),
            organization: attr("O"),
            subject: display_name(&subject),
            issuer: display_name(&issuer),
            not_before,
            not_after,
            is_ca,
            self_signed,
            subject_der: t.subject.to_vec(),
        })
    }

    /// What a list shows for it: its common name, else its organization, else its subject.
    pub fn label(&self) -> &str {
        self.common_name.as_deref().or(self.organization.as_deref()).filter(|s| !s.is_empty()).unwrap_or(&self.subject)
    }

    /// The day it expires, `YYYY-MM-DD` (UTC).
    pub fn expires(&self) -> String {
        date(self.not_after)
    }

    /// Whether it has expired at Unix second `now`.
    pub fn expired(&self, now: i64) -> bool {
        now > self.not_after
    }

    /// OpenSSL's `subject_hash_old`: the first four bytes of the MD5 of the subject Name's DER,
    /// little-endian, as eight hex digits. Android's CA stores name each file `<this>.<n>`.
    pub fn subject_hash_old(&self) -> String {
        let d = md5(&self.subject_der);
        format!("{:08x}", u32::from_le_bytes([d[0], d[1], d[2], d[3]]))
    }

    /// The certificate as PEM, written afresh from its DER (64 columns): only base64 and the
    /// armor lines, whatever text came with it.
    pub fn pem(&self) -> String {
        let b64 = base64::engine::general_purpose::STANDARD.encode(&self.der);
        let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
        for line in b64.as_bytes().chunks(64) {
            out.push_str(&String::from_utf8_lossy(line));
            out.push('\n');
        }
        out.push_str("-----END CERTIFICATE-----\n");
        out
    }
}

/// Every `CERTIFICATE` block in a PEM text, DER (a block that doesn't decode is skipped).
pub fn pem_blocks(text: &str) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut body: Option<String> = None;
    for line in text.lines().map(str::trim) {
        match &mut body {
            None if line == "-----BEGIN CERTIFICATE-----" => body = Some(String::new()),
            None => {}
            Some(b) if line.starts_with("-----END CERTIFICATE-----") => {
                if let Ok(der) = base64::engine::general_purpose::STANDARD.decode(b.as_bytes()) {
                    out.push(der);
                }
                body = None;
            }
            Some(b) => b.push_str(line),
        }
    }
    out
}

/// How many hex digits of a SHA-256 `certs` prints, and so the fewest `cert_remove` takes.
pub const FINGERPRINT_MIN: usize = 16;

/// A SHA-256 fingerprint, or its start, as given (any case, with or without `:`, `-` or spaces
/// between bytes), lowercase hex; or why it isn't one. At least [`FINGERPRINT_MIN`] digits: what
/// `certs` prints is enough.
pub fn fingerprint(given: &str) -> Result<String, String> {
    let hex: String = given.chars().filter(|c| !matches!(c, ':' | ' ' | '-')).collect();
    if (FINGERPRINT_MIN..=64).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(hex.to_ascii_lowercase())
    } else {
        Err(format!(
            "`{given}` isn't a SHA-256 fingerprint: {FINGERPRINT_MIN} to 64 hex digits (`certs` prints the first {FINGERPRINT_MIN}; \
             `certs --json` has all 64)"
        ))
    }
}

/// The one fingerprint among `all` that starts with `prefix` (from [`fingerprint`]): `None` when
/// none does, an error naming the candidates when several distinct ones do.
pub fn resolve<'a>(prefix: &str, all: impl IntoIterator<Item = &'a str>) -> Result<Option<String>, String> {
    let mut found: Vec<String> =
        all.into_iter().filter(|s| s.to_ascii_lowercase().starts_with(prefix)).map(str::to_ascii_lowercase).collect();
    found.sort();
    found.dedup();
    match found.len() {
        0 => Ok(None),
        1 => Ok(found.pop()),
        n => Err(format!("`{prefix}` starts {n} CAs: give more digits to pick one of {}", found.join(", "))),
    }
}

/// Every certificate found whole in `blob`, in order: a store file whose framing isn't known
/// (iOS's system `certsTable.data` keeps DER certificates between headers of its own). A
/// certificate starts wherever a SEQUENCE parses as one; scanning resumes after it.
pub fn scan(blob: &[u8]) -> Vec<Cert> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= blob.len() {
        if blob[i] == 0x30
            && matches!(blob[i + 1], 0x81..=0x83)
            && let Some((_, _, _, whole)) = element(&blob[i..])
            && let Ok(c) = Cert::from_der(whole)
        {
            i += whole.len();
            out.push(c);
            continue;
        }
        i += 1;
    }
    out
}

/// The file name a certificate takes in an Android CA store, given its `subject_hash_old` and
/// SHA-256 and the store's files as (name, SHA-256): the name it already has there (and `true`),
/// or the first `<hash>.<n>` free (and `false`). Certificates whose subjects hash alike take the
/// next `n`, as Android's own store does.
pub fn store_name(hash: &str, sha256: &str, existing: &[(String, String)]) -> (String, bool) {
    let ours = |n: &str| n.strip_prefix(hash).and_then(|r| r.strip_prefix('.')).is_some_and(|r| r.parse::<u32>().is_ok());
    if let Some((n, _)) = existing.iter().find(|(n, s)| ours(n) && s.eq_ignore_ascii_case(sha256)) {
        return (n.clone(), true);
    }
    let n = (0u32..).find(|n| !existing.iter().any(|(e, _)| *e == format!("{hash}.{n}"))).unwrap_or_default();
    (format!("{hash}.{n}"), false)
}

/// The bytes of a hex string (as SQLite's `hex()` writes a blob), or `None` if it isn't one.
pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| s.get(i..i + 2).and_then(|b| u8::from_str_radix(b, 16).ok())).collect()
}

/// A Unix second's UTC date, `YYYY-MM-DD`.
pub fn date(unix: i64) -> String {
    let (y, m, d) = civil(unix.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// A Unix millisecond's UTC time, `YYYY-MM-DD HH:MM:SS`.
pub fn datetime_ms(unix_ms: i64) -> String {
    let secs = unix_ms.div_euclid(1000);
    let rem = secs.rem_euclid(86_400);
    format!("{} {:02}:{:02}:{:02}", date(secs), rem / 3600, rem % 3600 / 60, rem % 60)
}

/// One DER element: its tag, its contents, what follows it, and the whole element.
pub(crate) type Element<'a> = (u8, &'a [u8], &'a [u8], &'a [u8]);

pub(crate) fn element(b: &[u8]) -> Option<Element<'_>> {
    let (&tag, rest) = b.split_first()?;
    let (&first, mut rest) = rest.split_first()?;
    let len = if first < 0x80 {
        usize::from(first)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n].iter().fold(0usize, |a, &x| (a << 8) | usize::from(x));
        rest = &rest[n..];
        len
    };
    if rest.len() < len {
        return None;
    }
    let whole_len = b.len() - rest.len() + len;
    Some((tag, &rest[..len], &rest[len..], &b[..whole_len]))
}

/// The elements in `b`, one after another; `None` if one doesn't parse.
pub(crate) fn elements(mut b: &[u8]) -> Option<Vec<Element<'_>>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let e = element(b)?;
        b = e.2;
        out.push(e);
    }
    Some(out)
}

/// What is read of a TBSCertificate (names whole, with tag and length).
pub(crate) struct Tbs<'a> {
    /// 0 for version 1, 2 for version 3.
    version: u8,
    issuer: &'a [u8],
    validity: &'a [u8],
    subject: &'a [u8],
    /// The contents of `[3]`: the Extensions SEQUENCE.
    pub(crate) extensions: Option<&'a [u8]>,
}

pub(crate) fn tbs(cert: &[u8]) -> Option<Tbs<'_>> {
    let (0x30, certificate, _, _) = element(cert)? else { return None };
    let (0x30, tbs, _, _) = element(certificate)? else { return None };
    let all = elements(tbs)?;
    let (version, fields) = match all.first() {
        Some((0xa0, v, _, _)) => (element(v).and_then(|(_, n, _, _)| n.first().copied()).unwrap_or(0), &all[1..]),
        _ => (0, &all[..]),
    };
    // serial, signature, issuer, validity, subject, subjectPublicKeyInfo, then tagged extras.
    if fields.len() < 6 || fields[2].0 != 0x30 || fields[3].0 != 0x30 || fields[4].0 != 0x30 {
        return None;
    }
    let extensions = fields[6..].iter().find(|(tag, ..)| *tag == 0xa3).map(|(_, c, _, _)| *c);
    Some(Tbs { version, issuer: fields[2].3, validity: fields[3].1, subject: fields[4].3, extensions })
}

/// The basic constraints extension's `cA`, if the extensions have one.
fn basic_constraints(exts: &[u8]) -> Option<bool> {
    let (0x30, list, _, _) = element(exts)? else { return None };
    for (_, ext, _, _) in elements(list)? {
        let parts = elements(ext)?;
        if parts.first().is_some_and(|(t, oid, _, _)| *t == 0x06 && *oid == [0x55, 0x1d, 0x13]) {
            let value = parts.iter().rev().find(|(t, ..)| *t == 0x04)?.1;
            let (_, seq, _, _) = element(value)?;
            return Some(elements(seq)?.first().is_some_and(|(t, v, _, _)| *t == 0x01 && v.first().is_some_and(|b| *b != 0)));
        }
    }
    None
}

/// notBefore and notAfter, Unix seconds.
fn validity(v: &[u8]) -> Option<(i64, i64)> {
    let parts = elements(v)?;
    Some((time(parts.first()?)?, time(parts.get(1)?)?))
}

fn time(e: &Element<'_>) -> Option<i64> {
    let t = std::str::from_utf8(e.1).ok()?;
    let (year, rest) = match e.0 {
        0x17 => {
            let yy: i64 = t.get(..2)?.parse().ok()?;
            (if yy < 50 { 2000 + yy } else { 1900 + yy }, t.get(2..)?)
        }
        0x18 => (t.get(..4)?.parse().ok()?, t.get(4..)?),
        _ => return None,
    };
    let n = |i: usize| rest.get(i..i + 2).and_then(|s| s.parse::<i64>().ok());
    let (m, d, hh, mm) = (n(0)?, n(2)?, n(4)?, n(6)?);
    let ss = n(8).unwrap_or(0);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(year, m, d) * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// A Name's attributes in DER order, as (short name, value).
fn name(der: &[u8]) -> Option<Vec<(String, String)>> {
    let (0x30, rdns, _, _) = element(der)? else { return None };
    let mut out = Vec::new();
    for (_, set, _, _) in elements(rdns)? {
        for (_, atv, _, _) in elements(set)? {
            let parts = elements(atv)?;
            let (oid, value) = (parts.first()?, parts.get(1)?);
            out.push((attribute(oid.1), string(value.0, value.1)));
        }
    }
    Some(out)
}

/// RFC 4514's order: the last RDN first.
fn display_name(attrs: &[(String, String)]) -> String {
    let esc = |v: &str| v.replace('\\', "\\\\").replace(',', "\\,").replace('+', "\\+");
    attrs.iter().rev().map(|(k, v)| format!("{k}={}", esc(v))).collect::<Vec<_>>().join(", ")
}

fn attribute(oid: &[u8]) -> String {
    match oid {
        [0x55, 0x04, 0x03] => "CN".into(),
        [0x55, 0x04, 0x05] => "serialNumber".into(),
        [0x55, 0x04, 0x06] => "C".into(),
        [0x55, 0x04, 0x07] => "L".into(),
        [0x55, 0x04, 0x08] => "ST".into(),
        [0x55, 0x04, 0x09] => "STREET".into(),
        [0x55, 0x04, 0x0a] => "O".into(),
        [0x55, 0x04, 0x0b] => "OU".into(),
        [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x01] => "emailAddress".into(),
        [0x09, 0x92, 0x26, 0x89, 0x93, 0xf2, 0x2c, 0x64, 0x01, 0x19] => "DC".into(),
        _ => dotted(oid),
    }
}

/// An OID's dotted form.
fn dotted(oid: &[u8]) -> String {
    let mut arcs: Vec<u64> = Vec::new();
    let mut acc: u64 = 0;
    for &b in oid {
        acc = (acc << 7) | u64::from(b & 0x7f);
        if b & 0x80 == 0 {
            if arcs.is_empty() {
                let first = (acc / 40).min(2);
                arcs.extend([first, acc - first * 40]);
            } else {
                arcs.push(acc);
            }
            acc = 0;
        }
    }
    arcs.iter().map(u64::to_string).collect::<Vec<_>>().join(".")
}

/// A directory string's text, by its type.
fn string(tag: u8, b: &[u8]) -> String {
    match tag {
        // BMPString: UTF-16BE.
        0x1e => String::from_utf16_lossy(&b.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect::<Vec<_>>()),
        // UniversalString: UTF-32BE.
        0x1c => b.as_chunks::<4>().0.iter().filter_map(|c| char::from_u32(u32::from_be_bytes(*c))).collect(),
        // TeletexString: read as Latin-1, as most issuers meant it.
        0x14 => b.iter().map(|&c| char::from(c)).collect(),
        _ => String::from_utf8_lossy(b).into_owned(),
    }
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's `days_from_civil`).
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date of a day count since 1970-01-01 (Howard Hinnant's `civil_from_days`).
pub(crate) fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// MD5 (RFC 1321), only for naming a CA file the way Android's stores do.
pub fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (0..64).map(|i: i32| ((f64::from(i) + 1.0).sin().abs() * 4_294_967_296.0) as u32).collect();
    let (mut a0, mut b0, mut c0, mut d0) = (0x6745_2301u32, 0xefcd_ab89u32, 0x98ba_dcfeu32, 0x1032_5476u32);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_le_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let m: Vec<u32> = chunk.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect();
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(k[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    for (i, w) in [a0, b0, c0, d0].iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// `openssl req -x509 -newkey ec -subj "/C=US/O=Example Org/CN=Example Root CA" -addext
    /// "basicConstraints=critical,CA:TRUE"`; what `openssl x509` says of it is in the test.
    pub const ROOT: &str = "-----BEGIN CERTIFICATE-----
MIIBzzCCAXWgAwIBAgIUTaT0urOCi8atR22DvFjgH5zybtowCgYIKoZIzj0EAwIw
PTELMAkGA1UEBhMCVVMxFDASBgNVBAoMC0V4YW1wbGUgT3JnMRgwFgYDVQQDDA9F
eGFtcGxlIFJvb3QgQ0EwHhcNMjYxMTI5MTIyODIyWhcNMzYxMTI2MTIyODIyWjA9
MQswCQYDVQQGEwJVUzEUMBIGA1UECgwLRXhhbXBsZSBPcmcxGDAWBgNVBAMMD0V4
YW1wbGUgUm9vdCBDQTBZMBMGByqGSM49AgEGCCqGSM49AwEHA0IABDkDjjlecB9L
LJiOKDXyMxqgazfeKYcjHvvYImQF2qcZGEdNOTun+mNyo0AhrKvXHTETMqucOdk/
YL9WXFS5NqGjUzBRMB0GA1UdDgQWBBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAfBgNV
HSMEGDAWgBQNh9nj+CLmLSjzjpi4pqzQQuOtFjAPBgNVHRMBAf8EBTADAQH/MAoG
CCqGSM49BAMCA0gAMEUCIANDr9tNJg6HcC4LTAlyUQxw0ZxvE1h49DhDKF8Dv7D0
AiEAsUXBZ96DostfIXkvcT4odyy/zWRx/PbcgDlzGetbXTs=
-----END CERTIFICATE-----
";
    /// The same, `/CN=leaf.example` with `basicConstraints=critical,CA:FALSE`, valid 30 days.
    pub const LEAF: &str = "-----BEGIN CERTIFICATE-----
MIIBgDCCASagAwIBAgIUfCWmW3OsgmMxCSCmu2DYAg9XoucwCgYIKoZIzj0EAwIw
FzEVMBMGA1UEAwwMbGVhZi5leGFtcGxlMB4XDTI2MTEyOTEyMjgyMloXDTI2MTIy
OTEyMjgyMlowFzEVMBMGA1UEAwwMbGVhZi5leGFtcGxlMFkwEwYHKoZIzj0CAQYI
KoZIzj0DAQcDQgAEQXW3kNlSJXHppdCS1JbhMvmGokTFlsVu36mQ0JmgGNXT4UtF
LCbZX6TGkpSNVJ9IiP/F91opAvXdgcVpSsseY6NQME4wHQYDVR0OBBYEFI+jf9oH
LEXCP78i+KYsDEgm3Bf3MB8GA1UdIwQYMBaAFI+jf9oHLEXCP78i+KYsDEgm3Bf3
MAwGA1UdEwEB/wQCMAAwCgYIKoZIzj0EAwIDSAAwRQIhAKE08T0Uepvp4PWfUTNm
7OJBknRpepCk//fc5SDrklLbAiB+r8w5wi5P/hfO8zeLpaRa/+lOSoHdSnivycxc
wpI3ow==
-----END CERTIFICATE-----
";
    pub const ROOT_SHA256: &str = "f17c965e96132e569f8973da929c0c14380c63753a5c579dc1f9d0b03c614bf0";

    /// What `openssl x509 -subject -issuer -enddate -startdate -subject_hash_old -fingerprint
    /// -sha256 -nameopt RFC2253` printed for each.
    #[test]
    fn reads_what_openssl_reads() {
        let root = Cert::parse(ROOT.as_bytes()).expect("root");
        assert_eq!(root.sha256, ROOT_SHA256);
        assert_eq!(root.subject, "CN=Example Root CA, O=Example Org, C=US");
        assert_eq!(root.issuer, root.subject);
        assert_eq!((root.common_name.as_deref(), root.organization.as_deref()), (Some("Example Root CA"), Some("Example Org")));
        assert_eq!((root.not_before, root.not_after), (1_795_955_302, 2_111_315_302));
        assert_eq!(root.expires(), "2036-11-26");
        assert_eq!(root.subject_hash_old(), "0297e8ef");
        assert!(root.is_ca && root.self_signed);
        assert_eq!(root.label(), "Example Root CA");

        let leaf = Cert::parse(LEAF.as_bytes()).expect("leaf");
        assert_eq!(leaf.sha256, "83bd9a66a09da35242b8a07eda4aa1d3cd86d3ef8f8744e5f6417b457bc8ced7");
        assert_eq!(leaf.subject, "CN=leaf.example");
        assert_eq!(leaf.subject_hash_old(), "de2cfb10");
        assert_eq!(leaf.not_after, 1_798_547_302);
        assert!(!leaf.is_ca, "basicConstraints CA:FALSE");
        assert!(leaf.expired(1_798_547_303) && !leaf.expired(1_798_547_302));
    }

    /// PEM with text around it, several blocks, DER, and a rewritten PEM all read as the same
    /// certificate; what isn't one says so.
    #[test]
    fn pem_and_der_in_and_a_clean_pem_out() {
        let root = Cert::parse(ROOT.as_bytes()).expect("root");
        let android_style = format!("Certificate:\n    Data: (openssl -text)\n{ROOT}");
        assert_eq!(Cert::parse(android_style.as_bytes()).expect("with text"), root);
        assert_eq!(Cert::parse(&root.der).expect("der"), root);
        assert_eq!(Cert::parse(root.pem().as_bytes()).expect("pem out"), root);
        assert!(root.pem().lines().all(|l| l.len() <= 64 || l.starts_with("-----")));
        assert_eq!(pem_blocks(&format!("{ROOT}\n{LEAF}")).len(), 2);
        assert!(Cert::parse(b"hello").expect_err("text").contains("PEM block"));
        assert!(Cert::parse(b"-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n").is_err());
        let mut trailing = root.der.clone();
        trailing.push(0);
        assert!(Cert::from_der(&trailing).expect_err("trailing").contains("after"));
        assert!(Cert::from_der(&root.der[..root.der.len() - 1]).is_err(), "truncated");
    }

    #[test]
    fn fingerprints_in_any_spelling() {
        let colons = "F1:7C:96:5E:96:13:2E:56:9F:89:73:DA:92:9C:0C:14:38:0C:63:75:3A:5C:57:9D:C1:F9:D0:B0:3C:61:4B:F0";
        assert_eq!(fingerprint(colons).as_deref(), Ok(ROOT_SHA256));
        assert_eq!(fingerprint(&ROOT_SHA256.to_uppercase()).as_deref(), Ok(ROOT_SHA256));
        assert!(fingerprint("abc").expect_err("short").contains("16 to 64 hex digits"));
        assert_eq!(fingerprint("F17C965E96132E56").as_deref(), Ok("f17c965e96132e56"), "what certs prints");
        assert!(fingerprint(&ROOT_SHA256.repeat(2)).is_err(), "too long");
        assert!(fingerprint(&"g".repeat(64)).is_err());
    }

    #[test]
    fn a_prefix_picks_one_fingerprint_or_names_the_candidates() {
        let all = ["f17c965e96132e56aa", "f17c965e96132e56bb", "0123456789abcdef00"];
        assert_eq!(resolve("0123456789abcdef", all), Ok(Some("0123456789abcdef00".to_owned())));
        assert_eq!(resolve("ffffffffffffffff", all), Ok(None));
        let err = resolve("f17c965e96132e56", all).expect_err("ambiguous");
        assert!(err.contains("f17c965e96132e56aa") && err.contains("f17c965e96132e56bb"), "{err}");
        assert_eq!(resolve("f17c965e96132e56bb", all), Ok(Some("f17c965e96132e56bb".to_owned())));
        assert_eq!(
            resolve("f17c965e96132e56", ["f17c965e96132e56aa", "F17C965E96132E56AA"]),
            Ok(Some("f17c965e96132e56aa".to_owned())),
            "one CA in two stores"
        );
    }

    /// Certificates between unknown headers are found, and nothing else is.
    #[test]
    fn scans_certificates_out_of_a_framed_blob() {
        let (root, leaf) = (Cert::parse(ROOT.as_bytes()).expect("root"), Cert::parse(LEAF.as_bytes()).expect("leaf"));
        let mut blob = vec![0u8, 0, 1, 0xcf, 0x30, 0x82, 0xff];
        blob.extend_from_slice(&root.der);
        blob.extend_from_slice(&[0x10, 0x00, 0x00, 0x00, 0x30, 0x03, 0x02, 0x01, 0x00]);
        blob.extend_from_slice(&leaf.der);
        blob.extend_from_slice(&[0x30]);
        let found: Vec<String> = scan(&blob).into_iter().map(|c| c.sha256).collect();
        assert_eq!(found, [root.sha256, leaf.sha256]);
        assert!(scan(&[]).is_empty() && scan(&[0x30, 0x82]).is_empty());
    }

    #[test]
    fn hex_blobs() {
        let root = Cert::parse(ROOT.as_bytes()).expect("root");
        assert_eq!(unhex(&hex(&root.der).to_uppercase()), Some(root.der));
        assert_eq!(unhex(""), Some(Vec::new()));
        assert_eq!(unhex("abc"), None);
        assert_eq!(unhex("zz"), None);
        assert_eq!((Store::System.as_str(), Store::User.as_str()), ("system", "user"));
    }

    #[test]
    fn android_store_names() {
        let have = |v: &[(&str, &str)]| v.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect::<Vec<_>>();
        assert_eq!(store_name("0297e8ef", "aa", &[]), ("0297e8ef.0".into(), false));
        assert_eq!(store_name("0297e8ef", "aa", &have(&[("0297e8ef.0", "bb")])), ("0297e8ef.1".into(), false), "a hash collision");
        assert_eq!(store_name("0297e8ef", "AA", &have(&[("0297e8ef.0", "bb"), ("0297e8ef.1", "aa")])), ("0297e8ef.1".into(), true));
        assert_eq!(store_name("0297e8ef", "aa", &have(&[("0297e8ef0.0", "aa")])), ("0297e8ef.0".into(), false), "another hash");
    }

    #[test]
    fn names_dates_and_strings() {
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(1_858_982_400), "2028-11-28");
        assert_eq!(days_from_civil(2000, 2, 29), 11_016);
        assert_eq!(dotted(&[0x2b, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37]), "1.3.6.1.4.1.311");
        assert_eq!(string(0x1e, &[0x00, 0x41, 0x00, 0xe9]), "Aé");
        assert_eq!(string(0x14, &[0x41, 0xe9]), "Aé");
        assert_eq!(string(0x1c, &[0, 0, 0, 0x41]), "A");
        let attrs = vec![("O".to_owned(), "A, Inc.".to_owned()), ("CN".to_owned(), "x+y".to_owned())];
        assert_eq!(display_name(&attrs), "CN=x\\+y, O=A\\, Inc.");
        assert_eq!(hex(&md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(&md5(b"The quick brown fox jumps over the lazy dog")), "9e107d9d372bb6826bd81d3542a419d6");
        assert_eq!(hex(&md5(&[b'a'; 100])), "36a92cc94a9e0fa21f625f8bfb007adf", "more than one block");
    }
}
