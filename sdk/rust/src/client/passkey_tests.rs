use super::*;
use crate::managed_host::SessionSummary;
use crate::transport_v2::client::{SessionResponder, TestV2ServerState};
use serde_json::{json, Value};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, Request, Respond, ResponseTemplate,
};

const MINUTE: Duration = Duration::from_secs(60);
/// A non-expiring fake access token; refresh tests build expiring ones.
const FAR_FUTURE_TOKEN: &str = "user-access-far-future";

fn passkey_options() -> Value {
    json!({
        "challenge": "AQID",
        "rpId": "localhost",
        "allowCredentials": [{"type": "public-key", "id": "BAUG"}],
        "userVerification": "preferred"
    })
}

fn passkey_challenge_body() -> Value {
    json!({
        "status": "passkey_required",
        "challenge_id": "challenge-1",
        "public_key_options": passkey_options()
    })
}

fn assertion_credential() -> Value {
    json!({
        "id": "BAUG",
        "rawId": "BAUG",
        "type": "public-key",
        "response": {
            "authenticatorData": "AQID",
            "clientDataJSON": "AQID",
            "signature": "AQID"
        }
    })
}

fn attestation_credential() -> Value {
    json!({
        "id": "BAUG",
        "rawId": "BAUG",
        "type": "public-key",
        "response": {
            "attestationObject": "AQID",
            "clientDataJSON": "AQID",
            "transports": ["internal"]
        }
    })
}

fn passkey_metadata() -> Value {
    json!({
        "id": "00000000-0000-4000-8000-0000000000aa",
        "label": "MacBook Touch ID",
        "cose_alg": "es384",
        "created_at": "2026-12-20T12:00:00Z",
        "last_used_at": null,
        "backup_eligible": false,
        "backup_state": false,
        "transports": ["internal"]
    })
}

fn sign_in(client: &OpenSecretClient) {
    client
        .set_tokens(
            FAR_FUTURE_TOKEN.to_string(),
            Some("user-refresh".to_string()),
        )
        .unwrap();
}

/// A timing token whose access expiry sits inside the proactive-refresh skew.
fn expiring_access_token() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"ES256K","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(format!(r#"{{"exp":{}}}"#, now + 5));
    format!("{header}.{payload}.sig")
}

fn session_with_remaining(client: &OpenSecretClient, remaining: Duration) {
    let slot = &client.transport_session;
    let current = slot
        .read()
        .unwrap()
        .clone()
        .expect("transport session was established");
    *slot.write().unwrap() = Some(Arc::new(current.clone_with_expiry_for_test(remaining)));
}

fn clear_transport_session(client: &OpenSecretClient) {
    *client.transport_session.write().unwrap() = None;
}

async fn handshakes(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path() == "/v3/session")
        .count()
}

fn finish_targets(requests: &[Value]) -> Vec<&str> {
    requests
        .iter()
        .filter_map(|request| {
            let target = request["target"].as_str()?;
            is_passkey_finish_target(target).then_some(target)
        })
        .collect()
}

fn request_body(state: &TestV2ServerState, index: usize) -> Value {
    serde_json::from_slice(&state.captured_request_bodies()[index]).unwrap()
}

async fn mount_passkey_server(expected_handshakes: u64) -> (MockServer, TestV2ServerState) {
    let server = MockServer::start().await;
    let state = TestV2ServerState::new();
    Mock::given(method("POST"))
        .and(path("/v3/session"))
        .respond_with(SessionResponder {
            state: Some(state.clone()),
            delay: None,
        })
        .expect(expected_handshakes)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v2/request"))
        .respond_with(state.request_responder())
        .mount(&server)
        .await;
    (server, state)
}

/// The outer 400 the transport classifies as a session-recovery hint.
fn recovery_response(code: &str) -> ResponseTemplate {
    ResponseTemplate::new(400)
        .insert_header("x-opensecret-error-contract", "1")
        .insert_header("x-opensecret-error-code", code)
}

/// A server that answers `/v2/request` with the queued logical responses, but
/// fails the given zero-based call with an outer recovery hint, as an enclave
/// reset would. The failed call still consumes its queued logical response.
async fn mount_recovery_hint_server(
    expected_handshakes: u64,
    fail_at: usize,
) -> (MockServer, TestV2ServerState) {
    let server = MockServer::start().await;
    let state = TestV2ServerState::new();
    Mock::given(method("POST"))
        .and(path("/v3/session"))
        .respond_with(SessionResponder {
            state: Some(state.clone()),
            delay: None,
        })
        .expect(expected_handshakes)
        .mount(&server)
        .await;
    let responder = state.request_responder();
    let calls = AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/v2/request"))
        .respond_with(move |request: &Request| {
            let response = responder.respond(request);
            if calls.fetch_add(1, Ordering::SeqCst) == fail_at {
                recovery_response("session_not_found")
            } else {
                response
            }
        })
        .mount(&server)
        .await;
    (server, state)
}

#[test]
fn passkey_finish_targets_never_recover_a_replacement_session() {
    for target in [
        "/login/v2/passkey/finish",
        "/protected/passkeys/register/finish",
        "/protected/passkeys/step-up/finish",
    ] {
        assert!(!permits_session_recovery(target));
        assert!(!permits_session_recovery(&format!("{target}?retry=1")));
    }
    assert!(permits_session_recovery("/login/v2"));
    assert!(permits_session_recovery(
        "/protected/passkeys/register/start"
    ));
    assert!(permits_session_recovery(
        "/protected/passkeys/step-up/start"
    ));
    assert!(permits_session_recovery("/protected/change_password"));
}

#[test]
fn passkey_wire_types_round_trip_the_server_contract() {
    let authenticated: LoginV2Response = serde_json::from_value(json!({
        "status": "authenticated",
        "id": "00000000-0000-4000-8000-000000000001",
        "email": "user@example.test",
        "access_token": "access",
        "refresh_token": "refresh"
    }))
    .unwrap();
    match &authenticated {
        LoginV2Response::Authenticated(login) => assert_eq!(login.access_token, "access"),
        other => panic!("unexpected login v2 branch: {other:?}"),
    }

    let passkey_required: LoginV2Response =
        serde_json::from_value(passkey_challenge_body()).unwrap();
    match &passkey_required {
        LoginV2Response::PasskeyRequired {
            challenge_id,
            public_key_options,
        } => {
            assert_eq!(challenge_id, "challenge-1");
            assert_eq!(public_key_options["rpId"], "localhost");
        }
        other => panic!("unexpected login v2 branch: {other:?}"),
    }
    assert_eq!(
        serde_json::to_value(&passkey_required).unwrap()["status"],
        "passkey_required"
    );

    let step_up: PasskeyStepUpResult = serde_json::from_value(json!({
        "step_up_token": "grant",
        "action": "recovery_rotate",
        "passkey_id": "00000000-0000-4000-8000-0000000000aa",
        "expires_in_seconds": 120
    }))
    .unwrap();
    assert_eq!(step_up.action, PasskeyStepUpAction::RecoveryRotate);
    for action in [
        PasskeyStepUpAction::RegisterPasskey,
        PasskeyStepUpAction::DeletePasskey,
        PasskeyStepUpAction::ChangePassword,
        PasskeyStepUpAction::RecoveryEnroll,
        PasskeyStepUpAction::RecoveryRotate,
        PasskeyStepUpAction::RecoveryDisable,
    ] {
        let wire = serde_json::to_value(action).unwrap();
        assert_eq!(
            serde_json::from_value::<PasskeyStepUpAction>(wire.clone()).unwrap(),
            action
        );
        assert!(wire.as_str().unwrap().contains('_'))
    }

    let metadata: PasskeyMetadata = serde_json::from_value(passkey_metadata()).unwrap();
    assert_eq!(metadata.label, "MacBook Touch ID");
    assert_eq!(metadata.transports, vec!["internal".to_string()]);

    // The grant never reaches Debug output.
    let redacted = format!(
        "{:?}",
        PasskeyStepUpResult {
            step_up_token: "grant".to_string(),
            action: PasskeyStepUpAction::ChangePassword,
            passkey_id: Uuid::nil(),
            expires_in_seconds: 120,
        }
    );
    assert!(!redacted.contains("grant"));

    // The three passkey revocation reasons, and unknown future ones, pass
    // through the session summary's open string field.
    for reason in [
        "passkey_enrolled",
        "passkey_removed",
        "passkey_recovered",
        "some_future_reason",
    ] {
        let summary: SessionSummary = serde_json::from_value(json!({
            "session_id": "00000000-0000-4000-8000-000000000002",
            "category": "user",
            "is_current": true,
            "approved_at": 0,
            "last_refreshed_at": 0,
            "inactivity_expires_at": 0,
            "revocation_reason": reason
        }))
        .unwrap();
        assert_eq!(summary.revocation_reason.as_deref(), Some(reason));
    }
}

#[test]
fn password_reset_wire_types_cover_passkey_accounts() {
    let options: PasswordResetOptions = serde_json::from_value(json!({
        "recovery_enrolled": true,
        "destructive_reset_available": true
    }))
    .unwrap();
    assert!(!options.passkeys_enrolled);

    let options: PasswordResetOptions = serde_json::from_value(json!({
        "recovery_enrolled": true,
        "passkeys_enrolled": true,
        "destructive_reset_available": false
    }))
    .unwrap();
    assert!(options.passkeys_enrolled);

    let recover = PasswordResetCompletion::RecoverPasskeys {
        recovery_code: "MPLRC1-SECRET".to_string(),
    };
    assert_eq!(
        serde_json::to_value(&recover).unwrap(),
        json!({"recover_passkeys": {"recovery_code": "MPLRC1-SECRET"}})
    );
    assert!(!format!("{recover:?}").contains("MPLRC1-SECRET"));

    let tokenless: CompletePasswordResetResponse = serde_json::from_value(json!({
        "message": "Password reset.",
        "passkey_login_required": true
    }))
    .unwrap();
    assert_eq!(tokenless.access_token, None);
    assert_eq!(tokenless.refresh_token, None);
    assert_eq!(tokenless.passkey_login_required, Some(true));

    let signed_in: CompletePasswordResetResponse = serde_json::from_value(json!({
        "message": "Password reset.",
        "access_token": "access",
        "refresh_token": "refresh"
    }))
    .unwrap();
    assert_eq!(signed_in.passkey_login_required, None);
    assert_eq!(
        serde_json::to_value(&signed_in).unwrap(),
        json!({
            "message": "Password reset.",
            "access_token": "access",
            "refresh_token": "refresh",
            "passkey_login_required": null
        })
    );
}

#[tokio::test]
async fn login_v2_signs_in_password_accounts_and_challenges_passkey_accounts() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();

    state.queue_json_response(
        200,
        json!({
            "status": "authenticated",
            "id": "00000000-0000-4000-8000-000000000001",
            "email": "user@example.test",
            "access_token": "v2-access",
            "refresh_token": "v2-refresh"
        }),
    );
    let authenticated = client
        .login_v2(
            "user@example.test".to_string(),
            "password".to_string(),
            Uuid::nil(),
        )
        .await
        .unwrap();
    assert!(matches!(authenticated, LoginV2Response::Authenticated(_)));
    assert_eq!(
        client.get_access_token().unwrap().as_deref(),
        Some("v2-access")
    );

    state.queue_json_response(200, passkey_challenge_body());
    let required = client
        .login_v2(
            "user@example.test".to_string(),
            "password".to_string(),
            Uuid::nil(),
        )
        .await
        .unwrap();
    let LoginV2Response::PasskeyRequired { challenge_id, .. } = &required else {
        panic!("expected a passkey challenge, got {required:?}");
    };
    assert_eq!(challenge_id, "challenge-1");

    let requests = state.captured_requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(request["target"], "/login/v2");
        assert!(request.get("credential").is_none_or(Value::is_null));
    }
    assert_eq!(
        request_body(&state, 1),
        json!({"email": "user@example.test", "password": "password", "client_id": Uuid::nil()})
    );
}

#[tokio::test]
async fn legacy_login_maps_the_structured_passkey_refusal_and_keeps_other_errors() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();

    state.queue_json_response_with_headers(
        403,
        json!({
            "status": 403,
            "error": "passkey_2fa_required",
            "message": "Passkey two-factor authentication is required for this account."
        }),
        &[("x-opensecret-error-code", "passkey_2fa_required")],
    );
    let error = client
        .login(
            "user@example.test".to_string(),
            "password".to_string(),
            Uuid::nil(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Passkey2faRequired));

    state.queue_json_response(403, json!({"status": 403, "error": "forbidden"}));
    let error = client
        .login(
            "user@example.test".to_string(),
            "password".to_string(),
            Uuid::nil(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.api_status(), Some(403));
    assert!(!matches!(error, Error::Passkey2faRequired));

    state.queue_json_response(401, json!({"status": 401, "error": "invalid_credentials"}));
    let error = client
        .login(
            "user@example.test".to_string(),
            "wrong".to_string(),
            Uuid::nil(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.api_status(), Some(401));
    assert!(!matches!(error, Error::Passkey2faRequired));
}

#[tokio::test]
async fn legacy_login_with_id_maps_the_structured_passkey_refusal() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();

    state.queue_json_response_with_headers(
        403,
        json!({
            "status": 403,
            "error": "passkey_2fa_required",
            "message": "Passkey two-factor authentication is required for this account."
        }),
        &[("x-opensecret-error-code", "passkey_2fa_required")],
    );
    let error = client
        .login_with_id(Uuid::nil(), "password".to_string(), Uuid::nil())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Passkey2faRequired));

    state.queue_json_response(403, json!({"status": 403, "error": "forbidden"}));
    let error = client
        .login_with_id(Uuid::nil(), "password".to_string(), Uuid::nil())
        .await
        .unwrap_err();
    assert_eq!(error.api_status(), Some(403));
    assert!(!matches!(error, Error::Passkey2faRequired));
}

#[tokio::test]
async fn finish_passkey_login_completes_the_ceremony_on_its_own_session() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();

    state.queue_json_response(200, passkey_challenge_body());
    let required = client
        .login_v2(
            "user@example.test".to_string(),
            "password".to_string(),
            Uuid::nil(),
        )
        .await
        .unwrap();
    let LoginV2Response::PasskeyRequired { challenge_id, .. } = required else {
        panic!("expected a passkey challenge");
    };

    state.queue_json_response(
        200,
        json!({
            "id": "00000000-0000-4000-8000-000000000001",
            "email": "user@example.test",
            "access_token": "passkey-access",
            "refresh_token": "passkey-refresh"
        }),
    );
    let login = client
        .finish_passkey_login(challenge_id, assertion_credential())
        .await
        .unwrap();
    assert_eq!(login.access_token, "passkey-access");
    assert_eq!(
        client.get_access_token().unwrap().as_deref(),
        Some("passkey-access")
    );

    let requests = state.captured_requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1]["target"], "/login/v2/passkey/finish");
    assert!(requests[1].get("credential").is_none_or(Value::is_null));
    assert_eq!(
        request_body(&state, 1),
        json!({"challenge_id": "challenge-1", "credential": assertion_credential()})
    );
}

#[tokio::test]
async fn passkey_step_up_and_crud_round_trip_the_wire_contract() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);

    state.queue_json_response(200, passkey_challenge_body());
    let start = client
        .start_passkey_step_up(
            PasskeyStepUpAction::DeletePasskey,
            "current-password".to_string(),
        )
        .await
        .unwrap();
    assert_eq!(start.challenge_id, "challenge-1");
    assert_eq!(start.public_key_options["rpId"], "localhost");

    state.queue_json_response(
        200,
        json!({
            "step_up_token": "grant-1",
            "action": "delete_passkey",
            "passkey_id": "00000000-0000-4000-8000-0000000000aa",
            "expires_in_seconds": 120
        }),
    );
    let grant = client
        .finish_passkey_step_up(start.challenge_id, assertion_credential())
        .await
        .unwrap();
    assert_eq!(grant.action, PasskeyStepUpAction::DeletePasskey);

    state.queue_json_response(200, json!({"passkeys": [passkey_metadata()]}));
    let listed = client.list_passkeys().await.unwrap();
    assert_eq!(listed.passkeys.len(), 1);
    assert_eq!(listed.passkeys[0].label, "MacBook Touch ID");

    state.queue_json_response(200, json!({"passkey": passkey_metadata()}));
    let renamed = client
        .rename_passkey(
            Uuid::parse_str("00000000-0000-4000-8000-0000000000aa").unwrap(),
            "YubiKey 5".to_string(),
        )
        .await
        .unwrap();
    assert_eq!(renamed.label, "MacBook Touch ID");

    state.queue_json_response(
        200,
        json!({
            "deleted_id": "00000000-0000-4000-8000-0000000000aa",
            "remaining_passkeys": 1,
            "revoked_sessions": 2
        }),
    );
    let deleted = client
        .delete_passkey(
            Uuid::parse_str("00000000-0000-4000-8000-0000000000aa").unwrap(),
            grant.step_up_token.clone(),
        )
        .await
        .unwrap();
    assert_eq!(deleted.remaining_passkeys, 1);

    assert_eq!(
        state
            .captured_requests()
            .iter()
            .map(|request| (
                request["method"].as_str().unwrap(),
                request["target"].as_str().unwrap()
            ))
            .collect::<Vec<_>>(),
        vec![
            ("POST", "/protected/passkeys/step-up/start"),
            ("POST", "/protected/passkeys/step-up/finish"),
            ("GET", "/protected/passkeys"),
            (
                "PATCH",
                "/protected/passkeys/00000000-0000-4000-8000-0000000000aa"
            ),
            (
                "DELETE",
                "/protected/passkeys/00000000-0000-4000-8000-0000000000aa"
            ),
        ]
    );
    assert_eq!(
        request_body(&state, 0),
        json!({"action": "delete_passkey", "current_password": "current-password"})
    );
    assert_eq!(request_body(&state, 4), json!({"step_up_token": "grant-1"}));
}

#[tokio::test]
async fn passkey_registration_covers_the_password_and_step_up_forms() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);

    state.queue_json_response(200, passkey_challenge_body());
    let start = client
        .start_passkey_registration(
            PasskeyRegistrationAuthorization::CurrentPassword("current-password".to_string()),
            "MacBook Touch ID".to_string(),
        )
        .await
        .unwrap();
    assert_eq!(
        request_body(&state, 0),
        json!({"current_password": "current-password", "label": "MacBook Touch ID"})
    );

    state.queue_json_response(
        200,
        json!({
            "passkey": passkey_metadata(),
            "user_verified": true,
            "access_token": "first-passkey-access",
            "refresh_token": "first-passkey-refresh"
        }),
    );
    let enrolled = client
        .finish_passkey_registration(start.challenge_id, attestation_credential())
        .await
        .unwrap();
    assert!(enrolled.user_verified);
    assert_eq!(
        client.get_access_token().unwrap().as_deref(),
        Some("first-passkey-access")
    );

    state.queue_json_response(200, passkey_challenge_body());
    client
        .start_passkey_registration(
            PasskeyRegistrationAuthorization::StepUpToken("grant-1".to_string()),
            "iPhone".to_string(),
        )
        .await
        .unwrap();
    assert_eq!(
        request_body(&state, 2),
        json!({"step_up_token": "grant-1", "label": "iPhone"})
    );

    // An additional enrollment keeps the current session.
    state.queue_json_response(
        200,
        json!({
            "passkey": passkey_metadata(),
            "user_verified": true
        }),
    );
    let additional = client
        .finish_passkey_registration("challenge-1".to_string(), attestation_credential())
        .await
        .unwrap();
    assert_eq!(additional.access_token, None);
    assert_eq!(
        client.get_access_token().unwrap().as_deref(),
        Some("first-passkey-access")
    );
}

#[tokio::test]
async fn deleting_the_last_passkey_installs_the_fresh_password_only_session() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);

    state.queue_json_response(
        200,
        json!({
            "deleted_id": "00000000-0000-4000-8000-0000000000aa",
            "remaining_passkeys": 0,
            "revoked_sessions": 3,
            "access_token": "password-only-access",
            "refresh_token": "password-only-refresh"
        }),
    );
    let deleted = client
        .delete_passkey(
            Uuid::parse_str("00000000-0000-4000-8000-0000000000aa").unwrap(),
            "grant-1".to_string(),
        )
        .await
        .unwrap();
    assert_eq!(deleted.remaining_passkeys, 0);
    assert_eq!(
        client.get_access_token().unwrap().as_deref(),
        Some("password-only-access")
    );
}

#[tokio::test]
async fn step_up_tokens_authorize_password_and_recovery_changes_without_passwords() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);

    state.queue_json_response(200, json!({"message": "ok"}));
    client
        .change_password_with_step_up("grant-1".to_string(), "new-password".to_string())
        .await
        .unwrap();

    state.queue_json_response(200, json!({"recovery_code": "MPLRC1-SECRET"}));
    client
        .enroll_recovery_code_with_step_up("grant-2".to_string())
        .await
        .unwrap();

    state.queue_json_response(200, json!({"recovery_code": "MPLRC2-SECRET"}));
    client
        .rotate_recovery_code_with_step_up("grant-3".to_string())
        .await
        .unwrap();

    state.queue_json_response(200, json!({"message": "ok"}));
    client
        .disable_recovery_code_with_step_up("grant-4".to_string())
        .await
        .unwrap();

    // The password form keeps its legacy body.
    state.queue_json_response(200, json!({"recovery_code": "MPLRC3-SECRET"}));
    client
        .rotate_recovery_code("current-password".to_string())
        .await
        .unwrap();

    assert_eq!(
        request_body(&state, 0),
        json!({"step_up_token": "grant-1", "new_password": "new-password"})
    );
    for (index, token) in [(1, "grant-2"), (2, "grant-3"), (3, "grant-4")] {
        assert_eq!(request_body(&state, index), json!({"step_up_token": token}));
    }
    assert_eq!(
        request_body(&state, 4),
        json!({"current_password": "current-password"})
    );
}

#[tokio::test]
async fn tokenless_passkey_reset_clears_the_local_sign_in() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);

    state.queue_json_response(
        200,
        json!({
            "message": "Password reset complete. Sign in with your new password.",
            "passkey_login_required": true
        }),
    );
    let response = client
        .complete_password_reset(
            "user@example.test".to_string(),
            "ABCD1234".to_string(),
            "reset-secret".to_string(),
            "new-password".to_string(),
            Uuid::nil(),
            PasswordResetCompletion::RecoverPasskeys {
                recovery_code: "MPLRC1-SECRET".to_string(),
            },
        )
        .await
        .unwrap();
    assert_eq!(response.passkey_login_required, Some(true));
    assert!(client.get_tokens().unwrap().is_none());

    assert_eq!(
        request_body(&state, 0)["mode"],
        json!({"recover_passkeys": {"recovery_code": "MPLRC1-SECRET"}})
    );
}

#[tokio::test]
async fn step_one_calls_refresh_a_session_with_under_six_minutes_left() {
    for (remaining, expected_handshakes) in [(5 * MINUTE, 2usize), (7 * MINUTE, 1usize)] {
        let (server, state) = mount_passkey_server(expected_handshakes as u64).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in(&client);

        state.queue_json_response(200, json!({"passkeys": []}));
        client.list_passkeys().await.unwrap();
        session_with_remaining(&client, remaining);

        state.queue_json_response(200, passkey_challenge_body());
        client
            .login_v2(
                "user@example.test".to_string(),
                "password".to_string(),
                Uuid::nil(),
            )
            .await
            .unwrap();

        assert_eq!(handshakes(&server).await, expected_handshakes);
    }
}

#[tokio::test]
async fn non_step_one_calls_keep_using_a_session_close_to_expiry() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);

    state.queue_json_response(200, json!({"passkeys": []}));
    client.list_passkeys().await.unwrap();
    session_with_remaining(&client, MINUTE);

    state.queue_json_response(200, json!({"passkeys": []}));
    client.list_passkeys().await.unwrap();

    assert_eq!(handshakes(&server).await, 1);
}

#[tokio::test]
async fn a_password_registration_start_refreshes_a_session_with_under_six_minutes_left() {
    for (remaining, expected_handshakes) in [(5 * MINUTE, 2usize), (7 * MINUTE, 1usize)] {
        let (server, state) = mount_passkey_server(expected_handshakes as u64).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in(&client);

        state.queue_json_response(200, json!({"passkeys": []}));
        client.list_passkeys().await.unwrap();
        session_with_remaining(&client, remaining);

        state.queue_json_response(200, passkey_challenge_body());
        client
            .start_passkey_registration(
                PasskeyRegistrationAuthorization::CurrentPassword("current-password".to_string()),
                "MacBook Touch ID".to_string(),
            )
            .await
            .unwrap();

        assert_eq!(handshakes(&server).await, expected_handshakes);
    }
}

#[tokio::test]
async fn step_up_register_passkey_budgets_fourteen_minutes_up_front() {
    for (remaining, expected_handshakes) in [(10 * MINUTE, 2usize), (15 * MINUTE, 1usize)] {
        let (server, state) = mount_passkey_server(expected_handshakes as u64).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in(&client);

        state.queue_json_response(200, json!({"passkeys": []}));
        client.list_passkeys().await.unwrap();
        session_with_remaining(&client, remaining);

        state.queue_json_response(200, passkey_challenge_body());
        client
            .start_passkey_step_up(
                PasskeyStepUpAction::RegisterPasskey,
                "current-password".to_string(),
            )
            .await
            .unwrap();

        assert_eq!(handshakes(&server).await, expected_handshakes);
    }
}

#[tokio::test]
async fn non_register_step_up_uses_the_six_minute_floor() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);

    state.queue_json_response(200, json!({"passkeys": []}));
    client.list_passkeys().await.unwrap();
    session_with_remaining(&client, 10 * MINUTE);

    state.queue_json_response(200, passkey_challenge_body());
    client
        .start_passkey_step_up(
            PasskeyStepUpAction::ChangePassword,
            "current-password".to_string(),
        )
        .await
        .unwrap();

    assert_eq!(handshakes(&server).await, 1);
}

#[tokio::test]
async fn registration_start_with_a_step_up_token_never_rotates_the_bound_session() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);

    state.queue_json_response(200, passkey_challenge_body());
    client
        .start_passkey_step_up(
            PasskeyStepUpAction::RegisterPasskey,
            "current-password".to_string(),
        )
        .await
        .unwrap();
    session_with_remaining(&client, MINUTE);

    state.queue_json_response(200, passkey_challenge_body());
    client
        .start_passkey_registration(
            PasskeyRegistrationAuthorization::StepUpToken("grant-1".to_string()),
            "iPhone".to_string(),
        )
        .await
        .unwrap();

    assert_eq!(handshakes(&server).await, 1);
}

#[tokio::test]
async fn finish_without_a_session_refuses_instead_of_handshaking() {
    let (server, state) = mount_passkey_server(0).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);

    let error = client
        .finish_passkey_login("challenge-1".to_string(), assertion_credential())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::PasskeyRestartRequired));
    assert_eq!(handshakes(&server).await, 0);
    assert!(state.captured_requests().is_empty());
}

#[tokio::test]
async fn finish_after_the_session_was_replaced_refuses_without_sending() {
    let (server, state) = mount_passkey_server(2).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();

    state.queue_json_response(200, passkey_challenge_body());
    client
        .login_v2(
            "user@example.test".to_string(),
            "password".to_string(),
            Uuid::nil(),
        )
        .await
        .unwrap();

    // Some other request replaces the transport session mid-prompt.
    clear_transport_session(&client);
    sign_in(&client);
    state.queue_json_response(200, json!({"passkeys": []}));
    client.list_passkeys().await.unwrap();

    let error = client
        .finish_passkey_login("challenge-1".to_string(), assertion_credential())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::PasskeyRestartRequired));
    assert!(finish_targets(&state.captured_requests()).is_empty());
}

#[tokio::test]
async fn finish_after_a_recovery_hint_reports_a_restart_and_forgets_the_ceremony() {
    let (server, state) = mount_recovery_hint_server(1, 1).await;
    // Call 0 starts the ceremony; call 1 is the finish, which the reset
    // enclave refuses with a recovery hint.
    state.queue_json_response(200, passkey_challenge_body());
    state.queue_json_response(200, json!({"unused": true}));
    let client = OpenSecretClient::new(server.uri()).unwrap();

    let required = client
        .login_v2(
            "user@example.test".to_string(),
            "password".to_string(),
            Uuid::nil(),
        )
        .await
        .unwrap();
    let LoginV2Response::PasskeyRequired { challenge_id, .. } = required else {
        panic!("expected a passkey challenge");
    };

    let error = client
        .finish_passkey_login(challenge_id.clone(), assertion_credential())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::PasskeyRestartRequired));

    // The ceremony is settled: a retry cannot send on any replacement session.
    let error = client
        .finish_passkey_login(challenge_id, assertion_credential())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::PasskeyRestartRequired));
    assert_eq!(finish_targets(&state.captured_requests()).len(), 1);
}

#[tokio::test]
async fn a_successful_finish_settles_the_ceremony_but_a_401_keeps_it() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();

    state.queue_json_response(200, passkey_challenge_body());
    client
        .login_v2(
            "user@example.test".to_string(),
            "password".to_string(),
            Uuid::nil(),
        )
        .await
        .unwrap();

    // A 401 questions the session, not the challenge; the ceremony stays.
    state.queue_json_response(401, json!({"status": 401, "error": "unauthorized"}));
    let error = client
        .finish_passkey_login("challenge-1".to_string(), assertion_credential())
        .await
        .unwrap_err();
    assert_eq!(error.api_status(), Some(401));

    state.queue_json_response(
        200,
        json!({
            "id": "00000000-0000-4000-8000-000000000001",
            "email": "user@example.test",
            "access_token": "passkey-access",
            "refresh_token": "passkey-refresh"
        }),
    );
    client
        .finish_passkey_login("challenge-1".to_string(), assertion_credential())
        .await
        .unwrap();

    // Settled: the challenge cannot be finished twice.
    let error = client
        .finish_passkey_login("challenge-1".to_string(), assertion_credential())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::PasskeyRestartRequired));
    assert_eq!(finish_targets(&state.captured_requests()).len(), 2);
}

#[tokio::test]
async fn a_finish_retried_after_the_transport_was_replaced_requires_a_restart() {
    let (server, state) = mount_passkey_server(2).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();

    state.queue_json_response(200, passkey_challenge_body());
    client
        .login_v2(
            "user@example.test".to_string(),
            "password".to_string(),
            Uuid::nil(),
        )
        .await
        .unwrap();

    // A 401 questions the session; the ceremony survives it.
    state.queue_json_response(401, json!({"status": 401, "error": "unauthorized"}));
    assert_eq!(
        client
            .finish_passkey_login("challenge-1".to_string(), assertion_credential())
            .await
            .unwrap_err()
            .api_status(),
        Some(401)
    );

    // The transport is then repaired onto a replacement session.
    clear_transport_session(&client);
    sign_in(&client);
    state.queue_json_response(200, json!({"passkeys": []}));
    client.list_passkeys().await.unwrap();
    assert_eq!(handshakes(&server).await, 2);

    state.queue_json_response(
        200,
        json!({
            "id": "00000000-0000-4000-8000-000000000001",
            "email": "user@example.test",
            "access_token": "passkey-access",
            "refresh_token": "passkey-refresh"
        }),
    );
    let error = client
        .finish_passkey_login("challenge-1".to_string(), assertion_credential())
        .await
        .unwrap_err();
    // The retry never sends: the challenge died with its transport session.
    assert!(matches!(error, Error::PasskeyRestartRequired));
    assert_eq!(finish_targets(&state.captured_requests()).len(), 1);
}

#[tokio::test]
async fn an_expiring_token_refresh_that_stays_on_the_bound_session_lets_finish_proceed() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    client
        .set_tokens(expiring_access_token(), Some("user-refresh".to_string()))
        .unwrap();

    // The start's own preflight refresh happens on the transport session the
    // ceremony is then bound to.
    state.queue_json_response(
        200,
        json!({
            "access_token": "refreshed-access",
            "refresh_token": "refreshed-refresh"
        }),
    );
    state.queue_json_response(200, passkey_challenge_body());
    client
        .start_passkey_registration(
            PasskeyRegistrationAuthorization::CurrentPassword("current-password".to_string()),
            "MacBook Touch ID".to_string(),
        )
        .await
        .unwrap();

    state.queue_json_response(
        200,
        json!({
            "passkey": passkey_metadata(),
            "user_verified": true,
            "access_token": "first-passkey-access",
            "refresh_token": "first-passkey-refresh"
        }),
    );
    let enrolled = client
        .finish_passkey_registration("challenge-1".to_string(), attestation_credential())
        .await
        .unwrap();
    assert_eq!(enrolled.passkey.label, "MacBook Touch ID");
    assert_eq!(handshakes(&server).await, 1);
    assert_eq!(finish_targets(&state.captured_requests()).len(), 1);
}

#[tokio::test]
async fn a_refresh_that_replaces_the_bound_session_makes_the_finish_restart() {
    let (server, state) = mount_recovery_hint_server(2, 1).await;
    // Call 0 starts the ceremony; call 1 is the pre-finish token refresh,
    // which the reset enclave refuses so it recovers onto a new session; call
    // 2 is that refresh retried there. The finish never sends.
    state.queue_json_response(200, passkey_challenge_body());
    state.queue_json_response(200, json!({"unused": true}));
    state.queue_json_response(
        200,
        json!({
            "access_token": "refreshed-access",
            "refresh_token": "refreshed-refresh"
        }),
    );
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);

    client
        .start_passkey_registration(
            PasskeyRegistrationAuthorization::CurrentPassword("current-password".to_string()),
            "MacBook Touch ID".to_string(),
        )
        .await
        .unwrap();

    // The access token starts expiring mid-ceremony, so the finish's preflight
    // refresh repairs the transport first.
    client
        .set_tokens(expiring_access_token(), Some("user-refresh".to_string()))
        .unwrap();
    let error = client
        .finish_passkey_registration("challenge-1".to_string(), attestation_credential())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::PasskeyRestartRequired));
    assert_eq!(handshakes(&server).await, 2);
    assert!(finish_targets(&state.captured_requests()).is_empty());
}
