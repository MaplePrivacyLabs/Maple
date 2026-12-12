use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
};
use maple_proxy::{create_app, Config};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn response_json(response: axum::response::Response) -> Value {
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn test_health_check_endpoint() {
    // Create test config
    let config = Config::new(
        "127.0.0.1".to_string(),
        0, // Use random port for testing
        "http://localhost:3000".to_string(),
    );

    // Create test server
    let app = create_app(config);

    // Test /health endpoint
    let response = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");

    let json = response_json(response).await;
    assert_eq!(json["status"], "ok");
    assert_eq!(json["service"], "maple-proxy");
    assert!(json["version"].is_string());
}

#[tokio::test]
async fn test_root_health_check() {
    let config = Config::new(
        "127.0.0.1".to_string(),
        0,
        "http://localhost:3000".to_string(),
    );

    let app = create_app(config);

    // Test root endpoint also returns health check
    let response = app
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");

    let json = response_json(response).await;
    assert_eq!(json["status"], "ok");
}

#[tokio::test]
async fn chat_completion_accepts_large_payloads_above_axum_default() {
    let config = Config::new(
        "127.0.0.1".to_string(),
        0,
        "http://localhost:3000".to_string(),
    );
    let app = create_app(config);

    let large_content = "x".repeat((2 * 1024 * 1024) + 1);
    let payload = serde_json::to_vec(&json!({
        "model": "quick",
        "messages": [
            {
                "role": "user",
                "content": large_content
            }
        ],
        "stream": false
    }))
    .unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/chat/completions")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}
