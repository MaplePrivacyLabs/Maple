//! Exercises the actual inner application router with a disposable database.
//! Invalid model names stop after authorization, before any provider request.

use crate::{
    application_routes,
    db::setup_test_db,
    jwt::{NewToken, TokenType},
    models::{
        email_verification::NewEmailVerification, org_projects::OrgProject, schema::org_projects,
        user_api_keys::NewUserApiKey,
    },
    transport_v2::{
        crypto::SessionId,
        envelope::{Credential, CredentialKind},
    },
    web::{encryption_middleware::TransportSession, login_routes::RegisterCredentials},
    AppMode, AppStateBuilder,
};
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use diesel::{ExpressionMethods, QueryDsl, RunQueryDsl};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::sync::RwLock;
use tower::ServiceExt;
use uuid::Uuid;

fn request(path: &str, kind: CredentialKind, value: String) -> Request<Body> {
    let body = if path == "/v1/responses" {
        r#"{"model":"verification-gate-invalid-model","input":"test","conversation":"00000000-0000-0000-0000-000000000000"}"#
    } else {
        r#"{"model":"verification-gate-invalid-model","messages":[]}"#
    };
    let (mut parts, body) = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .expect("request should build")
        .into_parts();
    parts
        .extensions
        .insert(TransportSession::new(SessionId::from_bytes([0xAC; 16])));
    parts
        .extensions
        .insert(Credential::new(kind, value).expect("credential should build"));
    Request::from_parts(parts, body)
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_existing_jwt_and_api_key_require_email_verification_for_inference() {
    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("requires a disposable migrated test database URL");
    let db = setup_test_db(database_url);
    let state = Arc::new(
        AppStateBuilder::default()
            .app_mode(AppMode::Local)
            .db(db)
            .enclave_key(vec![42; 32])
            .aws_credential_manager(Arc::new(RwLock::new(None)))
            .openai_api_base("http://localhost:9".to_string())
            .tinfoil_api_base("http://localhost:9".to_string())
            .jwt_secret(vec![24; 32])
            .build()
            .await
            .expect("local test state should build"),
    );
    let project = {
        let conn = &mut state.db.get_pool().get().expect("test DB connection");
        org_projects::table
            .filter(org_projects::status.eq("active"))
            .order(org_projects::id.asc())
            .first::<OrgProject>(conn)
            .expect("active test project")
    };
    let email = format!("verification-gate-{}@example.invalid", Uuid::new_v4());
    let password = "verification-gate-test-password";
    let user = state
        .register_user(RegisterCredentials {
            name: None,
            email: Some(email.clone()),
            password: password.to_string(),
            client_id: project.client_id,
            turnstile_token: None,
            turnstile_client_status: None,
        })
        .await
        .expect("test password account should register");
    let mut verification = state
        .db
        .create_email_verification(NewEmailVerification::new(user.uuid, 24, false))
        .expect("test account should have an unverified row");
    let authenticated = state
        .authenticate_user(Some(email), None, password.to_string(), project.id)
        .await
        .expect("password authentication should run")
        .expect("password should authenticate");
    let token = NewToken::new_with_auth_context(
        &user,
        TokenType::TransportV2Access,
        &state,
        &authenticated.auth_context,
    )
    .expect("access token should issue")
    .token;
    let api_key = Uuid::new_v4();
    let hash = format!("{:x}", Sha256::digest(api_key.to_string().as_bytes()));
    state
        .db
        .create_user_api_key(NewUserApiKey::new(user.uuid, hash, "test".to_string()))
        .expect("existing API key should be stored");

    let app = application_routes(state.clone());
    let credentials = [
        ("/v1/responses", CredentialKind::Bearer, token.clone()),
        (
            "/v1/chat/completions",
            CredentialKind::ApiKey,
            api_key.to_string(),
        ),
    ];
    for (path, kind, credential) in &credentials {
        let denied = app
            .clone()
            .oneshot(request(path, *kind, credential.clone()))
            .await
            .expect("router should respond");
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            denied.headers()["x-opensecret-error-code"],
            "email_verification_required"
        );
    }

    state
        .db
        .verify_email(&mut verification)
        .expect("email challenge should complete");
    for (path, kind, credential) in credentials {
        let allowed_past_gate = app
            .clone()
            .oneshot(request(path, kind, credential))
            .await
            .expect("router should respond after verification");
        assert_ne!(allowed_past_gate.status(), StatusCode::FORBIDDEN);
    }
    verification.is_verified = false;
    verification
        .update(&mut state.db.get_pool().get().expect("test DB connection"))
        .expect("test account should become unverified again");
    let mut rate_limited = false;
    for _ in 0..210 {
        let response = app
            .clone()
            .oneshot(request(
                "/v1/responses",
                CredentialKind::Bearer,
                token.clone(),
            ))
            .await
            .expect("router should respond");
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            rate_limited = true;
            break;
        }
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    assert!(
        rate_limited,
        "per-user limiter must precede verification lookup"
    );
    state
        .db
        .delete_user(&user)
        .expect("test user should clean up");
}
