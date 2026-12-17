use super::*;
use crate::release_verification::{
    ReleaseBundleSource, ReleaseVerificationOutcome, ReleaseVerifier, RELEASE_VERIFICATION_HEADER,
};
use crate::transport_v2::client::{SessionResponder, TestV2ServerState};
use crate::ClientApp;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, Request, Respond, ResponseTemplate,
};

const DEVELOPMENT_PCR0: &str =
    "9caf0196d84084520477ddb71097be01fedcf2fa9aa18c3864891a6c3b833f549e74720697314986cbe439bffdd3c6ce";
const DEVELOPMENT_PCR1: &str =
    "fd4f3c58b46537910b09bcc0a8de26f7032d166e9cd6d7ed443405981ec1d4216cbdbee32b5447fc2163622e8fa1734b";
const DEVELOPMENT_PCR2: &str =
    "6c717c63612ec1850eb0977a1a95959f4eae0c7fcf80f1e067c1c156677d1e01911f07ae0558176c9ad13cee02d9bb36";

fn development_release_pcrs() -> HashMap<usize, Vec<u8>> {
    [DEVELOPMENT_PCR0, DEVELOPMENT_PCR1, DEVELOPMENT_PCR2]
        .into_iter()
        .enumerate()
        .map(|(index, pcr)| (index, hex::decode(pcr).unwrap()))
        .collect()
}

fn release_verification_headers(request: &Value) -> Vec<&str> {
    request["headers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|header| {
            header["name"]
                .as_str()
                .unwrap()
                .eq_ignore_ascii_case(RELEASE_VERIFICATION_HEADER)
        })
        .map(|header| header["value"].as_str().unwrap())
        .collect()
}

#[test]
fn all_constructors_default_to_report_only_mode() {
    let url = "https://enclave.example.test";
    let static_policy = Pcr0TrustPolicy::from_static_allowlist([DEVELOPMENT_PCR0]).unwrap();
    let verifier = ReleaseVerifier::new(Pcr0Environment::Development).unwrap();

    let clients = [
        OpenSecretClient::new(url).unwrap(),
        OpenSecretClient::new_with_pcr0_environment(url, Pcr0Environment::Development).unwrap(),
        OpenSecretClient::new_with_pcr0_trust_policy(url, static_policy.clone()).unwrap(),
        OpenSecretClient::new_with_release_verifier(url, verifier).unwrap(),
        OpenSecretClient::new_with_api_key(url, "fixture-key".into()).unwrap(),
        OpenSecretClient::new_with_api_key_and_pcr0_environment(
            url,
            "fixture-key".into(),
            Pcr0Environment::Development,
        )
        .unwrap(),
        OpenSecretClient::new_with_api_key_and_pcr0_trust_policy(
            url,
            "fixture-key".into(),
            static_policy,
        )
        .unwrap(),
    ];

    for client in clients {
        assert!(!client.requires_release_verification());
    }
}

#[test]
fn require_release_verification_rejects_static_allowlist_with_configuration_error() {
    let url = "https://enclave.example.test";
    let static_policy = Pcr0TrustPolicy::from_static_allowlist([DEVELOPMENT_PCR0]).unwrap();

    let err = OpenSecretClient::new_with_pcr0_trust_policy(url, static_policy.clone())
        .unwrap()
        .with_require_release_verification(true)
        .err()
        .expect("static allowlist cannot require release verification");
    assert!(matches!(err, Error::Configuration(_)));

    let api_key_err = OpenSecretClient::new_with_api_key_and_pcr0_trust_policy(
        url,
        "fixture-key".into(),
        static_policy.clone(),
    )
    .unwrap()
    .with_require_release_verification(true)
    .err()
    .expect("static allowlist API-key client cannot require release verification");
    assert!(matches!(api_key_err, Error::Configuration(_)));

    let disabled = OpenSecretClient::new_with_pcr0_trust_policy(url, static_policy)
        .unwrap()
        .with_require_release_verification(false)
        .unwrap();
    assert!(!disabled.requires_release_verification());
}

#[tokio::test]
async fn require_release_verification_preserves_exact_loopback_mock_server() {
    let server = MockServer::start().await;
    let state = TestV2ServerState::new();
    state.queue_json_response(200, json!({"object": "list", "data": []}));
    Mock::given(method("POST"))
        .and(path("/v3/session"))
        .respond_with(SessionResponder {
            state: Some(state.clone()),
            delay: None,
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v2/request"))
        .respond_with(state.request_responder())
        .expect(1)
        .mount(&server)
        .await;

    let verifier = ReleaseVerifier::new(Pcr0Environment::Development).unwrap();
    let client = OpenSecretClient::new_with_release_verifier(server.uri(), verifier)
        .unwrap()
        .with_require_release_verification(true)
        .unwrap();
    assert!(client.requires_release_verification());

    client.get_models().await.unwrap();
    assert!(client.last_release_verification().is_none());
    let logical = state.captured_requests();
    assert_eq!(logical.len(), 1);
    assert!(release_verification_headers(&logical[0]).is_empty());
}

#[tokio::test]
async fn send_inference_request_strips_caller_release_verification_headers() {
    let server = MockServer::start().await;
    let state = TestV2ServerState::new();
    state.queue_json_response(200, json!({"ok": true}));
    Mock::given(method("POST"))
        .and(path("/v3/session"))
        .respond_with(SessionResponder {
            state: Some(state.clone()),
            delay: None,
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v2/request"))
        .respond_with(state.request_responder())
        .expect(1)
        .mount(&server)
        .await;

    let client = OpenSecretClient::new(server.uri()).unwrap();
    let mut request = HttpRequest::get("/v1/models")
        .header("X-Maple-Release-Verification", "outcome=pass; app=spoofed")
        .header("x-client-metadata", "preserved")
        .body(Bytes::new())
        .unwrap();
    request
        .headers_mut()
        .append(RELEASE_VERIFICATION_HEADER, "second-spoof".parse().unwrap());

    let response = client.send_inference_request(request).await.unwrap();
    collect_response_body(response.into_body()).await.unwrap();

    let logical = state.captured_requests();
    assert!(release_verification_headers(&logical[0]).is_empty());
    assert!(logical[0]["headers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|header| header["name"] == "x-client-metadata" && header["value"] == "preserved"));
    for outer in server.received_requests().await.unwrap() {
        assert!(!outer.headers.contains_key(RELEASE_VERIFICATION_HEADER));
    }
}

#[tokio::test]
async fn enforcing_client_uses_configured_app_and_recovery_gets_fresh_session_latch() {
    let server = MockServer::start().await;
    let state = TestV2ServerState::new();
    for _ in 0..3 {
        state.queue_json_response(200, json!({"object": "list", "data": []}));
    }
    Mock::given(method("POST"))
        .and(path("/v3/session"))
        .respond_with(SessionResponder {
            state: Some(state.clone()),
            delay: None,
        })
        .expect(2)
        .mount(&server)
        .await;

    let responder = state.request_responder();
    let calls = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/v2/request"))
        .respond_with(move |request: &Request| {
            let response = responder.respond(request);
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(400)
                    .insert_header("x-opensecret-error-contract", "1")
                    .insert_header("x-opensecret-error-code", "session_not_found")
            } else {
                response
            }
        })
        .expect(3)
        .mount(&server)
        .await;

    let verifier = ReleaseVerifier::new(Pcr0Environment::Development).unwrap();
    let mut client = OpenSecretClient::new_with_release_verifier(server.uri(), verifier)
        .unwrap()
        .with_require_release_verification(true)
        .unwrap()
        .with_client_app(ClientApp::Work);
    client.transport_v2 = client
        .transport_v2
        .with_fixture_attestation_for_test(development_release_pcrs());

    // First call sends on session 1, receives session_not_found, establishes
    // session 2 (which gets a cached pass and its own fresh latch), and retries.
    client.get_models().await.unwrap();
    // Second call reuses session 2 after its latch was already consumed.
    client.get_models().await.unwrap();

    let logical = state.captured_requests();
    assert_eq!(logical.len(), 3);
    assert_eq!(
        release_verification_headers(&logical[0]),
        vec!["outcome=pass; source=embedded; reason=none; sdk=rust/5.1; app=work; platform=rust"]
    );
    assert_eq!(
        release_verification_headers(&logical[1]),
        vec!["outcome=pass; source=cache; reason=none; sdk=rust/5.1; app=work; platform=rust"]
    );
    assert!(release_verification_headers(&logical[2]).is_empty());

    let last = client
        .last_release_verification()
        .expect("enforcing sessions record release verification");
    assert_eq!(last.outcome, ReleaseVerificationOutcome::Verified);
    assert_eq!(last.source, ReleaseBundleSource::Cache);
}

#[tokio::test]
async fn enforcing_client_surfaces_release_failure_as_attestation_error_without_storing_session() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v3/session"))
        .respond_with(SessionResponder {
            state: None,
            delay: None,
        })
        .expect(1)
        .mount(&server)
        .await;

    let mut pcrs = development_release_pcrs();
    pcrs.get_mut(&1).unwrap()[0] ^= 1;

    let verifier = ReleaseVerifier::new(Pcr0Environment::Development).unwrap();
    let mut client = OpenSecretClient::new_with_release_verifier(server.uri(), verifier)
        .unwrap()
        .with_require_release_verification(true)
        .unwrap();
    client.transport_v2 = client.transport_v2.with_fixture_attestation_for_test(pcrs);

    let err = client
        .perform_attestation_handshake()
        .await
        .expect_err("tampered PCR must block enforcing handshake");
    assert!(matches!(
        err,
        Error::AttestationVerificationFailed(ref message)
            if message.contains("statement-measurement-mismatch")
    ));
    assert!(!err.is_device_clock_problem());
    assert!(client.get_session_id().unwrap().is_none());
}
