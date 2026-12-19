//! Run the hosted policy on a disposable Local database, using the inner
//! requests authorized by Transport V2. All provider data is synthetic.
use super::build_local_test_app_state;
use crate::{
    application_routes,
    encrypt::encrypt_with_key,
    generate_reset_hash,
    hosted::MapleProject,
    jwt::{NewToken, TokenType},
    models::{
        org_memberships::{NewOrgMembership, OrgRole},
        org_project_secrets::NewOrgProjectSecret,
        org_projects::NewOrgProject,
        orgs::NewOrg,
        platform_email_verification::NewPlatformEmailVerification,
        platform_users::{NewPlatformUser, PlatformUser},
        project_settings::EmailSettings,
        schema::{platform_password_reset_requests as resets, platform_users},
    },
    transport_v2::{
        crypto::SessionId,
        envelope::{Credential, CredentialKind},
    },
    web::encryption_middleware::TransportSession,
    AppMode, AppState,
};
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use diesel::{ExpressionMethods, QueryDsl, RunQueryDsl};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

const PASSWORD: &str = "synthetic-platform-password";

fn local_database_url() -> String {
    let url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").unwrap();
    let parsed = url::Url::parse(&url).unwrap();
    assert!(matches!(
        parsed.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ));
    url
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_hosted_boot_uses_migrated_identity_and_never_reseeds_missing_settings() {
    use crate::{
        db::setup_test_db,
        models::{
            project_settings::{
                AppleOAuthSettings, NewProjectSetting, OAuthProviderSettings, OAuthSettings,
            },
            schema::{org_project_secrets, project_settings},
        },
        web::platform::common::{
            PROJECT_APPLE_OAUTH_SECRET, PROJECT_GITHUB_OAUTH_SECRET, PROJECT_GOOGLE_OAUTH_SECRET,
            PROJECT_RESEND_API_KEY,
        },
        AppStateBuilder,
    };
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use sha2::{Digest, Sha256};
    use tokio::sync::RwLock;

    // A fresh migration provides the public client ID and its parent project
    // but no project settings or keys. Only insert fixture rows, never upsert.
    let db = setup_test_db(local_database_url());
    for (mode, sender, url) in [
        (
            AppMode::Dev,
            "dev@email.trymaple.ai",
            "https://app-dev.maple.ai/verify",
        ),
        (
            AppMode::Dev,
            "dev@email.trymaple.ai",
            "https://dev.secretgpt.ai/verify",
        ),
        (
            AppMode::Prod,
            "hello@email.trymaple.ai",
            "https://trymaple.ai/verify",
        ),
    ] {
        let mut state = AppStateBuilder::default()
            .app_mode(mode.clone())
            .db(db.clone())
            .enclave_key(vec![42; 32])
            .aws_credential_manager(Arc::new(RwLock::new(None)))
            .openai_api_base("http://localhost:9".into())
            .tinfoil_api_base("http://localhost:9".into())
            .jwt_secret(vec![24; 32])
            .build()
            .await
            .unwrap();
        let maple = state.hosted.unwrap();
        let project = state.get_org_project_by_client_id(maple.client_id).unwrap();
        assert!(maple.matches(&project));
        assert!(state.get_org_project_by_client_id(Uuid::new_v4()).is_err());
        assert!(state.pin_hosted_settings().is_err());
        assert!(db.get_project_email_settings(project.id).unwrap().is_none());
        assert!(db.get_project_oauth_settings(project.id).unwrap().is_none());

        let conn = &mut db.get_pool().get().unwrap();
        let email = NewProjectSetting::new_email_settings(
            project.id,
            EmailSettings {
                provider: "resend".into(),
                send_from: sender.into(),
                email_verification_url: url.into(),
            },
        )
        .unwrap()
        .insert(conn)
        .unwrap();
        assert!(state.pin_hosted_settings().is_err());
        assert!(db.get_project_oauth_settings(project.id).unwrap().is_none());
        let provider = |name: &str| OAuthProviderSettings {
            client_id: format!("fixture-{name}"),
            redirect_url: format!("https://example.test/callback/{name}"),
            ..Default::default()
        };
        let apple_settings = AppleOAuthSettings {
            client_id: "com.example.fixture".into(),
            redirect_url: "https://example.test/callback/apple".into(),
            team_id: Some("TEAM123456".into()),
            key_id: Some("KEY1234567".into()),
            ..Default::default()
        };
        let key = secp256k1::SecretKey::from_slice(&state.enclave_key).unwrap();

        let config = OAuthSettings {
            google_oauth_enabled: true,
            github_oauth_enabled: true,
            apple_oauth_enabled: true,
            google_oauth_settings: Some(provider("google")),
            github_oauth_settings: Some(provider("github")),
            apple_oauth_settings: Some(apple_settings),
        };
        let oauth = NewProjectSetting::new_oauth_settings(project.id, config)
            .unwrap()
            .insert(conn)
            .unwrap();

        let (apple, _) = crate::apple_signin::generate_test_ec_keypair_pems();
        let mut rows = Vec::new();
        let apple = STANDARD.encode(apple);
        let pins = [
            crate::hosted::oauth_pin("google", b"synthetic-google").unwrap(),
            crate::hosted::oauth_pin("github", b"synthetic-github").unwrap(),
            crate::hosted::oauth_pin("apple", apple.as_bytes()).unwrap(),
        ];
        let resend_encrypted = encrypt_with_key(&key, b"re_synthetic_key").await;
        let resend_pin: [u8; 32] = Sha256::digest(&resend_encrypted).into();
        let mail_missing = state.pin_fixture(pins, resend_pin).unwrap_err();
        assert!(mail_missing.to_string().contains("Resend"));
        let new_resend =
            NewOrgProjectSecret::new(project.id, PROJECT_RESEND_API_KEY.into(), resend_encrypted);
        let resend_row = diesel::insert_into(org_project_secrets::table)
            .values(&new_resend)
            .returning((org_project_secrets::id, org_project_secrets::updated_at))
            .get_result::<(i32, chrono::DateTime<chrono::Utc>)>(conn)
            .unwrap();
        rows.push((resend_row, new_resend.secret_enc));
        for (name, secret) in [
            (PROJECT_GOOGLE_OAUTH_SECRET, "synthetic-google".to_string()),
            (PROJECT_GITHUB_OAUTH_SECRET, "synthetic-github".to_string()),
            (PROJECT_APPLE_OAUTH_SECRET, apple),
        ] {
            assert!(state.pin_fixture(pins, resend_pin).is_err());
            assert!(db
                .get_org_project_secret_by_key_name_and_project(name, project.id)
                .unwrap()
                .is_none());
            let encrypted = encrypt_with_key(&key, secret.as_bytes()).await;
            let new_secret = NewOrgProjectSecret::new(project.id, name.into(), encrypted);
            let row = diesel::insert_into(org_project_secrets::table)
                .values(&new_secret)
                .returning((org_project_secrets::id, org_project_secrets::updated_at))
                .get_result::<(i32, chrono::DateTime<chrono::Utc>)>(conn)
                .unwrap();
            rows.push((row, new_secret.secret_enc));
        }
        // Real hosted pins must never accept a synthetic installation.
        assert!(state.pin_hosted_settings().is_err());
        assert!(state.project_oauth_settings(project.id).is_err());
        assert!(state
            .project_oauth_secret(PROJECT_GOOGLE_OAUTH_SECRET, project.id)
            .is_err());
        let mut wrong_resend = resend_pin;
        wrong_resend[0] ^= 1;
        let mail_error = state.pin_fixture(pins, wrong_resend).unwrap_err();
        assert!(mail_error.to_string().contains("Resend"));
        assert!(state.project_oauth_settings(project.id).is_err());
        for (slot, provider) in ["google", "github", "apple"].into_iter().enumerate() {
            let mut wrong = pins;
            wrong[slot][0] ^= 1;
            let error = state.pin_fixture(wrong, resend_pin).unwrap_err();
            assert!(error.to_string().contains(provider));
            assert!(state.project_oauth_settings(project.id).is_err());
        }
        // The database contains different public client IDs and callback URLs.
        // A hosted boot must use the compiled values even before any row is removed.
        state.pin_fixture(pins, resend_pin).unwrap();
        let active = state.project_oauth_settings(project.id).unwrap().unwrap();
        assert_ne!(serde_json::to_value(&active).unwrap(), oauth.settings);
        let google = active.google_oauth_settings.as_ref().unwrap();
        assert_eq!(
            google.redirect_url,
            match mode {
                AppMode::Dev => "https://app-dev.maple.ai/auth/google/callback",
                AppMode::Prod => "https://trymaple.ai/auth/google/callback",
                _ => unreachable!(),
            }
        );
        assert!(state.project_oauth_settings(project.id + 1).is_err());
        assert!(state
            .project_oauth_secret(PROJECT_APPLE_OAUTH_SECRET, project.id + 1)
            .is_err());
        for ((id, timestamp), encrypted) in rows {
            let removed = diesel::delete(org_project_secrets::table.find(id))
                .returning((
                    org_project_secrets::secret_enc,
                    org_project_secrets::updated_at,
                ))
                .get_result::<(Vec<u8>, chrono::DateTime<chrono::Utc>)>(conn)
                .unwrap();
            assert!(removed == (encrypted, timestamp));
        }
        assert!(db
            .project_secret_metadata(project.id, None)
            .unwrap()
            .is_empty());
        // Boot must leave both settings untouched, including their timestamps.
        for row in [email, oauth] {
            let removed = diesel::delete(project_settings::table.find(row.id))
                .returning((project_settings::settings, project_settings::updated_at))
                .get_result::<(Value, chrono::DateTime<chrono::Utc>)>(conn)
                .unwrap();
            assert_eq!(removed, (row.settings, row.updated_at));
        }
        // Even removing every backing row cannot change this boot's policy.
        assert_eq!(
            serde_json::to_value(state.project_oauth_settings(project.id).unwrap().unwrap())
                .unwrap(),
            serde_json::to_value(active).unwrap()
        );
        for (index, (provider, name)) in [
            ("google", PROJECT_GOOGLE_OAUTH_SECRET),
            ("github", PROJECT_GITHUB_OAUTH_SECRET),
            ("apple", PROJECT_APPLE_OAUTH_SECRET),
        ]
        .into_iter()
        .enumerate()
        {
            let frozen = state
                .project_oauth_secret(name, project.id)
                .unwrap()
                .unwrap();
            let plaintext = crate::encrypt::decrypt_with_key(&key, &frozen.secret_enc).unwrap();
            assert_eq!(
                crate::hosted::oauth_pin(provider, &plaintext).unwrap(),
                pins[index]
            );
        }
    }
}

async fn platform_user(state: &AppState) -> PlatformUser {
    let key = secp256k1::SecretKey::from_slice(&state.enclave_key).unwrap();
    let verifier = encrypt_with_key(&key, password_auth::generate_hash(PASSWORD).as_bytes()).await;
    state
        .db
        .create_platform_user(NewPlatformUser::new(
            format!("platform-{}@example.com", Uuid::new_v4().simple()),
            Some(verifier),
        ))
        .unwrap()
}

async fn send(
    app: &Router,
    method: &str,
    path: &str,
    auth: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .extension(TransportSession::new(SessionId::from_bytes([0xAC; 16])));
    if let Some(token) = auth {
        let kind = if path == "/platform/refresh" {
            CredentialKind::Resumption
        } else {
            CredentialKind::Bearer
        };
        builder = builder.extension(Credential::new(kind, token.to_owned()).unwrap());
    }
    let request = builder
        .body(body.map_or_else(Body::empty, |v| Body::from(v.to_string())))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 32_768).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn assert_hosted_limits(state: &AppState, owner_token: &str) {
    use crate::web::rate_limit::{Limiter, Policy};
    use std::time::Duration;
    let bucket = |limit| {
        Arc::new(Limiter::new(
            "fixture",
            Policy {
                limit,
                window: Duration::from_secs(60),
                cooldown: None,
                max_keys: 4,
                evict_unblocked_on_full: true,
            },
        ))
    };
    let mut limited = state.clone();
    limited.rate_limits.platform_login = bucket(1);
    limited.rate_limits.platform_public = bucket(3);
    limited.rate_limits.platform_requests = bucket(1);
    let app = application_routes(Arc::new(limited));
    // Malformed bodies spend the aggregate limits before password hashing
    // or account lookup. An authenticated read has its own caller budget.
    for (path, expected) in [
        ("/platform/login", StatusCode::BAD_REQUEST),
        ("/platform/login", StatusCode::TOO_MANY_REQUESTS),
        ("/platform/password-reset/request", StatusCode::BAD_REQUEST),
        (
            "/platform/password-reset/request",
            StatusCode::TOO_MANY_REQUESTS,
        ),
    ] {
        assert_eq!(send(&app, "POST", path, None, None).await.0, expected);
    }
    for expected in [StatusCode::OK, StatusCode::TOO_MANY_REQUESTS] {
        assert_eq!(
            send(&app, "GET", "/platform/me", Some(owner_token), None)
                .await
                .0,
            expected
        );
    }
}

async fn assert_hosted_provisioning_closed(
    state: &AppState,
    owner_token: &str,
    viewer: &PlatformUser,
    viewer_token: &str,
    other: &crate::models::orgs::Org,
) {
    use crate::models::{invite_codes::NewInviteCode, schema::platform_invite_codes as codes};

    // Exercise real, usable codes. A random or expired code would also be
    // rejected by the Local handlers without proving the hosted restriction.
    let maple = state.hosted.unwrap();
    let code = Uuid::new_v4();
    diesel::insert_into(codes::table)
        .values(codes::code.eq(code))
        .execute(&mut state.db.get_pool().get().unwrap())
        .unwrap();
    let invite = state
        .db
        .create_invite_code(NewInviteCode::new(
            other.id,
            viewer.email.clone(),
            "viewer".into(),
            24,
        ))
        .unwrap();
    let email = format!("register-{code}@example.com");
    let name = format!("test-{code}");
    for mode in [AppMode::Dev, AppMode::Prod] {
        let mut hosted = state.clone();
        hosted.app_mode = mode;
        let app = application_routes(Arc::new(hosted));
        assert_eq!(
            send(&app, "GET", "/platform/me", Some(owner_token), None)
                .await
                .0,
            StatusCode::OK
        );
        let (status, body) = send(
            &app,
            "POST",
            "/platform/register",
            None,
            Some(json!({"email":email,"password":PASSWORD,"invite_code":code})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.get("access_token").is_none() && body.get("refresh_token").is_none());

        for path in [
            "/platform/orgs".to_string(),
            format!("/platform/orgs/{}/projects", maple.org_uuid),
        ] {
            assert_eq!(
                send(
                    &app,
                    "POST",
                    &path,
                    Some(owner_token),
                    Some(json!({"name":name}))
                )
                .await
                .0,
                StatusCode::NOT_FOUND
            );
        }
        for (method, path) in [
            (
                "GET",
                format!("/platform/orgs/{}/invites/{}", other.uuid, invite.code),
            ),
            ("POST", format!("/platform/accept_invite/{}", invite.code)),
        ] {
            assert_eq!(
                send(&app, method, &path, Some(viewer_token), None).await.0,
                StatusCode::NOT_FOUND
            );
        }
    }
    assert!(state
        .db
        .get_platform_user_by_email(&email)
        .unwrap()
        .is_none());
    assert!(state.db.get_org_by_name(&name).unwrap().is_none());
    assert!(state
        .db
        .get_org_project_by_name_and_org(&name, maple.org_id)
        .unwrap()
        .is_none());
    assert!(!state.db.get_invite_code_by_code(invite.code).unwrap().used);
    assert!(state
        .db
        .get_all_org_memberships_for_org(other.id)
        .unwrap()
        .iter()
        .all(|m| m.platform_user_id != viewer.uuid));
    diesel::delete(codes::table.filter(codes::code.eq(code)))
        .execute(&mut state.db.get_pool().get().unwrap())
        .unwrap();
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_hosted_platform_requires_current_verified_owner_and_scopes_writes() {
    let mut state = build_local_test_app_state(local_database_url()).await;
    let owner = platform_user(&state).await;
    let viewer = platform_user(&state).await;
    let org = state
        .db
        .create_org_with_owner(NewOrg::new("OpenSecret".into()), owner.uuid)
        .unwrap();
    let other = state
        .db
        .create_org_with_owner(NewOrg::new("Other".into()), owner.uuid)
        .unwrap();
    let project = state
        .db
        .create_org_project(NewOrgProject::new(org.id, "Maple".into()))
        .unwrap();
    let other_project = state
        .db
        .create_org_project(NewOrgProject::new(org.id, "Other".into()))
        .unwrap();
    state
        .db
        .create_org_membership(NewOrgMembership::new(viewer.uuid, org.id, OrgRole::Viewer))
        .unwrap();
    let verified_viewer = state
        .db
        .create_platform_email_verification(
            NewPlatformEmailVerification::new(viewer.uuid, 24, true).unwrap(),
        )
        .unwrap();
    state.app_mode = AppMode::Dev;
    let maple = MapleProject {
        org_id: org.id,
        org_uuid: org.uuid,
        project_id: project.id,
        project_uuid: project.uuid,
        client_id: project.client_id,
    };
    state.hosted = Some(maple);
    let state = Arc::new(state);
    let app = application_routes(state.clone());
    let base = format!("/platform/orgs/{}/projects", org.uuid);
    let project_path = format!("{base}/{}", project.uuid);
    let settings = format!("{project_path}/settings/email");
    let owner_token = NewToken::new_for_platform_user(&owner, TokenType::TransportV2Access, &state)
        .unwrap()
        .token;
    let viewer_token =
        NewToken::new_for_platform_user(&viewer, TokenType::TransportV2Access, &state)
            .unwrap()
            .token;

    // All public, authenticated and formerly delegated/invite paths are tested
    // through the actual application router. Rejection precedes body parsing.
    for (method, path) in [
        ("POST", "/platform/register".to_string()),
        ("GET", format!("/platform/verify-email/{}", Uuid::new_v4())),
        (
            "POST",
            format!("/platform/accept_invite/{}", Uuid::new_v4()),
        ),
        ("POST", "/platform/request_verification".to_string()),
        ("POST", "/platform/orgs".into()),
        ("DELETE", format!("/platform/orgs/{}", org.uuid)),
        ("POST", format!("/platform/orgs/{}/invites", org.uuid)),
        (
            "PATCH",
            format!("/platform/orgs/{}/memberships/{}", org.uuid, viewer.uuid),
        ),
        (
            "DELETE",
            format!("/platform/orgs/{}/memberships/{}", org.uuid, viewer.uuid),
        ),
        ("POST", base.clone()),
        ("PATCH", project_path.clone()),
        ("POST", format!("{project_path}/secrets")),
        ("DELETE", format!("{project_path}/secrets/test")),
        ("PUT", format!("{project_path}/settings/oauth")),
        ("DELETE", project_path.clone()),
    ] {
        assert_eq!(
            send(&app, method, &path, Some(&owner_token), None).await.0,
            StatusCode::NOT_FOUND
        );
    }

    let approved = EmailSettings {
        provider: "resend".into(),
        send_from: "dev@email.trymaple.ai".into(),
        email_verification_url: "https://app-dev.maple.ai/verify".into(),
    };
    for token in [&viewer_token, &owner_token] {
        // A verified Viewer and an unverified Owner each lack one condition.
        assert_eq!(
            send(&app, "PUT", &settings, Some(token), Some(json!(approved)))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
    }
    assert!(state
        .db
        .get_project_email_settings(project.id)
        .unwrap()
        .is_none());
    assert!(state
        .db
        .update_hosted_email_settings(viewer.uuid, &maple, approved.clone())
        .is_err());
    // A correct password and owner role alone cannot mint platform tokens.
    let (status, denied) = send(
        &app,
        "POST",
        "/platform/login",
        None,
        Some(json!({"email":owner.email, "password":PASSWORD})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(denied.get("access_token").is_none() && denied.get("refresh_token").is_none());
    let verified_owner = state
        .db
        .create_platform_email_verification(
            NewPlatformEmailVerification::new(owner.uuid, 24, true).unwrap(),
        )
        .unwrap();

    assert_hosted_limits(&state, &owner_token).await;
    assert_hosted_provisioning_closed(&state, &owner_token, &viewer, &viewer_token, &other).await;

    // Neither reset nor login reveals a disabled platform account. These
    // requests have no provider credentials and must not issue a code.
    let absent = "no-platform-account@example.com";
    for (path, payload, expected) in [
        (
            "/platform/password-reset/request",
            json!({"hashed_secret":"test"}),
            StatusCode::OK,
        ),
        (
            "/platform/password-reset/confirm",
            json!({"alphanumeric_code":"not-a-code","plaintext_secret":"test","new_password":PASSWORD}),
            StatusCode::BAD_REQUEST,
        ),
        (
            "/platform/login",
            json!({"password":PASSWORD}),
            StatusCode::UNAUTHORIZED,
        ),
    ] {
        let mut payload = payload;
        payload["email"] = json!(absent);
        let unknown = send(&app, "POST", path, None, Some(payload.clone())).await;
        assert_eq!(unknown.0, expected);
        payload["email"] = json!(viewer.email);
        assert_eq!(send(&app, "POST", path, None, Some(payload)).await, unknown);
    }
    assert_eq!(
        resets::table
            .filter(resets::platform_user_id.eq(viewer.uuid))
            .count()
            .get_result::<i64>(&mut state.db.get_pool().get().unwrap())
            .unwrap(),
        0
    );

    // Hosted requests retain the per-account issuance cap even when the
    // address changes case. There is no Resend client configured.
    assert!(state.resend_api_key.is_none());
    let path = "/platform/password-reset/request";
    let generic = send(
        &app,
        "POST",
        path,
        None,
        Some(json!({"email":absent, "hashed_secret":"test"})),
    )
    .await;
    for n in 0..6 {
        let address = if n % 2 == 0 {
            owner.email.to_ascii_uppercase()
        } else {
            owner.email.clone()
        };
        assert_eq!(
            send(
                &app,
                "POST",
                path,
                None,
                Some(json!({
                    "email": address, "hashed_secret": generate_reset_hash(format!("request-{n}")),
                }))
            )
            .await,
            generic
        );
    }
    assert_eq!(
        resets::table
            .filter(resets::platform_user_id.eq(owner.uuid))
            .count()
            .get_result::<i64>(&mut state.db.get_pool().get().unwrap())
            .unwrap(),
        5
    );

    let (status, login) = send(
        &app,
        "POST",
        "/platform/login",
        None,
        Some(json!({"email":owner.email, "password": PASSWORD})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        send(
            &app,
            "POST",
            "/platform/refresh",
            Some(login["refresh_token"].as_str().unwrap()),
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        send(
            &app,
            "POST",
            "/platform/logout",
            None,
            Some(json!({"refresh_token":login["refresh_token"]}))
        )
        .await
        .0,
        StatusCode::OK
    );
    for path in ["/platform/orgs", "/platform/me", &base, &project_path] {
        let (status, value) = send(&app, "GET", path, Some(&owner_token), None).await;
        assert_eq!(status, StatusCode::OK);
        if path == "/platform/me" {
            assert_eq!(value["organizations"].as_array().unwrap().len(), 1);
        } else if path != project_path {
            assert_eq!(value.as_array().unwrap().len(), 1);
        }
    }
    for path in [
        format!("{base}/{}", other_project.uuid),
        format!("/platform/orgs/{}/projects/{}", other.uuid, project.uuid),
    ] {
        assert_eq!(
            send(&app, "GET", &path, Some(&owner_token), None).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            send(
                &app,
                "PUT",
                &format!("{path}/settings/email"),
                Some(&owner_token),
                Some(json!(approved))
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
    }

    for _ in 0..2 {
        assert_eq!(
            send(
                &app,
                "PUT",
                &settings,
                Some(&owner_token),
                Some(json!(approved))
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    let mut invalid = approved.clone();
    invalid.email_verification_url = "https://example.com/verify".into();
    let mut legacy = approved.clone();
    legacy.email_verification_url = "https://dev.secretgpt.ai/verify".into();
    for rejected in [&invalid, &legacy] {
        assert_eq!(
            send(
                &app,
                "PUT",
                &settings,
                Some(&owner_token),
                Some(json!(rejected))
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    let stored = state
        .db
        .get_project_email_settings(project.id)
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.email_verification_url,
        approved.email_verification_url
    );
    // Capture the provider payload from the actual saved settings. No I/O
    // leaves the fixture: preparation terminates before delivery.
    let key = secp256k1::SecretKey::from_slice(&state.enclave_key).unwrap();
    let mut secrets = Vec::new();
    for name in [crate::PROJECT_RESEND_API_KEY, "EXTRA_KEY"] {
        let encrypted = encrypt_with_key(&key, b"fixture-only").await;
        secrets.push(
            state
                .db
                .create_org_project_secret(NewOrgProjectSecret::new(
                    project.id,
                    name.into(),
                    encrypted,
                ))
                .unwrap(),
        );
    }
    let verification_code = Uuid::new_v4();
    // The random fixture key is encrypted correctly but cannot be used for
    // hosted delivery. Check the saved sender and link with Local credentials.
    assert!(matches!(
        crate::email::prepare_verification_email(
            &state,
            project.id,
            owner.email.clone(),
            verification_code
        ),
        Err(crate::email::EmailError::ApiKeyNotFound)
    ));
    crate::email::validate_email_settings(&state.app_mode, &stored).unwrap();
    let mut local = (*state).clone();
    local.app_mode = AppMode::Local;
    let (_, email) = crate::email::prepare_verification_email(
        &local,
        project.id,
        owner.email.clone(),
        verification_code,
    )
    .unwrap()
    .unwrap();
    let payload = serde_json::to_value(email).unwrap();
    assert_eq!(payload["from"], "Maple <dev@email.trymaple.ai>");
    assert!(payload["html"].as_str().unwrap().contains(&format!(
        "https://app-dev.maple.ai/verify/{verification_code}"
    )));
    let (status, metadata) = send(
        &app,
        "GET",
        &format!("{project_path}/secrets"),
        Some(&owner_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(metadata.as_array().unwrap().len(), 1);
    assert_eq!(metadata[0]["key_name"], crate::PROJECT_RESEND_API_KEY);
    assert!(metadata[0].get("secret_enc").is_none());
    for secret in secrets {
        state.db.delete_org_project_secret(&secret).unwrap();
    }
    // Simulate a bad preexisting row. It must be rejected before credential
    // lookup, even with no project API key configured.
    state
        .db
        .update_project_email_settings(project.id, invalid)
        .unwrap();
    assert!(matches!(
        crate::email::send_verification_email(
            &state,
            project.id,
            owner.email.clone(),
            Uuid::new_v4()
        )
        .await,
        Err(crate::email::EmailError::IncompleteSettings)
    ));

    state
        .db
        .delete_platform_email_verification(&verified_owner)
        .unwrap();
    assert_eq!(
        send(&app, "GET", "/platform/me", Some(&owner_token), None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(
            &app,
            "POST",
            "/platform/refresh",
            Some(login["refresh_token"].as_str().unwrap()),
            None
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    state
        .db
        .delete_platform_email_verification(&verified_viewer)
        .unwrap();
    state.db.delete_org(&org).unwrap();
    state.db.delete_org(&other).unwrap();
    let conn = &mut state.db.get_pool().get().unwrap();
    diesel::delete(
        platform_users::table.filter(platform_users::uuid.eq_any([owner.uuid, viewer.uuid])),
    )
    .execute(conn)
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_platform_reset_completes_once_and_invalidates_siblings() {
    let state = Arc::new(build_local_test_app_state(local_database_url()).await);
    let user = platform_user(&state).await;
    let email = user.email.clone();
    let mut attempts = Vec::new();
    for n in 0..2 {
        let secret = format!("synthetic-reset-{n}");
        let code = state
            .create_platform_password_reset_request(
                email.clone(),
                generate_reset_hash(secret.clone()),
            )
            .await
            .unwrap();
        attempts.push((code, secret));
    }
    assert!(state
        .confirm_platform_password_reset(
            email.clone(),
            attempts[0].0.clone(),
            attempts[0].1.clone(),
            "short".into()
        )
        .await
        .is_err());
    let mut handles = Vec::new();
    for (code, secret) in attempts {
        let state = state.clone();
        let email = email.clone();
        handles.push(tokio::spawn(async move {
            state
                .confirm_platform_password_reset(
                    email,
                    code,
                    secret,
                    "synthetic-new-password".into(),
                )
                .await
                .is_ok()
        }));
    }
    let mut successes = 0;
    for task in handles {
        successes += usize::from(task.await.unwrap());
    }
    assert_eq!(successes, 1);
    assert!(state
        .authenticate_platform_user(&email, "synthetic-new-password".into())
        .await
        .unwrap()
        .is_some());
    let conn = &mut state.db.get_pool().get().unwrap();
    assert_eq!(
        resets::table
            .filter(resets::platform_user_id.eq(user.uuid))
            .filter(resets::is_reset.eq(false))
            .count()
            .get_result::<i64>(conn)
            .unwrap(),
        0
    );
    diesel::delete(platform_users::table.filter(platform_users::uuid.eq(user.uuid)))
        .execute(conn)
        .unwrap();
}
