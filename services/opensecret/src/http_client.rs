use rustls::crypto::CryptoProvider;
use rustls::NamedGroup;
use std::time::Duration;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub(crate) enum BodyReadError {
    Transport(reqwest::Error),
    TooLarge { max_bytes: usize },
}

impl std::fmt::Display for BodyReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(err) => write!(f, "HTTP body read failed: {err}"),
            Self::TooLarge { max_bytes } => {
                write!(f, "HTTP response body exceeds {max_bytes} byte limit")
            }
        }
    }
}

impl std::error::Error for BodyReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport(err) => Some(err),
            Self::TooLarge { .. } => None,
        }
    }
}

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

/// Base builder for outbound HTTP clients. Defaults to disabling redirects,
/// bypassing ambient proxy environment variables, and bounding TCP/TLS connect
/// latency while intentionally leaving total request timeout unset so
/// long-running streaming inference callers can manage stream deadlines
/// themselves.
pub(crate) fn client_builder() -> reqwest::ClientBuilder {
    install_crypto_provider().expect("failed to configure a Rustls aws-lc-rs crypto provider");
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
}

/// Streams a `reqwest::Response` body into memory up to `max_bytes`, rejecting
/// oversized payloads early without unbounded allocation.
pub(crate) async fn read_body_limited(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, BodyReadError> {
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(BodyReadError::TooLarge { max_bytes });
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(BodyReadError::Transport)? {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(BodyReadError::TooLarge { max_bytes });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        http::{header, StatusCode},
        routing::get,
        Router,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tokio::net::TcpListener;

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
        let _client = client_builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("client builder should build");
    }

    #[tokio::test]
    async fn default_client_does_not_follow_redirects() {
        let target_hits = Arc::new(AtomicUsize::new(0));
        let hits = target_hits.clone();
        let app = Router::new()
            .route(
                "/start",
                get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/target")]) }),
            )
            .route(
                "/target",
                get(move || {
                    hits.fetch_add(1, Ordering::SeqCst);
                    async { StatusCode::OK }
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let client = client_builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let response = client
            .get(format!("http://{address}/start"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(target_hits.load(Ordering::SeqCst), 0);
        server.abort();
    }

    #[tokio::test]
    async fn read_body_limited_enforces_exact_byte_bound() {
        use axum::body::Body;
        use futures_util::stream;

        // 128 'a' bytes gzip-compressed (24 bytes on the wire -> expands past a
        // 32-byte limit after reqwest transparent gzip decoding).
        const GZIP_128_AS: &[u8] = &[
            0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0xff, 0x4b, 0x4c, 0x1c, 0x58,
            0x00, 0x00, 0x8c, 0x36, 0x2b, 0xf1, 0x80, 0x00, 0x00, 0x00,
        ];

        let app = Router::new()
            .route("/exact", get(|| async { "12345" }))
            .route("/too-big", get(|| async { "123456" }))
            .route(
                "/chunked-ok",
                get(|| async {
                    Body::from_stream(stream::iter([
                        Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"12")),
                        Ok(bytes::Bytes::from_static(b"345")),
                    ]))
                }),
            )
            .route(
                "/chunked-too-big",
                get(|| async {
                    Body::from_stream(stream::iter([
                        Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"123")),
                        Ok(bytes::Bytes::from_static(b"456")),
                    ]))
                }),
            )
            .route(
                "/gzip-too-big",
                get(|| async {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_ENCODING, "gzip")],
                        GZIP_128_AS,
                    )
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let client = client_builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let exact = client
            .get(format!("http://{address}/exact"))
            .send()
            .await
            .unwrap();
        assert_eq!(read_body_limited(exact, 5).await.unwrap(), b"12345");

        let too_big = client
            .get(format!("http://{address}/too-big"))
            .send()
            .await
            .unwrap();
        assert!(matches!(
            read_body_limited(too_big, 5).await,
            Err(BodyReadError::TooLarge { max_bytes: 5 })
        ));

        let chunked_ok = client
            .get(format!("http://{address}/chunked-ok"))
            .send()
            .await
            .unwrap();
        assert!(chunked_ok.content_length().is_none());
        assert_eq!(read_body_limited(chunked_ok, 5).await.unwrap(), b"12345");

        let chunked_too_big = client
            .get(format!("http://{address}/chunked-too-big"))
            .send()
            .await
            .unwrap();
        assert!(chunked_too_big.content_length().is_none());
        assert!(matches!(
            read_body_limited(chunked_too_big, 5).await,
            Err(BodyReadError::TooLarge { max_bytes: 5 })
        ));

        let gzip_too_big = client
            .get(format!("http://{address}/gzip-too-big"))
            .send()
            .await
            .unwrap();
        assert!(matches!(
            read_body_limited(gzip_too_big, 32).await,
            Err(BodyReadError::TooLarge { max_bytes: 32 })
        ));
        server.abort();
    }
}
