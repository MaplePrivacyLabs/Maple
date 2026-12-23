//! Disposable-database tests for `signup_checks` persistence, constraints,
//! cascade deletion, and best-effort insert failure handling.
use super::{build_local_test_app_state, build_turnstile_test_app_state, first_active_project};
use crate::{
    client_app::CLIENT_APP_HEADER,
    db::DBError,
    models::{
        signup_checks::{NewSignupCheck, SignupCheckError},
        users::NewUser,
    },
    transport_v2::crypto::SessionId,
    turnstile::test_support::{
        capture_info_logs, local_check, signup_check_by_user_id, signup_checks_row_count,
        unreachable_siteverify_url, SiteverifyStub,
    },
    web::{encryption_middleware::TransportSession, login_routes::router as login_router},
    AppState,
};
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use diesel::{
    result::DatabaseErrorKind, sql_query, sql_types::Text, QueryDsl, QueryableByName, RunQueryDsl,
};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

#[derive(QueryableByName)]
struct ColumnNameRow {
    #[diesel(sql_type = Text)]
    column_name: String,
}

fn register_request(body: Value, client_app: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/register")
        .header("content-type", "application/json");
    if let Some(app) = client_app {
        builder = builder.header(CLIENT_APP_HEADER, app);
    }
    let (mut parts, body) = builder
        .body(Body::from(body.to_string()))
        .expect("register request should build")
        .into_parts();
    parts
        .extensions
        .insert(TransportSession::new(SessionId::from_bytes([0xBC; 16])));
    Request::from_parts(parts, body)
}

async fn passing_register_stub() -> SiteverifyStub {
    SiteverifyStub::answering(json!({
        "success": true,
        "hostname": "localhost",
        "action": "register",
        "error-codes": []
    }))
    .await
}

fn latest_guest_user_in_project(
    app_state: &AppState,
    project_id: i32,
) -> crate::models::users::User {
    use crate::models::schema::users;
    use diesel::ExpressionMethods;

    let conn = &mut app_state
        .db
        .get_pool()
        .get()
        .expect("test database connection should be available");
    users::table
        .filter(users::project_id.eq(project_id))
        .filter(users::email.is_null())
        .order(users::id.desc())
        .first::<crate::models::users::User>(conn)
        .expect("guest user should exist after signup")
}

/// Temporarily renames `signup_checks` so inserts fail with Postgres's missing-
/// table error, and always restores the table when dropped.
struct HiddenSignupChecksTable {
    pool: diesel::r2d2::Pool<diesel::r2d2::ConnectionManager<diesel::PgConnection>>,
    restored: bool,
}

impl HiddenSignupChecksTable {
    fn hide(app_state: &AppState) -> Self {
        let pool = app_state.db.get_pool().clone();
        let conn = &mut pool.get().expect("test database connection should open");
        sql_query("ALTER TABLE signup_checks RENAME TO signup_checks_hidden_for_test")
            .execute(conn)
            .expect("renaming signup_checks for failure test should succeed");
        Self {
            pool,
            restored: false,
        }
    }

    fn restore(&mut self) {
        if self.restored {
            return;
        }
        let conn = &mut self
            .pool
            .get()
            .expect("test database connection should open to restore signup_checks");
        sql_query("ALTER TABLE IF EXISTS signup_checks_hidden_for_test RENAME TO signup_checks")
            .execute(conn)
            .expect("restoring signup_checks after failure test should succeed");
        self.restored = true;
    }
}

impl Drop for HiddenSignupChecksTable {
    fn drop(&mut self) {
        self.restore();
    }
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_signup_checks_schema_has_two_columns_and_enforces_outcome_check() {
    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated Postgres");
    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);

    let columns: Vec<String> = {
        let conn = &mut app_state
            .db
            .get_pool()
            .get()
            .expect("test database connection should be available");
        sql_query(
            "SELECT column_name \
             FROM information_schema.columns \
             WHERE table_schema = 'public' AND table_name = 'signup_checks' \
             ORDER BY ordinal_position",
        )
        .load::<ColumnNameRow>(conn)
        .expect("information_schema query should succeed")
        .into_iter()
        .map(|row| row.column_name)
        .collect()
    };
    assert_eq!(columns, vec!["user_id", "outcome"]);

    let user = app_state
        .db
        .create_user(NewUser::new(None, None, project.id))
        .expect("test user should insert");

    for invalid_outcome in ["invalid", "", "PASSED", "unknown"] {
        let err = app_state
            .db
            .create_signup_check(NewSignupCheck::new(user.uuid, invalid_outcome))
            .expect_err("CHECK constraint must reject invalid outcomes");
        assert!(
            matches!(
                err,
                DBError::SignupCheckError(SignupCheckError::DatabaseError(
                    diesel::result::Error::DatabaseError(DatabaseErrorKind::CheckViolation, _)
                ))
            ),
            "expected CheckViolation for {invalid_outcome:?}, got {err:?}"
        );
    }

    app_state
        .db
        .delete_user(&user)
        .expect("test user should clean up");
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_signup_checks_email_and_guest_register_save_outcome_and_log_context() {
    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated Postgres");
    let stub = passing_register_stub().await;
    let app_state = Arc::new(
        build_turnstile_test_app_state(database_url, local_check("block", stub.url.clone())).await,
    );
    let project = first_active_project(&app_state);
    let app = login_router(app_state.clone());

    let email = format!("signup-check-email-{}@example.invalid", Uuid::new_v4());
    let token = "signup-check-email-token";
    let (logs, log_guard) = capture_info_logs();
    let email_response = app
        .clone()
        .oneshot(register_request(
            json!({
                "email": email,
                "password": "valid-password-123",
                "client_id": project.client_id,
                "turnstile_token": token,
                "turnstile_client_status": "ok",
            }),
            Some("chat"),
        ))
        .await
        .expect("email register should respond");
    drop(log_guard);
    assert_eq!(email_response.status(), StatusCode::OK);

    let email_user = app_state
        .db
        .get_user_by_email(email.clone(), project.id)
        .expect("email user should exist");
    let email_row = signup_check_by_user_id(&app_state, email_user.uuid)
        .expect("email signup should save a signup_checks row");
    assert_eq!(email_row.outcome, "passed");

    let logged = logs.text();
    let check_line = logged
        .lines()
        .find(|line| line.contains("Turnstile signup verification check completed"))
        .unwrap_or_else(|| panic!("expected check log line in: {logged}"));
    for expected in [
        "route=\"register_email\"",
        "mode=block",
        "outcome=passed",
        "hostname=\"localhost\"",
        "error_codes=",
        "client_status=\"ok\"",
        "client_app=\"chat\"",
    ] {
        assert!(
            check_line.contains(expected),
            "missing {expected} in {check_line}"
        );
    }
    assert!(!logged.contains(&email), "email leaked: {logged}");
    assert!(!logged.contains(token), "token leaked: {logged}");
    assert!(
        !logged.contains(&email_user.uuid.to_string()),
        "user_id leaked: {logged}"
    );

    let guest_response = app
        .oneshot(register_request(
            json!({
                "password": "valid-password-123",
                "client_id": project.client_id,
                "turnstile_token": "signup-check-guest-token",
                "turnstile_client_status": "ok",
            }),
            Some("chat"),
        ))
        .await
        .expect("guest register should respond");
    assert_eq!(guest_response.status(), StatusCode::OK);

    let guest_user = latest_guest_user_in_project(&app_state, project.id);
    let guest_row = signup_check_by_user_id(&app_state, guest_user.uuid)
        .expect("guest signup should save a signup_checks row");
    assert_eq!(guest_row.outcome, "passed");

    app_state
        .db
        .delete_user(&email_user)
        .expect("email test user should clean up");
    app_state
        .db
        .delete_user(&guest_user)
        .expect("guest test user should clean up");
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_signup_checks_watch_records_passed_missing_failed_and_unavailable() {
    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated Postgres");

    let pass_stub = passing_register_stub().await;
    let fail_stub = SiteverifyStub::answering(json!({
        "success": false,
        "error-codes": ["invalid-input-response"]
    }))
    .await;
    let unreachable_url = unreachable_siteverify_url().await;

    let cases = [
        ("passed", pass_stub.url.clone(), Some("valid-token")),
        ("missing", pass_stub.url.clone(), None),
        ("failed", fail_stub.url.clone(), Some("rejected-token")),
        ("unavailable", unreachable_url, Some("any-token")),
    ];

    for (expected_outcome, siteverify_url, token) in cases {
        let app_state = Arc::new(
            build_turnstile_test_app_state(
                database_url.clone(),
                local_check("watch", siteverify_url),
            )
            .await,
        );
        let project = first_active_project(&app_state);
        let app = login_router(app_state.clone());

        let email = format!(
            "watch-{expected_outcome}-{}@example.invalid",
            Uuid::new_v4()
        );
        let mut body = json!({
            "email": email,
            "password": "valid-password-123",
            "client_id": project.client_id,
        });
        if let Some(tok) = token {
            body["turnstile_token"] = json!(tok);
        }

        let response = app
            .oneshot(register_request(body, None))
            .await
            .expect("watch register should respond");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "watch signup for {expected_outcome} must succeed"
        );

        let user = app_state
            .db
            .get_user_by_email(email, project.id)
            .expect("watch user should exist");
        let saved = signup_check_by_user_id(&app_state, user.uuid)
            .unwrap_or_else(|| panic!("expected signup_checks row for {expected_outcome}"));
        assert_eq!(saved.outcome, expected_outcome);

        app_state
            .db
            .delete_user(&user)
            .expect("watch test user should clean up");
    }
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_signup_checks_off_mode_and_block_refusal_write_no_row() {
    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated Postgres");
    let stub = passing_register_stub().await;

    let off_state = Arc::new(
        build_turnstile_test_app_state(database_url.clone(), local_check("off", stub.url.clone()))
            .await,
    );
    let project = first_active_project(&off_state);
    let off_email = format!("signup-check-off-{}@example.invalid", Uuid::new_v4());
    let off_response = login_router(off_state.clone())
        .oneshot(register_request(
            json!({
                "email": off_email,
                "password": "valid-password-123",
                "client_id": project.client_id,
                "turnstile_token": "ignored-in-off-mode",
            }),
            None,
        ))
        .await
        .expect("off register should respond");
    assert_eq!(off_response.status(), StatusCode::OK);

    let off_user = off_state
        .db
        .get_user_by_email(off_email, project.id)
        .expect("off user should exist");
    assert_eq!(
        signup_check_by_user_id(&off_state, off_user.uuid),
        None,
        "off mode must not write a signup_checks row"
    );
    off_state
        .db
        .delete_user(&off_user)
        .expect("off test user should clean up");

    let block_state = Arc::new(
        build_turnstile_test_app_state(database_url, local_check("block", stub.url.clone())).await,
    );
    let rows_before = signup_checks_row_count(&block_state);
    let refused_email = format!("signup-check-refused-{}@example.invalid", Uuid::new_v4());
    let refused_response = login_router(block_state.clone())
        .oneshot(register_request(
            json!({
                "email": refused_email,
                "password": "valid-password-123",
                "client_id": project.client_id,
            }),
            None,
        ))
        .await
        .expect("block register should respond");
    assert_eq!(refused_response.status(), StatusCode::FORBIDDEN);
    assert!(matches!(
        block_state.db.get_user_by_email(refused_email, project.id),
        Err(DBError::UserNotFound)
    ));
    assert_eq!(
        signup_checks_row_count(&block_state),
        rows_before,
        "refused signup must not write a signup_checks row"
    );
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_signup_checks_insert_failure_still_succeeds_and_logs_without_identifiers() {
    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated Postgres");
    let stub = passing_register_stub().await;
    let app_state = Arc::new(
        build_turnstile_test_app_state(database_url, local_check("watch", stub.url.clone())).await,
    );
    let project = first_active_project(&app_state);
    let app = login_router(app_state.clone());

    let mut hidden_table = HiddenSignupChecksTable::hide(&app_state);

    let email = format!(
        "signup-check-missing-table-{}@example.invalid",
        Uuid::new_v4()
    );
    let token = "signup-check-missing-table-token";
    let (logs, log_guard) = capture_info_logs();
    let response = app
        .oneshot(register_request(
            json!({
                "email": email,
                "password": "valid-password-123",
                "client_id": project.client_id,
                "turnstile_token": token,
                "turnstile_client_status": "ok",
            }),
            Some("chat"),
        ))
        .await
        .expect("register must still respond when signup_checks table is missing");
    drop(log_guard);
    hidden_table.restore();

    assert_eq!(
        response.status(),
        StatusCode::OK,
        "signup must succeed even when saving the signup_checks row fails"
    );

    let user = app_state
        .db
        .get_user_by_email(email.clone(), project.id)
        .expect("user should still be created when signup_checks insert fails");

    let logged = logs.text();
    let error_line = logged
        .lines()
        .find(|line| line.contains("Failed to save signup verification outcome"))
        .unwrap_or_else(|| panic!("expected insert failure error line in: {logged}"));
    assert!(error_line.contains("ERROR"), "{error_line}");
    assert!(error_line.contains("outcome=passed"), "{error_line}");

    assert!(
        !logged.contains(&user.uuid.to_string()),
        "user_id leaked into logs: {logged}"
    );
    assert!(!logged.contains(&email), "email leaked into logs: {logged}");
    assert!(!logged.contains(token), "token leaked into logs: {logged}");

    app_state
        .db
        .delete_user(&user)
        .expect("test user should clean up");
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_signup_checks_deleting_user_cascades_row() {
    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated Postgres");
    let stub = passing_register_stub().await;
    let app_state = Arc::new(
        build_turnstile_test_app_state(database_url, local_check("watch", stub.url.clone())).await,
    );
    let project = first_active_project(&app_state);
    let app = login_router(app_state.clone());

    let email = format!("signup-check-cascade-{}@example.invalid", Uuid::new_v4());
    let response = app
        .oneshot(register_request(
            json!({
                "email": email,
                "password": "valid-password-123",
                "client_id": project.client_id,
                "turnstile_token": "cascade-token",
            }),
            None,
        ))
        .await
        .expect("register should respond");
    assert_eq!(response.status(), StatusCode::OK);

    let user = app_state
        .db
        .get_user_by_email(email, project.id)
        .expect("user should exist");
    let saved = signup_check_by_user_id(&app_state, user.uuid)
        .expect("signup_checks row should exist before deletion");
    assert_eq!(saved.outcome, "passed");

    app_state
        .db
        .delete_user(&user)
        .expect("deleting user should succeed");

    assert_eq!(
        signup_check_by_user_id(&app_state, user.uuid),
        None,
        "deleting the user must cascade-delete its signup_checks row"
    );
}
