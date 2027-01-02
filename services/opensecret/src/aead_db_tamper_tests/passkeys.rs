use super::*;
use crate::auth_sessions::{
    new_managed_host_session_record, HostProofAlgorithm, RevocationReason, SessionBinding,
    SessionCategory,
};
use crate::jwt::{
    issue_durable_user_tokens, validate_token_with_iat, AuthContext, AuthMethod, NewToken,
    TRANSPORT_V2_MANAGED_HOST_ACCESS, TRANSPORT_V2_USER_ACCESS,
};
use crate::models::auth_sessions::{AuthSessionRow, NewAuthSessionRow, UserSessionIssuanceGuard};
use crate::models::schema::{org_projects, user_passkeys, user_seed_wrappings};
use crate::passkeys::test_authenticator::{SoftwareAuthenticator, SoftwareCurve};
use crate::passkeys::{canonical_public_key_bytes, cose_key_from_canonical_public_key};
use crate::transport_v2::{
    crypto::SessionId,
    envelope::{Credential, RequestId},
};
use crate::web::encryption_middleware::TransportSession;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use diesel::connection::SimpleConnection;
use diesel::Connection;
use serde_json::{json, Value};
use tower::ServiceExt;

fn durable_access_token(user: &User, auth_context: &AuthContext, app_state: &AppState) -> String {
    issue_durable_user_tokens(
        user,
        auth_context,
        app_state,
        None,
        UserSessionIssuanceGuard::None,
    )
    .expect("durable user session should issue")
    .1
    .token
}

fn v2_request(
    method: &'static str,
    uri: &str,
    body_json: Value,
    session_id: SessionId,
    bearer_token: Option<&str>,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if uri.starts_with("/protected/") {
        builder = builder.header("x-maple-client", "maple-web");
    }
    let (mut parts, body) = builder
        .body(Body::from(body_json.to_string()))
        .expect("request should build")
        .into_parts();
    parts.extensions.insert(TransportSession::new(session_id));
    if let Some(token) = bearer_token {
        parts.extensions.insert(
            Credential::new(
                crate::transport_v2::envelope::CredentialKind::Bearer,
                token.to_owned(),
            )
            .expect("bearer credential should build"),
        );
    }
    Request::from_parts(parts, body)
}

/// Sends `POST /refresh` with `refresh_token` and returns the status.
async fn refresh_status(app: &axum::Router, refresh_token: &str) -> StatusCode {
    let request = Request::builder()
        .method("POST")
        .uri("/refresh")
        .extension(TransportSession::new(SessionId::from_bytes([0x5E; 16])))
        .extension(
            Credential::new(
                crate::transport_v2::envelope::CredentialKind::Resumption,
                refresh_token.to_owned(),
            )
            .expect("refresh credential should build"),
        )
        .body(Body::empty())
        .unwrap();
    app.clone().oneshot(request).await.unwrap().status()
}

fn v2_request_with_request_id(
    method: &'static str,
    uri: &str,
    body_json: Value,
    session_id: SessionId,
    bearer_token: Option<&str>,
    request_id: RequestId,
) -> Request<Body> {
    let mut request = v2_request(method, uri, body_json, session_id, bearer_token);
    request.extensions_mut().insert(request_id);
    request
}

async fn send_json(
    app: axum::Router,
    request: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let response = app.oneshot(request).await.expect("router should respond");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).expect("response should be JSON");
    (status, headers, body)
}

async fn enroll_first_passkey(
    app: &axum::Router,
    access_token: &str,
    password: &str,
    label: &str,
    session_id: SessionId,
    authenticator: &SoftwareAuthenticator,
) -> Value {
    let (start_status, _, start_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({
                "current_password": password,
                "label": label,
            }),
            session_id,
            Some(access_token),
        ),
    )
    .await;
    assert_eq!(start_status, StatusCode::OK, "start response: {start_body}");

    let challenge_id = start_body["challenge_id"].as_str().unwrap();
    let challenge_b64 = start_body["public_key_options"]["challenge"]
        .as_str()
        .unwrap();
    let credential_json = authenticator.registration_response_json(challenge_b64);

    let (finish_status, _, finish_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/finish",
            json!({
                "challenge_id": challenge_id,
                "credential": credential_json,
            }),
            session_id,
            Some(access_token),
        ),
    )
    .await;
    assert_eq!(
        finish_status,
        StatusCode::OK,
        "finish response: {finish_body}"
    );
    finish_body
}

async fn spawn_always_enabled_passkey_flags_server() -> String {
    use axum::{extract::Path, routing::get, Json, Router};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = Router::new().route(
        "/v1/users/:user_uuid/flags",
        get(|Path(user_uuid): Path<Uuid>| async move {
            Json(json!({
                "user_uuid": user_uuid,
                "flags": {
                    (crate::os_flags::PASSKEY_FIRST_ENROLLMENT_FLAG_KEY): true
                }
            }))
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("http://{addr}")
}

/// Builds a Local-mode `AppState` wired to a loopback mock `os-flags` server
/// returning `passkey_first_enrollment = true` so existing passkey lifecycle
/// tests exercise the real `OsFlagsClient` path while `build_local_test_app_state`
/// remains fail-closed by default.
async fn build_passkey_test_app_state(database_url: String) -> AppState {
    let flags_url = spawn_always_enabled_passkey_flags_server().await;
    let db = setup_test_db(database_url);
    AppStateBuilder::default()
        .app_mode(AppMode::Local)
        .db(db)
        .enclave_key([42u8; 32].to_vec())
        .aws_credential_manager(Arc::new(RwLock::new(None)))
        .openai_api_base("http://localhost:9".to_string())
        .tinfoil_api_base("http://localhost:9".to_string())
        .jwt_secret([24u8; 32].to_vec())
        .os_flags_base_url(Some(flags_url))
        .build()
        .await
        .expect("local passkey test app state should build")
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_register_and_login_v2_round_trip_es256_and_es384() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());

    // ES256 supplies mixed browser hints. ES384 omits the optional field.
    for (curve, expected_alg, hints, expected_transports) in [
        (
            SoftwareCurve::P256,
            "es256",
            Some(json!([
                "usb",
                "internal",
                "usb",
                "hybrid",
                "future",
                "x".repeat(1024),
                "internal"
            ])),
            vec!["usb", "internal", "hybrid"],
        ),
        (SoftwareCurve::P384, "es384", None, vec![]),
    ] {
        let marker = Uuid::new_v4();
        let email = format!("passkey-rt-{expected_alg}-{marker}@example.com");
        let password = test_credential(&format!("passkey-rt-{expected_alg}"));
        let user = app_state
            .register_user(RegisterCredentials {
                name: Some("Passkey Tester".to_owned()),
                email: Some(email.clone()),
                password: password.to_owned(),
                client_id: project.client_id,
            })
            .await
            .expect("user should register");

        // Non-2FA login/v2 returns authenticated immediately.
        let non_2fa_session = SessionId::from_bytes([0x10; 16]);
        let (status, _, login_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login/v2",
                json!({
                    "email": email,
                    "password": password,
                    "client_id": project.client_id,
                }),
                non_2fa_session,
                None,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(login_body["status"], "authenticated");
        let initial_access_token = login_body["access_token"].as_str().unwrap().to_owned();

        // Record original plaintext seed to verify the composite wrap
        // opens the exact same seed before and after enrollment.
        let (initial_claims, _) =
            validate_token_with_iat(&initial_access_token, &app_state, TRANSPORT_V2_USER_ACCESS)
                .unwrap();
        let initial_ctx = AuthContext::from_claims(&initial_claims).unwrap();
        let original_seed = app_state
            .decrypt_seed_for_auth_context(&user, &initial_ctx)
            .unwrap();
        let initial_user_sid =
            Uuid::parse_str(initial_claims.session_id.as_deref().unwrap()).unwrap();

        // Also create a second active user session AND a managed_work_host
        // session to prove 1st-passkey enrollment revokes all other sessions.
        let (other_user_sid, _, _) = issue_durable_user_tokens(
            &user,
            &initial_ctx,
            &app_state,
            Some("maple-desktop".to_owned()),
            UserSessionIssuanceGuard::None,
        )
        .unwrap();

        let host_sid = Uuid::new_v4();
        let host_key_hex = hex::encode(
            ed25519_dalek::SigningKey::from_bytes(&[0x44u8; 32])
                .verifying_key()
                .as_bytes(),
        );
        let now = Utc::now().timestamp();
        let host_record = new_managed_host_session_record(
            host_sid,
            user.uuid,
            user.project_id,
            app_state.app_mode.to_string(),
            HostProofAlgorithm::Ed25519,
            host_key_hex.clone(),
            Uuid::new_v4(),
            Some("Work Host".to_owned()),
            now,
        );
        let host_binding = SessionBinding {
            session_id: host_sid,
            user_id: user.uuid,
            project_id: user.project_id,
            deployment: &app_state.app_mode.to_string(),
            category: SessionCategory::ManagedWorkHost,
        };
        let host_ct = host_binding
            .seal(&app_state.enclave_key, &host_record)
            .unwrap();
        let host_row = NewAuthSessionRow::from_sealed(&host_record, host_ct).unwrap();
        {
            let conn = &mut app_state.db.get_pool().get().unwrap();
            diesel::insert_into(crate::models::schema::auth_sessions::table)
                .values(&host_row)
                .execute(conn)
                .unwrap();
        }

        // Start registration and inspect advertised WebAuthn options.
        let reg_session = SessionId::from_bytes([0x11; 16]);
        let (start_status, _, start_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({
                    "current_password": password,
                    "label": "  MacBook Touch ID  ",
                }),
                reg_session,
                Some(&initial_access_token),
            ),
        )
        .await;
        assert_eq!(start_status, StatusCode::OK, "start: {start_body}");
        let algs: Vec<i64> = start_body["public_key_options"]["pubKeyCredParams"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["alg"].as_i64().unwrap())
            .collect();
        assert_eq!(algs, vec![-35, -7, -257]);
        assert_eq!(start_body["public_key_options"]["attestation"], "none");
        assert_eq!(
            start_body["public_key_options"]["authenticatorSelection"]["userVerification"],
            "preferred"
        );
        assert_eq!(
            start_body["public_key_options"]["user"]["id"].as_str(),
            Some(URL_SAFE_NO_PAD.encode(user.uuid.as_bytes()).as_str())
        );

        // Finish registration with a real software authenticator.
        let mut authenticator =
            SoftwareAuthenticator::new(curve, "localhost", "http://localhost:5173");
        let mut reg_cred = authenticator.registration_response_json(
            start_body["public_key_options"]["challenge"]
                .as_str()
                .unwrap(),
        );
        let response = reg_cred["response"].as_object_mut().unwrap();
        if let Some(hints) = hints {
            response.insert("transports".into(), hints);
        } else {
            response.remove("transports");
        }
        let (finish_status, _, finish_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/finish",
                json!({
                    "challenge_id": start_body["challenge_id"].as_str().unwrap(),
                    "credential": reg_cred,
                }),
                reg_session,
                Some(&initial_access_token),
            ),
        )
        .await;
        assert_eq!(finish_status, StatusCode::OK, "finish: {finish_body}");
        assert_eq!(finish_body["passkey"]["label"], "MacBook Touch ID");
        assert_eq!(finish_body["passkey"]["cose_alg"], expected_alg);
        assert_eq!(
            finish_body["passkey"]["transports"],
            json!(expected_transports)
        );
        assert_eq!(finish_body["user_verified"], true);

        let enrolled_passkey_id =
            Uuid::parse_str(finish_body["passkey"]["id"].as_str().unwrap()).unwrap();
        let reg_access_token = finish_body["access_token"].as_str().unwrap();

        // Verify stored public_key_data matches canonical_public_key_bytes.
        let stored_passkeys = app_state.db.get_user_passkeys_for_user(user.uuid).unwrap();
        assert_eq!(stored_passkeys.len(), 1);
        assert_eq!(
            stored_passkeys[0].transports,
            expected_transports
                .iter()
                .map(|name| Some(name.to_string()))
                .collect::<Vec<_>>()
        );
        let expected_canonical =
            canonical_public_key_bytes(&authenticator.expected_cose_key()).unwrap();
        assert_eq!(stored_passkeys[0].public_key_data, expected_canonical);
        assert_eq!(
            cose_key_from_canonical_public_key(&stored_passkeys[0].public_key_data).unwrap(),
            authenticator.expected_cose_key()
        );

        // Standalone password wrap was deleted and replaced by 1 composite wrap.
        assert!(app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(user.uuid, CredentialKind::Password.as_str())
            .unwrap()
            .is_empty());
        assert_eq!(
            app_state
                .db
                .get_user_seed_wrappings_for_user_and_kind(
                    user.uuid,
                    CredentialKind::PasswordPasskey.as_str()
                )
                .unwrap()
                .len(),
            1
        );

        // Legacy tokens cutoff bumped.
        let reloaded_user = app_state.db.get_user_by_uuid(user.uuid).unwrap();
        assert!(reloaded_user.legacy_tokens_revoked_before.is_some());

        // Verify fresh PasswordPasskey token opens the exact original seed
        // and records passkey_id on its AuthSessionRecord.
        let (reg_claims, _) =
            validate_token_with_iat(reg_access_token, &app_state, TRANSPORT_V2_USER_ACCESS)
                .unwrap();
        let reg_ctx = AuthContext::from_claims(&reg_claims).unwrap();
        assert_eq!(reg_ctx.method, AuthMethod::PasswordPasskey);
        assert_eq!(
            app_state
                .decrypt_seed_for_auth_context(&reloaded_user, &reg_ctx)
                .unwrap(),
            original_seed
        );
        let new_reg_sid = Uuid::parse_str(reg_claims.session_id.as_deref().unwrap()).unwrap();

        // All prior user and managed_work_host sessions are revoked with
        // RevocationReason::PasskeyEnrolled; only the new session is active.
        let deployment = app_state.app_mode.to_string();
        {
            let conn = &mut app_state.db.get_pool().get().unwrap();
            for (sid, category, expected_revoked) in [
                (initial_user_sid, SessionCategory::User, true),
                (other_user_sid, SessionCategory::User, true),
                (host_sid, SessionCategory::ManagedWorkHost, true),
                (new_reg_sid, SessionCategory::User, false),
            ] {
                let row = AuthSessionRow::get(conn, sid).unwrap().unwrap();
                let binding = SessionBinding {
                    session_id: sid,
                    user_id: user.uuid,
                    project_id: user.project_id,
                    deployment: &deployment,
                    category,
                };
                let record = binding
                    .open(&app_state.enclave_key, &row.ciphertext)
                    .unwrap();
                if expected_revoked {
                    assert_eq!(
                        record.revocation_reason,
                        Some(RevocationReason::PasskeyEnrolled),
                        "session {sid} should be revoked with PasskeyEnrolled"
                    );
                } else {
                    assert!(record.revoked_at.is_none());
                    assert_eq!(record.passkey_id, Some(enrolled_passkey_id));
                }
            }
        }

        // Two-step /login/v2 -> /login/v2/passkey/finish round trip.
        let login_session = SessionId::from_bytes([0x12; 16]);
        let (step1_status, _, step1_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login/v2",
                json!({
                    "email": email,
                    "password": password,
                    "client_id": project.client_id,
                }),
                login_session,
                None,
            ),
        )
        .await;
        assert_eq!(step1_status, StatusCode::OK, "login/v2: {step1_body}");
        assert_eq!(step1_body["status"], "passkey_required");
        let allowed = &step1_body["public_key_options"]["allowCredentials"][0];
        assert_eq!(
            allowed["id"],
            URL_SAFE_NO_PAD.encode(&authenticator.credential_id)
        );
        if expected_transports.is_empty() {
            assert!(allowed.get("transports").is_none());
        } else {
            assert_eq!(allowed["transports"], json!(expected_transports));
        }

        authenticator.sign_count = 3;
        authenticator.backup_state = true;
        authenticator.user_verified = false; // UP=1, UV=0 still verifies under UV=preferred
        let assertion_json = authenticator.assertion_response_json(
            step1_body["public_key_options"]["challenge"]
                .as_str()
                .unwrap(),
            Some(user.uuid.as_bytes()),
        );

        let (step2_status, _, step2_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login/v2/passkey/finish",
                json!({
                    "challenge_id": step1_body["challenge_id"].as_str().unwrap(),
                    "credential": assertion_json,
                }),
                login_session,
                None,
            ),
        )
        .await;
        assert_eq!(
            step2_status,
            StatusCode::OK,
            "login/v2/passkey/finish: {step2_body}"
        );
        let login_access_token = step2_body["access_token"].as_str().unwrap();
        let (login_claims, _) =
            validate_token_with_iat(login_access_token, &app_state, TRANSPORT_V2_USER_ACCESS)
                .unwrap();
        let login_ctx = AuthContext::from_claims(&login_claims).unwrap();
        assert_eq!(login_ctx.method, AuthMethod::PasswordPasskey);
        assert_eq!(
            app_state
                .decrypt_seed_for_auth_context(&reloaded_user, &login_ctx)
                .unwrap(),
            original_seed
        );

        // Durable session from /login/v2/passkey/finish records passkey_id.
        let login_sid = Uuid::parse_str(login_claims.session_id.as_deref().unwrap()).unwrap();
        {
            let conn = &mut app_state.db.get_pool().get().unwrap();
            let row = AuthSessionRow::get(conn, login_sid).unwrap().unwrap();
            let binding = SessionBinding {
                session_id: login_sid,
                user_id: user.uuid,
                project_id: user.project_id,
                deployment: &deployment,
                category: SessionCategory::User,
            };
            let record = binding
                .open(&app_state.enclave_key, &row.ciphertext)
                .unwrap();
            assert_eq!(record.passkey_id, Some(enrolled_passkey_id));
        }

        // Metadata updated after AEAD verify.
        let updated_passkey = app_state
            .db
            .get_user_passkey_by_id(user.uuid, enrolled_passkey_id)
            .unwrap()
            .unwrap();
        assert_eq!(updated_passkey.sign_count, 3);
        assert!(updated_passkey.backup_state);
        assert!(updated_passkey.last_used_at.is_some());

        let _ = app_state.db.delete_user(&user);
    }
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_legacy_login_returns_401_on_wrong_password_and_403_on_correct_password() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();
    let email = format!("passkey-legacy-{marker}@example.com");
    let password = test_credential("passkey-legacy-login");

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("Legacy Login Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let auth = app_state
        .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let token = durable_access_token(&user, &auth.auth_context, &app_state);

    let authenticator =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    enroll_first_passkey(
        &app,
        &token,
        password,
        "My Key",
        SessionId::from_bytes([0x21; 16]),
        &authenticator,
    )
    .await;

    // Wrong password returns 401 (matching missing/non-2FA accounts).
    let (wrong_status, wrong_headers, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login",
            json!({
                "email": email,
                "password": "definitely-not-the-password",
                "client_id": project.client_id,
            }),
            SessionId::from_bytes([0x22; 16]),
            None,
        ),
    )
    .await;
    assert_eq!(wrong_status, StatusCode::UNAUTHORIZED);
    assert!(wrong_headers.get(crate::ERROR_CODE_HEADER).is_none());

    // Wrong password on /login/v2 also returns 401.
    let (wrong_v2_status, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2",
            json!({
                "email": email,
                "password": "definitely-not-the-password",
                "client_id": project.client_id,
            }),
            SessionId::from_bytes([0x23; 16]),
            None,
        ),
    )
    .await;
    assert_eq!(wrong_v2_status, StatusCode::UNAUTHORIZED);

    // Correct password on legacy /login returns 403 passkey_2fa_required.
    let (legacy_status, legacy_headers, legacy_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login",
            json!({
                "email": email,
                "password": password,
                "client_id": project.client_id,
            }),
            SessionId::from_bytes([0x24; 16]),
            None,
        ),
    )
    .await;
    assert_eq!(legacy_status, StatusCode::FORBIDDEN);
    assert_eq!(
        legacy_headers
            .get(crate::ERROR_CODE_HEADER)
            .and_then(|v| v.to_str().ok()),
        Some("passkey_2fa_required")
    );
    assert_eq!(legacy_body["error"], "passkey_2fa_required");
    assert!(legacy_body["message"]
        .as_str()
        .is_some_and(|m| !m.is_empty()));

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_ceremony_rejects_replay_wrong_session_origin_up_zero_counter_and_backup_eligible_flip(
) {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();
    let email = format!("passkey-reject-{marker}@example.com");
    let password = test_credential("passkey-reject");

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("Reject Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let auth = app_state
        .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let token = durable_access_token(&user, &auth.auth_context, &app_state);

    // 1. Register start on session A; wrong session B rejected without consuming.
    let reg_session_a = SessionId::from_bytes([0x31; 16]);
    let reg_session_b = SessionId::from_bytes([0x32; 16]);
    let (status, _, start_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({ "current_password": password, "label": "Primary" }),
            reg_session_a,
            Some(&token),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let reg_challenge_id = start_body["challenge_id"].as_str().unwrap().to_owned();
    let reg_challenge_b64 = start_body["public_key_options"]["challenge"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut authenticator =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    authenticator.backup_eligible = false;
    authenticator.sign_count = 5;

    let valid_reg_cred = authenticator.registration_response_json(&reg_challenge_b64);
    let (wrong_sess_status, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/finish",
            json!({ "challenge_id": reg_challenge_id, "credential": valid_reg_cred }),
            reg_session_b,
            Some(&token),
        ),
    )
    .await;
    assert_eq!(wrong_sess_status, StatusCode::BAD_REQUEST);

    // Legitimate session A still succeeds, and replaying the same challenge fails.
    let (ok_reg_status, _, finish_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/finish",
            json!({ "challenge_id": reg_challenge_id, "credential": valid_reg_cred }),
            reg_session_a,
            Some(&token),
        ),
    )
    .await;
    assert_eq!(ok_reg_status, StatusCode::OK);
    let passkey_id = Uuid::parse_str(finish_body["passkey"]["id"].as_str().unwrap()).unwrap();
    let new_passkey_token = finish_body["access_token"].as_str().unwrap();

    // The old Password token is immediately invalid (standalone wrap deleted +
    // session revoked), and replaying the challenge even with the fresh
    // PasswordPasskey token is rejected as already consumed.
    let (old_token_replay_status, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/finish",
            json!({ "challenge_id": reg_challenge_id, "credential": valid_reg_cred }),
            reg_session_a,
            Some(&token),
        ),
    )
    .await;
    assert_eq!(old_token_replay_status, StatusCode::UNAUTHORIZED);

    let (replay_reg_status, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/finish",
            json!({ "challenge_id": reg_challenge_id, "credential": valid_reg_cred }),
            reg_session_a,
            Some(new_passkey_token),
        ),
    )
    .await;
    assert_eq!(replay_reg_status, StatusCode::BAD_REQUEST);

    // Helper to start a fresh /login/v2 challenge.
    let start_login = |session: SessionId| {
        let app = app.clone();
        let email = email.clone();
        async move {
            let (st, _, body) = send_json(
                app,
                v2_request(
                    "POST",
                    "/login/v2",
                    json!({
                        "email": email,
                        "password": password,
                        "client_id": project.client_id,
                    }),
                    session,
                    None,
                ),
            )
            .await;
            assert_eq!(st, StatusCode::OK);
            (
                body["challenge_id"].as_str().unwrap().to_owned(),
                body["public_key_options"]["challenge"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        }
    };

    // 2. Wrong TransportSession rejected on /login/v2/passkey/finish, then
    // legitimate session succeeds and replay fails.
    let login_a = SessionId::from_bytes([0x33; 16]);
    let login_b = SessionId::from_bytes([0x34; 16]);
    let (cid, chal) = start_login(login_a).await;
    authenticator.sign_count = 6;
    let assertion = authenticator.assertion_response_json(&chal, None);
    let (wrong_sess, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2/passkey/finish",
            json!({ "challenge_id": cid, "credential": assertion }),
            login_b,
            None,
        ),
    )
    .await;
    assert_eq!(wrong_sess, StatusCode::UNAUTHORIZED);

    let (ok_login, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2/passkey/finish",
            json!({ "challenge_id": cid, "credential": assertion }),
            login_a,
            None,
        ),
    )
    .await;
    assert_eq!(ok_login, StatusCode::OK);

    let (replay_login, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2/passkey/finish",
            json!({ "challenge_id": cid, "credential": assertion }),
            login_a,
            None,
        ),
    )
    .await;
    assert_eq!(replay_login, StatusCode::UNAUTHORIZED);

    // 3. Wrong origin rejected.
    let (cid, chal) = start_login(login_a).await;
    authenticator.sign_count = 7;
    authenticator.origin = "http://localhost:9999".to_owned();
    let bad_origin = authenticator.assertion_response_json(&chal, None);
    authenticator.origin = "http://localhost:5173".to_owned();
    let (st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2/passkey/finish",
            json!({ "challenge_id": cid, "credential": bad_origin }),
            login_a,
            None,
        ),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 4. UP = 0 rejected.
    let (cid, chal) = start_login(login_a).await;
    authenticator.user_present = false;
    let up_zero = authenticator.assertion_response_json(&chal, None);
    authenticator.user_present = true;
    let (st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2/passkey/finish",
            json!({ "challenge_id": cid, "credential": up_zero }),
            login_a,
            None,
        ),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 5. sign_count downgrade (stored=6; asserted=6, 4, or a reset to 0)
    //    is rejected.
    for bad_count in [6u32, 4u32, 0u32] {
        let (cid, chal) = start_login(login_a).await;
        authenticator.sign_count = bad_count;
        let bad_counter = authenticator.assertion_response_json(&chal, None);
        let (st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login/v2/passkey/finish",
                json!({ "challenge_id": cid, "credential": bad_counter }),
                login_a,
                None,
            ),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }

    // 6. backup_eligible change (false -> true) rejected.
    let (cid, chal) = start_login(login_a).await;
    authenticator.sign_count = 8;
    authenticator.backup_eligible = true;
    let flipped_be = authenticator.assertion_response_json(&chal, None);
    authenticator.backup_eligible = false;
    let (st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2/passkey/finish",
            json!({ "challenge_id": cid, "credential": flipped_be }),
            login_a,
            None,
        ),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 7. Corrupted password_passkey AEAD ciphertext rejects login BEFORE
    // updating sign_count (remains 6, not 9).
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        let wraps = app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(
                user.uuid,
                CredentialKind::PasswordPasskey.as_str(),
            )
            .unwrap();
        let mut corrupted = wraps[0].seed_enc.clone();
        let last = corrupted.len() - 1;
        corrupted[last] ^= 0xFF;
        diesel::update(user_seed_wrappings::table.find(wraps[0].id))
            .set(user_seed_wrappings::seed_enc.eq(corrupted))
            .execute(conn)
            .unwrap();
    }
    let (cid, chal) = start_login(login_a).await;
    authenticator.sign_count = 9;
    let valid_assertion = authenticator.assertion_response_json(&chal, None);
    let (tampered_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2/passkey/finish",
            json!({ "challenge_id": cid, "credential": valid_assertion }),
            login_a,
            None,
        ),
    )
    .await;
    assert_eq!(tampered_st, StatusCode::UNAUTHORIZED);
    let after = app_state
        .db
        .get_user_passkey_by_id(user.uuid, passkey_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        after.sign_count, 6,
        "sign_count must not advance when AEAD seed-wrap verification fails"
    );

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_mixed_state_fails_closed_on_login_and_login_v2() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();
    let email = format!("passkey-mixed-{marker}@example.com");
    let password = test_credential("passkey-mixed");

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("Mixed State Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let original_password_wrap = app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(user.uuid, CredentialKind::Password.as_str())
        .unwrap()
        .pop()
        .unwrap();
    let auth = app_state
        .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let token = durable_access_token(&user, &auth.auth_context, &app_state);

    let authenticator =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    enroll_first_passkey(
        &app,
        &token,
        password,
        "Mixed Key",
        SessionId::from_bytes([0x41; 16]),
        &authenticator,
    )
    .await;

    // Re-inject the deleted standalone password wrap (DB attacker replay).
    app_state
        .db
        .create_user_seed_wrapping(NewUserSeedWrapping::new(
            user.uuid,
            CredentialKind::Password.as_str(),
            original_password_wrap.credential_lookup_hash,
            original_password_wrap.wrapping_version,
            original_password_wrap.seed_enc,
        ))
        .unwrap();

    // Wrong password still returns 401 (parity preserved).
    for path in ["/login", "/login/v2"] {
        let (st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                path,
                json!({
                    "email": email,
                    "password": "wrong-password",
                    "client_id": project.client_id,
                }),
                SessionId::from_bytes([0x42; 16]),
                None,
            ),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "{path} wrong password");
    }

    // Correct password fails closed on both /login and /login/v2.
    for path in ["/login", "/login/v2"] {
        let (st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                path,
                json!({
                    "email": email,
                    "password": password,
                    "client_id": project.client_id,
                }),
                SessionId::from_bytes([0x43; 16]),
                None,
            ),
        )
        .await;
        assert_eq!(
            st,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{path} must fail closed on mixed state"
        );
    }

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_enrollment_rejects_oauth_guest_second_passkey_and_managed_host_tokens() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();

    // 1. OAuth-only account is rejected.
    let oauth_user = create_oauth_wrapped_user(
        &app_state,
        project.id,
        format!("passkey-oauth-only-{marker}@example.com"),
        "google",
        format!("google-sub-pk-{marker}"),
    )
    .await;
    let oauth_ctx = app_state
        .oauth_auth_context_for_user(&oauth_user, "google", &format!("google-sub-pk-{marker}"))
        .unwrap();
    let oauth_token = durable_access_token(&oauth_user, &oauth_ctx, &app_state);
    let (oauth_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({ "current_password": "irrelevant", "label": "Key" }),
            SessionId::from_bytes([0x51; 16]),
            Some(&oauth_token),
        ),
    )
    .await;
    assert_eq!(oauth_st, StatusCode::BAD_REQUEST);

    // 2. Hybrid account (password user with a user_oauth_connections row) is rejected.
    let hybrid_email = format!("passkey-hybrid-{marker}@example.com");
    let hybrid_pw = test_credential("passkey-hybrid");
    let hybrid_user = app_state
        .register_user(RegisterCredentials {
            name: Some("Hybrid".to_owned()),
            email: Some(hybrid_email.clone()),
            password: hybrid_pw.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let google = app_state
        .db
        .get_oauth_provider_by_name("google")
        .unwrap()
        .unwrap();
    app_state
        .db
        .create_user_oauth_connection(NewUserOAuthConnection {
            user_id: hybrid_user.uuid,
            provider_id: google.id,
            provider_user_id: format!("hybrid-sub-{marker}"),
            access_token_enc: Vec::new(),
            refresh_token_enc: None,
            expires_at: None,
        })
        .unwrap();
    let hybrid_auth = app_state
        .authenticate_user(Some(hybrid_email), None, hybrid_pw.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let hybrid_token = durable_access_token(&hybrid_user, &hybrid_auth.auth_context, &app_state);
    let (hybrid_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({ "current_password": hybrid_pw, "label": "Key" }),
            SessionId::from_bytes([0x52; 16]),
            Some(&hybrid_token),
        ),
    )
    .await;
    assert_eq!(hybrid_st, StatusCode::BAD_REQUEST);

    // 3. Guest account is rejected.
    let guest_pw = test_credential("passkey-guest");
    let guest_user = app_state
        .register_user(RegisterCredentials {
            name: None,
            email: None,
            password: guest_pw.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let guest_auth = app_state
        .authenticate_user(None, Some(guest_user.uuid), guest_pw.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let guest_token = durable_access_token(&guest_user, &guest_auth.auth_context, &app_state);
    let (guest_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({ "current_password": guest_pw, "label": "Key" }),
            SessionId::from_bytes([0x53; 16]),
            Some(&guest_token),
        ),
    )
    .await;
    assert_eq!(guest_st, StatusCode::BAD_REQUEST);

    // 4. Managed work host token is rejected by user-only validate_jwt
    // (never mounted in host_safe_router).
    let host_pub_hex = hex::encode(
        ed25519_dalek::SigningKey::from_bytes(&[0x77u8; 32])
            .verifying_key()
            .as_bytes(),
    );
    let host_token = NewToken::new_for_managed_host(
        &hybrid_user,
        TRANSPORT_V2_MANAGED_HOST_ACCESS,
        Uuid::new_v4(),
        Uuid::new_v4(),
        HostProofAlgorithm::Ed25519,
        &host_pub_hex,
        Utc::now() + chrono::Duration::minutes(10),
        &app_state,
    )
    .unwrap()
    .token;
    let (host_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({ "current_password": hybrid_pw, "label": "Key" }),
            SessionId::from_bytes([0x54; 16]),
            Some(&host_token),
        ),
    )
    .await;
    assert_eq!(host_st, StatusCode::UNAUTHORIZED);

    // 5. An account that already has a passkey is rejected from the
    // first-passkey enrollment path; additional passkeys enroll through the
    // step-up-protected route instead.
    let enrolled_email = format!("passkey-second-{marker}@example.com");
    let enrolled_pw = test_credential("passkey-second");
    let enrolled_user = app_state
        .register_user(RegisterCredentials {
            name: Some("Second Passkey".to_owned()),
            email: Some(enrolled_email.clone()),
            password: enrolled_pw.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let enrolled_auth = app_state
        .authenticate_user(
            Some(enrolled_email),
            None,
            enrolled_pw.to_owned(),
            project.id,
        )
        .await
        .unwrap()
        .unwrap();
    let enrolled_token =
        durable_access_token(&enrolled_user, &enrolled_auth.auth_context, &app_state);
    let second_auth =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enrolled_resp = enroll_first_passkey(
        &app,
        &enrolled_token,
        enrolled_pw,
        "First Key",
        SessionId::from_bytes([0x55; 16]),
        &second_auth,
    )
    .await;
    let passkey_token = enrolled_resp["access_token"].as_str().unwrap();
    let (second_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({ "current_password": enrolled_pw, "label": "Second Key" }),
            SessionId::from_bytes([0x56; 16]),
            Some(passkey_token),
        ),
    )
    .await;
    assert_eq!(second_st, StatusCode::BAD_REQUEST);

    let _ = app_state.db.delete_user(&oauth_user);
    let _ = app_state.db.delete_user(&hybrid_user);
    let _ = app_state.db.delete_user(&guest_user);
    let _ = app_state.db.delete_user(&enrolled_user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_001_down_migration_guard_refuses_rollback_with_passkey_or_wrap() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_passkey_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    // The EIF build compiles ignored tests without packaging Diesel migrations.
    let down_sql = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("migrations/2026-12-21-120000_passkey_2fa_core/down.sql"),
    )
    .expect("read passkey rollback migration");
    let user = app_state
        .db
        .create_user(NewUser::new(
            Some(format!("down-guard-{}@example.com", Uuid::new_v4())),
            None,
            project.id,
        ))
        .unwrap();

    let conn = &mut app_state.db.get_pool().get().unwrap();

    // Roll back inside an outer transaction so the test database schema is
    // never altered even if the guard ever broke. Assert RollbackTransaction
    // explicitly so an early `?` error inside the closure can never pass silently.
    let outcome: Result<(), diesel::result::Error> = conn.transaction(|conn| {
        diesel::insert_into(user_passkeys::table)
            .values(new_test_passkey(user.uuid, project.id, "down-guard-row"))
            .execute(conn)?;

        let err = conn
            .transaction::<(), diesel::result::Error, _>(|sp| {
                sp.batch_execute(&down_sql)?;
                Ok(())
            })
            .expect_err("down.sql must refuse rollback when user_passkeys has rows");
        assert!(
            err.to_string().contains("user_passkeys contains rows"),
            "unexpected down.sql error: {err}"
        );

        diesel::delete(user_passkeys::table.filter(user_passkeys::user_id.eq(user.uuid)))
            .execute(conn)?;

        diesel::insert_into(user_seed_wrappings::table)
            .values(NewUserSeedWrapping::new(
                user.uuid,
                CredentialKind::PasswordPasskey.as_str(),
                vec![0x99; 32],
                SEED_WRAP_VERSION_V1,
                vec![0xAA; 64],
            ))
            .execute(conn)?;

        let err = conn
            .transaction::<(), diesel::result::Error, _>(|sp| {
                sp.batch_execute(&down_sql)?;
                Ok(())
            })
            .expect_err("down.sql must refuse rollback when password_passkey wraps exist");
        assert!(
            err.to_string()
                .contains("password_passkey seed wraps exist"),
            "unexpected down.sql error: {err}"
        );

        Err(diesel::result::Error::RollbackTransaction)
    });
    assert_intentional_rollback(outcome);

    let _ = app_state.db.delete_user(&user);
}

fn assert_intentional_rollback(outcome: Result<(), diesel::result::Error>) {
    assert!(
        matches!(outcome, Err(diesel::result::Error::RollbackTransaction)),
        "outer rollback-guard transaction must reach its intentional rollback, got: {outcome:?}"
    );
}

#[test]
fn rollback_guard_assertion_accepts_intentional_rollback_only() {
    assert_intentional_rollback(Err(diesel::result::Error::RollbackTransaction));
}

#[test]
#[should_panic(expected = "outer rollback-guard transaction must reach its intentional rollback")]
fn rollback_guard_assertion_detects_injected_early_error() {
    let early_err: Result<(), diesel::result::Error> = (|| {
        Err::<(), _>(diesel::result::Error::NotFound)?;
        Err(diesel::result::Error::RollbackTransaction)
    })();
    assert_intentional_rollback(early_err);
}

async fn complete_passkey_step_up(
    app: &axum::Router,
    access_token: &str,
    password: &str,
    action: &str,
    session_id: SessionId,
    user_id: Uuid,
    authenticator: &mut SoftwareAuthenticator,
) -> Value {
    let (start_status, _, start_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/start",
            json!({
                "action": action,
                "current_password": password,
            }),
            session_id,
            Some(access_token),
        ),
    )
    .await;
    assert_eq!(
        start_status,
        StatusCode::OK,
        "step-up start response: {start_body}"
    );

    let challenge_id = start_body["challenge_id"].as_str().unwrap();
    let challenge_b64 = start_body["public_key_options"]["challenge"]
        .as_str()
        .unwrap();
    authenticator.sign_count += 1;
    let assertion_json =
        authenticator.assertion_response_json(challenge_b64, Some(user_id.as_bytes()));

    let (finish_status, _, finish_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/finish",
            json!({
                "challenge_id": challenge_id,
                "credential": assertion_json,
            }),
            session_id,
            Some(access_token),
        ),
    )
    .await;
    assert_eq!(
        finish_status,
        StatusCode::OK,
        "step-up finish response: {finish_body}"
    );
    finish_body
}

#[allow(clippy::too_many_arguments)]
async fn enroll_additional_passkey(
    app: &axum::Router,
    access_token: &str,
    password: &str,
    label: &str,
    session_id: SessionId,
    user_id: Uuid,
    step_up_authenticator: &mut SoftwareAuthenticator,
    new_authenticator: &SoftwareAuthenticator,
) -> Value {
    let step_up = complete_passkey_step_up(
        app,
        access_token,
        password,
        "register_passkey",
        session_id,
        user_id,
        step_up_authenticator,
    )
    .await;
    let (start_status, _, start_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({
                "step_up_token": step_up["step_up_token"].as_str().unwrap(),
                "label": label,
            }),
            session_id,
            Some(access_token),
        ),
    )
    .await;
    assert_eq!(
        start_status,
        StatusCode::OK,
        "additional register start: {start_body}"
    );
    let reg_cred = new_authenticator.registration_response_json(
        start_body["public_key_options"]["challenge"]
            .as_str()
            .unwrap(),
    );
    let (finish_status, _, finish_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/finish",
            json!({
                "challenge_id": start_body["challenge_id"].as_str().unwrap(),
                "credential": reg_cred,
            }),
            session_id,
            Some(access_token),
        ),
    )
    .await;
    assert_eq!(
        finish_status,
        StatusCode::OK,
        "additional register finish: {finish_body}"
    );
    finish_body
}

async fn login_with_passkey(
    app: &axum::Router,
    email: &str,
    password: &str,
    client_id: Uuid,
    session_id: SessionId,
    user_id: Uuid,
    authenticator: &mut SoftwareAuthenticator,
) -> Value {
    let (step1_status, _, step1_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2",
            json!({
                "email": email,
                "password": password,
                "client_id": client_id,
            }),
            session_id,
            None,
        ),
    )
    .await;
    assert_eq!(step1_status, StatusCode::OK, "login/v2: {step1_body}");
    assert_eq!(step1_body["status"], "passkey_required");

    authenticator.sign_count += 1;
    let assertion = authenticator.assertion_response_json(
        step1_body["public_key_options"]["challenge"]
            .as_str()
            .unwrap(),
        Some(user_id.as_bytes()),
    );
    let (step2_status, _, step2_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2/passkey/finish",
            json!({
                "challenge_id": step1_body["challenge_id"].as_str().unwrap(),
                "credential": assertion,
            }),
            session_id,
            None,
        ),
    )
    .await;
    assert_eq!(
        step2_status,
        StatusCode::OK,
        "login/v2/passkey/finish: {step2_body}"
    );
    step2_body
}

fn insert_test_managed_host_session(app_state: &AppState, user: &User, seed_byte: u8) -> Uuid {
    let host_sid = Uuid::new_v4();
    let host_key_hex = hex::encode(
        ed25519_dalek::SigningKey::from_bytes(&[seed_byte; 32])
            .verifying_key()
            .as_bytes(),
    );
    let now = Utc::now().timestamp();
    let host_record = new_managed_host_session_record(
        host_sid,
        user.uuid,
        user.project_id,
        app_state.app_mode.to_string(),
        HostProofAlgorithm::Ed25519,
        host_key_hex,
        Uuid::new_v4(),
        Some("Work Host".to_owned()),
        now,
    );
    let host_binding = SessionBinding {
        session_id: host_sid,
        user_id: user.uuid,
        project_id: user.project_id,
        deployment: &app_state.app_mode.to_string(),
        category: SessionCategory::ManagedWorkHost,
    };
    let host_ct = host_binding
        .seal(&app_state.enclave_key, &host_record)
        .unwrap();
    let host_row = NewAuthSessionRow::from_sealed(&host_record, host_ct).unwrap();
    let conn = &mut app_state.db.get_pool().get().unwrap();
    diesel::insert_into(crate::models::schema::auth_sessions::table)
        .values(&host_row)
        .execute(conn)
        .unwrap();
    host_sid
}

fn read_session_record(
    app_state: &AppState,
    user: &User,
    session_id: Uuid,
    category: SessionCategory,
) -> crate::auth_sessions::AuthSessionRecord {
    let deployment = app_state.app_mode.to_string();
    let conn = &mut app_state.db.get_pool().get().unwrap();
    let row = AuthSessionRow::get(conn, session_id).unwrap().unwrap();
    let binding = SessionBinding {
        session_id,
        user_id: user.uuid,
        project_id: user.project_id,
        deployment: &deployment,
        category,
    };
    binding
        .open(&app_state.enclave_key, &row.ciphertext)
        .unwrap()
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_step_up_token_rejects_replay_wrong_action_wrong_session_wrong_user_and_password_change(
) {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();

    // Register Alice and enroll her first passkey.
    let alice_email = format!("stepup-alice-{marker}@example.com");
    let alice_pw = test_credential("stepup-alice");
    let alice = app_state
        .register_user(RegisterCredentials {
            name: Some("Alice".to_owned()),
            email: Some(alice_email.clone()),
            password: alice_pw.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let alice_auth = app_state
        .authenticate_user(Some(alice_email), None, alice_pw.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let alice_initial_token = durable_access_token(&alice, &alice_auth.auth_context, &app_state);

    let mut alice_key =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let alice_enrolled = enroll_first_passkey(
        &app,
        &alice_initial_token,
        alice_pw,
        "Alice Key",
        SessionId::from_bytes([0x61; 16]),
        &alice_key,
    )
    .await;
    let alice_pk_id = Uuid::parse_str(alice_enrolled["passkey"]["id"].as_str().unwrap()).unwrap();
    let alice_token = alice_enrolled["access_token"].as_str().unwrap().to_owned();

    // Register Bob and enroll his first passkey for cross-user binding checks.
    let bob_email = format!("stepup-bob-{marker}@example.com");
    let bob_pw = test_credential("stepup-bob");
    let bob = app_state
        .register_user(RegisterCredentials {
            name: Some("Bob".to_owned()),
            email: Some(bob_email.clone()),
            password: bob_pw.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let bob_auth = app_state
        .authenticate_user(Some(bob_email), None, bob_pw.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let bob_initial_token = durable_access_token(&bob, &bob_auth.auth_context, &app_state);
    let bob_key =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let bob_enrolled = enroll_first_passkey(
        &app,
        &bob_initial_token,
        bob_pw,
        "Bob Key",
        SessionId::from_bytes([0x62; 16]),
        &bob_key,
    )
    .await;
    let bob_token = bob_enrolled["access_token"].as_str().unwrap().to_owned();

    // Wrong password on step-up start returns 401.
    let session_a = SessionId::from_bytes([0x63; 16]);
    let session_b = SessionId::from_bytes([0x64; 16]);
    let (wrong_pw_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/start",
            json!({ "action": "register_passkey", "current_password": "wrong-password" }),
            session_a,
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(wrong_pw_st, StatusCode::UNAUTHORIZED);

    // Start step-up on session A; wrong session B on finish is rejected without
    // consuming the challenge.
    let (start_st, _, start_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/start",
            json!({ "action": "register_passkey", "current_password": alice_pw }),
            session_a,
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(start_st, StatusCode::OK);
    let challenge_id = start_body["challenge_id"].as_str().unwrap().to_owned();
    let challenge_b64 = start_body["public_key_options"]["challenge"]
        .as_str()
        .unwrap()
        .to_owned();
    alice_key.sign_count = 4;
    alice_key.backup_state = true;
    let assertion = alice_key.assertion_response_json(&challenge_b64, Some(alice.uuid.as_bytes()));

    let (wrong_sess_finish_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/finish",
            json!({ "challenge_id": challenge_id, "credential": assertion }),
            session_b,
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(wrong_sess_finish_st, StatusCode::BAD_REQUEST);

    // Finish succeeds on session A and updates passkey metadata.
    let (finish_st, _, finish_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/finish",
            json!({ "challenge_id": challenge_id, "credential": assertion }),
            session_a,
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(finish_st, StatusCode::OK, "finish: {finish_body}");
    assert_eq!(finish_body["action"], "register_passkey");
    assert_eq!(finish_body["passkey_id"], alice_pk_id.to_string());
    assert_eq!(finish_body["expires_in_seconds"], 120);
    let step_up_token = finish_body["step_up_token"].as_str().unwrap().to_owned();

    let updated_pk = app_state
        .db
        .get_user_passkey_by_id(alice.uuid, alice_pk_id)
        .unwrap()
        .unwrap();
    assert_eq!(updated_pk.sign_count, 4);
    assert!(updated_pk.backup_state);
    assert!(updated_pk.last_used_at.is_some());

    // Wrong action: using register_passkey token on DELETE fails with 401.
    let (wrong_action_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "DELETE",
            &format!("/protected/passkeys/{alice_pk_id}"),
            json!({ "step_up_token": step_up_token }),
            session_a,
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(wrong_action_st, StatusCode::UNAUTHORIZED);

    // Wrong TransportSession: fails with 401.
    let (wrong_sess_use_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({ "step_up_token": step_up_token, "label": "Second Key" }),
            session_b,
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(wrong_sess_use_st, StatusCode::UNAUTHORIZED);

    // Wrong user (Bob presenting Alice's token on the same session): fails with 401.
    let (wrong_user_use_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({ "step_up_token": step_up_token, "label": "Stolen Token" }),
            session_a,
            Some(&bob_token),
        ),
    )
    .await;
    assert_eq!(wrong_user_use_st, StatusCode::UNAUTHORIZED);

    // Valid owner consumes the single-use token; replay is rejected.
    let (valid_use_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({ "step_up_token": step_up_token, "label": "Second Key" }),
            session_a,
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(valid_use_st, StatusCode::OK);

    let (replay_use_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({ "step_up_token": step_up_token, "label": "Replay Key" }),
            session_a,
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(replay_use_st, StatusCode::UNAUTHORIZED);

    // Managed work host tokens are rejected on every passkey CRUD / step-up route.
    let host_pub_hex = hex::encode(
        ed25519_dalek::SigningKey::from_bytes(&[0x78u8; 32])
            .verifying_key()
            .as_bytes(),
    );
    let host_token = NewToken::new_for_managed_host(
        &alice,
        TRANSPORT_V2_MANAGED_HOST_ACCESS,
        Uuid::new_v4(),
        Uuid::new_v4(),
        HostProofAlgorithm::Ed25519,
        &host_pub_hex,
        Utc::now() + chrono::Duration::minutes(10),
        &app_state,
    )
    .unwrap()
    .token;
    for (method, path, body) in [
        ("GET", "/protected/passkeys".to_owned(), json!({})),
        (
            "POST",
            "/protected/passkeys/step-up/start".to_owned(),
            json!({ "action": "delete_passkey", "current_password": alice_pw }),
        ),
        (
            "PATCH",
            format!("/protected/passkeys/{alice_pk_id}"),
            json!({ "label": "Host Rename" }),
        ),
        (
            "DELETE",
            format!("/protected/passkeys/{alice_pk_id}"),
            json!({ "step_up_token": "anything" }),
        ),
    ] {
        let (host_st, _, _) = send_json(
            app.clone(),
            v2_request(method, &path, body, session_b, Some(&host_token)),
        )
        .await;
        assert_eq!(
            host_st,
            StatusCode::UNAUTHORIZED,
            "managed_work_host must be rejected on {method} {path}"
        );
    }

    // CAS rejection after users.password_enc changes.
    let delete_step_up = complete_passkey_step_up(
        &app,
        &alice_token,
        alice_pw,
        "delete_passkey",
        session_a,
        alice.uuid,
        &mut alice_key,
    )
    .await;
    let delete_token = delete_step_up["step_up_token"].as_str().unwrap();

    {
        use crate::models::schema::users;
        let conn = &mut app_state.db.get_pool().get().unwrap();
        let mut mutated_pw_enc = alice.password_enc.clone().unwrap();
        mutated_pw_enc[0] ^= 0xFF;
        diesel::update(users::table.filter(users::uuid.eq(alice.uuid)))
            .set(users::password_enc.eq(Some(mutated_pw_enc)))
            .execute(conn)
            .unwrap();
    }

    let (cas_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "DELETE",
            &format!("/protected/passkeys/{alice_pk_id}"),
            json!({ "step_up_token": delete_token }),
            session_a,
            Some(&alice_token),
        ),
    )
    .await;
    assert_eq!(cas_st, StatusCode::CONFLICT);
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(alice.uuid)
            .unwrap(),
        1
    );

    let _ = app_state.db.delete_user(&alice);
    let _ = app_state.db.delete_user(&bob);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_additional_enrollment_excludes_existing_keeps_sessions_and_caps_at_16() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();
    let email = format!("passkey-multi-{marker}@example.com");
    let password = test_credential("passkey-multi");

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("Multi Key Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let initial_auth = app_state
        .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let original_seed = app_state
        .decrypt_seed_for_auth_context(&user, &initial_auth.auth_context)
        .unwrap();
    let initial_token = durable_access_token(&user, &initial_auth.auth_context, &app_state);

    let mut key1 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let first_resp = enroll_first_passkey(
        &app,
        &initial_token,
        password,
        "Key 1",
        SessionId::from_bytes([0x71; 16]),
        &key1,
    )
    .await;
    let passkey_token = first_resp["access_token"].as_str().unwrap().to_owned();
    let (first_claims, _) =
        validate_token_with_iat(&passkey_token, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
    let first_sid = Uuid::parse_str(first_claims.session_id.as_deref().unwrap()).unwrap();
    let host_sid = insert_test_managed_host_session(&app_state, &user, 0x55);

    // Step up and enroll 2nd passkey (ES384).
    let session2 = SessionId::from_bytes([0x72; 16]);
    let step_up2 = complete_passkey_step_up(
        &app,
        &passkey_token,
        password,
        "register_passkey",
        session2,
        user.uuid,
        &mut key1,
    )
    .await;
    let (start2_st, _, start2_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({
                "step_up_token": step_up2["step_up_token"].as_str().unwrap(),
                "label": "Key 2 Backup",
            }),
            session2,
            Some(&passkey_token),
        ),
    )
    .await;
    assert_eq!(start2_st, StatusCode::OK, "start2: {start2_body}");

    let excluded2: Vec<&str> = start2_body["public_key_options"]["excludeCredentials"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(excluded2, vec![URL_SAFE_NO_PAD.encode(&key1.credential_id)]);

    let mut key2 =
        SoftwareAuthenticator::new(SoftwareCurve::P384, "localhost", "http://localhost:5173");
    let reg2_cred = key2.registration_response_json(
        start2_body["public_key_options"]["challenge"]
            .as_str()
            .unwrap(),
    );
    let (finish2_st, _, finish2_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/finish",
            json!({
                "challenge_id": start2_body["challenge_id"].as_str().unwrap(),
                "credential": reg2_cred,
            }),
            session2,
            Some(&passkey_token),
        ),
    )
    .await;
    assert_eq!(finish2_st, StatusCode::OK, "finish2: {finish2_body}");
    assert_eq!(finish2_body["passkey"]["label"], "Key 2 Backup");
    assert_eq!(finish2_body["passkey"]["cose_alg"], "es384");
    assert!(finish2_body.get("access_token").is_none());
    assert!(finish2_body.get("refresh_token").is_none());

    // Existing user session and managed_work_host session stay active.
    assert!(
        read_session_record(&app_state, &user, first_sid, SessionCategory::User)
            .revoked_at
            .is_none()
    );
    assert!(read_session_record(
        &app_state,
        &user,
        host_sid,
        SessionCategory::ManagedWorkHost
    )
    .revoked_at
    .is_none());

    // Both key 1 and key 2 can sign in via /login/v2 and open the exact same seed.
    let reloaded_user = app_state.db.get_user_by_uuid(user.uuid).unwrap();
    let login2 = login_with_passkey(
        &app,
        &email,
        password,
        project.client_id,
        SessionId::from_bytes([0x73; 16]),
        user.uuid,
        &mut key2,
    )
    .await;
    let (login2_claims, _) = validate_token_with_iat(
        login2["access_token"].as_str().unwrap(),
        &app_state,
        TRANSPORT_V2_USER_ACCESS,
    )
    .unwrap();
    let login2_ctx = AuthContext::from_claims(&login2_claims).unwrap();
    assert_eq!(
        app_state
            .decrypt_seed_for_auth_context(&reloaded_user, &login2_ctx)
            .unwrap(),
        original_seed
    );

    // Start a 3rd registration to confirm excludeCredentials lists ALL existing keys.
    let session3 = SessionId::from_bytes([0x74; 16]);
    let step_up3 = complete_passkey_step_up(
        &app,
        &passkey_token,
        password,
        "register_passkey",
        session3,
        user.uuid,
        &mut key2,
    )
    .await;
    let (start3_st, _, start3_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({
                "step_up_token": step_up3["step_up_token"].as_str().unwrap(),
                "label": "Key 3",
            }),
            session3,
            Some(&passkey_token),
        ),
    )
    .await;
    assert_eq!(start3_st, StatusCode::OK);
    let excluded3: std::collections::HashSet<&str> = start3_body["public_key_options"]
        ["excludeCredentials"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(excluded3.len(), 2);
    assert!(excluded3.contains(URL_SAFE_NO_PAD.encode(&key1.credential_id).as_str()));
    assert!(excluded3.contains(URL_SAFE_NO_PAD.encode(&key2.credential_id).as_str()));

    // Fill remaining slots 3..=16 via the real atomic DB path so we hit the 16-passkey cap.
    let pw_snapshot = app_state
        .verify_user_password(&reloaded_user, password.to_owned())
        .await
        .unwrap()
        .unwrap();
    let (login_identifier_kind, normalized_login_identifier) =
        AppState::password_login_identifier_for_user(&reloaded_user);
    let key1_id = Uuid::parse_str(first_resp["passkey"]["id"].as_str().unwrap()).unwrap();
    let key1_row = app_state
        .db
        .get_user_passkey_by_id(user.uuid, key1_id)
        .unwrap()
        .unwrap();
    let key1_lookup = crate::seed_wrapping::passkey_credential_lookup_hash(
        &app_state.enclave_key,
        reloaded_user.project_id,
        reloaded_user.uuid,
        &key1_row.rp_id,
        &key1_row.credential_id,
    )
    .unwrap();
    let slot_grant = crate::passkeys::StepUpGrant {
        user_id: reloaded_user.uuid,
        project_id: reloaded_user.project_id,
        caller_session_id: first_sid,
        action: crate::passkeys::StepUpAction::RegisterPasskey,
        passkey_id: key1_id,
        credential_lookup_hash: *key1_lookup.as_bytes(),
        expected_email: reloaded_user.email.clone(),
        verified_password_verifier: pw_snapshot.verifier.clone(),
        expected_password_enc: pw_snapshot.password_enc.clone(),
    };
    let deployment = app_state.app_mode.to_string();
    for slot in 3..=16 {
        let synth =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let canonical_pk = canonical_public_key_bytes(&synth.expected_cose_key()).unwrap();
        let facts = PasswordPasskeyFacts {
            login_identifier_kind,
            normalized_login_identifier: &normalized_login_identifier,
            decrypted_password_verifier: &pw_snapshot.verifier,
            rp_id: "localhost",
            credential_id: &synth.credential_id,
            canonical_public_key: &canonical_pk,
        };
        let wrapping = crate::seed_wrapping::new_password_passkey_seed_wrapping(
            &app_state.enclave_key,
            &reloaded_user,
            &facts,
            &original_seed,
        )
        .unwrap();
        let new_pk = NewUserPasskey {
            id: Uuid::new_v4(),
            project_id: reloaded_user.project_id,
            user_id: reloaded_user.uuid,
            rp_id: "localhost".to_owned(),
            credential_id: synth.credential_id,
            cose_alg: "es256".to_owned(),
            public_key_data: canonical_pk,
            sign_count: 0,
            transports: Vec::new(),
            backup_eligible: true,
            backup_state: false,
            label: format!("Key {slot}"),
        };
        let proof = crate::db::PasskeyStepUpProof {
            grant: &slot_grant,
            enclave_key: &app_state.enclave_key,
            seed: &original_seed,
            deployment: &app_state.app_mode.to_string(),
        };
        app_state
            .db
            .enroll_additional_passkey_atomic(
                reloaded_user.uuid,
                reloaded_user.project_id,
                first_sid,
                reloaded_user.email.as_deref(),
                proof,
                new_pk,
                wrapping,
                &deployment,
                Utc::now().timestamp(),
            )
            .unwrap();
    }
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(user.uuid)
            .unwrap(),
        16
    );

    // Attempting a 17th passkey via HTTP is rejected with 409 Conflict.
    let session17 = SessionId::from_bytes([0x75; 16]);
    let step_up17 = complete_passkey_step_up(
        &app,
        &passkey_token,
        password,
        "register_passkey",
        session17,
        user.uuid,
        &mut key1,
    )
    .await;
    let (start17_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({
                "step_up_token": step_up17["step_up_token"].as_str().unwrap(),
                "label": "Key 17",
            }),
            session17,
            Some(&passkey_token),
        ),
    )
    .await;
    assert_eq!(start17_st, StatusCode::CONFLICT);

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_list_and_rename_enforce_safe_metadata_and_label_bounds() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();
    let email = format!("passkey-list-rename-{marker}@example.com");
    let password = test_credential("passkey-list-rename");

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("List Rename Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let auth = app_state
        .authenticate_user(Some(email), None, password.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let initial_token = durable_access_token(&user, &auth.auth_context, &app_state);

    let session = SessionId::from_bytes([0x81; 16]);

    // Non-2FA account gets an empty passkeys list.
    let (empty_st, _, empty_body) = send_json(
        app.clone(),
        v2_request(
            "GET",
            "/protected/passkeys",
            json!({}),
            session,
            Some(&initial_token),
        ),
    )
    .await;
    assert_eq!(empty_st, StatusCode::OK);
    assert_eq!(empty_body["passkeys"].as_array().unwrap().len(), 0);

    let key = SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enrolled = enroll_first_passkey(
        &app,
        &initial_token,
        password,
        "Initial Label",
        session,
        &key,
    )
    .await;
    let passkey_id = Uuid::parse_str(enrolled["passkey"]["id"].as_str().unwrap()).unwrap();
    let passkey_token = enrolled["access_token"].as_str().unwrap();

    // GET /protected/passkeys returns only the allowlisted safe metadata keys.
    let (list_st, _, list_body) = send_json(
        app.clone(),
        v2_request(
            "GET",
            "/protected/passkeys",
            json!({}),
            session,
            Some(passkey_token),
        ),
    )
    .await;
    assert_eq!(list_st, StatusCode::OK);
    let items = list_body["passkeys"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    let keys: std::collections::BTreeSet<&str> = items[0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let expected_keys: std::collections::BTreeSet<&str> = [
        "id",
        "label",
        "cose_alg",
        "created_at",
        "last_used_at",
        "backup_eligible",
        "backup_state",
        "transports",
    ]
    .into_iter()
    .collect();
    assert_eq!(keys, expected_keys);

    // Snapshot user_seed_wrappings before rename attempts.
    let wraps_before = app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(
            user.uuid,
            CredentialKind::PasswordPasskey.as_str(),
        )
        .unwrap();
    assert_eq!(wraps_before.len(), 1);

    // Empty, whitespace-only, and >64-char labels are rejected with 400.
    for bad_label in ["", "    ", &"x".repeat(65), &"🔑".repeat(65)] {
        let (bad_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "PATCH",
                &format!("/protected/passkeys/{passkey_id}"),
                json!({ "label": bad_label }),
                session,
                Some(passkey_token),
            ),
        )
        .await;
        assert_eq!(bad_st, StatusCode::BAD_REQUEST, "label={bad_label:?}");
    }

    // Unknown passkey ID returns 404.
    let (missing_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "PATCH",
            &format!("/protected/passkeys/{}", Uuid::new_v4()),
            json!({ "label": "Valid Name" }),
            session,
            Some(passkey_token),
        ),
    )
    .await;
    assert_eq!(missing_st, StatusCode::NOT_FOUND);

    // Valid rename trims whitespace and preserves user_seed_wrappings unchanged.
    let sixty_four_chars = "🔑".repeat(64);
    let (ok_st, _, ok_body) = send_json(
        app.clone(),
        v2_request(
            "PATCH",
            &format!("/protected/passkeys/{passkey_id}"),
            json!({ "label": format!("  {sixty_four_chars}  ") }),
            session,
            Some(passkey_token),
        ),
    )
    .await;
    assert_eq!(ok_st, StatusCode::OK, "rename: {ok_body}");
    assert_eq!(ok_body["passkey"]["label"], sixty_four_chars);

    let wraps_after = app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(
            user.uuid,
            CredentialKind::PasswordPasskey.as_str(),
        )
        .unwrap();
    assert_eq!(wraps_after.len(), 1);
    assert_eq!(wraps_after[0].id, wraps_before[0].id);
    assert_eq!(wraps_after[0].seed_enc, wraps_before[0].seed_enc);
    assert_eq!(
        wraps_after[0].credential_lookup_hash,
        wraps_before[0].credential_lookup_hash
    );
    assert_eq!(wraps_after[0].updated_at, wraps_before[0].updated_at);

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_delete_selective_revocation_and_last_passkey_reseal() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();
    let email = format!("passkey-delete-{marker}@example.com");
    let password = test_credential("passkey-delete");

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("Delete Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let initial_auth = app_state
        .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let original_seed = app_state
        .decrypt_seed_for_auth_context(&user, &initial_auth.auth_context)
        .unwrap();
    let initial_token = durable_access_token(&user, &initial_auth.auth_context, &app_state);

    // Enroll key 1 (creates session sid_pk1_a).
    let mut key1 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enroll1 = enroll_first_passkey(
        &app,
        &initial_token,
        password,
        "Key 1",
        SessionId::from_bytes([0x91; 16]),
        &key1,
    )
    .await;
    let pk1_id = Uuid::parse_str(enroll1["passkey"]["id"].as_str().unwrap()).unwrap();
    let pk1_token_a = enroll1["access_token"].as_str().unwrap().to_owned();
    let (pk1_claims_a, _) =
        validate_token_with_iat(&pk1_token_a, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
    let sid_pk1_a = Uuid::parse_str(pk1_claims_a.session_id.as_deref().unwrap()).unwrap();

    // Create a second user session authenticated with key 1 (sid_pk1_b).
    let login_pk1_b = login_with_passkey(
        &app,
        &email,
        password,
        project.client_id,
        SessionId::from_bytes([0x92; 16]),
        user.uuid,
        &mut key1,
    )
    .await;
    let (pk1_claims_b, _) = validate_token_with_iat(
        login_pk1_b["access_token"].as_str().unwrap(),
        &app_state,
        TRANSPORT_V2_USER_ACCESS,
    )
    .unwrap();
    let sid_pk1_b = Uuid::parse_str(pk1_claims_b.session_id.as_deref().unwrap()).unwrap();

    // Create a managed_work_host session that must survive passkey deletions.
    let host_sid = insert_test_managed_host_session(&app_state, &user, 0x66);

    // Enroll key 2 and create a user session authenticated with key 2 (sid_pk2).
    let mut key2 =
        SoftwareAuthenticator::new(SoftwareCurve::P384, "localhost", "http://localhost:5173");
    let reg2_fin = enroll_additional_passkey(
        &app,
        &pk1_token_a,
        password,
        "Key 2",
        SessionId::from_bytes([0x93; 16]),
        user.uuid,
        &mut key1,
        &key2,
    )
    .await;
    let pk2_id = Uuid::parse_str(reg2_fin["passkey"]["id"].as_str().unwrap()).unwrap();

    let login_pk2 = login_with_passkey(
        &app,
        &email,
        password,
        project.client_id,
        SessionId::from_bytes([0x94; 16]),
        user.uuid,
        &mut key2,
    )
    .await;
    let pk2_token = login_pk2["access_token"].as_str().unwrap().to_owned();
    let (pk2_claims, _) =
        validate_token_with_iat(&pk2_token, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
    let sid_pk2 = Uuid::parse_str(pk2_claims.session_id.as_deref().unwrap()).unwrap();

    // Start from a known cutoff, so each delete's effect on it is exact.
    const SEEDED_LEGACY_CUTOFF: i64 = 1;
    {
        use crate::models::schema::users;
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::update(users::table.filter(users::uuid.eq(user.uuid)))
            .set(users::legacy_tokens_revoked_before.eq(Some(SEEDED_LEGACY_CUTOFF)))
            .execute(conn)
            .unwrap();
    }
    let legacy_cutoff = || {
        app_state
            .db
            .get_user_by_uuid(user.uuid)
            .unwrap()
            .legacy_tokens_revoked_before
    };

    // A. Delete key 1 while authenticated on key 2: revokes only key 1's sessions,
    // keeps key 2's session and managed_work_host alive.
    let del1_session = SessionId::from_bytes([0x95; 16]);
    let del1_step_up = complete_passkey_step_up(
        &app,
        &pk2_token,
        password,
        "delete_passkey",
        del1_session,
        user.uuid,
        &mut key2,
    )
    .await;
    let (del1_st, _, del1_body) = send_json(
        app.clone(),
        v2_request(
            "DELETE",
            &format!("/protected/passkeys/{pk1_id}"),
            json!({ "step_up_token": del1_step_up["step_up_token"].as_str().unwrap() }),
            del1_session,
            Some(&pk2_token),
        ),
    )
    .await;
    assert_eq!(del1_st, StatusCode::OK, "del1: {del1_body}");
    assert_eq!(del1_body["deleted_id"], pk1_id.to_string());
    assert_eq!(del1_body["remaining_passkeys"], 1);
    assert_eq!(del1_body["revoked_sessions"], 2);
    assert_eq!(del1_body["current_session_revoked"], false);
    assert!(del1_body.get("access_token").is_none());
    assert!(del1_body.get("refresh_token").is_none());

    // Exact passkey row + exact wrap removed; key 2 intact.
    let remaining = app_state.db.get_user_passkeys_for_user(user.uuid).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, pk2_id);
    assert_eq!(
        app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(
                user.uuid,
                CredentialKind::PasswordPasskey.as_str(),
            )
            .unwrap()
            .len(),
        1
    );

    // Both key 1 sessions are revoked with PasskeyRemoved; key 2 & host stay active.
    assert_eq!(
        read_session_record(&app_state, &user, sid_pk1_a, SessionCategory::User).revocation_reason,
        Some(RevocationReason::PasskeyRemoved)
    );
    assert_eq!(
        read_session_record(&app_state, &user, sid_pk1_b, SessionCategory::User).revocation_reason,
        Some(RevocationReason::PasskeyRemoved)
    );
    assert!(
        read_session_record(&app_state, &user, sid_pk2, SessionCategory::User)
            .revoked_at
            .is_none()
    );
    assert!(read_session_record(
        &app_state,
        &user,
        host_sid,
        SessionCategory::ManagedWorkHost
    )
    .revoked_at
    .is_none());

    // Key 1's access token is immediately rejected, while key 2's still works.
    let (pk1_dead_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "GET",
            "/protected/passkeys",
            json!({}),
            del1_session,
            Some(&pk1_token_a),
        ),
    )
    .await;
    assert_eq!(pk1_dead_st, StatusCode::UNAUTHORIZED);
    let (pk2_alive_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "GET",
            "/protected/passkeys",
            json!({}),
            del1_session,
            Some(&pk2_token),
        ),
    )
    .await;
    assert_eq!(pk2_alive_st, StatusCode::OK);
    assert_eq!(
        refresh_status(&app, enroll1["refresh_token"].as_str().unwrap()).await,
        StatusCode::UNAUTHORIZED
    );

    // B. Enroll key 3, sign in with key 3, then have caller delete their OWN session's
    // passkey (key 3): caller is logged out while key 2 and managed_work_host stay alive.
    let mut key3 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let reg3_fin = enroll_additional_passkey(
        &app,
        &pk2_token,
        password,
        "Key 3 Self-Delete",
        SessionId::from_bytes([0x96; 16]),
        user.uuid,
        &mut key2,
        &key3,
    )
    .await;
    let pk3_id = Uuid::parse_str(reg3_fin["passkey"]["id"].as_str().unwrap()).unwrap();

    let login_pk3 = login_with_passkey(
        &app,
        &email,
        password,
        project.client_id,
        SessionId::from_bytes([0x97; 16]),
        user.uuid,
        &mut key3,
    )
    .await;
    let pk3_token = login_pk3["access_token"].as_str().unwrap().to_owned();
    let (pk3_claims, _) =
        validate_token_with_iat(&pk3_token, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
    let sid_pk3 = Uuid::parse_str(pk3_claims.session_id.as_deref().unwrap()).unwrap();

    let del3_session = SessionId::from_bytes([0x98; 16]);
    let del3_step_up = complete_passkey_step_up(
        &app,
        &pk3_token,
        password,
        "delete_passkey",
        del3_session,
        user.uuid,
        &mut key3,
    )
    .await;
    let (del3_st, _, del3_body) = send_json(
        app.clone(),
        v2_request(
            "DELETE",
            &format!("/protected/passkeys/{pk3_id}"),
            json!({ "step_up_token": del3_step_up["step_up_token"].as_str().unwrap() }),
            del3_session,
            Some(&pk3_token),
        ),
    )
    .await;
    assert_eq!(del3_st, StatusCode::OK, "del3: {del3_body}");
    assert_eq!(del3_body["remaining_passkeys"], 1);
    assert_eq!(del3_body["revoked_sessions"], 1);
    assert_eq!(del3_body["current_session_revoked"], true);
    assert!(del3_body.get("access_token").is_none());
    assert!(del3_body.get("refresh_token").is_none());
    assert_eq!(
        refresh_status(&app, login_pk3["refresh_token"].as_str().unwrap()).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        read_session_record(&app_state, &user, sid_pk3, SessionCategory::User).revocation_reason,
        Some(RevocationReason::PasskeyRemoved)
    );
    let (pk3_dead_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "GET",
            "/protected/passkeys",
            json!({}),
            del3_session,
            Some(&pk3_token),
        ),
    )
    .await;
    assert_eq!(pk3_dead_st, StatusCode::UNAUTHORIZED);
    assert!(
        read_session_record(&app_state, &user, sid_pk2, SessionCategory::User)
            .revoked_at
            .is_none()
    );

    // Removing a key that leaves another one keeps legacy tokens' cutoff.
    assert_eq!(legacy_cutoff(), Some(SEEDED_LEGACY_CUTOFF));

    // C. Delete the last remaining passkey (key 2): atomically deletes final wrap,
    // re-seals standalone password wrap opening the exact original seed, revokes old
    // PasswordPasskey session, and returns fresh durable Password tokens.
    let del_last_session = SessionId::from_bytes([0x99; 16]);
    let del_last_step_up = complete_passkey_step_up(
        &app,
        &pk2_token,
        password,
        "delete_passkey",
        del_last_session,
        user.uuid,
        &mut key2,
    )
    .await;
    let (del_last_st, _, del_last_body) = send_json(
        app.clone(),
        v2_request(
            "DELETE",
            &format!("/protected/passkeys/{pk2_id}"),
            json!({ "step_up_token": del_last_step_up["step_up_token"].as_str().unwrap() }),
            del_last_session,
            Some(&pk2_token),
        ),
    )
    .await;
    assert_eq!(del_last_st, StatusCode::OK, "del_last: {del_last_body}");
    assert_eq!(del_last_body["deleted_id"], pk2_id.to_string());
    assert_eq!(del_last_body["remaining_passkeys"], 0);
    assert_eq!(del_last_body["revoked_sessions"], 1);
    assert_eq!(del_last_body["current_session_revoked"], true);
    let fresh_pw_access = del_last_body["access_token"].as_str().unwrap();
    let fresh_pw_refresh = del_last_body["refresh_token"].as_str().unwrap();
    assert!(!fresh_pw_refresh.is_empty());

    // Zero passkeys and zero composite wraps remain; 1 standalone password wrap exists.
    assert!(app_state
        .db
        .get_user_passkeys_for_user(user.uuid)
        .unwrap()
        .is_empty());
    assert!(app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(
            user.uuid,
            CredentialKind::PasswordPasskey.as_str(),
        )
        .unwrap()
        .is_empty());
    assert_eq!(
        app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(
                user.uuid,
                CredentialKind::Password.as_str(),
            )
            .unwrap()
            .len(),
        1
    );

    // Old PasswordPasskey session is revoked; managed_work_host stays alive.
    assert_eq!(
        read_session_record(&app_state, &user, sid_pk2, SessionCategory::User).revocation_reason,
        Some(RevocationReason::PasskeyRemoved)
    );
    assert!(read_session_record(
        &app_state,
        &user,
        host_sid,
        SessionCategory::ManagedWorkHost
    )
    .revoked_at
    .is_none());

    // Fresh Password token is durable, has AuthMethod::Password, passkey_id=None,
    // and opens the exact original seed.
    let (pw_claims, _) =
        validate_token_with_iat(fresh_pw_access, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
    let pw_ctx = AuthContext::from_claims(&pw_claims).unwrap();
    assert_eq!(pw_ctx.method, AuthMethod::Password);
    let reloaded_user = app_state.db.get_user_by_uuid(user.uuid).unwrap();
    assert_eq!(
        app_state
            .decrypt_seed_for_auth_context(&reloaded_user, &pw_ctx)
            .unwrap(),
        original_seed
    );
    let fresh_pw_sid = Uuid::parse_str(pw_claims.session_id.as_deref().unwrap()).unwrap();
    let fresh_pw_record =
        read_session_record(&app_state, &user, fresh_pw_sid, SessionCategory::User);
    assert!(fresh_pw_record.revoked_at.is_none());
    assert_eq!(fresh_pw_record.passkey_id, None);

    // Final-key removal retires legacy stateless tokens, the old key 2 session
    // can no longer refresh, and the replacement session can.
    assert_eq!(
        reloaded_user.legacy_tokens_revoked_before,
        Some(fresh_pw_record.approved_at)
    );
    assert_eq!(
        refresh_status(&app, login_pk2["refresh_token"].as_str().unwrap()).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(refresh_status(&app, fresh_pw_refresh).await, StatusCode::OK);

    // /login/v2 now authenticates directly with password again (2FA disabled).
    let (pw_login_st, _, pw_login_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2",
            json!({
                "email": email,
                "password": password,
                "client_id": project.client_id,
            }),
            SessionId::from_bytes([0x9A; 16]),
            None,
        ),
    )
    .await;
    assert_eq!(pw_login_st, StatusCode::OK);
    assert_eq!(pw_login_body["status"], "authenticated");

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_delete_verifies_step_up_passkey_is_still_enrolled() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();
    let email = format!("passkey-stepup-enrolled-{marker}@example.com");
    let password = test_credential("passkey-stepup-enrolled");

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("Step-Up Enrolled Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let initial_auth = app_state
        .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let original_seed = app_state
        .decrypt_seed_for_auth_context(&user, &initial_auth.auth_context)
        .unwrap();
    let initial_token = durable_access_token(&user, &initial_auth.auth_context, &app_state);

    // Enroll key A and key B.
    let mut key_a =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enroll_a = enroll_first_passkey(
        &app,
        &initial_token,
        password,
        "Key A",
        SessionId::from_bytes([0xA1; 16]),
        &key_a,
    )
    .await;
    let pk_a_id = Uuid::parse_str(enroll_a["passkey"]["id"].as_str().unwrap()).unwrap();
    let token_a = enroll_a["access_token"].as_str().unwrap().to_owned();

    let key_b =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enroll_b = enroll_additional_passkey(
        &app,
        &token_a,
        password,
        "Key B",
        SessionId::from_bytes([0xA2; 16]),
        user.uuid,
        &mut key_a,
        &key_b,
    )
    .await;
    let pk_b_id = Uuid::parse_str(enroll_b["passkey"]["id"].as_str().unwrap()).unwrap();

    // 1. A step-up token earned with key A deletes key B (cross-key delete succeeds).
    let del_b_session = SessionId::from_bytes([0xA3; 16]);
    let del_b_step_up = complete_passkey_step_up(
        &app,
        &token_a,
        password,
        "delete_passkey",
        del_b_session,
        user.uuid,
        &mut key_a,
    )
    .await;
    assert_eq!(del_b_step_up["passkey_id"], pk_a_id.to_string());
    let (del_b_st, _, del_b_body) = send_json(
        app.clone(),
        v2_request(
            "DELETE",
            &format!("/protected/passkeys/{pk_b_id}"),
            json!({ "step_up_token": del_b_step_up["step_up_token"].as_str().unwrap() }),
            del_b_session,
            Some(&token_a),
        ),
    )
    .await;
    assert_eq!(del_b_st, StatusCode::OK, "cross-key delete: {del_b_body}");
    assert_eq!(del_b_body["deleted_id"], pk_b_id.to_string());
    assert_eq!(del_b_body["remaining_passkeys"], 1);

    // Enroll key C and key D so we can test removing the step-up passkey
    // before both a multi-passkey delete and a last-passkey delete.
    let mut key_c =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enroll_c = enroll_additional_passkey(
        &app,
        &token_a,
        password,
        "Key C",
        SessionId::from_bytes([0xA4; 16]),
        user.uuid,
        &mut key_a,
        &key_c,
    )
    .await;
    let pk_c_id = Uuid::parse_str(enroll_c["passkey"]["id"].as_str().unwrap()).unwrap();

    let mut key_d =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enroll_d = enroll_additional_passkey(
        &app,
        &token_a,
        password,
        "Key D",
        SessionId::from_bytes([0xA5; 16]),
        user.uuid,
        &mut key_a,
        &key_d,
    )
    .await;
    let pk_d_id = Uuid::parse_str(enroll_d["passkey"]["id"].as_str().unwrap()).unwrap();

    let login_c = login_with_passkey(
        &app,
        &email,
        password,
        project.client_id,
        SessionId::from_bytes([0xA6; 16]),
        user.uuid,
        &mut key_c,
    )
    .await;
    let token_c = login_c["access_token"].as_str().unwrap().to_owned();

    let login_d = login_with_passkey(
        &app,
        &email,
        password,
        project.client_id,
        SessionId::from_bytes([0xA7; 16]),
        user.uuid,
        &mut key_d,
    )
    .await;
    let token_d = login_d["access_token"].as_str().unwrap().to_owned();

    // 2. Multi-passkey path: earn a delete_passkey token with key A, then remove
    // key A using key C. Presenting key A's stale token to delete key D fails
    // closed with 409 Conflict and deletes nothing.
    let stale_multi_session = SessionId::from_bytes([0xA8; 16]);
    let stale_from_a = complete_passkey_step_up(
        &app,
        &token_c,
        password,
        "delete_passkey",
        stale_multi_session,
        user.uuid,
        &mut key_a,
    )
    .await;
    assert_eq!(stale_from_a["passkey_id"], pk_a_id.to_string());

    let del_a_session = SessionId::from_bytes([0xA9; 16]);
    let del_a_step_up = complete_passkey_step_up(
        &app,
        &token_c,
        password,
        "delete_passkey",
        del_a_session,
        user.uuid,
        &mut key_c,
    )
    .await;
    let (del_a_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "DELETE",
            &format!("/protected/passkeys/{pk_a_id}"),
            json!({ "step_up_token": del_a_step_up["step_up_token"].as_str().unwrap() }),
            del_a_session,
            Some(&token_c),
        ),
    )
    .await;
    assert_eq!(del_a_st, StatusCode::OK);

    let (stale_multi_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "DELETE",
            &format!("/protected/passkeys/{pk_d_id}"),
            json!({ "step_up_token": stale_from_a["step_up_token"].as_str().unwrap() }),
            stale_multi_session,
            Some(&token_c),
        ),
    )
    .await;
    assert_eq!(stale_multi_st, StatusCode::CONFLICT);
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(user.uuid)
            .unwrap(),
        2
    );
    assert_eq!(
        app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(
                user.uuid,
                CredentialKind::PasswordPasskey.as_str(),
            )
            .unwrap()
            .len(),
        2
    );

    // Also verify the in-transaction guard directly on delete_passkey_atomic
    // (simulating a concurrent removal between route pre-check and FOR UPDATE).
    let reloaded_user = app_state.db.get_user_by_uuid(user.uuid).unwrap();
    let pw_enc = reloaded_user.password_enc.as_deref().unwrap();
    let deployment = app_state.app_mode.to_string();
    let key_d_row = app_state
        .db
        .get_user_passkey_by_id(user.uuid, pk_d_id)
        .unwrap()
        .unwrap();
    let key_d_lookup = crate::seed_wrapping::passkey_credential_lookup_hash(
        &app_state.enclave_key,
        reloaded_user.project_id,
        reloaded_user.uuid,
        &key_d_row.rp_id,
        &key_d_row.credential_id,
    )
    .unwrap();
    let token_c_sid = Uuid::parse_str(
        validate_token_with_iat(&token_c, &app_state, TRANSPORT_V2_USER_ACCESS)
            .unwrap()
            .0
            .session_id
            .as_deref()
            .unwrap(),
    )
    .unwrap();
    let multi_tx_err = app_state
        .db
        .delete_passkey_atomic(
            reloaded_user.uuid,
            reloaded_user.project_id,
            token_c_sid,
            reloaded_user.email.as_deref(),
            pw_enc,
            pk_a_id,
            &[0xEEu8; 32],
            pk_d_id,
            key_d_lookup.as_bytes(),
            &deployment,
            &app_state.enclave_key,
            Utc::now().timestamp(),
        )
        .unwrap_err();
    assert!(matches!(
        multi_tx_err,
        crate::db::DBError::StaleCredentialState
    ));
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(user.uuid)
            .unwrap(),
        2
    );

    // 3. Last-passkey path: earn a delete_passkey token with key C while C and D
    // exist, then remove key C using key D (leaving only D). Presenting key C's
    // stale token to delete the last passkey D fails closed and deletes nothing.
    let stale_last_session = SessionId::from_bytes([0xAA; 16]);
    let stale_from_c = complete_passkey_step_up(
        &app,
        &token_d,
        password,
        "delete_passkey",
        stale_last_session,
        user.uuid,
        &mut key_c,
    )
    .await;
    assert_eq!(stale_from_c["passkey_id"], pk_c_id.to_string());

    let del_c_session = SessionId::from_bytes([0xAB; 16]);
    let del_c_step_up = complete_passkey_step_up(
        &app,
        &token_d,
        password,
        "delete_passkey",
        del_c_session,
        user.uuid,
        &mut key_d,
    )
    .await;
    let (del_c_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "DELETE",
            &format!("/protected/passkeys/{pk_c_id}"),
            json!({ "step_up_token": del_c_step_up["step_up_token"].as_str().unwrap() }),
            del_c_session,
            Some(&token_d),
        ),
    )
    .await;
    assert_eq!(del_c_st, StatusCode::OK);

    let (stale_last_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "DELETE",
            &format!("/protected/passkeys/{pk_d_id}"),
            json!({ "step_up_token": stale_from_c["step_up_token"].as_str().unwrap() }),
            stale_last_session,
            Some(&token_d),
        ),
    )
    .await;
    assert_eq!(stale_last_st, StatusCode::CONFLICT);
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(user.uuid)
            .unwrap(),
        1
    );
    assert!(app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(user.uuid, CredentialKind::Password.as_str(),)
        .unwrap()
        .is_empty());

    // Also verify the in-transaction guard directly on delete_last_passkey_atomic.
    let pw_snapshot = app_state
        .verify_user_password(&reloaded_user, password.to_owned())
        .await
        .unwrap()
        .unwrap();
    let new_pw_wrap = app_state
        .new_password_seed_wrapping_for_user(&reloaded_user, &pw_snapshot.verifier, &original_seed)
        .unwrap();
    let new_pw_ctx = app_state
        .password_auth_context_for_user(&reloaded_user, &pw_snapshot.verifier)
        .unwrap();
    let prepared_session = crate::jwt::prepare_durable_user_session(
        &reloaded_user,
        &new_pw_ctx,
        &app_state,
        None,
        None,
    )
    .unwrap();
    let token_d_sid = Uuid::parse_str(
        validate_token_with_iat(&token_d, &app_state, TRANSPORT_V2_USER_ACCESS)
            .unwrap()
            .0
            .session_id
            .as_deref()
            .unwrap(),
    )
    .unwrap();
    let last_tx_err = app_state
        .db
        .delete_last_passkey_atomic(
            reloaded_user.uuid,
            reloaded_user.project_id,
            token_d_sid,
            reloaded_user.email.as_deref(),
            pw_enc,
            pk_c_id,
            &[0xEEu8; 32],
            pk_d_id,
            key_d_lookup.as_bytes(),
            new_pw_wrap,
            &prepared_session.row,
            &deployment,
            &app_state.enclave_key,
            prepared_session.approved_at,
        )
        .unwrap_err();
    assert!(matches!(
        last_tx_err,
        crate::db::DBError::StaleCredentialState
    ));
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(user.uuid)
            .unwrap(),
        1
    );
    assert!(app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(user.uuid, CredentialKind::Password.as_str(),)
        .unwrap()
        .is_empty());

    let _ = app_state.db.delete_user(&user);
}

/// Row for [`constraint_definition`].
#[derive(diesel::QueryableByName)]
struct ConstraintDefinition {
    #[diesel(sql_type = diesel::sql_types::Text)]
    definition: String,
}

/// Reads a CHECK constraint's definition from the catalog so a tamper can
/// drop it and restore the exact migration text afterwards.
fn constraint_definition(conn: &mut diesel::PgConnection, name: &str) -> String {
    diesel::sql_query(
        "SELECT pg_get_constraintdef(oid) AS definition \
         FROM pg_constraint \
         WHERE conrelid = 'user_passkeys'::regclass AND conname = $1",
    )
    .bind::<diesel::sql_types::Text, _>(name)
    .get_result::<ConstraintDefinition>(conn)
    .expect("test constraint should exist")
    .definition
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_list_rejects_algorithm_that_disagrees_with_the_stored_key() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let client_id = first_active_project(&app_state).client_id;
    let app = crate::application_routes(app_state.clone());
    let session = SessionId::from_bytes([0xB0; 16]);
    let account =
        register_enrolled_passkey_account(&app_state, &app, client_id, "list-alg", session).await;

    // Both names are valid in storage, but the enrolled key is ES256.
    let changed =
        diesel::update(user_passkeys::table.filter(user_passkeys::user_id.eq(account.user.uuid)))
            .set(user_passkeys::cose_alg.eq("es384"))
            .execute(&mut app_state.db.get_pool().get().unwrap())
            .unwrap();
    assert_eq!(changed, 1);

    let (status, _, body) = send_json(
        app,
        v2_request(
            "GET",
            "/protected/passkeys",
            json!({}),
            session,
            Some(&account.access_token),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(body.get("passkeys").is_none());
    app_state.db.delete_user(&account.user).unwrap();
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_row_tamper_fails_closed_on_login_without_sign_count_updates() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();
    let email = format!("passkey-row-tamper-{marker}@example.com");
    let password = test_credential("passkey-row-tamper");

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("Row Tamper Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let auth = app_state
        .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let token = durable_access_token(&user, &auth.auth_context, &app_state);

    let mut authenticator =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enrolled = enroll_first_passkey(
        &app,
        &token,
        password,
        "Tamper Target",
        SessionId::from_bytes([0xB1; 16]),
        &authenticator,
    )
    .await;
    let passkey_id = Uuid::parse_str(enrolled["passkey"]["id"].as_str().unwrap()).unwrap();

    let original = app_state
        .db
        .get_user_passkey_by_id(user.uuid, passkey_id)
        .unwrap()
        .unwrap();
    let login_session = SessionId::from_bytes([0xB2; 16]);

    let start_login = |session: SessionId| {
        let app = app.clone();
        let email = email.clone();
        let password = password.to_owned();
        let client_id = project.client_id;
        async move {
            send_json(
                app,
                v2_request(
                    "POST",
                    "/login/v2",
                    json!({
                        "email": email,
                        "password": password,
                        "client_id": client_id,
                    }),
                    session,
                    None,
                ),
            )
            .await
        }
    };

    // 1. Swap public_key_data for another ES256 authenticator's canonical
    //    key, then sign the finish assertion with the attacker's matching
    //    private key over the victim's credential_id and an advanced
    //    sign_count. The webauthn signature check therefore passes, so only
    //    the seed unwrap can reject the login: its binding embeds the
    //    enrolled canonical public key, so the swapped row must fail the
    //    AEAD unwrap without issuing tokens, advancing sign_count, or
    //    touching the stored wraps.
    let mut attacker_key =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let swapped_public_key = canonical_public_key_bytes(&attacker_key.expected_cose_key()).unwrap();
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::update(user_passkeys::table.find(passkey_id))
            .set(user_passkeys::public_key_data.eq(&swapped_public_key))
            .execute(conn)
            .unwrap();
    }
    let wraps_before = app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(
            user.uuid,
            CredentialKind::PasswordPasskey.as_str(),
        )
        .unwrap();
    let (step1_status, _, step1_body) = start_login(login_session).await;
    assert_eq!(step1_status, StatusCode::OK, "step1: {step1_body}");
    attacker_key.credential_id = original.credential_id.clone();
    attacker_key.sign_count = u32::try_from(original.sign_count).unwrap() + 1;
    let assertion = attacker_key.assertion_response_json(
        step1_body["public_key_options"]["challenge"]
            .as_str()
            .unwrap(),
        Some(user.uuid.as_bytes()),
    );
    let (finish_status, _, finish_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2/passkey/finish",
            json!({
                "challenge_id": step1_body["challenge_id"].as_str().unwrap(),
                "credential": assertion,
            }),
            login_session,
            None,
        ),
    )
    .await;
    assert_eq!(
        finish_status,
        StatusCode::UNAUTHORIZED,
        "the swapped-key unwrap must fail closed: {finish_body}"
    );
    assert!(
        finish_body.get("access_token").is_none() && finish_body.get("refresh_token").is_none(),
        "a failed unwrap must not issue any token: {finish_body}"
    );
    let after_swap = app_state
        .db
        .get_user_passkey_by_id(user.uuid, passkey_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        (after_swap.sign_count, after_swap.last_used_at),
        (original.sign_count, original.last_used_at),
        "a swapped public key must never advance sign_count"
    );
    let wraps_after = app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(
            user.uuid,
            CredentialKind::PasswordPasskey.as_str(),
        )
        .unwrap();
    assert_eq!(
        wraps_after.len(),
        wraps_before.len(),
        "a failed unwrap must not add or remove wraps"
    );
    for (before, after) in wraps_before.iter().zip(&wraps_after) {
        assert_eq!(
            before.seed_enc, after.seed_enc,
            "a failed unwrap must not rewrite the stored wraps"
        );
    }

    // 2. Metadata tamper that breaks step 1 outright: each mutation must
    //    fail closed before any challenge is issued. Every case starts
    //    from the restored original row.
    let restore_original_row = |conn: &mut diesel::PgConnection| {
        diesel::update(user_passkeys::table.find(passkey_id))
            .set((
                user_passkeys::public_key_data.eq(&original.public_key_data),
                user_passkeys::cose_alg.eq(&original.cose_alg),
                user_passkeys::credential_id.eq(&original.credential_id),
                user_passkeys::project_id.eq(original.project_id),
                user_passkeys::rp_id.eq(&original.rp_id),
            ))
            .execute(conn)
            .unwrap();
    };

    // The enum bound means only an attacker who owns the schema can persist
    // a non-canonical algorithm now. Lift the definition straight from the
    // catalog, tamper, and restore it afterwards so this test cannot drift
    // from the migration.
    let alg_check = {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        restore_original_row(conn);
        constraint_definition(conn, "user_passkeys_cose_alg_check")
    };
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::sql_query("ALTER TABLE user_passkeys DROP CONSTRAINT user_passkeys_cose_alg_check")
            .execute(conn)
            .unwrap();
        diesel::update(user_passkeys::table.find(passkey_id))
            .set(user_passkeys::cose_alg.eq("ES256"))
            .execute(conn)
            .unwrap();
    }
    let (status, _, body) = start_login(login_session).await;
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "uppercase cose_alg must be rejected by the stored-credential parser: {body}"
    );
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        restore_original_row(conn);
        diesel::sql_query(format!(
            "ALTER TABLE user_passkeys ADD CONSTRAINT user_passkeys_cose_alg_check {alg_check}"
        ))
        .execute(conn)
        .unwrap();
    }

    {
        let mut tampered_credential_id = original.credential_id.clone();
        tampered_credential_id.push(0x00);
        let conn = &mut app_state.db.get_pool().get().unwrap();
        restore_original_row(conn);
        diesel::update(user_passkeys::table.find(passkey_id))
            .set(user_passkeys::credential_id.eq(&tampered_credential_id))
            .execute(conn)
            .unwrap();
    }
    let (status, _, body) = start_login(login_session).await;
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "a mutated credential_id must break the wrap bijection: {body}"
    );

    let neighbor_project_id = {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        restore_original_row(conn);
        // The foreign key means "another project" must be a real row now, so
        // park a neighbor project next to the fixture one and move the
        // passkey there. The wrap bijection still has to reject the move.
        let neighbor_id = original.project_id + 1;
        let inserted = diesel::insert_into(org_projects::table)
            .values((
                org_projects::id.eq(neighbor_id),
                org_projects::uuid.eq(Uuid::new_v4()),
                org_projects::client_id.eq(Uuid::new_v4()),
                org_projects::org_id.eq(project.org_id),
                org_projects::name.eq(format!("tamper-neighbor-{neighbor_id}")),
                org_projects::status.eq("active"),
            ))
            .on_conflict(org_projects::id)
            .do_nothing()
            .execute(conn)
            .unwrap();
        diesel::update(user_passkeys::table.find(passkey_id))
            .set(user_passkeys::project_id.eq(neighbor_id))
            .execute(conn)
            .unwrap();
        if inserted == 1 {
            neighbor_id
        } else {
            0
        }
    };
    let (status, _, body) = start_login(login_session).await;
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "a passkey row from another project must break the wrap bijection: {body}"
    );
    if neighbor_project_id != 0 {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        restore_original_row(conn);
        diesel::delete(org_projects::table.find(neighbor_project_id))
            .execute(conn)
            .unwrap();
    }

    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        restore_original_row(conn);
        diesel::update(user_passkeys::table.find(passkey_id))
            .set(user_passkeys::rp_id.eq("evil.example"))
            .execute(conn)
            .unwrap();
    }
    let (status, _, body) = start_login(login_session).await;
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "a passkey row for another rp_id must fail the stored-credential parser: {body}"
    );

    // Restore the original row and prove the account still signs in, so the
    // failures above came from the tamper and not a broken fixture.
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        restore_original_row(conn);
    }
    authenticator.sign_count = u32::try_from(original.sign_count).unwrap() + 1;
    let login = login_with_passkey(
        &app,
        &email,
        password,
        project.client_id,
        SessionId::from_bytes([0xB3; 16]),
        user.uuid,
        &mut authenticator,
    )
    .await;
    assert!(login["access_token"].is_string());

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_cross_user_passkey_wrap_copy_fails_aead_and_orphan_wrap_fails_closed() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();

    let passkey_wrap_for = |user: &User, passkey: &UserPasskey| {
        let lookup = crate::seed_wrapping::passkey_credential_lookup_hash(
            &app_state.enclave_key,
            user.project_id,
            user.uuid,
            &passkey.rp_id,
            &passkey.credential_id,
        )
        .unwrap();
        app_state
            .db
            .get_user_seed_wrapping_by_credential(
                user.uuid,
                CredentialKind::PasswordPasskey.as_str(),
                lookup.as_bytes(),
                crate::seed_wrapping::SEED_WRAP_VERSION_V1,
            )
            .unwrap()
            .unwrap()
    };

    // Alice and Bob each enroll exactly one passkey.
    let mut enrolled_users = Vec::new();
    for (name, session_byte) in [("alice", 0xC1u8), ("bob", 0xC2)] {
        let email = format!("passkey-copy-{name}-{marker}@example.com");
        let password = test_credential(&format!("passkey-copy-{name}"));
        let user = app_state
            .register_user(RegisterCredentials {
                name: Some(name.to_owned()),
                email: Some(email.clone()),
                password: password.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let auth = app_state
            .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let token = durable_access_token(&user, &auth.auth_context, &app_state);
        let authenticator =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let enrolled = enroll_first_passkey(
            &app,
            &token,
            password,
            &format!("{name} key"),
            SessionId::from_bytes([session_byte; 16]),
            &authenticator,
        )
        .await;
        let passkey_id = Uuid::parse_str(enrolled["passkey"]["id"].as_str().unwrap()).unwrap();
        let passkey = app_state
            .db
            .get_user_passkey_by_id(user.uuid, passkey_id)
            .unwrap()
            .unwrap();
        enrolled_users.push((user, email, password, authenticator, passkey));
    }
    let (bob, bob_email, bob_password, mut bob_key, bob_passkey) = enrolled_users
        .pop()
        .expect("bob should be the last enrolled user");
    let (alice, alice_email, alice_password, mut alice_key, alice_passkey) = enrolled_users
        .pop()
        .expect("alice should be the remaining enrolled user");

    let alice_wrap = passkey_wrap_for(&alice, &alice_passkey);
    let bob_wrap = passkey_wrap_for(&bob, &bob_passkey);

    // 1. Copy Alice's wrap ciphertext into Bob's wrap row. The bijection still
    //    holds, so Bob's step 1 issues a challenge, but Alice's ciphertext is
    //    AEAD-bound to Alice's auth binding: the finish must fail closed and
    //    never advance Bob's sign_count.
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::update(user_seed_wrappings::table.find(bob_wrap.id))
            .set(user_seed_wrappings::seed_enc.eq(&alice_wrap.seed_enc))
            .execute(conn)
            .unwrap();
    }
    let bob_login_session = SessionId::from_bytes([0xC3; 16]);
    let (step1_status, _, step1_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2",
            json!({
                "email": bob_email,
                "password": bob_password,
                "client_id": project.client_id,
            }),
            bob_login_session,
            None,
        ),
    )
    .await;
    assert_eq!(step1_status, StatusCode::OK, "step1: {step1_body}");
    bob_key.sign_count += 1;
    let assertion = bob_key.assertion_response_json(
        step1_body["public_key_options"]["challenge"]
            .as_str()
            .unwrap(),
        Some(bob.uuid.as_bytes()),
    );
    let (finish_status, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2/passkey/finish",
            json!({
                "challenge_id": step1_body["challenge_id"].as_str().unwrap(),
                "credential": assertion,
            }),
            bob_login_session,
            None,
        ),
    )
    .await;
    assert_eq!(finish_status, StatusCode::UNAUTHORIZED);
    let bob_passkey_after = app_state
        .db
        .get_user_passkey_by_id(bob.uuid, bob_passkey.id)
        .unwrap()
        .unwrap();
    assert_eq!(
        (bob_passkey_after.sign_count, bob_passkey_after.last_used_at),
        (bob_passkey.sign_count, bob_passkey.last_used_at),
        "a copied wrap ciphertext must never advance sign_count"
    );

    // Alice is unaffected by the ciphertext swap: her own login still works.
    let alice_login = login_with_passkey(
        &app,
        &alice_email,
        alice_password,
        project.client_id,
        SessionId::from_bytes([0xC4; 16]),
        alice.uuid,
        &mut alice_key,
    )
    .await;
    assert!(alice_login["access_token"].is_string());

    // 2. Restore Bob's ciphertext and insert a full copy of Alice's wrap under
    //    Bob's user id instead: an orphan wrap. Bob's step 1 must fail closed
    //    on the bijection, while Alice still signs in.
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::update(user_seed_wrappings::table.find(bob_wrap.id))
            .set(user_seed_wrappings::seed_enc.eq(&bob_wrap.seed_enc))
            .execute(conn)
            .unwrap();
        NewUserSeedWrapping::new(
            bob.uuid,
            CredentialKind::PasswordPasskey.as_str(),
            alice_wrap.credential_lookup_hash,
            crate::seed_wrapping::SEED_WRAP_VERSION_V1,
            alice_wrap.seed_enc,
        )
        .insert(conn)
        .unwrap();
    }
    let (status, _, body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2",
            json!({
                "email": bob_email,
                "password": bob_password,
                "client_id": project.client_id,
            }),
            SessionId::from_bytes([0xC5; 16]),
            None,
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "an orphan password_passkey wrap must fail login closed: {body}"
    );
    let alice_login = login_with_passkey(
        &app,
        &alice_email,
        alice_password,
        project.client_id,
        SessionId::from_bytes([0xC6; 16]),
        alice.uuid,
        &mut alice_key,
    )
    .await;
    assert!(alice_login["access_token"].is_string());

    let _ = app_state.db.delete_user(&alice);
    let _ = app_state.db.delete_user(&bob);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_api_keys_survive_passkey_lifecycle_and_stay_full_user_only() {
    use axum::{extract::Query, routing::get, Json, Router};
    use std::collections::HashMap;

    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let mut app_state = build_passkey_test_app_state(database_url).await;
    // API-key creation requires a paid plan from billing; stub a loopback
    // paid-plan response so this test exercises the passkey lifecycle.
    let billing_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let billing_url = format!("http://{}", billing_listener.local_addr().unwrap());
    let billing_router = Router::new().route(
        "/v1/admin/check-usage",
        get(|Query(query): Query<HashMap<String, String>>| {
            assert!(!query.contains_key("api"));
            async { Json(json!({ "can_use": true, "is_free": false })) }
        }),
    );
    let billing_server = tokio::spawn(async move {
        axum::serve(billing_listener, billing_router).await.unwrap();
    });
    app_state.billing_client = Some(crate::billing::BillingClient::new(
        "synthetic-key".into(),
        billing_url,
    ));
    let app_state = Arc::new(app_state);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();
    let email = format!("passkey-api-keys-{marker}@example.com");
    let password = test_credential("passkey-api-keys");

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("API Key Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    // API-key creation is gated on a verified email for spending accounts.
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        crate::models::email_verification::NewEmailVerification::new(user.uuid, 24, true)
            .insert(conn)
            .unwrap();
    }
    let auth = app_state
        .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let password_token = durable_access_token(&user, &auth.auth_context, &app_state);

    let session = SessionId::from_bytes([0xD1; 16]);
    let create_key = |app: &axum::Router, token: &str, name: &str, session: SessionId| {
        let app = app.clone();
        let token = token.to_owned();
        let name = name.to_owned();
        async move {
            send_json(
                app,
                v2_request(
                    "POST",
                    "/protected/api-keys",
                    json!({ "name": name }),
                    session,
                    Some(&token),
                ),
            )
            .await
        }
    };

    // A password session creates an API key before 2FA exists.
    let (status, _, body) =
        create_key(&app, &password_token, &format!("pre-key-{marker}"), session).await;
    assert_eq!(status, StatusCode::OK, "create before enrollment: {body}");
    let pre_enrollment_key = app_state
        .db
        .get_all_user_api_keys_for_user(user.uuid)
        .unwrap()
        .pop()
        .unwrap();

    // Enroll the first passkey: every password session is revoked, but the
    // stored API key must survive untouched.
    let mut authenticator =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enrolled = enroll_first_passkey(
        &app,
        &password_token,
        password,
        "API Key",
        SessionId::from_bytes([0xD2; 16]),
        &authenticator,
    )
    .await;
    let passkey_id = Uuid::parse_str(enrolled["passkey"]["id"].as_str().unwrap()).unwrap();
    let passkey_token = enrolled["access_token"].as_str().unwrap().to_owned();
    let stored_key = app_state
        .db
        .get_all_user_api_keys_for_user(user.uuid)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(stored_key.id, pre_enrollment_key.id);
    assert_eq!(stored_key.key_hash, pre_enrollment_key.key_hash);
    assert!(stored_key.revoked_at.is_none());

    // A full 2FA PasswordPasskey session creates API keys without any
    // passkey step-up.
    let (status, _, body) = create_key(
        &app,
        &passkey_token,
        &format!("twofa-key-{marker}"),
        session,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create on 2FA session: {body}");
    assert_eq!(
        app_state
            .db
            .get_all_user_api_keys_for_user(user.uuid)
            .unwrap()
            .len(),
        2
    );

    // A managed_work_host token is rejected by the user-only JWT middleware.
    let host_pub_hex = hex::encode(
        ed25519_dalek::SigningKey::from_bytes(&[0x9Du8; 32])
            .verifying_key()
            .as_bytes(),
    );
    let host_token = NewToken::new_for_managed_host(
        &user,
        TRANSPORT_V2_MANAGED_HOST_ACCESS,
        Uuid::new_v4(),
        Uuid::new_v4(),
        HostProofAlgorithm::Ed25519,
        &host_pub_hex,
        Utc::now() + chrono::Duration::minutes(10),
        &app_state,
    )
    .unwrap()
    .token;
    let (status, _, _) =
        create_key(&app, &host_token, &format!("host-key-{marker}"), session).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Removing the last passkey reseals the standalone password wrap and
    // returns fresh Password tokens; both API keys survive that transition too.
    let delete_session = SessionId::from_bytes([0xD3; 16]);
    let step_up = complete_passkey_step_up(
        &app,
        &passkey_token,
        password,
        "delete_passkey",
        delete_session,
        user.uuid,
        &mut authenticator,
    )
    .await;
    let (status, _, body) = send_json(
        app.clone(),
        v2_request(
            "DELETE",
            &format!("/protected/passkeys/{passkey_id}"),
            json!({ "step_up_token": step_up["step_up_token"].as_str().unwrap() }),
            delete_session,
            Some(&passkey_token),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "delete last passkey: {body}");
    let api_keys_after_removal = app_state
        .db
        .get_all_user_api_keys_for_user(user.uuid)
        .unwrap();
    assert_eq!(api_keys_after_removal.len(), 2);
    assert!(api_keys_after_removal
        .iter()
        .all(|key| key.revoked_at.is_none() && key.key_hash.is_some()));

    billing_server.abort();
    let _ = billing_server.await;
    let _ = app_state.db.delete_user(&user);
}

async fn redeem_handoff(
    app: &axum::Router,
    issuing_access_token: &str,
    target_session: [u8; 16],
    request_id: [u8; 16],
) -> Value {
    let target_session = SessionId::from_bytes(target_session);
    let request_id = RequestId::from_bytes(request_id);
    let (grant_status, _, grant_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/auth/native-handoff/grant",
            json!({
                "native_session_id": target_session.to_string(),
                "native_request_id": request_id.to_string(),
            }),
            SessionId::from_bytes([0xA0; 16]),
            Some(issuing_access_token),
        ),
    )
    .await;
    assert_eq!(
        grant_status,
        StatusCode::OK,
        "native handoff grant: {grant_body}"
    );
    let (redeem_status, _, redeem_body) = send_json(
        app.clone(),
        v2_request_with_request_id(
            "POST",
            "/auth/native-handoff/redeem",
            json!({ "grant": grant_body["grant"].as_str().unwrap() }),
            target_session,
            None,
            request_id,
        ),
    )
    .await;
    assert_eq!(
        redeem_status,
        StatusCode::OK,
        "native handoff redeem: {redeem_body}"
    );
    redeem_body
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_handoff_child_inherits_issuing_passkey_and_drops_with_it() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    // application_routes does not carry the native-handoff routes; they are
    // merged alongside it in the Transport V2 application.
    let app = crate::application_routes(app_state.clone())
        .merge(crate::web::native_handoff_routes(app_state.clone()));
    let marker = Uuid::new_v4();
    let email = format!("passkey-handoff-{marker}@example.com");
    let password = test_credential("passkey-handoff");

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("Handoff Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();

    // Password-only sign-in; this is also the last moment a password-only
    // durable session can exist, since enrollment deletes the password wrap.
    let login_session = SessionId::from_bytes([0xA0; 16]);
    let (login_status, _, login_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login",
            json!({
                "email": email,
                "password": password,
                "client_id": project.client_id,
            }),
            login_session,
            None,
        ),
    )
    .await;
    assert_eq!(login_status, StatusCode::OK, "login: {login_body}");
    let password_token = login_body["access_token"].as_str().unwrap().to_owned();

    // A handoff from the password-only session mints a child with no passkey
    // binding. Password-only sessions cannot survive first-passkey enrollment
    // (the wrap is replaced and every other session is revoked), so this is
    // the only point at which this child can be created.
    let password_child = redeem_handoff(&app, &password_token, [0xA2; 16], [0xA3; 16]).await;
    let (password_child_claims, _) = validate_token_with_iat(
        password_child["access_token"].as_str().unwrap(),
        &app_state,
        TRANSPORT_V2_USER_ACCESS,
    )
    .unwrap();
    let sid_password_child =
        Uuid::parse_str(password_child_claims.session_id.as_deref().unwrap()).unwrap();
    assert_eq!(
        read_session_record(&app_state, &user, sid_password_child, SessionCategory::User)
            .passkey_id,
        None,
        "handoff child of a password-only session must not carry a passkey id"
    );

    // Enroll the first passkey from the password session; this revokes the
    // password session and the password-only child with PasskeyEnrolled.
    let mut key1 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enroll1 = enroll_first_passkey(
        &app,
        &password_token,
        password,
        "Key 1",
        SessionId::from_bytes([0xA1; 16]),
        &key1,
    )
    .await;
    let pk1_id = Uuid::parse_str(enroll1["passkey"]["id"].as_str().unwrap()).unwrap();
    let pk1_token = enroll1["access_token"].as_str().unwrap().to_owned();
    let (pk1_claims, _) =
        validate_token_with_iat(&pk1_token, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
    let sid_pk1 = Uuid::parse_str(pk1_claims.session_id.as_deref().unwrap()).unwrap();
    let password_child_at_enrollment =
        read_session_record(&app_state, &user, sid_password_child, SessionCategory::User);
    assert_eq!(
        password_child_at_enrollment.revocation_reason,
        Some(RevocationReason::PasskeyEnrolled)
    );

    // A child minted by a handoff from the passkey-bound session inherits the
    // issuing session's passkey binding.
    let passkey_child = redeem_handoff(&app, &pk1_token, [0xA4; 16], [0xA5; 16]).await;
    let child_access = passkey_child["access_token"].as_str().unwrap().to_owned();
    let (child_claims, _) =
        validate_token_with_iat(&child_access, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
    let sid_child = Uuid::parse_str(child_claims.session_id.as_deref().unwrap()).unwrap();
    assert_eq!(
        read_session_record(&app_state, &user, sid_child, SessionCategory::User).passkey_id,
        Some(pk1_id),
        "handoff child of a passkey-bound session must carry the issuing passkey id"
    );

    // Enroll a second passkey so key 1 can be deleted while another remains.
    let mut key2 =
        SoftwareAuthenticator::new(SoftwareCurve::P384, "localhost", "http://localhost:5173");
    let _ = enroll_additional_passkey(
        &app,
        &pk1_token,
        password,
        "Key 2",
        SessionId::from_bytes([0xA6; 16]),
        user.uuid,
        &mut key1,
        &key2,
    )
    .await;
    let pk2_login = login_with_passkey(
        &app,
        &email,
        password,
        project.client_id,
        SessionId::from_bytes([0xA7; 16]),
        user.uuid,
        &mut key2,
    )
    .await;
    let pk2_token = pk2_login["access_token"].as_str().unwrap().to_owned();

    // Delete key 1 while key 2 remains: the passkey-bound handoff child dies
    // with the same revocation reason as any other key-1 session, while the
    // password-only child is untouched.
    let delete_session = SessionId::from_bytes([0xA8; 16]);
    let step_up = complete_passkey_step_up(
        &app,
        &pk2_token,
        password,
        "delete_passkey",
        delete_session,
        user.uuid,
        &mut key2,
    )
    .await;
    let (delete_status, _, delete_body) = send_json(
        app.clone(),
        v2_request(
            "DELETE",
            &format!("/protected/passkeys/{pk1_id}"),
            json!({ "step_up_token": step_up["step_up_token"].as_str().unwrap() }),
            delete_session,
            Some(&pk2_token),
        ),
    )
    .await;
    assert_eq!(delete_status, StatusCode::OK, "delete key 1: {delete_body}");
    // Exactly the two key-1-bound sessions: the issuing session and its handoff
    // child. The password-only child is not counted.
    assert_eq!(delete_body["revoked_sessions"], 2);

    let child_record = read_session_record(&app_state, &user, sid_child, SessionCategory::User);
    assert!(child_record.revoked_at.is_some());
    assert_eq!(
        child_record.revocation_reason,
        Some(RevocationReason::PasskeyRemoved)
    );
    let (child_status, _, _) = send_json(
        app.clone(),
        v2_request(
            "GET",
            "/protected/passkeys",
            json!({}),
            SessionId::from_bytes([0xA9; 16]),
            Some(&child_access),
        ),
    )
    .await;
    assert_eq!(child_status, StatusCode::UNAUTHORIZED);

    // The password-only child is untouched by the passkey deletion: its
    // revocation state is exactly what enrollment left behind.
    let password_child_after =
        read_session_record(&app_state, &user, sid_password_child, SessionCategory::User);
    assert_eq!(
        password_child_after.revoked_at, password_child_at_enrollment.revoked_at,
        "passkey deletion must not re-revoke the password-only handoff child"
    );
    assert_eq!(
        password_child_after.revocation_reason,
        Some(RevocationReason::PasskeyEnrolled)
    );

    // The issuing passkey-bound session is revoked the same way.
    assert_eq!(
        read_session_record(&app_state, &user, sid_pk1, SessionCategory::User).revocation_reason,
        Some(RevocationReason::PasskeyRemoved)
    );

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_rs256_enrollment_reload_and_login_round_trip() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());

    let marker = Uuid::new_v4();
    let email = format!("passkey-rs256-{marker}@example.com");
    let password = test_credential("passkey-rs256");
    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("RSA Passkey Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .expect("user should register");

    let session = SessionId::from_bytes([0x51; 16]);
    let (status, _, login_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2",
            json!({
                "email": email,
                "password": password,
                "client_id": project.client_id,
            }),
            session,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "login/v2: {login_body}");
    assert_eq!(login_body["status"], "authenticated");
    let access_token = login_body["access_token"].as_str().unwrap().to_owned();

    // Enroll a real 2048-bit RS256 passkey through the route.
    let mut authenticator =
        SoftwareAuthenticator::new_rsa(2048, "localhost", "http://localhost:5173");
    let enrollment = enroll_first_passkey(
        &app,
        &access_token,
        password,
        "RSA passkey",
        session,
        &authenticator,
    )
    .await;
    assert_eq!(enrollment["passkey"]["cose_alg"], "rs256");

    // Reload through the login/v2 passkey flow: the row reconstructed from
    // the database must verify a fresh RS256 assertion.
    let login_session = SessionId::from_bytes([0x52; 16]);
    let login = login_with_passkey(
        &app,
        &email,
        password,
        project.client_id,
        login_session,
        user.uuid,
        &mut authenticator,
    )
    .await;
    let login_claims = validate_token_with_iat(
        login["access_token"].as_str().unwrap(),
        &app_state,
        TRANSPORT_V2_USER_ACCESS,
    )
    .unwrap();
    assert_eq!(
        AuthContext::from_claims(&login_claims.0).unwrap().method,
        AuthMethod::PasswordPasskey
    );

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_registration_rejects_framing_and_credential_id_bounds_without_persisting() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());

    let marker = Uuid::new_v4();
    let email = format!("passkey-framing-{marker}@example.com");
    let password = test_credential("passkey-framing");
    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("Framing Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .expect("user should register");

    let session = SessionId::from_bytes([0x61; 16]);
    let (status, _, login_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2",
            json!({
                "email": email,
                "password": password,
                "client_id": project.client_id,
            }),
            session,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "login/v2: {login_body}");
    let token = login_body["access_token"].as_str().unwrap().to_owned();

    // A finish attempt consumes its challenge even when verification fails,
    // so every attempt starts a fresh registration.
    let start_registration = |label: &'static str| {
        let app = app.clone();
        let token = token.clone();
        async move {
            let (st, _, body) = send_json(
                app,
                v2_request(
                    "POST",
                    "/protected/passkeys/register/start",
                    json!({ "current_password": password, "label": label }),
                    session,
                    Some(&token),
                ),
            )
            .await;
            assert_eq!(st, StatusCode::OK, "start: {body}");
            (
                body["challenge_id"].as_str().unwrap().to_owned(),
                body["public_key_options"]["challenge"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        }
    };

    let finish_registration = |challenge_id: String, credential: Value| {
        let app = app.clone();
        let token = token.clone();
        async move {
            send_json(
                app,
                v2_request(
                    "POST",
                    "/protected/passkeys/register/finish",
                    json!({ "challenge_id": challenge_id, "credential": credential }),
                    session,
                    Some(&token),
                ),
            )
            .await
        }
    };

    // Cross-origin client data is rejected before any state change.
    let (challenge_id, challenge_b64) = start_registration("Cross-origin").await;
    let mut cross_origin =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    cross_origin.cross_origin = true;
    let (st, _, body) = finish_registration(
        challenge_id,
        cross_origin.registration_response_json(&challenge_b64),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "crossOrigin: {body}");

    // `topOrigin` is unexpected even for a same-origin top-level call.
    let (challenge_id, challenge_b64) = start_registration("Top origin").await;
    let mut framed =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    framed.top_origin = Some("http://localhost:5173");
    let (st, _, body) = finish_registration(
        challenge_id,
        framed.registration_response_json(&challenge_b64),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "topOrigin: {body}");

    // A credential ID beyond the 1023-byte persistence bound is rejected.
    let (challenge_id, challenge_b64) = start_registration("Oversized id").await;
    let mut oversized_id =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    oversized_id.credential_id = vec![0x42; 1024];
    let (st, _, body) = finish_registration(
        challenge_id,
        oversized_id.registration_response_json(&challenge_b64),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "oversized id: {body}");

    // Nothing was persisted by the rejected attempts.
    let conn = &mut app_state.db.get_pool().get().unwrap();
    let rows: i64 = user_passkeys::table
        .filter(user_passkeys::user_id.eq(user.uuid))
        .count()
        .get_result(conn)
        .expect("passkey row count should read");
    assert_eq!(rows, 0);
    assert_eq!(
        app_state
            .db
            .count_user_seed_wrappings_for_user_and_kind(
                user.uuid,
                CredentialKind::PasswordPasskey.as_str(),
            )
            .unwrap(),
        0
    );

    // A top-level same-origin enrollment still succeeds.
    let (challenge_id, challenge_b64) = start_registration("Clean").await;
    let mut clean =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let (st, _, body) = finish_registration(
        challenge_id,
        clean.registration_response_json(&challenge_b64),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "clean enrollment: {body}");
    assert_eq!(body["passkey"]["cose_alg"], "es256");

    // Login-side framing: the pinned verifier never checks `crossOrigin` on
    // assertions, so this rejection is the route's own top-level guard. The
    // assertions must come from the enrolled key.
    let login_session = SessionId::from_bytes([0x62; 16]);
    let start_login = |email: String, client_id: Uuid| {
        let app = app.clone();
        async move {
            let (st, _, body) = send_json(
                app,
                v2_request(
                    "POST",
                    "/login/v2",
                    json!({
                        "email": email,
                        "password": password,
                        "client_id": client_id,
                    }),
                    login_session,
                    None,
                ),
            )
            .await;
            assert_eq!(st, StatusCode::OK, "login/v2: {body}");
            assert_eq!(body["status"], "passkey_required");
            (
                body["challenge_id"].as_str().unwrap().to_owned(),
                body["public_key_options"]["challenge"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        }
    };

    let (challenge_id, challenge_b64) = start_login(email.clone(), project.client_id).await;
    clean.cross_origin = true;
    clean.sign_count = 1;
    let cross_origin_assertion =
        clean.assertion_response_json(&challenge_b64, Some(user.uuid.as_bytes()));
    let (st, _, body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2/passkey/finish",
            json!({
                "challenge_id": challenge_id,
                "credential": cross_origin_assertion,
            }),
            login_session,
            None,
        ),
    )
    .await;
    assert_eq!(
        st,
        StatusCode::UNAUTHORIZED,
        "cross-origin assertion: {body}"
    );

    // A same-origin top-level assertion still logs in.
    let (challenge_id, challenge_b64) = start_login(email.clone(), project.client_id).await;
    clean.cross_origin = false;
    clean.sign_count = 2;
    let top_level_assertion =
        clean.assertion_response_json(&challenge_b64, Some(user.uuid.as_bytes()));
    let (st, _, body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2/passkey/finish",
            json!({
                "challenge_id": challenge_id,
                "credential": top_level_assertion,
            }),
            login_session,
            None,
        ),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "top-level assertion: {body}");
    assert!(body["access_token"].as_str().is_some());

    let _ = app_state.db.delete_user(&user);
}

/// A password account with its first passkey enrolled, signed in through a
/// durable `PasswordPasskey` session.
struct EnrolledPasskeyAccount {
    user: User,
    email: String,
    password: &'static str,
    access_token: String,
    authenticator: SoftwareAuthenticator,
}

async fn register_enrolled_passkey_account(
    app_state: &AppState,
    app: &axum::Router,
    client_id: Uuid,
    label: &str,
    enrollment_session: SessionId,
) -> EnrolledPasskeyAccount {
    let email = format!("{label}-{}@example.com", Uuid::new_v4());
    let password = test_credential(label);
    let user = app_state
        .register_user(RegisterCredentials {
            name: Some(label.to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id,
        })
        .await
        .expect("user should register");

    let (status, _, login_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2",
            json!({ "email": email, "password": password, "client_id": client_id }),
            enrollment_session,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "password login: {login_body}");
    let password_token = login_body["access_token"].as_str().unwrap();

    let authenticator =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enrolled = enroll_first_passkey(
        app,
        password_token,
        password,
        label,
        enrollment_session,
        &authenticator,
    )
    .await;
    EnrolledPasskeyAccount {
        user,
        email,
        password,
        access_token: enrolled["access_token"].as_str().unwrap().to_owned(),
        authenticator,
    }
}

async fn start_passkey_login(
    app: &axum::Router,
    account: &EnrolledPasskeyAccount,
    client_id: Uuid,
    session_id: SessionId,
) -> (StatusCode, Value) {
    let (status, _, body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2",
            json!({
                "email": account.email,
                "password": account.password,
                "client_id": client_id,
            }),
            session_id,
            None,
        ),
    )
    .await;
    (status, body)
}

async fn finish_passkey_login(
    app: &axum::Router,
    challenge_id: &str,
    credential: Value,
    session_id: SessionId,
) -> (StatusCode, Value) {
    let (status, _, body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2/passkey/finish",
            json!({ "challenge_id": challenge_id, "credential": credential }),
            session_id,
            None,
        ),
    )
    .await;
    (status, body)
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_login_floods_leave_signed_in_owner_able_to_secure_the_account() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    // Small storage caps so the flood reaches them through the real route:
    // each pool holds two challenges per account and three overall.
    const CHALLENGES_PER_USER: usize = 2;
    const CHALLENGES_GLOBAL: usize = 3;
    // Both login budgets admit 20 attempts per 15 minutes.
    const LOGIN_BUDGET: usize = 20;

    let mut state = build_passkey_test_app_state(database_url).await;
    state.passkey_challenges = crate::passkeys::PasskeyChallengeStore::with_limits(
        std::time::Duration::from_secs(300),
        CHALLENGES_PER_USER,
        CHALLENGES_GLOBAL,
    );
    let app_state = Arc::new(state);
    let client_id = first_active_project(&app_state).client_id;
    let app = crate::application_routes(app_state.clone());

    let mut owner = register_enrolled_passkey_account(
        &app_state,
        &app,
        client_id,
        "flood-owner",
        SessionId::from_bytes([0x80; 16]),
    )
    .await;
    let first_target = register_enrolled_passkey_account(
        &app_state,
        &app,
        client_id,
        "flood-target-a",
        SessionId::from_bytes([0x81; 16]),
    )
    .await;
    let second_target = register_enrolled_passkey_account(
        &app_state,
        &app,
        client_id,
        "flood-target-b",
        SessionId::from_bytes([0x82; 16]),
    )
    .await;
    let third_target = register_enrolled_passkey_account(
        &app_state,
        &app,
        client_id,
        "flood-target-c",
        SessionId::from_bytes([0x83; 16]),
    )
    .await;

    // Someone who knows the owner's password spends both of the account's
    // login budgets: every start is charged, and every forged assertion keeps
    // its account reservation.
    let attacker_session = SessionId::from_bytes([0x90; 16]);
    for _ in 0..LOGIN_BUDGET {
        let (status, start) = start_passkey_login(&app, &owner, client_id, attacker_session).await;
        assert_eq!(status, StatusCode::OK, "flood start: {start}");
        let forged = owner
            .authenticator
            .assertion_response_json("Zm9yZ2VkLWNoYWxsZW5nZQ", Some(owner.user.uuid.as_bytes()));
        let challenge_id = start["challenge_id"].as_str().unwrap();
        let (status, body) =
            finish_passkey_login(&app, challenge_id, forged, attacker_session).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "forged finish: {body}");
    }
    let (status, body) = start_passkey_login(&app, &owner, client_id, attacker_session).await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "start limiter: {body}"
    );
    let owner_login_assertions = app_state
        .rate_limits
        .passkey_login_assertion
        .check_available(crate::web::rate_limit::Key::account(owner.user.uuid));
    assert!(
        owner_login_assertions.is_err(),
        "the owner's login assertion budget should be spent"
    );

    // One account fills its per-user login storage.
    let first_session = SessionId::from_bytes([0x91; 16]);
    let (status, first_pending) =
        start_passkey_login(&app, &first_target, client_id, first_session).await;
    assert_eq!(status, StatusCode::OK, "{first_pending}");
    let (status, body) = start_passkey_login(
        &app,
        &first_target,
        client_id,
        SessionId::from_bytes([0x92; 16]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = start_passkey_login(
        &app,
        &first_target,
        client_id,
        SessionId::from_bytes([0x93; 16]),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "per-user storage: {body}"
    );

    // Another account takes the last global login slot, and a third is
    // refused.
    let (status, body) = start_passkey_login(
        &app,
        &second_target,
        client_id,
        SessionId::from_bytes([0x94; 16]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = start_passkey_login(
        &app,
        &third_target,
        client_id,
        SessionId::from_bytes([0x95; 16]),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "global storage: {body}"
    );

    // A throttled finish leaves the pending login challenge in place.
    let pending_challenge_id = first_pending["challenge_id"].as_str().unwrap();
    for _ in 0..LOGIN_BUDGET {
        let bogus = first_target
            .authenticator
            .assertion_response_json("Ym9ndXM", None);
        let (status, _) =
            finish_passkey_login(&app, "unknown-challenge", bogus, first_session).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let genuine = first_target.authenticator.assertion_response_json(
        first_pending["public_key_options"]["challenge"]
            .as_str()
            .unwrap(),
        Some(first_target.user.uuid.as_bytes()),
    );
    let (status, body) =
        finish_passkey_login(&app, pending_challenge_id, genuine, first_session).await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "session limiter: {body}"
    );
    let still_pending = app_state
        .passkey_challenges()
        .login_challenge_account(pending_challenge_id, first_session);
    assert_eq!(still_pending, Some(first_target.user.uuid));

    // Before any window resets, the signed-in owner still adds a passkey and
    // changes the password through step-up.
    let owner_session = SessionId::from_bytes([0xa0; 16]);
    let owner_token = owner.access_token.clone();
    let owner_password = owner.password;
    let owner_id = owner.user.uuid;
    let backup_key =
        SoftwareAuthenticator::new(SoftwareCurve::P384, "localhost", "http://localhost:5173");
    enroll_additional_passkey(
        &app,
        &owner_token,
        owner_password,
        "flood-owner-backup",
        owner_session,
        owner_id,
        &mut owner.authenticator,
        &backup_key,
    )
    .await;

    let step_up = complete_passkey_step_up(
        &app,
        &owner_token,
        owner_password,
        "change_password",
        owner_session,
        owner_id,
        &mut owner.authenticator,
    )
    .await;
    let (status, _, body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/change_password",
            json!({
                "new_password": test_credential("flood-owner-new"),
                "step_up_token": step_up["step_up_token"].as_str().unwrap(),
            }),
            owner_session,
            Some(&owner_token),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "change_password: {body}");

    // Anonymous login traffic is still throttled afterwards.
    let (status, body) =
        start_passkey_login(&app, &third_target, client_id, attacker_session).await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "global storage still full: {body}"
    );
    let owner_login_starts = app_state
        .rate_limits
        .passkey_login_challenge
        .check_available(crate::web::rate_limit::Key::account(owner_id));
    assert!(
        owner_login_starts.is_err(),
        "the owner's login start budget should still be spent"
    );
}

#[derive(diesel::QueryableByName)]
struct PgBackendPid {
    #[diesel(sql_type = diesel::sql_types::Integer)]
    pid: i32,
}

#[derive(diesel::QueryableByName)]
struct WaiterCount {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    count: i64,
}

/// Polls `pg_locks` on a separate connection until another backend is
/// actively blocked waiting on a lock held by `holder_pid`.
fn wait_for_lock_waiter(observer: &mut diesel::PgConnection, holder_pid: i32) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let waiters = diesel::sql_query(
            "SELECT count(*)::bigint AS count \
             FROM pg_locks blocked \
             JOIN pg_locks blocking \
               ON blocking.locktype = blocked.locktype \
              AND blocking.database IS NOT DISTINCT FROM blocked.database \
              AND blocking.relation IS NOT DISTINCT FROM blocked.relation \
              AND blocking.page IS NOT DISTINCT FROM blocked.page \
              AND blocking.tuple IS NOT DISTINCT FROM blocked.tuple \
              AND blocking.virtualxid IS NOT DISTINCT FROM blocked.virtualxid \
              AND blocking.transactionid IS NOT DISTINCT FROM blocked.transactionid \
              AND blocking.classid IS NOT DISTINCT FROM blocked.classid \
              AND blocking.objid IS NOT DISTINCT FROM blocked.objid \
              AND blocking.objsubid IS NOT DISTINCT FROM blocked.objsubid \
              AND blocking.pid <> blocked.pid \
             WHERE NOT blocked.granted \
               AND blocking.granted \
               AND blocking.pid = $1",
        )
        .bind::<diesel::sql_types::Integer, _>(holder_pid)
        .get_result::<WaiterCount>(observer)
        .expect("pg_locks query should succeed")
        .count;
        if waiters >= 1 {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for peer transaction to block on users FOR UPDATE (holder_pid={holder_pid})"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn pg_backend_pid(conn: &mut diesel::PgConnection) -> i32 {
    diesel::sql_query("SELECT pg_backend_pid() AS pid")
        .get_result::<PgBackendPid>(conn)
        .expect("pg_backend_pid should succeed")
        .pid
}

fn count_active_user_sessions(app_state: &AppState, user: &User, now: i64) -> usize {
    let deployment = app_state.app_mode.to_string();
    let conn = &mut app_state.db.get_pool().get().unwrap();
    let rows = crate::models::schema::auth_sessions::table
        .filter(crate::models::schema::auth_sessions::user_id.eq(user.uuid))
        .filter(crate::models::schema::auth_sessions::category.eq(SessionCategory::User.as_str()))
        .load::<AuthSessionRow>(conn)
        .unwrap();
    rows.into_iter()
        .filter(|row| {
            let binding = SessionBinding {
                session_id: row.session_id,
                user_id: user.uuid,
                project_id: user.project_id,
                deployment: &deployment,
                category: SessionCategory::User,
            };
            binding
                .open(&app_state.enclave_key, &row.ciphertext)
                .map(|record| record.is_active(now))
                .unwrap_or(false)
        })
        .count()
}

fn open_user_lock_barrier(database_url: &str, user_id: Uuid) -> (diesel::PgConnection, i32) {
    let mut conn = diesel::PgConnection::establish(database_url).unwrap();
    let pid = pg_backend_pid(&mut conn);
    conn.batch_execute("BEGIN").unwrap();
    crate::models::schema::users::table
        .filter(crate::models::schema::users::uuid.eq(user_id))
        .select(crate::models::schema::users::id)
        .for_update()
        .first::<i32>(&mut conn)
        .unwrap();
    (conn, pid)
}

fn build_register_finish_request(
    authenticator: &SoftwareAuthenticator,
    start_body: &Value,
    session_id: SessionId,
    access_token: &str,
) -> Request<Body> {
    let challenge_id = start_body["challenge_id"].as_str().unwrap();
    let challenge_b64 = start_body["public_key_options"]["challenge"]
        .as_str()
        .unwrap();
    let credential_json = authenticator.registration_response_json(challenge_b64);
    v2_request(
        "POST",
        "/protected/passkeys/register/finish",
        json!({
            "challenge_id": challenge_id,
            "credential": credential_json,
        }),
        session_id,
        Some(access_token),
    )
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_login_finish_throttles_the_account_and_refunds_server_failures() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    // A small assertion budget keeps the flood short. Every attempt below
    // uses a fresh transport session, so only the account bucket can fill.
    const ASSERTION_BUDGET: usize = 2;
    let mut state = build_passkey_test_app_state(database_url).await;
    state.rate_limits.passkey_login_assertion = Arc::new(crate::web::rate_limit::Limiter::new(
        "passkey_login_assertion",
        crate::web::rate_limit::Policy {
            limit: ASSERTION_BUDGET,
            window: std::time::Duration::from_secs(15 * 60),
            cooldown: None,
            max_keys: 64,
            evict_unblocked_on_full: true,
        },
    ));
    let app_state = Arc::new(state);
    let client_id = first_active_project(&app_state).client_id;
    let app = crate::application_routes(app_state.clone());
    let limiter = &app_state.rate_limits.passkey_login_assertion;

    // 1. Forged assertions from separate sessions spend the account budget,
    //    and the next finish is refused on a session that has budget left.
    let target = register_enrolled_passkey_account(
        &app_state,
        &app,
        client_id,
        "finish-account-limit",
        SessionId::from_bytes([0xb0; 16]),
    )
    .await;
    for byte in 0xb1..0xb1 + ASSERTION_BUDGET as u8 {
        let session = SessionId::from_bytes([byte; 16]);
        let (status, start) = start_passkey_login(&app, &target, client_id, session).await;
        assert_eq!(status, StatusCode::OK, "start: {start}");
        let forged = target
            .authenticator
            .assertion_response_json("Zm9yZ2Vk", Some(target.user.uuid.as_bytes()));
        let (status, body) = finish_passkey_login(
            &app,
            start["challenge_id"].as_str().unwrap(),
            forged,
            session,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "forged finish: {body}");
    }
    let fresh_session = SessionId::from_bytes([0xbf; 16]);
    let (status, pending) = start_passkey_login(&app, &target, client_id, fresh_session).await;
    assert_eq!(status, StatusCode::OK, "start: {pending}");
    let challenge_id = pending["challenge_id"].as_str().unwrap();
    let genuine = target.authenticator.assertion_response_json(
        pending["public_key_options"]["challenge"].as_str().unwrap(),
        Some(target.user.uuid.as_bytes()),
    );
    let (status, body) = finish_passkey_login(&app, challenge_id, genuine, fresh_session).await;
    assert_eq!(
        status,
        StatusCode::TOO_MANY_REQUESTS,
        "account limiter: {body}"
    );
    assert!(
        limiter
            .check_available(crate::web::rate_limit::Key::transport_session(
                fresh_session
            ))
            .is_ok(),
        "the refused session still has assertion budget"
    );
    assert_eq!(
        app_state
            .passkey_challenges()
            .login_challenge_account(challenge_id, fresh_session),
        Some(target.user.uuid),
        "a throttled finish leaves the challenge pending"
    );

    // 2. A finish that fails on the server refunds the account's attempt:
    //    more server failures than the budget holds still leave the budget
    //    whole. An orphan wrap added after each start makes the finish's
    //    passkey-state check fail with 500.
    let mut owner = register_enrolled_passkey_account(
        &app_state,
        &app,
        client_id,
        "finish-refund",
        SessionId::from_bytes([0xc0; 16]),
    )
    .await;
    let owner_wrap = app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(
            owner.user.uuid,
            CredentialKind::PasswordPasskey.as_str(),
        )
        .unwrap()
        .remove(0);
    for byte in 0xc1..=0xc1 + ASSERTION_BUDGET as u8 {
        let session = SessionId::from_bytes([byte; 16]);
        let (status, start) = start_passkey_login(&app, &owner, client_id, session).await;
        assert_eq!(status, StatusCode::OK, "start: {start}");
        let orphan = {
            let conn = &mut app_state.db.get_pool().get().unwrap();
            NewUserSeedWrapping::new(
                owner.user.uuid,
                CredentialKind::PasswordPasskey.as_str(),
                vec![byte; 32],
                crate::seed_wrapping::SEED_WRAP_VERSION_V1,
                owner_wrap.seed_enc.clone(),
            )
            .insert(conn)
            .unwrap()
        };
        let assertion = owner.authenticator.assertion_response_json(
            start["public_key_options"]["challenge"].as_str().unwrap(),
            Some(owner.user.uuid.as_bytes()),
        );
        let (status, body) = finish_passkey_login(
            &app,
            start["challenge_id"].as_str().unwrap(),
            assertion,
            session,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "orphan wrap finish: {body}"
        );
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::delete(user_seed_wrappings::table.find(orphan.id))
            .execute(conn)
            .unwrap();
    }
    assert!(
        limiter
            .check_available(crate::web::rate_limit::Key::account(owner.user.uuid))
            .is_ok(),
        "server failures must not spend the account's assertion budget"
    );
    let login = login_with_passkey(
        &app,
        &owner.email,
        owner.password,
        client_id,
        SessionId::from_bytes([0xcf; 16]),
        owner.user.uuid,
        &mut owner.authenticator,
    )
    .await;
    assert!(login["access_token"].is_string());

    let _ = app_state.db.delete_user(&target.user);
    let _ = app_state.db.delete_user(&owner.user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_enroll_first_passkey_rolls_back_revocation_and_writes_on_replacement_insert_failure() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let email = format!("passkey-first-rollback-{marker}@example.com");
    let password = test_credential("passkey-first-rollback");

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("Rollback Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let auth = app_state
        .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let original_seed = app_state
        .decrypt_seed_for_auth_context(&user, &auth.auth_context)
        .unwrap();
    let pw_snapshot = app_state
        .verify_user_password(&user, password.to_owned())
        .await
        .unwrap()
        .unwrap();

    let (caller_sid, _, _) = issue_durable_user_tokens(
        &user,
        &auth.auth_context,
        &app_state,
        Some("maple-web".to_owned()),
        UserSessionIssuanceGuard::None,
    )
    .unwrap();
    let (sibling_sid, _, _) = issue_durable_user_tokens(
        &user,
        &auth.auth_context,
        &app_state,
        Some("maple-desktop".to_owned()),
        UserSessionIssuanceGuard::None,
    )
    .unwrap();
    let host_sid = insert_test_managed_host_session(&app_state, &user, 0x61);

    let authenticator =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let canonical_pk = canonical_public_key_bytes(&authenticator.expected_cose_key()).unwrap();
    let (identifier_kind, normalized_identifier) =
        AppState::password_login_identifier_for_user(&user);
    let facts = PasswordPasskeyFacts {
        login_identifier_kind: identifier_kind,
        normalized_login_identifier: &normalized_identifier,
        decrypted_password_verifier: &pw_snapshot.verifier,
        rp_id: "localhost",
        credential_id: &authenticator.credential_id,
        canonical_public_key: &canonical_pk,
    };
    let wrapping = crate::seed_wrapping::new_password_passkey_seed_wrapping(
        &app_state.enclave_key,
        &user,
        &facts,
        &original_seed,
    )
    .unwrap();
    let auth_binding = crate::seed_wrapping::compute_password_passkey_auth_binding(
        &app_state.enclave_key,
        user.project_id,
        user.uuid,
        &facts,
    )
    .unwrap();
    let lookup_hash = crate::seed_wrapping::passkey_credential_lookup_hash(
        &app_state.enclave_key,
        user.project_id,
        user.uuid,
        "localhost",
        &authenticator.credential_id,
    )
    .unwrap();
    let passkey_id = Uuid::new_v4();
    let new_passkey = NewUserPasskey {
        id: passkey_id,
        project_id: user.project_id,
        user_id: user.uuid,
        rp_id: "localhost".to_owned(),
        credential_id: authenticator.credential_id.clone(),
        cose_alg: "es256".to_owned(),
        public_key_data: canonical_pk.clone(),
        sign_count: 0,
        transports: Vec::new(),
        backup_eligible: true,
        backup_state: false,
        label: "Primary Key".to_owned(),
    };
    let new_auth_context = AuthContext::new(
        AuthMethod::PasswordPasskey,
        user.project_id,
        *auth_binding.as_bytes(),
    );
    let attribution =
        crate::auth_sessions::PasskeySessionAttribution::new(passkey_id, *lookup_hash.as_bytes());
    let valid_session = crate::jwt::prepare_durable_user_session(
        &user,
        &new_auth_context,
        &app_state,
        Some("maple-web".to_owned()),
        Some(attribution),
    )
    .unwrap();

    // Force insert_user_session_in_tx to fail after passkey/wrap writes and
    // revocation by colliding with an already-existing session_id primary key.
    let mut colliding_row = valid_session.row.clone();
    colliding_row.session_id = sibling_sid;
    let deployment = app_state.app_mode.to_string();
    let err = app_state
        .db
        .enroll_first_passkey_atomic(
            user.uuid,
            user.project_id,
            caller_sid,
            user.email.as_deref(),
            &pw_snapshot.password_enc,
            new_passkey.clone(),
            wrapping.clone(),
            &colliding_row,
            &deployment,
            &app_state.enclave_key,
            valid_session.approved_at,
            &crate::db::FirstEnrollmentBudget::default_now(),
        )
        .unwrap_err();
    assert!(
        matches!(err, crate::db::DBError::AuthSessionAlreadyExists),
        "expected AuthSessionAlreadyExists on colliding replacement row, got: {err:?}"
    );

    // Every prior write inside the transaction must have rolled back cleanly.
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(user.uuid)
            .unwrap(),
        0
    );
    assert!(app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(
            user.uuid,
            CredentialKind::PasswordPasskey.as_str()
        )
        .unwrap()
        .is_empty());
    assert_eq!(
        app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(user.uuid, CredentialKind::Password.as_str())
            .unwrap()
            .len(),
        1
    );
    assert!(
        app_state
            .db
            .get_user_by_uuid(user.uuid)
            .unwrap()
            .legacy_tokens_revoked_before
            .is_none(),
        "legacy token cutoff bump must roll back with replacement-insert failure"
    );
    for (sid, category) in [
        (caller_sid, SessionCategory::User),
        (sibling_sid, SessionCategory::User),
        (host_sid, SessionCategory::ManagedWorkHost),
    ] {
        assert!(
            read_session_record(&app_state, &user, sid, category)
                .revoked_at
                .is_none(),
            "session {sid} revocation must roll back when replacement insertion fails"
        );
    }

    // With a non-colliding replacement session row, enrollment succeeds,
    // revokes every prior user + managed_work_host session, and leaves exactly
    // one active replacement session with matching passkey attribution.
    let enrolled = app_state
        .db
        .enroll_first_passkey_atomic(
            user.uuid,
            user.project_id,
            caller_sid,
            user.email.as_deref(),
            &pw_snapshot.password_enc,
            new_passkey,
            wrapping,
            &valid_session.row,
            &deployment,
            &app_state.enclave_key,
            valid_session.approved_at,
            &crate::db::FirstEnrollmentBudget::default_now(),
        )
        .unwrap();
    assert_eq!(enrolled.id, passkey_id);
    assert_eq!(
        count_active_user_sessions(&app_state, &user, valid_session.approved_at),
        1
    );
    for (sid, category) in [
        (caller_sid, SessionCategory::User),
        (sibling_sid, SessionCategory::User),
        (host_sid, SessionCategory::ManagedWorkHost),
    ] {
        let record = read_session_record(&app_state, &user, sid, category);
        assert_eq!(
            record.revocation_reason,
            Some(RevocationReason::PasskeyEnrolled)
        );
    }
    let replacement = read_session_record(
        &app_state,
        &user,
        valid_session.session_id,
        SessionCategory::User,
    );
    assert!(replacement.revoked_at.is_none());
    assert_eq!(
        replacement.passkey_attribution().unwrap(),
        Some(attribution)
    );

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_enroll_first_passkey_barrier_races_logout_and_revoke_others_in_both_orders() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url.clone()).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone())
        .merge(crate::web::managed_host_routes(app_state.clone()));
    let deployment = app_state.app_mode.to_string();

    for (competing_revocation, tag) in [("logout", "lo"), ("revoke_others", "ro")] {
        // Order A: revocation commits FIRST while register/finish is paused on
        // `users FOR UPDATE` after passing JWT middleware and route pre-checks.
        let marker = Uuid::new_v4();
        let email = format!("pk-b1a-{tag}-{marker}@example.com");
        let password = test_credential("passkey-barrier-first-a");
        let user = app_state
            .register_user(RegisterCredentials {
                name: Some("Barrier First A".to_owned()),
                email: Some(email.clone()),
                password: password.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let auth = app_state
            .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let (caller_sid, caller_access, _) = issue_durable_user_tokens(
            &user,
            &auth.auth_context,
            &app_state,
            Some("maple-web".to_owned()),
            UserSessionIssuanceGuard::None,
        )
        .unwrap();
        let (sibling_sid, _, _) = issue_durable_user_tokens(
            &user,
            &auth.auth_context,
            &app_state,
            Some("maple-desktop".to_owned()),
            UserSessionIssuanceGuard::None,
        )
        .unwrap();
        let host_sid = insert_test_managed_host_session(&app_state, &user, 0x62);

        let reg_transport = SessionId::from_bytes([0xC1; 16]);
        let (start_st, _, start_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({ "current_password": password, "label": "Race Key" }),
                reg_transport,
                Some(&caller_access.token),
            ),
        )
        .await;
        assert_eq!(start_st, StatusCode::OK, "start: {start_body}");

        let authenticator =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let finish_req = build_register_finish_request(
            &authenticator,
            &start_body,
            reg_transport,
            &caller_access.token,
        );

        let (mut barrier_conn, barrier_pid) = open_user_lock_barrier(&database_url, user.uuid);
        let mut observer_conn = diesel::PgConnection::establish(&database_url).unwrap();

        let app_clone = app.clone();
        let finish_handle = tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(send_json(app_clone, finish_req))
        });

        let (finish_st, _, finish_body) = {
            // Wait until register/finish passes JWT middleware + pre-check and
            // blocks on our users FOR UPDATE lock inside enroll_first_passkey_atomic.
            wait_for_lock_waiter(&mut observer_conn, barrier_pid);

            let now = Utc::now().timestamp();
            match competing_revocation {
                "logout" => {
                    let outcome = AuthSessionRow::revoke_atomic(
                        &mut barrier_conn,
                        caller_sid,
                        user.uuid,
                        user.project_id,
                        &deployment,
                        &app_state.enclave_key,
                        SessionCategory::User,
                        RevocationReason::Logout,
                        now,
                    )
                    .unwrap();
                    assert!(matches!(
                        outcome,
                        crate::models::auth_sessions::RevokeSessionOutcome::Revoked(_)
                    ));
                }
                "revoke_others" => {
                    let outcome = AuthSessionRow::revoke_other_sessions_atomic(
                        &mut barrier_conn,
                        user.uuid,
                        user.project_id,
                        &deployment,
                        &app_state.enclave_key,
                        Some(sibling_sid),
                        false,
                        now,
                    )
                    .unwrap();
                    assert_eq!(outcome.revoked_user_count, 1);
                }
                _ => unreachable!(),
            }
            barrier_conn.batch_execute("COMMIT").unwrap();
            finish_handle.await.unwrap()
        };

        assert_eq!(
            finish_st,
            StatusCode::UNAUTHORIZED,
            "{competing_revocation}-first must reject enrollment with 401: {finish_body}"
        );
        assert_eq!(
            app_state
                .db
                .count_user_passkeys_for_user(user.uuid)
                .unwrap(),
            0,
            "{competing_revocation}-first must write zero passkeys"
        );
        assert!(app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(
                user.uuid,
                CredentialKind::PasswordPasskey.as_str()
            )
            .unwrap()
            .is_empty());
        assert_eq!(
            app_state
                .db
                .get_user_seed_wrappings_for_user_and_kind(
                    user.uuid,
                    CredentialKind::Password.as_str()
                )
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            count_active_user_sessions(&app_state, &user, Utc::now().timestamp()),
            1,
            "only the surviving sibling session should remain active"
        );
        assert!(
            read_session_record(&app_state, &user, sibling_sid, SessionCategory::User)
                .revoked_at
                .is_none()
        );
        assert!(read_session_record(
            &app_state,
            &user,
            host_sid,
            SessionCategory::ManagedWorkHost
        )
        .revoked_at
        .is_none());
        let _ = app_state.db.delete_user(&user);

        // Order B: enrollment commits FIRST after passing the same barrier,
        // then the competing revocation runs serially.
        let marker_b = Uuid::new_v4();
        let email_b = format!("pk-b1b-{tag}-{marker_b}@example.com");
        let user_b = app_state
            .register_user(RegisterCredentials {
                name: Some("Barrier First B".to_owned()),
                email: Some(email_b.clone()),
                password: password.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let auth_b = app_state
            .authenticate_user(Some(email_b.clone()), None, password.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let (caller_sid_b, caller_access_b, _) = issue_durable_user_tokens(
            &user_b,
            &auth_b.auth_context,
            &app_state,
            Some("maple-web".to_owned()),
            UserSessionIssuanceGuard::None,
        )
        .unwrap();
        let (sibling_sid_b, sibling_access_b, _) = issue_durable_user_tokens(
            &user_b,
            &auth_b.auth_context,
            &app_state,
            Some("maple-desktop".to_owned()),
            UserSessionIssuanceGuard::None,
        )
        .unwrap();
        let host_sid_b = insert_test_managed_host_session(&app_state, &user_b, 0x63);

        let reg_transport_b = SessionId::from_bytes([0xC2; 16]);
        let (start_st_b, _, start_body_b) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({ "current_password": password, "label": "Race Key B" }),
                reg_transport_b,
                Some(&caller_access_b.token),
            ),
        )
        .await;
        assert_eq!(start_st_b, StatusCode::OK);

        let auth_key_b =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let finish_req_b = build_register_finish_request(
            &auth_key_b,
            &start_body_b,
            reg_transport_b,
            &caller_access_b.token,
        );

        let (mut barrier_conn_b, barrier_pid_b) =
            open_user_lock_barrier(&database_url, user_b.uuid);

        let app_clone_b = app.clone();
        let finish_handle_b = tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(send_json(app_clone_b, finish_req_b))
        });
        wait_for_lock_waiter(&mut observer_conn, barrier_pid_b);
        // Release without revoking so enrollment commits first.
        barrier_conn_b.batch_execute("ROLLBACK").unwrap();
        let (finish_st_b, _, finish_body_b) = finish_handle_b.await.unwrap();
        assert_eq!(
            finish_st_b,
            StatusCode::OK,
            "enrollment-first ({competing_revocation}) must succeed: {finish_body_b}"
        );
        let (new_claims_b, _) = validate_token_with_iat(
            finish_body_b["access_token"].as_str().unwrap(),
            &app_state,
            TRANSPORT_V2_USER_ACCESS,
        )
        .unwrap();
        let replacement_sid_b =
            Uuid::parse_str(new_claims_b.session_id.as_deref().unwrap()).unwrap();

        // Run the competing revocation after enrollment committed.
        match competing_revocation {
            "logout" => {
                let conn = &mut app_state.db.get_pool().get().unwrap();
                let outcome = AuthSessionRow::revoke_atomic(
                    conn,
                    caller_sid_b,
                    user_b.uuid,
                    user_b.project_id,
                    &deployment,
                    &app_state.enclave_key,
                    SessionCategory::User,
                    RevocationReason::Logout,
                    Utc::now().timestamp(),
                )
                .unwrap();
                assert!(matches!(
                    outcome,
                    crate::models::auth_sessions::RevokeSessionOutcome::AlreadyRevoked(_)
                ));
            }
            "revoke_others" => {
                let (st, _, _) = send_json(
                    app.clone(),
                    v2_request(
                        "POST",
                        "/v1/sessions/revoke-others",
                        json!({ "include_managed_hosts": false }),
                        SessionId::from_bytes([0xC3; 16]),
                        Some(&sibling_access_b.token),
                    ),
                )
                .await;
                assert_eq!(st, StatusCode::UNAUTHORIZED);
            }
            _ => unreachable!(),
        }
        assert_eq!(
            count_active_user_sessions(&app_state, &user_b, Utc::now().timestamp()),
            1
        );
        assert!(read_session_record(
            &app_state,
            &user_b,
            replacement_sid_b,
            SessionCategory::User
        )
        .revoked_at
        .is_none());
        assert_eq!(
            read_session_record(&app_state, &user_b, sibling_sid_b, SessionCategory::User)
                .revocation_reason,
            Some(RevocationReason::PasskeyEnrolled)
        );
        assert_eq!(
            read_session_record(
                &app_state,
                &user_b,
                host_sid_b,
                SessionCategory::ManagedWorkHost
            )
            .revocation_reason,
            Some(RevocationReason::PasskeyEnrolled)
        );

        let _ = app_state.db.delete_user(&user_b);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_enroll_additional_passkey_barrier_races_session_revocation_and_approving_key_delete() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url.clone()).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone())
        .merge(crate::web::managed_host_routes(app_state.clone()));
    let deployment = app_state.app_mode.to_string();

    for (scenario, tag) in [
        ("logout", "lo"),
        ("revoke_others", "ro"),
        ("delete_approving_key", "dk"),
    ] {
        // Order A: competing revocation or approving-key deletion commits FIRST
        // while register/finish for Key 3 is paused on users FOR UPDATE.
        let marker = Uuid::new_v4();
        let email = format!("pk-b2a-{tag}-{marker}@example.com");
        let password = test_credential("passkey-barrier-add-a");
        let user = app_state
            .register_user(RegisterCredentials {
                name: Some("Barrier Add A".to_owned()),
                email: Some(email.clone()),
                password: password.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let init_auth = app_state
            .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let init_token = durable_access_token(&user, &init_auth.auth_context, &app_state);

        let mut key1 =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let enroll1 = enroll_first_passkey(
            &app,
            &init_token,
            password,
            "Key 1",
            SessionId::from_bytes([0xD1; 16]),
            &key1,
        )
        .await;
        let pk1_id = Uuid::parse_str(enroll1["passkey"]["id"].as_str().unwrap()).unwrap();
        let key1_token = enroll1["access_token"].as_str().unwrap().to_owned();
        let (key1_claims, _) =
            validate_token_with_iat(&key1_token, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
        let key1_sid = Uuid::parse_str(key1_claims.session_id.as_deref().unwrap()).unwrap();

        let mut key2 =
            SoftwareAuthenticator::new(SoftwareCurve::P384, "localhost", "http://localhost:5173");
        let enroll2 = enroll_additional_passkey(
            &app,
            &key1_token,
            password,
            "Key 2",
            SessionId::from_bytes([0xD2; 16]),
            user.uuid,
            &mut key1,
            &key2,
        )
        .await;
        let pk2_id = Uuid::parse_str(enroll2["passkey"]["id"].as_str().unwrap()).unwrap();

        // Sign in with Key 2 so we have an active durable session backed by Key 2.
        let key2_login = login_with_passkey(
            &app,
            &email,
            password,
            project.client_id,
            SessionId::from_bytes([0xD3; 16]),
            user.uuid,
            &mut key2,
        )
        .await;
        let key2_token = key2_login["access_token"].as_str().unwrap().to_owned();
        let (key2_claims, _) =
            validate_token_with_iat(&key2_token, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
        let key2_sid = Uuid::parse_str(key2_claims.session_id.as_deref().unwrap()).unwrap();

        // Use key2's durable session to start registration of Key 3, but approve
        // step-up with Key 1 so deleting Key 1 leaves key2's caller session alive
        // and exercises the commit-time approving-key check (409) distinctly from
        // caller-session revocation (401).
        let reg_transport = SessionId::from_bytes([0xD4; 16]);
        let step_up = complete_passkey_step_up(
            &app,
            &key2_token,
            password,
            "register_passkey",
            reg_transport,
            user.uuid,
            &mut key1,
        )
        .await;
        assert_eq!(step_up["passkey_id"], pk1_id.to_string());

        let (start_st, _, start_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({
                    "step_up_token": step_up["step_up_token"].as_str().unwrap(),
                    "label": "Key 3 Race",
                }),
                reg_transport,
                Some(&key2_token),
            ),
        )
        .await;
        assert_eq!(start_st, StatusCode::OK, "start3: {start_body}");

        let key3 =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let finish_req =
            build_register_finish_request(&key3, &start_body, reg_transport, &key2_token);

        let pk1_row = app_state
            .db
            .get_user_passkey_by_id(user.uuid, pk1_id)
            .unwrap()
            .unwrap();
        let pk1_lookup = crate::seed_wrapping::passkey_credential_lookup_hash(
            &app_state.enclave_key,
            user.project_id,
            user.uuid,
            &pk1_row.rp_id,
            &pk1_row.credential_id,
        )
        .unwrap();

        let (mut barrier_conn, barrier_pid) = open_user_lock_barrier(&database_url, user.uuid);
        let mut observer_conn = diesel::PgConnection::establish(&database_url).unwrap();

        let app_clone = app.clone();
        let finish_handle = tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(send_json(app_clone, finish_req))
        });
        wait_for_lock_waiter(&mut observer_conn, barrier_pid);

        let now = Utc::now().timestamp();
        match scenario {
            "logout" => {
                AuthSessionRow::revoke_atomic(
                    &mut barrier_conn,
                    key2_sid,
                    user.uuid,
                    user.project_id,
                    &deployment,
                    &app_state.enclave_key,
                    SessionCategory::User,
                    RevocationReason::Logout,
                    now,
                )
                .unwrap();
            }
            "revoke_others" => {
                let outcome = AuthSessionRow::revoke_other_sessions_atomic(
                    &mut barrier_conn,
                    user.uuid,
                    user.project_id,
                    &deployment,
                    &app_state.enclave_key,
                    Some(key1_sid),
                    false,
                    now,
                )
                .unwrap();
                assert_eq!(outcome.revoked_user_count, 1);
            }
            "delete_approving_key" => {
                crate::models::user_passkeys::UserPasskey::delete_by_id_for_user(
                    &mut barrier_conn,
                    user.uuid,
                    pk1_id,
                )
                .unwrap();
                let deleted_wraps =
                    crate::models::user_seed_wrappings::UserSeedWrapping::delete_by_credential(
                        &mut barrier_conn,
                        user.uuid,
                        CredentialKind::PasswordPasskey.as_str(),
                        pk1_lookup.as_bytes(),
                        SEED_WRAP_VERSION_V1,
                    )
                    .unwrap();
                assert_eq!(deleted_wraps, 1);
                AuthSessionRow::revoke_user_sessions_for_passkey_in_tx(
                    &mut barrier_conn,
                    user.uuid,
                    user.project_id,
                    &deployment,
                    &app_state.enclave_key,
                    pk1_lookup.as_bytes(),
                    now,
                )
                .unwrap();
            }
            _ => unreachable!(),
        }
        barrier_conn.batch_execute("COMMIT").unwrap();
        let (finish_st, _, finish_body) = finish_handle.await.unwrap();

        match scenario {
            "logout" | "revoke_others" => {
                assert_eq!(
                    finish_st,
                    StatusCode::UNAUTHORIZED,
                    "{scenario}-first must reject additional enrollment with 401: {finish_body}"
                );
                assert_eq!(
                    app_state
                        .db
                        .count_user_passkeys_for_user(user.uuid)
                        .unwrap(),
                    2
                );
                assert_eq!(
                    app_state
                        .db
                        .get_user_seed_wrappings_for_user_and_kind(
                            user.uuid,
                            CredentialKind::PasswordPasskey.as_str()
                        )
                        .unwrap()
                        .len(),
                    2
                );
            }
            "delete_approving_key" => {
                assert_eq!(
                    finish_st,
                    StatusCode::CONFLICT,
                    "deleting approving key first must reject additional enrollment with 409: {finish_body}"
                );
                let remaining = app_state.db.get_user_passkeys_for_user(user.uuid).unwrap();
                assert_eq!(remaining.len(), 1);
                assert_eq!(remaining[0].id, pk2_id);
                assert_eq!(
                    app_state
                        .db
                        .get_user_seed_wrappings_for_user_and_kind(
                            user.uuid,
                            CredentialKind::PasswordPasskey.as_str()
                        )
                        .unwrap()
                        .len(),
                    1
                );
                assert!(
                    read_session_record(&app_state, &user, key2_sid, SessionCategory::User)
                        .revoked_at
                        .is_none()
                );
            }
            _ => unreachable!(),
        }
        let _ = app_state.db.delete_user(&user);

        // Order B: additional enrollment commits FIRST after passing the barrier,
        // then the competing logout / revoke-others / delete-approving-key commits.
        let marker_b = Uuid::new_v4();
        let email_b = format!("pk-b2b-{tag}-{marker_b}@example.com");
        let user_b = app_state
            .register_user(RegisterCredentials {
                name: Some("Barrier Add B".to_owned()),
                email: Some(email_b.clone()),
                password: password.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let init_auth_b = app_state
            .authenticate_user(Some(email_b.clone()), None, password.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let init_token_b = durable_access_token(&user_b, &init_auth_b.auth_context, &app_state);

        let mut key1_b =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let enroll1_b = enroll_first_passkey(
            &app,
            &init_token_b,
            password,
            "Key 1",
            SessionId::from_bytes([0xD5; 16]),
            &key1_b,
        )
        .await;
        let pk1_id_b = Uuid::parse_str(enroll1_b["passkey"]["id"].as_str().unwrap()).unwrap();
        let key1_token_b = enroll1_b["access_token"].as_str().unwrap().to_owned();
        let (key1_claims_b, _) =
            validate_token_with_iat(&key1_token_b, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
        let key1_sid_b = Uuid::parse_str(key1_claims_b.session_id.as_deref().unwrap()).unwrap();

        let mut key2_b =
            SoftwareAuthenticator::new(SoftwareCurve::P384, "localhost", "http://localhost:5173");
        let enroll2_b = enroll_additional_passkey(
            &app,
            &key1_token_b,
            password,
            "Key 2",
            SessionId::from_bytes([0xD6; 16]),
            user_b.uuid,
            &mut key1_b,
            &key2_b,
        )
        .await;
        let pk2_id_b = Uuid::parse_str(enroll2_b["passkey"]["id"].as_str().unwrap()).unwrap();
        let key2_login_b = login_with_passkey(
            &app,
            &email_b,
            password,
            project.client_id,
            SessionId::from_bytes([0xD7; 16]),
            user_b.uuid,
            &mut key2_b,
        )
        .await;
        let key2_token_b = key2_login_b["access_token"].as_str().unwrap().to_owned();
        let (key2_claims_b, _) =
            validate_token_with_iat(&key2_token_b, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
        let key2_sid_b = Uuid::parse_str(key2_claims_b.session_id.as_deref().unwrap()).unwrap();

        let reg_transport_b = SessionId::from_bytes([0xD8; 16]);
        let step_up_b = complete_passkey_step_up(
            &app,
            &key2_token_b,
            password,
            "register_passkey",
            reg_transport_b,
            user_b.uuid,
            &mut key1_b,
        )
        .await;
        let (start_st_b, _, start_body_b) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({
                    "step_up_token": step_up_b["step_up_token"].as_str().unwrap(),
                    "label": "Key 3 Serial",
                }),
                reg_transport_b,
                Some(&key2_token_b),
            ),
        )
        .await;
        assert_eq!(start_st_b, StatusCode::OK);

        let key3_b =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let finish_req_b =
            build_register_finish_request(&key3_b, &start_body_b, reg_transport_b, &key2_token_b);

        let (mut barrier_conn_b, barrier_pid_b) =
            open_user_lock_barrier(&database_url, user_b.uuid);

        let app_clone_b = app.clone();
        let finish_handle_b = tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(send_json(app_clone_b, finish_req_b))
        });
        wait_for_lock_waiter(&mut observer_conn, barrier_pid_b);
        barrier_conn_b.batch_execute("ROLLBACK").unwrap();

        let (finish_st_b, _, finish_body_b) = finish_handle_b.await.unwrap();
        assert_eq!(
            finish_st_b,
            StatusCode::OK,
            "enrollment-first ({scenario}) must succeed: {finish_body_b}"
        );
        let pk3_id_b = Uuid::parse_str(finish_body_b["passkey"]["id"].as_str().unwrap()).unwrap();
        assert_eq!(
            app_state
                .db
                .count_user_passkeys_for_user(user_b.uuid)
                .unwrap(),
            3
        );

        match scenario {
            "logout" => {
                let conn = &mut app_state.db.get_pool().get().unwrap();
                let outcome = AuthSessionRow::revoke_atomic(
                    conn,
                    key2_sid_b,
                    user_b.uuid,
                    user_b.project_id,
                    &deployment,
                    &app_state.enclave_key,
                    SessionCategory::User,
                    RevocationReason::Logout,
                    Utc::now().timestamp(),
                )
                .unwrap();
                assert!(matches!(
                    outcome,
                    crate::models::auth_sessions::RevokeSessionOutcome::Revoked(_)
                ));
                assert_eq!(
                    app_state
                        .db
                        .count_user_passkeys_for_user(user_b.uuid)
                        .unwrap(),
                    3
                );
            }
            "revoke_others" => {
                let conn = &mut app_state.db.get_pool().get().unwrap();
                let outcome = AuthSessionRow::revoke_other_sessions_atomic(
                    conn,
                    user_b.uuid,
                    user_b.project_id,
                    &deployment,
                    &app_state.enclave_key,
                    Some(key1_sid_b),
                    false,
                    Utc::now().timestamp(),
                )
                .unwrap();
                assert_eq!(outcome.revoked_user_count, 1);
                assert_eq!(
                    app_state
                        .db
                        .count_user_passkeys_for_user(user_b.uuid)
                        .unwrap(),
                    3
                );
            }
            "delete_approving_key" => {
                let del_session = SessionId::from_bytes([0xD9; 16]);
                let del_step_up = complete_passkey_step_up(
                    &app,
                    &key2_token_b,
                    password,
                    "delete_passkey",
                    del_session,
                    user_b.uuid,
                    &mut key2_b,
                )
                .await;
                let (del_st, _, del_body) = send_json(
                    app.clone(),
                    v2_request(
                        "DELETE",
                        &format!("/protected/passkeys/{pk1_id_b}"),
                        json!({ "step_up_token": del_step_up["step_up_token"].as_str().unwrap() }),
                        del_session,
                        Some(&key2_token_b),
                    ),
                )
                .await;
                assert_eq!(del_st, StatusCode::OK, "delete pk1: {del_body}");
                let remaining_ids: std::collections::HashSet<Uuid> = app_state
                    .db
                    .get_user_passkeys_for_user(user_b.uuid)
                    .unwrap()
                    .into_iter()
                    .map(|pk| pk.id)
                    .collect();
                assert_eq!(
                    remaining_ids,
                    std::collections::HashSet::from([pk2_id_b, pk3_id_b])
                );
            }
            _ => unreachable!(),
        }

        let _ = app_state.db.delete_user(&user_b);
    }
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_reassigned_passkey_row_uuids_reject_step_up_and_preserve_session_revocation() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();
    let email = format!("passkey-uuid-swap-{marker}@example.com");
    let password = test_credential("passkey-uuid-swap");

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("UUID Swap Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let init_auth = app_state
        .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let init_token = durable_access_token(&user, &init_auth.auth_context, &app_state);

    let mut key1 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enroll1 = enroll_first_passkey(
        &app,
        &init_token,
        password,
        "Key 1",
        SessionId::from_bytes([0xE1; 16]),
        &key1,
    )
    .await;
    let id1 = Uuid::parse_str(enroll1["passkey"]["id"].as_str().unwrap()).unwrap();
    let token1 = enroll1["access_token"].as_str().unwrap().to_owned();
    let (claims1, _) =
        validate_token_with_iat(&token1, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
    let sid1 = Uuid::parse_str(claims1.session_id.as_deref().unwrap()).unwrap();

    let mut key2 =
        SoftwareAuthenticator::new(SoftwareCurve::P384, "localhost", "http://localhost:5173");
    let enroll2 = enroll_additional_passkey(
        &app,
        &token1,
        password,
        "Key 2",
        SessionId::from_bytes([0xE2; 16]),
        user.uuid,
        &mut key1,
        &key2,
    )
    .await;
    let id2 = Uuid::parse_str(enroll2["passkey"]["id"].as_str().unwrap()).unwrap();

    let login2 = login_with_passkey(
        &app,
        &email,
        password,
        project.client_id,
        SessionId::from_bytes([0xE3; 16]),
        user.uuid,
        &mut key2,
    )
    .await;
    let token2 = login2["access_token"].as_str().unwrap().to_owned();
    let (claims2, _) =
        validate_token_with_iat(&token2, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
    let sid2 = Uuid::parse_str(claims2.session_id.as_deref().unwrap()).unwrap();

    // 1. Obtain step-up grants from Key 1, then swap the two rows' UUIDs in Postgres.
    let reg_session = SessionId::from_bytes([0xE4; 16]);
    let reg_grant = complete_passkey_step_up(
        &app,
        &token2,
        password,
        "register_passkey",
        reg_session,
        user.uuid,
        &mut key1,
    )
    .await;
    let pw_session = SessionId::from_bytes([0xE5; 16]);
    let pw_grant = complete_passkey_step_up(
        &app,
        &token2,
        password,
        "change_password",
        pw_session,
        user.uuid,
        &mut key1,
    )
    .await;

    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        let tmp_id = Uuid::new_v4();
        diesel::update(user_passkeys::table.find(id1))
            .set(user_passkeys::id.eq(tmp_id))
            .execute(conn)
            .unwrap();
        diesel::update(user_passkeys::table.find(id2))
            .set(user_passkeys::id.eq(id1))
            .execute(conn)
            .unwrap();
        diesel::update(user_passkeys::table.find(tmp_id))
            .set(user_passkeys::id.eq(id2))
            .execute(conn)
            .unwrap();
    }

    // Both grants issued by Key 1 must be rejected because row UUID `id1` now
    // holds Key 2's credential_lookup_hash.
    let (reg_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({
                "step_up_token": reg_grant["step_up_token"].as_str().unwrap(),
                "label": "Should Reject",
            }),
            reg_session,
            Some(&token2),
        ),
    )
    .await;
    assert_eq!(reg_st, StatusCode::CONFLICT);

    let (pw_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/change_password",
            json!({
                "new_password": test_credential("swap-rejected-pw"),
                "step_up_token": pw_grant["step_up_token"].as_str().unwrap(),
            }),
            pw_session,
            Some(&token2),
        ),
    )
    .await;
    assert_eq!(pw_st, StatusCode::CONFLICT);

    // 2. Deleting Key 1 (which currently carries Key 2's old row UUID `id2`)
    // must still revoke ONLY Key 1's session (sid1) and keep Key 2's session
    // (sid2) active because revocation keys on credential_lookup_hash.
    let del_session = SessionId::from_bytes([0xE6; 16]);
    let del_grant = complete_passkey_step_up(
        &app,
        &token2,
        password,
        "delete_passkey",
        del_session,
        user.uuid,
        &mut key2,
    )
    .await;
    let (del_st, _, del_body) = send_json(
        app.clone(),
        v2_request(
            "DELETE",
            &format!("/protected/passkeys/{id2}"),
            json!({ "step_up_token": del_grant["step_up_token"].as_str().unwrap() }),
            del_session,
            Some(&token2),
        ),
    )
    .await;
    assert_eq!(del_st, StatusCode::OK, "delete swapped key1: {del_body}");
    assert_eq!(
        read_session_record(&app_state, &user, sid1, SessionCategory::User).revocation_reason,
        Some(RevocationReason::PasskeyRemoved),
        "Key 1's session must be revoked despite Key 1 having a reassigned row UUID"
    );
    assert!(
        read_session_record(&app_state, &user, sid2, SessionCategory::User)
            .revoked_at
            .is_none(),
        "Key 2's session must NOT be misdirected-revoked when Key 1's row had id2"
    );

    // 3. Reassigning a surviving key's UUID to a deleted approving key's UUID
    // between register/start and register/finish must also fail with 409.
    let mut key3 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enroll3 = enroll_additional_passkey(
        &app,
        &token2,
        password,
        "Key 3",
        SessionId::from_bytes([0xE7; 16]),
        user.uuid,
        &mut key2,
        &key3,
    )
    .await;
    let id3 = Uuid::parse_str(enroll3["passkey"]["id"].as_str().unwrap()).unwrap();
    let pk3_row = app_state
        .db
        .get_user_passkey_by_id(user.uuid, id3)
        .unwrap()
        .unwrap();
    let pk3_lookup = crate::seed_wrapping::passkey_credential_lookup_hash(
        &app_state.enclave_key,
        user.project_id,
        user.uuid,
        &pk3_row.rp_id,
        &pk3_row.credential_id,
    )
    .unwrap();

    let reg4_session = SessionId::from_bytes([0xE8; 16]);
    let step_up_k3 = complete_passkey_step_up(
        &app,
        &token2,
        password,
        "register_passkey",
        reg4_session,
        user.uuid,
        &mut key3,
    )
    .await;
    let (start4_st, _, start4_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({
                "step_up_token": step_up_k3["step_up_token"].as_str().unwrap(),
                "label": "Key 4 Reassign",
            }),
            reg4_session,
            Some(&token2),
        ),
    )
    .await;
    assert_eq!(start4_st, StatusCode::OK);

    // Delete Key 3 + its wrap, then reassign Key 2's row UUID (currently id1) to id3.
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        crate::models::user_passkeys::UserPasskey::delete_by_id_for_user(conn, user.uuid, id3)
            .unwrap();
        crate::models::user_seed_wrappings::UserSeedWrapping::delete_by_credential(
            conn,
            user.uuid,
            CredentialKind::PasswordPasskey.as_str(),
            pk3_lookup.as_bytes(),
            SEED_WRAP_VERSION_V1,
        )
        .unwrap();
        diesel::update(user_passkeys::table.find(id1))
            .set(user_passkeys::id.eq(id3))
            .execute(conn)
            .unwrap();
    }

    let key4 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let finish4_req = build_register_finish_request(&key4, &start4_body, reg4_session, &token2);
    let (finish4_st, _, _) = send_json(app.clone(), finish4_req).await;
    assert_eq!(finish4_st, StatusCode::CONFLICT);
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(user.uuid)
            .unwrap(),
        1
    );

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_changed_email_and_stale_session_spend_are_rejected() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();
    let email = format!("passkey-email-stale-{marker}@example.com");
    let password = test_credential("passkey-email-stale");

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("Email Stale Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let init_auth = app_state
        .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let (init_sid, init_access, _) = issue_durable_user_tokens(
        &user,
        &init_auth.auth_context,
        &app_state,
        None,
        UserSessionIssuanceGuard::None,
    )
    .unwrap();
    let init_token = init_access.token;
    let original_seed = app_state
        .decrypt_seed_for_auth_context(&user, &init_auth.auth_context)
        .unwrap();
    let pw_snapshot = app_state
        .verify_user_password(&user, password.to_owned())
        .await
        .unwrap()
        .unwrap();

    // 1. Changing users.email before first-enrollment commit must be rejected
    // both at the DB transaction boundary (`lock_user_for_passkey_change_in_tx`)
    // and at the HTTP route boundary.
    let changed_email = format!("passkey-email-changed-{marker}@example.com");
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::update(
            crate::models::schema::users::table
                .filter(crate::models::schema::users::uuid.eq(user.uuid)),
        )
        .set(crate::models::schema::users::email.eq(Some(&changed_email)))
        .execute(conn)
        .unwrap();
    }
    let direct_key =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let direct_pk = canonical_public_key_bytes(&direct_key.expected_cose_key()).unwrap();
    let (id_kind, norm_id) = AppState::password_login_identifier_for_user(&user);
    let direct_facts = PasswordPasskeyFacts {
        login_identifier_kind: id_kind,
        normalized_login_identifier: &norm_id,
        decrypted_password_verifier: &pw_snapshot.verifier,
        rp_id: "localhost",
        credential_id: &direct_key.credential_id,
        canonical_public_key: &direct_pk,
    };
    let direct_wrap = crate::seed_wrapping::new_password_passkey_seed_wrapping(
        &app_state.enclave_key,
        &user,
        &direct_facts,
        &original_seed,
    )
    .unwrap();
    let direct_pk_id = Uuid::new_v4();
    let direct_new_pk = NewUserPasskey {
        id: direct_pk_id,
        project_id: user.project_id,
        user_id: user.uuid,
        rp_id: "localhost".to_owned(),
        credential_id: direct_key.credential_id.clone(),
        cose_alg: "es256".to_owned(),
        public_key_data: direct_pk.clone(),
        sign_count: 0,
        transports: Vec::new(),
        backup_eligible: true,
        backup_state: false,
        label: "Direct Email Check".to_owned(),
    };
    let direct_binding = crate::seed_wrapping::compute_password_passkey_auth_binding(
        &app_state.enclave_key,
        user.project_id,
        user.uuid,
        &direct_facts,
    )
    .unwrap();
    let direct_lookup = crate::seed_wrapping::passkey_credential_lookup_hash(
        &app_state.enclave_key,
        user.project_id,
        user.uuid,
        "localhost",
        &direct_key.credential_id,
    )
    .unwrap();
    let direct_auth_ctx = AuthContext::new(
        AuthMethod::PasswordPasskey,
        user.project_id,
        *direct_binding.as_bytes(),
    );
    let direct_session = crate::jwt::prepare_durable_user_session(
        &user,
        &direct_auth_ctx,
        &app_state,
        None,
        Some(crate::auth_sessions::PasskeySessionAttribution::new(
            direct_pk_id,
            *direct_lookup.as_bytes(),
        )),
    )
    .unwrap();
    let deployment = app_state.app_mode.to_string();
    let email_tx_err = app_state
        .db
        .enroll_first_passkey_atomic(
            user.uuid,
            user.project_id,
            init_sid,
            Some(&email),
            &pw_snapshot.password_enc,
            direct_new_pk,
            direct_wrap,
            &direct_session.row,
            &deployment,
            &app_state.enclave_key,
            direct_session.approved_at,
            &crate::db::FirstEnrollmentBudget::default_now(),
        )
        .unwrap_err();
    assert!(
        matches!(email_tx_err, crate::db::DBError::StaleCredentialState),
        "changed email must fail locked CAS inside enroll_first_passkey_atomic, got: {email_tx_err:?}"
    );
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(user.uuid)
            .unwrap(),
        0
    );

    // Restore original email and enroll Key 1 cleanly.
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::update(
            crate::models::schema::users::table
                .filter(crate::models::schema::users::uuid.eq(user.uuid)),
        )
        .set(crate::models::schema::users::email.eq(Some(&email)))
        .execute(conn)
        .unwrap();
    }
    let mut key1 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enrolled = enroll_first_passkey(
        &app,
        &init_token,
        password,
        "Key 1",
        SessionId::from_bytes([0xF2; 16]),
        &key1,
    )
    .await;
    let token_s1 = enrolled["access_token"].as_str().unwrap().to_owned();

    // Sign in a second durable session S2 for the same account.
    let login_s2 = login_with_passkey(
        &app,
        &email,
        password,
        project.client_id,
        SessionId::from_bytes([0xF3; 16]),
        user.uuid,
        &mut key1,
    )
    .await;
    let token_s2 = login_s2["access_token"].as_str().unwrap().to_owned();

    // 2. Step-up challenge, StepUpGrant, and registration challenge are all
    // bound to durable caller_session_id even over the same TransportSession.
    let shared_transport = SessionId::from_bytes([0xF4; 16]);
    let (su_start_st, _, su_start_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/start",
            json!({ "action": "register_passkey", "current_password": password }),
            shared_transport,
            Some(&token_s1),
        ),
    )
    .await;
    assert_eq!(su_start_st, StatusCode::OK);
    key1.sign_count += 1;
    let assertion = key1.assertion_response_json(
        su_start_body["public_key_options"]["challenge"]
            .as_str()
            .unwrap(),
        Some(user.uuid.as_bytes()),
    );
    let (wrong_su_finish_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/finish",
            json!({
                "challenge_id": su_start_body["challenge_id"].as_str().unwrap(),
                "credential": assertion,
            }),
            shared_transport,
            Some(&token_s2),
        ),
    )
    .await;
    assert_eq!(wrong_su_finish_st, StatusCode::BAD_REQUEST);

    // Original owner S1 can still finish step-up and get its grant.
    let (su_finish_st, _, su_finish_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/finish",
            json!({
                "challenge_id": su_start_body["challenge_id"].as_str().unwrap(),
                "credential": assertion,
            }),
            shared_transport,
            Some(&token_s1),
        ),
    )
    .await;
    assert_eq!(
        su_finish_st,
        StatusCode::OK,
        "step-up finish: {su_finish_body}"
    );
    let step_up_token = su_finish_body["step_up_token"].as_str().unwrap();

    // S2 cannot spend S1's StepUpGrant even on the same TransportSession.
    let (stale_spend_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({ "step_up_token": step_up_token, "label": "Stolen Grant" }),
            shared_transport,
            Some(&token_s2),
        ),
    )
    .await;
    assert_eq!(stale_spend_st, StatusCode::UNAUTHORIZED);

    // Original owner S1 spends its grant cleanly to start Key 2 registration.
    let (reg2_start_st, _, reg2_start_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({ "step_up_token": step_up_token, "label": "Key 2" }),
            shared_transport,
            Some(&token_s1),
        ),
    )
    .await;
    assert_eq!(reg2_start_st, StatusCode::OK);

    // S2 cannot finish S1's pending registration challenge on the same transport.
    let key2 =
        SoftwareAuthenticator::new(SoftwareCurve::P384, "localhost", "http://localhost:5173");
    let (wrong_reg_finish_st, _, _) = send_json(
        app.clone(),
        build_register_finish_request(&key2, &reg2_start_body, shared_transport, &token_s2),
    )
    .await;
    assert_eq!(wrong_reg_finish_st, StatusCode::BAD_REQUEST);

    // 3. Changing users.email before additional enrollment commit also fails 409.
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::update(
            crate::models::schema::users::table
                .filter(crate::models::schema::users::uuid.eq(user.uuid)),
        )
        .set(crate::models::schema::users::email.eq(Some(&changed_email)))
        .execute(conn)
        .unwrap();
    }
    let (email_conflict_st, _, _) = send_json(
        app.clone(),
        build_register_finish_request(&key2, &reg2_start_body, shared_transport, &token_s1),
    )
    .await;
    assert_eq!(email_conflict_st, StatusCode::CONFLICT);
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(user.uuid)
            .unwrap(),
        1
    );

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_password_passkey_native_handoff_rejects_null_issuing_passkey() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    assert!(
        app_state.config.allow_legacy_stateless_user_tokens,
        "local test state must exercise the legacy-stateless-allowed branch too"
    );
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone())
        .merge(crate::web::native_handoff_routes(app_state.clone()));
    let marker = Uuid::new_v4();
    let email = format!("passkey-handoff-null-{marker}@example.com");
    let password = test_credential("passkey-handoff-null");

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("Handoff Null Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let init_auth = app_state
        .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let init_token = durable_access_token(&user, &init_auth.auth_context, &app_state);

    let key1 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enrolled = enroll_first_passkey(
        &app,
        &init_token,
        password,
        "Key 1",
        SessionId::from_bytes([0xF5; 16]),
        &key1,
    )
    .await;
    let pk_token = enrolled["access_token"].as_str().unwrap().to_owned();
    let (pk_claims, _) =
        validate_token_with_iat(&pk_token, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
    let pk_auth_ctx = AuthContext::from_claims(&pk_claims).unwrap();
    assert_eq!(pk_auth_ctx.method, AuthMethod::PasswordPasskey);

    // 1. A stateless PasswordPasskey JWT cannot mint a handoff grant even when
    // allow_legacy_stateless_user_tokens is enabled.
    let stateless_pk_token = NewToken::new_with_auth_context(
        &user,
        crate::jwt::TokenType::TransportV2Access,
        &app_state,
        &pk_auth_ctx,
    )
    .unwrap()
    .token;
    let target_session_1 = SessionId::from_bytes([0xF6; 16]);
    let request_id_1 = RequestId::from_bytes([0xF7; 16]);
    let (grant_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/auth/native-handoff/grant",
            json!({
                "native_session_id": target_session_1.to_string(),
                "native_request_id": request_id_1,
            }),
            SessionId::from_bytes([0xF8; 16]),
            Some(&stateless_pk_token),
        ),
    )
    .await;
    assert_eq!(grant_st, StatusCode::UNAUTHORIZED);

    // 2. Redeeming a PasswordPasskey handoff grant with issuing_user_sid = None
    // (null issuing_passkey) is rejected with 401 and mints no session.
    let before_sessions = count_active_user_sessions(&app_state, &user, Utc::now().timestamp());
    let stateless_grant = crate::jwt::issue_native_handoff_grant(
        &user,
        &pk_auth_ctx,
        None,
        target_session_1,
        request_id_1,
        &app_state,
    )
    .unwrap();
    let (redeem_none_st, _, _) = send_json(
        app.clone(),
        v2_request_with_request_id(
            "POST",
            "/auth/native-handoff/redeem",
            json!({ "grant": stateless_grant.grant }),
            target_session_1,
            None,
            request_id_1,
        ),
    )
    .await;
    assert_eq!(redeem_none_st, StatusCode::UNAUTHORIZED);
    assert_eq!(
        count_active_user_sessions(&app_state, &user, Utc::now().timestamp()),
        before_sessions
    );

    // 3. Redeeming a PasswordPasskey handoff grant whose issuing durable
    // session carries passkey_id = None is also rejected with 401.
    let (unattributed_sid, _, _) = issue_durable_user_tokens(
        &user,
        &pk_auth_ctx,
        &app_state,
        Some("unattributed".to_owned()),
        UserSessionIssuanceGuard::None,
    )
    .unwrap();
    let before_unattributed = count_active_user_sessions(&app_state, &user, Utc::now().timestamp());
    let target_session_2 = SessionId::from_bytes([0xF9; 16]);
    let request_id_2 = RequestId::from_bytes([0xFA; 16]);
    let unattributed_grant = crate::jwt::issue_native_handoff_grant(
        &user,
        &pk_auth_ctx,
        Some(unattributed_sid),
        target_session_2,
        request_id_2,
        &app_state,
    )
    .unwrap();
    let (redeem_unattributed_st, _, _) = send_json(
        app.clone(),
        v2_request_with_request_id(
            "POST",
            "/auth/native-handoff/redeem",
            json!({ "grant": unattributed_grant.grant }),
            target_session_2,
            None,
            request_id_2,
        ),
    )
    .await;
    assert_eq!(redeem_unattributed_st, StatusCode::UNAUTHORIZED);
    assert_eq!(
        count_active_user_sessions(&app_state, &user, Utc::now().timestamp()),
        before_unattributed
    );

    let _ = app_state.db.delete_user(&user);
}

struct SwappedTwoKeyFixture {
    app_state: Arc<AppState>,
    user: User,
    original_seed: zeroize::Zeroizing<Vec<u8>>,
    grant: crate::passkeys::StepUpGrant,
    sid1: Uuid,
    sid2: Uuid,
    id2: Uuid,
}

async fn setup_two_key_account_with_swapped_uuids(
    database_url: String,
    tag: &str,
) -> SwappedTwoKeyFixture {
    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();
    let email = format!("pk-cswap-{tag}-{marker}@example.com");
    let password = test_credential(&format!("pk-cswap-{tag}"));

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("Commit Swap Tester".to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let init_auth = app_state
        .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let original_seed = app_state
        .decrypt_seed_for_auth_context(&user, &init_auth.auth_context)
        .unwrap();
    let init_token = durable_access_token(&user, &init_auth.auth_context, &app_state);

    let mut key1 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let enroll1 = enroll_first_passkey(
        &app,
        &init_token,
        password,
        "Key 1",
        SessionId::from_bytes([0xE9; 16]),
        &key1,
    )
    .await;
    let id1 = Uuid::parse_str(enroll1["passkey"]["id"].as_str().unwrap()).unwrap();
    let token1 = enroll1["access_token"].as_str().unwrap().to_owned();
    let (claims1, _) =
        validate_token_with_iat(&token1, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
    let sid1 = Uuid::parse_str(claims1.session_id.as_deref().unwrap()).unwrap();

    let mut key2 =
        SoftwareAuthenticator::new(SoftwareCurve::P384, "localhost", "http://localhost:5173");
    let enroll2 = enroll_additional_passkey(
        &app,
        &token1,
        password,
        "Key 2",
        SessionId::from_bytes([0xEA; 16]),
        user.uuid,
        &mut key1,
        &key2,
    )
    .await;
    let id2 = Uuid::parse_str(enroll2["passkey"]["id"].as_str().unwrap()).unwrap();

    let login2 = login_with_passkey(
        &app,
        &email,
        password,
        project.client_id,
        SessionId::from_bytes([0xEB; 16]),
        user.uuid,
        &mut key2,
    )
    .await;
    let token2 = login2["access_token"].as_str().unwrap().to_owned();
    let (claims2, _) =
        validate_token_with_iat(&token2, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
    let sid2 = Uuid::parse_str(claims2.session_id.as_deref().unwrap()).unwrap();

    // Produce a real StepUpGrant for Key 1 through the HTTP step-up ceremony,
    // then consume it from the enclave store to pass directly into the DB
    // transaction (bypassing route pre-checks).
    let step_up_transport = SessionId::from_bytes([0xEC; 16]);
    let step_up_body = complete_passkey_step_up(
        &app,
        &token1,
        password,
        "register_passkey",
        step_up_transport,
        user.uuid,
        &mut key1,
    )
    .await;
    assert_eq!(step_up_body["passkey_id"], id1.to_string());
    let grant = app_state
        .passkey_step_up_grants()
        .consume(
            step_up_body["step_up_token"].as_str().unwrap(),
            step_up_transport,
            user.uuid,
            sid1,
            crate::passkeys::StepUpAction::RegisterPasskey,
        )
        .expect("real step-up grant for Key 1 should consume");
    assert_eq!(grant.passkey_id, id1);

    // Swap the two rows' UUIDs in Postgres so row `id1` now holds Key 2's
    // credential material and row `id2` now holds Key 1's credential material.
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        let tmp_id = Uuid::new_v4();
        diesel::update(user_passkeys::table.find(id1))
            .set(user_passkeys::id.eq(tmp_id))
            .execute(conn)
            .unwrap();
        diesel::update(user_passkeys::table.find(id2))
            .set(user_passkeys::id.eq(id1))
            .execute(conn)
            .unwrap();
        diesel::update(user_passkeys::table.find(tmp_id))
            .set(user_passkeys::id.eq(id2))
            .execute(conn)
            .unwrap();
    }

    let user = app_state.db.get_user_by_uuid(user.uuid).unwrap();
    SwappedTwoKeyFixture {
        app_state,
        user,
        original_seed,
        grant,
        sid1,
        sid2,
        id2,
    }
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_enroll_additional_passkey_atomic_rejects_swapped_uuids_at_commit() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let f = setup_two_key_account_with_swapped_uuids(database_url, "enr").await;
    let deployment = f.app_state.app_mode.to_string();

    let key3 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let key3_pk = canonical_public_key_bytes(&key3.expected_cose_key()).unwrap();
    let (id_kind, norm_id) = AppState::password_login_identifier_for_user(&f.user);
    let key3_facts = PasswordPasskeyFacts {
        login_identifier_kind: id_kind,
        normalized_login_identifier: &norm_id,
        decrypted_password_verifier: &f.grant.verified_password_verifier,
        rp_id: "localhost",
        credential_id: &key3.credential_id,
        canonical_public_key: &key3_pk,
    };
    let key3_wrap = crate::seed_wrapping::new_password_passkey_seed_wrapping(
        &f.app_state.enclave_key,
        &f.user,
        &key3_facts,
        &f.original_seed,
    )
    .unwrap();
    let key3_row = NewUserPasskey {
        id: Uuid::new_v4(),
        project_id: f.user.project_id,
        user_id: f.user.uuid,
        rp_id: "localhost".to_owned(),
        credential_id: key3.credential_id.clone(),
        cose_alg: "es256".to_owned(),
        public_key_data: key3_pk,
        sign_count: 0,
        transports: Vec::new(),
        backup_eligible: true,
        backup_state: false,
        label: "Key 3 Direct Swap".to_owned(),
    };

    let now = Utc::now().timestamp();
    let active_sessions_before = count_active_user_sessions(&f.app_state, &f.user, now);
    let proof = crate::db::PasskeyStepUpProof {
        grant: &f.grant,
        enclave_key: &f.app_state.enclave_key,
        seed: &f.original_seed,
        deployment: &f.app_state.app_mode.to_string(),
    };
    let enroll_err = f
        .app_state
        .db
        .enroll_additional_passkey_atomic(
            f.user.uuid,
            f.user.project_id,
            f.sid1,
            f.user.email.as_deref(),
            proof,
            key3_row,
            key3_wrap,
            &deployment,
            now,
        )
        .unwrap_err();
    assert!(
        matches!(enroll_err, crate::db::DBError::StaleCredentialState),
        "enroll_additional_passkey_atomic must reject swapped UUIDs with StaleCredentialState, got: {enroll_err:?}"
    );
    assert_eq!(
        f.app_state
            .db
            .count_user_passkeys_for_user(f.user.uuid)
            .unwrap(),
        2
    );
    assert_eq!(
        f.app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(
                f.user.uuid,
                CredentialKind::PasswordPasskey.as_str()
            )
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        count_active_user_sessions(&f.app_state, &f.user, now),
        active_sessions_before
    );

    let _ = f.app_state.db.delete_user(&f.user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_delete_passkey_atomic_rejects_swapped_uuids_at_commit() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let f = setup_two_key_account_with_swapped_uuids(database_url, "del").await;
    let deployment = f.app_state.app_mode.to_string();
    let now = Utc::now().timestamp();
    let active_sessions_before = count_active_user_sessions(&f.app_state, &f.user, now);

    // Target row `id2` carries Key 1's actual post-swap lookup hash, isolating
    // the approving-passkey identity check on `(id1, Key 1's lookup hash)`.
    let delete_err = f
        .app_state
        .db
        .delete_passkey_atomic(
            f.user.uuid,
            f.user.project_id,
            f.sid1,
            f.user.email.as_deref(),
            &f.grant.expected_password_enc,
            f.grant.passkey_id,
            &f.grant.credential_lookup_hash,
            f.id2,
            &f.grant.credential_lookup_hash,
            &deployment,
            &f.app_state.enclave_key,
            now,
        )
        .unwrap_err();
    assert!(
        matches!(delete_err, crate::db::DBError::StaleCredentialState),
        "delete_passkey_atomic must reject swapped UUIDs with StaleCredentialState, got: {delete_err:?}"
    );
    assert_eq!(
        f.app_state
            .db
            .count_user_passkeys_for_user(f.user.uuid)
            .unwrap(),
        2
    );
    assert_eq!(
        f.app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(
                f.user.uuid,
                CredentialKind::PasswordPasskey.as_str()
            )
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        count_active_user_sessions(&f.app_state, &f.user, now),
        active_sessions_before
    );
    assert!(
        read_session_record(&f.app_state, &f.user, f.sid1, SessionCategory::User)
            .revoked_at
            .is_none()
    );
    assert!(
        read_session_record(&f.app_state, &f.user, f.sid2, SessionCategory::User)
            .revoked_at
            .is_none()
    );

    let _ = f.app_state.db.delete_user(&f.user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_routes_require_live_durable_session_even_when_legacy_tokens_enabled() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    assert!(
        app_state.config.allow_legacy_stateless_user_tokens,
        "local test state must run with ALLOW_LEGACY_STATELESS_USER_TOKENS=true"
    );
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();

    // Create a second router restricted to a different hosted project so a
    // valid durable session from `project` acts as a foreign-project session.
    let mut foreign_state = (*app_state).clone();
    foreign_state.app_mode = crate::AppMode::Dev;
    foreign_state.hosted = Some(crate::hosted::MapleProject {
        org_id: project.org_id,
        org_uuid: Uuid::new_v4(),
        project_id: project.id + 1,
        project_uuid: Uuid::new_v4(),
        client_id: Uuid::new_v4(),
    });
    let foreign_app = crate::application_routes(Arc::new(foreign_state));

    // Enrolled passkey user (for 2FA management routes) and an ordinary
    // password user (to confirm normal /login and /protected/user remain
    // reachable when legacy stateless tokens are enabled).
    let enrolled = register_enrolled_passkey_account(
        &app_state,
        &app,
        project.client_id,
        "pk-durable-guard",
        SessionId::from_bytes([0xA1; 16]),
    )
    .await;
    let mut authenticator = enrolled.authenticator;
    let passkey_row = app_state
        .db
        .get_user_passkeys_for_user(enrolled.user.uuid)
        .unwrap()
        .remove(0);
    let passkey_id = passkey_row.id;
    let original_label = passkey_row.label.clone();
    let durable_token = enrolled.access_token.clone();

    let (durable_claims, _) =
        validate_token_with_iat(&durable_token, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
    let pk_auth_ctx = AuthContext::from_claims(&durable_claims).unwrap();

    // 1. Legacy stateless JWT (no sid) for the enrolled user.
    // Clear the enrollment legacy cutoff (NewToken backdates iat by 60s) so
    // validate_jwt genuinely accepts this sideless token under
    // ALLOW_LEGACY_STATELESS_USER_TOKENS=true, isolating the router-entry
    // DurableUserSession middleware on /protected/passkeys/*.
    {
        use crate::models::schema::users;
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::update(users::table.filter(users::uuid.eq(enrolled.user.uuid)))
            .set(users::legacy_tokens_revoked_before.eq(None::<i64>))
            .execute(conn)
            .unwrap();
    }
    let stateless_token = NewToken::new_with_auth_context(
        &enrolled.user,
        crate::jwt::TokenType::TransportV2Access,
        &app_state,
        &pk_auth_ctx,
    )
    .unwrap()
    .token;

    // Confirm legacy stateless tokens really are accepted on non-passkey
    // protected routes, isolating the router-entry guard on /protected/passkeys/*.
    let (user_route_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "GET",
            "/protected/user",
            json!({}),
            SessionId::from_bytes([0xA2; 16]),
            Some(&stateless_token),
        ),
    )
    .await;
    assert_eq!(
        user_route_st,
        StatusCode::OK,
        "legacy stateless token must remain accepted on ordinary protected routes"
    );

    // 2. Live managed_work_host JWT (backed by a real active auth_sessions row).
    let host_sid = insert_test_managed_host_session(&app_state, &enrolled.user, 0xA3);
    let host_pub_hex = hex::encode(
        ed25519_dalek::SigningKey::from_bytes(&[0xA3u8; 32])
            .verifying_key()
            .as_bytes(),
    );
    let managed_host_token = NewToken::new_for_managed_host(
        &enrolled.user,
        TRANSPORT_V2_MANAGED_HOST_ACCESS,
        host_sid,
        Uuid::new_v4(),
        HostProofAlgorithm::Ed25519,
        &host_pub_hex,
        Utc::now() + chrono::Duration::minutes(10),
        &app_state,
    )
    .unwrap()
    .token;

    // Confirm the managed_work_host token is live on host-safe routes.
    let (host_user_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "GET",
            "/protected/user",
            json!({}),
            SessionId::from_bytes([0xA8; 16]),
            Some(&managed_host_token),
        ),
    )
    .await;
    assert_eq!(
        host_user_st,
        StatusCode::OK,
        "live managed_work_host token must remain accepted on host-safe routes"
    );

    // 3. Revoked durable user session JWT.
    let (revoked_sid, revoked_access, _) = issue_durable_user_tokens(
        &enrolled.user,
        &pk_auth_ctx,
        &app_state,
        None,
        UserSessionIssuanceGuard::None,
    )
    .unwrap();
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        AuthSessionRow::revoke_atomic(
            conn,
            revoked_sid,
            enrolled.user.uuid,
            enrolled.user.project_id,
            &app_state.app_mode.to_string(),
            &app_state.enclave_key,
            SessionCategory::User,
            RevocationReason::Logout,
            Utc::now().timestamp(),
        )
        .unwrap();
    }
    let revoked_token = revoked_access.token;

    // Prepare real live in-flight state on a valid durable session so we can
    // prove rejected calls never consume challenges, step-up grants, or DB state.
    let reg_transport = SessionId::from_bytes([0xA5; 16]);
    let reg_step_up = complete_passkey_step_up(
        &app,
        &durable_token,
        enrolled.password,
        "register_passkey",
        reg_transport,
        enrolled.user.uuid,
        &mut authenticator,
    )
    .await;
    let live_reg_grant = reg_step_up["step_up_token"].as_str().unwrap().to_owned();

    let reg_finish_transport = SessionId::from_bytes([0xA6; 16]);
    let reg_finish_grant = complete_passkey_step_up(
        &app,
        &durable_token,
        enrolled.password,
        "register_passkey",
        reg_finish_transport,
        enrolled.user.uuid,
        &mut authenticator,
    )
    .await["step_up_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let (reg_start_st, _, reg_start_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({
                "step_up_token": reg_finish_grant,
                "label": "Backup Key",
            }),
            reg_finish_transport,
            Some(&durable_token),
        ),
    )
    .await;
    assert_eq!(reg_start_st, StatusCode::OK);
    let live_reg_challenge_id = reg_start_body["challenge_id"].as_str().unwrap().to_owned();
    let backup_key =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let live_reg_credential = backup_key.registration_response_json(
        reg_start_body["public_key_options"]["challenge"]
            .as_str()
            .unwrap(),
    );

    let del_transport = SessionId::from_bytes([0xA7; 16]);
    let live_delete_grant = complete_passkey_step_up(
        &app,
        &durable_token,
        enrolled.password,
        "delete_passkey",
        del_transport,
        enrolled.user.uuid,
        &mut authenticator,
    )
    .await["step_up_token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Stage the pending step-up assertion last so its sign_count exceeds the
    // assertions committed while preparing the grants above.
    let live_transport = SessionId::from_bytes([0xA4; 16]);
    let (step_up_start_st, _, step_up_start_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/start",
            json!({
                "action": "delete_passkey",
                "current_password": enrolled.password,
            }),
            live_transport,
            Some(&durable_token),
        ),
    )
    .await;
    assert_eq!(step_up_start_st, StatusCode::OK);
    let live_step_up_challenge_id = step_up_start_body["challenge_id"]
        .as_str()
        .unwrap()
        .to_owned();
    authenticator.sign_count += 1;
    let live_step_up_assertion = authenticator.assertion_response_json(
        step_up_start_body["public_key_options"]["challenge"]
            .as_str()
            .unwrap(),
        Some(enrolled.user.uuid.as_bytes()),
    );

    let sign_count_before = app_state
        .db
        .get_user_passkey_by_id(enrolled.user.uuid, passkey_id)
        .unwrap()
        .unwrap()
        .sign_count;

    // Enumerate all 7 mounted /protected/passkeys/* routes across all 4
    // rejected session classes.
    let routes: [(&str, &'static str, String, Value, SessionId); 7] = [
        (
            "list",
            "GET",
            "/protected/passkeys".to_owned(),
            json!({}),
            SessionId::from_bytes([0xB1; 16]),
        ),
        (
            "step_up_start",
            "POST",
            "/protected/passkeys/step-up/start".to_owned(),
            json!({
                "action": "delete_passkey",
                "current_password": enrolled.password,
            }),
            SessionId::from_bytes([0xB2; 16]),
        ),
        (
            "step_up_finish",
            "POST",
            "/protected/passkeys/step-up/finish".to_owned(),
            json!({
                "challenge_id": live_step_up_challenge_id,
                "credential": live_step_up_assertion,
            }),
            live_transport,
        ),
        (
            "register_start",
            "POST",
            "/protected/passkeys/register/start".to_owned(),
            json!({
                "step_up_token": live_reg_grant,
                "label": "Should Not Start",
            }),
            reg_transport,
        ),
        (
            "register_finish",
            "POST",
            "/protected/passkeys/register/finish".to_owned(),
            json!({
                "challenge_id": live_reg_challenge_id,
                "credential": live_reg_credential,
            }),
            reg_finish_transport,
        ),
        (
            "rename",
            "PATCH",
            format!("/protected/passkeys/{passkey_id}"),
            json!({ "label": "Should Not Rename" }),
            SessionId::from_bytes([0xB3; 16]),
        ),
        (
            "delete",
            "DELETE",
            format!("/protected/passkeys/{passkey_id}"),
            json!({ "step_up_token": live_delete_grant }),
            del_transport,
        ),
    ];

    let rejected_callers: [(&str, &axum::Router, &str); 4] = [
        ("legacy_stateless", &app, &stateless_token),
        ("managed_work_host", &app, &managed_host_token),
        ("revoked_durable", &app, &revoked_token),
        ("foreign_project", &foreign_app, &durable_token),
    ];

    for (caller_kind, target_app, token) in rejected_callers {
        for (route_name, method, path, body, transport) in &routes {
            let (status, _, resp_body) = send_json(
                target_app.clone(),
                v2_request(method, path, body.clone(), *transport, Some(token)),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "{caller_kind} must be rejected with 401 on {route_name} ({method} {path}): {resp_body}"
            );
        }
    }

    // Prove zero side effects: passkey label, count, and sign_count are intact.
    let after_rejections = app_state
        .db
        .get_user_passkey_by_id(enrolled.user.uuid, passkey_id)
        .unwrap()
        .expect("passkey must not be deleted by rejected sessions");
    assert_eq!(after_rejections.label, original_label);
    assert_eq!(after_rejections.sign_count, sign_count_before);
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(enrolled.user.uuid)
            .unwrap(),
        1
    );

    // Prove all 7 routes succeed with the live durable session and that the
    // pre-staged challenges and step-up grants were NOT consumed by any
    // rejected caller.
    let (list_st, _, list_body) = send_json(
        app.clone(),
        v2_request(
            "GET",
            "/protected/passkeys",
            json!({}),
            SessionId::from_bytes([0xC1; 16]),
            Some(&durable_token),
        ),
    )
    .await;
    assert_eq!(list_st, StatusCode::OK, "list: {list_body}");
    assert_eq!(list_body["passkeys"].as_array().unwrap().len(), 1);

    let (step_up_finish_st, _, step_up_finish_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/finish",
            json!({
                "challenge_id": live_step_up_challenge_id,
                "credential": live_step_up_assertion,
            }),
            live_transport,
            Some(&durable_token),
        ),
    )
    .await;
    assert_eq!(
        step_up_finish_st,
        StatusCode::OK,
        "pre-staged step-up challenge must remain unconsumed: {step_up_finish_body}"
    );

    let (reg_start_ok_st, _, reg_start_ok_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({
                "step_up_token": live_reg_grant,
                "label": "Unconsumed Grant Key",
            }),
            reg_transport,
            Some(&durable_token),
        ),
    )
    .await;
    assert_eq!(
        reg_start_ok_st,
        StatusCode::OK,
        "pre-staged register grant must remain unconsumed: {reg_start_ok_body}"
    );

    let (reg_finish_ok_st, _, reg_finish_ok_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/finish",
            json!({
                "challenge_id": live_reg_challenge_id,
                "credential": live_reg_credential,
            }),
            reg_finish_transport,
            Some(&durable_token),
        ),
    )
    .await;
    assert_eq!(
        reg_finish_ok_st,
        StatusCode::OK,
        "pre-staged register challenge must remain unconsumed: {reg_finish_ok_body}"
    );
    let backup_id = Uuid::parse_str(reg_finish_ok_body["passkey"]["id"].as_str().unwrap()).unwrap();

    let (rename_st, _, rename_body) = send_json(
        app.clone(),
        v2_request(
            "PATCH",
            &format!("/protected/passkeys/{backup_id}"),
            json!({ "label": "Renamed Backup Key" }),
            SessionId::from_bytes([0xC2; 16]),
            Some(&durable_token),
        ),
    )
    .await;
    assert_eq!(rename_st, StatusCode::OK, "rename: {rename_body}");
    assert_eq!(rename_body["passkey"]["label"], "Renamed Backup Key");

    let (delete_st, _, delete_body) = send_json(
        app.clone(),
        v2_request(
            "DELETE",
            &format!("/protected/passkeys/{backup_id}"),
            json!({ "step_up_token": live_delete_grant }),
            del_transport,
            Some(&durable_token),
        ),
    )
    .await;
    assert_eq!(
        delete_st,
        StatusCode::OK,
        "pre-staged delete grant must remain unconsumed: {delete_body}"
    );

    // Normal login remains reachable for both passkey and ordinary password
    // accounts.
    let passkey_login = login_with_passkey(
        &app,
        &enrolled.email,
        enrolled.password,
        project.client_id,
        SessionId::from_bytes([0xC3; 16]),
        enrolled.user.uuid,
        &mut authenticator,
    )
    .await;
    assert!(passkey_login["access_token"].is_string());

    let ordinary_email = format!("ordinary-login-{marker}@example.com");
    let ordinary_pw = test_credential("ordinary-login");
    let ordinary_user = app_state
        .register_user(RegisterCredentials {
            name: Some("Ordinary User".to_owned()),
            email: Some(ordinary_email.clone()),
            password: ordinary_pw.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let (ordinary_login_st, _, ordinary_login_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login",
            json!({
                "email": ordinary_email,
                "password": ordinary_pw,
                "client_id": project.client_id,
            }),
            SessionId::from_bytes([0xC4; 16]),
            None,
        ),
    )
    .await;
    assert_eq!(
        ordinary_login_st,
        StatusCode::OK,
        "ordinary /login must remain reachable: {ordinary_login_body}"
    );

    let _ = app_state.db.delete_user(&enrolled.user);
    let _ = app_state.db.delete_user(&ordinary_user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_rename_enforces_config_auth_method_eligibility_and_inventory_guards() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();

    let enrolled = register_enrolled_passkey_account(
        &app_state,
        &app,
        project.client_id,
        "pk-rename-guards",
        SessionId::from_bytes([0xD1; 16]),
    )
    .await;
    let passkey_row = app_state
        .db
        .get_user_passkeys_for_user(enrolled.user.uuid)
        .unwrap()
        .remove(0);
    let passkey_id = passkey_row.id;
    let original_label = passkey_row.label.clone();
    let pk_token = enrolled.access_token.clone();

    // 1. Disabled WebAuthn returns 503 and leaves the label untouched.
    let mut no_webauthn_state = (*app_state).clone();
    no_webauthn_state.webauthn = None;
    let no_webauthn_app = crate::application_routes(Arc::new(no_webauthn_state));
    let (disabled_st, _, _) = send_json(
        no_webauthn_app,
        v2_request(
            "PATCH",
            &format!("/protected/passkeys/{passkey_id}"),
            json!({ "label": "Blocked By Disabled WebAuthn" }),
            SessionId::from_bytes([0xD2; 16]),
            Some(&pk_token),
        ),
    )
    .await;
    assert_eq!(disabled_st, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        app_state
            .db
            .get_user_passkey_by_id(enrolled.user.uuid, passkey_id)
            .unwrap()
            .unwrap()
            .label,
        original_label
    );

    // 2. Non-PasswordPasskey durable session (AuthMethod::Password) returns 400.
    let pw_email = format!("rename-pw-only-{marker}@example.com");
    let pw_secret = test_credential("rename-pw-only");
    let pw_user = app_state
        .register_user(RegisterCredentials {
            name: Some("Password Only".to_owned()),
            email: Some(pw_email.clone()),
            password: pw_secret.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let pw_auth = app_state
        .authenticate_user(Some(pw_email), None, pw_secret.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let pw_token = durable_access_token(&pw_user, &pw_auth.auth_context, &app_state);
    let (pw_method_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "PATCH",
            &format!("/protected/passkeys/{}", Uuid::new_v4()),
            json!({ "label": "Blocked By Auth Method" }),
            SessionId::from_bytes([0xD3; 16]),
            Some(&pw_token),
        ),
    )
    .await;
    assert_eq!(pw_method_st, StatusCode::BAD_REQUEST);

    // 3. Ineligible account with a live PasswordPasskey session: linking an
    // OAuth connection turns the account hybrid and PATCH rejects with 400.
    let google_provider = app_state
        .db
        .get_oauth_provider_by_name("google")
        .unwrap()
        .expect("google provider should exist");
    let oauth_conn = app_state
        .db
        .create_user_oauth_connection(NewUserOAuthConnection {
            user_id: enrolled.user.uuid,
            provider_id: google_provider.id,
            provider_user_id: format!("rename-hybrid-sub-{marker}"),
            access_token_enc: Vec::new(),
            refresh_token_enc: None,
            expires_at: None,
        })
        .unwrap();
    let (hybrid_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "PATCH",
            &format!("/protected/passkeys/{passkey_id}"),
            json!({ "label": "Blocked By OAuth Link" }),
            SessionId::from_bytes([0xD4; 16]),
            Some(&pk_token),
        ),
    )
    .await;
    assert_eq!(hybrid_st, StatusCode::BAD_REQUEST);
    assert_eq!(
        app_state
            .db
            .get_user_passkey_by_id(enrolled.user.uuid, passkey_id)
            .unwrap()
            .unwrap()
            .label,
        original_label
    );
    {
        use crate::models::schema::user_oauth_connections;
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::delete(
            user_oauth_connections::table.filter(user_oauth_connections::id.eq(oauth_conn.id)),
        )
        .execute(conn)
        .unwrap();
    }

    // 4. Ineligible account with missing password_enc (while carrying a live
    // PasswordPasskey session) is rejected with 400.
    let saved_password_enc = enrolled.user.password_enc.clone();
    {
        use crate::models::schema::users;
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::update(users::table.filter(users::uuid.eq(enrolled.user.uuid)))
            .set(users::password_enc.eq(None::<Vec<u8>>))
            .execute(conn)
            .unwrap();
    }
    let (no_pw_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "PATCH",
            &format!("/protected/passkeys/{passkey_id}"),
            json!({ "label": "Blocked By Missing Password" }),
            SessionId::from_bytes([0xD5; 16]),
            Some(&pk_token),
        ),
    )
    .await;
    assert_eq!(no_pw_st, StatusCode::BAD_REQUEST);
    assert_eq!(
        app_state
            .db
            .get_user_passkey_by_id(enrolled.user.uuid, passkey_id)
            .unwrap()
            .unwrap()
            .label,
        original_label
    );
    {
        use crate::models::schema::users;
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::update(users::table.filter(users::uuid.eq(enrolled.user.uuid)))
            .set(users::password_enc.eq(saved_password_enc))
            .execute(conn)
            .unwrap();
    }

    // 5. Mixed inventory (extra standalone password wrap alongside
    // password_passkey wrap) fails closed with 500 and leaves label untouched.
    let mixed_wrap = app_state
        .db
        .create_user_seed_wrapping(crate::models::user_seed_wrappings::NewUserSeedWrapping {
            user_id: enrolled.user.uuid,
            credential_kind: CredentialKind::Password.as_str().to_owned(),
            credential_lookup_hash: vec![0x51; 32],
            seed_enc: vec![0x61; 64],
            wrapping_version: 1,
        })
        .unwrap();
    let (mixed_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "PATCH",
            &format!("/protected/passkeys/{passkey_id}"),
            json!({ "label": "Blocked By Mixed State" }),
            SessionId::from_bytes([0xD6; 16]),
            Some(&pk_token),
        ),
    )
    .await;
    assert_eq!(mixed_st, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        app_state
            .db
            .get_user_passkey_by_id(enrolled.user.uuid, passkey_id)
            .unwrap()
            .unwrap()
            .label,
        original_label
    );
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::delete(
            user_seed_wrappings::table.filter(user_seed_wrappings::id.eq(mixed_wrap.id)),
        )
        .execute(conn)
        .unwrap();
    }

    // 6. Corrupt inventory (orphan user_passkeys row without a matching
    // password_passkey wrap) fails closed with 500 and leaves label untouched.
    let orphan_auth =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let orphan_pk_bytes = canonical_public_key_bytes(&orphan_auth.expected_cose_key()).unwrap();
    let orphan_id = Uuid::new_v4();
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        crate::models::user_passkeys::NewUserPasskey {
            id: orphan_id,
            project_id: project.id,
            user_id: enrolled.user.uuid,
            rp_id: "localhost".to_owned(),
            credential_id: orphan_auth.credential_id,
            cose_alg: "es256".to_owned(),
            public_key_data: orphan_pk_bytes,
            sign_count: 0,
            transports: vec![Some("internal".to_owned())],
            backup_eligible: false,
            backup_state: false,
            label: "Orphan Key".to_owned(),
        }
        .insert_capped(conn)
        .unwrap();
    }
    let (orphan_st, _, _) = send_json(
        app.clone(),
        v2_request(
            "PATCH",
            &format!("/protected/passkeys/{passkey_id}"),
            json!({ "label": "Blocked By Orphan Key" }),
            SessionId::from_bytes([0xD7; 16]),
            Some(&pk_token),
        ),
    )
    .await;
    assert_eq!(orphan_st, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        app_state
            .db
            .get_user_passkey_by_id(enrolled.user.uuid, passkey_id)
            .unwrap()
            .unwrap()
            .label,
        original_label
    );

    let _ = app_state.db.delete_user(&enrolled.user);
    let _ = app_state.db.delete_user(&pw_user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_guest_and_oauth_read_empty_list_and_fail_closed_on_writes() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = Arc::new(build_passkey_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let marker = Uuid::new_v4();

    // Guest account with a live durable session.
    let guest_pw = test_credential("passkey-policy-guest");
    let guest_user = app_state
        .register_user(RegisterCredentials {
            name: None,
            email: None,
            password: guest_pw.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();
    let guest_auth = app_state
        .authenticate_user(None, Some(guest_user.uuid), guest_pw.to_owned(), project.id)
        .await
        .unwrap()
        .unwrap();
    let guest_token = durable_access_token(&guest_user, &guest_auth.auth_context, &app_state);

    // OAuth-only account with a live durable session.
    let oauth_sub = format!("policy-oauth-sub-{marker}");
    let oauth_user = create_oauth_wrapped_user(
        &app_state,
        project.id,
        format!("passkey-policy-oauth-{marker}@example.com"),
        "google",
        oauth_sub.clone(),
    )
    .await;
    let oauth_ctx = app_state
        .oauth_auth_context_for_user(&oauth_user, "google", &oauth_sub)
        .unwrap();
    let oauth_token = durable_access_token(&oauth_user, &oauth_ctx, &app_state);

    // Valid synthetic registration/assertion payloads so write routes fail on
    // account-type eligibility rather than JSON deserialization.
    let dummy_auth =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let dummy_reg_cred = dummy_auth.registration_response_json("dGVzdC1jaGFsbGVuZ2U");
    let dummy_assert_cred = dummy_auth.assertion_response_json("dGVzdC1jaGFsbGVuZ2U", None);
    let fake_passkey_id = Uuid::new_v4();

    for (kind, user_id, token, password_opt) in [
        ("guest", guest_user.uuid, &guest_token, Some(guest_pw)),
        ("oauth", oauth_user.uuid, &oauth_token, None),
    ] {
        // GET /protected/passkeys returns 200 { passkeys: [] }.
        let (list_st, _, list_body) = send_json(
            app.clone(),
            v2_request(
                "GET",
                "/protected/passkeys",
                json!({}),
                SessionId::from_bytes([0xE1; 16]),
                Some(token),
            ),
        )
        .await;
        assert_eq!(
            list_st,
            StatusCode::OK,
            "{kind} GET /protected/passkeys: {list_body}"
        );
        assert_eq!(list_body, json!({ "passkeys": [] }));

        // All 6 write routes fail closed with 400 Bad Request.
        let write_requests: [(&str, &'static str, String, Value); 6] = [
            (
                "register_start",
                "POST",
                "/protected/passkeys/register/start".to_owned(),
                json!({
                    "current_password": password_opt.unwrap_or("irrelevant"),
                    "label": "Blocked Key",
                }),
            ),
            (
                "register_finish",
                "POST",
                "/protected/passkeys/register/finish".to_owned(),
                json!({
                    "challenge_id": "nonexistent-challenge",
                    "credential": dummy_reg_cred,
                }),
            ),
            (
                "step_up_start",
                "POST",
                "/protected/passkeys/step-up/start".to_owned(),
                json!({
                    "action": "delete_passkey",
                    "current_password": password_opt.unwrap_or("irrelevant"),
                }),
            ),
            (
                "step_up_finish",
                "POST",
                "/protected/passkeys/step-up/finish".to_owned(),
                json!({
                    "challenge_id": "nonexistent-challenge",
                    "credential": dummy_assert_cred,
                }),
            ),
            (
                "rename",
                "PATCH",
                format!("/protected/passkeys/{fake_passkey_id}"),
                json!({ "label": "Blocked Rename" }),
            ),
            (
                "delete",
                "DELETE",
                format!("/protected/passkeys/{fake_passkey_id}"),
                json!({ "step_up_token": "nonexistent-token" }),
            ),
        ];

        for (route_name, method, path, body) in write_requests {
            let (status, _, resp_body) = send_json(
                app.clone(),
                v2_request(
                    method,
                    &path,
                    body,
                    SessionId::from_bytes([0xE2; 16]),
                    Some(token),
                ),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{kind} must fail closed on {route_name} ({method} {path}): {resp_body}"
            );
        }

        assert_eq!(
            app_state.db.count_user_passkeys_for_user(user_id).unwrap(),
            0
        );
        assert!(app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(
                user_id,
                CredentialKind::PasswordPasskey.as_str(),
            )
            .unwrap()
            .is_empty());
    }

    let _ = app_state.db.delete_user(&guest_user);
    let _ = app_state.db.delete_user(&oauth_user);
}

mod commit_races;
mod rollout_gate;
