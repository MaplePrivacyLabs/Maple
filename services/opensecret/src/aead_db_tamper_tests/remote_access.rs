//! Exercise the inner Transport V2 routes and the separate stock relay callback
//! against the same registrations and a loopback billing service.
use super::{build_local_test_app_state, first_active_project, RegisterCredentials};
use crate::{
    application_routes,
    billing::BillingClient,
    jwt::{NewToken, TokenType},
    models::{email_verification::NewEmailVerification, org_projects::OrgProject, users::User},
    transport_v2::{
        crypto::SessionId,
        envelope::{Credential, CredentialKind},
    },
    web::{
        encryption_middleware::TransportSession,
        remote::{relay, types::*},
    },
    AppState,
};
use axum::{
    body::{to_bytes, Body},
    extract::Query,
    http::{Request, StatusCode},
    response::Response,
    routing::get,
    Json, Router,
};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use tower::ServiceExt;
use uuid::Uuid;

async fn account(state: &AppState, project: &OrgProject, email: Option<String>) -> (User, String) {
    let password = "synthetic-remote-password";
    let user = state
        .register_user(RegisterCredentials {
            email,
            name: None,
            password: password.into(),
            client_id: project.client_id,
            turnstile_token: None,
            turnstile_client_status: None,
        })
        .await
        .unwrap();
    let auth = state
        .authenticate_user(None, Some(user.uuid), password.into(), project.id)
        .await
        .unwrap()
        .unwrap();
    let token = NewToken::new_with_auth_context(
        &user,
        TokenType::TransportV2Access,
        state,
        &auth.auth_context,
    )
    .unwrap()
    .token;
    (user, token)
}

fn registration(user: &User, project: &OrgProject) -> RegisterRemoteDevice {
    let mut seed = [0; 32];
    getrandom::getrandom(&mut seed).unwrap();
    let key = SigningKey::from_bytes(&seed);
    let registration = RemoteRegistration {
        account: user.uuid,
        project: project.client_id,
        deployment: "local".into(),
        channel: "unpackaged".into(),
        endpoint: hex::encode(key.verifying_key().to_bytes()),
        name: "Synthetic computer".into(),
        addresses: RemoteAddresses::default(),
        accepting_connections: true,
        window: None,
    };
    let signature = hex::encode(key.sign(&registration.proof_message().unwrap()).to_bytes());
    RegisterRemoteDevice {
        registration,
        signature,
    }
}

async fn send(app: &Router, token: &str, path: &str, body: Option<Value>) -> Response {
    let request = Request::builder()
        .method(if body.is_some() { "POST" } else { "GET" })
        .uri(path)
        .extension(TransportSession::new(SessionId::from_bytes([0xAB; 16])))
        .extension(Credential::new(CredentialKind::Bearer, token.to_owned()).unwrap())
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .unwrap();
    app.clone().oneshot(request).await.unwrap()
}

async fn check_relay(app: &Router, endpoint: &str, allow: bool) {
    let response = app
        .clone()
        .oneshot(
            Request::post("/v1/remote/relay-access")
                .header("Authorization", format!("Bearer {}", "a".repeat(64)))
                .header("X-Iroh-NodeId", endpoint)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, body) = if allow {
        (StatusCode::OK, "true")
    } else {
        (StatusCode::FORBIDDEN, "false")
    };
    assert_eq!(response.status(), status);
    assert_eq!(to_bytes(response.into_body(), 16).await.unwrap(), body);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_remote_access_rechecks_verified_subscription_for_existing_leases() {
    let mut state =
        build_local_test_app_state(std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").unwrap()).await;
    let project = first_active_project(&state);
    let (email_user, email_token) = account(
        &state,
        &project,
        Some(format!("remote-{}@example.invalid", Uuid::new_v4())),
    )
    .await;
    let (guest, guest_token) = account(&state, &project, None).await;
    let mut verification = state
        .db
        .create_email_verification(NewEmailVerification::new(email_user.uuid, 24, false))
        .unwrap();
    let email_device = registration(&email_user, &project);
    let guest_device = registration(&guest, &project);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    state.billing_client = Some(BillingClient::new(
        "synthetic-remote-billing".into(),
        format!("http://{}", listener.local_addr().unwrap()),
    ));
    let calls = Arc::new(AtomicUsize::new(0));
    let paid = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let billing = Router::new().route(
        "/v1/admin/check-usage",
        get({
            let calls = calls.clone();
            let paid = paid.clone();
            move |Query(query): Query<HashMap<String, String>>| {
                assert!(!query.contains_key("api"));
                calls.fetch_add(1, Ordering::SeqCst);
                let is_free = !paid.load(Ordering::SeqCst);
                // A paid account may be out of chat credits. A free account may
                // have usage remaining. Neither changes subscription identity.
                async move { Json(json!({"is_free": is_free, "can_use": is_free})) }
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, billing).await.unwrap() });
    state.remote_relay_token = Some(zeroize::Zeroizing::new("a".repeat(64)));
    let state = Arc::new(state);
    let app = application_routes(state.clone());
    let relay = relay::router(state.clone());
    let devices = "/v1/remote/devices";
    let denied = send(&app, &email_token, devices, Some(json!(email_device))).await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        denied.headers()["x-opensecret-error-code"],
        "email_verification_required"
    );
    assert!(state
        .db
        .list_remote_enrollment(email_user.uuid, "device")
        .unwrap()
        .is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    state.db.verify_email(&mut verification).unwrap();
    for (token, device) in [(&email_token, &email_device), (&guest_token, &guest_device)] {
        let enrolled = send(&app, token, devices, Some(json!(device))).await;
        assert_eq!(enrolled.status(), StatusCode::OK);
        let parsed: RemoteDevice =
            serde_json::from_slice(&to_bytes(enrolled.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(parsed.endpoint, device.registration.endpoint);
        check_relay(&relay, &parsed.endpoint, true).await;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 4);

    verification.is_verified = false;
    verification
        .update(&mut state.db.get_pool().get().unwrap())
        .unwrap();
    check_relay(&relay, &email_device.registration.endpoint, false).await;
    assert_eq!(
        send(&app, &email_token, devices, None).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(calls.load(Ordering::SeqCst), 4);

    paid.store(false, Ordering::SeqCst);
    let admission = json!({
        "controller": guest_device.registration.endpoint, "execution": email_device.registration.endpoint,
        "window": Uuid::new_v4()
    });
    let mut check = admission.clone();
    check["handle"] = json!("0".repeat(64));
    for (path, body) in [
        (devices, None),
        (devices, Some(json!(guest_device))),
        ("/v1/remote/admissions", Some(admission)),
        ("/v1/remote/admissions/check", Some(check)),
    ] {
        assert_eq!(
            send(&app, &guest_token, path, body).await.status(),
            StatusCode::FORBIDDEN
        );
    }
    check_relay(&relay, &guest_device.registration.endpoint, false).await;
    assert_eq!(calls.load(Ordering::SeqCst), 9);

    // Catalog remains available before verification and has a separate limit.
    let catalog = "/v1/models/catalog";
    assert_eq!(
        send(&app, &email_token, catalog, None).await.status(),
        StatusCode::OK
    );
    for _ in 1..60 {
        state
            .rate_limits
            .model_catalog
            .check(email_user.uuid)
            .unwrap();
    }
    assert_eq!(
        send(&app, &email_token, catalog, None).await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(calls.load(Ordering::SeqCst), 10);

    let mut no_billing = (*state).clone();
    no_billing.billing_client = None;
    let no_billing = Arc::new(no_billing);
    assert_eq!(
        send(
            &application_routes(no_billing.clone()),
            &guest_token,
            devices,
            None
        )
        .await
        .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    check_relay(
        &relay::router(no_billing),
        &guest_device.registration.endpoint,
        false,
    )
    .await;
    server.abort();
    state.db.delete_user(&guest).unwrap();
    state.db.delete_user(&email_user).unwrap();
}
