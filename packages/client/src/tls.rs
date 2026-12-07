//! TLS: the platform verifier, optionally checking a different server name.
//!
//! A Dagster webserver reached by a private name (`dagster.corp.internal`) may
//! serve a certificate issued for another domain (`*.example.com`). [`NameOverrideVerifier`]
//! runs the full platform verification (chain, expiry, revocation where the
//! platform does it) as if the server were `tls_server_name`. A certificate
//! for any other name, or one that does not chain to a trusted root, still
//! fails: this is not "accept invalid certs".

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

/// Verifies certificates for a fixed name instead of the dialed host.
#[derive(Debug)]
pub struct NameOverrideVerifier {
    inner: Arc<dyn ServerCertVerifier>,
    name: ServerName<'static>,
}

impl NameOverrideVerifier {
    /// Wrap `inner`, verifying every certificate against `name`.
    ///
    /// # Errors
    ///
    /// * [`rustls::Error::General`] if `name` is not a valid DNS name or IP
    pub fn new(inner: Arc<dyn ServerCertVerifier>, name: &str) -> Result<Self, rustls::Error> {
        let name = ServerName::try_from(name.to_owned()).map_err(|e| {
            rustls::Error::General(format!("invalid tls_server_name `{name}`: {e}"))
        })?;
        Ok(Self { inner, name })
    }
}

impl ServerCertVerifier for NameOverrideVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.inner
            .verify_server_cert(end_entity, intermediates, &self.name, ocsp_response, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// The crypto provider: the process default, else ring.
#[must_use]
// ring matches switchy_http's own fallback (deprecated only for lacking post-quantum
// key exchange); switch together with switchy.
#[allow(deprecated)]
pub fn provider() -> Arc<CryptoProvider> {
    CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()))
}

/// A client config using the platform verifier, checking `server_name`
/// instead of the URL host when given.
///
/// # Errors
///
/// * [`rustls::Error`] if the platform verifier cannot be created or the
///   name is invalid
pub fn client_config(server_name: Option<&str>) -> Result<rustls::ClientConfig, rustls::Error> {
    let provider = provider();
    let platform: Arc<dyn ServerCertVerifier> = Arc::new(rustls_platform_verifier::Verifier::new(
        Arc::clone(&provider),
    )?);
    let verifier: Arc<dyn ServerCertVerifier> = match server_name {
        Some(name) => Arc::new(NameOverrideVerifier::new(platform, name)?),
        None => platform,
    };
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}
