//! Disposable-database tests for `/register` signup verification and
//! duplicate-email conflict mapping.
use super::{build_local_test_app_state, first_active_project};
use crate::{
    db::DBError,
    encrypt::encrypt_with_key,
    models::users::NewUser,
    transport_v2::crypto::SessionId,
    turnstile::{TurnstileCheck, TurnstileClientOptions, TurnstilePolicy, LOCAL_ENV_SETTINGS},
    web::{encryption_middleware::TransportSession, login_routes::router as login_router},
    AppMode, AppState, AppStateBuilder, Error, ERROR_CODE_HEADER,
};
use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    routing::post,
    Json, Router,
};
use password_auth::generate_hash;
use secp256k1::SecretKey;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::{net::TcpListener, sync::RwLock};
use tower::ServiceExt;
use uuid::Uuid;

fn register_request(body: Value) -> Request<Body> {
    let (mut parts, body) = Request::builder()
        .method("POST")
        .uri("/register")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("register request should build")
        .into_parts();
    parts
        .extensions
        .insert(TransportSession::new(SessionId::from_bytes([0xBB; 16])));
    Request::from_parts(parts, body)
}

async fn spawn_counting_siteverify_stub() -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>)
{
    let hits = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let state = hits.clone();
    let server = tokio::spawn(async move {
        let app = Router::new()
            .route(
                "/turnstile/v0/siteverify",
                post(|State(hits): State<Arc<AtomicUsize>>| async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Json(json!({
                        "success": true,
                        "hostname": "localhost",
                        "action": "register",
                        "error-codes": []
                    }))
                }),
            )
            .with_state(state);
        axum::serve(listener, app).await.unwrap();
    });
    (
        format!("http://{address}/turnstile/v0/siteverify"),
        hits,
        server,
    )
}

async fn build_turnstile_test_app_state(
    database_url: String,
    turnstile: TurnstileCheck,
) -> AppState {
    let db = crate::db::setup_test_db(database_url);
    AppStateBuilder::default()
        .app_mode(AppMode::Local)
        .db(db)
        .enclave_key(vec![42u8; 32])
        .aws_credential_manager(Arc::new(RwLock::new(None)))
        .openai_api_base("http://localhost:9".to_string())
        .tinfoil_api_base("http://localhost:9".to_string())
        .jwt_secret(vec![24u8; 32])
        .turnstile(turnstile)
        .build()
        .await
        .expect("local test app state should build")
}

fn stub_turnstile_check(mode: &str, siteverify_url: String) -> TurnstileCheck {
    TurnstileCheck::from_settings(
        Some(mode.to_owned()),
        Some("test-secret".to_owned()),
        LOCAL_ENV_SETTINGS,
        TurnstilePolicy {
            allowed_hostnames: vec!["localhost".to_owned(), "example.com".to_owned()],
            allow_missing_action: true,
        },
        TurnstileClientOptions {
            siteverify_url,
            ..TurnstileClientOptions::default()
        },
    )
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_create_user_with_password_seed_wrap_maps_duplicate_email_to_user_already_exists() {
    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated Postgres");
    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let email = format!("dup-email-race-{}@example.invalid", Uuid::new_v4());
    let password_hash = generate_hash("dup-email-test-password");
    let secret_key = SecretKey::from_slice(&app_state.enclave_key).unwrap();
    let encrypted_pw = encrypt_with_key(&secret_key, password_hash.as_bytes()).await;
    let seed = b"abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    let first = app_state
        .create_user_with_password_seed_wrap(
            NewUser::new(Some(email.clone()), Some(encrypted_pw.clone()), project.id),
            &password_hash,
            seed,
        )
        .expect("first account insert should succeed");

    // Simulate a concurrent signup that passed the pre-insert lookup before
    // the first request committed its user row.
    let duplicate = app_state.create_user_with_password_seed_wrap(
        NewUser::new(Some(email), Some(encrypted_pw), project.id),
        &password_hash,
        seed,
    );
    assert!(
        matches!(duplicate, Err(Error::UserAlreadyExists)),
        "expected Error::UserAlreadyExists on duplicate email insert, got {duplicate:?}"
    );

    app_state
        .db
        .delete_user(&first)
        .expect("test user should clean up");
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_turnstile_register_block_refuses_email_and_guest_without_token_or_user() {
    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated Postgres");
    let (stub_url, hits, server) = spawn_counting_siteverify_stub().await;
    let turnstile = stub_turnstile_check("block", stub_url);
    let app_state = Arc::new(build_turnstile_test_app_state(database_url, turnstile).await);
    let project = first_active_project(&app_state);
    let app = login_router(app_state.clone());

    let (_, user_count_before) = app_state
        .db
        .get_users_for_project(project.id, Some(0), Some(1))
        .expect("project user count should load");

    let email = format!("turnstile-block-{}@example.invalid", Uuid::new_v4());
    let email_response = app
        .clone()
        .oneshot(register_request(json!({
            "email": email,
            "password": "valid-password-123",
            "client_id": project.client_id,
        })))
        .await
        .expect("register router should respond");
    assert_eq!(email_response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        email_response.headers()[ERROR_CODE_HEADER],
        "signup_verification_failed"
    );
    assert!(matches!(
        app_state.db.get_user_by_email(email, project.id),
        Err(DBError::UserNotFound)
    ));

    let guest_response = app
        .oneshot(register_request(json!({
            "password": "valid-password-123",
            "client_id": project.client_id,
        })))
        .await
        .expect("register router should respond");
    assert_eq!(guest_response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        guest_response.headers()[ERROR_CODE_HEADER],
        "signup_verification_failed"
    );

    let (_, user_count_after) = app_state
        .db
        .get_users_for_project(project.id, Some(0), Some(1))
        .expect("project user count should load");
    assert_eq!(
        user_count_after, user_count_before,
        "refused email and guest signups must not create user rows"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "missing tokens must not call the siteverify stub"
    );
    server.abort();
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_turnstile_register_watch_creates_account_without_token() {
    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated Postgres");
    let (stub_url, hits, server) = spawn_counting_siteverify_stub().await;
    let turnstile = stub_turnstile_check("watch", stub_url);
    let app_state = Arc::new(build_turnstile_test_app_state(database_url, turnstile).await);
    let project = first_active_project(&app_state);
    let app = login_router(app_state.clone());

    let email = format!("turnstile-watch-{}@example.invalid", Uuid::new_v4());
    let response = app
        .oneshot(register_request(json!({
            "email": email,
            "password": "valid-password-123",
            "client_id": project.client_id,
        })))
        .await
        .expect("register router should respond");
    assert_eq!(response.status(), StatusCode::OK);

    let user = app_state
        .db
        .get_user_by_email(email, project.id)
        .expect("watch mode must create the account even without a token");
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    app_state
        .db
        .delete_user(&user)
        .expect("test user should clean up");
    server.abort();
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_turnstile_register_off_skips_stub_even_when_token_is_sent() {
    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated Postgres");
    let (stub_url, hits, server) = spawn_counting_siteverify_stub().await;
    let turnstile = stub_turnstile_check("off", stub_url);
    let app_state = Arc::new(build_turnstile_test_app_state(database_url, turnstile).await);
    let project = first_active_project(&app_state);
    let app = login_router(app_state.clone());

    let email = format!("turnstile-off-{}@example.invalid", Uuid::new_v4());
    let response = app
        .oneshot(register_request(json!({
            "email": email,
            "password": "valid-password-123",
            "client_id": project.client_id,
            "turnstile_token": "some-client-token",
        })))
        .await
        .expect("register router should respond");
    assert_eq!(response.status(), StatusCode::OK);

    let user = app_state
        .db
        .get_user_by_email(email, project.id)
        .expect("off mode must create the account");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "off mode must not call the siteverify stub even when a token is sent"
    );

    app_state
        .db
        .delete_user(&user)
        .expect("test user should clean up");
    server.abort();
}
