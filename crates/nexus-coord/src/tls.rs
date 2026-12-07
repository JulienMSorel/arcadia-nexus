//! TLS for the coordinator API: a self-signed certificate created on first
//! run in the data folder, and a client config that pins its SHA-256
//! fingerprint instead of trusting a certificate authority.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};

use crate::token;

/// Certificate file name in the data folder.
pub const CERT_FILE: &str = "coordinator.crt";
/// Private key file name in the data folder (never leaves this machine).
pub const KEY_FILE: &str = "coordinator.key";
/// Names written into the certificate. Clients pin the fingerprint, so
/// these are informative only.
const SUBJECT_NAMES: &[&str] = &["arcadia-nexus-coordinator", "localhost"];

/// The coordinator's certificate and key.
pub struct TlsMaterial {
    pub cert_der: CertificateDer<'static>,
    pub key_der: PrivateKeyDer<'static>,
    /// SHA-256 of the certificate, `AB:CD:...` (see [`token::fingerprint`]).
    pub fingerprint: String,
    /// True when this call created the files.
    pub created: bool,
}

/// The *ring* provider. rustls 0.23.48 deprecates it only because it has
/// no post-quantum key exchange; the alternative (aws-lc-rs) carries
/// OpenSSL-licensed code that is outside the licences this repo accepts.
#[allow(deprecated)]
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn other(e: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::other(e.to_string())
}

/// Paths of the certificate and key inside `data_dir`.
pub fn paths(data_dir: &Path) -> (PathBuf, PathBuf) {
    (data_dir.join(CERT_FILE), data_dir.join(KEY_FILE))
}

/// Loads the certificate and key from `data_dir`, creating them on first
/// run. Refuses to replace a lone certificate or key: that would change the
/// fingerprint every client pinned.
pub fn load_or_create(data_dir: &Path) -> std::io::Result<TlsMaterial> {
    let (cert_path, key_path) = paths(data_dir);
    let created = match (cert_path.exists(), key_path.exists()) {
        (true, true) => false,
        (false, false) => {
            std::fs::create_dir_all(data_dir)?;
            let names: Vec<String> = SUBJECT_NAMES.iter().map(|s| s.to_string()).collect();
            let generated = rcgen::generate_simple_self_signed(names).map_err(other)?;
            std::fs::write(&key_path, generated.signing_key.serialize_pem())?;
            std::fs::write(&cert_path, generated.cert.pem())?;
            true
        }
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "only one of {} and {} exists in {}",
                    CERT_FILE,
                    KEY_FILE,
                    data_dir.display()
                ),
            ))
        }
    };
    let cert_der = CertificateDer::from_pem_file(&cert_path).map_err(other)?;
    let key_der = PrivateKeyDer::from_pem_file(&key_path).map_err(other)?;
    Ok(TlsMaterial {
        fingerprint: token::fingerprint(&cert_der),
        cert_der,
        key_der,
        created,
    })
}

/// Server config for the API: TLS 1.2/1.3 with ring, HTTP/1.1 only.
pub fn server_config(tls: &TlsMaterial) -> std::io::Result<Arc<rustls::ServerConfig>> {
    let mut config = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(other)?
        .with_no_client_auth()
        .with_single_cert(vec![tls.cert_der.clone()], tls.key_der.clone_key())
        .map_err(other)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// Client config that accepts only the certificate whose SHA-256
/// fingerprint is `fingerprint` (any format [`token::normalize_fingerprint`]
/// accepts). Used by tests now and by the agent later.
pub fn pinned_client_config(fingerprint: &str) -> std::io::Result<Arc<rustls::ClientConfig>> {
    let expected = token::normalize_fingerprint(fingerprint)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "bad fingerprint"))?;
    let provider = provider();
    let verifier = Arc::new(PinnedCert {
        expected,
        provider: provider.clone(),
    });
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(other)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

/// Accepts exactly one certificate, by fingerprint; still checks that the
/// server proves it holds the matching private key.
#[derive(Debug)]
struct PinnedCert {
    expected: String,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedCert {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if token::fingerprint(end_entity) == self.expected {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificate_is_created_once_and_reused() {
        let dir = tempfile::tempdir().unwrap();
        let first = load_or_create(dir.path()).unwrap();
        assert!(first.created);
        let second = load_or_create(dir.path()).unwrap();
        assert!(!second.created);
        assert_eq!(first.fingerprint, second.fingerprint);
        assert!(server_config(&second).is_ok());
    }

    #[test]
    fn lone_key_or_cert_is_an_error_not_a_new_identity() {
        let dir = tempfile::tempdir().unwrap();
        load_or_create(dir.path()).unwrap();
        std::fs::remove_file(dir.path().join(CERT_FILE)).unwrap();
        assert!(load_or_create(dir.path()).is_err());
    }

    #[test]
    fn pinned_config_needs_a_real_fingerprint() {
        assert!(pinned_client_config("nope").is_err());
        assert!(pinned_client_config(&"ab".repeat(32)).is_ok());
    }
}
