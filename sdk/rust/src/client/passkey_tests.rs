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
const ALICE: Uuid = Uuid::from_u128(1);
const BOB: Uuid = Uuid::from_u128(2);
const ORIGINAL_SESSION: Uuid = Uuid::from_u128(11);
const REPLACEMENT_SESSION: Uuid = Uuid::from_u128(12);

// The transport fixture returns synthetic claims. Each rotation changes the
// token ID while keeping the calling account and durable session explicit.
fn access_for(user: Uuid, session: Uuid, rotation: &str) -> String {
    let claims = json!({"sub": user, "sid": session, "jti": rotation, "exp": 4_102_444_800_u64});
    timing_token(claims)
}

fn timing_token(claims: Value) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"ES256K","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    format!("{header}.{payload}.sig")
}

fn initial_access() -> String {
    access_for(ALICE, ORIGINAL_SESSION, "initial")
}

fn replacement_access() -> String {
    access_for(ALICE, REPLACEMENT_SESSION, "enrolled")
}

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

async fn issue_grant(
    client: &OpenSecretClient,
    state: &TestV2ServerState,
    action: PasskeyStepUpAction,
    token: &str,
) {
    let challenge = start_step_up(client, state, action, token).await;
    client
        .finish_passkey_step_up(challenge, assertion_credential())
        .await
        .unwrap();
}

async fn start_step_up(
    client: &OpenSecretClient,
    state: &TestV2ServerState,
    action: PasskeyStepUpAction,
    token: &str,
) -> String {
    state.queue_json_response(200, passkey_challenge_body());
    let challenge = client
        .start_passkey_step_up(action, "current-password".into())
        .await
        .unwrap();
    state.queue_json_response(
        200,
        json!({
            "step_up_token": token,
            "action": action,
            "passkey_id": Uuid::from_u128(0xaa),
            "expires_in_seconds": 120
        }),
    );
    challenge.challenge_id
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
        .set_tokens(initial_access(), Some("user-refresh".to_string()))
        .unwrap();
}

/// A timing token whose access expiry sits inside the proactive-refresh skew.
fn expiring_access_token() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    timing_token(json!({"sub": ALICE, "sid": ORIGINAL_SESSION, "exp": now + 5}))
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
    let can_recover = |target: &str| permits_session_recovery(target, CredentialSource::Anonymous);
    for target in [
        "/login/v2/passkey/finish",
        "/protected/passkeys/register/finish",
        "/protected/passkeys/step-up/finish",
    ] {
        assert!(!can_recover(target));
        assert!(!can_recover(&format!("{target}?retry=1")));
    }
    assert!(can_recover("/login/v2"));
    assert!(can_recover("/protected/passkeys/register/start"));
    assert!(can_recover("/protected/passkeys/step-up/start"));
    assert!(can_recover("/protected/change_password"));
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
            "passkey_login_required": null,
            "user_id": null
        })
    );
}

async fn start_login(client: &OpenSecretClient, state: &TestV2ServerState) -> String {
    state.queue_json_response(200, passkey_challenge_body());
    let response = client
        .login_v2("user@example.test".into(), "password".into(), Uuid::nil())
        .await
        .unwrap();
    let LoginV2Response::PasskeyRequired { challenge_id, .. } = response else {
        panic!("expected a challenge");
    };
    challenge_id
}

async fn assert_login_retired(client: &OpenSecretClient, challenge: String) {
    let error = client
        .finish_passkey_login(challenge, assertion_credential())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::PasskeyRestartRequired));
}

async fn start_registration(client: &OpenSecretClient, state: &TestV2ServerState) -> String {
    state.queue_json_response(200, passkey_challenge_body());
    client
        .start_passkey_registration(
            PasskeyRegistrationAuthorization::CurrentPassword("current-password".into()),
            "MacBook Touch ID".into(),
        )
        .await
        .unwrap()
        .challenge_id
}

fn signed_in_response(user: &str) -> Value {
    json!({
        "status": "authenticated",
        "id": Uuid::new_v4(),
        "email": format!("{user}@example.test"),
        "access_token": format!("{user}-access"),
        "refresh_token": format!("{user}-refresh")
    })
}

fn record_updates(client: &OpenSecretClient) -> Arc<StdMutex<Vec<TokenPair>>> {
    let updates = Arc::new(StdMutex::new(Vec::new()));
    let history = Arc::clone(&updates);
    client
        .set_on_tokens_updated(Arc::new(move |pair| {
            history.lock().unwrap().push(pair);
        }))
        .unwrap();
    updates
}

fn assert_only_update(client: &OpenSecretClient, updates: &StdMutex<Vec<TokenPair>>, user: &str) {
    let current = client.get_tokens().unwrap().unwrap();
    let history = updates.lock().unwrap();
    assert_eq!(history.len(), 1);
    for pair in [&current, &history[0]] {
        assert_eq!(pair.access_token, format!("{user}-access"));
        assert_eq!(pair.refresh_token, Some(format!("{user}-refresh")));
    }
}

fn assert_replacement(client: &OpenSecretClient, updates: &StdMutex<Vec<TokenPair>>, count: usize) {
    let current = client.get_tokens().unwrap().unwrap();
    let history = updates.lock().unwrap();
    assert_eq!(history.len(), count);
    for pair in [&current, history.last().unwrap()] {
        assert_eq!(pair.access_token, replacement_access());
        assert_eq!(pair.refresh_token.as_deref(), Some("enrolled-refresh"));
    }
    assert!(!client.is_managed_host_session().unwrap());
}

// Stop polling the caller once the server has decrypted its request. The
// response can arrive, but the SDK cannot process it until the test resumes it.
async fn pause_after_send<F: std::future::Future>(
    state: &TestV2ServerState,
    mut pending: Pin<&mut F>,
    target: &str,
) {
    let index = state.captured_requests().len();
    std::future::poll_fn(|cx| {
        if let Some(request) = state.captured_requests().get(index) {
            assert_eq!(request["target"], target);
            return std::task::Poll::Ready(());
        }
        assert!(
            pending.as_mut().poll(cx).is_pending(),
            "request completed before pause"
        );
        std::task::Poll::Pending
    })
    .await
}

#[tokio::test]
async fn later_login_wins_even_when_the_first_password_response_arrives_last() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    let updates = record_updates(&client);
    state.queue_json_response(200, signed_in_response("alice"));
    let mut first = std::pin::pin!(client.login_v2(
        "alice@example.test".into(),
        "password".into(),
        Uuid::nil()
    ));
    pause_after_send(&state, first.as_mut(), "/login/v2").await;
    state.queue_json_response(200, signed_in_response("bob"));
    client
        .login_v2("bob@example.test".into(), "password".into(), Uuid::nil())
        .await
        .unwrap();
    assert!(matches!(first.await, Err(Error::Authentication(_))));
    assert_eq!(request_body(&state, 0)["email"], "alice@example.test");
    assert_eq!(request_body(&state, 1)["email"], "bob@example.test");
    assert_only_update(&client, &updates, "bob");
    assert!(!client.is_managed_host_session().unwrap());
}

#[tokio::test]
async fn a_later_password_step_retires_the_previous_login_before_tokens_change() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    let challenge = start_login(&client, &state).await;
    state.queue_json_response(401, json!({"error": "invalid_credentials"}));
    assert!(client
        .login_v2("bob@example.test".into(), "password".into(), Uuid::nil())
        .await
        .is_err());
    assert_login_retired(&client, challenge.clone()).await;
    assert!(client.ceremonies().unwrap().get(&challenge).is_none());
    assert!(finish_targets(&state.captured_requests()).is_empty());
    assert!(client.get_tokens().unwrap().is_none());
}

#[tokio::test]
async fn a_superseded_login_waiting_for_a_handshake_never_sends_the_password() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    let gate = client.session_gate.lock().await;
    let mut alice = std::pin::pin!(client.login_v2(
        "alice@example.test".into(),
        "password".into(),
        Uuid::nil()
    ));
    let mut bob =
        std::pin::pin!(client.login_v2("bob@example.test".into(), "password".into(), Uuid::nil()));
    assert!(futures_util::poll!(alice.as_mut()).is_pending());
    assert!(futures_util::poll!(bob.as_mut()).is_pending());
    drop(gate);
    state.queue_json_response(200, signed_in_response("bob"));
    assert!(matches!(alice.await, Err(Error::Authentication(_))));
    bob.await.unwrap();
    assert_eq!(state.captured_requests().len(), 1);
    assert_eq!(request_body(&state, 0)["email"], "bob@example.test");
}

#[tokio::test]
async fn sign_out_retires_a_sent_registration_without_repopulating_storage() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let challenge = start_registration(&client, &state).await;
    let updates = record_updates(&client);
    state.queue_json_response(
        200,
        json!({
            "passkey": passkey_metadata(),
            "user_verified": true,
            "access_token": replacement_access(),
            "refresh_token": "first-passkey-refresh"
        }),
    );
    let mut finish =
        std::pin::pin!(client.finish_passkey_registration(challenge, attestation_credential()));
    pause_after_send(
        &state,
        finish.as_mut(),
        "/protected/passkeys/register/finish",
    )
    .await;
    client.clear_tokens().await.unwrap();
    assert!(matches!(finish.await, Err(Error::Authentication(_))));
    assert!(client.get_tokens().unwrap().is_none());
    assert!(!client.is_managed_host_session().unwrap());
    assert!(updates.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_late_passkey_finish_preserves_a_new_managed_host_and_its_signer() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    let updates = record_updates(&client);
    let challenge = start_login(&client, &state).await;
    state.queue_json_response(200, signed_in_response("alice"));
    let mut finish =
        std::pin::pin!(client.finish_passkey_login(challenge.clone(), assertion_credential()));
    pause_after_send(&state, finish.as_mut(), "/login/v2/passkey/finish").await;
    let signer = Arc::new(crate::managed_host::Ed25519ManagedHostKey::generate().unwrap());
    let public_key = signer.host_public_key_hex();
    client
        .set_managed_host_tokens("host-access".into(), Some("host-refresh".into()), signer)
        .unwrap();
    assert!(matches!(finish.await, Err(Error::Authentication(_))));
    assert_login_retired(&client, challenge).await;
    let requests = state.captured_requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].get("credential").is_none_or(Value::is_null));
    assert_eq!(client.managed_host_public_key().unwrap(), Some(public_key));
    assert_only_update(&client, &updates, "host");
}

#[tokio::test]
async fn sign_out_discards_an_in_flight_login_even_when_already_signed_out() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    let updates = record_updates(&client);
    state.queue_json_response(200, signed_in_response("alice"));
    let mut login = std::pin::pin!(client.login_v2(
        "alice@example.test".into(),
        "password".into(),
        Uuid::nil()
    ));
    pause_after_send(&state, login.as_mut(), "/login/v2").await;
    client.clear_tokens().await.unwrap();
    assert!(login.await.is_err());
    assert!(client.get_tokens().unwrap().is_none());
    assert!(updates.lock().unwrap().is_empty());
}

#[tokio::test]
async fn registration_cannot_send_an_attestation_under_a_different_account() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let challenge = start_registration(&client, &state).await;
    client
        .set_tokens("bob-access".into(), Some("bob-refresh".into()))
        .unwrap();
    let error = client
        .finish_passkey_registration(challenge, attestation_credential())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::PasskeyRestartRequired));
    assert_eq!(state.captured_requests().len(), 1);
}

#[tokio::test]
async fn a_late_registration_start_cannot_bind_a_challenge_to_a_new_account() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    state.queue_json_response(200, passkey_challenge_body());
    let mut start = std::pin::pin!(client.start_passkey_registration(
        PasskeyRegistrationAuthorization::CurrentPassword("current-password".into()),
        "Touch ID".into()
    ));
    pause_after_send(&state, start.as_mut(), "/protected/passkeys/register/start").await;
    client.clear_tokens().await.unwrap();
    assert!(start.await.is_err());
    assert!(client.ceremonies().unwrap().get("challenge-1").is_none());
    assert!(client.get_tokens().unwrap().is_none());
}

#[tokio::test]
async fn replaced_transport_rejects_an_already_sent_login_response() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    let updates = record_updates(&client);
    state.queue_json_response(200, signed_in_response("alice"));
    let mut login = std::pin::pin!(client.login_v2(
        "alice@example.test".into(),
        "password".into(),
        Uuid::nil()
    ));
    pause_after_send(&state, login.as_mut(), "/login/v2").await;
    clear_transport_session(&client);
    assert!(matches!(login.await, Err(Error::PasskeyRestartRequired)));
    assert!(client.get_tokens().unwrap().is_none());
    assert!(updates.lock().unwrap().is_empty());
}

#[tokio::test]
async fn preflight_refresh_cannot_rebind_a_password_change_to_another_user() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    client
        .set_tokens(expiring_access_token(), Some("alice-refresh".into()))
        .unwrap();
    let updates = record_updates(&client);
    state.queue_json_response(
        200,
        json!({"access_token": "fresh-access", "refresh_token": "fresh-refresh"}),
    );
    let mut change = std::pin::pin!(client.change_password("current".into(), "new".into()));
    pause_after_send(&state, change.as_mut(), "/refresh").await;
    client
        .set_tokens("bob-access".into(), Some("bob-refresh".into()))
        .unwrap();
    assert!(matches!(change.await, Err(Error::Authentication(_))));
    let requests = state.captured_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["credential"]["value"], "alice-refresh");
    assert_only_update(&client, &updates, "bob");
}

#[tokio::test]
async fn a_late_refresh_preserves_the_first_registration_and_its_single_notification() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let updates = record_updates(&client);
    let challenge = start_registration(&client, &state).await;
    state.queue_json_response(
        200,
        json!({"access_token": "old-access", "refresh_token": "old-refresh"}),
    );
    let mut refresh = std::pin::pin!(client.refresh_token());
    pause_after_send(&state, refresh.as_mut(), "/refresh").await;
    state.queue_json_response(
        200,
        json!({
            "passkey": passkey_metadata(),
            "user_verified": true,
            "access_token": replacement_access(),
            "refresh_token": "enrolled-refresh"
        }),
    );
    client
        .finish_passkey_registration(challenge, attestation_credential())
        .await
        .unwrap();
    refresh.await.unwrap();
    let requests = state.captured_requests();
    assert_eq!(requests[1]["credential"]["value"], "user-refresh");
    assert_eq!(requests[2]["credential"]["value"], initial_access());
    assert_replacement(&client, &updates, 1);
}

#[tokio::test]
async fn a_late_registration_cannot_replace_a_new_sign_in() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let updates = record_updates(&client);
    let challenge = start_registration(&client, &state).await;
    state.queue_json_response(
        200,
        json!({
            "passkey": passkey_metadata(), "user_verified": true,
            "access_token": replacement_access(), "refresh_token": "alice-refresh"
        }),
    );
    let mut finish =
        std::pin::pin!(client.finish_passkey_registration(challenge, attestation_credential()));
    pause_after_send(
        &state,
        finish.as_mut(),
        "/protected/passkeys/register/finish",
    )
    .await;
    state.queue_json_response(200, signed_in_response("bob"));
    client
        .login_v2("bob@example.test".into(), "password".into(), Uuid::nil())
        .await
        .unwrap();
    assert!(matches!(finish.await, Err(Error::Authentication(_))));
    let requests = state.captured_requests();
    assert_eq!(requests[1]["credential"]["value"], initial_access());
    assert!(requests[2].get("credential").is_none_or(Value::is_null));
    assert_only_update(&client, &updates, "bob");
}

#[tokio::test]
async fn same_session_refresh_keeps_the_password_replacement_and_retires_the_login_challenge() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let updates = record_updates(&client);
    let challenge = start_login(&client, &state).await;
    state.queue_json_response(
        200,
        json!({"access_token": replacement_access(), "refresh_token": "enrolled-refresh"}),
    );
    let mut change = std::pin::pin!(client.change_password("current".into(), "new".into()));
    pause_after_send(&state, change.as_mut(), "/protected/change_password").await;
    state.queue_json_response(
        200,
        json!({"access_token": access_for(ALICE, ORIGINAL_SESSION, "rotated"), "refresh_token": "fresh-refresh"}),
    );
    client.refresh_token().await.unwrap();
    change.await.unwrap();
    assert_login_retired(&client, challenge).await;
    let requests = state.captured_requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1]["credential"]["value"], initial_access());
    assert_eq!(requests[2]["credential"]["value"], "user-refresh");
    assert_replacement(&client, &updates, 2);
}

#[derive(Clone, Copy)]
enum Replacement {
    Password,
    FirstRegistration,
    LastKeyDeletion,
    /// A token-bearing password reset, from a server that reports the reset
    /// account (`true`) or one predating that field (`false`).
    PasswordReset {
        reports_user_id: bool,
    },
}

#[derive(Clone, Copy)]
enum FirstReply {
    Rejection,
    Replacement,
}

async fn race_rejected_refresh(operation: Replacement, first: FirstReply, status: u16) {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let updates = record_updates(&client);
    let mut response = json!({
        "access_token": replacement_access(),
        "refresh_token": "enrolled-refresh",
        "user_id": ALICE,
    });
    let key = Uuid::from_u128(0xaa);
    let target = match operation {
        Replacement::Password => "/protected/change_password".to_owned(),
        Replacement::FirstRegistration => {
            start_registration(&client, &state).await;
            response["passkey"] = passkey_metadata();
            response["user_verified"] = json!(true);
            "/protected/passkeys/register/finish".to_owned()
        }
        Replacement::LastKeyDeletion => {
            issue_grant(&client, &state, PasskeyStepUpAction::DeletePasskey, "grant").await;
            response["deleted_id"] = json!(key);
            response["remaining_passkeys"] = json!(0);
            response["revoked_sessions"] = json!(1);
            format!("/protected/passkeys/{key}")
        }
        Replacement::PasswordReset { reports_user_id } => {
            response["message"] = json!("Password reset successful.");
            if !reports_user_id {
                response.as_object_mut().unwrap().remove("user_id");
            }
            RESET_TARGET.to_owned()
        }
    };
    let before = client.session_manager.get_credential_snapshot().unwrap();
    state.queue_json_response(status, json!({"error": "unauthorized"}));
    let mut refresh = std::pin::pin!(client.refresh_token());
    pause_after_send(&state, refresh.as_mut(), "/refresh").await;
    state.queue_json_response(200, response);
    let mut update = std::pin::pin!(async {
        match operation {
            Replacement::Password => client.change_password("current".into(), "new".into()).await,
            Replacement::FirstRegistration => client
                .finish_passkey_registration("challenge-1".into(), attestation_credential())
                .await
                .map(|_| ()),
            Replacement::LastKeyDeletion => {
                client.delete_passkey(key, "grant".into()).await.map(|_| ())
            }
            Replacement::PasswordReset { .. } => {
                complete_reset(&client, preserve(), None).await.map(|_| ())
            }
        }
    });
    pause_after_send(&state, update.as_mut(), &target).await;
    let requests = state.captured_requests();
    let sent = &requests[requests.len() - 2..];
    assert_eq!(sent[0]["credential"]["value"], "user-refresh");
    if !matches!(operation, Replacement::PasswordReset { .. }) {
        assert_eq!(sent[1]["credential"]["value"], initial_access());
    }

    match first {
        FirstReply::Rejection => {
            assert_eq!(refresh.await.unwrap_err().api_status(), Some(status));
            assert!(client.get_tokens().unwrap().is_none());
            assert!(updates.lock().unwrap().is_empty());
            update.await.unwrap();
        }
        FirstReply::Replacement => {
            update.await.unwrap();
            assert_eq!(refresh.await.unwrap_err().api_status(), Some(status));
        }
    }
    assert_replacement(&client, &updates, 1);
    let after = client.session_manager.get_credential_snapshot().unwrap();
    assert_eq!(after.authority_epoch, before.authority_epoch);
    let commits = match first {
        FirstReply::Rejection => 2,
        FirstReply::Replacement => 1,
    };
    assert_eq!(after.token_generation, before.token_generation + commits);
}

#[tokio::test]
async fn password_replacement_survives_an_earlier_401() {
    race_rejected_refresh(Replacement::Password, FirstReply::Rejection, 401).await;
}

#[tokio::test]
async fn a_late_403_cannot_clear_a_password_replacement() {
    race_rejected_refresh(Replacement::Password, FirstReply::Replacement, 403).await;
}

#[tokio::test]
async fn first_registration_survives_an_earlier_403() {
    race_rejected_refresh(Replacement::FirstRegistration, FirstReply::Rejection, 403).await;
}

#[tokio::test]
async fn a_late_401_cannot_clear_the_first_registration() {
    race_rejected_refresh(Replacement::FirstRegistration, FirstReply::Replacement, 401).await;
}

#[tokio::test]
async fn last_key_deletion_survives_an_earlier_401() {
    race_rejected_refresh(Replacement::LastKeyDeletion, FirstReply::Rejection, 401).await;
}

#[tokio::test]
async fn a_late_403_cannot_clear_the_password_only_session() {
    race_rejected_refresh(Replacement::LastKeyDeletion, FirstReply::Replacement, 403).await;
}

#[tokio::test]
async fn password_reset_survives_an_earlier_refresh_rejection() {
    for (reports_user_id, status) in [(true, 401), (false, 403)] {
        let operation = Replacement::PasswordReset { reports_user_id };
        race_rejected_refresh(operation, FirstReply::Rejection, status).await;
    }
}

#[tokio::test]
async fn a_late_refresh_rejection_cannot_clear_the_password_reset_session() {
    for (reports_user_id, status) in [(true, 403), (false, 401)] {
        let operation = Replacement::PasswordReset { reports_user_id };
        race_rejected_refresh(operation, FirstReply::Replacement, status).await;
    }
}

/// What happens to the local sign-in while a non-final passkey deletion is in
/// flight.
#[derive(Clone, Copy, Debug)]
enum DuringDeletion {
    Nothing,
    /// The same session refreshes and the refresh lands first.
    RefreshFirst,
    /// The same session refreshes but the deletion lands first.
    DeletionFirst,
    /// Another account signs in.
    BobSignsIn,
    /// The same account signs in again with a new session.
    AliceSignsInAgain,
}

const RELOGIN_SESSION: Uuid = Uuid::from_u128(14);

fn rotated_access() -> String {
    access_for(ALICE, ORIGINAL_SESSION, "rotated")
}

/// Deletes a non-final key while `during` happens. `revoked` is the server's
/// `current_session_revoked`, or `None` for a server that predates it.
/// Returns the deletion result, the tokens left stored, and the callback
/// history.
async fn race_non_final_deletion(
    revoked: Option<bool>,
    during: DuringDeletion,
) -> NonFinalDeletion {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let key = Uuid::from_u128(0xaa);
    issue_grant(&client, &state, PasskeyStepUpAction::DeletePasskey, "grant").await;
    let updates = record_updates(&client);
    let mut response = json!({"deleted_id": key, "remaining_passkeys": 1, "revoked_sessions": 1});
    if let Some(revoked) = revoked {
        response["current_session_revoked"] = json!(revoked);
    }
    let refreshes = matches!(
        during,
        DuringDeletion::RefreshFirst | DuringDeletion::DeletionFirst
    );
    let mut refresh = std::pin::pin!(client.refresh_token());
    if refreshes {
        state.queue_json_response(
            200,
            json!({"access_token": rotated_access(), "refresh_token": "rotated-refresh"}),
        );
        pause_after_send(&state, refresh.as_mut(), "/refresh").await;
    }
    state.queue_json_response(200, response);
    let mut deletion = std::pin::pin!(client.delete_passkey(key, "grant".into()));
    pause_after_send(
        &state,
        deletion.as_mut(),
        &format!("/protected/passkeys/{key}"),
    )
    .await;

    let result = match during {
        DuringDeletion::Nothing => deletion.await,
        DuringDeletion::RefreshFirst => {
            refresh.await.unwrap();
            deletion.await
        }
        DuringDeletion::DeletionFirst => {
            let result = deletion.await;
            // Whatever the late refresh reports, the stored tokens decide.
            let _ = refresh.await;
            result
        }
        DuringDeletion::BobSignsIn => {
            client
                .set_tokens(
                    access_for(BOB, Uuid::from_u128(21), "bob"),
                    Some("bob-refresh".into()),
                )
                .unwrap();
            deletion.await
        }
        DuringDeletion::AliceSignsInAgain => {
            client
                .set_tokens(
                    access_for(ALICE, RELOGIN_SESSION, "relogin"),
                    Some("relogin-refresh".into()),
                )
                .unwrap();
            deletion.await
        }
    };
    let updates = updates
        .lock()
        .unwrap()
        .iter()
        .map(|pair| pair.access_token.clone())
        .collect();
    NonFinalDeletion {
        result,
        tokens: client.get_tokens().unwrap(),
        updates,
    }
}

struct NonFinalDeletion {
    result: Result<PasskeyDeleteResult>,
    tokens: Option<TokenPair>,
    /// Access tokens passed to `on_tokens_updated`, in order.
    updates: Vec<String>,
}

#[tokio::test]
async fn removing_this_sessions_key_signs_out_even_across_a_same_session_refresh() {
    // Clearing a revoked session reports nothing to `on_tokens_updated`; only
    // a refresh that landed first did.
    for (during, updates) in [
        (DuringDeletion::Nothing, vec![]),
        (DuringDeletion::RefreshFirst, vec![rotated_access()]),
        (DuringDeletion::DeletionFirst, vec![]),
    ] {
        let race = race_non_final_deletion(Some(true), during).await;
        assert!(race.result.unwrap().current_session_revoked, "{during:?}");
        assert!(
            race.tokens.is_none(),
            "{during:?}: revoked session must be cleared"
        );
        assert_eq!(race.updates, updates, "{during:?}");
    }
}

#[tokio::test]
async fn a_server_without_current_session_revoked_is_treated_as_revoking_this_session() {
    let race = race_non_final_deletion(None, DuringDeletion::Nothing).await;
    assert!(race.result.unwrap().current_session_revoked);
    assert!(race.tokens.is_none());
    assert!(race.updates.is_empty());
}

#[tokio::test]
async fn removing_another_key_keeps_this_session_and_its_refreshed_tokens() {
    for (during, access) in [
        (DuringDeletion::Nothing, initial_access()),
        (DuringDeletion::RefreshFirst, rotated_access()),
        (DuringDeletion::DeletionFirst, rotated_access()),
    ] {
        let race = race_non_final_deletion(Some(false), during).await;
        assert!(!race.result.unwrap().current_session_revoked, "{during:?}");
        assert_eq!(race.tokens.unwrap().access_token, access, "{during:?}");
        let refreshed = !matches!(during, DuringDeletion::Nothing);
        let expected: Vec<String> = refreshed.then(rotated_access).into_iter().collect();
        assert_eq!(race.updates, expected, "{during:?}");
    }
}

#[tokio::test]
async fn a_self_revoking_deletion_leaves_a_newer_sign_in_alone() {
    for (during, access) in [
        (
            DuringDeletion::BobSignsIn,
            access_for(BOB, Uuid::from_u128(21), "bob"),
        ),
        (
            DuringDeletion::AliceSignsInAgain,
            access_for(ALICE, RELOGIN_SESSION, "relogin"),
        ),
    ] {
        let race = race_non_final_deletion(Some(true), during).await;
        assert_eq!(race.tokens.unwrap().access_token, access, "{during:?}");
        assert_eq!(
            race.updates,
            vec![access],
            "{during:?}: only the newer sign-in is reported"
        );
    }
}

#[tokio::test]
async fn same_session_rotation_between_registration_steps_uses_the_rotated_bearer() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let challenge = start_registration(&client, &state).await;
    let rotated = access_for(ALICE, ORIGINAL_SESSION, "rotated");
    state.queue_json_response(
        200,
        json!({"access_token": rotated, "refresh_token": "rotated-refresh"}),
    );
    client.refresh_token().await.unwrap();
    let updates = record_updates(&client);
    state.queue_json_response(
        200,
        json!({
            "passkey": passkey_metadata(),
            "user_verified": true,
            "access_token": replacement_access(),
            "refresh_token": "enrolled-refresh"
        }),
    );
    client
        .finish_passkey_registration(challenge, attestation_credential())
        .await
        .unwrap();
    let requests = state.captured_requests();
    assert_eq!(requests[0]["credential"]["value"], initial_access());
    assert_eq!(requests[2]["credential"]["value"], rotated);
    assert_replacement(&client, &updates, 1);
}

#[tokio::test]
async fn an_auto_clear_for_bob_cannot_admit_alices_replacement() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    client
        .set_tokens(
            access_for(BOB, ORIGINAL_SESSION, "bob"),
            Some("bob-refresh".into()),
        )
        .unwrap();
    let updates = record_updates(&client);
    state.queue_json_response(200, json!({
        "access_token": replacement_access(), "refresh_token": "enrolled-refresh", "user_id": ALICE
    }));
    let mut change = std::pin::pin!(client.change_password("current".into(), "new".into()));
    pause_after_send(&state, change.as_mut(), "/protected/change_password").await;
    state.queue_json_response(401, json!({"error": "unauthorized"}));
    assert_eq!(
        client.refresh_token().await.unwrap_err().api_status(),
        Some(401)
    );
    assert!(matches!(change.await, Err(Error::Authentication(_))));
    assert!(client.get_tokens().unwrap().is_none());
    assert!(updates.lock().unwrap().is_empty());
}

#[tokio::test]
async fn clearing_a_different_session_for_the_same_user_never_revives_the_old_response() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let updates = record_updates(&client);
    issue_grant(&client, &state, PasskeyStepUpAction::DeletePasskey, "grant").await;
    state.queue_json_response(
        200,
        json!({
            "access_token": access_for(ALICE, Uuid::from_u128(13), "late"),
            "refresh_token": "late-refresh"
        }),
    );
    let mut change = std::pin::pin!(client.change_password("current".into(), "new".into()));
    pause_after_send(&state, change.as_mut(), "/protected/change_password").await;

    state.queue_json_response(
        200,
        json!({
            "deleted_id": Uuid::from_u128(0xaa),
            "remaining_passkeys": 0,
            "revoked_sessions": 1,
            "access_token": replacement_access(),
            "refresh_token": "enrolled-refresh"
        }),
    );
    client
        .delete_passkey(Uuid::from_u128(0xaa), "grant".into())
        .await
        .unwrap();
    state.queue_json_response(401, json!({"error": "unauthorized"}));
    assert_eq!(
        client.refresh_token().await.unwrap_err().api_status(),
        Some(401)
    );
    assert!(matches!(change.await, Err(Error::Authentication(_))));
    assert!(client.get_tokens().unwrap().is_none());
    let history = updates.lock().unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].access_token, replacement_access());
}

#[tokio::test]
async fn password_change_reports_a_session_error_if_the_transport_is_lost() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let updates = record_updates(&client);
    state.queue_json_response(
        200,
        json!({
            "access_token": replacement_access(), "refresh_token": "enrolled-refresh"
        }),
    );
    let mut change = std::pin::pin!(client.change_password("current".into(), "new".into()));
    pause_after_send(&state, change.as_mut(), "/protected/change_password").await;
    clear_transport_session(&client);
    assert!(matches!(change.await, Err(Error::Session(_))));
    assert_eq!(client.get_access_token().unwrap(), Some(initial_access()));
    assert!(updates.lock().unwrap().is_empty());
}

#[tokio::test]
async fn account_metadata_must_agree_with_the_replacement_access_token() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let updates = record_updates(&client);
    for response in [
        json!({"user_id": BOB, "access_token": replacement_access(), "refresh_token": "new-refresh"}),
        json!({"user_id": ALICE, "access_token": "missing-claims", "refresh_token": "new-refresh"}),
    ] {
        state.queue_json_response(200, response);
        let result = client.change_password("current".into(), "new".into()).await;
        assert!(matches!(result, Err(Error::InvalidResponse(_))));
        assert_eq!(client.get_access_token().unwrap(), Some(initial_access()));
        assert!(updates.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn sign_out_after_refresh_rejection_retires_the_pending_replacement() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let updates = record_updates(&client);
    state.queue_json_response(
        200,
        json!({
            "access_token": replacement_access(), "refresh_token": "enrolled-refresh"
        }),
    );
    let mut change = std::pin::pin!(client.change_password("current".into(), "new".into()));
    pause_after_send(&state, change.as_mut(), "/protected/change_password").await;
    state.queue_json_response(403, json!({"error": "forbidden"}));
    assert_eq!(
        client.refresh_token().await.unwrap_err().api_status(),
        Some(403)
    );
    let before = client.session_manager.get_credential_snapshot().unwrap();
    client.clear_tokens().await.unwrap();
    assert!(matches!(change.await, Err(Error::Authentication(_))));
    let after = client.session_manager.get_credential_snapshot().unwrap();
    assert_ne!(after.authority_epoch, before.authority_epoch);
    assert!(after.tokens.is_none());
    assert!(updates.lock().unwrap().is_empty());
}

fn last_key_deletion_response(key: Uuid) -> Value {
    json!({
        "deleted_id": key,
        "remaining_passkeys": 0,
        "revoked_sessions": 1,
        "current_session_revoked": true,
        "access_token": replacement_access(),
        "refresh_token": "enrolled-refresh"
    })
}

#[tokio::test]
async fn sign_out_after_refresh_rejection_discards_the_last_key_replacement() {
    for status in [401, 403] {
        let (server, state) = mount_passkey_server(1).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in(&client);
        let key = Uuid::from_u128(0xaa);
        issue_grant(&client, &state, PasskeyStepUpAction::DeletePasskey, "grant").await;
        let updates = record_updates(&client);
        state.queue_json_response(200, last_key_deletion_response(key));
        let mut deletion = std::pin::pin!(client.delete_passkey(key, "grant".into()));
        pause_after_send(
            &state,
            deletion.as_mut(),
            &format!("/protected/passkeys/{key}"),
        )
        .await;
        state.queue_json_response(status, json!({"error": "unauthorized"}));
        assert_eq!(
            client.refresh_token().await.unwrap_err().api_status(),
            Some(status)
        );
        client.clear_tokens().await.unwrap();

        assert!(
            matches!(deletion.await, Err(Error::Authentication(_))),
            "{status}"
        );
        assert!(client.get_tokens().unwrap().is_none(), "{status}");
        assert!(updates.lock().unwrap().is_empty(), "{status}");
    }
}

#[tokio::test]
async fn a_late_successful_refresh_cannot_overwrite_the_last_key_replacement() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let key = Uuid::from_u128(0xaa);
    issue_grant(&client, &state, PasskeyStepUpAction::DeletePasskey, "grant").await;
    let updates = record_updates(&client);
    state.queue_json_response(
        200,
        json!({"access_token": rotated_access(), "refresh_token": "rotated-refresh"}),
    );
    let mut refresh = std::pin::pin!(client.refresh_token());
    pause_after_send(&state, refresh.as_mut(), "/refresh").await;
    state.queue_json_response(200, last_key_deletion_response(key));

    client.delete_passkey(key, "grant".into()).await.unwrap();
    let _ = refresh.await;

    assert_replacement(&client, &updates, 1);
}

#[tokio::test]
async fn signing_in_again_with_the_same_account_retires_the_previous_replacement() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let updates = record_updates(&client);
    state.queue_json_response(
        200,
        json!({
            "access_token": replacement_access(), "refresh_token": "enrolled-refresh"
        }),
    );
    let mut change = std::pin::pin!(client.change_password("current".into(), "new".into()));
    pause_after_send(&state, change.as_mut(), "/protected/change_password").await;
    sign_in(&client);
    assert!(matches!(change.await, Err(Error::Authentication(_))));
    assert_eq!(client.get_access_token().unwrap(), Some(initial_access()));
    assert_eq!(updates.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn either_missing_half_of_a_credential_update_preserves_both_tokens_and_signer() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    let signer = Arc::new(crate::managed_host::Ed25519ManagedHostKey::generate().unwrap());
    let public_key = signer.host_public_key_hex();
    client
        .set_managed_host_tokens("host-access".into(), Some("host-refresh".into()), signer)
        .unwrap();
    let updates = record_updates(&client);
    let before = client
        .session_manager
        .get_credential_snapshot()
        .unwrap()
        .token_generation;
    for partial in [
        json!({"access_token": "partial"}),
        json!({"refresh_token": "partial"}),
    ] {
        issue_grant(
            &client,
            &state,
            PasskeyStepUpAction::ChangePassword,
            "grant",
        )
        .await;
        state.queue_json_response(200, partial);
        let error = client
            .change_password_with_step_up("grant".into(), "new".into())
            .await
            .unwrap_err();
        assert!(matches!(error, Error::InvalidResponse(_)));
        let tokens = client.get_tokens().unwrap().unwrap();
        assert_eq!(tokens.access_token, "host-access");
        assert_eq!(tokens.refresh_token.as_deref(), Some("host-refresh"));
        assert_eq!(
            client.managed_host_public_key().unwrap().as_deref(),
            Some(public_key.as_str())
        );
        assert_eq!(
            client
                .session_manager
                .get_credential_snapshot()
                .unwrap()
                .token_generation,
            before
        );
        assert!(updates.lock().unwrap().is_empty());
    }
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
async fn password_routes_recognize_both_passkey_refusal_shapes_only_on_forbidden() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    for (status, body) in [
        (403, json!({"error":{"code":"passkey_2fa_required"}})),
        (
            403,
            json!({"status":403,"error":"passkey_2fa_required","message":"second factor required"}),
        ),
        (403, json!({"error":"forbidden"})),
        (401, json!({"error":"passkey_2fa_required"})),
    ] {
        for _ in 0..6 {
            state.queue_json_response(status, body.clone());
        }
        let refusals = [
            client
                .login("user@example.test".into(), "password".into(), Uuid::nil())
                .await
                .unwrap_err(),
            client
                .login_with_id(Uuid::nil(), "password".into(), Uuid::nil())
                .await
                .unwrap_err(),
            client
                .change_password("current".into(), "new".into())
                .await
                .unwrap_err(),
            client
                .enroll_recovery_code("current".into())
                .await
                .unwrap_err(),
            client
                .rotate_recovery_code("current".into())
                .await
                .unwrap_err(),
            client
                .disable_recovery_code("current".into())
                .await
                .unwrap_err(),
        ];
        for error in refusals {
            if status == 403 && body["error"] != "forbidden" {
                assert!(matches!(error, Error::Passkey2faRequired));
            } else {
                assert_eq!(error.api_status(), Some(status));
            }
        }
    }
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
            "access_token": replacement_access(),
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
        Some(replacement_access().as_str())
    );

    issue_grant(
        &client,
        &state,
        PasskeyStepUpAction::RegisterPasskey,
        "grant-1",
    )
    .await;
    state.queue_json_response(200, passkey_challenge_body());
    client
        .start_passkey_registration(
            PasskeyRegistrationAuthorization::StepUpToken("grant-1".to_string()),
            "iPhone".to_string(),
        )
        .await
        .unwrap();
    assert_eq!(
        request_body(&state, 4),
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
        Some(replacement_access().as_str())
    );
}

#[tokio::test]
async fn deleting_the_last_passkey_installs_the_fresh_password_only_session() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);

    issue_grant(
        &client,
        &state,
        PasskeyStepUpAction::DeletePasskey,
        "grant-1",
    )
    .await;
    state.queue_json_response(
        200,
        json!({
            "deleted_id": "00000000-0000-4000-8000-0000000000aa",
            "remaining_passkeys": 0,
            "revoked_sessions": 3,
            "access_token": replacement_access(),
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
        Some(replacement_access().as_str())
    );
}

#[tokio::test]
async fn step_up_tokens_authorize_password_and_recovery_changes_without_passwords() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);

    issue_grant(
        &client,
        &state,
        PasskeyStepUpAction::ChangePassword,
        "grant-1",
    )
    .await;
    state.queue_json_response(200, json!({"message": "ok"}));
    client
        .change_password_with_step_up("grant-1".to_string(), "new-password".to_string())
        .await
        .unwrap();

    issue_grant(
        &client,
        &state,
        PasskeyStepUpAction::RecoveryEnroll,
        "grant-2",
    )
    .await;
    state.queue_json_response(200, json!({"recovery_code": "MPLRC1-SECRET"}));
    client
        .enroll_recovery_code_with_step_up("grant-2".to_string())
        .await
        .unwrap();

    issue_grant(
        &client,
        &state,
        PasskeyStepUpAction::RecoveryRotate,
        "grant-3",
    )
    .await;
    state.queue_json_response(200, json!({"recovery_code": "MPLRC2-SECRET"}));
    client
        .rotate_recovery_code_with_step_up("grant-3".to_string())
        .await
        .unwrap();

    issue_grant(
        &client,
        &state,
        PasskeyStepUpAction::RecoveryDisable,
        "grant-4",
    )
    .await;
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
        request_body(&state, 2),
        json!({"step_up_token": "grant-1", "new_password": "new-password"})
    );
    for (index, token) in [(5, "grant-2"), (8, "grant-3"), (11, "grant-4")] {
        assert_eq!(request_body(&state, index), json!({"step_up_token": token}));
    }
    assert_eq!(
        request_body(&state, 12),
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
        json!({"message": "Password reset successful.", "user_id": ALICE}),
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
            None,
        )
        .await
        .unwrap();
    assert_eq!(response.passkey_login_required, None);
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
async fn non_register_step_up_reserves_eight_minutes_for_challenge_and_grant() {
    for (remaining, expected) in [(7 * MINUTE, 2), (8 * MINUTE + Duration::from_secs(1), 1)] {
        let (server, state) = mount_passkey_server(expected).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in(&client);

        state.queue_json_response(200, json!({"passkeys": []}));
        client.list_passkeys().await.unwrap();
        session_with_remaining(&client, remaining);

        state.queue_json_response(200, passkey_challenge_body());
        let challenge = client
            .start_passkey_step_up(
                PasskeyStepUpAction::ChangePassword,
                "current-password".to_string(),
            )
            .await
            .unwrap();

        session_with_remaining(&client, 3 * MINUTE);
        state.queue_json_response(
            200,
            json!({
                "step_up_token": "grant",
                "action": "change_password",
                "passkey_id": Uuid::from_u128(0xaa),
                "expires_in_seconds": 120
            }),
        );
        let grant = client
            .finish_passkey_step_up(challenge.challenge_id, assertion_credential())
            .await
            .unwrap();
        session_with_remaining(&client, MINUTE);
        state.queue_json_response(200, json!({"message":"ok"}));
        client
            .change_password_with_step_up(grant.step_up_token, "new".into())
            .await
            .unwrap();
        assert_eq!(handshakes(&server).await, expected as usize);
    }
}

#[tokio::test]
async fn registration_start_with_a_step_up_token_never_rotates_the_bound_session() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);

    issue_grant(
        &client,
        &state,
        PasskeyStepUpAction::RegisterPasskey,
        "grant-1",
    )
    .await;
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

const GRANT_ACTIONS: [PasskeyStepUpAction; 6] = [
    PasskeyStepUpAction::RegisterPasskey,
    PasskeyStepUpAction::DeletePasskey,
    PasskeyStepUpAction::ChangePassword,
    PasskeyStepUpAction::RecoveryEnroll,
    PasskeyStepUpAction::RecoveryRotate,
    PasskeyStepUpAction::RecoveryDisable,
];

async fn spend_grant(client: &OpenSecretClient, action: PasskeyStepUpAction) -> Result<()> {
    let token = "grant".to_owned();
    match action {
        PasskeyStepUpAction::RegisterPasskey => client
            .start_passkey_registration(
                PasskeyRegistrationAuthorization::StepUpToken(token),
                "Phone".into(),
            )
            .await
            .map(drop),
        PasskeyStepUpAction::DeletePasskey => client
            .delete_passkey(Uuid::from_u128(0xaa), token)
            .await
            .map(drop),
        PasskeyStepUpAction::ChangePassword => {
            client
                .change_password_with_step_up(token, "new".into())
                .await
        }
        PasskeyStepUpAction::RecoveryEnroll => client
            .enroll_recovery_code_with_step_up(token)
            .await
            .map(drop),
        PasskeyStepUpAction::RecoveryRotate => client
            .rotate_recovery_code_with_step_up(token)
            .await
            .map(drop),
        PasskeyStepUpAction::RecoveryDisable => {
            client.disable_recovery_code_with_step_up(token).await
        }
    }
}

#[tokio::test]
async fn a_replaced_transport_blocks_every_grant_before_send() {
    for action in GRANT_ACTIONS {
        let (server, state) = mount_passkey_server(2).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in(&client);
        issue_grant(&client, &state, action, "grant").await;
        clear_transport_session(&client);
        state.queue_json_response(200, json!({"passkeys": []}));
        client.list_passkeys().await.unwrap();
        assert!(matches!(
            spend_grant(&client, action).await,
            Err(Error::PasskeyRestartRequired)
        ));
        assert_eq!(state.captured_requests().len(), 3);
    }
}

fn grant_response(action: PasskeyStepUpAction) -> Value {
    match action {
        PasskeyStepUpAction::RegisterPasskey => passkey_challenge_body(),
        PasskeyStepUpAction::DeletePasskey => json!({
            "deleted_id": Uuid::from_u128(0xaa),
            "remaining_passkeys": 1,
            "revoked_sessions": 0
        }),
        PasskeyStepUpAction::RecoveryEnroll | PasskeyStepUpAction::RecoveryRotate => {
            json!({"recovery_code": "new-code"})
        }
        PasskeyStepUpAction::ChangePassword | PasskeyStepUpAction::RecoveryDisable => {
            json!({"message": "ok"})
        }
    }
}

async fn rotate_bearer(client: &OpenSecretClient, state: &TestV2ServerState, access: &str) {
    state.queue_json_response(
        200,
        json!({"access_token": access, "refresh_token": "rotated-refresh"}),
    );
    client.refresh_token().await.unwrap();
}

#[tokio::test]
async fn every_grant_survives_same_session_refresh_and_spends_once() {
    for action in GRANT_ACTIONS {
        let (server, state) = mount_passkey_server(1).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in(&client);
        issue_grant(&client, &state, action, "grant").await;
        let rotated = access_for(ALICE, ORIGINAL_SESSION, "rotated");
        rotate_bearer(&client, &state, &rotated).await;
        state.queue_json_response(200, grant_response(action));
        spend_grant(&client, action).await.unwrap();
        assert!(matches!(
            spend_grant(&client, action).await,
            Err(Error::PasskeyRestartRequired)
        ));
        let requests = state.captured_requests();
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[3]["credential"]["value"], rotated);
        assert_eq!(request_body(&state, 3)["step_up_token"], "grant");
    }
}

#[tokio::test]
async fn refresh_during_step_up_finish_preserves_the_grant() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let action = PasskeyStepUpAction::RecoveryDisable;
    let challenge = start_step_up(&client, &state, action, "grant").await;
    let mut finish =
        std::pin::pin!(client.finish_passkey_step_up(challenge, assertion_credential()));
    pause_after_send(
        &state,
        finish.as_mut(),
        "/protected/passkeys/step-up/finish",
    )
    .await;
    let rotated = access_for(ALICE, ORIGINAL_SESSION, "rotated");
    rotate_bearer(&client, &state, &rotated).await;
    finish.await.unwrap();
    state.queue_json_response(200, grant_response(action));
    spend_grant(&client, action).await.unwrap();
    let requests = state.captured_requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[3]["credential"]["value"], rotated);
}

#[tokio::test]
async fn an_expiring_bearer_refreshes_before_the_grant_is_spent() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let action = PasskeyStepUpAction::RecoveryDisable;
    issue_grant(&client, &state, action, "grant").await;
    rotate_bearer(&client, &state, &expiring_access_token()).await;
    let fresh = access_for(ALICE, ORIGINAL_SESSION, "fresh");
    state.queue_json_response(
        200,
        json!({"access_token": fresh, "refresh_token": "fresh-refresh"}),
    );
    state.queue_json_response(200, grant_response(action));
    spend_grant(&client, action).await.unwrap();
    let requests = state.captured_requests();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[3]["target"], "/refresh");
    assert_eq!(requests[4]["credential"]["value"], fresh);
    assert_eq!(request_body(&state, 4)["step_up_token"], "grant");
}

#[tokio::test]
async fn an_account_switch_during_step_up_refresh_requires_a_restart() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let action = PasskeyStepUpAction::RecoveryDisable;
    issue_grant(&client, &state, action, "grant").await;
    rotate_bearer(&client, &state, &expiring_access_token()).await;
    state.queue_json_response(
        200,
        json!({
            "access_token": initial_access(),
            "refresh_token": "late-refresh"
        }),
    );
    let mut spend = std::pin::pin!(spend_grant(&client, action));
    pause_after_send(&state, spend.as_mut(), "/refresh").await;
    sign_in_as_bob(&client);
    assert!(matches!(spend.await, Err(Error::PasskeyRestartRequired)));
    assert_eq!(state.captured_requests().len(), 4);
    assert_eq!(
        client.get_access_token().unwrap(),
        Some(access_for(BOB, ORIGINAL_SESSION, "bob"))
    );
}

#[tokio::test]
async fn transport_recovery_during_refresh_never_moves_the_grant() {
    let (server, state) = mount_recovery_hint_server(2, 3).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let action = PasskeyStepUpAction::RecoveryDisable;
    issue_grant(&client, &state, action, "grant").await;
    rotate_bearer(&client, &state, &expiring_access_token()).await;
    state.queue_json_response(200, json!({"unused": true}));
    state.queue_json_response(
        200,
        json!({
            "access_token": access_for(ALICE, ORIGINAL_SESSION, "fresh"),
            "refresh_token": "fresh-refresh"
        }),
    );
    assert!(matches!(
        spend_grant(&client, action).await,
        Err(Error::PasskeyRestartRequired)
    ));
    let requests = state.captured_requests();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[3]["target"], "/refresh");
    assert_eq!(requests[4]["target"], "/refresh");
}

#[tokio::test]
async fn an_expired_bearer_response_never_replays_a_grant() {
    for action in GRANT_ACTIONS {
        let (server, state) = mount_passkey_server(1).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in(&client);
        issue_grant(&client, &state, action, "grant").await;
        state.queue_json_response_with_headers(
            401,
            json!({"error":"access_token_expired"}),
            &[("x-opensecret-error-code", "access_token_expired")],
        );
        let error = spend_grant(&client, action).await.unwrap_err();
        assert_eq!(error.api_status(), Some(401));
        assert!(matches!(
            spend_grant(&client, action).await,
            Err(Error::PasskeyRestartRequired)
        ));
        assert_eq!(state.captured_requests().len(), 3);
    }
}

#[tokio::test]
async fn sign_out_invalidates_every_grant_before_send() {
    for action in GRANT_ACTIONS {
        let (server, state) = mount_passkey_server(1).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in(&client);
        issue_grant(&client, &state, action, "grant").await;
        client.clear_tokens().await.unwrap();
        assert!(matches!(
            spend_grant(&client, action).await,
            Err(Error::PasskeyRestartRequired)
        ));
        assert_eq!(state.captured_requests().len(), 2);
        assert!(client.get_access_token().unwrap().is_none());
    }
}

#[tokio::test]
async fn a_new_login_with_identical_tokens_invalidates_every_grant_before_send() {
    for action in GRANT_ACTIONS {
        let (server, state) = mount_passkey_server(1).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in(&client);
        issue_grant(&client, &state, action, "grant").await;
        sign_in(&client);
        assert!(matches!(
            spend_grant(&client, action).await,
            Err(Error::PasskeyRestartRequired)
        ));
        assert_eq!(state.captured_requests().len(), 2);
        assert_eq!(client.get_access_token().unwrap(), Some(initial_access()));
    }
}

#[tokio::test]
async fn a_different_account_or_durable_session_invalidates_every_grant() {
    for action in GRANT_ACTIONS {
        for access in [
            access_for(BOB, ORIGINAL_SESSION, "bob"),
            replacement_access(),
        ] {
            let (server, state) = mount_passkey_server(1).await;
            let client = OpenSecretClient::new(server.uri()).unwrap();
            sign_in(&client);
            issue_grant(&client, &state, action, "grant").await;
            rotate_bearer(&client, &state, &access).await;
            assert!(matches!(
                spend_grant(&client, action).await,
                Err(Error::PasskeyRestartRequired)
            ));
            assert_eq!(state.captured_requests().len(), 3);
            assert_eq!(client.get_access_token().unwrap(), Some(access));
        }
    }
}

#[tokio::test]
async fn another_api_origin_cannot_spend_the_issuing_clients_grant() {
    let (server, state) = mount_passkey_server(1).await;
    let (other_server, other_state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    let other = OpenSecretClient::new(other_server.uri()).unwrap();
    sign_in(&client);
    sign_in(&other);
    other_state.queue_json_response(200, json!({"passkeys": []}));
    other.list_passkeys().await.unwrap();
    for action in GRANT_ACTIONS {
        issue_grant(&client, &state, action, "grant").await;
        assert!(matches!(
            spend_grant(&other, action).await,
            Err(Error::PasskeyRestartRequired)
        ));
    }
    assert_eq!(other_state.captured_requests().len(), 1);
    assert_eq!(state.captured_requests().len(), 2 * GRANT_ACTIONS.len());
}

#[tokio::test]
async fn losing_the_spend_response_never_replays_a_grant() {
    for action in GRANT_ACTIONS {
        let (server, state) = mount_recovery_hint_server(1, 2).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in(&client);
        issue_grant(&client, &state, action, "grant").await;
        state.queue_json_response(200, json!({}));
        assert!(matches!(
            spend_grant(&client, action).await,
            Err(Error::PasskeyRestartRequired)
        ));
        assert!(matches!(
            spend_grant(&client, action).await,
            Err(Error::PasskeyRestartRequired)
        ));
        assert_eq!(state.captured_requests().len(), 3);
        assert_eq!(request_body(&state, 2)["step_up_token"], "grant");
        assert_eq!(client.get_access_token().unwrap(), Some(initial_access()));
    }
}

#[tokio::test]
async fn an_expired_grant_never_reaches_the_wire() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let action = PasskeyStepUpAction::RecoveryDisable;
    issue_grant(&client, &state, action, "grant").await;
    {
        let mut ceremonies = client.ceremonies().unwrap();
        let grant = ceremonies.grants.front_mut().unwrap();
        grant.lifetime = Duration::ZERO;
    }
    assert!(matches!(
        spend_grant(&client, action).await,
        Err(Error::PasskeyRestartRequired)
    ));
    assert_eq!(state.captured_requests().len(), 2);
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
async fn a_login_401_consumes_the_challenge_and_requires_a_new_start() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    let challenge = start_login(&client, &state).await;
    state.queue_json_response(401, json!({"status": 401, "error": "unauthorized"}));
    let error = client
        .finish_passkey_login(challenge.clone(), assertion_credential())
        .await
        .unwrap_err();
    assert_eq!(error.api_status(), Some(401));
    assert_login_retired(&client, challenge).await;
    assert_eq!(finish_targets(&state.captured_requests()).len(), 1);
    assert!(client.get_tokens().unwrap().is_none());

    let fresh = start_login(&client, &state).await;
    state.queue_json_response(200, signed_in_response("alice"));
    client
        .finish_passkey_login(fresh, assertion_credential())
        .await
        .unwrap();
    assert_eq!(
        client.get_access_token().unwrap().as_deref(),
        Some("alice-access")
    );
}

#[tokio::test]
async fn a_protected_finish_can_retry_a_401_on_its_original_session() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let challenge = start_registration(&client, &state).await;
    state.queue_json_response(401, json!({"status": 401, "error": "unauthorized"}));
    let error = client
        .finish_passkey_registration(challenge.clone(), attestation_credential())
        .await
        .unwrap_err();
    assert_eq!(error.api_status(), Some(401));
    state.queue_json_response(
        200,
        json!({"passkey": passkey_metadata(), "user_verified": true}),
    );
    client
        .finish_passkey_registration(challenge, attestation_credential())
        .await
        .unwrap();
    assert_eq!(finish_targets(&state.captured_requests()).len(), 2);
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
            "access_token": access_for(ALICE, ORIGINAL_SESSION, "refreshed"),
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
            "access_token": replacement_access(),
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
    let (server, state) = mount_recovery_hint_server(2, 2).await;
    // The start refreshes once and receives another near-expiry token.
    // Recovery during the finish preflight must never move the attestation.
    state.queue_json_response(
        200,
        json!({
            "access_token": expiring_access_token(),
            "refresh_token": "user-refresh"
        }),
    );
    state.queue_json_response(200, passkey_challenge_body());
    state.queue_json_response(200, json!({"unused": true}));
    state.queue_json_response(
        200,
        json!({
            "access_token": access_for(ALICE, ORIGINAL_SESSION, "refreshed"),
            "refresh_token": "refreshed-refresh"
        }),
    );
    let client = OpenSecretClient::new(server.uri()).unwrap();
    client
        .set_tokens(expiring_access_token(), Some("initial-refresh".into()))
        .unwrap();

    client
        .start_passkey_registration(
            PasskeyRegistrationAuthorization::CurrentPassword("current-password".to_string()),
            "MacBook Touch ID".to_string(),
        )
        .await
        .unwrap();

    let error = client
        .finish_passkey_registration("challenge-1".to_string(), attestation_credential())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::PasskeyRestartRequired));
    assert_eq!(handshakes(&server).await, 2);
    assert!(finish_targets(&state.captured_requests()).is_empty());
}

const RESET_TARGET: &str = "/password-reset/v2/complete";

fn preserve() -> PasswordResetCompletion {
    PasswordResetCompletion::Preserve {
        recovery_code: "MPLRC1-SECRET".to_string(),
    }
}

fn reset_options(passkeys_enrolled: bool) -> PasswordResetOptions {
    PasswordResetOptions {
        recovery_enrolled: true,
        passkeys_enrolled,
        destructive_reset_available: true,
    }
}

async fn complete_reset(
    client: &OpenSecretClient,
    mode: PasswordResetCompletion,
    options: Option<PasswordResetOptions>,
) -> Result<CompletePasswordResetResponse> {
    client
        .complete_password_reset(
            "user@example.test".to_string(),
            "ABCD1234".to_string(),
            "reset-secret".to_string(),
            "new-password".to_string(),
            Uuid::nil(),
            mode,
            options.as_ref(),
        )
        .await
}

fn reset_bodies(state: &TestV2ServerState) -> Vec<Value> {
    let targets: Vec<Value> = state
        .captured_requests()
        .iter()
        .map(|request| request["target"].clone())
        .collect();
    state
        .captured_request_bodies()
        .iter()
        .zip(targets)
        .filter(|(_, target)| target == RESET_TARGET)
        .map(|(body, _)| serde_json::from_slice(body).unwrap())
        .collect()
}

fn queue_upgrade_required(state: &TestV2ServerState) {
    state.queue_json_response(
        426,
        json!({"status": 426, "error": "passkey_reset_upgrade_required", "message": "Update"}),
    );
}

fn tokenless_reset(user: Uuid) -> Value {
    json!({"message": "Password reset successful.", "passkey_login_required": true, "user_id": user})
}

/// Tokens as a server predating passkey two-factor returns them: no `user_id`.
fn reset_tokens(user: Uuid, reports_user_id: bool) -> Value {
    let mut body = json!({
        "message": "Password reset successful.",
        "access_token": access_for(user, REPLACEMENT_SESSION, "reset"),
        "refresh_token": "reset-refresh",
        "user_id": user,
    });
    if !reports_user_id {
        body.as_object_mut().unwrap().remove("user_id");
    }
    body
}

fn sign_in_as_bob(client: &OpenSecretClient) {
    client
        .set_tokens(
            access_for(BOB, ORIGINAL_SESSION, "bob"),
            Some("bob-refresh".into()),
        )
        .unwrap();
}

#[tokio::test]
async fn ordinary_resets_omit_the_tokenless_flag_and_install_the_token_subject() {
    for (mode, options) in [
        (preserve(), None),
        (preserve(), Some(reset_options(false))),
        (
            PasswordResetCompletion::Destructive {
                acknowledge_data_loss: true,
            },
            None,
        ),
    ] {
        let (_server, state) = mount_passkey_server(1).await;
        let client = OpenSecretClient::new(_server.uri()).unwrap();
        state.queue_json_response(200, reset_tokens(ALICE, false));

        complete_reset(&client, mode, options).await.unwrap();

        let bodies = reset_bodies(&state);
        assert_eq!(bodies.len(), 1);
        assert!(bodies[0].get("allow_tokenless_completion").is_none());
        assert_eq!(
            client.get_access_token().unwrap(),
            Some(access_for(ALICE, REPLACEMENT_SESSION, "reset"))
        );
    }
}

#[tokio::test]
async fn passkey_resets_send_the_tokenless_flag_up_front() {
    for (mode, options) in [
        (preserve(), Some(reset_options(true))),
        (
            PasswordResetCompletion::RecoverPasskeys {
                recovery_code: "MPLRC1-SECRET".to_string(),
            },
            None,
        ),
    ] {
        let (server, state) = mount_passkey_server(1).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        state.queue_json_response(200, tokenless_reset(ALICE));

        complete_reset(&client, mode, options).await.unwrap();

        let bodies = reset_bodies(&state);
        assert_eq!(bodies.len(), 1);
        assert_eq!(bodies[0]["allow_tokenless_completion"], json!(true));
    }
}

#[tokio::test]
async fn an_upgrade_refusal_retries_once_with_the_flag_for_an_unchanged_sign_in() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    queue_upgrade_required(&state);
    state.queue_json_response(200, tokenless_reset(ALICE));

    let response = complete_reset(&client, preserve(), None).await.unwrap();

    assert_eq!(response.passkey_login_required, Some(true));
    let bodies = reset_bodies(&state);
    assert_eq!(bodies.len(), 2);
    assert!(bodies[0].get("allow_tokenless_completion").is_none());
    assert_eq!(bodies[1]["allow_tokenless_completion"], json!(true));
    assert!(client.get_tokens().unwrap().is_none());
}

#[tokio::test]
async fn an_upgrade_refusal_to_a_flagged_request_is_not_retried() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    queue_upgrade_required(&state);

    let error = complete_reset(&client, preserve(), Some(reset_options(true)))
        .await
        .unwrap_err();

    assert_eq!(error.api_status(), Some(426));
    assert_eq!(reset_bodies(&state).len(), 1);
}

#[derive(Clone, Copy, Debug)]
enum SignInChange {
    SignOut,
    SameAccountLogin,
    SwitchToBob,
    SameSessionRefresh,
    /// Another operation installs a replacement session for the same account.
    SessionReplacement,
}

async fn apply_sign_in_change(
    client: &OpenSecretClient,
    state: &TestV2ServerState,
    change: SignInChange,
) {
    match change {
        SignInChange::SignOut => client.clear_tokens().await.unwrap(),
        SignInChange::SameAccountLogin => client
            .set_tokens(
                access_for(ALICE, Uuid::from_u128(13), "login"),
                Some("login-refresh".into()),
            )
            .unwrap(),
        SignInChange::SwitchToBob => sign_in_as_bob(client),
        SignInChange::SameSessionRefresh => {
            state.queue_json_response(
                200,
                json!({"access_token": access_for(ALICE, ORIGINAL_SESSION, "rotated"), "refresh_token": "rotated-refresh"}),
            );
            client.refresh_token().await.unwrap();
        }
        SignInChange::SessionReplacement => {
            state.queue_json_response(
                200,
                json!({"access_token": replacement_access(), "refresh_token": "enrolled-refresh"}),
            );
            client
                .change_password("current".into(), "new".into())
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn a_sign_in_change_during_an_upgrade_refusal_aborts_without_a_retry() {
    for change in [
        SignInChange::SignOut,
        SignInChange::SameAccountLogin,
        SignInChange::SwitchToBob,
        SignInChange::SameSessionRefresh,
    ] {
        let (server, state) = mount_passkey_server(1).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in(&client);
        queue_upgrade_required(&state);
        let mut reset = std::pin::pin!(complete_reset(&client, preserve(), None));
        pause_after_send(&state, reset.as_mut(), RESET_TARGET).await;
        apply_sign_in_change(&client, &state, change).await;
        let expected = client.get_tokens().unwrap();

        let result = reset.await;

        assert!(
            matches!(result, Err(Error::Authentication(_))),
            "{change:?}"
        );
        assert_eq!(reset_bodies(&state).len(), 1, "{change:?}");
        assert_eq!(
            client.get_tokens().unwrap().map(|pair| pair.access_token),
            expected.map(|pair| pair.access_token),
            "{change:?}"
        );
    }
}

#[tokio::test]
async fn a_tokenless_reset_of_another_account_leaves_the_signed_in_account_alone() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in_as_bob(&client);
    let updates = record_updates(&client);
    state.queue_json_response(200, tokenless_reset(ALICE));

    complete_reset(&client, preserve(), Some(reset_options(true)))
        .await
        .unwrap();

    assert_eq!(
        client.get_access_token().unwrap(),
        Some(access_for(BOB, ORIGINAL_SESSION, "bob"))
    );
    assert!(updates.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_tokenless_reset_clears_only_the_session_it_started_from() {
    // A refresh of that session still leaves it revoked; a newer sign-in or
    // another account made while the reset was in flight is kept.
    for (change, cleared) in [
        (SignInChange::SameSessionRefresh, true),
        (SignInChange::SameAccountLogin, false),
        (SignInChange::SwitchToBob, false),
        (SignInChange::SessionReplacement, false),
    ] {
        let (server, state) = mount_passkey_server(1).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in(&client);
        state.queue_json_response(200, tokenless_reset(ALICE));
        let mut reset = std::pin::pin!(complete_reset(
            &client,
            preserve(),
            Some(reset_options(true))
        ));
        pause_after_send(&state, reset.as_mut(), RESET_TARGET).await;
        apply_sign_in_change(&client, &state, change).await;
        let during = client.get_tokens().unwrap();

        reset.await.unwrap();

        if cleared {
            assert!(client.get_tokens().unwrap().is_none(), "{change:?}");
        } else {
            assert_eq!(
                client.get_tokens().unwrap().map(|pair| pair.access_token),
                during.map(|pair| pair.access_token),
                "{change:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_token_bearing_reset_never_replaces_another_signed_in_account() {
    for reports_user_id in [true, false] {
        let (server, state) = mount_passkey_server(1).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in_as_bob(&client);
        let updates = record_updates(&client);
        state.queue_json_response(200, reset_tokens(ALICE, reports_user_id));

        let result = complete_reset(&client, preserve(), None).await;

        assert!(matches!(result, Err(Error::Authentication(_))));
        assert_eq!(
            client.get_access_token().unwrap(),
            Some(access_for(BOB, ORIGINAL_SESSION, "bob"))
        );
        assert!(updates.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn another_accounts_rejected_refresh_never_admits_a_reset_install() {
    for reports_user_id in [true, false] {
        let (server, state) = mount_passkey_server(1).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in_as_bob(&client);
        let updates = record_updates(&client);
        state.queue_json_response(200, reset_tokens(ALICE, reports_user_id));
        let mut reset = std::pin::pin!(complete_reset(&client, preserve(), None));
        pause_after_send(&state, reset.as_mut(), RESET_TARGET).await;
        state.queue_json_response(401, json!({"error": "unauthorized"}));
        assert_eq!(
            client.refresh_token().await.unwrap_err().api_status(),
            Some(401)
        );

        assert!(matches!(reset.await, Err(Error::Authentication(_))));
        assert!(client.get_tokens().unwrap().is_none());
        assert!(updates.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_token_bearing_reset_yields_to_a_sign_in_change_but_not_a_refresh() {
    for (change, installs) in [
        (SignInChange::SameSessionRefresh, true),
        (SignInChange::SignOut, false),
        (SignInChange::SameAccountLogin, false),
        (SignInChange::SwitchToBob, false),
    ] {
        let (server, state) = mount_passkey_server(1).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in(&client);
        state.queue_json_response(200, reset_tokens(ALICE, false));
        let mut reset = std::pin::pin!(complete_reset(&client, preserve(), None));
        pause_after_send(&state, reset.as_mut(), RESET_TARGET).await;
        apply_sign_in_change(&client, &state, change).await;
        let during = client.get_tokens().unwrap();

        let result = reset.await;

        let current = client.get_tokens().unwrap().map(|pair| pair.access_token);
        if installs {
            result.unwrap();
            assert_eq!(
                current,
                Some(access_for(ALICE, REPLACEMENT_SESSION, "reset"))
            );
        } else {
            assert!(
                matches!(result, Err(Error::Authentication(_))),
                "{change:?}"
            );
            assert_eq!(current, during.map(|pair| pair.access_token), "{change:?}");
        }
    }
}

#[tokio::test]
async fn a_refresh_landing_after_the_reset_cannot_overwrite_it() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    state.queue_json_response(
        200,
        json!({"access_token": access_for(ALICE, ORIGINAL_SESSION, "late"), "refresh_token": "late-refresh"}),
    );
    let mut refresh = std::pin::pin!(client.refresh_token());
    pause_after_send(&state, refresh.as_mut(), "/refresh").await;
    state.queue_json_response(200, reset_tokens(ALICE, true));

    complete_reset(&client, preserve(), None).await.unwrap();
    let _ = refresh.await;

    assert_eq!(
        client.get_access_token().unwrap(),
        Some(access_for(ALICE, REPLACEMENT_SESSION, "reset"))
    );
}

#[tokio::test]
async fn a_sign_out_between_a_refresh_rejection_and_the_reset_keeps_the_client_signed_out() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let updates = record_updates(&client);
    state.queue_json_response(200, reset_tokens(ALICE, false));
    let mut reset = std::pin::pin!(complete_reset(&client, preserve(), None));
    pause_after_send(&state, reset.as_mut(), RESET_TARGET).await;
    state.queue_json_response(403, json!({"error": "forbidden"}));
    assert_eq!(
        client.refresh_token().await.unwrap_err().api_status(),
        Some(403)
    );
    client.clear_tokens().await.unwrap();

    assert!(matches!(reset.await, Err(Error::Authentication(_))));
    assert!(client.get_tokens().unwrap().is_none());
    assert!(updates.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_sign_in_and_sign_out_during_a_signed_out_reset_discards_the_replacement() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    let updates = record_updates(&client);
    state.queue_json_response(200, reset_tokens(ALICE, false));
    let mut reset = std::pin::pin!(complete_reset(&client, preserve(), None));
    pause_after_send(&state, reset.as_mut(), RESET_TARGET).await;
    sign_in(&client);
    client.clear_tokens().await.unwrap();

    assert!(matches!(reset.await, Err(Error::Authentication(_))));
    assert!(client.get_tokens().unwrap().is_none());
    let history = updates.lock().unwrap();
    assert!(history
        .iter()
        .all(|pair| pair.access_token != access_for(ALICE, REPLACEMENT_SESSION, "reset")));
}

#[tokio::test]
async fn a_partial_reset_token_pair_changes_nothing() {
    for body in [
        json!({"message": "Password reset successful.", "access_token": access_for(ALICE, REPLACEMENT_SESSION, "reset")}),
        json!({"message": "Password reset successful.", "refresh_token": "reset-refresh"}),
    ] {
        let (server, state) = mount_passkey_server(1).await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        sign_in(&client);
        state.queue_json_response(200, body);

        let result = complete_reset(&client, preserve(), None).await;

        assert!(matches!(result, Err(Error::InvalidResponse(_))));
        assert_eq!(client.get_access_token().unwrap(), Some(initial_access()));
    }
}

#[tokio::test]
async fn a_tokenless_reset_leaves_a_sign_in_started_after_it_able_to_finish() {
    let (server, state) = mount_passkey_server(1).await;
    let client = OpenSecretClient::new(server.uri()).unwrap();
    sign_in(&client);
    let newer = access_for(ALICE, Uuid::from_u128(13), "login");
    state.queue_json_response(200, tokenless_reset(ALICE));
    state.queue_json_response(
        200,
        json!({
            "status": "authenticated", "id": ALICE, "email": null,
            "access_token": newer, "refresh_token": "login-refresh"
        }),
    );
    let mut reset = std::pin::pin!(complete_reset(
        &client,
        preserve(),
        Some(reset_options(true))
    ));
    pause_after_send(&state, reset.as_mut(), RESET_TARGET).await;
    let mut login =
        std::pin::pin!(client.login_v2("user@example.test".into(), "password".into(), Uuid::nil()));
    pause_after_send(&state, login.as_mut(), "/login/v2").await;

    reset.await.unwrap();
    login.await.unwrap();

    assert_eq!(client.get_access_token().unwrap(), Some(newer));
}
