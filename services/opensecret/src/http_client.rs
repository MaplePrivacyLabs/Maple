use rustls::crypto::CryptoProvider;
use rustls::NamedGroup;

fn provider_prefers_post_quantum(provider: &CryptoProvider) -> bool {
    provider.kx_groups.first().map(|group| group.name()) == Some(NamedGroup::X25519MLKEM768)
}

/// Install the process-wide Rustls `aws-lc-rs` crypto provider before
/// constructing any Reqwest or Tinfoil client. Installing first ensures
/// `X25519MLKEM768` post-quantum hybrid key exchange is preferred process-wide
/// instead of letting Tinfoil install Ring.
pub(crate) fn install_crypto_provider() -> Result<(), ()> {
    if let Some(provider) = CryptoProvider::get_default() {
        return provider_prefers_post_quantum(provider)
            .then_some(())
            .ok_or(());
    }

    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    // Another thread may have installed a provider between the check and
    // install. Accept it only if it prefers post-quantum key exchange.
    CryptoProvider::get_default()
        .filter(|provider| provider_prefers_post_quantum(provider))
        .map(|_| ())
        .ok_or(())
}

pub(crate) fn client_builder() -> reqwest::ClientBuilder {
    install_crypto_provider().expect("failed to configure a Rustls aws-lc-rs crypto provider");
    reqwest::Client::builder()
}

pub(crate) fn client() -> reqwest::Client {
    client_builder()
        .build()
        .expect("failed to build the default HTTP client")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_crypto_provider_prefers_x25519mlkem768_with_classical_fallback() {
        install_crypto_provider().expect("aws-lc-rs provider should install");
        install_crypto_provider().expect("repeated installation should be idempotent");

        let provider =
            CryptoProvider::get_default().expect("default Rustls provider should be configured");
        let group_names: Vec<NamedGroup> = provider
            .kx_groups
            .iter()
            .map(|group| group.name())
            .collect();

        assert_eq!(group_names.first(), Some(&NamedGroup::X25519MLKEM768));
        assert!(
            group_names.contains(&NamedGroup::X25519),
            "classical X25519 fallback must remain available"
        );
    }

    #[test]
    fn provider_check_rejects_classical_only_provider() {
        let mut classical_only = rustls::crypto::aws_lc_rs::default_provider();
        classical_only
            .kx_groups
            .retain(|group| group.name() != NamedGroup::X25519MLKEM768);

        assert!(!provider_prefers_post_quantum(&classical_only));
    }

    #[test]
    fn default_http_client_builds() {
        let _client = client();
    }
}
