// Included in gateway::tests to drive the full production Transport V2
// application router against disposable migrated Postgres.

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
    (start.status(), json)
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_managed_host_auth_and_durable_revocation_end_to_end() {
    use crate::{
        auth_sessions::{
            managed_host_redeem_pop_message, managed_host_refresh_pop_message,
            new_managed_host_session_record, SessionBinding, SessionCategory,
            MAX_ACTIVE_SESSIONS_PER_CATEGORY,
        },
        db::setup_test_db,
        jwt::{issue_durable_user_tokens, NewToken, TokenType},
        login_routes::RegisterCredentials,
        models::{
            auth_sessions::NewAuthSessionRow, org_projects::NewOrgProject, orgs::NewOrg,
            schema::auth_sessions,
        },
        web::remote::{relay, types::*},
        AppMode, AppStateBuilder,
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

    let app_state = Arc::new(
        AppStateBuilder::default()
            .app_mode(AppMode::Local)
            .db(setup_test_db(database_url))
            .enclave_key([42u8; 32].to_vec())
            .aws_credential_manager(Arc::new(tokio::sync::RwLock::new(None)))
            .openai_api_base("http://127.0.0.1:9".to_string())
            .tinfoil_api_base("http://127.0.0.1:9".to_string())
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
    let host_signing = SigningKey::from_bytes(&[0x51; 32]);
    let host_pubkey = hex::encode(host_signing.verifying_key().to_bytes());
    let other_signing = SigningKey::from_bytes(&[0x52; 32]);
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
        Some(Credential::new(CredentialKind::Bearer, legacy_access).unwrap()),
    )
    .await;
    assert_eq!(status, 401);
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
    let (status, upgraded) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        "/refresh",
        None,
        Some(Credential::new(CredentialKind::Resumption, legacy_refresh).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert!(upgraded["access_token"].as_str().is_some());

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

    // 3. Managed-host allowlist & strict route denials.
    for target in ["/protected/user", "/v1/models", "/v1/models/catalog", "/v1/remote/devices"] {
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
    assert!(relay::registered(&app_state, &host_pubkey));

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
    let host_access_2 = refreshed_host["access_token"].as_str().unwrap().to_string();

    // Replay rotated-out host_refresh_1 with valid PoP -> RFC 9700 revokes the
    // entire grant and clears relay lease.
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
    assert!(!relay::registered(&app_state, &host_pubkey));

    // Unexpired host_access_2 is immediately rejected after reuse revocation.
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, host_access_2).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

    // 5. Reauthorized host relay-lease preservation (Refinement #3).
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
            (sid, auth["access_token"].as_str().unwrap().to_string())
        }
    };

    let (reauth_sid_1, reauth_access_1) =
        mint_and_redeem(user2_access_latest.clone(), next_rid()).await;
    let (reauth_sid_2, reauth_access_2) =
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
    assert!(relay::registered(&app_state, &host_pubkey));

    // Idempotent re-revoke of old grant_sid must NOT delete the reauthorized host's relay lease.
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        &format!("/v1/managed-hosts/{grant_sid}/revoke"),
        None,
        Some(Credential::new(CredentialKind::Bearer, user2_access_latest.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert!(relay::registered(&app_state, &host_pubkey));

    // Revoking reauth_sid_1 while reauth_sid_2 is active preserves relay lease.
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        &format!("/v1/managed-hosts/{reauth_sid_1}/revoke"),
        None,
        Some(Credential::new(CredentialKind::Bearer, user2_access_latest.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert!(relay::registered(&app_state, &host_pubkey));

    // Revoking the final active grant (reauth_sid_2) immediately deletes relay lease.
    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "POST",
        &format!("/v1/managed-hosts/{reauth_sid_2}/revoke"),
        None,
        Some(Credential::new(CredentialKind::Bearer, user2_access_latest.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert!(!relay::registered(&app_state, &host_pubkey));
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
    let (exp_sid, exp_access) = mint_and_redeem(user2_access_latest.clone(), next_rid()).await;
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
        record.inactivity_expires_at = chrono::Utc::now().timestamp() - 10;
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

    // 7. Password change revokes active managed hosts + relay leases AND blocks
    // redemption of a previously minted 5-minute handoff grant (Refinement #4).
    let (pw_host_sid, pw_host_access) =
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
    assert!(relay::registered(&app_state, &host_pubkey));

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

    // Existing managed host is revoked and its relay lease is gone.
    assert!(!relay::registered(&app_state, &host_pubkey));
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
    assert!(app_state.db.get_auth_session(pw_host_sid).unwrap().is_none());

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

    // Caller's fresh post-password-change user session works and lists 0 active hosts.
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
    assert_eq!(listed["hosts"].as_array().unwrap().len(), 0);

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

    // Evicted oldest user session's unexpired access token immediately returns 401.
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

    // Managed-host grants strictly enforce the 64-session cap with 429 TooManyRequests.
    let (issuing_sid, issuing_access, _) = issue_durable_user_tokens(
        &fresh_auth.user,
        &fresh_auth.auth_context,
        &app_state,
        Some("work".into()),
    )
    .unwrap();
    let now_ts = chrono::Utc::now().timestamp();
    let deployment = app_state.app_mode.to_string();
    for i in 0..MAX_ACTIVE_SESSIONS_PER_CATEGORY {
        let rec = new_managed_host_session_record(
            Uuid::new_v4(),
            alice_id,
            project.id,
            deployment.clone(),
            host_pubkey.clone(),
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
        Some(Credential::new(CredentialKind::Bearer, issuing_access.token).unwrap()),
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
            auth_sessions::NewAuthSessionRow, org_projects::NewOrgProject, orgs::NewOrg,
            schema::auth_sessions,
        },
        web::remote::{relay, types::*},
        AppMode, AppStateBuilder,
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

    let app_state = Arc::new(
        AppStateBuilder::default()
            .app_mode(AppMode::Local)
            .db(setup_test_db(database_url))
            .enclave_key([42u8; 32].to_vec())
            .aws_credential_manager(Arc::new(tokio::sync::RwLock::new(None)))
            .openai_api_base("http://127.0.0.1:9".to_string())
            .tinfoil_api_base("http://127.0.0.1:9".to_string())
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
    app_state
        .register_user(RegisterCredentials {
            name: Some("Alice Sessions".into()),
            email: Some(alice_email.clone()),
            password: password.into(),
            client_id: project.client_id,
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
    let (status, login_work) = gateway_json_request_with_headers(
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
    )
    .await;
    assert_eq!(status, 200);
    let alice_id = Uuid::parse_str(login_work["id"].as_str().unwrap()).unwrap();
    let work_access = login_work["access_token"].as_str().unwrap().to_string();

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

    let host1_signing = SigningKey::from_bytes(&[0x61; 32]);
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
    let (status, host1_auth) = gateway_json_request(
        &gateway,
        &guest_sess,
        host1_rid,
        "POST",
        "/auth/managed-host/redeem",
        Some(&serde_json::json!({ "grant": host1_grant, "signature": host1_sig })),
        None,
    )
    .await;
    assert_eq!(status, 200);
    let host1_access = host1_auth["access_token"].as_str().unwrap().to_string();
    let (status, _) = gateway_json_request(
        &gateway,
        &guest_sess,
        next_rid(),
        "POST",
        "/v1/remote/devices",
        Some(&make_reg(&host1_signing)),
        Some(Credential::new(CredentialKind::Bearer, host1_access.clone()).unwrap()),
    )
    .await;
    assert_eq!(status, 200);
    assert!(relay::registered(&app_state, &host1_pubkey));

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

    let (status, _) = gateway_json_request(
        &gateway,
        &user_sess,
        next_rid(),
        "GET",
        "/protected/user",
        None,
        Some(Credential::new(CredentialKind::Bearer, chat_access).unwrap()),
    )
    .await;
    assert_eq!(status, 401);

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
    assert!(!relay::registered(&app_state, &host1_pubkey));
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
    assert!(after_items[1]["revoked_at"].is_null());
    assert!(after_items[2]["revoked_at"].is_number());
    assert!(after_items[3]["revoked_at"].is_number());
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
    let host2_signing = SigningKey::from_bytes(&[0x62; 32]);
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
    assert!(relay::registered(&app_state, &host2_pubkey));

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
    assert!(relay::registered(&app_state, &host2_pubkey));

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
    assert!(!relay::registered(&app_state, &host2_pubkey));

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
    assert!(churn_items[0]["revoked_at"].is_null());
}
