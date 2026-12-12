use std::sync::Arc;

use rustls::{ClientConfig, RootCertStore};

/// Build an explicit `aws-lc-rs` TLS client config without touching the
/// process-global `CryptoProvider` default, which a library crate must not set.
fn base_client_config(alpn_protocols: Vec<Vec<u8>>) -> ClientConfig {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs supports rustls safe default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = alpn_protocols;
    config
}

/// TLS configuration for `reqwest 0.13` clients with HTTP/2 enabled.
pub(crate) fn http2_client_config() -> ClientConfig {
    base_client_config(vec![b"h2".to_vec(), b"http/1.1".to_vec()])
}

/// TLS configuration for `reqwest 0.13` clients without HTTP/2 enabled (e.g. Sigstore TUF).
pub(crate) fn http1_client_config() -> ClientConfig {
    base_client_config(vec![b"http/1.1".to_vec()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        pcr::{Pcr0Environment, Pcr0TrustPolicy},
        release_verification::{tuf_http_client, ReleaseVerifier},
        transport_v2::client::TransportV2Client,
    };
    use rustls::crypto::CryptoProvider;

    #[test]
    fn provider_prefers_post_quantum_key_exchange_with_x25519_fallback() {
        let provider = rustls::crypto::aws_lc_rs::default_provider();
        assert_eq!(
            provider.kx_groups.first().map(|group| group.name()),
            Some(rustls::NamedGroup::X25519MLKEM768)
        );
        assert!(provider
            .kx_groups
            .iter()
            .any(|group| group.name() == rustls::NamedGroup::X25519));
    }

    #[test]
    fn client_configs_advertise_matching_alpn_protocols() {
        assert_eq!(
            http2_client_config().alpn_protocols,
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        );
        assert_eq!(
            http1_client_config().alpn_protocols,
            vec![b"http/1.1".to_vec()]
        );
    }

    #[test]
    fn sdk_http_clients_build_without_installing_global_crypto_provider() {
        assert!(
            CryptoProvider::get_default().is_none(),
            "library tests expect no process-global rustls CryptoProvider"
        );

        reqwest::Client::builder()
            .tls_backend_preconfigured(http2_client_config())
            .build()
            .expect("reqwest 0.13 client should build with preconfigured TLS");
        TransportV2Client::new(
            "https://enclave.trymaple.ai".to_string(),
            Pcr0TrustPolicy::official(),
        )
        .expect("TransportV2Client should build without a global CryptoProvider");
        ReleaseVerifier::new(Pcr0Environment::Production)
            .expect("ReleaseVerifier should build without a global CryptoProvider");
        tuf_http_client().expect("TUF HTTP client should build without a global CryptoProvider");

        assert!(
            CryptoProvider::get_default().is_none(),
            "maple-sdk must never install a process-global rustls CryptoProvider"
        );
    }
}
