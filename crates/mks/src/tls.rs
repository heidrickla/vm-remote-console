//! TLS policy for connections: system verification, or accept a presented
//! certificate by its SHA-256 thumbprint (VMRC-style "accept and remember").

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{aws_lc_rs, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::DigitallySignedStruct;

/// Marker placed in connection errors when a certificate could not be verified.
pub const UNVERIFIED_PREFIX: &str = "UNVERIFIED_CERT_SHA256:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsPolicy {
    /// Standard verification against system roots.
    System,
    /// Accept a server whose certificate SHA-256 thumbprint (hex, colon-less)
    /// matches this value; anything else is rejected with a marker error so the
    /// UI can offer an accept prompt.
    AcceptThumbprint(String),
}

/// SHA-256 thumbprint (lowercase hex, no separators) of the first certificate.
pub fn thumbprint_of(certs: &[CertificateDer<'_>]) -> Option<String> {
    use sha2::Digest;
    let first = certs.first()?;
    let digest = sha2::Sha256::digest(first.as_ref());
    Some(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// The process's TLS provider, installed on first use so the RDP client's Kerberos
/// requests share it. AWS-LC offers the X25519MLKEM768 hybrid first; X25519, P-256,
/// P-384 and TLS 1.2 stay for older hosts.
fn provider() -> Arc<CryptoProvider> {
    let _ = aws_lc_rs::default_provider().install_default();
    Arc::clone(CryptoProvider::get_default().expect("a provider is installed"))
}

pub fn build_client_config(policy: Option<TlsPolicy>) -> rustls::ClientConfig {
    let provider = provider();
    let system = rustls::client::WebPkiServerVerifier::builder_with_provider(
        Arc::new(system_roots()),
        Arc::clone(&provider),
    )
    .build()
    .ok();
    let pinned = match policy {
        Some(TlsPolicy::AcceptThumbprint(tp)) => Some(tp.replace(':', "").to_ascii_lowercase()),
        _ => None,
    };
    rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("supported TLS versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(ThumbprintVerifier { pinned, system }))
        .with_no_client_auth()
}

fn system_roots() -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    roots
}

#[derive(Debug)]
struct ThumbprintVerifier {
    pinned: Option<String>,
    system: Option<Arc<rustls::client::WebPkiServerVerifier>>,
}

impl ServerCertVerifier for ThumbprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let presented = thumbprint_of(std::slice::from_ref(end_entity))
            .unwrap_or_else(|| "unknown".to_string());
        if self.pinned.as_deref() == Some(presented.as_str()) {
            return Ok(ServerCertVerified::assertion());
        }
        if self.pinned.is_none() {
            if let Some(system) = &self.system {
                match system.verify_server_cert(
                    end_entity,
                    intermediates,
                    server_name,
                    ocsp_response,
                    now,
                ) {
                    Ok(verified) => return Ok(verified),
                    Err(rustls::Error::InvalidCertificate(_)) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        Err(rustls::Error::General(format!(
            "{UNVERIFIED_PREFIX}{presented}"
        )))
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub fn unverified_thumbprint(mut error: &(dyn std::error::Error + 'static)) -> Option<String> {
    loop {
        let message = error.to_string();
        if let Some((_, tail)) = message.split_once(UNVERIFIED_PREFIX) {
            let fingerprint: String = tail.chars().take_while(char::is_ascii_hexdigit).collect();
            if fingerprint.len() == 64 {
                return Some(fingerprint.to_ascii_lowercase());
            }
        }
        error = error.source()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::NamedGroup;

    #[test]
    fn connections_offer_the_hybrid_first_and_keep_older_groups() {
        let config = build_client_config(None);
        let groups = &config.crypto_provider().kx_groups;
        let names: Vec<_> = groups.iter().map(|g| g.name()).collect();
        assert_eq!(names[0], NamedGroup::X25519MLKEM768);
        for older in [
            NamedGroup::X25519,
            NamedGroup::secp256r1,
            NamedGroup::secp384r1,
        ] {
            assert!(names.contains(&older), "{older:?} is not offered");
        }
    }

    #[test]
    fn pinned_verifier_rejects_changed_certificate() {
        let cert = CertificateDer::from(vec![1, 2, 3]);
        let fp = thumbprint_of(std::slice::from_ref(&cert)).unwrap();
        let name = ServerName::try_from("test.example").unwrap();
        let verifier = ThumbprintVerifier {
            pinned: Some(fp),
            system: None,
        };
        assert!(verifier
            .verify_server_cert(
                &cert,
                &[],
                &name,
                &[],
                UnixTime::since_unix_epoch(std::time::Duration::ZERO)
            )
            .is_ok());
        let different = CertificateDer::from(vec![4, 5, 6]);
        let error = verifier
            .verify_server_cert(
                &different,
                &[],
                &name,
                &[],
                UnixTime::since_unix_epoch(std::time::Duration::ZERO),
            )
            .unwrap_err();
        assert_eq!(unverified_thumbprint(&error), thumbprint_of(&[different]));
    }
}
