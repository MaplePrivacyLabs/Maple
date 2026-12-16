//! Exercise the actual inner Transport V2 router, including its middleware.
//! Reuse the signing key and existing stored seed wraps across the mode switch.
use super::{build_local_test_app_state, create_password_wrapped_user, first_active_project};
use crate::{
    application_routes,
    hosted::MapleProject,
    jwt::{validate_token, NewToken, TokenType},
    transport_v2::{
        crypto::SessionId,
        envelope::{Credential, CredentialKind},
    },
    web::encryption_middleware::TransportSession,
    AppMode,
};
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

async fn check(
    app: &Router,
    token: &str,
    path: &str,
    input: Option<Value>,
    expected: StatusCode,
) -> Value {
    let refreshing = path == "/refresh";
    let kind = if refreshing {
        CredentialKind::Resumption
    } else {
        CredentialKind::Bearer
    };
    let request = Request::builder()
        .method(if refreshing || input.is_some() {
            "POST"
        } else {
            "GET"
        })
        .uri(path)
        .extension(TransportSession::new(SessionId::from_bytes([15; 16])))
        .extension(Credential::new(kind, token.to_owned()).unwrap())
        .body(input.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), expected, "{path}");
    if !expected.is_success() {
        return Value::Null;
    }
    serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap()
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_existing_sessions_and_billing_survive_hosted_route_restrictions() {
    let local =
        build_local_test_app_state(std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").unwrap()).await;
    let project = first_active_project(&local);
    let password = "synthetic-auth-fixture";
    let user = create_password_wrapped_user(
        &local,
        project.id,
        format!("{}@example.test", Uuid::new_v4()),
        password,
    )
    .await;
    let auth = local
        .authenticate_user(None, Some(user.uuid), password.into(), project.id)
        .await
        .unwrap()
        .unwrap();
    let issue = |kind| {
        NewToken::new_with_auth_context(&user, kind, &local, &auth.auth_context)
            .unwrap()
            .token
    };
    let access = issue(TokenType::TransportV2Access);
    let refresh = issue(TokenType::TransportV2Refresh);
    let app = application_routes(Arc::new(local.clone()));
    let data = check(
        &app,
        &access,
        "/protected/encrypt",
        Some(json!({"data":"continuity"})),
        StatusCode::OK,
    )
    .await;
    let keys = [
        ("/protected/private_key", None),
        ("/protected/private_key_bytes", None),
        ("/protected/public_key?algorithm=ecdsa", None),
        (
            "/protected/sign_message",
            Some(json!({"algorithm":"ecdsa","message_base64":"bWFwbGU="})),
        ),
        (
            "/protected/decrypt",
            Some(json!({"encrypted_data":data["encrypted_data"]})),
        ),
        ("/protected/encrypt", Some(json!({"data":"continuity"}))),
    ];
    for (path, body) in &keys {
        check(&app, &access, path, body.clone(), StatusCode::OK).await;
    }
    let dev_audiences = [
        "https://billing-dev.opensecret.cloud",
        "https://referrals-dev.maple.ai",
    ];
    let prod_audiences = [
        "https://billing.opensecret.cloud",
        "https://referrals.maple.ai",
    ];
    for (mode, allowed, other) in [
        (AppMode::Dev, dev_audiences, prod_audiences),
        (AppMode::Prod, prod_audiences, dev_audiences),
    ] {
        let mut hosted = local.clone();
        hosted.hosted = MapleProject::resolve(&mode, hosted.db.as_ref()).unwrap();
        hosted.app_mode = mode;
        let app = application_routes(Arc::new(hosted.clone()));
        check(&app, &access, "/protected/user", None, StatusCode::OK).await;
        let refreshed = check(&app, &refresh, "/refresh", None, StatusCode::OK).await;
        let renewed = refreshed["access_token"].as_str().unwrap();
        for (path, body) in &keys {
            check(&app, renewed, path, body.clone(), StatusCode::NOT_FOUND).await;
        }
        let third_party = "/protected/third_party_token";
        for body in [
            json!({}),
            json!({"audience": other[0]}),
            json!({"audience": other[1]}),
            json!({"audience": format!("{}/", allowed[0])}),
            json!({"audience": format!("{}/", allowed[1])}),
            json!({"audience": "https://maple.ai"}),
            json!({"audience": "https://unknown.maple.ai"}),
        ] {
            check(
                &app,
                renewed,
                third_party,
                Some(body),
                StatusCode::BAD_REQUEST,
            )
            .await;
        }
        for audience in allowed {
            let issued = check(
                &app,
                renewed,
                third_party,
                Some(json!({"audience": audience})),
                StatusCode::OK,
            )
            .await;
            let claims =
                validate_token(issued["token"].as_str().unwrap(), &hosted, audience).unwrap();
            assert_eq!(claims.azp, Some(project.client_id.to_string()));
            assert_eq!(claims.sub, user.uuid.to_string());
        }
        assert!(hosted.get_org_project_by_client_id(Uuid::new_v4()).is_err());
        hosted.hosted.as_mut().unwrap().project_id += 1;
        let wrong = application_routes(Arc::new(hosted));
        check(
            &wrong,
            &access,
            "/protected/user",
            None,
            StatusCode::UNAUTHORIZED,
        )
        .await;
        check(&wrong, &refresh, "/refresh", None, StatusCode::UNAUTHORIZED).await;
    }
    local.db.delete_user(&user).unwrap();
    for path in ["/protected/user", "/v1/models/catalog"] {
        check(&app, &access, path, None, StatusCode::UNAUTHORIZED).await;
    }
    check(&app, &refresh, "/refresh", None, StatusCode::UNAUTHORIZED).await;
}
