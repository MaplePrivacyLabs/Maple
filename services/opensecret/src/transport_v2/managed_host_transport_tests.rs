// Included in gateway::tests to drive the full production Transport V2
// application router against disposable migrated Postgres.

fn unique_test_signing_key(marker: uuid::Uuid, tag: &str) -> ed25519_dalek::SigningKey {
    use sha2::{Digest, Sha256};
    let seed: [u8; 32] = Sha256::digest(format!("managed-host-e2e:{marker}:{tag}")).into();
    ed25519_dalek::SigningKey::from_bytes(&seed)
}

async fn spawn_paid_billing_stub() -> (String, tokio::task::JoinHandle<()>) {
    use axum::{routing::get, Json, Router};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let billing = Router::new().route(
        "/v1/admin/check-usage",
        get(|| async { Json(serde_json::json!({"is_free": false, "can_use": true})) }),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, billing).await;
    });
    (url, server)
}

fn verify_test_user_email(app_state: &crate::AppState, user_id: uuid::Uuid) {
    use crate::models::email_verification::NewEmailVerification;
    let mut verification = match app_state.db.get_email_verification_by_user_id(user_id) {
        Ok(existing) => existing,
        Err(_) => app_state
            .db
            .create_email_verification(NewEmailVerification::new(user_id, 24, false))
            .unwrap(),
    };
    app_state.db.verify_email(&mut verification).unwrap();
}

async fn gateway_json_request(
    gateway: &Router<()>,
    session: &TestSession,
    request_id: RequestId,
    method: &str,
    target: &str,
    payload: Option<&serde_json::Value>,
    credential: Option<Credential>,
) -> (u16, serde_json::Value) {
    gateway_json_request_with_headers(
        gateway,
        session,
        request_id,
        method,
        target,
        payload,
        credential,
        &[],
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn gateway_json_request_with_headers(
    gateway: &Router<()>,
    session: &TestSession,
    request_id: RequestId,
    method: &str,
    target: &str,
    payload: Option<&serde_json::Value>,
    credential: Option<Credential>,
    extra_headers: &[(&str, &str)],
) -> (u16, serde_json::Value) {
    let (status, _headers, json) = gateway_json_request_full(
        gateway,
        session,
        request_id,
        method,
        target,
        payload,
        credential,
        extra_headers,
    )
    .await;
    (status, json)
}

#[allow(clippy::too_many_arguments)]
async fn gateway_json_request_full(
    gateway: &Router<()>,
    session: &TestSession,
    request_id: RequestId,
    method: &str,
    target: &str,
    payload: Option<&serde_json::Value>,
    credential: Option<Credential>,
    extra_headers: &[(&str, &str)],
) -> (u16, Vec<LogicalHeader>, serde_json::Value) {
    let mut headers = if payload.is_some() {
        vec![
            LogicalHeader::new("content-type".to_string(), "application/json".to_string()).unwrap(),
        ]
    } else {
        Vec::new()
    };
    for (name, value) in extra_headers {
        headers.push(LogicalHeader::new((*name).to_string(), (*value).to_string()).unwrap());
    }
    let envelope = RequestEnvelope::new(
        request_id,
        credential,
        None,
        method.to_string(),
        target.to_string(),
        headers,
        payload.map(|payload| serde_json::to_vec(payload).unwrap()),
    )
    .unwrap();
    let ciphertext = session
        .client
        .encrypt_request(request_id, &envelope.encode().unwrap())
        .unwrap();
    let response = gateway
        .clone()
        .oneshot(outer_request(
            session.server.id(),
            &session.routing_key,
            ciphertext,
        ))
        .await
        .unwrap();
    let records = decrypt_records(&session.client, request_id, response).await;
    let Some(ResponseRecord::Start(start)) = records.first() else {
        panic!("gateway response must begin with authenticated status");
    };
    assert!(matches!(records.last(), Some(ResponseRecord::End)));
    let mut body = Vec::new();
    for record in &records[1..records.len() - 1] {
        let ResponseRecord::Chunk(chunk) = record else {
            panic!("gateway response must contain only body chunks before terminal record");
        };
        body.extend_from_slice(chunk);
    }
    let json = if body.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&body)
            .unwrap_or_else(|_| serde_json::Value::String(String::from_utf8_lossy(&body).into()))
    };
    (start.status(), start.headers().to_vec(), json)
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_managed_host_auth_and_durable_revocation_end_to_end() {
    use crate::{
        auth_sessions::{
            managed_host_logout_pop_message, managed_host_redeem_pop_message,
            managed_host_refresh_pop_message, new_managed_host_session_record, HostProofAlgorithm,
            RevocationReason,
            SessionBinding, SessionCategory, MAX_ACTIVE_SESSIONS_PER_CATEGORY,
        },
        db::{setup_test_db, DBError},
        jwt::{
            issue_durable_user_tokens, NewToken, TokenType, TRANSPORT_V2_MANAGED_HOST_ACCESS,
        },
        login_routes::RegisterCredentials,
        models::{
            auth_sessions::{NewAuthSessionRow, UserSessionIssuanceGuard},
            org_projects::NewOrgProject,
            orgs::NewOrg,
            schema::auth_sessions,
        },
        web::remote::{register_inner_with_session, relay, types::*},
        ApiError, AppMode, AppStateBuilder,
    };
    use diesel::{ExpressionMethods, QueryDsl, RunQueryDsl};
    use ed25519_dalek::{Signer, SigningKey};
    use uuid::Uuid;

    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated local Postgres");
    let database_host = url::Url::parse(&database_url).expect("database URL must parse");
    assert!(matches!(
        database_host.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ));

    let (billing_url, _billing_server) = spawn_paid_billing_stub().await;
    let app_state = Arc::new(
        AppStateBuilder::default()
            .app_mode(AppMode::Local)
            .db(setup_test_db(database_url))
            .enclave_key([42u8; 32].to_vec())
            .aws_credential_manager(Arc::new(tokio::sync::RwLock::new(None)))
            .openai_api_base("http://127.0.0.1:9".to_string())
            .tinfoil_api_base("http://127.0.0.1:9".to_string())
            .billing_api_key(Some("synthetic-remote-billing".to_string()))
            .billing_server_url(Some(billing_url))
            .jwt_secret([24u8; 32].to_vec())
            .build()
            .await
            .unwrap(),
    );

    let marker = Uuid::new_v4();
    let org = app_state
        .db
        .create_org(NewOrg::new(format!("managed-host-m1-{marker}")))
        .unwrap();
    let project = app_state
        .db
        .create_org_project(NewOrgProject::new(org.id, "managed-host-m1".to_string()))
        .unwrap();

    // Use an internal-domain test email so `require_internal` routes are exercised.
    let alice_email = format!("m1-alice-{marker}@opensecret.cloud");
    let password = "managed-host-m1-password-1";
    let new_password = "managed-host-m1-password-2";
    app_state
        .register_user(RegisterCredentials {
            name: Some("Alice M1".into()),
            email: Some(alice_email.clone()),
            password: password.into(),
            client_id: project.client_id,
            turnstile_token: None,
            turnstile_client_status: None,
        })
        .await
        .unwrap();

    let application = crate::transport_v2_application(app_state.clone());
    let user_sess = test_session(0xD1);
    let guest_sess = test_session(0xD2);
    let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(4).unwrap()));
    sessions.insert(Arc::clone(&user_sess.server)).unwrap();
    sessions.insert(Arc::clone(&guest_sess.server)).unwrap();
    let gateway = request_router(application, sessions);
    let mut seq = 0u32;
    let mut next_rid = || {
        seq += 1;
        let mut bytes = [0u8; 16];
        bytes[12..16].copy_from_slice(&seq.to_be_bytes());
        RequestId::from_bytes(bytes)
    };

    // 1. Two independent durable user sessions via POST /login.
    let (status, login1) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/login",
        Some(&serde_json::json!({
            "email": alice_email,
            "password": password,
            "client_id": project.client_id,
        })),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let user1_access = login1["access_token"].as_str().unwrap().to_string();
    let user1_refresh = login1["refresh_token"].as_str().unwrap().to_string();
    let alice_id = Uuid::parse_str(login1["id"].as_str().unwrap()).unwrap();

    let (status, login2) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/login",
        Some(&serde_json::json!({
            "email": alice_email,
            "password": password,
            "client_id": project.client_id,
        })),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let user2_access = login2["access_token"].as_str().unwrap().to_string();
    let user2_refresh = login2["refresh_token"].as_str().unwrap().to_string();

    // Multi-tab user refresh: calling /refresh twice with the same user refresh
    // token must succeed without revoking the user session (Refinement #5).
    let (status, refreshed_a) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/refresh",
        None,
        Some(Credential::new(CredentialKind::Resumption, user2_refresh.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let (status, refreshed_b) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/refresh",
        None,
        Some(Credential::new(CredentialKind::Resumption, user2_refresh.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert!(refreshed_a["access_token"].as_str().is_some());
    let user2_access_latest = refreshed_b["access_token"].as_str().unwrap().to_string();
    let user2_refresh_latest = refreshed_b["refresh_token"].as_str().unwrap().to_string();

    // Unauthenticated / forged logout must fail closed.
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/logout",
        Some(&serde_json::json!({ "refresh_token": "not-a-valid-jwt" })),
        None,
    )
    .await;
    assert_eq!(status, 401);

    // Mismatched resumption vs body refresh_token must fail with 400.
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/logout",
        Some(&serde_json::json!({ "refresh_token": user2_refresh_latest })),
        Some(Credential::new(CredentialKind::Resumption, user1_refresh.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 400);

    // Authenticated POST /logout (TS SDK body-only shape) revokes user1's
    // unexpired access AND refresh immediately while user2 keeps working.
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/logout",
        Some(&serde_json::json!({ "refresh_token": user1_refresh })),
        None,
    )
    .await;
    assert_eq!(status, 200);

    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, user1_access).unwrap()),
    )
    .await;
    assert_eq!(status, 401);
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/refresh",
        None,
        Some(Credential::new(CredentialKind::Resumption, user1_refresh).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    // Independent user2 session still works.
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, user2_access).unwrap()),
    )
    .await;
    assert_eq!(status, 200);

    // Legacy stateless user token (no `sid`): works on GET /protected/user,
    // transparently upgrades on POST /refresh, but is rejected on
    // POST /auth/managed-host/grant.
    let authenticated = app_state
        .authenticate_user(Some(alice_email.clone()), None, password.into(), project.id)
        .await
        .unwrap()
        .unwrap();
    let legacy_access = NewToken::new_with_auth_context(
        &authenticated.user,
        TokenType::TransportV2Access,
        &app_state,
        &authenticated.auth_context,
    )
    .unwrap()
    .token;
    let legacy_refresh = NewToken::new_with_auth_context(
        &authenticated.user,
        TokenType::TransportV2Refresh,
        &app_state,
        &authenticated.auth_context,
    )
    .unwrap()
    .token;
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, legacy_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let host_signing = unique_test_signing_key(marker, "host-1");
    let host_pubkey = hex::encode(host_signing.verifying_key().to_bytes());
    let other_signing = unique_test_signing_key(marker, "other-1");
    let other_pubkey = hex::encode(other_signing.verifying_key().to_bytes());
    let redeem_rid_0 = next_rid();
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/auth/managed-host/grant",
        Some(&serde_json::json!({
            "target_session_id": guest_sess.server.id().to_string(),
            "target_request_id": redeem_rid_0.to_string(),
            "host_public_key": host_pubkey,
            "device_name": "Sandbox 1",
        })),
        Some(Credential::new(CredentialKind::Bearer, legacy_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 401);
    // Legacy stateless refresh transparently upgrades before cutoff is advanced.
    let (status, upgraded) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/refresh",
        None,
        Some(Credential::new(CredentialKind::Resumption, legacy_refresh.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert!(upgraded["access_token"].as_str().is_some());
    // Legacy stateless POST /logout advances users.legacy_tokens_revoked_before
    // so both the legacy access and legacy refresh tokens fail closed immediately.
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/logout",
        Some(&serde_json::json!({ "refresh_token": legacy_refresh })),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, legacy_access).unwrap()),
    )
    .await;
    assert_eq!(status, 401);
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/refresh",
        None,
        Some(Credential::new(CredentialKind::Resumption, legacy_refresh).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    // 2. Managed-host grant + Ed25519 PoP redeem + single-use check.
    let redeem_rid = next_rid();
    let (status, grant_resp) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/auth/managed-host/grant",
        Some(&serde_json::json!({
            "target_session_id": guest_sess.server.id().to_string(),
            "target_request_id": redeem_rid.to_string(),
            "host_public_key": host_pubkey,
            "device_name": "Sandbox 1",
        })),
        Some(Credential::new(CredentialKind::Bearer, user2_access_latest.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let grant_str = grant_resp["grant"].as_str().unwrap().to_string();
    let grant_sid = Uuid::parse_str(grant_resp["session_id"].as_str().unwrap()).unwrap();

    // Wrong key PoP signature on a different request_id fails before redemption.
    let bad_rid = next_rid();
    let bad_msg = managed_host_redeem_pop_message(
        &grant_str,
        guest_sess.server.id(),
        bad_rid,
        &host_pubkey,
    );
    let bad_sig = hex::encode(other_signing.sign(&bad_msg).to_bytes());
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        bad_rid,
        "POST",
        "/auth/managed-host/redeem",
        Some(&serde_json::json!({
            "grant": grant_str,
            "signature": bad_sig,
        })),
        None,
    )
    .await;
    assert_eq!(status, 401);

    // Exact target_session_id + target_request_id + valid Ed25519 PoP succeeds!
    let redeem_msg = managed_host_redeem_pop_message(
        &grant_str,
        guest_sess.server.id(),
        redeem_rid,
        &host_pubkey,
    );
    let redeem_sig = hex::encode(host_signing.sign(&redeem_msg).to_bytes());
    let (status, host_auth) = gateway_json_request(
        &gateway,
        &guest_sess,
        redeem_rid,
        "POST",
        "/auth/managed-host/redeem",
        Some(&serde_json::json!({
            "grant": grant_str,
            "signature": redeem_sig,
        })),
        None,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(host_auth["session_id"].as_str().unwrap(), grant_sid.to_string());
    assert_eq!(host_auth["category"].as_str().unwrap(), "managed_work_host");
    let host_access = host_auth["access_token"].as_str().unwrap().to_string();
    let host_refresh_1 = host_auth["refresh_token"].as_str().unwrap().to_string();

    // Single-use grant enforcement: second redemption with the same grant_id
    // fails at the DB primary-key uniqueness boundary (AuthSessionAlreadyExists).
    {
        let existing = app_state.db.get_auth_session(grant_sid).unwrap().unwrap();
        let dup_row = NewAuthSessionRow {
            session_id: grant_sid,
            user_id: alice_id,
            project_id: project.id,
            category: SessionCategory::ManagedWorkHost.as_str().to_owned(),
            host_public_key: Some(host_pubkey.clone()),
            revision: 0,
            active_refresh_jti: Uuid::new_v4(),
            expires_at: existing.expires_at,
            revoked_at: None,
            ciphertext: existing.ciphertext,
        };
        let issuing_user_sid = {
            let conn = &mut app_state.db.get_pool().get().unwrap();
            auth_sessions::table
                .filter(auth_sessions::user_id.eq(alice_id))
                .filter(auth_sessions::category.eq(SessionCategory::User.as_str()))
                .filter(auth_sessions::revoked_at.is_null())
                .select(auth_sessions::session_id)
                .first::<Uuid>(conn)
                .unwrap()
        };
        let dup_err = app_state
            .db
            .redeem_managed_host_auth_session(
                issuing_user_sid,
                alice_id,
                project.id,
                "local",
                &app_state.enclave_key,
                &dup_row,
                chrono::Utc::now().timestamp(),
            )
            .err()
            .expect("second redemption of the same grant_id must fail");
        assert!(matches!(dup_err, DBError::AuthSessionAlreadyExists));
    }

    // 3. Managed-host allowlist & strict route denials.
    for target in ["/protected/user", "/v1/models", "/v1/models/catalog"] {
        let (status, _) = gateway_json_request(
            &gateway,
            &guest_sess,
            next_rid(),
            "GET",
            target,
            None,
            Some(Credential::new(CredentialKind::Bearer, host_access.clone()).unwrap()),
        )
        .await;
        assert_eq!(status, 200, "managed host should be allowed on GET {target}");
    }
    // Unverified email user's managed-host token must be blocked on spending routes (403).
    for (target, body) in [
        (
            "/v1/chat/completions",
            serde_json::json!({
                "model": "llama-3.3-70b",
                "messages": [{"role": "user", "content": "hi"}],
            }),
        ),
        (
            "/v1/web/search",
            serde_json::json!({ "query": "maple" }),
        ),
    ] {
        let (status, headers, _) = gateway_json_request_full(
            &gateway,
            &guest_sess,
            next_rid(),
            "POST",
            target,
            Some(&body),
            Some(Credential::new(CredentialKind::Bearer, host_access.clone()).unwrap()),
            &[],
        )
        .await;
        assert_eq!(
            status, 403,
            "unverified email managed host must be blocked with 403 on POST {target}"
        );
        assert!(
            headers.iter().any(|h| h
                .name()
                .eq_ignore_ascii_case("x-opensecret-error-code")
                && h.value() == "email_verification_required"),
            "expected email_verification_required error code on POST {target}"
        );
    }
    // Verify Alice's email so subsequent paid /v1/remote/* enrollment tests proceed.
    verify_test_user_email(&app_state, alice_id);

    // GET /v1/remote/devices is strictly user-only (401 for ManagedWorkHost, 200 for User).
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "GET",
        "/v1/remote/devices",
        None,
        Some(Credential::new(CredentialKind::Bearer, host_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 401);
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/v1/remote/devices",
        None,
        Some(Credential::new(CredentialKind::Bearer, user2_access_latest.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);

    // Own-endpoint registration succeeds; foreign endpoint fails with 401.
    let make_reg = |key: &SigningKey, window_id: Option<Uuid>| {
        let reg = RemoteRegistration {
            account: alice_id,
            project: project.client_id,
            deployment: "local".into(),
            channel: "unpackaged".into(),
            endpoint: hex::encode(key.verifying_key().to_bytes()),
            name: "Sandbox 1".into(),
            addresses: RemoteAddresses::default(),
            accepting_connections: true,
            window: window_id.map(|id| RemoteWindowInit {
                id,
                remaining_seconds: 120,
            }),
        };
        let sig = hex::encode(key.sign(&reg.proof_message().unwrap()).to_bytes());
        serde_json::to_value(RegisterRemoteDevice {
            registration: reg,
            signature: sig,
        })
        .unwrap()
    };
    let window_id = Uuid::new_v4();
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(&host_signing, Some(window_id))),
        Some(Credential::new(CredentialKind::Bearer, host_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert!(relay::registered_owner(&app_state, &host_pubkey).is_some());

    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(&other_signing, None)),
        Some(Credential::new(CredentialKind::Bearer, host_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    // User controller registers controller endpoint and creates admission;
    // managed host can check own execution admission, cannot check another's,
    // and cannot call POST /v1/remote/admissions (Refinement #2).
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(&other_signing, None)),
        Some(Credential::new(CredentialKind::Bearer, user2_access_latest.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);

    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "POST",
        "/v1/remote/admissions",
        Some(&serde_json::json!({
            "controller": other_pubkey,
            "execution": host_pubkey,
            "window": window_id,
        })),
        Some(Credential::new(CredentialKind::Bearer, host_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    let (status, admission) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/v1/remote/admissions",
        Some(&serde_json::json!({
            "controller": other_pubkey,
            "execution": host_pubkey,
            "window": window_id,
        })),
        Some(Credential::new(CredentialKind::Bearer, user2_access_latest.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let handle = admission["handle"].as_str().unwrap().to_string();

    let (status, check_ok) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "POST",
        "/v1/remote/admissions/check",
        Some(&serde_json::json!({
            "handle": handle,
            "controller": other_pubkey,
            "execution": host_pubkey,
            "window": window_id,
        })),
        Some(Credential::new(CredentialKind::Bearer, host_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(check_ok["valid"], true);

    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "POST",
        "/v1/remote/admissions/check",
        Some(&serde_json::json!({
            "handle": handle,
            "controller": host_pubkey,
            "execution": other_pubkey,
            "window": window_id,
        })),
        Some(Credential::new(CredentialKind::Bearer, host_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    // Strict user-only denials for managed host (including POST /v1/systemone).
    for (method, target, body) in [
        ("GET", "/protected/private_key", None),
        ("GET", "/protected/private_key_bytes", None),
        ("GET", "/protected/public_key?algorithm=ed25519", None),
        (
            "POST",
            "/protected/third_party_token",
            Some(serde_json::json!({ "audience": "https://billing.example.com" })),
        ),
        (
            "POST",
            "/protected/api-keys",
            Some(serde_json::json!({ "name": "nope" })),
        ),
        ("GET", "/protected/api-keys", None),
        (
            "POST",
            "/protected/change_password",
            Some(serde_json::json!({
                "current_password": password,
                "new_password": new_password,
            })),
        ),
        ("GET", "/v1/managed-hosts", None),
        (
            "POST",
            &format!("/v1/managed-hosts/{grant_sid}/revoke"),
            None,
        ),
        ("GET", "/v1/sessions", None),
        ("POST", &format!("/v1/sessions/{grant_sid}/revoke"), None),
        (
            "POST",
            "/v1/sessions/revoke-others",
            Some(serde_json::json!({ "include_managed_hosts": false })),
        ),
        (
            "POST",
            "/v1/systemone",
            Some(serde_json::json!({ "state": {}, "questions": {} })),
        ),
        (
            "POST",
            "/protected/delete-account/request",
            Some(serde_json::json!({ "hashed_secret": "a".repeat(64) })),
        ),
        (
            "POST",
            "/protected/delete-account/confirm",
            Some(serde_json::json!({
                "confirmation_code": "123456",
                "plaintext_secret": "secret",
            })),
        ),
        (
            "POST",
            "/auth/native-handoff/grant",
            Some(serde_json::json!({
                "native_session_id": guest_sess.server.id().to_string(),
                "native_request_id": next_rid().to_string(),
            })),
        ),
        (
            "POST",
            "/auth/managed-host/grant",
            Some(serde_json::json!({
                "target_session_id": guest_sess.server.id().to_string(),
                "target_request_id": next_rid().to_string(),
                "host_public_key": host_pubkey,
            })),
        ),
        (
            "POST",
            "/protected/encrypt",
            Some(serde_json::json!({ "data": "secret" })),
        ),
        (
            "POST",
            "/protected/decrypt",
            Some(serde_json::json!({ "encrypted_data": "secret" })),
        ),
        (
            "POST",
            "/protected/sign_message",
            Some(serde_json::json!({
                "message_base64": "aGVsbG8=",
                "algorithm": "schnorr",
            })),
        ),
        (
            "POST",
            "/v1/responses",
            Some(serde_json::json!({ "model": "llama-3.3-70b", "input": "hi" })),
        ),
    ] {
        let (status, _) = gateway_json_request(
            &gateway,
            &guest_sess,
            next_rid(),
            method,
            target,
            body.as_ref(),
            Some(Credential::new(CredentialKind::Bearer, host_access.clone()).unwrap()),
        )
        .await;
        assert_eq!(
            status, 401,
            "managed host must be denied on {method} {target}"
        );
    }

    // Managed-host refresh token must be rejected on ordinary POST /refresh and POST /logout.
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "POST",
        "/refresh",
        None,
        Some(Credential::new(CredentialKind::Resumption, host_refresh_1.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 401);
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "POST",
        "/logout",
        Some(&serde_json::json!({ "refresh_token": host_refresh_1 })),
        Some(Credential::new(CredentialKind::Resumption, host_refresh_1.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    // 4. Managed-host PoP refresh + RFC 9700 reuse detection + relay lease invalidation.
    let refresh_rid_bad = next_rid();
    let bad_refresh_msg = managed_host_refresh_pop_message(
        &host_refresh_1,
        guest_sess.server.id(),
        refresh_rid_bad,
        &host_pubkey,
    );
    let bad_refresh_sig = hex::encode(other_signing.sign(&bad_refresh_msg).to_bytes());
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        refresh_rid_bad,
        "POST",
        "/auth/managed-host/refresh",
        Some(&serde_json::json!({ "signature": bad_refresh_sig })),
        Some(Credential::new(CredentialKind::Resumption, host_refresh_1.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    let refresh_rid = next_rid();
    let refresh_msg = managed_host_refresh_pop_message(
        &host_refresh_1,
        guest_sess.server.id(),
        refresh_rid,
        &host_pubkey,
    );
    let refresh_sig = hex::encode(host_signing.sign(&refresh_msg).to_bytes());
    let (status, refreshed_host) = gateway_json_request(
        &gateway,
        &guest_sess,
        refresh_rid,
        "POST",
        "/auth/managed-host/refresh",
        Some(&serde_json::json!({ "signature": refresh_sig })),
        Some(Credential::new(CredentialKind::Resumption, host_refresh_1.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let _host_access_2 = refreshed_host["access_token"].as_str().unwrap().to_string();

    // Single-step 60-second crash-recovery grace retry: retrying host_refresh_1
    // ONCE with valid PoP within 60s recovers cleanly and rotates to a fresh pair.
    let grace_rid = next_rid();
    let grace_msg = managed_host_refresh_pop_message(
        &host_refresh_1,
        guest_sess.server.id(),
        grace_rid,
        &host_pubkey,
    );
    let grace_sig = hex::encode(host_signing.sign(&grace_msg).to_bytes());
    let (status, grace_recovered) = gateway_json_request(
        &gateway,
        &guest_sess,
        grace_rid,
        "POST",
        "/auth/managed-host/refresh",
        Some(&serde_json::json!({ "signature": grace_sig })),
        Some(Credential::new(CredentialKind::Resumption, host_refresh_1.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let host_access_3 = grace_recovered["access_token"].as_str().unwrap().to_string();

    // 1h access JWT expiry returns AccessTokenExpired while the grant is still
    // active, but once revoked the exact same expired access JWT returns
    // InvalidJwt (grant revocation takes precedence over 1h access expiry).
    let expired_host_access = NewToken::new_for_managed_host(
        &authenticated.user,
        TRANSPORT_V2_MANAGED_HOST_ACCESS,
        grant_sid,
        Uuid::new_v4(),
        HostProofAlgorithm::Ed25519,
        &host_pubkey,
        chrono::Utc::now() - chrono::Duration::seconds(60),
        &app_state,
    )
    .unwrap()
    .token;
    let (status, exp_active_headers, _) = gateway_json_request_full(
        &gateway,
        &guest_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, expired_host_access.clone()).unwrap()),
        &[],
    )
    .await;
    assert_eq!(status, 401);
    let active_error_code = exp_active_headers
        .iter()
        .find(|h| h.name() == "x-opensecret-error-code")
        .map(|h| h.value());
    assert_eq!(active_error_code, Some("access_token_expired"));

    // Second replay of host_refresh_1 after the single-step grace slot was
    // consumed triggers RFC 9700 grant revocation and clears the relay lease.
    let replay_rid = next_rid();
    let replay_msg = managed_host_refresh_pop_message(
        &host_refresh_1,
        guest_sess.server.id(),
        replay_rid,
        &host_pubkey,
    );
    let replay_sig = hex::encode(host_signing.sign(&replay_msg).to_bytes());
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        replay_rid,
        "POST",
        "/auth/managed-host/refresh",
        Some(&serde_json::json!({ "signature": replay_sig })),
        Some(Credential::new(CredentialKind::Resumption, host_refresh_1).unwrap()),
    )
    .await;
    assert_eq!(status, 401);
    assert!(relay::registered_owner(&app_state, &host_pubkey).is_none());

    // Unexpired host_access_3 is immediately rejected after reuse revocation,
    // and the expired access JWT now returns InvalidJwt (not AccessTokenExpired).
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, host_access_3).unwrap()),
    )
    .await;
    assert_eq!(status, 401);
    let (status, exp_revoked_headers, _) = gateway_json_request_full(
        &gateway,
        &guest_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, expired_host_access).unwrap()),
        &[],
    )
    .await;
    assert_eq!(status, 401);
    let revoked_error_code = exp_revoked_headers
        .iter()
        .find(|h| h.name() == "x-opensecret-error-code")
        .map(|h| h.value());
    assert_ne!(revoked_error_code, Some("access_token_expired"));

    // Revoke-vs-register TOCTOU guard: a revoked managed-host session_id cannot
    // write a device lease even if invoked directly after middleware passed.
    let toctou_reg: RegisterRemoteDevice =
        serde_json::from_value(make_reg(&host_signing, None)).unwrap();
    let toctou_err = match register_inner_with_session(
        &app_state,
        &authenticated.user,
        toctou_reg,
        Some(grant_sid),
    ) {
        Ok(_) => panic!("revoked managed host must not write remote_enrollment_records"),
        Err(err) => err,
    };
    assert!(matches!(toctou_err, ApiError::InvalidJwt));
    assert!(relay::registered_owner(&app_state, &host_pubkey).is_none());

    // 5. Auto-supersede on reauth, relay-lease preservation, and POST /auth/managed-host/logout.
    let mint_and_redeem = |user_access: String, rid: RequestId| {
        let gateway = gateway.clone();
        let user_sess_ref = &user_sess;
        let guest_sess_ref = &guest_sess;
        let host_pubkey = host_pubkey.clone();
        let host_signing = host_signing.clone();
        async move {
            let (st, gr) = gateway_json_request(
                &gateway,
                user_sess_ref,
                RequestId::random(),
                "POST",
                "/auth/managed-host/grant",
                Some(&serde_json::json!({
                    "target_session_id": guest_sess_ref.server.id().to_string(),
                    "target_request_id": rid.to_string(),
                    "host_public_key": host_pubkey,
                    "device_name": "Sandbox Reauth",
                })),
                Some(Credential::new(CredentialKind::Bearer, user_access).unwrap()),
            )
            .await;
            assert_eq!(st, 200);
            let g = gr["grant"].as_str().unwrap().to_string();
            let sid = Uuid::parse_str(gr["session_id"].as_str().unwrap()).unwrap();
            let msg =
                managed_host_redeem_pop_message(&g, guest_sess_ref.server.id(), rid, &host_pubkey);
            let sig = hex::encode(host_signing.sign(&msg).to_bytes());
            let (st, auth) = gateway_json_request(
                &gateway,
                guest_sess_ref,
                rid,
                "POST",
                "/auth/managed-host/redeem",
                Some(&serde_json::json!({ "grant": g, "signature": sig })),
                None,
            )
            .await;
            assert_eq!(st, 200);
            (
                sid,
                auth["access_token"].as_str().unwrap().to_string(),
                auth["refresh_token"].as_str().unwrap().to_string(),
            )
        }
    };

    let (reauth_sid_1, reauth_access_1, _reauth_refresh_1) =
        mint_and_redeem(user2_access_latest.clone(), next_rid()).await;
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(&host_signing, None)),
        Some(Credential::new(CredentialKind::Bearer, reauth_access_1.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert!(relay::registered_owner(&app_state, &host_pubkey).is_some());

    // Redeeming a fresh grant for the same (user_id, host_public_key) atomically
    // supersedes reauth_sid_1 WITHOUT deleting the host's relay lease.
    let (reauth_sid_2, reauth_access_2, reauth_refresh_2) =
        mint_and_redeem(user2_access_latest.clone(), next_rid()).await;
    assert!(relay::registered_owner(&app_state, &host_pubkey).is_some());
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, reauth_access_1).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    // Idempotent re-revoke of old grant_sid / superseded reauth_sid_1 must NOT
    // delete the reauthorized host's relay lease.
    for old_sid in [grant_sid, reauth_sid_1] {
        let (status, _) = gateway_json_request(
            &gateway,
            &user_sess,
            next_rid(),
            "POST",
            &format!("/v1/managed-hosts/{old_sid}/revoke"),
            None,
            Some(Credential::new(CredentialKind::Bearer, user2_access_latest.clone()).unwrap()),
        )
        .await;
        assert_eq!(status, 200);
        assert!(relay::registered_owner(&app_state, &host_pubkey).is_some());
    }

    // Host voluntary self-logout via POST /auth/managed-host/logout revokes
    // reauth_sid_2 with RevocationReason::Logout, clears relay lease, and is idempotent.
    let logout_rid_1 = next_rid();
    let logout_msg_1 = managed_host_logout_pop_message(
        &reauth_refresh_2,
        guest_sess.server.id(),
        logout_rid_1,
        &host_pubkey,
    );
    let logout_sig_1 = hex::encode(host_signing.sign(&logout_msg_1).to_bytes());
    let (status, logout_resp_1) = gateway_json_request(
        &gateway,
        &guest_sess,
        logout_rid_1,
        "POST",
        "/auth/managed-host/logout",
        Some(&serde_json::json!({ "signature": logout_sig_1 })),
        Some(Credential::new(CredentialKind::Resumption, reauth_refresh_2.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(logout_resp_1["session_id"], reauth_sid_2.to_string());
    assert!(relay::registered_owner(&app_state, &host_pubkey).is_none());

    let logout_rid_2 = next_rid();
    let logout_msg_2 = managed_host_logout_pop_message(
        &reauth_refresh_2,
        guest_sess.server.id(),
        logout_rid_2,
        &host_pubkey,
    );
    let logout_sig_2 = hex::encode(host_signing.sign(&logout_msg_2).to_bytes());
    let (status, logout_resp_2) = gateway_json_request(
        &gateway,
        &guest_sess,
        logout_rid_2,
        "POST",
        "/auth/managed-host/logout",
        Some(&serde_json::json!({ "signature": logout_sig_2 })),
        Some(Credential::new(CredentialKind::Resumption, reauth_refresh_2).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(logout_resp_2["revoked_at"], logout_resp_1["revoked_at"]);

    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, reauth_access_2).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    // 6. Grant expiry (30d inactivity / 90d absolute) rejects unexpired access token with 401 InvalidJwt.
    let (exp_sid, exp_access, _) = mint_and_redeem(user2_access_latest.clone(), next_rid()).await;
    {
        let row = app_state.db.get_auth_session(exp_sid).unwrap().unwrap();
        let binding = SessionBinding {
            session_id: exp_sid,
            user_id: alice_id,
            project_id: project.id,
            deployment: "local",
            category: SessionCategory::ManagedWorkHost,
        };
        let mut record = binding.open(&app_state.enclave_key, &row.ciphertext).unwrap();
        let expired_ts = chrono::Utc::now().timestamp() - 10;
        record.inactivity_expires_at = expired_ts;
        let resealed = binding.seal(&app_state.enclave_key, &record).unwrap();
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::update(auth_sessions::table.find(exp_sid))
            .set(auth_sessions::ciphertext.eq(resealed))
            .execute(conn)
            .unwrap();
    }
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, exp_access).unwrap()),
    )
    .await;
    assert_eq!(status, 401);
    {
        // Sync SQL hint column with AEAD expiry after verifying ciphertext precedence.
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::update(auth_sessions::table.find(exp_sid))
            .set(auth_sessions::expires_at.eq(chrono::Utc::now().timestamp() - 10))
            .execute(conn)
            .unwrap();
    }

    // 7. Password change revokes active managed hosts + relay leases (preserving
    // 90-day audit history with RevocationReason::PasswordChanged and leaving
    // personal-device admissions intact) AND blocks redemption of previously
    // minted 5-minute handoff grants (managed-host and native-handoff usid).
    let (pw_host_sid, pw_host_access, _) =
        mint_and_redeem(user2_access_latest.clone(), next_rid()).await;
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(&host_signing, None)),
        Some(Credential::new(CredentialKind::Bearer, pw_host_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert!(relay::registered_owner(&app_state, &host_pubkey).is_some());

    // Register a personal non-managed execution device + pending admission so we
    // verify non-destructive password change preserves personal-device admissions.
    let personal_exec_signing = unique_test_signing_key(marker, "personal-exec");
    let personal_exec_pubkey = hex::encode(personal_exec_signing.verifying_key().to_bytes());
    let personal_window_id = Uuid::new_v4();
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(&personal_exec_signing, Some(personal_window_id))),
        Some(Credential::new(CredentialKind::Bearer, user2_access_latest.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let (status, personal_admission) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/v1/remote/admissions",
        Some(&serde_json::json!({
            "controller": other_pubkey,
            "execution": personal_exec_pubkey,
            "window": personal_window_id,
        })),
        Some(Credential::new(CredentialKind::Bearer, user2_access_latest.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let personal_admission_handle = personal_admission["handle"].as_str().unwrap().to_string();

    // Mint a pending 5-minute handoff grant BEFORE changing password.
    let pending_rid = next_rid();
    let (status, pending_grant_resp) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/auth/managed-host/grant",
        Some(&serde_json::json!({
            "target_session_id": guest_sess.server.id().to_string(),
            "target_request_id": pending_rid.to_string(),
            "host_public_key": host_pubkey,
        })),
        Some(Credential::new(CredentialKind::Bearer, user2_access_latest.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let pending_grant = pending_grant_resp["grant"].as_str().unwrap().to_string();

    // Also mint a native-handoff grant bound to a separate durable user session,
    // revoke that session via POST /logout, and verify usid binding blocks redeem.
    let (status, handoff_login) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/login",
        Some(&serde_json::json!({
            "email": alice_email,
            "password": password,
            "client_id": project.client_id,
        })),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let handoff_access = handoff_login["access_token"].as_str().unwrap().to_string();
    let handoff_refresh = handoff_login["refresh_token"].as_str().unwrap().to_string();
    let native_redeem_rid = next_rid();
    let (status, native_grant_resp) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/auth/native-handoff/grant",
        Some(&serde_json::json!({
            "native_session_id": guest_sess.server.id().to_string(),
            "native_request_id": native_redeem_rid.to_string(),
        })),
        Some(Credential::new(CredentialKind::Bearer, handoff_access).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let native_grant = native_grant_resp["grant"].as_str().unwrap().to_string();
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/logout",
        Some(&serde_json::json!({ "refresh_token": handoff_refresh })),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        native_redeem_rid,
        "POST",
        "/auth/native-handoff/redeem",
        Some(&serde_json::json!({ "grant": native_grant })),
        None,
    )
    .await;
    assert_eq!(status, 401);

    // Change password.
    let (status, pw_changed) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/protected/change_password",
        Some(&serde_json::json!({
            "current_password": password,
            "new_password": new_password,
        })),
        Some(Credential::new(CredentialKind::Bearer, user2_access_latest).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let fresh_user_access = pw_changed["access_token"].as_str().unwrap().to_string();

    // Existing managed host is revoked (audit row preserved with PasswordChanged)
    // and its relay lease is gone, while personal-device admission survived.
    assert!(relay::registered_owner(&app_state, &host_pubkey).is_none());
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, pw_host_access).unwrap()),
    )
    .await;
    assert_eq!(status, 401);
    let pw_host_row = app_state
        .db
        .get_auth_session(pw_host_sid)
        .unwrap()
        .expect("non-destructive password change must preserve 90d audit history");
    let pw_host_record = SessionBinding {
        session_id: pw_host_sid,
        user_id: alice_id,
        project_id: project.id,
        deployment: "local",
        category: SessionCategory::ManagedWorkHost,
    }
    .open(&app_state.enclave_key, &pw_host_row.ciphertext)
    .unwrap();
    assert_eq!(
        pw_host_record.revocation_reason,
        Some(RevocationReason::PasswordChanged)
    );
    let (status, personal_check) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/v1/remote/admissions/check",
        Some(&serde_json::json!({
            "handle": personal_admission_handle,
            "controller": other_pubkey,
            "execution": personal_exec_pubkey,
            "window": personal_window_id,
        })),
        Some(Credential::new(CredentialKind::Bearer, fresh_user_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(personal_check["valid"], true);

    // Pending grant minted by the pre-password-change user session MUST fail redemption!
    let pending_msg = managed_host_redeem_pop_message(
        &pending_grant,
        guest_sess.server.id(),
        pending_rid,
        &host_pubkey,
    );
    let pending_sig = hex::encode(host_signing.sign(&pending_msg).to_bytes());
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        pending_rid,
        "POST",
        "/auth/managed-host/redeem",
        Some(&serde_json::json!({
            "grant": pending_grant,
            "signature": pending_sig,
        })),
        None,
    )
    .await;
    assert_eq!(status, 401);

    // Caller's fresh post-password-change user session works and lists 0 active hosts
    // (only revoked/expired historical audit entries remain).
    let (status, listed) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/v1/managed-hosts",
        None,
        Some(Credential::new(CredentialKind::Bearer, fresh_user_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let now_after_pw = chrono::Utc::now().timestamp();
    assert_eq!(
        listed["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|h| {
                h["revoked_at"].is_null()
                    && h["inactivity_expires_at"].as_i64().unwrap_or(0) > now_after_pw
            })
            .count(),
        0
    );
    let (status, sessions_after_pw) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/v1/sessions",
        None,
        Some(Credential::new(CredentialKind::Bearer, fresh_user_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let pw_sessions = sessions_after_pw["sessions"].as_array().unwrap();
    assert_eq!(
        pw_sessions
            .iter()
            .filter(|s| s["category"] == "managed_work_host" && s["is_active"] == true)
            .count(),
        0
    );
    let pw_host_summary = pw_sessions
        .iter()
        .find(|s| s["session_id"] == pw_host_sid.to_string())
        .expect("password-changed managed host must remain in 90d audit history");
    assert_eq!(pw_host_summary["is_active"], false);
    assert_eq!(pw_host_summary["revocation_reason"], "password_changed");

    // 8. Capacity behavior at MAX_ACTIVE_SESSIONS_PER_CATEGORY (64):
    //    - 65th SessionCategory::User login LRU-evicts the oldest active user
    //      session (its unexpired access JWT immediately 401s) without locking
    //      the user out.
    //    - 65th SessionCategory::ManagedWorkHost redemption still returns 429.
    {
        let older_ts = chrono::Utc::now() - chrono::Duration::seconds(60);
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::update(
            auth_sessions::table
                .filter(auth_sessions::user_id.eq(alice_id))
                .filter(auth_sessions::category.eq(SessionCategory::User.as_str())),
        )
        .set((
            auth_sessions::created_at.eq(older_ts),
            auth_sessions::updated_at.eq(older_ts),
        ))
        .execute(conn)
        .unwrap();
    }
    let fresh_auth = app_state
        .authenticate_user(Some(alice_email.clone()), None, new_password.into(), project.id)
        .await
        .unwrap()
        .unwrap();
    for _ in 1..MAX_ACTIVE_SESSIONS_PER_CATEGORY {
        issue_durable_user_tokens(
            &fresh_auth.user,
            &fresh_auth.auth_context,
            &app_state,
            Some("chat".into()),
            UserSessionIssuanceGuard::None,
        )
        .unwrap();
    }
    // At exactly 64 active user sessions, the oldest session is still valid.
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, fresh_user_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);

    // 65th user login succeeds via gateway and LRU-evicts the oldest user session.
    let (status, login_65) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/login",
        Some(&serde_json::json!({
            "email": alice_email,
            "password": new_password,
            "client_id": project.client_id,
        })),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let user_access_65 = login_65["access_token"].as_str().unwrap().to_string();

    // Active user session count remains capped at 64.
    let active_user_count = {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        auth_sessions::table
            .filter(auth_sessions::user_id.eq(alice_id))
            .filter(auth_sessions::category.eq(SessionCategory::User.as_str()))
            .filter(auth_sessions::revoked_at.is_null())
            .count()
            .get_result::<i64>(conn)
            .unwrap()
    };
    assert_eq!(active_user_count, MAX_ACTIVE_SESSIONS_PER_CATEGORY);

    // Evicted oldest user session's unexpired access token immediately returns 401
    // AND the evicted row is soft-revoked (preserved in audit history with
    // SessionLimitEvicted rather than hard-deleted).
    let fresh_user_sid = Uuid::parse_str(
        crate::jwt::validate_token(
            &fresh_user_access,
            &app_state,
            crate::jwt::TRANSPORT_V2_USER_ACCESS,
        )
        .unwrap()
        .session_id
        .as_deref()
        .unwrap(),
    )
    .unwrap();
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, fresh_user_access).unwrap()),
    )
    .await;
    assert_eq!(status, 401);
    let evicted_row = app_state
        .db
        .get_auth_session(fresh_user_sid)
        .unwrap()
        .expect("LRU-evicted user session must remain in audit history");
    let evicted_record = (SessionBinding {
        session_id: fresh_user_sid,
        user_id: alice_id,
        project_id: project.id,
        deployment: &app_state.app_mode.to_string(),
        category: SessionCategory::User,
    })
    .open(&app_state.enclave_key, &evicted_row.ciphertext)
    .unwrap();
    assert!(evicted_record.revoked_at.is_some());
    assert_eq!(
        evicted_record.revocation_reason,
        Some(RevocationReason::SessionLimitEvicted)
    );

    // 65th user session is active and works.
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, user_access_65.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);

    // Managed-host grants strictly enforce the 64-session cap for distinct hosts
    // with 429 TooManyRequests, while reauthorizing one of the existing 64 hosts
    // supersedes its prior grant without hitting 429.
    let (issuing_sid, issuing_access, _) = issue_durable_user_tokens(
        &fresh_auth.user,
        &fresh_auth.auth_context,
        &app_state,
        Some("work".into()),
        UserSessionIssuanceGuard::None,
    )
    .unwrap();
    let now_ts = chrono::Utc::now().timestamp();
    let deployment = app_state.app_mode.to_string();
    let mut existing_cap_key = None;
    for i in 0..MAX_ACTIVE_SESSIONS_PER_CATEGORY {
        let distinct_signing = unique_test_signing_key(marker, &format!("cap-host-{i}"));
        let distinct_pubkey = hex::encode(distinct_signing.verifying_key().as_bytes());
        if i == 0 {
            existing_cap_key = Some((distinct_signing, distinct_pubkey.clone()));
        }
        let rec = new_managed_host_session_record(
            Uuid::new_v4(),
            alice_id,
            project.id,
            deployment.clone(),
            HostProofAlgorithm::Ed25519,
            distinct_pubkey,
            Uuid::new_v4(),
            Some(format!("Sandbox {i}")),
            now_ts,
        );
        let binding = SessionBinding {
            session_id: rec.session_id,
            user_id: rec.user_id,
            project_id: rec.project_id,
            deployment: &deployment,
            category: SessionCategory::ManagedWorkHost,
        };
        let ct = binding.seal(&app_state.enclave_key, &rec).unwrap();
        let row = NewAuthSessionRow::from_sealed(&rec, ct).unwrap();
        app_state
            .db
            .redeem_managed_host_auth_session(
                issuing_sid,
                alice_id,
                project.id,
                &deployment,
                &app_state.enclave_key,
                &row,
                now_ts,
            )
            .unwrap();
    }
    // 65th distinct host key -> 429 TooManyRequests.
    let cap_rid = next_rid();
    let (status, cap_grant_resp) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/auth/managed-host/grant",
        Some(&serde_json::json!({
            "target_session_id": guest_sess.server.id().to_string(),
            "target_request_id": cap_rid.to_string(),
            "host_public_key": host_pubkey,
            "device_name": "Sandbox 65",
        })),
        Some(Credential::new(CredentialKind::Bearer, issuing_access.token.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let cap_grant = cap_grant_resp["grant"].as_str().unwrap().to_string();
    let cap_msg = managed_host_redeem_pop_message(
        &cap_grant,
        guest_sess.server.id(),
        cap_rid,
        &host_pubkey,
    );
    let cap_sig = hex::encode(host_signing.sign(&cap_msg).to_bytes());
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        cap_rid,
        "POST",
        "/auth/managed-host/redeem",
        Some(&serde_json::json!({ "grant": cap_grant, "signature": cap_sig })),
        None,
    )
    .await;
    assert_eq!(status, 429);

    // Reauthorizing an already-active host key at 64/64 succeeds (auto-supersedes).
    let (existing_signing, existing_pubkey) = existing_cap_key.unwrap();
    let reauth_cap_rid = next_rid();
    let (status, reauth_cap_grant_resp) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/auth/managed-host/grant",
        Some(&serde_json::json!({
            "target_session_id": guest_sess.server.id().to_string(),
            "target_request_id": reauth_cap_rid.to_string(),
            "host_public_key": existing_pubkey,
            "device_name": "Sandbox 0 Reauth",
        })),
        Some(Credential::new(CredentialKind::Bearer, issuing_access.token).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let reauth_cap_grant = reauth_cap_grant_resp["grant"].as_str().unwrap().to_string();
    let reauth_cap_msg = managed_host_redeem_pop_message(
        &reauth_cap_grant,
        guest_sess.server.id(),
        reauth_cap_rid,
        &existing_pubkey,
    );
    let reauth_cap_sig = hex::encode(existing_signing.sign(&reauth_cap_msg).to_bytes());
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        reauth_cap_rid,
        "POST",
        "/auth/managed-host/redeem",
        Some(&serde_json::json!({ "grant": reauth_cap_grant, "signature": reauth_cap_sig })),
        None,
    )
    .await;
    assert_eq!(status, 200);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_sessions_audit_and_revocation_end_to_end() {
    use crate::{
        auth_sessions::{
            managed_host_redeem_pop_message, new_user_session_record, RevocationReason,
            SessionBinding, SessionCategory,
        },
        db::setup_test_db,
        jwt::{NewToken, TokenType},
        login_routes::RegisterCredentials,
        models::{
            auth_sessions::NewAuthSessionRow,
            org_projects::NewOrgProject,
            orgs::NewOrg,
            schema::auth_sessions,
        },
        web::remote::{relay, types::*},
        AppMode, AppStateBuilder,
    };
    use diesel::{ExpressionMethods, QueryDsl, RunQueryDsl};
    use ed25519_dalek::{Signer, SigningKey};
    use uuid::Uuid;

    async fn check_operation(
        request: impl std::future::Future<Output = (u16, serde_json::Value)>,
        expected_status: u16,
        identity: Option<(Uuid, &str)>,
        presented_secret: &str,
    ) -> serde_json::Value {
        let ((status, body), logs) = crate::log_redaction::capture_info_logs(request).await;
        assert_eq!(status, expected_status);
        assert!(!logs.contains(presented_secret));
        for field in ["email", "access_token", "refresh_token", "key"] {
            if let Some(value) = body[field].as_str() {
                assert!(!logs.contains(value));
            }
        }
        let mut events = logs
            .lines()
            .filter(|line| line.contains("opensecret.transport_v2.account:"));
        if let Some((owner, auth)) = identity {
            let event = events.next().expect("missing authenticated operation");
            assert!(event.contains("kind=\"authenticated_operation\""));
            assert!(event.contains(&format!("user_uuid={owner}")));
            assert!(event.contains(&format!("auth=\"{auth}\"")));
            assert!(event.contains(&format!("inner_status={status}")));
            if status == 403 {
                assert!(event.contains(r#"reason="email_verification_required""#));
            }
        }
        assert!(events.next().is_none(), "unexpected account event");
        body
    }

    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated local Postgres");
    let database_host = url::Url::parse(&database_url).expect("database URL must parse");
    assert!(matches!(
        database_host.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ));

    let (billing_url, _billing_server) = spawn_paid_billing_stub().await;
    let app_state = Arc::new(
        AppStateBuilder::default()
            .app_mode(AppMode::Local)
            .db(setup_test_db(database_url))
            .enclave_key([42u8; 32].to_vec())
            .aws_credential_manager(Arc::new(tokio::sync::RwLock::new(None)))
            .openai_api_base("http://127.0.0.1:9".to_string())
            .tinfoil_api_base("http://127.0.0.1:9".to_string())
            .billing_api_key(Some("synthetic-remote-billing".to_string()))
            .billing_server_url(Some(billing_url))
            .jwt_secret([24u8; 32].to_vec())
            .build()
            .await
            .unwrap(),
    );

    let marker = Uuid::new_v4();
    let org = app_state
        .db
        .create_org(NewOrg::new(format!("sessions-m1-{marker}")))
        .unwrap();
    let project = app_state
        .db
        .create_org_project(NewOrgProject::new(org.id, "sessions-m1".to_string()))
        .unwrap();
    let alice_email = format!("m1-sessions-{marker}@opensecret.cloud");
    let password = "sessions-m1-password-1";
    let alice = app_state
        .register_user(RegisterCredentials {
            name: Some("Alice Sessions".into()),
            email: Some(alice_email.clone()),
            password: password.into(),
            client_id: project.client_id,
            turnstile_token: None,
            turnstile_client_status: None,
        })
        .await
        .unwrap();

    let application = crate::transport_v2_application(app_state.clone());
    let user_sess = test_session(0xE1);
    let guest_sess = test_session(0xE2);
    let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(4).unwrap()));
    sessions.insert(Arc::clone(&user_sess.server)).unwrap();
    sessions.insert(Arc::clone(&guest_sess.server)).unwrap();
    let gateway = request_router(application, sessions);
    let mut seq = 0u32;
    let mut next_rid = || {
        seq += 1;
        let mut bytes = [0u8; 16];
        bytes[12..16].copy_from_slice(&seq.to_be_bytes());
        RequestId::from_bytes(bytes)
    };

    // 1. Login from "work", "chat", and an unlabeled client.
    let login_work = check_operation(
        gateway_json_request_with_headers(
            &gateway,
            &user_sess,
            next_rid(),
            "POST",
            "/login",
            Some(&serde_json::json!({
                "email": alice_email,
                "password": password,
                "client_id": project.client_id,
            })),
            None,
            &[("x-maple-client-app", "work")],
        ),
        200,
        Some((alice.uuid, "password")),
        password,
    )
    .await;
    let alice_id = Uuid::parse_str(login_work["id"].as_str().unwrap()).unwrap();
    assert_eq!(alice_id, alice.uuid);
    let work_access = login_work["access_token"].as_str().unwrap().to_string();

    // A verified JWT identifies the caller even when the email gate denies key creation.
    let key_request = serde_json::json!({"name": "audit-test"});
    let create_key = |rid| {
        gateway_json_request(
            &gateway,
            &user_sess,
            rid,
            "POST",
            "/protected/api-keys",
            Some(&key_request),
            Some(Credential::new(CredentialKind::Bearer, work_access.clone()).unwrap()),
        )
    };
    let jwt = Some((alice_id, "jwt"));
    check_operation(create_key(next_rid()), 403, jwt, &work_access).await;
    verify_test_user_email(&app_state, alice_id);
    let created = check_operation(create_key(next_rid()), 200, jwt, &work_access).await;
    let key = Uuid::parse_str(created["key"].as_str().unwrap()).unwrap();
    assert!(key != alice_id);

    // The empty body fails before inference. Reusing the same transport with
    // the account UUID as a bogus API key must not inherit the last identity.
    for (credential, status, identity) in [
        (key, 400, Some((alice_id, "api_key"))),
        (alice_id, 401, None),
    ] {
        let credential = credential.to_string();
        check_operation(
            gateway_json_request(
                &gateway,
                &user_sess,
                next_rid(),
                "POST",
                "/v1/chat/completions",
                None,
                Some(Credential::new(CredentialKind::ApiKey, credential.clone()).unwrap()),
            ),
            status,
            identity,
            &credential,
        )
        .await;
    }

    let (status, login_chat) = gateway_json_request_with_headers(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/login",
        Some(&serde_json::json!({
            "email": alice_email,
            "password": password,
            "client_id": project.client_id,
        })),
        None,
        &[("x-maple-client-app", "chat")],
    )
    .await;
    assert_eq!(status, 200);
    let chat_access = login_chat["access_token"].as_str().unwrap().to_string();

    let (status, login_plain) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/login",
        Some(&serde_json::json!({
            "email": alice_email,
            "password": password,
            "client_id": project.client_id,
        })),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let plain_access = login_plain["access_token"].as_str().unwrap().to_string();

    // Helper to mint + redeem a managed host and register its relay device.
    let make_reg = |key: &SigningKey| {
        let reg = RemoteRegistration {
            account: alice_id,
            project: project.client_id,
            deployment: "local".into(),
            channel: "unpackaged".into(),
            endpoint: hex::encode(key.verifying_key().to_bytes()),
            name: "Session Sandbox".into(),
            addresses: RemoteAddresses::default(),
            accepting_connections: true,
            window: None,
        };
        let sig = hex::encode(key.sign(&reg.proof_message().unwrap()).to_bytes());
        serde_json::to_value(RegisterRemoteDevice {
            registration: reg,
            signature: sig,
        })
        .unwrap()
    };

    let host1_signing = unique_test_signing_key(marker, "audit-host-1");
    let host1_pubkey = hex::encode(host1_signing.verifying_key().to_bytes());
    let host1_rid = next_rid();
    let (status, host1_grant_resp) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/auth/managed-host/grant",
        Some(&serde_json::json!({
            "target_session_id": guest_sess.server.id().to_string(),
            "target_request_id": host1_rid.to_string(),
            "host_public_key": host1_pubkey,
            "device_name": "Audit Sandbox 1",
        })),
        Some(Credential::new(CredentialKind::Bearer, work_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let host1_sid = Uuid::parse_str(host1_grant_resp["session_id"].as_str().unwrap()).unwrap();
    let host1_grant = host1_grant_resp["grant"].as_str().unwrap().to_string();
    let host1_msg =
        managed_host_redeem_pop_message(&host1_grant, guest_sess.server.id(), host1_rid, &host1_pubkey);
    let host1_sig = hex::encode(host1_signing.sign(&host1_msg).to_bytes());
    let host1_auth = check_operation(
        gateway_json_request(
            &gateway,
            &guest_sess,
            host1_rid,
            "POST",
            "/auth/managed-host/redeem",
            Some(&serde_json::json!({ "grant": host1_grant, "signature": host1_sig })),
            None,
        ),
        200,
        Some((alice_id, "managed_handoff")),
        &host1_grant,
    )
    .await;
    let host1_access = host1_auth["access_token"].as_str().unwrap().to_string();
    check_operation(
        gateway_json_request(
            &gateway,
            &guest_sess,
            next_rid(),
            "POST",
            "/v1/remote/devices",
            Some(&make_reg(&host1_signing)),
            Some(Credential::new(CredentialKind::Bearer, host1_access.clone()).unwrap()),
        ),
        200,
        Some((alice_id, "managed_host")),
        &host1_access,
    )
    .await;
    assert!(relay::registered_owner(&app_state, &host1_pubkey).is_some());

    // 2. ManagedWorkHost gets 401 on all 3 /v1/sessions* routes.
    for (method, path, body) in [
        ("GET", "/v1/sessions", None),
        ("POST", &format!("/v1/sessions/{host1_sid}/revoke"), None),
        (
            "POST",
            "/v1/sessions/revoke-others",
            Some(serde_json::json!({ "include_managed_hosts": false })),
        ),
    ] {
        let (status, _) = gateway_json_request(
            &gateway,
            &guest_sess,
            next_rid(),
            method,
            path,
            body.as_ref(),
            Some(Credential::new(CredentialKind::Bearer, host1_access.clone()).unwrap()),
        )
        .await;
        assert_eq!(status, 401, "managed host must be denied on {method} {path}");
    }

    // 3. GET /v1/sessions as work session returns all 4 sessions with client_app and is_current.
    let (status, listed) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/v1/sessions",
        None,
        Some(Credential::new(CredentialKind::Bearer, work_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let items = listed["sessions"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    assert_eq!(
        items.iter().filter(|s| s["is_current"] == true).count(),
        1
    );
    let work_item = items
        .iter()
        .find(|s| s["is_current"] == true)
        .expect("work session should be marked current");
    assert_eq!(work_item["category"], "user");
    assert_eq!(work_item["client_app"], "work");
    assert_eq!(work_item["is_active"], true);
    let chat_item = items
        .iter()
        .find(|s| s["client_app"] == "chat")
        .expect("chat session should record client_app=chat");
    let chat_sid = Uuid::parse_str(chat_item["session_id"].as_str().unwrap()).unwrap();
    assert!(items
        .iter()
        .any(|s| s["category"] == "user" && s["client_app"].is_null()));
    let host1_item = items
        .iter()
        .find(|s| s["session_id"] == host1_sid.to_string())
        .expect("managed host must appear in GET /v1/sessions");
    assert_eq!(host1_item["category"], "managed_work_host");
    assert_eq!(host1_item["client_app"], "managed_work_host");
    assert_eq!(host1_item["device_name"], "Audit Sandbox 1");
    assert_eq!(host1_item["host_public_key"], host1_pubkey);

    // 4. Legacy stateless token (sid: None) succeeds on GET /v1/sessions with is_current=false.
    let auth = app_state
        .authenticate_user(Some(alice_email.clone()), None, password.into(), project.id)
        .await
        .unwrap()
        .unwrap();
    let legacy_access = NewToken::new_with_auth_context(
        &auth.user,
        TokenType::TransportV2Access,
        &app_state,
        &auth.auth_context,
    )
    .unwrap()
    .token;
    let legacy_access_after_revoke = legacy_access.clone();
    let (status, legacy_listed) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/v1/sessions",
        None,
        Some(Credential::new(CredentialKind::Bearer, legacy_access).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert!(legacy_listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["is_current"] == false));

    // 5. POST /v1/sessions/:id/revoke revokes another user session (idempotent + 404 on unknown).
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        &format!("/v1/sessions/{}/revoke", Uuid::new_v4()),
        None,
        Some(Credential::new(CredentialKind::Bearer, work_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 404);

    let (status, rev_chat_1) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        &format!("/v1/sessions/{chat_sid}/revoke"),
        None,
        Some(Credential::new(CredentialKind::Bearer, work_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(rev_chat_1["category"], "user");
    let (status, rev_chat_2) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        &format!("/v1/sessions/{chat_sid}/revoke"),
        None,
        Some(Credential::new(CredentialKind::Bearer, work_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(rev_chat_1["revoked_at"], rev_chat_2["revoked_at"]);

    check_operation(
        gateway_json_request(
            &gateway,
            &user_sess,
            next_rid(),
            "GET",
            "/protected/user",
            None,
            Some(Credential::new(CredentialKind::Bearer, chat_access.clone()).unwrap()),
        ),
        401,
        None,
        &chat_access,
    )
    .await;

    // 6. POST /v1/sessions/:id/revoke also revokes a managed host and clears its relay lease.
    let (status, rev_host1) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        &format!("/v1/sessions/{host1_sid}/revoke"),
        None,
        Some(Credential::new(CredentialKind::Bearer, work_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(rev_host1["category"], "managed_work_host");
    assert!(relay::registered_owner(&app_state, &host1_pubkey).is_none());
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, host1_access).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    // Recently revoked sessions stay visible in GET /v1/sessions with revocation_reason, ordered after active.
    let (status, listed_after_revokes) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/v1/sessions",
        None,
        Some(Credential::new(CredentialKind::Bearer, work_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let after_items = listed_after_revokes["sessions"].as_array().unwrap();
    assert_eq!(after_items.len(), 4);
    assert!(after_items[0]["revoked_at"].is_null());
    assert_eq!(after_items[0]["is_active"], true);
    assert!(after_items[1]["revoked_at"].is_null());
    assert_eq!(after_items[1]["is_active"], true);
    assert!(after_items[2]["revoked_at"].is_number());
    assert_eq!(after_items[2]["is_active"], false);
    assert!(after_items[3]["revoked_at"].is_number());
    assert_eq!(after_items[3]["is_active"], false);
    let chat_hist = after_items
        .iter()
        .find(|s| s["session_id"] == chat_sid.to_string())
        .unwrap();
    assert_eq!(chat_hist["revocation_reason"], "user_revoked_session");
    let host1_hist = after_items
        .iter()
        .find(|s| s["session_id"] == host1_sid.to_string())
        .unwrap();
    assert_eq!(host1_hist["revocation_reason"], "user_revoked_host");

    // 7. POST /v1/sessions/revoke-others with include_managed_hosts=false keeps caller + host2, revokes plain user session.
    let host2_signing = unique_test_signing_key(marker, "audit-host-2");
    let host2_pubkey = hex::encode(host2_signing.verifying_key().to_bytes());
    let host2_rid = next_rid();
    let (status, host2_grant_resp) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/auth/managed-host/grant",
        Some(&serde_json::json!({
            "target_session_id": guest_sess.server.id().to_string(),
            "target_request_id": host2_rid.to_string(),
            "host_public_key": host2_pubkey,
            "device_name": "Audit Sandbox 2",
        })),
        Some(Credential::new(CredentialKind::Bearer, work_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let host2_grant = host2_grant_resp["grant"].as_str().unwrap().to_string();
    let host2_msg =
        managed_host_redeem_pop_message(&host2_grant, guest_sess.server.id(), host2_rid, &host2_pubkey);
    let host2_sig = hex::encode(host2_signing.sign(&host2_msg).to_bytes());
    let (status, host2_auth) = gateway_json_request(
        &gateway,
        &guest_sess,
        host2_rid,
        "POST",
        "/auth/managed-host/redeem",
        Some(&serde_json::json!({ "grant": host2_grant, "signature": host2_sig })),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let host2_access = host2_auth["access_token"].as_str().unwrap().to_string();
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(&host2_signing)),
        Some(Credential::new(CredentialKind::Bearer, host2_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert!(relay::registered_owner(&app_state, &host2_pubkey).is_some());

    let (status, rev_others_users) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/v1/sessions/revoke-others",
        Some(&serde_json::json!({ "include_managed_hosts": false })),
        Some(Credential::new(CredentialKind::Bearer, work_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(rev_others_users["revoked_count"], 1);
    assert_eq!(rev_others_users["revoked_user_count"], 1);
    assert_eq!(rev_others_users["revoked_managed_host_count"], 0);

    // POST /v1/sessions/revoke-others advances users.legacy_tokens_revoked_before
    // so pre-rollout/OAuth legacy stateless tokens immediately fail closed.
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, legacy_access_after_revoke).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    // Caller (work) still works; plain user session is 401; host2 + relay lease still active.
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, work_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, plain_access).unwrap()),
    )
    .await;
    assert_eq!(status, 401);
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, host2_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert!(relay::registered_owner(&app_state, &host2_pubkey).is_some());

    // 8. POST /v1/sessions/revoke-others with include_managed_hosts=true revokes host2 + relay lease while preserving caller.
    let (status, rev_others_all) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/v1/sessions/revoke-others",
        Some(&serde_json::json!({ "include_managed_hosts": true })),
        Some(Credential::new(CredentialKind::Bearer, work_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(rev_others_all["revoked_count"], 1);
    assert_eq!(rev_others_all["revoked_user_count"], 0);
    assert_eq!(rev_others_all["revoked_managed_host_count"], 1);
    assert!(relay::registered_owner(&app_state, &host2_pubkey).is_none());

    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, work_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, host2_access).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    // 9. Revocation churn (>256 newer revoked rows) must NEVER hide an older active session.
    {
        let older_ts = chrono::Utc::now() - chrono::Duration::seconds(120);
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::update(
            auth_sessions::table
                .filter(auth_sessions::user_id.eq(alice_id))
                .filter(auth_sessions::revoked_at.is_null()),
        )
        .set((
            auth_sessions::created_at.eq(older_ts),
            auth_sessions::updated_at.eq(older_ts),
        ))
        .execute(conn)
        .unwrap();

        let deployment = app_state.app_mode.to_string();
        let now_ts = chrono::Utc::now().timestamp();
        let mut churn_rows = Vec::with_capacity(260);
        for _ in 0..260 {
            let sid = Uuid::new_v4();
            let mut rec = new_user_session_record(
                sid,
                alice_id,
                project.id,
                deployment.clone(),
                Uuid::new_v4(),
                30 * 24 * 60 * 60,
                Some("chat".into()),
            );
            rec.revoked_at = Some(now_ts);
            rec.revocation_reason = Some(RevocationReason::Logout);
            let binding = SessionBinding {
                session_id: sid,
                user_id: alice_id,
                project_id: project.id,
                deployment: &deployment,
                category: SessionCategory::User,
            };
            let ct = binding.seal(&app_state.enclave_key, &rec).unwrap();
            churn_rows.push(NewAuthSessionRow::from_sealed(&rec, ct).unwrap());
        }
        diesel::insert_into(auth_sessions::table)
            .values(&churn_rows)
            .execute(conn)
            .unwrap();
    }
    let (status, listed_under_churn) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/v1/sessions",
        None,
        Some(Credential::new(CredentialKind::Bearer, work_access).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let churn_items = listed_under_churn["sessions"].as_array().unwrap();
    assert_eq!(churn_items.len(), 256);
    assert_eq!(churn_items[0]["is_current"], true);
    assert_eq!(churn_items[0]["is_active"], true);
    assert!(churn_items[0]["revoked_at"].is_null());
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_cross_account_stolen_host_key_cannot_bypass_relay_revocation() {
    use crate::{
        auth_sessions::{managed_host_redeem_pop_message, SessionBinding, SessionCategory},
        db::setup_test_db,
        login_routes::RegisterCredentials,
        models::{
            org_projects::NewOrgProject, orgs::NewOrg, remote_enrollment::Record as RemoteRecord,
        },
        remote_enrollment::Binding as RemoteBinding,
        web::remote::{relay, types::*},
        AppMode, AppStateBuilder,
    };
    use ed25519_dalek::{Signer, SigningKey};
    use uuid::Uuid;

    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated local Postgres");
    let database_host = url::Url::parse(&database_url).expect("database URL must parse");
    assert!(matches!(
        database_host.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ));

    let (billing_url, _billing_server) = spawn_paid_billing_stub().await;
    let app_state = Arc::new(
        AppStateBuilder::default()
            .app_mode(AppMode::Local)
            .db(setup_test_db(database_url))
            .enclave_key([42u8; 32].to_vec())
            .aws_credential_manager(Arc::new(tokio::sync::RwLock::new(None)))
            .openai_api_base("http://127.0.0.1:9".to_string())
            .tinfoil_api_base("http://127.0.0.1:9".to_string())
            .billing_api_key(Some("synthetic-remote-billing".to_string()))
            .billing_server_url(Some(billing_url))
            .jwt_secret([24u8; 32].to_vec())
            .build()
            .await
            .unwrap(),
    );

    let marker = Uuid::new_v4();
    let org = app_state
        .db
        .create_org(NewOrg::new(format!("stolen-key-m1-{marker}")))
        .unwrap();
    let project = app_state
        .db
        .create_org_project(NewOrgProject::new(org.id, "stolen-key-m1".to_string()))
        .unwrap();

    let alice_email = format!("victim-alice-{marker}@opensecret.cloud");
    let bob_email = format!("attacker-bob-{marker}@opensecret.cloud");
    let password = "stolen-key-password-1";
    let alice = app_state
        .register_user(RegisterCredentials {
            name: Some("Victim Alice".into()),
            email: Some(alice_email.clone()),
            password: password.into(),
            client_id: project.client_id,
            turnstile_token: None,
            turnstile_client_status: None,
        })
        .await
        .unwrap();
    let bob = app_state
        .register_user(RegisterCredentials {
            name: Some("Attacker Bob".into()),
            email: Some(bob_email.clone()),
            password: password.into(),
            client_id: project.client_id,
            turnstile_token: None,
            turnstile_client_status: None,
        })
        .await
        .unwrap();
    verify_test_user_email(&app_state, alice.uuid);
    verify_test_user_email(&app_state, bob.uuid);

    let application = crate::transport_v2_application(app_state.clone());
    let alice_sess = test_session(0xF1);
    let bob_sess = test_session(0xF2);
    let guest_sess = test_session(0xF3);
    let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(8).unwrap()));
    sessions.insert(Arc::clone(&alice_sess.server)).unwrap();
    sessions.insert(Arc::clone(&bob_sess.server)).unwrap();
    sessions.insert(Arc::clone(&guest_sess.server)).unwrap();
    let gateway = request_router(application, sessions);

    let mut seq = 0u32;
    let mut next_rid = || {
        seq += 1;
        let mut bytes = [0u8; 16];
        bytes[12..16].copy_from_slice(&seq.to_be_bytes());
        RequestId::from_bytes(bytes)
    };

    let (st, alice_login) = gateway_json_request(
        &gateway,
        &alice_sess,
        next_rid(),
        "POST",
        "/login",
        Some(&serde_json::json!({
            "email": alice_email,
            "password": password,
            "client_id": project.client_id,
        })),
        None,
    )
    .await;
    assert_eq!(st, 200);
    let alice_access = alice_login["access_token"].as_str().unwrap().to_string();

    let (st, bob_login) = gateway_json_request(
        &gateway,
        &bob_sess,
        next_rid(),
        "POST",
        "/login",
        Some(&serde_json::json!({
            "email": bob_email,
            "password": password,
            "client_id": project.client_id,
        })),
        None,
    )
    .await;
    assert_eq!(st, 200);
    let bob_access = bob_login["access_token"].as_str().unwrap().to_string();

    let host_signing = unique_test_signing_key(marker, "victim-host");
    let host_pubkey = hex::encode(host_signing.verifying_key().as_bytes());
    let make_reg = |account: Uuid, key: &SigningKey| {
        let reg = RemoteRegistration {
            account,
            project: project.client_id,
            deployment: "local".into(),
            channel: "unpackaged".into(),
            endpoint: hex::encode(key.verifying_key().to_bytes()),
            name: "Victim Sandbox".into(),
            addresses: RemoteAddresses::default(),
            accepting_connections: true,
            window: None,
        };
        let sig = hex::encode(key.sign(&reg.proof_message().unwrap()).to_bytes());
        serde_json::to_value(RegisterRemoteDevice {
            registration: reg,
            signature: sig,
        })
        .unwrap()
    };

    // 1. Alice authorizes managed host K and host K registers on the relay.
    let redeem_rid_1 = next_rid();
    let (st, grant_1) = gateway_json_request(
        &gateway,
        &alice_sess,
        next_rid(),
        "POST",
        "/auth/managed-host/grant",
        Some(&serde_json::json!({
            "target_session_id": guest_sess.server.id().to_string(),
            "target_request_id": redeem_rid_1.to_string(),
            "host_public_key": host_pubkey,
            "device_name": "Victim Sandbox",
        })),
        Some(Credential::new(CredentialKind::Bearer, alice_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(st, 200);
    let grant_1_str = grant_1["grant"].as_str().unwrap().to_string();
    let grant_1_sid = Uuid::parse_str(grant_1["session_id"].as_str().unwrap()).unwrap();
    let redeem_msg_1 = managed_host_redeem_pop_message(
        &grant_1_str,
        guest_sess.server.id(),
        redeem_rid_1,
        &host_pubkey,
    );
    let redeem_sig_1 = hex::encode(host_signing.sign(&redeem_msg_1).to_bytes());
    let (st, host_auth_1) = gateway_json_request(
        &gateway,
        &guest_sess,
        redeem_rid_1,
        "POST",
        "/auth/managed-host/redeem",
        Some(&serde_json::json!({ "grant": grant_1_str, "signature": redeem_sig_1 })),
        None,
    )
    .await;
    assert_eq!(st, 200);
    let host_access_1 = host_auth_1["access_token"].as_str().unwrap().to_string();
    let (st, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(alice.uuid, &host_signing)),
        Some(Credential::new(CredentialKind::Bearer, host_access_1).unwrap()),
    )
    .await;
    assert_eq!(st, 200);
    assert!(relay::registered_owner(&app_state, &host_pubkey).is_some());

    // 2. Attacker Bob steals host_signing and tries to register K on Bob's account
    //    via POST /v1/remote/devices OR redeem a managed-host grant for K -> both 403.
    let (st, _) = gateway_json_request(
        &gateway,
        &bob_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(bob.uuid, &host_signing)),
        Some(Credential::new(CredentialKind::Bearer, bob_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(st, 403);

    let bob_redeem_rid = next_rid();
    let (st, bob_grant) = gateway_json_request(
        &gateway,
        &bob_sess,
        next_rid(),
        "POST",
        "/auth/managed-host/grant",
        Some(&serde_json::json!({
            "target_session_id": guest_sess.server.id().to_string(),
            "target_request_id": bob_redeem_rid.to_string(),
            "host_public_key": host_pubkey,
        })),
        Some(Credential::new(CredentialKind::Bearer, bob_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(st, 200);
    let bob_grant_str = bob_grant["grant"].as_str().unwrap().to_string();
    let bob_redeem_msg = managed_host_redeem_pop_message(
        &bob_grant_str,
        guest_sess.server.id(),
        bob_redeem_rid,
        &host_pubkey,
    );
    let bob_redeem_sig = hex::encode(host_signing.sign(&bob_redeem_msg).to_bytes());
    let (st, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        bob_redeem_rid,
        "POST",
        "/auth/managed-host/redeem",
        Some(&serde_json::json!({ "grant": bob_grant_str, "signature": bob_redeem_sig })),
        None,
    )
    .await;
    assert_eq!(st, 403);

    // 3. Alice revokes managed host K -> relay immediately rejects K.
    let (st, _) = gateway_json_request(
        &gateway,
        &alice_sess,
        next_rid(),
        "POST",
        &format!("/v1/managed-hosts/{grant_1_sid}/revoke"),
        None,
        Some(Credential::new(CredentialKind::Bearer, alice_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(st, 200);
    assert!(relay::registered_owner(&app_state, &host_pubkey).is_none());

    // Neither Bob nor Alice (without an active grant) can register K via POST /v1/remote/devices.
    let (st, _) = gateway_json_request(
        &gateway,
        &bob_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(bob.uuid, &host_signing)),
        Some(Credential::new(CredentialKind::Bearer, bob_access).unwrap()),
    )
    .await;
    assert_eq!(st, 403);
    let (st, _) = gateway_json_request(
        &gateway,
        &alice_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(alice.uuid, &host_signing)),
        Some(Credential::new(CredentialKind::Bearer, alice_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(st, 403);

    // 4. Defense-in-depth: even if Bob had pre-planted a valid encrypted
    //    remote_enrollment_records lease for K before revocation, relay::registered
    //    MUST still return false.
    let now = chrono::Utc::now().timestamp();
    let bob_planted_device = RemoteDevice {
        channel: "unpackaged".into(),
        endpoint: host_pubkey.clone(),
        name: "Stolen Lease".into(),
        addresses: RemoteAddresses::default(),
        accepting_connections: true,
        window: None,
        expires_at: now + 900,
    };
    let bob_binding = RemoteBinding {
        account: bob.uuid,
        project: bob.project_id,
        deployment: "local",
        kind: "device",
        id: &host_pubkey,
    };
    let bob_ct = bob_binding
        .seal(&app_state.enclave_key, &bob_planted_device)
        .unwrap();
    app_state
        .db
        .put_remote_enrollment(
            RemoteRecord {
                user_id: bob.uuid,
                project_id: bob.project_id,
                kind: "device".into(),
                record_id: host_pubkey.clone(),
                nonce: Uuid::new_v4(),
                expires_at: now + 900,
                ciphertext: bob_ct,
            },
            now,
        )
        .unwrap();
    assert!(
        relay::registered_owner(&app_state, &host_pubkey).is_none(),
        "stolen host key lease on attacker account must NEVER pass relay admission after victim revocation"
    );

    // 5. Alice legitimately reauthorizes K and re-registers -> relay admits Alice's host again.
    let redeem_rid_2 = next_rid();
    let (st, grant_2) = gateway_json_request(
        &gateway,
        &alice_sess,
        next_rid(),
        "POST",
        "/auth/managed-host/grant",
        Some(&serde_json::json!({
            "target_session_id": guest_sess.server.id().to_string(),
            "target_request_id": redeem_rid_2.to_string(),
            "host_public_key": host_pubkey,
            "device_name": "Victim Sandbox Reauth",
        })),
        Some(Credential::new(CredentialKind::Bearer, alice_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(st, 200);
    let grant_2_str = grant_2["grant"].as_str().unwrap().to_string();
    let grant_2_sid = Uuid::parse_str(grant_2["session_id"].as_str().unwrap()).unwrap();
    let redeem_msg_2 = managed_host_redeem_pop_message(
        &grant_2_str,
        guest_sess.server.id(),
        redeem_rid_2,
        &host_pubkey,
    );
    let redeem_sig_2 = hex::encode(host_signing.sign(&redeem_msg_2).to_bytes());
    let (st, host_auth_2) = gateway_json_request(
        &gateway,
        &guest_sess,
        redeem_rid_2,
        "POST",
        "/auth/managed-host/redeem",
        Some(&serde_json::json!({ "grant": grant_2_str, "signature": redeem_sig_2 })),
        None,
    )
    .await;
    assert_eq!(st, 200);
    let host_access_2 = host_auth_2["access_token"].as_str().unwrap().to_string();
    let (st, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(alice.uuid, &host_signing)),
        Some(Credential::new(CredentialKind::Bearer, host_access_2.clone()).unwrap()),
    )
    .await;
    assert_eq!(st, 200);
    assert!(relay::registered_owner(&app_state, &host_pubkey).is_some());

    // 6. Password-reset E2E revocation (destructive password reset wipes
    //    auth_sessions + remote_enrollment_records + bumps legacy cutoff).
    let reset_secret = format!("reset-secret-{marker}");
    let hashed_secret = crate::generate_reset_hash(reset_secret.clone());
    let reset_code = app_state
        .create_password_reset_request(alice_email.clone(), hashed_secret, project.id)
        .await
        .unwrap();
    app_state
        .confirm_password_reset(
            alice_email,
            reset_code,
            reset_secret,
            "stolen-key-password-2".to_string(),
            project.id,
        )
        .await
        .unwrap();
    assert!(app_state.db.get_auth_session(grant_2_sid).unwrap().is_none());
    let (st, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, host_access_2).unwrap()),
    )
    .await;
    assert_eq!(st, 401);
    let (st, _) = gateway_json_request(
        &gateway,
        &alice_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, alice_access).unwrap()),
    )
    .await;
    assert_eq!(st, 401);
    // Keep SessionBinding & SessionCategory used when verifying post-reset state.
    let _ = (SessionBinding {
        session_id: grant_2_sid,
        user_id: alice.uuid,
        project_id: project.id,
        deployment: "local",
        category: SessionCategory::ManagedWorkHost,
    })
    .open(&app_state.enclave_key, &[]);
}

/// Verifies ordinary durable `user` refresh-token reuse detection with bounded
/// 60-second idempotent multi-tab grace:
/// 1. Normal refresh rotates `jti_0 -> jti_1` and records `previous_refresh_jti = jti_0`.
/// 2. Concurrent multi-tab retry of `jti_0` within 60s succeeds and converges onto
///    `jti_1` without extending `previous_refresh_grace_until`.
/// 3. Rotating `jti_1 -> jti_2` invalidates `jti_0` immediately; replaying `jti_0`
///    revokes the entire user session (`RefreshReuseDetected`) and rejects both the
///    unexpired access token and `jti_2`.
/// 4. Post-grace replay of `previous_refresh_jti` after 60s also revokes the session.
#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_user_refresh_reuse_detection_and_multi_tab_grace() {
    use crate::{
        auth_sessions::{RevocationReason, SessionBinding, SessionCategory, USER_REFRESH_GRACE_SECS},
        db::setup_test_db,
        jwt::{validate_token, TRANSPORT_V2_USER_REFRESH},
        login_routes::RegisterCredentials,
        models::{
            auth_sessions::{AuthSessionRow, UserRefreshOutcome},
            org_projects::NewOrgProject,
            orgs::NewOrg,
        },
        AppMode, AppStateBuilder,
    };
    use uuid::Uuid;

    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated local Postgres");
    let database_host = url::Url::parse(&database_url).expect("database URL must parse");
    assert!(matches!(
        database_host.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ));

    let (billing_url, _billing_server) = spawn_paid_billing_stub().await;
    let app_state = Arc::new(
        AppStateBuilder::default()
            .app_mode(AppMode::Local)
            .db(setup_test_db(database_url))
            .enclave_key([42u8; 32].to_vec())
            .aws_credential_manager(Arc::new(tokio::sync::RwLock::new(None)))
            .openai_api_base("http://127.0.0.1:9".to_string())
            .tinfoil_api_base("http://127.0.0.1:9".to_string())
            .billing_api_key(Some("synthetic-remote-billing".to_string()))
            .billing_server_url(Some(billing_url))
            .jwt_secret([24u8; 32].to_vec())
            .build()
            .await
            .unwrap(),
    );

    let marker = Uuid::new_v4();
    let org = app_state
        .db
        .create_org(NewOrg::new(format!("user-reuse-m1-{marker}")))
        .unwrap();
    let project = app_state
        .db
        .create_org_project(NewOrgProject::new(org.id, "user-reuse-m1".to_string()))
        .unwrap();

    let email = format!("user-reuse-{marker}@opensecret.cloud");
    let password = format!("user-reuse-pass-{marker}");
    let _alice = app_state
        .register_user(RegisterCredentials {
            name: Some("User Reuse Alice".into()),
            email: Some(email.clone()),
            password: password.clone(),
            client_id: project.client_id,
            turnstile_token: None,
            turnstile_client_status: None,
        })
        .await
        .unwrap();

    let application = crate::transport_v2_application(app_state.clone());
    let sess = test_session(0xE1);
    let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(4).unwrap()));
    sessions.insert(Arc::clone(&sess.server)).unwrap();
    let gateway = request_router(application, sessions);

    let mut seq = 1u128;
    let mut next_rid = || {
        seq += 1;
        RequestId::from_bytes(seq.to_be_bytes())
    };

    // 1. Login to get initial durable user tokens (jti_0).
    let (status, login_body) = gateway_json_request(
        &gateway,
        &sess,
        next_rid(),
        "POST",
        "/login",
        Some(&serde_json::json!({
            "email": email,
            "password": password,
            "client_id": project.client_id,
        })),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let refresh_0 = login_body["refresh_token"].as_str().unwrap().to_string();
    let claims_0 = validate_token(&refresh_0, &app_state, TRANSPORT_V2_USER_REFRESH).unwrap();
    let sid_1 = Uuid::parse_str(claims_0.session_id.as_deref().unwrap()).unwrap();
    let jti_0 = Uuid::parse_str(claims_0.token_id.as_deref().unwrap()).unwrap();

    // 2. Tab A rotates jti_0 -> jti_1.
    let (status, r1_body) = gateway_json_request(
        &gateway,
        &sess,
        next_rid(),
        "POST",
        "/refresh",
        None,
        Some(Credential::new(CredentialKind::Resumption, refresh_0.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let refresh_1 = r1_body["refresh_token"].as_str().unwrap().to_string();
    let claims_1 = validate_token(&refresh_1, &app_state, TRANSPORT_V2_USER_REFRESH).unwrap();
    let jti_1 = Uuid::parse_str(claims_1.token_id.as_deref().unwrap()).unwrap();
    assert_ne!(jti_1, jti_0);

    // 3. Tab B races with jti_0 within 60s grace -> succeeds and converges onto jti_1!
    let (status, r1_tab_b) = gateway_json_request(
        &gateway,
        &sess,
        next_rid(),
        "POST",
        "/refresh",
        None,
        Some(Credential::new(CredentialKind::Resumption, refresh_0.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let refresh_1_b = r1_tab_b["refresh_token"].as_str().unwrap().to_string();
    let claims_1_b = validate_token(&refresh_1_b, &app_state, TRANSPORT_V2_USER_REFRESH).unwrap();
    assert_eq!(
        Uuid::parse_str(claims_1_b.token_id.as_deref().unwrap()).unwrap(),
        jti_1,
        "multi-tab grace retry must converge onto the already-rotated jti_1"
    );

    // 4. Normal rotation jti_1 -> jti_2 advances previous_refresh_jti to jti_1.
    let (status, r2_body) = gateway_json_request(
        &gateway,
        &sess,
        next_rid(),
        "POST",
        "/refresh",
        None,
        Some(Credential::new(CredentialKind::Resumption, refresh_1_b).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    let access_2 = r2_body["access_token"].as_str().unwrap().to_string();
    let refresh_2 = r2_body["refresh_token"].as_str().unwrap().to_string();

    // 5. Replaying stale jti_0 (two steps behind) returns 401 and revokes the session!
    let (status, _) = gateway_json_request(
        &gateway,
        &sess,
        next_rid(),
        "POST",
        "/refresh",
        None,
        Some(Credential::new(CredentialKind::Resumption, refresh_0).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    // Both unexpired access_2 and current refresh_2 are now rejected.
    let (status, _) = gateway_json_request(
        &gateway,
        &sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, access_2).unwrap()),
    )
    .await;
    assert_eq!(status, 401);
    let (status, _) = gateway_json_request(
        &gateway,
        &sess,
        next_rid(),
        "POST",
        "/refresh",
        None,
        Some(Credential::new(CredentialKind::Resumption, refresh_2).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    let revoked_row = app_state.db.get_auth_session(sid_1).unwrap().unwrap();
    let revoked_rec = (SessionBinding {
        session_id: sid_1,
        user_id: _alice.uuid,
        project_id: project.id,
        deployment: &app_state.app_mode.to_string(),
        category: SessionCategory::User,
    })
    .open(&app_state.enclave_key, &revoked_row.ciphertext)
    .unwrap();
    assert_eq!(
        revoked_rec.revocation_reason,
        Some(RevocationReason::RefreshReuseDetected)
    );

    // 6. Post-grace expiry test: a second session rotated at t0 rejects previous_jti at t0 + 61s.
    let (status, login_2) = gateway_json_request(
        &gateway,
        &sess,
        next_rid(),
        "POST",
        "/login",
        Some(&serde_json::json!({
            "email": email,
            "password": password,
            "client_id": project.client_id,
        })),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let s2_refresh_0 = login_2["refresh_token"].as_str().unwrap().to_string();
    let s2_claims_0 = validate_token(&s2_refresh_0, &app_state, TRANSPORT_V2_USER_REFRESH).unwrap();
    let sid_2 = Uuid::parse_str(s2_claims_0.session_id.as_deref().unwrap()).unwrap();
    let s2_jti_0 = Uuid::parse_str(s2_claims_0.token_id.as_deref().unwrap()).unwrap();
    let s2_jti_1 = Uuid::new_v4();
    let deployment = app_state.app_mode.to_string();
    let now = chrono::Utc::now().timestamp();
    let conn = &mut app_state.db.get_pool().get().unwrap();

    let rotated = AuthSessionRow::refresh_user_session_atomic(
        conn,
        sid_2,
        _alice.uuid,
        project.id,
        &deployment,
        &app_state.enclave_key,
        s2_jti_0,
        s2_jti_1,
        30 * 24 * 60 * 60,
        now,
    )
    .unwrap();
    assert!(matches!(rotated, UserRefreshOutcome::Refreshed(_)));

    // Replaying s2_jti_0 at now + USER_REFRESH_GRACE_SECS + 1 triggers revocation.
    let post_grace = AuthSessionRow::refresh_user_session_atomic(
        conn,
        sid_2,
        _alice.uuid,
        project.id,
        &deployment,
        &app_state.enclave_key,
        s2_jti_0,
        Uuid::new_v4(),
        30 * 24 * 60 * 60,
        now + USER_REFRESH_GRACE_SECS + 1,
    )
    .unwrap();
    assert_eq!(post_grace, UserRefreshOutcome::ReuseDetectedRevoked);
}

/// Verifies that `UserSessionIssuanceGuard` serializes legacy refresh upgrades
/// and native-handoff redemptions (both durable `usid` and legacy no-`usid`)
/// inside the locked `users FOR UPDATE` transaction so revocation always fails
/// closed.
#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_user_session_issuance_guards_fail_closed_after_revocation() {
    use crate::{
        auth_sessions::{new_user_session_record, RevocationReason, SessionBinding, SessionCategory},
        db::{setup_test_db, DBError},
        jwt::{
            issue_durable_user_tokens, issue_native_handoff_grant, NewToken, TokenType,
            TRANSPORT_V2_USER_REFRESH,
        },
        login_routes::RegisterCredentials,
        models::{
            auth_sessions::{NewAuthSessionRow, UserSessionIssuanceGuard},
            org_projects::NewOrgProject,
            orgs::NewOrg,
        },
        AppMode, AppStateBuilder,
    };
    use uuid::Uuid;

    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated local Postgres");
    let database_host = url::Url::parse(&database_url).expect("database URL must parse");
    assert!(matches!(
        database_host.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ));

    let (billing_url, _billing_server) = spawn_paid_billing_stub().await;
    let app_state = Arc::new(
        AppStateBuilder::default()
            .app_mode(AppMode::Local)
            .db(setup_test_db(database_url))
            .enclave_key([42u8; 32].to_vec())
            .aws_credential_manager(Arc::new(tokio::sync::RwLock::new(None)))
            .openai_api_base("http://127.0.0.1:9".to_string())
            .tinfoil_api_base("http://127.0.0.1:9".to_string())
            .billing_api_key(Some("synthetic-remote-billing".to_string()))
            .billing_server_url(Some(billing_url))
            .jwt_secret([24u8; 32].to_vec())
            .build()
            .await
            .unwrap(),
    );

    let marker = Uuid::new_v4();
    let org = app_state
        .db
        .create_org(NewOrg::new(format!("issuance-guard-m1-{marker}")))
        .unwrap();
    let project = app_state
        .db
        .create_org_project(NewOrgProject::new(org.id, "issuance-guard-m1".to_string()))
        .unwrap();

    let email = format!("guard-alice-{marker}@opensecret.cloud");
    let password = format!("guard-password-{marker}");
    let alice = app_state
        .register_user(RegisterCredentials {
            name: Some("Guard Alice".into()),
            email: Some(email.clone()),
            password: password.clone(),
            client_id: project.client_id,
            turnstile_token: None,
            turnstile_client_status: None,
        })
        .await
        .unwrap();
    let auth = app_state
        .authenticate_user(Some(email), None, password, project.id)
        .await
        .unwrap()
        .unwrap();

    let deployment = app_state.app_mode.to_string();
    let make_candidate_row = |now: i64| {
        let sid = Uuid::new_v4();
        let rec = new_user_session_record(
            sid,
            alice.uuid,
            project.id,
            deployment.clone(),
            Uuid::new_v4(),
            30 * 24 * 60 * 60,
            Some("chat".into()),
        );
        let binding = SessionBinding {
            session_id: sid,
            user_id: alice.uuid,
            project_id: project.id,
            deployment: &deployment,
            category: SessionCategory::User,
        };
        let ct = binding.seal(&app_state.enclave_key, &rec).unwrap();
        let row = NewAuthSessionRow::from_sealed(&rec, ct).unwrap();
        (sid, row, now)
    };

    let now = chrono::Utc::now().timestamp();

    // 1. LegacyRefresh guard succeeds before cutoff, then fails closed inside the
    //    `users FOR UPDATE` transaction once `legacy_tokens_revoked_before` advances.
    let legacy_refresh = NewToken::new_with_auth_context_and_session(
        &auth.user,
        TokenType::TransportV2Refresh,
        &app_state,
        &auth.auth_context,
        None,
        None,
    )
    .unwrap();
    let (_, legacy_iat) = crate::jwt::validate_token_with_iat(
        &legacy_refresh.token,
        &app_state,
        TRANSPORT_V2_USER_REFRESH,
    )
    .unwrap();
    let legacy_iat_ts = legacy_iat.expect("legacy refresh token must have iat");

    let (ok_legacy_sid, ok_legacy_row, ts) = make_candidate_row(now);
    app_state
        .db
        .insert_user_auth_session(
            &deployment,
            &app_state.enclave_key,
            &ok_legacy_row,
            UserSessionIssuanceGuard::LegacyRefresh {
                issued_at: Some(legacy_iat_ts),
            },
            ts,
        )
        .unwrap();
    assert!(app_state.db.get_auth_session(ok_legacy_sid).unwrap().is_some());

    // Advance legacy cutoff past legacy_iat_ts.
    let cutoff = now + 60;
    app_state
        .db
        .bump_legacy_tokens_revoked_before(alice.uuid, cutoff)
        .unwrap();

    let (blocked_legacy_sid, blocked_legacy_row, ts) = make_candidate_row(now);
    let err = app_state
        .db
        .insert_user_auth_session(
            &deployment,
            &app_state.enclave_key,
            &blocked_legacy_row,
            UserSessionIssuanceGuard::LegacyRefresh {
                issued_at: Some(legacy_iat_ts),
            },
            ts,
        )
        .err()
        .expect("LegacyRefresh before cutoff must fail closed inside transaction");
    assert!(matches!(err, DBError::InvalidSessionState));
    assert!(app_state.db.get_auth_session(blocked_legacy_sid).unwrap().is_none());

    // Missing iat also fails closed once cutoff is set.
    let (missing_iat_sid, missing_iat_row, ts) = make_candidate_row(now);
    let err = app_state
        .db
        .insert_user_auth_session(
            &deployment,
            &app_state.enclave_key,
            &missing_iat_row,
            UserSessionIssuanceGuard::LegacyRefresh { issued_at: None },
            ts,
        )
        .err()
        .expect("LegacyRefresh with missing iat must fail closed once cutoff is set");
    assert!(matches!(err, DBError::InvalidSessionState));
    assert!(app_state.db.get_auth_session(missing_iat_sid).unwrap().is_none());

    // 2. NativeHandoff with durable `issuing_user_sid`: succeeds while active,
    //    then fails closed inside the transaction once `issuing_user_sid` is revoked.
    let (issuing_sid, _, _) = issue_durable_user_tokens(
        &auth.user,
        &auth.auth_context,
        &app_state,
        Some("chat".into()),
        UserSessionIssuanceGuard::None,
    )
    .unwrap();
    let (ok_handoff_sid, ok_handoff_row, ts) = make_candidate_row(now);
    app_state
        .db
        .insert_user_auth_session(
            &deployment,
            &app_state.enclave_key,
            &ok_handoff_row,
            UserSessionIssuanceGuard::NativeHandoff {
                issuing_user_sid: Some(issuing_sid),
                allow_legacy_without_sid: false,
                issued_at: Some(now),
            },
            ts,
        )
        .unwrap();
    assert!(app_state.db.get_auth_session(ok_handoff_sid).unwrap().is_some());

    app_state
        .db
        .revoke_auth_session(
            issuing_sid,
            alice.uuid,
            project.id,
            &deployment,
            &app_state.enclave_key,
            SessionCategory::User,
            RevocationReason::Logout,
            now,
        )
        .unwrap();

    let (revoked_handoff_sid, revoked_handoff_row, ts) = make_candidate_row(now);
    let err = app_state
        .db
        .insert_user_auth_session(
            &deployment,
            &app_state.enclave_key,
            &revoked_handoff_row,
            UserSessionIssuanceGuard::NativeHandoff {
                issuing_user_sid: Some(issuing_sid),
                allow_legacy_without_sid: true,
                issued_at: Some(cutoff + 10),
            },
            ts,
        )
        .err()
        .expect("NativeHandoff from revoked durable session must fail closed inside transaction");
    assert!(matches!(err, DBError::InvalidSessionState));
    assert!(app_state.db.get_auth_session(revoked_handoff_sid).unwrap().is_none());

    // 3. NativeHandoff without `usid` (legacy handoff):
    //    - Rejected when `allow_legacy_without_sid` is false.
    //    - Rejected when `issued_at < legacy_tokens_revoked_before` or `issued_at` is None.
    //    - Rejected end-to-end on POST /auth/native-handoff/redeem with 401.
    //    - Allowed when `allow_legacy_without_sid` is true and `issued_at >= cutoff`.
    let (disallowed_sid, disallowed_row, ts) = make_candidate_row(now);
    let err = app_state
        .db
        .insert_user_auth_session(
            &deployment,
            &app_state.enclave_key,
            &disallowed_row,
            UserSessionIssuanceGuard::NativeHandoff {
                issuing_user_sid: None,
                allow_legacy_without_sid: false,
                issued_at: Some(cutoff + 10),
            },
            ts,
        )
        .err()
        .expect("legacy NativeHandoff must fail closed when allow_legacy_without_sid is false");
    assert!(matches!(err, DBError::InvalidSessionState));
    assert!(app_state.db.get_auth_session(disallowed_sid).unwrap().is_none());

    let (stale_legacy_handoff_sid, stale_legacy_handoff_row, ts) = make_candidate_row(now);
    let err = app_state
        .db
        .insert_user_auth_session(
            &deployment,
            &app_state.enclave_key,
            &stale_legacy_handoff_row,
            UserSessionIssuanceGuard::NativeHandoff {
                issuing_user_sid: None,
                allow_legacy_without_sid: true,
                issued_at: Some(cutoff - 1),
            },
            ts,
        )
        .err()
        .expect("legacy NativeHandoff before cutoff must fail closed inside transaction");
    assert!(matches!(err, DBError::InvalidSessionState));
    assert!(app_state
        .db
        .get_auth_session(stale_legacy_handoff_sid)
        .unwrap()
        .is_none());

    let (none_iat_handoff_sid, none_iat_handoff_row, ts) = make_candidate_row(now);
    let err = app_state
        .db
        .insert_user_auth_session(
            &deployment,
            &app_state.enclave_key,
            &none_iat_handoff_row,
            UserSessionIssuanceGuard::NativeHandoff {
                issuing_user_sid: None,
                allow_legacy_without_sid: true,
                issued_at: None,
            },
            ts,
        )
        .err()
        .expect("legacy NativeHandoff with missing iat must fail closed once cutoff is set");
    assert!(matches!(err, DBError::InvalidSessionState));
    assert!(app_state.db.get_auth_session(none_iat_handoff_sid).unwrap().is_none());

    let (fresh_legacy_handoff_sid, fresh_legacy_handoff_row, ts) = make_candidate_row(now);
    app_state
        .db
        .insert_user_auth_session(
            &deployment,
            &app_state.enclave_key,
            &fresh_legacy_handoff_row,
            UserSessionIssuanceGuard::NativeHandoff {
                issuing_user_sid: None,
                allow_legacy_without_sid: true,
                issued_at: Some(cutoff),
            },
            ts,
        )
        .unwrap();
    assert!(app_state
        .db
        .get_auth_session(fresh_legacy_handoff_sid)
        .unwrap()
        .is_some());

    // Gateway E2E check: legacy refresh upgrade AND legacy no-usid native handoff
    // both return 401 once `users.legacy_tokens_revoked_before` is ahead of `iat`.
    let application = crate::transport_v2_application(app_state.clone());
    let sess = test_session(0xD1);
    let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(4).unwrap()));
    sessions.insert(Arc::clone(&sess.server)).unwrap();
    let gateway = request_router(application, sessions);

    let mut seq = 1u128;
    let mut next_rid = || {
        seq += 1;
        RequestId::from_bytes(seq.to_be_bytes())
    };

    let (status, _) = gateway_json_request(
        &gateway,
        &sess,
        next_rid(),
        "POST",
        "/refresh",
        None,
        Some(Credential::new(CredentialKind::Resumption, legacy_refresh.token).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    let legacy_handoff_rid = next_rid();
    let legacy_handoff_grant = issue_native_handoff_grant(
        &auth.user,
        &auth.auth_context,
        None,
        sess.server.id(),
        legacy_handoff_rid,
        &app_state,
    )
    .unwrap();
    let (status, _) = gateway_json_request(
        &gateway,
        &sess,
        legacy_handoff_rid,
        "POST",
        "/auth/native-handoff/redeem",
        Some(&serde_json::json!({ "grant": legacy_handoff_grant.grant })),
        None,
    )
    .await;
    assert_eq!(status, 401);

    // 4. Ordinary UserSessionIssuanceGuard::None still succeeds after cutoff.
    let (fresh_login_sid, _, _) = issue_durable_user_tokens(
        &auth.user,
        &auth.auth_context,
        &app_state,
        Some("chat".into()),
        UserSessionIssuanceGuard::None,
    )
    .unwrap();
    assert!(app_state.db.get_auth_session(fresh_login_sid).unwrap().is_some());
}

/// Verifies that global host-key grant inspection and relay admission never miss
/// an active grant or lose ownership history even after >130 superseded/revoked
/// grants exist for the same `host_public_key`.
#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_host_key_lookup_survives_over_130_superseded_grants() {
    use crate::{
        auth_sessions::{
            managed_host_redeem_pop_message, new_managed_host_session_record, HostProofAlgorithm,
            RevocationReason, SessionBinding, SessionCategory,
        },
        db::setup_test_db,
        login_routes::RegisterCredentials,
        models::{
            auth_sessions::NewAuthSessionRow,
            org_projects::NewOrgProject,
            orgs::NewOrg,
            remote_enrollment::Record as RemoteRecord,
            schema::auth_sessions,
        },
        remote_enrollment::Binding as RemoteBinding,
        web::remote::{relay, types::*},
        AppMode, AppStateBuilder,
    };
    use diesel::RunQueryDsl;
    use ed25519_dalek::{Signer, SigningKey};
    use uuid::Uuid;

    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated local Postgres");
    let database_host = url::Url::parse(&database_url).expect("database URL must parse");
    assert!(matches!(
        database_host.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ));

    let (billing_url, _billing_server) = spawn_paid_billing_stub().await;
    let app_state = Arc::new(
        AppStateBuilder::default()
            .app_mode(AppMode::Local)
            .db(setup_test_db(database_url))
            .enclave_key([42u8; 32].to_vec())
            .aws_credential_manager(Arc::new(tokio::sync::RwLock::new(None)))
            .openai_api_base("http://127.0.0.1:9".to_string())
            .tinfoil_api_base("http://127.0.0.1:9".to_string())
            .billing_api_key(Some("synthetic-remote-billing".to_string()))
            .billing_server_url(Some(billing_url))
            .jwt_secret([24u8; 32].to_vec())
            .build()
            .await
            .unwrap(),
    );

    let marker = Uuid::new_v4();
    let org = app_state
        .db
        .create_org(NewOrg::new(format!("host-history-m1-{marker}")))
        .unwrap();
    let project = app_state
        .db
        .create_org_project(NewOrgProject::new(org.id, "host-history-m1".to_string()))
        .unwrap();

    let alice_email = format!("history-alice-{marker}@opensecret.cloud");
    let bob_email = format!("history-bob-{marker}@opensecret.cloud");
    let password = format!("history-password-{marker}");
    let alice = app_state
        .register_user(RegisterCredentials {
            name: Some("History Alice".into()),
            email: Some(alice_email.clone()),
            password: password.clone(),
            client_id: project.client_id,
            turnstile_token: None,
            turnstile_client_status: None,
        })
        .await
        .unwrap();
    let bob = app_state
        .register_user(RegisterCredentials {
            name: Some("History Bob".into()),
            email: Some(bob_email.clone()),
            password: password.clone(),
            client_id: project.client_id,
            turnstile_token: None,
            turnstile_client_status: None,
        })
        .await
        .unwrap();
    verify_test_user_email(&app_state, alice.uuid);
    verify_test_user_email(&app_state, bob.uuid);

    let application = crate::transport_v2_application(app_state.clone());
    let alice_sess = test_session(0xC1);
    let bob_sess = test_session(0xC2);
    let guest_sess = test_session(0xC3);
    let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(8).unwrap()));
    sessions.insert(Arc::clone(&alice_sess.server)).unwrap();
    sessions.insert(Arc::clone(&bob_sess.server)).unwrap();
    sessions.insert(Arc::clone(&guest_sess.server)).unwrap();
    let gateway = request_router(application, sessions);

    let mut seq = 1u128;
    let mut next_rid = || {
        seq += 1;
        RequestId::from_bytes(seq.to_be_bytes())
    };

    let (st, alice_login) = gateway_json_request(
        &gateway,
        &alice_sess,
        next_rid(),
        "POST",
        "/login",
        Some(&serde_json::json!({
            "email": alice_email,
            "password": password,
            "client_id": project.client_id,
        })),
        None,
    )
    .await;
    assert_eq!(st, 200);
    let alice_access = alice_login["access_token"].as_str().unwrap().to_string();

    let (st, bob_login) = gateway_json_request(
        &gateway,
        &bob_sess,
        next_rid(),
        "POST",
        "/login",
        Some(&serde_json::json!({
            "email": bob_email,
            "password": password,
            "client_id": project.client_id,
        })),
        None,
    )
    .await;
    assert_eq!(st, 200);
    let bob_access = bob_login["access_token"].as_str().unwrap().to_string();

    let host_signing = unique_test_signing_key(marker, "long-history-host");
    let host_pubkey = hex::encode(host_signing.verifying_key().as_bytes());
    let deployment = app_state.app_mode.to_string();
    let now = chrono::Utc::now().timestamp();

    // Seed 135 superseded/revoked managed-host grants for (alice, host_pubkey)
    // so an unordered `.limit(128)` query would miss a newly added active grant.
    {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        let mut historical_rows = Vec::with_capacity(135);
        for i in 0..135i64 {
            let sid = Uuid::new_v4();
            let mut rec = new_managed_host_session_record(
                sid,
                alice.uuid,
                project.id,
                deployment.clone(),
                HostProofAlgorithm::Ed25519,
                host_pubkey.clone(),
                Uuid::new_v4(),
                Some(format!("Historical Sandbox {i}")),
                now - 3600 + i,
            );
            rec.revoked_at = Some(now - 1800 + i);
            rec.revocation_reason = Some(RevocationReason::UserRevokedHost);
            rec.revision = 1;
            let binding = SessionBinding {
                session_id: sid,
                user_id: alice.uuid,
                project_id: project.id,
                deployment: &deployment,
                category: SessionCategory::ManagedWorkHost,
            };
            let ct = binding.seal(&app_state.enclave_key, &rec).unwrap();
            historical_rows.push(NewAuthSessionRow::from_sealed(&rec, ct).unwrap());
        }
        diesel::insert_into(auth_sessions::table)
            .values(&historical_rows)
            .execute(conn)
            .unwrap();
    }

    // Mint and redeem 1 fresh active managed-host grant for (alice, host_pubkey).
    let redeem_rid = next_rid();
    let (st, grant_resp) = gateway_json_request(
        &gateway,
        &alice_sess,
        next_rid(),
        "POST",
        "/auth/managed-host/grant",
        Some(&serde_json::json!({
            "target_session_id": guest_sess.server.id().to_string(),
            "target_request_id": redeem_rid.to_string(),
            "host_public_key": host_pubkey,
            "device_name": "Active Sandbox 136",
        })),
        Some(Credential::new(CredentialKind::Bearer, alice_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(st, 200);
    let grant_str = grant_resp["grant"].as_str().unwrap().to_string();
    let active_sid = Uuid::parse_str(grant_resp["session_id"].as_str().unwrap()).unwrap();
    let pop_msg = managed_host_redeem_pop_message(
        &grant_str,
        guest_sess.server.id(),
        redeem_rid,
        &host_pubkey,
    );
    let pop_sig = hex::encode(host_signing.sign(&pop_msg).to_bytes());
    let (st, host_auth) = gateway_json_request(
        &gateway,
        &guest_sess,
        redeem_rid,
        "POST",
        "/auth/managed-host/redeem",
        Some(&serde_json::json!({ "grant": grant_str, "signature": pop_sig })),
        None,
    )
    .await;
    assert_eq!(st, 200);
    let host_access = host_auth["access_token"].as_str().unwrap().to_string();

    let make_reg = |account: Uuid, key: &SigningKey| {
        let reg = RemoteRegistration {
            account,
            project: project.client_id,
            deployment: "local".into(),
            channel: "unpackaged".into(),
            endpoint: hex::encode(key.verifying_key().to_bytes()),
            name: "Active Sandbox 136".into(),
            addresses: RemoteAddresses::default(),
            accepting_connections: true,
            window: None,
        };
        let sig = hex::encode(key.sign(&reg.proof_message().unwrap()).to_bytes());
        serde_json::to_value(RegisterRemoteDevice {
            registration: reg,
            signature: sig,
        })
        .unwrap()
    };

    // Active owner succeeds on POST /v1/remote/devices and relay::registered_owner.
    let (st, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(alice.uuid, &host_signing)),
        Some(Credential::new(CredentialKind::Bearer, host_access).unwrap()),
    )
    .await;
    assert_eq!(st, 200);
    let (owner, _) = relay::registered_owner(&app_state, &host_pubkey)
        .expect("active grant behind >130 revoked grants must still admit relay owner");
    assert_eq!(owner.uuid, alice.uuid);

    // Different account (Bob) is still rejected on both POST /v1/remote/devices
    // and /auth/managed-host/redeem.
    let (st, _) = gateway_json_request(
        &gateway,
        &bob_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(bob.uuid, &host_signing)),
        Some(Credential::new(CredentialKind::Bearer, bob_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(st, 403);

    let bob_redeem_rid = next_rid();
    let (st, bob_grant) = gateway_json_request(
        &gateway,
        &bob_sess,
        next_rid(),
        "POST",
        "/auth/managed-host/grant",
        Some(&serde_json::json!({
            "target_session_id": guest_sess.server.id().to_string(),
            "target_request_id": bob_redeem_rid.to_string(),
            "host_public_key": host_pubkey,
        })),
        Some(Credential::new(CredentialKind::Bearer, bob_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(st, 200);
    let bob_grant_str = bob_grant["grant"].as_str().unwrap().to_string();
    let bob_pop_msg = managed_host_redeem_pop_message(
        &bob_grant_str,
        guest_sess.server.id(),
        bob_redeem_rid,
        &host_pubkey,
    );
    let bob_pop_sig = hex::encode(host_signing.sign(&bob_pop_msg).to_bytes());
    let (st, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        bob_redeem_rid,
        "POST",
        "/auth/managed-host/redeem",
        Some(&serde_json::json!({ "grant": bob_grant_str, "signature": bob_pop_sig })),
        None,
    )
    .await;
    assert_eq!(st, 403);

    // Revoking Alice's 1 active grant leaves 136 revoked grants and 0 active grants:
    // both relay admission and POST /v1/remote/devices (even with a planted lease)
    // must reject.
    let (st, _) = gateway_json_request(
        &gateway,
        &alice_sess,
        next_rid(),
        "POST",
        &format!("/v1/managed-hosts/{active_sid}/revoke"),
        None,
        Some(Credential::new(CredentialKind::Bearer, alice_access).unwrap()),
    )
    .await;
    assert_eq!(st, 200);
    assert!(relay::registered_owner(&app_state, &host_pubkey).is_none());

    let (st, _) = gateway_json_request(
        &gateway,
        &bob_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(bob.uuid, &host_signing)),
        Some(Credential::new(CredentialKind::Bearer, bob_access).unwrap()),
    )
    .await;
    assert_eq!(st, 403);

    let bob_planted = RemoteDevice {
        channel: "unpackaged".into(),
        endpoint: host_pubkey.clone(),
        name: "Planted After 136 Revoked".into(),
        addresses: RemoteAddresses::default(),
        accepting_connections: true,
        window: None,
        expires_at: now + 900,
    };
    let bob_binding = RemoteBinding {
        account: bob.uuid,
        project: bob.project_id,
        deployment: "local",
        kind: "device",
        id: &host_pubkey,
    };
    let bob_ct = bob_binding.seal(&app_state.enclave_key, &bob_planted).unwrap();
    app_state
        .db
        .put_remote_enrollment(
            RemoteRecord {
                user_id: bob.uuid,
                project_id: bob.project_id,
                kind: "device".into(),
                record_id: host_pubkey.clone(),
                nonce: Uuid::new_v4(),
                expires_at: now + 900,
                ciphertext: bob_ct,
            },
            now,
        )
        .unwrap();
    assert!(
        relay::registered_owner(&app_state, &host_pubkey).is_none(),
        "revoked host key with 136 historical rows must remain blocked on relay"
    );
}
