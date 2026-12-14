use super::*;
use crate::{
    managed_host::{
        build_managed_host_logout_pop_message, build_managed_host_redeem_pop_message,
        build_managed_host_refresh_pop_message, verify_managed_host_pop_strict,
        Ed25519ManagedHostKey, ManagedHostGrantRequest, ManagedHostHandoffGrant,
        MANAGED_HOST_CATEGORY_WORK,
    },
    transport_v2::client::{SessionResponder, TestV2ServerState},
};
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

fn test_signer() -> Arc<Ed25519ManagedHostKey> {
    let mut seed = [0u8; 32];
    hex::decode_to_slice(
        "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
        &mut seed,
    )
    .unwrap();
    Arc::new(Ed25519ManagedHostKey::from_seed(seed).unwrap())
}

fn encoded_timing_token(exp: u64) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"ES256K","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(format!(r#"{{"exp":{exp}}}"#));
    format!("{header}.{payload}.sig")
}

#[tokio::test]
async fn controller_create_list_and_revoke_managed_host_round_trip() {
    let server = MockServer::start().await;
    let state = TestV2ServerState::new();
    let signer = test_signer();
    let host_pubkey = signer.host_public_key_hex();
    let grant_session_id = Uuid::new_v4();
    let target_session_id = "0123456789abcdef0123456789abcdef";
    let target_request_id = "fedcba9876543210fedcba9876543210";

    state.queue_json_response(
        200,
        serde_json::json!({
            "grant": "e30.e30.Z3JhbnQ",
            "session_id": grant_session_id,
            "expires_at": 1_700_000_300u64,
        }),
    );
    state.queue_json_response(
        200,
        serde_json::json!({
            "hosts": [{
                "session_id": grant_session_id,
                "category": MANAGED_HOST_CATEGORY_WORK,
                "host_public_key": host_pubkey,
                "device_name": "work-vm-1",
                "approved_at": 1_700_000_000i64,
                "last_refreshed_at": 1_700_000_000i64,
                "inactivity_expires_at": 1_702_592_000i64,
                "absolute_expires_at": 1_707_776_000i64,
                "revoked_at": null,
            }]
        }),
    );
    state.queue_json_response(
        200,
        serde_json::json!({
            "session_id": grant_session_id,
            "revoked_at": 1_700_001_000i64,
        }),
    );

    Mock::given(method("POST"))
        .and(path("/v2/session"))
        .respond_with(SessionResponder {
            server_secret: [0x61; 32],
            state: Some(state.clone()),
            delay: None,
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v2/request"))
        .respond_with(state.request_responder())
        .expect(3)
        .mount(&server)
        .await;

    let controller = OpenSecretClient::new(server.uri()).unwrap();
    let far_future_token = encoded_timing_token(4_102_444_800);
    controller
        .set_tokens(far_future_token.clone(), Some("user-refresh".to_string()))
        .unwrap();

    let created = controller
        .create_managed_host_grant(ManagedHostGrantRequest {
            target_session_id: target_session_id.to_string(),
            target_request_id: target_request_id.to_string(),
            host_public_key: host_pubkey.clone(),
            proof_algorithm: crate::managed_host::HostProofAlgorithm::Ed25519,
            device_name: Some("work-vm-1".to_string()),
        })
        .await
        .unwrap();
    assert_eq!(created.session_id, grant_session_id);
    assert_eq!(created.expires_at, 1_700_000_300);
    assert_eq!(created.grant, "e30.e30.Z3JhbnQ");

    let listed = controller.list_managed_hosts().await.unwrap();
    assert_eq!(listed.hosts.len(), 1);
    assert_eq!(listed.hosts[0].session_id, grant_session_id);
    assert_eq!(listed.hosts[0].host_public_key, host_pubkey);
    assert_eq!(listed.hosts[0].device_name.as_deref(), Some("work-vm-1"));

    let revoked = controller
        .revoke_managed_host(grant_session_id)
        .await
        .unwrap();
    assert_eq!(revoked.session_id, grant_session_id);
    assert_eq!(revoked.revoked_at, 1_700_001_000);

    let logical = state.captured_requests();
    assert_eq!(logical.len(), 3);
    assert_eq!(logical[0]["method"], "POST");
    assert_eq!(logical[0]["target"], "/auth/managed-host/grant");
    assert_eq!(logical[0]["credential"]["kind"], "bearer");
    assert_eq!(logical[0]["credential"]["value"], far_future_token);

    assert_eq!(logical[1]["method"], "GET");
    assert_eq!(logical[1]["target"], "/v1/managed-hosts");
    assert_eq!(logical[1]["credential"]["kind"], "bearer");

    assert_eq!(logical[2]["method"], "POST");
    assert_eq!(
        logical[2]["target"],
        format!("/v1/managed-hosts/{grant_session_id}/revoke")
    );
    assert_eq!(logical[2]["credential"]["kind"], "bearer");

    let bodies = state.captured_request_bodies();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bodies[0]).unwrap(),
        serde_json::json!({
            "target_session_id": target_session_id,
            "target_request_id": target_request_id,
            "host_public_key": host_pubkey,
            "proof_algorithm": "ed25519",
            "device_name": "work-vm-1",
        })
    );
}

#[tokio::test]
async fn create_managed_host_grant_validates_before_network_use() {
    let client = OpenSecretClient::new("http://127.0.0.1:1").unwrap();
    client
        .set_tokens(encoded_timing_token(4_102_444_800), None)
        .unwrap();

    let bad_req = ManagedHostGrantRequest {
        target_session_id: "not-hex".to_string(),
        target_request_id: "fedcba9876543210fedcba9876543210".to_string(),
        host_public_key: test_signer().host_public_key_hex(),
        proof_algorithm: crate::managed_host::HostProofAlgorithm::Ed25519,
        device_name: None,
    };
    assert!(matches!(
        client.create_managed_host_grant(bad_req).await,
        Err(Error::Configuration(_))
    ));
}

#[tokio::test]
async fn managed_host_handoff_prepare_and_redeem_verifies_pop_over_exact_transport_ids() {
    let server = MockServer::start().await;
    let state = TestV2ServerState::new();
    let signer = test_signer();
    let host_pubkey = signer.host_public_key_hex();
    let user_id = Uuid::new_v4();
    let session_id = Uuid::new_v4();
    let grant_str = "e30.e30.bWFuYWdlZF9ob3N0X2dyYW50";

    state.queue_json_response(
        200,
        serde_json::json!({
            "id": user_id,
            "email": "user@example.com",
            "session_id": session_id,
            "category": MANAGED_HOST_CATEGORY_WORK,
            "access_token": "mh-access-1",
            "refresh_token": "mh-refresh-1",
            "inactivity_expires_at": 1_702_592_000i64,
            "absolute_expires_at": 1_707_776_000i64,
        }),
    );
    Mock::given(method("POST"))
        .and(path("/v2/session"))
        .respond_with(SessionResponder {
            server_secret: [0x62; 32],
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

    let guest = OpenSecretClient::new(server.uri()).unwrap();
    let prepared = guest.prepare_managed_host_handoff().await.unwrap();
    let advertised_session_id = prepared.session_id().to_string();
    let advertised_request_id = prepared.request_id().to_string();
    let dbg = format!("{prepared:?}");
    assert!(dbg.contains(&advertised_session_id));
    assert!(dbg.contains(&advertised_request_id));

    let response = guest
        .redeem_managed_host_handoff(
            prepared,
            ManagedHostHandoffGrant::new(grant_str).unwrap(),
            Arc::clone(&signer) as Arc<dyn ManagedHostPoPSigner>,
        )
        .await
        .unwrap();
    assert_eq!(response.id, user_id);
    assert_eq!(response.session_id, session_id);
    assert_eq!(response.category, MANAGED_HOST_CATEGORY_WORK);
    assert!(guest.is_managed_host_session().unwrap());
    assert_eq!(
        guest.managed_host_public_key().unwrap().as_deref(),
        Some(host_pubkey.as_str())
    );
    let tokens = guest.get_tokens().unwrap().unwrap();
    assert_eq!(tokens.access_token, "mh-access-1");
    assert_eq!(tokens.refresh_token.as_deref(), Some("mh-refresh-1"));

    let logical = state.captured_requests();
    assert_eq!(logical.len(), 1);
    assert_eq!(logical[0]["credential"], serde_json::Value::Null);
    assert_eq!(logical[0]["cache_namespace_root"], serde_json::Value::Null);
    assert_eq!(logical[0]["method"], "POST");
    assert_eq!(logical[0]["target"], "/auth/managed-host/redeem");
    assert_eq!(
        state.captured_request_ids(),
        vec![advertised_request_id.clone()]
    );

    let bodies = state.captured_request_bodies();
    let body_json: serde_json::Value = serde_json::from_slice(&bodies[0]).unwrap();
    assert_eq!(body_json["grant"], grant_str);
    let captured_signature = body_json["signature"].as_str().unwrap();

    let expected_pop = build_managed_host_redeem_pop_message(
        grant_str,
        &advertised_session_id,
        &advertised_request_id,
        &host_pubkey,
    )
    .unwrap();
    verify_managed_host_pop_strict(&host_pubkey, &expected_pop, captured_signature).unwrap();

    let outer = server.received_requests().await.unwrap();
    assert_eq!(outer.len(), 2);
    assert_eq!(
        outer[1].headers.get("x-session-id").unwrap(),
        advertised_session_id.as_str()
    );
    assert!(!outer[1].headers.contains_key(header::AUTHORIZATION));
    assert!(!outer[1].headers.contains_key(header::COOKIE));
    for secret in [grant_str, captured_signature, "mh-access-1", "mh-refresh-1"] {
        assert!(!outer[1]
            .body
            .windows(secret.len())
            .any(|window| window == secret.as_bytes()));
    }
}

#[tokio::test]
async fn managed_host_handoff_requires_anonymous_client_and_guards_against_races() {
    let server = MockServer::start().await;
    let state = TestV2ServerState::new();
    Mock::given(method("POST"))
        .and(path("/v2/session"))
        .respond_with(SessionResponder {
            server_secret: [0x63; 32],
            state: Some(state.clone()),
            delay: None,
        })
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v2/request"))
        .respond_with(state.request_responder())
        .expect(0)
        .mount(&server)
        .await;

    let signer: Arc<dyn ManagedHostPoPSigner> = test_signer();

    // Non-anonymous client cannot prepare managed-host handoff.
    let authenticated = OpenSecretClient::new_with_api_key(server.uri(), "api-key".into()).unwrap();
    assert!(matches!(
        authenticated.prepare_managed_host_handoff().await,
        Err(Error::Authentication(msg)) if msg == "Managed-host handoff requires an anonymous client"
    ));

    // Credential change after prepare rejects redeem before network use.
    let guest = OpenSecretClient::new(server.uri()).unwrap();
    let prepared = guest.prepare_managed_host_handoff().await.unwrap();
    guest.set_tokens("other-access".to_string(), None).unwrap();
    assert!(matches!(
        guest
            .redeem_managed_host_handoff(
                prepared,
                ManagedHostHandoffGrant::new("e30.e30.c2ln").unwrap(),
                Arc::clone(&signer),
            )
            .await,
        Err(Error::Authentication(msg)) if msg == "Authentication changed during managed-host handoff"
    ));

    // Replacing transport session after prepare rejects redeem before network use.
    let guest2 = OpenSecretClient::new(server.uri()).unwrap();
    let prepared2 = guest2.prepare_managed_host_handoff().await.unwrap();
    guest2
        .clear_transport_session_if(&guest2.current_transport_session().unwrap().unwrap())
        .unwrap();
    assert!(matches!(
        guest2
            .redeem_managed_host_handoff(
                prepared2,
                ManagedHostHandoffGrant::new("e30.e30.c2ln").unwrap(),
                signer,
            )
            .await,
        Err(Error::Session(msg)) if msg == "Managed-host transport session is no longer current"
    ));
}

#[tokio::test]
async fn managed_host_explicit_refresh_signs_pop_with_resumption_credential() {
    let server = MockServer::start().await;
    let state = TestV2ServerState::new();
    let signer = test_signer();
    let host_pubkey = signer.host_public_key_hex();

    state.queue_json_response(
        200,
        serde_json::json!({
            "access_token": "mh-access-2",
            "refresh_token": "mh-refresh-2",
            "inactivity_expires_at": 1_703_000_000i64,
            "absolute_expires_at": 1_707_776_000i64,
        }),
    );
    Mock::given(method("POST"))
        .and(path("/v2/session"))
        .respond_with(SessionResponder {
            server_secret: [0x64; 32],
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

    let guest = OpenSecretClient::new(server.uri())
        .unwrap()
        .with_client_app(crate::ClientApp::Work);
    guest
        .set_managed_host_tokens(
            "mh-access-1".to_string(),
            Some("mh-refresh-1".to_string()),
            Arc::clone(&signer) as Arc<dyn ManagedHostPoPSigner>,
        )
        .unwrap();

    let refreshed = guest.refresh_managed_host_token().await.unwrap();
    assert_eq!(refreshed.access_token, "mh-access-2");
    assert_eq!(refreshed.refresh_token, "mh-refresh-2");
    assert_eq!(refreshed.inactivity_expires_at, 1_703_000_000);
    assert_eq!(refreshed.absolute_expires_at, 1_707_776_000);

    // Tokens rotated while managed-host signer remains active.
    assert!(guest.is_managed_host_session().unwrap());
    assert_eq!(
        guest.managed_host_public_key().unwrap().as_deref(),
        Some(host_pubkey.as_str())
    );
    let tokens = guest.get_tokens().unwrap().unwrap();
    assert_eq!(tokens.access_token, "mh-access-2");
    assert_eq!(tokens.refresh_token.as_deref(), Some("mh-refresh-2"));

    let logical = state.captured_requests();
    assert_eq!(logical.len(), 1);
    assert_eq!(logical[0]["method"], "POST");
    assert_eq!(logical[0]["target"], "/auth/managed-host/refresh");
    assert_eq!(logical[0]["credential"]["kind"], "resumption");
    assert_eq!(logical[0]["credential"]["value"], "mh-refresh-1");
    assert_eq!(logical[0]["cache_namespace_root"], serde_json::Value::Null);
    assert!(logical[0]["headers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["name"] == "x-maple-client-app" && h["value"] == "work"));

    let outer = server.received_requests().await.unwrap();
    let outer_session_id = outer[1]
        .headers
        .get("x-session-id")
        .unwrap()
        .to_str()
        .unwrap();
    let captured_request_id = &state.captured_request_ids()[0];
    let bodies = state.captured_request_bodies();
    let body_json: serde_json::Value = serde_json::from_slice(&bodies[0]).unwrap();
    let captured_signature = body_json["signature"].as_str().unwrap();

    let expected_pop = build_managed_host_refresh_pop_message(
        "mh-refresh-1",
        outer_session_id,
        captured_request_id,
        &host_pubkey,
    )
    .unwrap();
    verify_managed_host_pop_strict(&host_pubkey, &expected_pop, captured_signature).unwrap();
}

#[tokio::test]
async fn managed_host_preflight_refresh_coalesces_concurrent_requests_with_pop() {
    let server = MockServer::start().await;
    let state = TestV2ServerState::new();
    let signer = test_signer();
    let host_pubkey = signer.host_public_key_hex();
    let fresh_access = encoded_timing_token(4_102_444_800);

    state.queue_json_response(
        200,
        serde_json::json!({
            "access_token": fresh_access,
            "refresh_token": "mh-refresh-rotated",
            "inactivity_expires_at": 1_703_000_000i64,
            "absolute_expires_at": 1_707_776_000i64,
        }),
    );
    for _ in 0..2 {
        state.queue_json_response(
            200,
            serde_json::json!({
                "object": "list",
                "data": [],
            }),
        );
    }
    Mock::given(method("POST"))
        .and(path("/v2/session"))
        .respond_with(SessionResponder {
            server_secret: [0x65; 32],
            state: Some(state.clone()),
            delay: None,
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v2/request"))
        .respond_with(state.request_responder())
        .expect(3)
        .mount(&server)
        .await;

    let guest = OpenSecretClient::new(server.uri()).unwrap();
    guest
        .set_managed_host_tokens(
            encoded_timing_token(0),
            Some("mh-refresh-initial".to_string()),
            Arc::clone(&signer) as Arc<dyn ManagedHostPoPSigner>,
        )
        .unwrap();

    let (first, second) = tokio::join!(guest.get_models(), guest.get_models());
    assert!(first.is_ok());
    assert!(second.is_ok());

    let logical = state.captured_requests();
    assert_eq!(logical.len(), 3);
    assert_eq!(logical[0]["target"], "/auth/managed-host/refresh");
    assert_eq!(logical[0]["credential"]["kind"], "resumption");
    assert_eq!(logical[0]["credential"]["value"], "mh-refresh-initial");
    for req in &logical[1..] {
        assert_eq!(req["target"], "/v1/models");
        assert_eq!(req["credential"]["kind"], "bearer");
        assert_eq!(req["credential"]["value"], fresh_access);
    }

    let outer = server.received_requests().await.unwrap();
    let outer_session_id = outer[1]
        .headers
        .get("x-session-id")
        .unwrap()
        .to_str()
        .unwrap();
    let refresh_request_id = &state.captured_request_ids()[0];
    let refresh_body: serde_json::Value =
        serde_json::from_slice(&state.captured_request_bodies()[0]).unwrap();
    let refresh_sig = refresh_body["signature"].as_str().unwrap();
    let expected_pop = build_managed_host_refresh_pop_message(
        "mh-refresh-initial",
        outer_session_id,
        refresh_request_id,
        &host_pubkey,
    )
    .unwrap();
    verify_managed_host_pop_strict(&host_pubkey, &expected_pop, refresh_sig).unwrap();
}

#[tokio::test]
async fn managed_host_refresh_clears_state_on_401_and_never_replays_on_recovery_hint() {
    // Part A: authenticated 401 clears tokens and managed-host signer.
    {
        let server = MockServer::start().await;
        let state = TestV2ServerState::new();
        state.queue_json_response(401, serde_json::json!({ "error": "InvalidJwt" }));
        Mock::given(method("POST"))
            .and(path("/v2/session"))
            .respond_with(SessionResponder {
                server_secret: [0x66; 32],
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

        let guest = OpenSecretClient::new(server.uri()).unwrap();
        guest
            .set_managed_host_tokens(
                "mh-access".to_string(),
                Some("mh-refresh".to_string()),
                test_signer() as Arc<dyn ManagedHostPoPSigner>,
            )
            .unwrap();

        let err = guest.refresh_token().await.unwrap_err();
        assert_eq!(err.api_status(), Some(401));
        assert!(guest.get_tokens().unwrap().is_none());
        assert!(!guest.is_managed_host_session().unwrap());
        assert_eq!(guest.managed_host_public_key().unwrap(), None);
    }

    // Part B: unauthenticated outer SessionRecoveryHint never auto-replays single-use refresh
    // (preventing forged hints from triggering RFC 9700 RefreshReuseDetected), retires the
    // transport session, and preserves stored credentials.
    {
        let server = MockServer::start().await;
        let state = TestV2ServerState::new();
        Mock::given(method("POST"))
            .and(path("/v2/session"))
            .respond_with(SessionResponder {
                server_secret: [0x67; 32],
                state: Some(state.clone()),
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(
                ResponseTemplate::new(400)
                    .insert_header("x-opensecret-error-contract", "1")
                    .insert_header("x-opensecret-error-code", "session_not_found"),
            )
            .expect(1)
            .mount(&server)
            .await;

        let guest = OpenSecretClient::new(server.uri()).unwrap();
        guest
            .set_managed_host_tokens(
                "mh-access".to_string(),
                Some("mh-refresh".to_string()),
                test_signer() as Arc<dyn ManagedHostPoPSigner>,
            )
            .unwrap();

        assert!(matches!(
            guest.refresh_managed_host_token().await,
            Err(Error::InvalidResponse(_))
        ));
        assert!(guest.get_session_id().unwrap().is_none());
        assert!(guest.is_managed_host_session().unwrap());
        assert_eq!(
            guest.get_refresh_token().unwrap().as_deref(),
            Some("mh-refresh")
        );
    }
}

#[test]
fn logout_request_redacts_refresh_token_in_debug() {
    let req = LogoutRequest {
        refresh_token: "secret-logout-refresh-token".to_string(),
        push_device_id: Some(Uuid::nil()),
    };
    let dbg = format!("{req:?}");
    assert!(!dbg.contains("secret-logout-refresh-token"));
    assert!(dbg.contains("[REDACTED]"));
}

#[tokio::test]
async fn controller_list_revoke_and_revoke_other_sessions_round_trip() {
    let server = MockServer::start().await;
    let state = TestV2ServerState::new();
    let current_sid = Uuid::new_v4();
    let other_sid = Uuid::new_v4();

    state.queue_json_response(
        200,
        serde_json::json!({
            "sessions": [
                {
                    "session_id": current_sid,
                    "category": "user",
                    "is_current": true,
                    "is_active": true,
                    "client_app": "work",
                    "device_name": null,
                    "host_public_key": null,
                    "approved_at": 1_700_000_000i64,
                    "last_refreshed_at": 1_700_000_100i64,
                    "inactivity_expires_at": 1_702_592_100i64,
                    "absolute_expires_at": null,
                    "revoked_at": null,
                    "revocation_reason": null,
                },
                {
                    "session_id": other_sid,
                    "category": "user",
                    "is_current": false,
                    "is_active": false,
                    "client_app": "chat",
                    "device_name": null,
                    "host_public_key": null,
                    "approved_at": 1_699_999_000i64,
                    "last_refreshed_at": 1_699_999_500i64,
                    "inactivity_expires_at": 1_702_591_500i64,
                    "absolute_expires_at": null,
                    "revoked_at": 1_700_000_050i64,
                    "revocation_reason": "user_revoked_session",
                }
            ]
        }),
    );
    state.queue_json_response(
        200,
        serde_json::json!({
            "session_id": other_sid,
            "category": "user",
            "revoked_at": 1_700_000_200i64,
        }),
    );
    state.queue_json_response(
        200,
        serde_json::json!({
            "revoked_count": 2u64,
            "revoked_user_count": 1u64,
            "revoked_managed_host_count": 1u64,
            "revoked_at": 1_700_000_300i64,
        }),
    );

    Mock::given(method("POST"))
        .and(path("/v2/session"))
        .respond_with(SessionResponder {
            server_secret: [0x61; 32],
            state: Some(state.clone()),
            delay: None,
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v2/request"))
        .respond_with(state.request_responder())
        .expect(3)
        .mount(&server)
        .await;

    let controller = OpenSecretClient::new(server.uri())
        .unwrap()
        .with_client_app(crate::ClientApp::Work);
    let far_future_token = encoded_timing_token(4_102_444_800);
    controller
        .set_tokens(far_future_token, Some("user-refresh".to_string()))
        .unwrap();

    let listed = controller.list_sessions().await.unwrap();
    assert_eq!(listed.sessions.len(), 2);
    assert!(listed.sessions[0].is_current);
    assert!(listed.sessions[0].is_active);
    assert_eq!(listed.sessions[0].client_app.as_deref(), Some("work"));
    assert!(!listed.sessions[1].is_current);
    assert!(!listed.sessions[1].is_active);
    assert_eq!(listed.sessions[1].client_app.as_deref(), Some("chat"));

    let revoked = controller.revoke_session(other_sid).await.unwrap();
    assert_eq!(revoked.session_id, other_sid);
    assert_eq!(revoked.category, "user");
    assert_eq!(revoked.revoked_at, 1_700_000_200);

    let rev_others = controller.revoke_other_sessions(true).await.unwrap();
    assert_eq!(rev_others.revoked_count, 2);
    assert_eq!(rev_others.revoked_user_count, 1);
    assert_eq!(rev_others.revoked_managed_host_count, 1);
    assert_eq!(rev_others.revoked_at, 1_700_000_300);

    let logical = state.captured_requests();
    assert_eq!(logical.len(), 3);
    assert_eq!(logical[0]["method"], "GET");
    assert_eq!(logical[0]["target"], "/v1/sessions");
    assert_eq!(logical[1]["method"], "POST");
    assert_eq!(
        logical[1]["target"],
        format!("/v1/sessions/{other_sid}/revoke")
    );
    assert_eq!(logical[2]["method"], "POST");
    assert_eq!(logical[2]["target"], "/v1/sessions/revoke-others");
    let bodies = state.captured_request_bodies();
    let rev_others_body: serde_json::Value = serde_json::from_slice(&bodies[2]).unwrap();
    assert_eq!(
        rev_others_body,
        serde_json::json!({ "include_managed_hosts": true })
    );
}

#[tokio::test]
async fn on_tokens_updated_fires_on_proactive_and_explicit_refresh_without_deadlock() {
    let server = MockServer::start().await;
    let state = TestV2ServerState::new();
    let signer = test_signer();
    let fresh_access_1 = encoded_timing_token(4_102_444_800);
    let fresh_access_2 = encoded_timing_token(4_102_448_400);

    // 1. Proactive refresh triggered by get_models().
    state.queue_json_response(
        200,
        serde_json::json!({
            "access_token": fresh_access_1,
            "refresh_token": "mh-refresh-rotated-1",
            "inactivity_expires_at": 1_703_000_000i64,
            "absolute_expires_at": 1_707_776_000i64,
        }),
    );
    state.queue_json_response(
        200,
        serde_json::json!({
            "object": "list",
            "data": [],
        }),
    );
    // 2. Explicit refresh_token().
    state.queue_json_response(
        200,
        serde_json::json!({
            "access_token": fresh_access_2,
            "refresh_token": "mh-refresh-rotated-2",
            "inactivity_expires_at": 1_703_100_000i64,
            "absolute_expires_at": 1_707_776_000i64,
        }),
    );

    Mock::given(method("POST"))
        .and(path("/v2/session"))
        .respond_with(SessionResponder {
            server_secret: [0x68; 32],
            state: Some(state.clone()),
            delay: None,
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v2/request"))
        .respond_with(state.request_responder())
        .expect(3)
        .mount(&server)
        .await;

    type ObservedTokens = Vec<(String, Option<String>, bool)>;

    let guest = Arc::new(OpenSecretClient::new(server.uri()).unwrap());
    let persisted: Arc<std::sync::Mutex<ObservedTokens>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let guest_for_cb = Arc::clone(&guest);
    let persisted_for_cb = Arc::clone(&persisted);
    guest
        .set_on_tokens_updated(Arc::new(move |tokens| {
            // Must not deadlock when inspecting client inside the callback.
            let is_mh = guest_for_cb.is_managed_host_session().unwrap();
            let snapshot = guest_for_cb.get_tokens().unwrap().unwrap();
            assert_eq!(snapshot.access_token, tokens.access_token);
            let _session_id = guest_for_cb.get_session_id().unwrap();
            persisted_for_cb.lock().unwrap().push((
                tokens.access_token,
                tokens.refresh_token,
                is_mh,
            ));
        }))
        .unwrap();

    let expired_access = encoded_timing_token(0);
    guest
        .set_managed_host_tokens(
            expired_access.clone(),
            Some("mh-refresh-initial".to_string()),
            Arc::clone(&signer) as Arc<dyn ManagedHostPoPSigner>,
        )
        .unwrap();

    // Proactive refresh during get_models().
    let _ = guest.get_models().await.unwrap();
    // Explicit refresh_token().
    guest.refresh_token().await.unwrap();
    // Clear callback and verify subsequent set_tokens does not fire.
    guest.clear_on_tokens_updated().unwrap();
    guest
        .set_tokens("after-clear".to_string(), Some("after-clear-r".to_string()))
        .unwrap();

    let observed = persisted.lock().unwrap().clone();
    assert_eq!(
        observed,
        vec![
            (expired_access, Some("mh-refresh-initial".to_string()), true),
            (
                fresh_access_1,
                Some("mh-refresh-rotated-1".to_string()),
                true
            ),
            (
                fresh_access_2,
                Some("mh-refresh-rotated-2".to_string()),
                true
            ),
        ]
    );
}

#[tokio::test]
async fn clear_tokens_clears_managed_host_tokens_and_signer_preserving_api_key() {
    let client =
        OpenSecretClient::new_with_api_key("http://127.0.0.1:1", "keep-api-key".to_string())
            .unwrap();
    client
        .set_managed_host_tokens(
            "mh-access".to_string(),
            Some("mh-refresh".to_string()),
            test_signer() as Arc<dyn ManagedHostPoPSigner>,
        )
        .unwrap();
    assert!(client.is_managed_host_session().unwrap());
    assert!(client.managed_host_public_key().unwrap().is_some());

    client.clear_tokens().await.unwrap();

    assert!(client.get_tokens().unwrap().is_none());
    assert!(!client.is_managed_host_session().unwrap());
    assert_eq!(client.managed_host_public_key().unwrap(), None);
    // API key is cleared separately via clear_api_key().
    assert_eq!(
        client.session_manager.get_api_key().unwrap().as_deref(),
        Some("keep-api-key")
    );
}

#[tokio::test]
async fn managed_host_logout_signs_logout_pop_and_clears_local_state() {
    let server = MockServer::start().await;
    let state = TestV2ServerState::new();
    let signer = test_signer();
    let host_pubkey = signer.host_public_key_hex();
    let session_id = Uuid::new_v4();

    state.queue_json_response(
        200,
        serde_json::json!({
            "session_id": session_id,
            "revoked_at": 1_703_500_000i64,
        }),
    );
    Mock::given(method("POST"))
        .and(path("/v2/session"))
        .respond_with(SessionResponder {
            server_secret: [0x69; 32],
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

    let guest = OpenSecretClient::new(server.uri())
        .unwrap()
        .with_client_app(crate::ClientApp::Work);
    guest
        .set_managed_host_tokens(
            "mh-access-logout".to_string(),
            Some("mh-refresh-logout".to_string()),
            Arc::clone(&signer) as Arc<dyn ManagedHostPoPSigner>,
        )
        .unwrap();

    guest.logout().await.unwrap();

    assert!(guest.get_tokens().unwrap().is_none());
    assert!(!guest.is_managed_host_session().unwrap());
    assert_eq!(guest.managed_host_public_key().unwrap(), None);

    let logical = state.captured_requests();
    assert_eq!(logical.len(), 1);
    assert_eq!(logical[0]["method"], "POST");
    assert_eq!(logical[0]["target"], "/auth/managed-host/logout");
    assert_eq!(logical[0]["credential"]["kind"], "resumption");
    assert_eq!(logical[0]["credential"]["value"], "mh-refresh-logout");
    assert_eq!(logical[0]["cache_namespace_root"], serde_json::Value::Null);
    assert!(logical[0]["headers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|h| h["name"] == "x-maple-client-app" && h["value"] == "work"));

    let outer = server.received_requests().await.unwrap();
    let outer_session_id = outer[1]
        .headers
        .get("x-session-id")
        .unwrap()
        .to_str()
        .unwrap();
    let captured_request_id = &state.captured_request_ids()[0];
    let bodies = state.captured_request_bodies();
    let body_json: serde_json::Value = serde_json::from_slice(&bodies[0]).unwrap();
    let captured_signature = body_json["signature"].as_str().unwrap();

    let expected_pop = build_managed_host_logout_pop_message(
        "mh-refresh-logout",
        outer_session_id,
        captured_request_id,
        &host_pubkey,
    )
    .unwrap();
    verify_managed_host_pop_strict(&host_pubkey, &expected_pop, captured_signature).unwrap();
}

#[tokio::test]
async fn managed_host_logout_always_clears_local_state_on_401_500_and_recovery_hint() {
    // Part A: 401 (already revoked) clears local tokens + signer and returns Ok(()).
    {
        let server = MockServer::start().await;
        let state = TestV2ServerState::new();
        state.queue_json_response(401, serde_json::json!({ "error": "InvalidJwt" }));
        Mock::given(method("POST"))
            .and(path("/v2/session"))
            .respond_with(SessionResponder {
                server_secret: [0x6a; 32],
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

        let guest = OpenSecretClient::new(server.uri()).unwrap();
        guest
            .set_managed_host_tokens(
                "mh-access".to_string(),
                Some("mh-refresh".to_string()),
                test_signer() as Arc<dyn ManagedHostPoPSigner>,
            )
            .unwrap();

        guest.logout().await.unwrap();
        assert!(guest.get_tokens().unwrap().is_none());
        assert!(!guest.is_managed_host_session().unwrap());
        assert_eq!(guest.managed_host_public_key().unwrap(), None);
    }

    // Part B: 500 (unexpected server error) clears local tokens + signer and returns the API error.
    {
        let server = MockServer::start().await;
        let state = TestV2ServerState::new();
        state.queue_json_response(500, serde_json::json!({ "error": "InternalServerError" }));
        Mock::given(method("POST"))
            .and(path("/v2/session"))
            .respond_with(SessionResponder {
                server_secret: [0x6b; 32],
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

        let guest = OpenSecretClient::new(server.uri()).unwrap();
        guest
            .set_managed_host_tokens(
                "mh-access".to_string(),
                Some("mh-refresh".to_string()),
                test_signer() as Arc<dyn ManagedHostPoPSigner>,
            )
            .unwrap();

        let err = guest.logout().await.unwrap_err();
        assert_eq!(err.api_status(), Some(500));
        assert!(guest.get_tokens().unwrap().is_none());
        assert!(!guest.is_managed_host_session().unwrap());
        assert_eq!(guest.managed_host_public_key().unwrap(), None);
    }

    // Part C: outer SessionRecoveryHint never auto-replays, retires transport session,
    // and still clears local tokens + signer.
    {
        let server = MockServer::start().await;
        let state = TestV2ServerState::new();
        Mock::given(method("POST"))
            .and(path("/v2/session"))
            .respond_with(SessionResponder {
                server_secret: [0x6c; 32],
                state: Some(state.clone()),
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(
                ResponseTemplate::new(400)
                    .insert_header("x-opensecret-error-contract", "1")
                    .insert_header("x-opensecret-error-code", "session_not_found"),
            )
            .expect(1)
            .mount(&server)
            .await;

        let guest = OpenSecretClient::new(server.uri()).unwrap();
        guest
            .set_managed_host_tokens(
                "mh-access".to_string(),
                Some("mh-refresh".to_string()),
                test_signer() as Arc<dyn ManagedHostPoPSigner>,
            )
            .unwrap();

        assert!(matches!(
            guest.logout().await,
            Err(Error::InvalidResponse(_))
        ));
        assert!(guest.get_session_id().unwrap().is_none());
        assert!(guest.get_tokens().unwrap().is_none());
        assert!(!guest.is_managed_host_session().unwrap());
        assert_eq!(guest.managed_host_public_key().unwrap(), None);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_tokens_updated_fires_after_refresh_lock_is_released() {
    let server = MockServer::start().await;
    let state = TestV2ServerState::new();
    let signer = test_signer();
    let fresh_access_1 = encoded_timing_token(4_102_444_800);
    let fresh_access_2 = encoded_timing_token(4_102_448_400);
    let fresh_access_3 = encoded_timing_token(4_102_452_000);

    // 1. Proactive preflight refresh during get_models().
    state.queue_json_response(
        200,
        serde_json::json!({
            "access_token": fresh_access_1,
            "refresh_token": "mh-refresh-preflight",
            "inactivity_expires_at": 1_703_000_000i64,
            "absolute_expires_at": 1_707_776_000i64,
        }),
    );
    state.queue_json_response(
        200,
        serde_json::json!({
            "object": "list",
            "data": [],
        }),
    );
    // 2. Explicit refresh_token().
    state.queue_json_response(
        200,
        serde_json::json!({
            "access_token": fresh_access_2,
            "refresh_token": "mh-refresh-explicit",
            "inactivity_expires_at": 1_703_100_000i64,
            "absolute_expires_at": 1_707_776_000i64,
        }),
    );
    // 3. Explicit refresh_managed_host_token().
    state.queue_json_response(
        200,
        serde_json::json!({
            "access_token": fresh_access_3,
            "refresh_token": "mh-refresh-direct",
            "inactivity_expires_at": 1_703_200_000i64,
            "absolute_expires_at": 1_707_776_000i64,
        }),
    );

    Mock::given(method("POST"))
        .and(path("/v2/session"))
        .respond_with(SessionResponder {
            server_secret: [0x6d; 32],
            state: Some(state.clone()),
            delay: None,
        })
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v2/request"))
        .respond_with(state.request_responder())
        .expect(4)
        .mount(&server)
        .await;

    let guest = Arc::new(OpenSecretClient::new(server.uri()).unwrap());
    let observed: Arc<std::sync::Mutex<Vec<(String, bool)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let guest_for_cb = Arc::clone(&guest);
    let observed_for_cb = Arc::clone(&observed);
    let runtime_handle = tokio::runtime::Handle::current();
    let clear_on_token = fresh_access_3.clone();

    guest
        .set_on_tokens_updated(Arc::new(move |tokens| {
            // refresh_lock must NOT be held when on_tokens_updated runs.
            let refresh_lock_free = guest_for_cb.refresh_lock.try_lock().is_ok();
            observed_for_cb
                .lock()
                .unwrap()
                .push((tokens.access_token.clone(), refresh_lock_free));

            // On the final refresh, invoke async clear_tokens() (which acquires refresh_lock)
            // synchronously via a helper thread to prove no deadlock occurs.
            if tokens.access_token == clear_on_token {
                let client = Arc::clone(&guest_for_cb);
                let handle = runtime_handle.clone();
                std::thread::spawn(move || {
                    handle.block_on(client.clear_tokens()).unwrap();
                })
                .join()
                .unwrap();
            }
        }))
        .unwrap();

    let expired_access = encoded_timing_token(0);
    guest
        .set_managed_host_tokens(
            expired_access.clone(),
            Some("mh-refresh-0".to_string()),
            Arc::clone(&signer) as Arc<dyn ManagedHostPoPSigner>,
        )
        .unwrap();

    // 1. Preflight refresh.
    let _ = guest.get_models().await.unwrap();
    // 2. Explicit refresh_token().
    guest.refresh_token().await.unwrap();
    // 3. Explicit refresh_managed_host_token() (whose callback clears tokens via refresh_lock).
    let refreshed = guest.refresh_managed_host_token().await.unwrap();
    assert_eq!(refreshed.access_token, fresh_access_3);

    // Callback's clear_tokens() completed without deadlock.
    assert!(guest.get_tokens().unwrap().is_none());
    assert!(!guest.is_managed_host_session().unwrap());

    let entries = observed.lock().unwrap().clone();
    assert_eq!(
        entries,
        vec![
            (expired_access, true),
            (fresh_access_1, true),
            (fresh_access_2, true),
            (fresh_access_3, true),
        ]
    );
}

#[tokio::test]
async fn managed_host_refresh_rejects_superseded_credentials_mid_flight() {
    // Case A: credentials cleared while refresh_managed_host_token() is in flight.
    {
        let server = MockServer::start().await;
        let state = TestV2ServerState::new();
        state.queue_delayed_json_response(
            200,
            serde_json::json!({
                "access_token": "mh-stale-access",
                "refresh_token": "mh-stale-refresh",
                "inactivity_expires_at": 1_703_000_000i64,
                "absolute_expires_at": 1_707_776_000i64,
            }),
            std::time::Duration::from_millis(500),
        );
        Mock::given(method("POST"))
            .and(path("/v2/session"))
            .respond_with(SessionResponder {
                server_secret: [0x6e; 32],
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

        let guest = Arc::new(OpenSecretClient::new(server.uri()).unwrap());
        let observed: Arc<std::sync::Mutex<Vec<String>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed_for_cb = Arc::clone(&observed);
        guest
            .set_managed_host_tokens(
                "mh-access-1".to_string(),
                Some("mh-refresh-1".to_string()),
                test_signer() as Arc<dyn ManagedHostPoPSigner>,
            )
            .unwrap();
        guest
            .set_on_tokens_updated(Arc::new(move |tokens| {
                observed_for_cb.lock().unwrap().push(tokens.access_token);
            }))
            .unwrap();

        let pending = {
            let guest = Arc::clone(&guest);
            tokio::spawn(async move { guest.refresh_managed_host_token().await })
        };

        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if state.captured_requests().len() == 1 {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("managed-host refresh request was not observed");

        guest.session_manager.clear_tokens().unwrap();

        let result = pending.await.unwrap();
        assert!(matches!(
            result,
            Err(Error::Authentication(ref msg))
                if msg == "Managed-host credentials changed during refresh"
        ));
        assert!(guest.get_tokens().unwrap().is_none());
        assert!(!guest.is_managed_host_session().unwrap());
        assert!(observed.lock().unwrap().is_empty());
    }

    // Case B: credentials replaced while refresh_managed_host_token() is in flight.
    {
        let server = MockServer::start().await;
        let state = TestV2ServerState::new();
        state.queue_delayed_json_response(
            200,
            serde_json::json!({
                "access_token": "mh-stale-access",
                "refresh_token": "mh-stale-refresh",
                "inactivity_expires_at": 1_703_000_000i64,
                "absolute_expires_at": 1_707_776_000i64,
            }),
            std::time::Duration::from_millis(500),
        );
        Mock::given(method("POST"))
            .and(path("/v2/session"))
            .respond_with(SessionResponder {
                server_secret: [0x6f; 32],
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

        let guest = Arc::new(OpenSecretClient::new(server.uri()).unwrap());
        let observed: Arc<std::sync::Mutex<Vec<String>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));
        let observed_for_cb = Arc::clone(&observed);
        guest
            .set_managed_host_tokens(
                "mh-access-1".to_string(),
                Some("mh-refresh-1".to_string()),
                test_signer() as Arc<dyn ManagedHostPoPSigner>,
            )
            .unwrap();
        guest
            .set_on_tokens_updated(Arc::new(move |tokens| {
                observed_for_cb.lock().unwrap().push(tokens.access_token);
            }))
            .unwrap();

        let pending = {
            let guest = Arc::clone(&guest);
            tokio::spawn(async move { guest.refresh_managed_host_token().await })
        };

        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if state.captured_requests().len() == 1 {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("managed-host refresh request was not observed");

        guest
            .set_tokens(
                "replacement-access".to_string(),
                Some("replacement-refresh".to_string()),
            )
            .unwrap();

        let result = pending.await.unwrap();
        assert!(matches!(
            result,
            Err(Error::Authentication(ref msg))
                if msg == "Managed-host credentials changed during refresh"
        ));
        let tokens = guest.get_tokens().unwrap().unwrap();
        assert_eq!(tokens.access_token, "replacement-access");
        assert_eq!(tokens.refresh_token.as_deref(), Some("replacement-refresh"));
        assert!(!guest.is_managed_host_session().unwrap());
        assert_eq!(
            *observed.lock().unwrap(),
            vec!["replacement-access".to_string()]
        );
    }
}

#[tokio::test]
async fn complete_password_reset_clears_managed_host_signer() {
    let server = MockServer::start().await;
    let state = TestV2ServerState::new();
    state.queue_json_response(
        200,
        serde_json::json!({
            "message": "Password reset successful.",
            "access_token": "reset-user-access",
            "refresh_token": "reset-user-refresh",
        }),
    );
    Mock::given(method("POST"))
        .and(path("/v2/session"))
        .respond_with(SessionResponder {
            server_secret: [0x70; 32],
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
    client
        .set_managed_host_tokens(
            "mh-access".to_string(),
            Some("mh-refresh".to_string()),
            test_signer() as Arc<dyn ManagedHostPoPSigner>,
        )
        .unwrap();
    assert!(client.is_managed_host_session().unwrap());

    let response = client
        .complete_password_reset(
            "user@example.test".to_string(),
            "ABCD1234".to_string(),
            "client-reset-secret".to_string(),
            "new-password".to_string(),
            Uuid::nil(),
            PasswordResetCompletion::Destructive {
                acknowledge_data_loss: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(response.access_token, "reset-user-access");
    assert!(!client.is_managed_host_session().unwrap());
    assert_eq!(client.managed_host_public_key().unwrap(), None);
    let tokens = client.get_tokens().unwrap().unwrap();
    assert_eq!(tokens.access_token, "reset-user-access");
    assert_eq!(tokens.refresh_token.as_deref(), Some("reset-user-refresh"));
}
