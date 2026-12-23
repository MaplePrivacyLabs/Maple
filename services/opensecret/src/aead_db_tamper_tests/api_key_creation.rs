use super::{build_local_test_app_state, first_active_project, RegisterCredentials};
use crate::{
    application_routes,
    billing::BillingClient,
    jwt::{NewToken, TokenType},
    models::email_verification::NewEmailVerification,
    transport_v2::{
        crypto::SessionId,
        envelope::{Credential, CredentialKind},
    },
    web::encryption_middleware::TransportSession,
};
use axum::{
    body::{to_bytes, Body},
    extract::Query,
    http::{Method, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc,
    },
};
use tower::ServiceExt;
use uuid::Uuid;

async fn call(
    app: &Router,
    method: Method,
    token: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, String, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .extension(TransportSession::new(SessionId::from_bytes([0xAD; 16])))
        .extension(Credential::new(CredentialKind::Bearer, token.to_owned()).unwrap())
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let res: Response = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let code = res
        .headers()
        .get("x-opensecret-error-code")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let json = serde_json::from_slice(&to_bytes(res.into_body(), 8192).await.unwrap()).unwrap();
    (status, code, json)
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_create_api_key_requires_paid_plan() {
    let mut state =
        build_local_test_app_state(std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").unwrap()).await;
    let project = first_active_project(&state);
    let password = "synthetic-api-key-plan-password";
    let user = state
        .register_user(RegisterCredentials {
            email: Some(format!("api-key-plan-{}@example.invalid", Uuid::new_v4())),
            name: None,
            password: password.into(),
            client_id: project.client_id,
            turnstile_token: None,
            turnstile_client_status: None,
        })
        .await
        .unwrap();
    let mut verification = state
        .db
        .create_email_verification(NewEmailVerification::new(user.uuid, 24, false))
        .unwrap();
    state.db.verify_email(&mut verification).unwrap();
    let auth = state
        .authenticate_user(None, Some(user.uuid), password.into(), project.id)
        .await
        .unwrap()
        .unwrap();
    let token = NewToken::new_with_auth_context(
        &user,
        TokenType::TransportV2Access,
        &state,
        &auth.auth_context,
    )
    .unwrap()
    .token;

    // 0 = free, 1 = paid (exhausted quota), 2 = billing 503
    let mode = Arc::new(AtomicU8::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let billing_url = format!("http://{}", listener.local_addr().unwrap());
    let billing_mode = mode.clone();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/v1/admin/check-usage",
                get(move |Query(q): Query<HashMap<String, String>>| {
                    assert!(!q.contains_key("api"));
                    let m = billing_mode.load(Ordering::SeqCst);
                    async move {
                        match m {
                            0 => Json(json!({"can_use": true, "is_free": true})).into_response(),
                            1 => Json(json!({"can_use": false, "is_free": false})).into_response(),
                            _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                        }
                    }
                }),
            ),
        )
        .await
        .unwrap();
    });

    state.billing_client = Some(BillingClient::new("synthetic-key".into(), billing_url));
    let state = Arc::new(state);
    let app = application_routes(state.clone());
    let key_count = || {
        state
            .db
            .get_all_user_api_keys_for_user_including_revoked(user.uuid)
            .unwrap()
            .len()
    };

    // Verified Free is denied with no key returned or persisted.
    let (status, code, body) = call(
        &app,
        Method::POST,
        &token,
        "/protected/api-keys",
        Some(json!({"name": "free"})),
    )
    .await;
    assert_eq!(
        (status, code.as_str(), body.get("key")),
        (StatusCode::FORBIDDEN, "paid_plan_required", None)
    );
    assert_eq!(key_count(), 0);

    // Unavailable billing (503 and unconfigured client) fails closed with no key persisted.
    mode.store(2, Ordering::SeqCst);
    let (status, code, body) = call(
        &app,
        Method::POST,
        &token,
        "/protected/api-keys",
        Some(json!({"name": "down"})),
    )
    .await;
    assert_eq!(
        (status, code.as_str(), body.get("key")),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "billing_plan_check_unavailable",
            None
        )
    );
    assert_eq!(key_count(), 0);

    let mut no_billing = (*state).clone();
    no_billing.billing_client = None;
    let (status, code, body) = call(
        &application_routes(Arc::new(no_billing)),
        Method::POST,
        &token,
        "/protected/api-keys",
        Some(json!({"name": "none"})),
    )
    .await;
    assert_eq!(
        (status, code.as_str(), body.get("key")),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "billing_plan_check_unavailable",
            None
        )
    );
    assert_eq!(key_count(), 0);

    // Eligible paid user succeeds (even with exhausted monthly quota).
    mode.store(1, Ordering::SeqCst);
    let (status, _, body) = call(
        &app,
        Method::POST,
        &token,
        "/protected/api-keys",
        Some(json!({"name": "paid"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(Uuid::parse_str(body["key"].as_str().unwrap()).is_ok());
    assert_eq!(key_count(), 1);

    // Downgraded-to-Free cannot create new keys, while listing and revoking existing keys still work.
    mode.store(0, Ordering::SeqCst);
    let (status, code, body) = call(
        &app,
        Method::POST,
        &token,
        "/protected/api-keys",
        Some(json!({"name": "after-downgrade"})),
    )
    .await;
    assert_eq!(
        (status, code.as_str(), body.get("key")),
        (StatusCode::FORBIDDEN, "paid_plan_required", None)
    );
    assert_eq!(key_count(), 1);

    let (status, _, _) = call(&app, Method::GET, &token, "/protected/api-keys", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = call(
        &app,
        Method::DELETE,
        &token,
        "/protected/api-keys/paid",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    server.abort();
    state.db.delete_user(&user).unwrap();
}
