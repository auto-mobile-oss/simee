//! HTTPS inspection (#182): the shaping proxy terminates a device's TLS with a certificate for
//! the host it asked for, signed by this host's simee CA, opens its own TLS to the origin
//! (verified against the public roots), and relays the decrypted bytes between them while the
//! HTTP/1.1 and HTTP/2 watchers record each request.
//!
//! - **The CA** ([`Ca`]) is made once per host install, in the directory the caller gives (the
//!   API uses simee's state directory): `ca.pem` (the certificate, the only part a device gets)
//!   and `ca.key` (mode 0600, in a 0700 directory). The key is never logged or returned.
//! - **Leaf certificates** are made per host on first use and cached (ECDSA P-256, 397 days, the
//!   most Apple's clients accept).
//! - **Nothing weakens the device's trust.** The origin's certificate is checked as a client
//!   would; when that fails, or the device refuses simee's certificate (a pinned host), or the
//!   traffic isn't TLS or HTTP, the connection is tunneled as it is without inspection and the
//!   flow says why ([`crate::proxy::Flow::inspect`]). A host the device refused is tunneled
//!   from then on.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    PublicKeyData as _, SerialNumber,
};
use rustls::RootCertStore;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::sign::CertifiedKey;

/// The CA's certificate file in its directory.
pub const CA_CERT: &str = "ca.pem";
/// The CA's private key file (mode 0600).
pub const CA_KEY: &str = "ca.key";

/// The lock file every process takes while it reads or makes the CA, so none sees half a pair.
pub const CA_LOCK: &str = "ca.lock";

/// Days a new CA is valid (as long as a leaf may be, so a leaked key is good for no more than
/// about 13 months); one with fewer than [`RENEW_DAYS`] left is replaced on its next use.
const CA_DAYS: i64 = 397;
const RENEW_DAYS: i64 = 30;
/// Days a leaf certificate is valid: Apple's clients refuse a TLS server certificate valid
/// for more than 398 days.
const LEAF_DAYS: i64 = 397;
/// Leaf certificates cached before the cache starts over.
const LEAF_CACHE: usize = 512;
/// Connections that close right after their handshake with no request, in [`STRIKE_WINDOW`] and
/// with no decrypted request between, before the host is taken for pinned.
const STRIKES: usize = 3;
const STRIKE_WINDOW: Duration = Duration::from_secs(60);

/// This host's simee CA.
pub struct Ca {
    cert_der: CertificateDer<'static>,
    cert_pem: String,
    issuer: Issuer<'static, KeyPair>,
    subject: String,
    not_after: i64,
    dir: PathBuf,
}

impl std::fmt::Debug for Ca {
    // Never the key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ca").field("subject", &self.subject).field("sha256", &self.sha256()).finish()
    }
}

/// The CA's name, from its key: the same key always gives the same name, so a reloaded CA signs
/// as the one that made the certificate on disk.
fn ca_params(key: &KeyPair) -> (CertificateParams, String) {
    let id = sha256(key.der_bytes());
    let subject = format!("simee inspection CA {}", hex(&id[..4]));
    let mut p = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, subject.clone());
    dn.push(DnType::OrganizationName, "simee");
    p.distinguished_name = dn;
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign, KeyUsagePurpose::DigitalSignature];
    (p, subject)
}

impl Ca {
    /// The CA in `dir`, made there first if it has none (or only one about to expire). The
    /// directory is made 0700 and the key 0600; a key file others can read is refused.
    ///
    /// Every process reads and makes it under `ca.lock` (an exclusive file lock), and each file is
    /// written to its own temporary name and renamed into place, so no process sees half a pair.
    /// A pair whose key isn't the certificate's (a file replaced by hand) is replaced.
    pub fn load_or_create(dir: &Path) -> Result<Ca, String> {
        private_dir(dir)?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(CA_LOCK))
            .map_err(|e| format!("{}: {e}", dir.join(CA_LOCK).display()))?;
        lock.lock().map_err(|e| format!("locking {}: {e}", dir.join(CA_LOCK).display()))?;
        let (cert_path, key_path) = (dir.join(CA_CERT), dir.join(CA_KEY));
        if cert_path.is_file() && key_path.is_file() {
            check_private(&key_path)?;
            match Self::load(dir, &cert_path, &key_path) {
                Ok(ca) if !ca.needs_renewal() => return Ok(ca),
                Ok(_) | Err(Mismatch) => {}
            }
        }
        // Dropping `lock` (at return) lets the next process in.
        Self::create(dir, &cert_path, &key_path)
    }

    fn load(dir: &Path, cert_path: &Path, key_path: &Path) -> Result<Ca, Mismatch> {
        let read = |p: &Path| std::fs::read_to_string(p).map_err(|_| Mismatch);
        let cert_pem = read(cert_path)?;
        let key = KeyPair::from_pem(&read(key_path)?).map_err(|_| Mismatch)?;
        let der = pem_der(&cert_pem).ok_or(Mismatch)?;
        let not_after = der::not_after(&der).ok_or(Mismatch)?;
        // The certificate must be the key's: its public key is the key's own.
        if der::public_key(&der) != Some(key.public_key_raw()) {
            return Err(Mismatch);
        }
        let (params, subject) = ca_params(&key);
        Ok(Ca { cert_der: CertificateDer::from(der), cert_pem, issuer: Issuer::new(params, key), subject, not_after, dir: dir.to_owned() })
    }

    fn create(dir: &Path, cert_path: &Path, key_path: &Path) -> Result<Ca, String> {
        let other = |e: rcgen::Error| format!("making the simee CA: {e}");
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(other)?;
        let (mut params, subject) = ca_params(&key);
        let now = unix_now();
        validity(&mut params, now - 86_400, now + CA_DAYS * 86_400);
        params.serial_number = Some(SerialNumber::from(random_serial()));
        let cert = params.self_signed(&key).map_err(other)?;
        // Each file through a temporary name of its own; the key first, so a certificate on
        // disk always has its key there already.
        write_private(key_path, key.serialize_pem().as_bytes())?;
        write_private(cert_path, cert.pem().as_bytes())?;
        let not_after = der::not_after(cert.der()).unwrap_or(now + CA_DAYS * 86_400);
        Ok(Ca {
            cert_der: cert.der().clone(),
            cert_pem: cert.pem(),
            issuer: Issuer::new(params, key),
            subject,
            not_after,
            dir: dir.to_owned(),
        })
    }

    /// The certificate, PEM: what a device is given to trust.
    pub fn pem(&self) -> &str {
        &self.cert_pem
    }

    /// The certificate, DER.
    pub fn der(&self) -> &[u8] {
        &self.cert_der
    }

    /// The certificate file (never the key).
    pub fn cert_path(&self) -> PathBuf {
        self.dir.join(CA_CERT)
    }

    /// Its common name (`simee inspection CA 1a2b3c4d`).
    pub fn subject(&self) -> &str {
        &self.subject
    }

    /// Unix seconds when it expires.
    pub fn not_after(&self) -> i64 {
        self.not_after
    }

    /// Whether it is in its last 30 days (or past them): its next load makes a new one.
    pub fn needs_renewal(&self) -> bool {
        self.not_after - unix_now() <= RENEW_DAYS * 86_400
    }

    /// The certificate's SHA-256, lowercase hex: how a device's trust store names it.
    pub fn sha256(&self) -> String {
        hex(&sha256(&self.cert_der))
    }

    /// Its file name in an Android CA store, `<subject_hash_old>.0`: the first four bytes of the
    /// MD5 of its subject name's DER, little-endian, as Android's cacerts directories name files.
    pub fn android_name(&self) -> String {
        android_name(&self.cert_der)
    }

    /// A certificate for `host` (a name or an address) signed by this CA, with the CA after it.
    fn leaf(&self, host: &str, provider: &CryptoProvider) -> Result<Arc<CertifiedKey>, String> {
        let other = |e: rcgen::Error| format!("making a certificate for {host}: {e}");
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(other)?;
        let mut p = CertificateParams::new(vec![host.to_owned()]).map_err(other)?;
        p.distinguished_name = DistinguishedName::new();
        p.distinguished_name.push(DnType::CommonName, host);
        p.is_ca = IsCa::ExplicitNoCa;
        p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        p.use_authority_key_identifier_extension = true;
        let now = unix_now();
        validity(&mut p, now - 86_400, (now + LEAF_DAYS * 86_400).min(self.not_after));
        p.serial_number = Some(SerialNumber::from(random_serial()));
        let cert = p.signed_by(&key, &self.issuer).map_err(other)?;
        let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let signing = provider.key_provider.load_private_key(der).map_err(|e| format!("loading the key for {host}: {e}"))?;
        Ok(Arc::new(CertifiedKey::new(vec![cert.der().clone(), self.cert_der.clone()], signing)))
    }
}

/// What a proxy needs to inspect: the CA, its leaf cache, the roots origins are checked against,
/// the hosts that refused simee's certificate, and the body limit.
pub struct Inspector {
    ca: Arc<Ca>,
    leaves: Mutex<HashMap<String, Arc<CertifiedKey>>>,
    pub(crate) provider: Arc<CryptoProvider>,
    pub(crate) roots: Arc<RootCertStore>,
    pinned: Mutex<HashSet<String>>,
    /// Per host, when recent connections closed right after the handshake with no request.
    strikes: Mutex<HashMap<String, Vec<Instant>>>,
    /// Bytes kept of each request and response body.
    pub body_limit: usize,
    /// How a `fail: tls` rule fails a handshake ([`Inspector::failing_untrusted`]).
    pub(crate) untrusted: bool,
}

impl std::fmt::Debug for Inspector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inspector").field("ca", &self.ca).field("body_limit", &self.body_limit).finish_non_exhaustive()
    }
}

impl Inspector {
    /// An inspector signing with `ca` that checks origins against the public (Mozilla) roots.
    pub fn new(ca: Arc<Ca>, body_limit: usize) -> Self {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Self::with_roots(ca, body_limit, roots)
    }

    /// The same, checking origins against `roots` (a test's own CA).
    pub fn with_roots(ca: Arc<Ca>, body_limit: usize, roots: RootCertStore) -> Self {
        Inspector {
            ca,
            leaves: Mutex::new(HashMap::new()),
            provider: Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
            roots: Arc::new(roots),
            pinned: Mutex::new(HashSet::new()),
            strikes: Mutex::new(HashMap::new()),
            body_limit: body_limit.max(1),
            untrusted: false,
        }
    }

    pub fn ca(&self) -> &Ca {
        &self.ca
    }

    /// The leaf for `host`, from the cache or made now.
    pub(crate) fn leaf(&self, host: &str) -> Result<Arc<CertifiedKey>, String> {
        let host = host.to_ascii_lowercase();
        if let Some(k) = self.leaves.lock().ok().and_then(|m| m.get(&host).cloned()) {
            return Ok(k);
        }
        let k = self.ca.leaf(&host, &self.provider)?;
        if let Ok(mut m) = self.leaves.lock() {
            if m.len() >= LEAF_CACHE {
                m.clear();
            }
            m.insert(host, k.clone());
        }
        Ok(k)
    }

    /// Fails a `fail: tls` handshake with a certificate nobody trusts, not an alert. Android's
    /// `HttpURLConnection` takes any other failure as the proxy's and goes to the origin
    /// directly. iOS keeps the alert, which `URLSession` reports as `secureConnectionFailed`.
    #[must_use]
    pub fn failing_untrusted(mut self, on: bool) -> Self {
        self.untrusted = on;
        self
    }

    /// A certificate for `host` that signs itself.
    pub(crate) fn stranger(&self, host: &str) -> Result<Arc<CertifiedKey>, String> {
        let other = |e: rcgen::Error| format!("making a certificate for {host}: {e}");
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(other)?;
        let cert = CertificateParams::new(vec![host.to_owned()]).and_then(|p| p.self_signed(&key)).map_err(other)?;
        let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
        let signing = self.provider.key_provider.load_private_key(der).map_err(|e| format!("loading the key for {host}: {e}"))?;
        Ok(Arc::new(CertifiedKey::new(vec![cert.der().clone()], signing)))
    }

    /// Leaf certificates cached.
    pub fn cached_leaves(&self) -> usize {
        self.leaves.lock().map_or(0, |m| m.len())
    }

    /// Hosts that refused simee's certificate, tunneled from then on.
    pub fn pinned(&self) -> Vec<String> {
        let mut v: Vec<String> = self.pinned.lock().map(|s| s.iter().cloned().collect()).unwrap_or_default();
        v.sort();
        v
    }

    pub(crate) fn is_pinned(&self, host: &str) -> bool {
        self.pinned.lock().is_ok_and(|s| s.contains(&host.to_ascii_lowercase()))
    }

    /// Notes a connection to `host` that closed right after its handshake with no request, at
    /// `now`. A host that does it [`STRIKES`] times within [`STRIKE_WINDOW`], with no request
    /// decrypted in between, is pinned (OkHttp's pinner checks after the handshake and closes);
    /// returns whether it is now. One such close alone is a speculative preconnect.
    pub(crate) fn strike(&self, host: &str, now: Instant) -> bool {
        let host = host.to_ascii_lowercase();
        let hit = {
            let Ok(mut m) = self.strikes.lock() else { return false };
            let v = m.entry(host.clone()).or_default();
            v.retain(|t| now.saturating_duration_since(*t) < STRIKE_WINDOW);
            v.push(now);
            let hit = v.len() >= STRIKES;
            if hit {
                m.remove(&host);
            }
            hit
        };
        if hit {
            self.pin(&host);
        }
        hit
    }

    /// A request was decrypted on `host`: its earlier early closes were preconnects.
    pub(crate) fn forgive(&self, host: &str) {
        if let Ok(mut m) = self.strikes.lock() {
            m.remove(&host.to_ascii_lowercase());
        }
    }

    pub(crate) fn pin(&self, host: &str) {
        if let Ok(mut s) = self.pinned.lock() {
            s.insert(host.to_ascii_lowercase());
        }
    }
}

/// A certificate resolver with one answer: the leaf made for the host this connection named.
#[derive(Debug)]
pub(crate) struct Fixed(pub Arc<CertifiedKey>);

impl rustls::server::ResolvesServerCert for Fixed {
    fn resolve(&self, _: rustls::server::ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

/// A certificate's (DER) file name in an Android CA store: OpenSSL's `subject_hash_old` and `.0`.
fn android_name(cert: &[u8]) -> String {
    let d = sim_core::cert::md5(der::subject(cert).unwrap_or_default());
    format!("{:08x}.0", u32::from_le_bytes([d[0], d[1], d[2], d[3]]))
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Sets a certificate's validity to the UTC dates (midnight) of Unix seconds `from` and `to`.
fn validity(p: &mut CertificateParams, from: i64, to: i64) {
    let ymd = |t: i64| {
        let (y, m, d) = civil(t.div_euclid(86_400));
        rcgen::date_time_ymd(y, m, d)
    };
    p.not_before = ymd(from);
    p.not_after = ymd(to);
}

/// The civil date of a day count since 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil(days: i64) -> (i32, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y as i32, m as u8, d as u8)
}

fn random_serial() -> Vec<u8> {
    let mut b = [0u8; 16];
    let _ = aws_lc_rs::rand::fill(&mut b);
    // Positive, and not starting with a zero byte.
    b[0] = (b[0] & 0x7f) | 0x01;
    b.to_vec()
}

fn sha256(data: &[u8]) -> Vec<u8> {
    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, data).as_ref().to_vec()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The first certificate in a PEM text, DER.
fn pem_der(pem: &str) -> Option<Vec<u8>> {
    let body: String = pem
        .lines()
        .skip_while(|l| !l.starts_with("-----BEGIN CERTIFICATE-----"))
        .skip(1)
        .take_while(|l| !l.starts_with("-----END"))
        .collect();
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(body.trim()).ok()
}

/// Makes `dir` (0700) if it is missing and refuses one others can write.
fn private_dir(dir: &Path) -> Result<(), String> {
    if !dir.exists() {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let m = std::fs::metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        if m.mode() & 0o022 != 0 {
            return Err(format!("other users can write {} (mode {:o}): `chmod go-w` it", dir.display(), m.mode() & 0o7777));
        }
    }
    Ok(())
}

/// Refuses a key file others can read, or a link.
fn check_private(path: &Path) -> Result<(), String> {
    let m = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if m.file_type().is_symlink() {
        return Err(format!("{} is a link: the CA key must be a file of its own", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if m.mode() & 0o077 != 0 {
            return Err(format!("others can read {} (mode {:o}): `chmod 600` it", path.display(), m.mode() & 0o7777));
        }
    }
    Ok(())
}

/// Writes `data` to a new file only its owner can read, then moves it to `path`. The temporary
/// file's name is the target's own with this process and a counter after it, so two files (or
/// two processes) never share one.
fn write_private(path: &Path, data: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.{n}.tmp", std::process::id()));
    let tmp = path.with_file_name(name);
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let done = o.open(&tmp).and_then(|mut f| f.write_all(data).and_then(|()| f.sync_all())).and_then(|()| std::fs::rename(&tmp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done.map_err(|e| format!("{}: {e}", path.display()))
}

/// A CA pair that can't be used as it is (unreadable, or a key that isn't the certificate's):
/// it is replaced.
struct Mismatch;

/// The SHA-256 (lowercase hex) of the first certificate in a PEM text: how a device's trust
/// store names what it was given.
pub fn pem_sha256(pem: &str) -> Option<String> {
    pem_der(pem).map(|d| hex(&sha256(&d)))
}

/// A PEM certificate's file name in an Android CA store (`<subject_hash_old>.0`).
pub fn pem_android_name(pem: &str) -> Option<String> {
    pem_der(pem).filter(|d| der::subject(d).is_some()).map(|d| android_name(&d))
}

/// Just enough DER to read a certificate's subject and expiry.
mod der {
    /// One element: its tag, its contents, what follows it, and the whole element.
    type Element<'a> = (u8, &'a [u8], &'a [u8], &'a [u8]);

    fn element(b: &[u8]) -> Option<Element<'_>> {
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

    /// The TBSCertificate's fields after the optional version: serial, signature, issuer,
    /// validity, subject.
    fn tbs_fields(cert: &[u8]) -> Option<Vec<&[u8]>> {
        let (_, certificate, _, _) = element(cert)?;
        let (_, mut tbs, _, _) = element(certificate)?;
        let mut fields = Vec::new();
        while !tbs.is_empty() && fields.len() < 6 {
            let (tag, _, rest, whole) = element(tbs)?;
            if tag != 0xa0 {
                fields.push(whole);
            }
            tbs = rest;
        }
        (fields.len() >= 5).then_some(fields)
    }

    #[cfg(test)]
    pub fn tbs_fields_for_test(cert: &[u8]) -> Vec<&[u8]> {
        tbs_fields(cert).unwrap_or_default()
    }

    /// The subject Name, DER (tag and length included).
    pub fn subject(cert: &[u8]) -> Option<&[u8]> {
        tbs_fields(cert)?.get(4).copied()
    }

    /// The subjectPublicKeyInfo's key bits (an EC key's uncompressed point), without the BIT
    /// STRING's unused-bits byte.
    pub fn public_key(cert: &[u8]) -> Option<&[u8]> {
        let spki = tbs_fields(cert)?.get(5).copied()?;
        let (_, seq, _, _) = element(spki)?;
        let (_, _, rest, _) = element(seq)?;
        let (tag, bits, _, _) = element(rest)?;
        (tag == 0x03).then(|| bits.get(1..)).flatten()
    }

    /// notAfter, as Unix seconds.
    pub fn not_after(cert: &[u8]) -> Option<i64> {
        let validity = tbs_fields(cert)?.get(3).copied()?;
        let (_, v, _, _) = element(validity)?;
        let (_, _, rest, _) = element(v)?;
        let (tag, t, _, _) = element(rest)?;
        let t = std::str::from_utf8(t).ok()?;
        let (year, rest) = match tag {
            0x17 => {
                let yy: i64 = t.get(..2)?.parse().ok()?;
                (if yy < 50 { 2000 + yy } else { 1900 + yy }, t.get(2..)?)
            }
            0x18 => (t.get(..4)?.parse().ok()?, t.get(4..)?),
            _ => return None,
        };
        let n = |i: usize| rest.get(i..i + 2).and_then(|s| s.parse::<i64>().ok());
        let (m, d, hh, mm, ss) = (n(0)?, n(2)?, n(4)?, n(6)?, n(8)?);
        Some(days_from_civil(year, m, d) * 86_400 + hh * 3600 + mm * 60 + ss)
    }

    /// Days since 1970-01-01 of a civil date (Howard Hinnant's `days_from_civil`).
    pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let mp = if m > 2 { m - 3 } else { m + 9 };
        let doy = (153 * mp + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sim-netshape-inspect-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// A simee CA's certificate (public, no key) and what `openssl x509 -subject_hash_old` and
    /// `-enddate` say of it: the Android file name and the expiry match OpenSSL's.
    #[test]
    fn android_names_and_expiry_match_openssl() {
        const PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBsTCCAVegAwIBAgIQK4wLEISlk8IzGsVJXPEyLzAKBggqhkjOPQQDAjA3MSUw
IwYDVQQDDBxzaW1lZSBpbnNwZWN0aW9uIENBIGU1NjcxYjM2MQ4wDAYDVQQKDAVz
aW1lZTAeFw0yNjExMjgwMDAwMDBaFw0yODExMjgwMDAwMDBaMDcxJTAjBgNVBAMM
HHNpbWVlIGluc3BlY3Rpb24gQ0EgZTU2NzFiMzYxDjAMBgNVBAoMBXNpbWVlMFkw
EwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEPaU4ILNFE1t31gxS0KPzrNjD7XhoWRtU
t4+MtQK35xvvPQi6fzX4lxLGuGZ9knhQZ8vylymJx/RDh8zPGXeF3aNFMEMwDgYD
VR0PAQH/BAQDAgGGMB0GA1UdDgQWBBSxL4eYRAA0wS43fgEJm8pDhaYW+zASBgNV
HRMBAf8ECDAGAQH/AgEAMAoGCCqGSM49BAMCA0gAMEUCIC1uB+JLLtbj7nVwmrDi
7m9mzCMj0ZqDUraAEhAuodR5AiEAzQRqFqjhn+ftkgULGk4C29N6f0fBcDWCIfbM
w5NlGXw=
-----END CERTIFICATE-----
";
        let der = pem_der(PEM).expect("der");
        assert_eq!(android_name(&der), "c9339cf8.0");
        // notAfter=Nov 28 00:00:00 2028 GMT
        assert_eq!(der::not_after(&der), Some(1_858_982_400));
    }

    #[test]
    fn dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_000), (2024, 10, 4));
        assert_eq!(der::days_from_civil(2024, 10, 4), 20_000);
        assert_eq!(der::days_from_civil(2000, 2, 29), 11_016);
    }

    #[test]
    fn the_ca_is_made_once_kept_private_and_reloads_as_itself() {
        let dir = scratch("ca");
        let ca = Ca::load_or_create(&dir).expect("ca");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            assert_eq!(std::fs::metadata(&dir).expect("dir").mode() & 0o777, 0o700);
            assert_eq!(std::fs::metadata(dir.join(CA_KEY)).expect("key").mode() & 0o777, 0o600);
        }
        assert!(ca.pem().starts_with("-----BEGIN CERTIFICATE-----"));
        assert!(!format!("{ca:?}").contains("PRIVATE"));
        assert!(ca.subject().starts_with("simee inspection CA "));
        let days = (ca.not_after() - unix_now()) / 86_400;
        assert!((CA_DAYS - 2..=CA_DAYS).contains(&days), "{days}");
        assert!(ca.android_name().len() == 10 && ca.android_name().ends_with(".0"), "{}", ca.android_name());
        // Loaded again: the same certificate, and the leaves it signs chain to it.
        let again = Ca::load_or_create(&dir).expect("reload");
        assert_eq!((again.sha256(), again.subject().to_owned()), (ca.sha256(), ca.subject().to_owned()));
        let inspector = Inspector::new(Arc::new(again), 1024);
        let leaf = inspector.leaf("API.example.com").expect("leaf");
        assert!(Arc::ptr_eq(&leaf, &inspector.leaf("api.example.com").expect("cached")));
        assert_eq!(inspector.cached_leaves(), 1);
        assert_eq!(leaf.cert.len(), 2);
        assert_eq!(der::subject(&leaf.cert[1]), der::subject(ca.der()));
        // The leaf's issuer is the CA's subject, byte for byte.
        let issuer = {
            let fields = der::tbs_fields_for_test(&leaf.cert[0]);
            fields[2].to_vec()
        };
        assert_eq!(Some(issuer.as_slice()), der::subject(ca.der()));
        let ip = inspector.leaf("127.0.0.1").expect("an address");
        assert_eq!(ip.cert.len(), 2);
        // What a device is given names it as the CA does.
        assert_eq!(pem_sha256(ca.pem()), Some(ca.sha256()));
        assert_eq!(pem_android_name(ca.pem()), Some(ca.android_name()));
        assert!(!ca.needs_renewal());
        // A key others can read is refused.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(dir.join(CA_KEY), std::fs::Permissions::from_mode(0o644)).expect("chmod");
            assert!(Ca::load_or_create(&dir).expect_err("readable key").contains("chmod 600"));
        }
        std::fs::remove_dir_all(dir).ok();
    }

    /// Processes making the CA at once agree on one pair, its key the certificate's, and leave
    /// no temporary files; a pair whose key isn't the certificate's is replaced.
    #[test]
    fn the_ca_is_made_under_a_lock_and_a_mismatched_pair_is_replaced() {
        let dir = scratch("race");
        let made: Vec<String> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..8).map(|_| s.spawn(|| Ca::load_or_create(&dir).expect("ca").sha256())).collect();
            handles.into_iter().map(|h| h.join().expect("thread")).collect()
        });
        assert!(made.iter().all(|m| *m == made[0]), "one CA: {made:?}");
        let names: Vec<String> =
            std::fs::read_dir(&dir).expect("dir").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(names.iter().all(|n| !n.ends_with(".tmp")), "{names:?}");
        let pem = std::fs::read_to_string(dir.join(CA_CERT)).expect("pem");
        let key = KeyPair::from_pem(&std::fs::read_to_string(dir.join(CA_KEY)).expect("key")).expect("key");
        assert_eq!(der::public_key(&pem_der(&pem).expect("der")), Some(key.public_key_raw()));
        // Another key under the same certificate: replaced, never used to sign as it.
        let other = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("key");
        write_private(&dir.join(CA_KEY), other.serialize_pem().as_bytes()).expect("swap");
        let again = Ca::load_or_create(&dir).expect("replaced");
        assert_ne!(again.sha256(), made[0]);
        let key = KeyPair::from_pem(&std::fs::read_to_string(dir.join(CA_KEY)).expect("key")).expect("key");
        assert_eq!(der::public_key(again.der()), Some(key.public_key_raw()));
        std::fs::remove_dir_all(dir).ok();
    }
}
