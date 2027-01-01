use axum::{routing::get, Json, Router};
use serde::Serialize;
use std::sync::atomic::{AtomicU64, Ordering};

const API_VERSION: &str = "v1";

static IN_FLIGHT_FIRST_ENROLLMENTS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn increment_in_flight_first_enrollments() -> u64 {
    IN_FLIGHT_FIRST_ENROLLMENTS.fetch_add(1, Ordering::SeqCst) + 1
}

pub(crate) fn decrement_in_flight_first_enrollments() -> u64 {
    IN_FLIGHT_FIRST_ENROLLMENTS
        .fetch_sub(1, Ordering::SeqCst)
        .saturating_sub(1)
}

pub(crate) fn in_flight_first_enrollments() -> u64 {
    IN_FLIGHT_FIRST_ENROLLMENTS.load(Ordering::SeqCst)
}

/// Process liveness only: an upstream outage must not remove a healthy enclave
/// from the load balancer.
pub fn router() -> Router {
    Router::new().route("/health-check", get(health_check))
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    version: &'static str,
    in_flight_first_enrollments: u64,
}

async fn health_check() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "pass",
        version: API_VERSION,
        in_flight_first_enrollments: in_flight_first_enrollments(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{header, StatusCode};
    use serde_json::json;
    use std::time::Duration;

    #[tokio::test]
    async fn health_is_dependency_free_and_extended_health_is_removed() {
        // Deliberately construct only the production health router: no
        // AppState, database, provider client, credentials, or model service.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, router()).await.unwrap();
        });
        let client = crate::http_client::client_builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();

        let response = client
            .get(format!("http://{address}/health-check"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        let body = response.json::<serde_json::Value>().await.unwrap();
        assert_eq!(body["status"], json!("pass"));
        assert_eq!(body["version"], json!("v1"));
        assert!(
            body["in_flight_first_enrollments"].is_u64(),
            "liveness must expose the process-local in-flight first-enrollment gauge"
        );
        assert_eq!(
            body.as_object().unwrap().len(),
            3,
            "liveness must not claim outbound connectivity or model health"
        );

        let removed = client
            .get(format!("http://{address}/health-check-extended"))
            .send()
            .await
            .unwrap();
        assert_eq!(removed.status(), StatusCode::NOT_FOUND);

        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
    }
}
