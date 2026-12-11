//! TLS for the head unit: rustls as a *client* that presents the user's certificate. The phone is
//! the TLS server and asks for it; it verifies the chain against its own trust anchor, so a
//! certificate that doesn't chain there ends the handshake with the phone hanging up.
//!
//! The head unit does not verify the phone's certificate: the protocol doesn't authenticate the
//! phone to the head unit (published head units skip it), and the link is a USB, adb or loopback
//! stream the user set up. This is the one place this crate turns verification off, and it is for
//! the server's certificate only.

use std::path::Path;
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme};

use crate::Error;
use crate::credentials::Source;

/// The user's certificate chain and its key.
pub struct Credentials {
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

impl Credentials {
    pub fn from_pem(cert: &[u8], key: &[u8]) -> Result<Self, Error> {
        let chain =
            CertificateDer::pem_slice_iter(cert).collect::<Result<Vec<_>, _>>().map_err(|e| Error::Tls(format!("the certificate: {e}")))?;
        if chain.is_empty() {
            return Err(Error::Tls("the certificate file holds no PEM certificate".into()));
        }
        let key = PrivateKeyDer::from_pem_slice(key).map_err(|e| Error::Tls(format!("the private key: {e}")))?;
        Ok(Self { chain, key })
    }

    /// Reads the files a [`Source`] names; an error names the file.
    pub fn load(source: &Source) -> Result<Self, Error> {
        let read = |path: &Path| std::fs::read(path).map_err(|e| Error::Tls(format!("{}: {e}", path.display())));
        Self::from_pem(&read(&source.cert)?, &read(&source.key)?)
    }

    pub(crate) fn client(&self) -> Result<ClientConnection, Error> {
        let provider = Arc::new(aws_lc_rs::default_provider());
        let config = ClientConfig::builder_with_provider(provider.clone())
            // TLS 1.2, which the published head units name: its client Finished comes after the server
            // has checked the client's certificate, so a refused certificate fails `connect`. In TLS 1.3
            // the client finishes first and would only learn of the refusal on its next read.
            .with_protocol_versions(&[&rustls::version::TLS12])
            .map_err(|e| Error::Tls(e.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyPhone(provider)))
            .with_client_auth_cert(self.chain.clone(), self.key.clone_key())
            .map_err(|e| Error::Tls(format!("the certificate and key don't fit: {e}")))?;
        // No name: the phone has none to match, and an IP address sends no SNI.
        let name = ServerName::IpAddress(std::net::Ipv4Addr::LOCALHOST.into());
        ClientConnection::new(Arc::new(config), name).map_err(|e| Error::Tls(e.to_string()))
    }
}

/// Accepts the phone's certificate (see the module note); still checks the handshake signatures,
/// so the key the phone presents is the one it signs with.
#[derive(Debug)]
struct AnyPhone(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyPhone {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
