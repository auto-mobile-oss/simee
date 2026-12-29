//! TLS for `https` endpoints: rustls on the workspace's one provider (aws-lc-rs), the server's
//! certificate and name always checked against Mozilla's certificate authorities. There is no way to
//! turn the check off; a build with the `testing` feature can name another authority instead
//! ([`crate::WhipOptions`]'s `test_ca`), for a test server's own certificate.

use std::sync::Arc;

use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{CertificateError, ClientConfig, ClientConnection, RootCertStore, StreamOwned};

use crate::http::Socket;
use crate::url::Url;
use crate::{Error, Result};

/// The authorities a certificate is checked against: `ca` (DER) alone when given, else Mozilla's.
fn roots(ca: Option<&[u8]>) -> Result<RootCertStore> {
    let Some(ca) = ca else {
        return Ok(RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() });
    };
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(ca.to_vec())).map_err(|e| Error::Tls(format!("the test CA: {e}")))?;
    Ok(roots)
}

/// `socket` with the handshake done and the server known to be `url`'s host: nothing of a request
/// is written before that.
pub(crate) fn connect(url: &Url, mut socket: Socket, ca: Option<&[u8]>) -> Result<StreamOwned<ClientConnection, Socket>> {
    let failed = |why: String| Error::Tls(format!("{url}: {why}"));
    let config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|e| failed(e.to_string()))?
        .with_root_certificates(roots(ca)?)
        .with_no_client_auth();
    let name = ServerName::try_from(url.host().to_owned()).map_err(|e| failed(e.to_string()))?;
    let mut conn = ClientConnection::new(Arc::new(config), name).map_err(|e| failed(e.to_string()))?;
    while conn.is_handshaking() {
        conn.complete_io(&mut socket).map_err(|e| {
            if e.kind() == std::io::ErrorKind::TimedOut {
                return Error::Timeout(format!("the TLS handshake with {url}"));
            }
            let unknown = e
                .get_ref()
                .and_then(|e| e.downcast_ref::<rustls::Error>())
                .is_some_and(|e| matches!(e, rustls::Error::InvalidCertificate(CertificateError::UnknownIssuer)));
            let hint = if unknown { " (its certificate must come from a public authority: a private one's isn't trusted)" } else { "" };
            failed(format!("{e}{hint}"))
        })?;
    }
    Ok(StreamOwned::new(conn, socket))
}
