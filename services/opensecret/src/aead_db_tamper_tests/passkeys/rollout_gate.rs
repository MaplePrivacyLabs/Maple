//! First-enrollment `os-flags` admission gate, pre-fetch drain guard,
//! cumulative deadline, cancellation, commit-ack, and low-lock migration tests.

use super::*;
use crate::db::{
    setup_test_db_with_pool_size, FirstEnrollmentBudgetConfig,
    FIRST_ENROLLMENT_FLAG_LOOKUP_TIMEOUT, FIRST_ENROLLMENT_MAX_PHASE_TIMEOUT,
    FIRST_ENROLLMENT_TOTAL_DEADLINE,
};
use crate::os_flags::PASSKEY_FIRST_ENROLLMENT_FLAG_KEY;
use crate::{ERROR_CODE_HEADER, PASSKEY_FIRST_ENROLLMENT_DISABLED_ERROR_CODE};
use axum::extract::{Path as AxumPath, State as AxumState};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone)]
enum MockFlagBehavior {
    Enabled,
    Disabled,
    MissingFlag,
    ServerError,
    Delay {
        delay: Duration,
        value: bool,
    },
    MismatchedUserUuid,
    BarrierOnce {
        entered_tx: Arc<StdMutex<Option<oneshot::Sender<()>>>>,
        release_rx: Arc<tokio::sync::Mutex<Option<oneshot::Receiver<bool>>>>,
        fallback: Box<MockFlagBehavior>,
    },
}

struct MockOsFlagsServer {
    base_url: String,
    behavior: Arc<StdMutex<MockFlagBehavior>>,
    calls: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl MockOsFlagsServer {
    async fn start(initial: MockFlagBehavior) -> Self {
        let behavior = Arc::new(StdMutex::new(initial));
        let calls = Arc::new(AtomicUsize::new(0));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        #[derive(Clone)]
        struct ServerState {
            behavior: Arc<StdMutex<MockFlagBehavior>>,
            calls: Arc<AtomicUsize>,
        }

        async fn handle_flags(
            AxumPath(user_uuid): AxumPath<Uuid>,
            AxumState(state): AxumState<ServerState>,
        ) -> axum::response::Response {
            state.calls.fetch_add(1, Ordering::SeqCst);
            let current = state.behavior.lock().unwrap().clone();
            match current {
                MockFlagBehavior::Enabled => axum::Json(json!({
                    "user_uuid": user_uuid,
                    "flags": { (PASSKEY_FIRST_ENROLLMENT_FLAG_KEY): true }
                }))
                .into_response(),
                MockFlagBehavior::Disabled => axum::Json(json!({
                    "user_uuid": user_uuid,
                    "flags": { (PASSKEY_FIRST_ENROLLMENT_FLAG_KEY): false }
                }))
                .into_response(),
                MockFlagBehavior::MissingFlag => axum::Json(json!({
                    "user_uuid": user_uuid,
                    "flags": {}
                }))
                .into_response(),
                MockFlagBehavior::ServerError => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                MockFlagBehavior::Delay { delay, value } => {
                    tokio::time::sleep(delay).await;
                    axum::Json(json!({
                        "user_uuid": user_uuid,
                        "flags": { (PASSKEY_FIRST_ENROLLMENT_FLAG_KEY): value }
                    }))
                    .into_response()
                }
                MockFlagBehavior::MismatchedUserUuid => axum::Json(json!({
                    "user_uuid": Uuid::new_v4(),
                    "flags": { (PASSKEY_FIRST_ENROLLMENT_FLAG_KEY): true }
                }))
                .into_response(),
                MockFlagBehavior::BarrierOnce {
                    entered_tx,
                    release_rx,
                    fallback,
                } => {
                    // Replace behavior with fallback so subsequent callers do
                    // not reuse the single-shot barrier.
                    let rx = release_rx.lock().await.take();
                    if let Some(rx) = rx {
                        *state.behavior.lock().unwrap() = (*fallback).clone();
                        if let Some(tx) = entered_tx.lock().unwrap().take() {
                            let _ = tx.send(());
                        }
                        let value = rx.await.unwrap_or(false);
                        axum::Json(json!({
                            "user_uuid": user_uuid,
                            "flags": { (PASSKEY_FIRST_ENROLLMENT_FLAG_KEY): value }
                        }))
                        .into_response()
                    } else {
                        match *fallback {
                            MockFlagBehavior::Enabled => axum::Json(json!({
                                "user_uuid": user_uuid,
                                "flags": { (PASSKEY_FIRST_ENROLLMENT_FLAG_KEY): true }
                            }))
                            .into_response(),
                            _ => axum::Json(json!({
                                "user_uuid": user_uuid,
                                "flags": { (PASSKEY_FIRST_ENROLLMENT_FLAG_KEY): false }
                            }))
                            .into_response(),
                        }
                    }
                }
            }
        }

        let router = Router::new()
            .route("/v1/users/:user_uuid/flags", get(handle_flags))
            .with_state(ServerState {
                behavior: Arc::clone(&behavior),
                calls: Arc::clone(&calls),
            });
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        Self {
            base_url: format!("http://{addr}"),
            behavior,
            calls,
            task,
        }
    }

    fn set_behavior(&self, next: MockFlagBehavior) {
        *self.behavior.lock().unwrap() = next;
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn reset_calls(&self) {
        self.calls.store(0, Ordering::SeqCst);
    }
}

impl Drop for MockOsFlagsServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn build_custom_app_state(
    db: Arc<dyn crate::db::DBConnection + Send + Sync>,
    os_flags_base_url: Option<String>,
    budget: Option<FirstEnrollmentBudgetConfig>,
) -> Arc<AppState> {
    let mut builder = AppStateBuilder::default()
        .app_mode(AppMode::Local)
        .db(db)
        .enclave_key([42u8; 32].to_vec())
        .aws_credential_manager(Arc::new(RwLock::new(None)))
        .openai_api_base("http://localhost:9".to_string())
        .tinfoil_api_base("http://localhost:9".to_string())
        .jwt_secret([24u8; 32].to_vec())
        .os_flags_base_url(os_flags_base_url);
    if let Some(budget) = budget {
        builder = builder.first_enrollment_budget(budget);
    }
    Arc::new(
        builder
            .build()
            .await
            .expect("custom test app state should build"),
    )
}

async fn register_and_login_password_user(
    app_state: &AppState,
    app: &axum::Router,
    client_id: Uuid,
    label: &str,
    session_id: SessionId,
) -> (User, String, &'static str, String) {
    let email = format!("{label}-{}@example.com", Uuid::new_v4());
    let password = test_credential(label);
    let user = app_state
        .register_user(RegisterCredentials {
            name: Some(label.to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id,
        })
        .await
        .expect("user should register");
    let (status, _, body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2",
            json!({
                "email": email,
                "password": password,
                "client_id": client_id,
            }),
            session_id,
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "password login failed: {body}");
    let access_token = body["access_token"].as_str().unwrap().to_owned();
    (user, email, password, access_token)
}

async fn start_first_registration(
    app: &axum::Router,
    access_token: &str,
    password: &str,
    label: &str,
    session_id: SessionId,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({
                "current_password": password,
                "label": label,
            }),
            session_id,
            Some(access_token),
        ),
    )
    .await
}

fn assert_first_enrollment_disabled(
    status: StatusCode,
    headers: &axum::http::HeaderMap,
    body: &Value,
    context: &str,
) {
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{context}: expected 503, got {status} body={body}"
    );
    assert_eq!(
        headers.get(ERROR_CODE_HEADER).and_then(|v| v.to_str().ok()),
        Some(PASSKEY_FIRST_ENROLLMENT_DISABLED_ERROR_CODE),
        "{context}: missing or wrong x-opensecret-error-code header"
    );
}

fn assert_no_passkey_enrolled_and_password_intact(app_state: &AppState, user: &User) {
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(user.uuid)
            .unwrap(),
        0,
        "no passkey row should exist after rejected/rolled-back enrollment"
    );
    assert!(
        app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(
                user.uuid,
                CredentialKind::PasswordPasskey.as_str(),
            )
            .unwrap()
            .is_empty(),
        "no password_passkey wrap should exist"
    );
    assert_eq!(
        app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(user.uuid, CredentialKind::Password.as_str())
            .unwrap()
            .len(),
        1,
        "standalone password wrap must remain intact"
    );
    assert_eq!(
        count_active_user_sessions(app_state, user, Utc::now().timestamp()),
        1,
        "original durable user session must stay active"
    );
}

async fn query_health_in_flight() -> u64 {
    let response = crate::web::health_routes()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/health-check")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    body["in_flight_first_enrollments"].as_u64().unwrap()
}

async fn wait_for_in_flight_count(app_state: &AppState, expected: u64, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if app_state.in_flight_first_enrollments() == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for in_flight_first_enrollments == {expected} (saw {})",
            app_state.in_flight_first_enrollments()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_first_enrollment_gate_fails_closed_and_caches_register_start_while_off() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    // 1. Default AppMode::Local leaves os_flags_client unset and fails closed
    //    on both register/start and register/finish.
    let closed_state = Arc::new(build_local_test_app_state(database_url.clone()).await);
    assert!(closed_state.os_flags().is_none());
    let project = first_active_project(&closed_state);
    let closed_app = crate::application_routes(closed_state.clone());
    let transport = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (user_closed, _, password_closed, token_closed) = register_and_login_password_user(
        &closed_state,
        &closed_app,
        project.client_id,
        "gate-default-closed",
        transport,
    )
    .await;

    let (status, headers, body) = start_first_registration(
        &closed_app,
        &token_closed,
        password_closed,
        "Blocked Key",
        transport,
    )
    .await;
    assert_first_enrollment_disabled(status, &headers, &body, "default Local register/start");
    assert_no_passkey_enrolled_and_password_intact(&closed_state, &user_closed);

    // Even if a challenge existed before os_flags became absent, register/finish
    // must still fail closed with 503 passkey_first_enrollment_disabled.
    let mut temporarily_open = (*closed_state).clone();
    let mock_flags = MockOsFlagsServer::start(MockFlagBehavior::Enabled).await;
    temporarily_open.os_flags_client =
        Some(crate::os_flags::OsFlagsClient::new(mock_flags.base_url.clone(), None).unwrap());
    let open_app = crate::application_routes(Arc::new(temporarily_open));
    let (start_status, _, start_body) = start_first_registration(
        &open_app,
        &token_closed,
        password_closed,
        "Finish Closed Key",
        transport,
    )
    .await;
    assert_eq!(start_status, StatusCode::OK, "start: {start_body}");
    let authn =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let finish_req = build_register_finish_request(&authn, &start_body, transport, &token_closed);
    let (fin_status, fin_headers, fin_body) = send_json(closed_app.clone(), finish_req).await;
    assert_first_enrollment_disabled(
        fin_status,
        &fin_headers,
        &fin_body,
        "missing os_flags_client register/finish",
    );
    assert_no_passkey_enrolled_and_password_intact(&closed_state, &user_closed);
    assert_eq!(closed_state.in_flight_first_enrollments(), 0);

    // Local-only dev override is strictly ignored outside AppMode::Local, both
    // by the env resolver and at runtime on AppState.
    for non_local in [
        AppMode::Prod,
        AppMode::Dev,
        AppMode::Preview,
        AppMode::Custom("staging".to_owned()),
    ] {
        let mut state = (*closed_state).clone();
        state.app_mode = non_local.clone();
        state.local_allow_passkey_first_enrollment = true;
        assert!(
            !state
                .is_passkey_first_enrollment_enabled_short_ttl(user_closed.uuid)
                .await,
            "local override must be ignored in {non_local:?} (short_ttl)"
        );
        assert!(
            !state
                .is_passkey_first_enrollment_enabled_uncached(
                    user_closed.uuid,
                    Duration::from_secs(1),
                )
                .await,
            "local override must be ignored in {non_local:?} (uncached)"
        );
    }

    // 2. Test every fail-closed os-flags response on BOTH register/start and
    //    register/finish: false, missing flag, HTTP 500, timeout, and
    //    mismatched response.user_uuid (never cached).
    let failure_cases: [(&str, MockFlagBehavior); 5] = [
        ("false_flag", MockFlagBehavior::Disabled),
        ("missing_flag", MockFlagBehavior::MissingFlag),
        ("http_500", MockFlagBehavior::ServerError),
        (
            "timeout",
            MockFlagBehavior::Delay {
                delay: Duration::from_secs(3),
                value: true,
            },
        ),
        ("mismatched_user_uuid", MockFlagBehavior::MismatchedUserUuid),
    ];

    for (case_name, failure_mode) in failure_cases {
        let case_server = MockOsFlagsServer::start(failure_mode.clone()).await;
        let case_state = build_custom_app_state(
            setup_test_db(database_url.clone()),
            Some(case_server.base_url.clone()),
            None,
        )
        .await;
        let case_app = crate::application_routes(case_state.clone());
        let case_transport = SessionId::from_bytes(Uuid::new_v4().into_bytes());
        let (case_user, _, case_pw, case_token) = register_and_login_password_user(
            &case_state,
            &case_app,
            project.client_id,
            &format!("gate-{case_name}"),
            case_transport,
        )
        .await;

        // register/start fails closed with 503 + passkey_first_enrollment_disabled.
        let (st, hdrs, body) = start_first_registration(
            &case_app,
            &case_token,
            case_pw,
            "Blocked Start",
            case_transport,
        )
        .await;
        assert_first_enrollment_disabled(st, &hdrs, &body, &format!("{case_name} register/start"));
        assert_no_passkey_enrolled_and_password_intact(&case_state, &case_user);

        // If mismatched_user_uuid, verify it was NOT cached by flipping the
        // mock to Enabled on the SAME client and confirming register/start
        // immediately succeeds.
        if case_name == "mismatched_user_uuid" {
            case_server.set_behavior(MockFlagBehavior::Enabled);
            let (ok_st, _, ok_body) = start_first_registration(
                &case_app,
                &case_token,
                case_pw,
                "Post Mismatch Start",
                case_transport,
            )
            .await;
            assert_eq!(
                ok_st,
                StatusCode::OK,
                "mismatched response must not be cached: {ok_body}"
            );
            // Flip back to MismatchedUserUuid and test register/finish.
            case_server.set_behavior(MockFlagBehavior::MismatchedUserUuid);
            let authn = SoftwareAuthenticator::new(
                SoftwareCurve::P256,
                "localhost",
                "http://localhost:5173",
            );
            let fin_req =
                build_register_finish_request(&authn, &ok_body, case_transport, &case_token);
            let (fin_st, fin_hdrs, fin_body) = send_json(case_app.clone(), fin_req).await;
            assert_first_enrollment_disabled(
                fin_st,
                &fin_hdrs,
                &fin_body,
                "mismatched_user_uuid register/finish",
            );
            assert_no_passkey_enrolled_and_password_intact(&case_state, &case_user);
        } else {
            // Start with a fresh Enabled client sharing the same challenge store
            // so we can isolate register/finish under the failure mode.
            let mut open_clone = (*case_state).clone();
            let helper_open = MockOsFlagsServer::start(MockFlagBehavior::Enabled).await;
            open_clone.os_flags_client = Some(
                crate::os_flags::OsFlagsClient::new(helper_open.base_url.clone(), None).unwrap(),
            );
            let helper_app = crate::application_routes(Arc::new(open_clone));
            let (ok_st, _, ok_body) = start_first_registration(
                &helper_app,
                &case_token,
                case_pw,
                "Finish Failure Mode",
                case_transport,
            )
            .await;
            assert_eq!(ok_st, StatusCode::OK, "helper start: {ok_body}");
            let authn = SoftwareAuthenticator::new(
                SoftwareCurve::P256,
                "localhost",
                "http://localhost:5173",
            );
            let fin_req =
                build_register_finish_request(&authn, &ok_body, case_transport, &case_token);
            let (fin_st, fin_hdrs, fin_body) = send_json(case_app.clone(), fin_req).await;
            assert_first_enrollment_disabled(
                fin_st,
                &fin_hdrs,
                &fin_body,
                &format!("{case_name} register/finish"),
            );
            assert_no_passkey_enrolled_and_password_intact(&case_state, &case_user);
        }
        assert_eq!(case_state.in_flight_first_enrollments(), 0);
        let _ = case_state.db.delete_user(&case_user);
    }

    // 3. Hammering register/start while OFF hits the 30s short_ttl_cache
    //    (mock call count == 1 within 30s).
    let hammer_server = MockOsFlagsServer::start(MockFlagBehavior::Disabled).await;
    let hammer_state = build_custom_app_state(
        setup_test_db(database_url),
        Some(hammer_server.base_url.clone()),
        None,
    )
    .await;
    let hammer_app = crate::application_routes(hammer_state.clone());
    let hammer_transport = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (hammer_user, _, hammer_pw, hammer_token) = register_and_login_password_user(
        &hammer_state,
        &hammer_app,
        project.client_id,
        "gate-hammer-cache",
        hammer_transport,
    )
    .await;
    hammer_server.reset_calls();
    for attempt in 0..5 {
        let (st, hdrs, body) = start_first_registration(
            &hammer_app,
            &hammer_token,
            hammer_pw,
            "Hammer Key",
            hammer_transport,
        )
        .await;
        assert_first_enrollment_disabled(st, &hdrs, &body, &format!("hammer attempt {attempt}"));
    }
    assert_eq!(
        hammer_server.calls(),
        1,
        "hammering register/start while OFF must reuse the 30s short-TTL cache"
    );

    let _ = hammer_state.db.delete_user(&hammer_user);
    let _ = closed_state.db.delete_user(&user_closed);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_already_enrolled_account_retains_full_lifecycle_while_first_enrollment_closed() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let flags = MockOsFlagsServer::start(MockFlagBehavior::Enabled).await;
    let app_state = build_custom_app_state(
        setup_test_db(database_url),
        Some(flags.base_url.clone()),
        None,
    )
    .await;
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());

    // Enroll Key 1 while first enrollment is open.
    let session = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let enrolled = register_enrolled_passkey_account(
        &app_state,
        &app,
        project.client_id,
        "enrolled-while-closed",
        session,
    )
    .await;
    let key1_id = app_state
        .db
        .get_user_passkeys_for_user(enrolled.user.uuid)
        .unwrap()[0]
        .id;

    // Enroll a recovery code while open so we can verify recovery while closed.
    let (su_start_st, _, su_start) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/start",
            json!({ "action": "recovery_enroll", "current_password": enrolled.password }),
            session,
            Some(&enrolled.access_token),
        ),
    )
    .await;
    assert_eq!(su_start_st, StatusCode::OK, "{su_start}");
    let su_cred = enrolled.authenticator.assertion_response_json(
        su_start["public_key_options"]["challenge"]
            .as_str()
            .unwrap(),
        Some(enrolled.user.uuid.as_bytes()),
    );
    let (su_fin_st, _, su_fin) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/finish",
            json!({
                "challenge_id": su_start["challenge_id"].as_str().unwrap(),
                "credential": su_cred,
            }),
            session,
            Some(&enrolled.access_token),
        ),
    )
    .await;
    assert_eq!(su_fin_st, StatusCode::OK, "{su_fin}");
    let (rec_st, _, rec_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/recovery-code/enroll",
            json!({
                "current_password": enrolled.password,
                "step_up_token": su_fin["step_up_token"].as_str().unwrap(),
            }),
            session,
            Some(&enrolled.access_token),
        ),
    )
    .await;
    assert_eq!(rec_st, StatusCode::OK, "{rec_body}");
    let recovery_code = rec_body["recovery_code"].as_str().unwrap().to_owned();

    // Now close first passkey enrollment completely.
    flags.set_behavior(MockFlagBehavior::Disabled);

    // 1. Passkey login succeeds while closed.
    let login_session = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (l_start_st, l_start) =
        start_passkey_login(&app, &enrolled, project.client_id, login_session).await;
    assert_eq!(l_start_st, StatusCode::OK, "{l_start}");
    let l_cred = enrolled.authenticator.assertion_response_json(
        l_start["public_key_options"]["challenge"].as_str().unwrap(),
        Some(enrolled.user.uuid.as_bytes()),
    );
    let (l_fin_st, l_fin) = finish_passkey_login(
        &app,
        l_start["challenge_id"].as_str().unwrap(),
        l_cred,
        login_session,
    )
    .await;
    assert_eq!(l_fin_st, StatusCode::OK, "{l_fin}");
    let active_token = l_fin["access_token"].as_str().unwrap().to_owned();

    // 2. Step-up + 2nd-key registration succeed while closed.
    let (su2_st, _, su2_start) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/start",
            json!({ "action": "register_passkey", "current_password": enrolled.password }),
            login_session,
            Some(&active_token),
        ),
    )
    .await;
    assert_eq!(su2_st, StatusCode::OK, "{su2_start}");
    let su2_cred = enrolled.authenticator.assertion_response_json(
        su2_start["public_key_options"]["challenge"]
            .as_str()
            .unwrap(),
        Some(enrolled.user.uuid.as_bytes()),
    );
    let (su2_fin_st, _, su2_fin) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/finish",
            json!({
                "challenge_id": su2_start["challenge_id"].as_str().unwrap(),
                "credential": su2_cred,
            }),
            login_session,
            Some(&active_token),
        ),
    )
    .await;
    assert_eq!(su2_fin_st, StatusCode::OK, "{su2_fin}");

    let (reg2_start_st, _, reg2_start) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({
                "step_up_token": su2_fin["step_up_token"].as_str().unwrap(),
                "label": "Backup Key",
            }),
            login_session,
            Some(&active_token),
        ),
    )
    .await;
    assert_eq!(reg2_start_st, StatusCode::OK, "{reg2_start}");
    let key2_authn =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let reg2_finish =
        build_register_finish_request(&key2_authn, &reg2_start, login_session, &active_token);
    let (reg2_fin_st, _, reg2_fin) = send_json(app.clone(), reg2_finish).await;
    assert_eq!(reg2_fin_st, StatusCode::OK, "{reg2_fin}");
    let key2_id = Uuid::parse_str(reg2_fin["passkey"]["id"].as_str().unwrap()).unwrap();

    // 3. Rename & delete succeed while closed.
    let (ren_st, _, ren_body) = send_json(
        app.clone(),
        v2_request(
            "PATCH",
            &format!("/protected/passkeys/{key1_id}"),
            json!({ "label": "Primary Renamed" }),
            login_session,
            Some(&active_token),
        ),
    )
    .await;
    assert_eq!(ren_st, StatusCode::OK, "{ren_body}");

    let (del_su_st, _, del_su_start) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/start",
            json!({ "action": "delete_passkey", "current_password": enrolled.password }),
            login_session,
            Some(&active_token),
        ),
    )
    .await;
    assert_eq!(del_su_st, StatusCode::OK, "{del_su_start}");
    let del_su_cred = enrolled.authenticator.assertion_response_json(
        del_su_start["public_key_options"]["challenge"]
            .as_str()
            .unwrap(),
        Some(enrolled.user.uuid.as_bytes()),
    );
    let (del_su_fin_st, _, del_su_fin) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/protected/passkeys/step-up/finish",
            json!({
                "challenge_id": del_su_start["challenge_id"].as_str().unwrap(),
                "credential": del_su_cred,
            }),
            login_session,
            Some(&active_token),
        ),
    )
    .await;
    assert_eq!(del_su_fin_st, StatusCode::OK, "{del_su_fin}");
    let (del_st, _, del_body) = send_json(
        app.clone(),
        v2_request(
            "DELETE",
            &format!("/protected/passkeys/{key2_id}"),
            json!({ "step_up_token": del_su_fin["step_up_token"].as_str().unwrap() }),
            login_session,
            Some(&active_token),
        ),
    )
    .await;
    assert_eq!(del_st, StatusCode::OK, "{del_body}");

    // 4. Recovery (`recover_passkeys`) succeeds while first enrollment is closed.
    let reset_code = "ABCD1234";
    let reset_secret = "rollout-gate-recovery-secret";
    let reset_code_mac = password_reset_code_mac(
        &app_state.enclave_key,
        enrolled.user.project_id,
        enrolled.user.uuid,
        reset_code,
    )
    .unwrap();
    app_state
        .db
        .create_password_reset_request(NewPasswordResetRequest::new(
            enrolled.user.uuid,
            generate_reset_hash(reset_secret.to_owned()),
            reset_code_mac.to_vec(),
            1,
        ))
        .unwrap();
    let new_password = test_credential("post-recovery-while-closed");
    let (reset_st, _, reset_body) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/password-reset/v2/complete",
            json!({
                "proof": {
                    "email": enrolled.email,
                    "alphanumeric_code": reset_code,
                    "plaintext_secret": reset_secret,
                    "client_id": project.client_id,
                },
                "new_password": new_password,
                "mode": {
                    "recover_passkeys": { "recovery_code": recovery_code }
                },
                "allow_tokenless_completion": true
            }),
            SessionId::from_bytes(Uuid::new_v4().into_bytes()),
            None,
        ),
    )
    .await;
    assert_eq!(reset_st, StatusCode::OK, "recovery failed: {reset_body}");
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(enrolled.user.uuid)
            .unwrap(),
        0
    );

    // 5. Now that the account is password-only again, re-enrolling a first key
    //    is blocked: even if register/start sees the 30s cached `true` from the
    //    initial enrollment, uncached register/finish rejects with 503
    //    passkey_first_enrollment_disabled, and a fresh client rejects at
    //    register/start too.
    let post_rec_session = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (pw_login_st, _, pw_login) = send_json(
        app.clone(),
        v2_request(
            "POST",
            "/login/v2",
            json!({
                "email": enrolled.email,
                "password": new_password,
                "client_id": project.client_id,
            }),
            post_rec_session,
            None,
        ),
    )
    .await;
    assert_eq!(pw_login_st, StatusCode::OK, "{pw_login}");
    let pw_token = pw_login["access_token"].as_str().unwrap();
    let (re_st, _, re_body) = start_first_registration(
        &app,
        pw_token,
        new_password,
        "Blocked Re-Enroll",
        post_rec_session,
    )
    .await;
    assert_eq!(
        re_st,
        StatusCode::OK,
        "register/start within 30s short-TTL window still hits cached true: {re_body}"
    );
    let re_authn =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let re_fin_req = build_register_finish_request(&re_authn, &re_body, post_rec_session, pw_token);
    let (re_fin_st, re_fin_hdrs, re_fin_body) = send_json(app.clone(), re_fin_req).await;
    assert_first_enrollment_disabled(
        re_fin_st,
        &re_fin_hdrs,
        &re_fin_body,
        "post-recovery uncached register/finish while closed",
    );
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(enrolled.user.uuid)
            .unwrap(),
        0
    );

    // On a fresh client (uncached short_ttl_cache), register/start itself
    // rejects immediately with 503 passkey_first_enrollment_disabled.
    let mut fresh_flags_state = (*app_state).clone();
    fresh_flags_state.os_flags_client =
        Some(crate::os_flags::OsFlagsClient::new(flags.base_url.clone(), None).unwrap());
    let fresh_app = crate::application_routes(Arc::new(fresh_flags_state));
    let (fresh_st, fresh_hdrs, fresh_body) = start_first_registration(
        &fresh_app,
        pw_token,
        new_password,
        "Blocked Fresh Start",
        post_rec_session,
    )
    .await;
    assert_first_enrollment_disabled(
        fresh_st,
        &fresh_hdrs,
        &fresh_body,
        "post-recovery register/start on fresh client while closed",
    );

    let _ = app_state.db.delete_user(&enrolled.user);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_first_enrollment_drain_guard_covers_delayed_true_after_flag_flip() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let flags = MockOsFlagsServer::start(MockFlagBehavior::Enabled).await;
    let app_state = build_custom_app_state(
        setup_test_db(database_url),
        Some(flags.base_url.clone()),
        None,
    )
    .await;
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let session = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (user, _, password, token) = register_and_login_password_user(
        &app_state,
        &app,
        project.client_id,
        "drain-delayed-true",
        session,
    )
    .await;

    let (start_st, _, start_body) =
        start_first_registration(&app, &token, password, "Delayed True Key", session).await;
    assert_eq!(start_st, StatusCode::OK, "{start_body}");

    let (entered_tx, entered_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    flags.set_behavior(MockFlagBehavior::BarrierOnce {
        entered_tx: Arc::new(StdMutex::new(Some(entered_tx))),
        release_rx: Arc::new(tokio::sync::Mutex::new(Some(release_rx))),
        fallback: Box::new(MockFlagBehavior::Disabled),
    });

    let authn =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let finish_req = build_register_finish_request(&authn, &start_body, session, &token);
    let app_clone = app.clone();
    let finish_task = tokio::spawn(async move { send_json(app_clone, finish_req).await });

    // Wait until register/finish is inside the uncached os-flags HTTP lookup.
    tokio::time::timeout(Duration::from_secs(5), entered_rx)
        .await
        .expect("register/finish should enter os-flags lookup")
        .expect("entered_tx should fire");

    // Pre-fetch drain guard MUST already be > 0 before the lookup returns, and
    // must be visible on /health-check.
    assert_eq!(
        app_state.in_flight_first_enrollments(),
        1,
        "drain guard must increment before get_bool_flag_uncached returns"
    );
    assert_eq!(query_health_in_flight().await, 1);

    // Operator has already flipped future lookups to false (via fallback); now
    // let this in-flight lookup return delayed `true`.
    release_tx.send(true).unwrap();

    let (fin_st, _, fin_body) = finish_task.await.unwrap();
    assert_eq!(fin_st, StatusCode::OK, "delayed true commit: {fin_body}");
    assert_eq!(app_state.in_flight_first_enrollments(), 0);
    assert_eq!(query_health_in_flight().await, 0);
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(user.uuid)
            .unwrap(),
        1
    );

    // A second user attempting first enrollment now observes the flipped false flag.
    let session2 = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (user2, _, password2, token2) = register_and_login_password_user(
        &app_state,
        &app,
        project.client_id,
        "drain-after-flip",
        session2,
    )
    .await;
    let (st2, hdrs2, body2) =
        start_first_registration(&app, &token2, password2, "Post Flip Key", session2).await;
    assert_first_enrollment_disabled(st2, &hdrs2, &body2, "post-flip register/start");

    let _ = app_state.db.delete_user(&user);
    let _ = app_state.db.delete_user(&user2);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_first_enrollment_drain_guard_and_lock_timeout_under_users_for_update_barrier() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let flags = MockOsFlagsServer::start(MockFlagBehavior::Enabled).await;

    // Subcase 1: barrier released within budget -> commits and drains cleanly.
    let app_state = build_custom_app_state(
        setup_test_db(database_url.clone()),
        Some(flags.base_url.clone()),
        None,
    )
    .await;
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let session = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (user, _, password, token) = register_and_login_password_user(
        &app_state,
        &app,
        project.client_id,
        "drain-lock-release",
        session,
    )
    .await;

    let (start_st, _, start_body) =
        start_first_registration(&app, &token, password, "Lock Release Key", session).await;
    assert_eq!(start_st, StatusCode::OK, "{start_body}");

    let (mut barrier_conn, barrier_pid) = open_user_lock_barrier(&database_url, user.uuid);
    let authn =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let finish_req = build_register_finish_request(&authn, &start_body, session, &token);
    let app_clone = app.clone();
    let finish_task = tokio::spawn(async move { send_json(app_clone, finish_req).await });

    let mut observer = diesel::PgConnection::establish(&database_url).unwrap();
    wait_for_lock_waiter(&mut observer, barrier_pid);
    assert_eq!(
        app_state.in_flight_first_enrollments(),
        1,
        "drain guard must stay > 0 while blocked on users FOR UPDATE"
    );

    barrier_conn.batch_execute("COMMIT").unwrap();
    let (fin_st, _, fin_body) = finish_task.await.unwrap();
    assert_eq!(fin_st, StatusCode::OK, "{fin_body}");
    assert_eq!(app_state.in_flight_first_enrollments(), 0);
    let _ = app_state.db.delete_user(&user);

    // Subcase 2: barrier held past a short budget -> PostgreSQL SET LOCAL
    // lock_timeout fires, rolls back cleanly, and drains to 0 only after rollback.
    let short_budget = FirstEnrollmentBudgetConfig {
        total_deadline: Duration::from_millis(300),
        max_phase_timeout: Duration::from_millis(250),
        flag_lookup_timeout: Duration::from_millis(250),
        clock: Arc::new(Instant::now),
    };
    let bounded_state = build_custom_app_state(
        setup_test_db(database_url.clone()),
        Some(flags.base_url.clone()),
        Some(short_budget),
    )
    .await;
    let bounded_app = crate::application_routes(bounded_state.clone());
    let session2 = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (user2, _, password2, token2) = register_and_login_password_user(
        &bounded_state,
        &bounded_app,
        project.client_id,
        "drain-lock-timeout",
        session2,
    )
    .await;

    let (start_st2, _, start_body2) = start_first_registration(
        &bounded_app,
        &token2,
        password2,
        "Lock Timeout Key",
        session2,
    )
    .await;
    assert_eq!(start_st2, StatusCode::OK, "{start_body2}");

    let (mut barrier_conn2, barrier_pid2) = open_user_lock_barrier(&database_url, user2.uuid);
    let authn2 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let finish_req2 = build_register_finish_request(&authn2, &start_body2, session2, &token2);
    let bounded_clone = bounded_app.clone();
    let started = Instant::now();
    let finish_task2 = tokio::spawn(async move { send_json(bounded_clone, finish_req2).await });

    wait_for_lock_waiter(&mut observer, barrier_pid2);
    assert_eq!(bounded_state.in_flight_first_enrollments(), 1);

    let (fin_st2, fin_hdrs2, fin_body2) = finish_task2.await.unwrap();
    let elapsed = started.elapsed();
    barrier_conn2.batch_execute("COMMIT").unwrap();

    assert_eq!(
        fin_st2,
        StatusCode::SERVICE_UNAVAILABLE,
        "lock timeout must return 503, got {fin_st2} {fin_body2}"
    );
    assert!(
        fin_hdrs2.get(ERROR_CODE_HEADER).is_none(),
        "DB lock timeout must stay distinct from passkey_first_enrollment_disabled"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "SET LOCAL lock_timeout must fire within budget, took {elapsed:?}"
    );
    assert_eq!(bounded_state.in_flight_first_enrollments(), 0);
    assert_no_passkey_enrolled_and_password_intact(&bounded_state, &user2);
    let _ = bounded_state.db.delete_user(&user2);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_first_enrollment_pool_exhaustion_uses_bounded_checkout_timeout() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    // Pin the production budget defaults explicitly so checkout stays <= 5s
    // (never the 30s r2d2 pool default).
    assert_eq!(FIRST_ENROLLMENT_TOTAL_DEADLINE, Duration::from_secs(10));
    assert_eq!(FIRST_ENROLLMENT_MAX_PHASE_TIMEOUT, Duration::from_secs(5));
    assert_eq!(FIRST_ENROLLMENT_FLAG_LOOKUP_TIMEOUT, Duration::from_secs(2));

    let flags = MockOsFlagsServer::start(MockFlagBehavior::Enabled).await;
    // Pool has max_size = 1 and the real 30s default connection_timeout.
    let small_db = setup_test_db_with_pool_size(database_url, 1, Duration::from_secs(30));
    let budget = FirstEnrollmentBudgetConfig {
        total_deadline: Duration::from_secs(2),
        max_phase_timeout: Duration::from_millis(300),
        flag_lookup_timeout: Duration::from_secs(1),
        clock: Arc::new(Instant::now),
    };
    let app_state =
        build_custom_app_state(small_db, Some(flags.base_url.clone()), Some(budget)).await;
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let session = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (user, _, password, token) = register_and_login_password_user(
        &app_state,
        &app,
        project.client_id,
        "drain-pool-exhaustion",
        session,
    )
    .await;

    let (start_st, _, start_body) =
        start_first_registration(&app, &token, password, "Pool Exhausted Key", session).await;
    assert_eq!(start_st, StatusCode::OK, "{start_body}");

    // Hold the single connection checked out after register/finish's read-only
    // pre-check would normally run? Wait: register/finish reads the fresh user
    // before entering spawn_blocking, so use a mock os-flags barrier to hold
    // checkout saturation right before pool checkout!
    let (entered_tx, entered_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    flags.set_behavior(MockFlagBehavior::BarrierOnce {
        entered_tx: Arc::new(StdMutex::new(Some(entered_tx))),
        release_rx: Arc::new(tokio::sync::Mutex::new(Some(release_rx))),
        fallback: Box::new(MockFlagBehavior::Enabled),
    });

    let authn =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let finish_req = build_register_finish_request(&authn, &start_body, session, &token);
    let app_clone = app.clone();
    let finish_task = tokio::spawn(async move { send_json(app_clone, finish_req).await });

    tokio::time::timeout(Duration::from_secs(5), entered_rx)
        .await
        .expect("register/finish should enter os-flags lookup")
        .unwrap();

    // Saturate the 1-connection pool while register/finish is paused before
    // DB checkout.
    let held_conn = app_state.db.get_pool().get().unwrap();
    let checkout_started = Instant::now();
    release_tx.send(true).unwrap();

    // While waiting on pool checkout, drain guard remains > 0.
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(app_state.in_flight_first_enrollments(), 1);

    let (fin_st, fin_hdrs, fin_body) = finish_task.await.unwrap();
    let checkout_elapsed = checkout_started.elapsed();
    drop(held_conn);

    assert_eq!(
        fin_st,
        StatusCode::SERVICE_UNAVAILABLE,
        "pool checkout timeout must return 503: {fin_body}"
    );
    assert!(fin_hdrs.get(ERROR_CODE_HEADER).is_none());
    assert!(
        checkout_elapsed >= Duration::from_millis(200) && checkout_elapsed < Duration::from_secs(3),
        "checkout must use bounded get_timeout (300ms), not the 30s pool default; took {checkout_elapsed:?}"
    );
    assert_eq!(app_state.in_flight_first_enrollments(), 0);
    assert_no_passkey_enrolled_and_password_intact(&app_state, &user);

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_first_enrollment_cumulative_multi_statement_budget_rolls_back() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let flags = MockOsFlagsServer::start(MockFlagBehavior::Enabled).await;

    // Subcase 1: injected monotonic clock at exact production defaults
    // (10s total, 5s max phase, 2s lookup). Every individual step advances
    // by 1.8s (< 5s), so Phase 3 deletes the standalone password wrap at
    // t=9.0s and Phase 4 hits t=10.8s > 10s, triggering rollback.
    let origin = Instant::now();
    let clock_ticks = Arc::new(AtomicUsize::new(0));
    let ticks_for_clock = Arc::clone(&clock_ticks);
    let stepped_budget = FirstEnrollmentBudgetConfig {
        total_deadline: FIRST_ENROLLMENT_TOTAL_DEADLINE,
        max_phase_timeout: FIRST_ENROLLMENT_MAX_PHASE_TIMEOUT,
        flag_lookup_timeout: FIRST_ENROLLMENT_FLAG_LOOKUP_TIMEOUT,
        clock: Arc::new(move || {
            let tick = ticks_for_clock.fetch_add(1, Ordering::SeqCst) as u64;
            origin + Duration::from_millis(tick * 1_800)
        }),
    };
    let app_state = build_custom_app_state(
        setup_test_db(database_url.clone()),
        Some(flags.base_url.clone()),
        Some(stepped_budget),
    )
    .await;
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let session = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (user, _, password, token) = register_and_login_password_user(
        &app_state,
        &app,
        project.client_id,
        "cumulative-clock",
        session,
    )
    .await;

    let (start_st, _, start_body) =
        start_first_registration(&app, &token, password, "Cumulative Key", session).await;
    assert_eq!(start_st, StatusCode::OK, "{start_body}");

    let authn =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let finish_req = build_register_finish_request(&authn, &start_body, session, &token);
    let (fin_st, fin_hdrs, fin_body) = send_json(app.clone(), finish_req).await;

    assert_eq!(
        fin_st,
        StatusCode::SERVICE_UNAVAILABLE,
        "cumulative budget exhaustion must roll back and return 503: {fin_body}"
    );
    assert!(fin_hdrs.get(ERROR_CODE_HEADER).is_none());
    assert_eq!(
        clock_ticks.load(Ordering::SeqCst),
        7,
        "expected budget to execute through Phase 3 delete and exhaust on Phase 4"
    );
    assert_eq!(app_state.in_flight_first_enrollments(), 0);
    assert_no_passkey_enrolled_and_password_intact(&app_state, &user);
    let _ = app_state.db.delete_user(&user);

    // Subcase 2: real-time short budget where two individually allowed steps
    // (260ms flag lookup + 300ms users FOR UPDATE wait, each < 350ms phase cap)
    // exceed the 450ms cumulative budget and PostgreSQL cancels the wait.
    let delayed_flags = MockOsFlagsServer::start(MockFlagBehavior::Enabled).await;
    let real_budget = FirstEnrollmentBudgetConfig {
        total_deadline: Duration::from_millis(450),
        max_phase_timeout: Duration::from_millis(350),
        flag_lookup_timeout: Duration::from_millis(350),
        clock: Arc::new(Instant::now),
    };
    let rt_state = build_custom_app_state(
        setup_test_db(database_url.clone()),
        Some(delayed_flags.base_url.clone()),
        Some(real_budget),
    )
    .await;
    let rt_app = crate::application_routes(rt_state.clone());
    let session2 = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (user2, _, password2, token2) = register_and_login_password_user(
        &rt_state,
        &rt_app,
        project.client_id,
        "cumulative-realtime",
        session2,
    )
    .await;

    let (start_st2, _, start_body2) =
        start_first_registration(&rt_app, &token2, password2, "Cumulative RT Key", session2).await;
    assert_eq!(start_st2, StatusCode::OK, "{start_body2}");

    delayed_flags.set_behavior(MockFlagBehavior::Delay {
        delay: Duration::from_millis(260),
        value: true,
    });
    let (mut barrier_conn, barrier_pid) = open_user_lock_barrier(&database_url, user2.uuid);
    let authn2 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let finish_req2 = build_register_finish_request(&authn2, &start_body2, session2, &token2);
    let rt_clone = rt_app.clone();
    let rt_task = tokio::spawn(async move { send_json(rt_clone, finish_req2).await });

    let mut observer = diesel::PgConnection::establish(&database_url).unwrap();
    wait_for_lock_waiter(&mut observer, barrier_pid);
    // Hold the lock for 300ms (< 350ms max_phase_timeout) so only the shrunk
    // remaining budget (~190ms) cancels the lock wait.
    tokio::time::sleep(Duration::from_millis(300)).await;
    barrier_conn.batch_execute("COMMIT").unwrap();

    let (fin_st2, _, fin_body2) = rt_task.await.unwrap();
    assert_eq!(
        fin_st2,
        StatusCode::SERVICE_UNAVAILABLE,
        "shrunk remaining lock_timeout must cancel wait when cumulative budget expires: {fin_body2}"
    );
    assert_eq!(rt_state.in_flight_first_enrollments(), 0);
    assert_no_passkey_enrolled_and_password_intact(&rt_state, &user2);
    let _ = rt_state.db.delete_user(&user2);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_first_enrollment_dropped_client_request_keeps_drain_guard_until_db_finishes() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let flags = MockOsFlagsServer::start(MockFlagBehavior::Enabled).await;
    let app_state = build_custom_app_state(
        setup_test_db(database_url.clone()),
        Some(flags.base_url.clone()),
        None,
    )
    .await;
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let session = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (user, _, password, token) = register_and_login_password_user(
        &app_state,
        &app,
        project.client_id,
        "drain-client-cancel",
        session,
    )
    .await;

    let (start_st, _, start_body) =
        start_first_registration(&app, &token, password, "Cancel Key", session).await;
    assert_eq!(start_st, StatusCode::OK, "{start_body}");

    let (mut barrier_conn, barrier_pid) = open_user_lock_barrier(&database_url, user.uuid);
    let authn =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let finish_req = build_register_finish_request(&authn, &start_body, session, &token);
    let app_clone = app.clone();
    let finish_task = tokio::spawn(async move { send_json(app_clone, finish_req).await });

    let mut observer = diesel::PgConnection::establish(&database_url).unwrap();
    wait_for_lock_waiter(&mut observer, barrier_pid);
    assert_eq!(app_state.in_flight_first_enrollments(), 1);

    // Simulate HTTP client disconnect / request cancellation while the
    // blocking DB transaction is still waiting on users FOR UPDATE.
    finish_task.abort();
    let _ = finish_task.await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        app_state.in_flight_first_enrollments(),
        1,
        "drain guard must stay > 0 after client cancellation until Postgres commits or rolls back"
    );

    // Release the barrier; the detached blocking DB task finishes and drops the guard.
    barrier_conn.batch_execute("COMMIT").unwrap();
    wait_for_in_flight_count(&app_state, 0, Duration::from_secs(5)).await;
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(user.uuid)
            .unwrap(),
        1
    );

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_first_enrollment_pre_commit_deadline_exhaustion_rolls_back_cleanly() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let flags = MockOsFlagsServer::start(MockFlagBehavior::Enabled).await;
    let origin = Instant::now();
    let clock_ticks = Arc::new(AtomicUsize::new(0));
    let ticks_for_clock = Arc::clone(&clock_ticks);

    // Calls 0..=8 cover budget start, flag lookup, pool checkout, and all 6
    // SQL phases (finishing the final replacement-session insert at t=8.0s < 10s).
    // Call 9 is the final pre-COMMIT check, where elapsed time reaches 10.1s.
    let pre_commit_budget = FirstEnrollmentBudgetConfig {
        total_deadline: FIRST_ENROLLMENT_TOTAL_DEADLINE,
        max_phase_timeout: FIRST_ENROLLMENT_MAX_PHASE_TIMEOUT,
        flag_lookup_timeout: FIRST_ENROLLMENT_FLAG_LOOKUP_TIMEOUT,
        clock: Arc::new(move || {
            let tick = ticks_for_clock.fetch_add(1, Ordering::SeqCst);
            if tick < 9 {
                origin + Duration::from_secs(tick as u64)
            } else {
                origin + Duration::from_millis(10_100)
            }
        }),
    };

    let app_state = build_custom_app_state(
        setup_test_db(database_url),
        Some(flags.base_url.clone()),
        Some(pre_commit_budget),
    )
    .await;
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());
    let session = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (user, _, password, token) = register_and_login_password_user(
        &app_state,
        &app,
        project.client_id,
        "pre-commit-expiry",
        session,
    )
    .await;

    let (start_st, _, start_body) =
        start_first_registration(&app, &token, password, "Pre-Commit Key", session).await;
    assert_eq!(start_st, StatusCode::OK, "{start_body}");

    let authn =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let finish_req = build_register_finish_request(&authn, &start_body, session, &token);
    let (fin_st, fin_hdrs, fin_body) = send_json(app.clone(), finish_req).await;

    assert_eq!(
        fin_st,
        StatusCode::SERVICE_UNAVAILABLE,
        "pre-COMMIT budget exhaustion must roll back and return 503: {fin_body}"
    );
    assert!(fin_hdrs.get(ERROR_CODE_HEADER).is_none());
    assert_eq!(
        clock_ticks.load(Ordering::SeqCst),
        10,
        "all writes must run before deadline and fail specifically at the pre-COMMIT check"
    );
    assert_eq!(app_state.in_flight_first_enrollments(), 0);
    assert_no_passkey_enrolled_and_password_intact(&app_state, &user);
    assert!(
        app_state
            .db
            .get_user_by_uuid(user.uuid)
            .unwrap()
            .legacy_tokens_revoked_before
            .is_none(),
        "legacy token revocation cutoff must roll back with the aborted COMMIT"
    );

    let _ = app_state.db.delete_user(&user);
}

#[derive(Debug, Clone, Copy)]
enum CommitAckAction {
    DeliverAck,
    DropConnection,
}

struct CommitAckTrap {
    dispatched_tx: StdMutex<Option<oneshot::Sender<()>>>,
    release_rx: tokio::sync::Mutex<Option<oneshot::Receiver<CommitAckAction>>>,
}

struct CommitAckDelayProxy {
    proxied_database_url: String,
    trap: Arc<StdMutex<Option<Arc<CommitAckTrap>>>>,
    task: tokio::task::JoinHandle<()>,
}

impl CommitAckDelayProxy {
    async fn start(database_url: &str) -> Self {
        let mut parsed = url::Url::parse(database_url).expect("database URL must parse");
        let upstream_host = parsed.host_str().expect("database host").to_owned();
        let upstream_port = parsed.port().unwrap_or(5432);
        let upstream_addr = format!("{upstream_host}:{upstream_port}");

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        parsed.set_host(Some("127.0.0.1")).unwrap();
        parsed.set_port(Some(proxy_addr.port())).unwrap();
        let proxied_database_url = parsed.to_string();

        let trap: Arc<StdMutex<Option<Arc<CommitAckTrap>>>> = Arc::new(StdMutex::new(None));
        let trap_for_accept = Arc::clone(&trap);

        let task = tokio::spawn(async move {
            while let Ok((client_stream, _)) = listener.accept().await {
                let upstream_addr = upstream_addr.clone();
                let trap = Arc::clone(&trap_for_accept);
                tokio::spawn(async move {
                    let Ok(upstream_stream) = TcpStream::connect(&upstream_addr).await else {
                        return;
                    };
                    let _ = client_stream.set_nodelay(true);
                    let _ = upstream_stream.set_nodelay(true);
                    let _ = proxy_postgres_connection(client_stream, upstream_stream, trap).await;
                });
            }
        });

        Self {
            proxied_database_url,
            trap,
            task,
        }
    }

    fn arm_commit_trap(&self) -> (oneshot::Receiver<()>, oneshot::Sender<CommitAckAction>) {
        let (dispatched_tx, dispatched_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        *self.trap.lock().unwrap() = Some(Arc::new(CommitAckTrap {
            dispatched_tx: StdMutex::new(Some(dispatched_tx)),
            release_rx: tokio::sync::Mutex::new(Some(release_rx)),
        }));
        (dispatched_rx, release_tx)
    }
}

impl Drop for CommitAckDelayProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn proxy_postgres_connection(
    mut client: TcpStream,
    mut upstream: TcpStream,
    trap: Arc<StdMutex<Option<Arc<CommitAckTrap>>>>,
) -> std::io::Result<()> {
    // Handle optional PostgreSQL SSLRequest (80877103) and GSSENCRequest
    // (80877104) followed by StartupMessage before framed v3 messages begin.
    const SSL_REQUEST_CODE: [u8; 4] = 80877103u32.to_be_bytes();
    const GSSENC_REQUEST_CODE: [u8; 4] = 80877104u32.to_be_bytes();
    loop {
        let mut len_buf = [0u8; 4];
        client.read_exact(&mut len_buf).await?;
        let len = u32::from_be_bytes(len_buf) as usize;
        if !(4..=1024 * 1024).contains(&len) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid postgres startup frame length",
            ));
        }
        let mut body = vec![0u8; len - 4];
        client.read_exact(&mut body).await?;
        upstream.write_all(&len_buf).await?;
        upstream.write_all(&body).await?;
        upstream.flush().await?;

        if len == 8 && (body == SSL_REQUEST_CODE || body == GSSENC_REQUEST_CODE) {
            let mut reply = [0u8; 1];
            upstream.read_exact(&mut reply).await?;
            client.write_all(&reply).await?;
            client.flush().await?;
            continue;
        }
        break;
    }

    let (mut client_read, mut client_write) = client.into_split();
    let (mut upstream_read, mut upstream_write) = upstream.into_split();
    let active_trap: Arc<StdMutex<Option<Arc<CommitAckTrap>>>> = Arc::new(StdMutex::new(None));
    let hold_replies = Arc::new(AtomicBool::new(false));
    let trap_armed_notify = Arc::new(tokio::sync::Notify::new());

    let hold_for_server = Arc::clone(&hold_replies);
    let active_for_server = Arc::clone(&active_trap);
    let notify_for_server = Arc::clone(&trap_armed_notify);
    let server_to_client = tokio::spawn(async move {
        let mut buf = [0u8; 8192];
        loop {
            let n = match upstream_read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if hold_for_server.load(Ordering::SeqCst) {
                let trap_handle = active_for_server.lock().unwrap().take();
                if let Some(trap_handle) = trap_handle {
                    if let Some(tx) = trap_handle.dispatched_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    let rx = trap_handle.release_rx.lock().await.take();
                    let action = match rx {
                        Some(rx) => rx.await.unwrap_or(CommitAckAction::DropConnection),
                        None => CommitAckAction::DeliverAck,
                    };
                    hold_for_server.store(false, Ordering::SeqCst);
                    notify_for_server.notify_waiters();
                    match action {
                        CommitAckAction::DeliverAck => {}
                        CommitAckAction::DropConnection => {
                            // Drop both halves immediately without forwarding the
                            // COMMIT acknowledgment to simulate a severed socket.
                            return;
                        }
                    }
                }
            }
            if client_write.write_all(&buf[..n]).await.is_err() {
                break;
            }
            let _ = client_write.flush().await;
        }
    });

    let client_to_server = tokio::spawn(async move {
        let mut header = [0u8; 5];
        let mut pending_extended_commit = false;
        loop {
            if client_read.read_exact(&mut header).await.is_err() {
                break;
            }
            let msg_type = header[0];
            let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
            if !(4..=16 * 1024 * 1024).contains(&len) {
                break;
            }
            let mut payload = vec![0u8; len - 4];
            if client_read.read_exact(&mut payload).await.is_err() {
                break;
            }
            let is_commit_sql = |sql: &str| {
                sql.trim()
                    .trim_end_matches(';')
                    .trim()
                    .eq_ignore_ascii_case("COMMIT")
            };
            if msg_type == b'Q' {
                let query = std::str::from_utf8(payload.strip_suffix(b"\0").unwrap_or(&payload))
                    .unwrap_or("");
                if is_commit_sql(query) {
                    if let Some(armed) = trap.lock().unwrap().take() {
                        *active_trap.lock().unwrap() = Some(armed);
                        hold_replies.store(true, Ordering::SeqCst);
                    }
                }
            } else if msg_type == b'P' {
                // Extended query Parse message: stmt_name\0sql_query\0...
                if let Some(first_nul) = payload.iter().position(|&b| b == 0) {
                    let rest = &payload[first_nul + 1..];
                    let sql_bytes = rest
                        .iter()
                        .position(|&b| b == 0)
                        .map(|end| &rest[..end])
                        .unwrap_or(rest);
                    if let Ok(sql) = std::str::from_utf8(sql_bytes) {
                        if is_commit_sql(sql) {
                            pending_extended_commit = true;
                        }
                    }
                }
            } else if msg_type == b'S' && pending_extended_commit {
                pending_extended_commit = false;
                if let Some(armed) = trap.lock().unwrap().take() {
                    *active_trap.lock().unwrap() = Some(armed);
                    hold_replies.store(true, Ordering::SeqCst);
                }
            }
            if upstream_write.write_all(&header).await.is_err() {
                break;
            }
            if upstream_write.write_all(&payload).await.is_err() {
                break;
            }
            let _ = upstream_write.flush().await;
        }
    });

    let _ = tokio::join!(server_to_client, client_to_server);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_first_enrollment_delayed_commit_ack_retains_drain_guard_until_reconciled() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let proxy = CommitAckDelayProxy::start(&database_url).await;
    let flags = MockOsFlagsServer::start(MockFlagBehavior::Enabled).await;
    let short_budget = FirstEnrollmentBudgetConfig {
        total_deadline: Duration::from_millis(1_000),
        max_phase_timeout: Duration::from_millis(800),
        flag_lookup_timeout: Duration::from_millis(800),
        clock: Arc::new(Instant::now),
    };
    let app_state = build_custom_app_state(
        setup_test_db(proxy.proxied_database_url.clone()),
        Some(flags.base_url.clone()),
        Some(short_budget),
    )
    .await;
    let project = first_active_project(&app_state);
    let app = crate::application_routes(app_state.clone());

    // Run 1: COMMIT ack stalled past the entire 1000ms budget -> drain guard
    // stays > 0 until the COMMIT acknowledgment actually arrives.
    let session1 = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (user1, _, pw1, token1) = register_and_login_password_user(
        &app_state,
        &app,
        project.client_id,
        "commit-ack-deliver",
        session1,
    )
    .await;
    let (st1, _, start1) =
        start_first_registration(&app, &token1, pw1, "Commit Ack Key 1", session1).await;
    assert_eq!(st1, StatusCode::OK, "{start1}");

    let (dispatched_rx1, release_tx1) = proxy.arm_commit_trap();
    let authn1 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let fin_req1 = build_register_finish_request(&authn1, &start1, session1, &token1);
    let app_clone1 = app.clone();
    let mut task1 = tokio::spawn(async move { send_json(app_clone1, fin_req1).await });

    tokio::select! {
        res = tokio::time::timeout(Duration::from_secs(5), dispatched_rx1) => {
            res.expect("COMMIT must be dispatched").unwrap();
        }
        early = &mut task1 => {
            let (st, _, body) = early.unwrap();
            panic!("register/finish completed early before COMMIT trap fired: status={st} body={body}");
        }
    }
    assert_eq!(app_state.in_flight_first_enrollments(), 1);

    // Wait longer than the entire 1000ms budget while COMMIT ack is unknown:
    // the drain guard must NOT drop on elapsed time alone.
    tokio::time::sleep(Duration::from_millis(1_150)).await;
    assert_eq!(
        app_state.in_flight_first_enrollments(),
        1,
        "in_flight_first_enrollments must stay > 0 while COMMIT acknowledgment is stalled"
    );

    release_tx1.send(CommitAckAction::DeliverAck).unwrap();
    let (fin_st1, _, fin_body1) = task1.await.unwrap();
    assert_eq!(fin_st1, StatusCode::OK, "{fin_body1}");
    assert_eq!(app_state.in_flight_first_enrollments(), 0);
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(user1.uuid)
            .unwrap(),
        1
    );

    // Run 2: Client cancels request while COMMIT ack is stalled -> drain guard
    // stays > 0 until ack arrives, then drains cleanly to 0.
    let session2 = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (user2, _, pw2, token2) = register_and_login_password_user(
        &app_state,
        &app,
        project.client_id,
        "commit-ack-cancel",
        session2,
    )
    .await;
    let (st2, _, start2) =
        start_first_registration(&app, &token2, pw2, "Commit Ack Key 2", session2).await;
    assert_eq!(st2, StatusCode::OK, "{start2}");

    let (dispatched_rx2, release_tx2) = proxy.arm_commit_trap();
    let authn2 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let fin_req2 = build_register_finish_request(&authn2, &start2, session2, &token2);
    let app_clone2 = app.clone();
    let task2 = tokio::spawn(async move { send_json(app_clone2, fin_req2).await });

    tokio::time::timeout(Duration::from_secs(5), dispatched_rx2)
        .await
        .expect("COMMIT 2 must be dispatched")
        .unwrap();
    task2.abort();
    let _ = task2.await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        app_state.in_flight_first_enrollments(),
        1,
        "client cancel during stalled COMMIT ack must not drop drain guard early"
    );
    release_tx2.send(CommitAckAction::DeliverAck).unwrap();
    wait_for_in_flight_count(&app_state, 0, Duration::from_secs(5)).await;

    // Run 3: Connection breaks while COMMIT ack is stalled -> drain guard stays
    // > 0 until socket closes, then drops to 0 once the connection terminates.
    let session3 = SessionId::from_bytes(Uuid::new_v4().into_bytes());
    let (user3, _, pw3, token3) = register_and_login_password_user(
        &app_state,
        &app,
        project.client_id,
        "commit-ack-drop",
        session3,
    )
    .await;
    let (st3, _, start3) =
        start_first_registration(&app, &token3, pw3, "Commit Ack Key 3", session3).await;
    assert_eq!(st3, StatusCode::OK, "{start3}");

    let (dispatched_rx3, release_tx3) = proxy.arm_commit_trap();
    let authn3 =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    let fin_req3 = build_register_finish_request(&authn3, &start3, session3, &token3);
    let app_clone3 = app.clone();
    let task3 = tokio::spawn(async move { send_json(app_clone3, fin_req3).await });

    tokio::time::timeout(Duration::from_secs(5), dispatched_rx3)
        .await
        .expect("COMMIT 3 must be dispatched")
        .unwrap();
    assert_eq!(app_state.in_flight_first_enrollments(), 1);
    release_tx3.send(CommitAckAction::DropConnection).unwrap();
    let (fin_st3, _, _) = task3.await.unwrap();
    assert!(fin_st3.is_server_error());
    assert_eq!(app_state.in_flight_first_enrollments(), 0);
    // The client never learns how the COMMIT resolved, but the database must
    // hold either the whole enrollment or none of it.
    // Raw row counts, so a malformed wrap the typed lookup would skip still
    // counts.
    let wrap_count = |kind: CredentialKind| {
        app_state
            .db
            .count_user_seed_wrappings_for_user_and_kind(user3.uuid, kind.as_str())
            .unwrap()
    };
    let persisted = (
        app_state
            .db
            .count_user_passkeys_for_user(user3.uuid)
            .unwrap(),
        wrap_count(CredentialKind::PasswordPasskey),
        wrap_count(CredentialKind::Password),
    );
    assert!(
        persisted == (1, 1, 0) || persisted == (0, 0, 1),
        "a dropped COMMIT ack must leave a committed or rolled-back enrollment, \
         got (passkeys, password_passkey wraps, password wraps) = {persisted:?}"
    );

    let _ = app_state.db.delete_user(&user1);
    let _ = app_state.db.delete_user(&user2);
    let _ = app_state.db.delete_user(&user3);
}

#[derive(diesel::QueryableByName)]
struct ConstraintValidated {
    #[diesel(sql_type = diesel::sql_types::Bool)]
    convalidated: bool,
}

#[derive(diesel::QueryableByName)]
struct LockModeRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    mode: String,
    #[diesel(sql_type = diesel::sql_types::Bool)]
    granted: bool,
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_validate_constraint_migration_acquires_share_update_exclusive_and_allows_writes(
) {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url.clone()).await;
    let project = first_active_project(&app_state);
    let validate_sql = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("migrations/2026-12-21-120001_passkey_2fa_core_validate/up.sql"),
    )
    .expect("read validate migration up.sql");

    // Populate user_seed_wrappings with an existing ordinary password row.
    let email = format!("validate-lock-{}@example.com", Uuid::new_v4());
    let password = test_credential("validate-lock");
    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("Validate Lock Tester".to_owned()),
            email: Some(email),
            password: password.to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();

    // Put the constraint back into the post-migration-1 NOT VALID state.
    let mut conn1 = diesel::PgConnection::establish(&database_url).unwrap();
    let conn1_pid = pg_backend_pid(&mut conn1);
    conn1
        .batch_execute(
            "SET LOCAL lock_timeout = '5s'; \
             ALTER TABLE user_seed_wrappings DROP CONSTRAINT IF EXISTS user_seed_wrappings_credential_kind_check; \
             ALTER TABLE user_seed_wrappings ADD CONSTRAINT user_seed_wrappings_credential_kind_check \
                 CHECK (credential_kind IN ('password', 'oauth', 'recovery', 'password_passkey')) NOT VALID;",
        )
        .unwrap();

    fn is_constraint_validated(conn: &mut diesel::PgConnection) -> bool {
        diesel::sql_query(
            "SELECT convalidated FROM pg_constraint \
             WHERE conname = 'user_seed_wrappings_credential_kind_check' \
               AND conrelid = 'user_seed_wrappings'::regclass",
        )
        .get_result::<ConstraintValidated>(conn)
        .unwrap()
        .convalidated
    }

    let mut observer = diesel::PgConnection::establish(&database_url).unwrap();
    assert!(
        !is_constraint_validated(&mut observer),
        "constraint must start NOT VALID before running validation migration"
    );

    // Run VALIDATE CONSTRAINT in an explicit transaction on conn1 so its
    // acquired table lock stays visible in pg_locks on conn2 while we test
    // concurrent reads and writes.
    conn1.batch_execute("BEGIN").unwrap();
    conn1.batch_execute(&validate_sql).unwrap();

    let locks: Vec<LockModeRow> = diesel::sql_query(
        "SELECT mode, granted FROM pg_locks \
         WHERE pid = $1 AND relation = 'user_seed_wrappings'::regclass",
    )
    .bind::<diesel::sql_types::Integer, _>(conn1_pid)
    .load(&mut observer)
    .unwrap();
    assert!(
        locks
            .iter()
            .any(|row| row.granted && row.mode == "ShareUpdateExclusiveLock"),
        "VALIDATE CONSTRAINT must hold ShareUpdateExclusiveLock, saw: {:?}",
        locks
            .iter()
            .map(|r| (&r.mode, r.granted))
            .collect::<Vec<_>>()
    );
    assert!(
        !locks.iter().any(|row| row.mode == "AccessExclusiveLock"),
        "VALIDATE CONSTRAINT must never acquire AccessExclusiveLock, saw: {:?}",
        locks
            .iter()
            .map(|r| (&r.mode, r.granted))
            .collect::<Vec<_>>()
    );

    // Concurrent reads and writes on user_seed_wrappings must proceed
    // immediately unblocked while VALIDATE CONSTRAINT holds its lock.
    observer
        .transaction::<_, diesel::result::Error, _>(|conn| {
            diesel::sql_query("SET LOCAL lock_timeout = '200ms'").execute(conn)?;
            let count: i64 = user_seed_wrappings::table
                .filter(user_seed_wrappings::user_id.eq(user.uuid))
                .count()
                .get_result(conn)?;
            assert_eq!(count, 1);

            let extra = NewUserSeedWrapping {
                user_id: user.uuid,
                credential_kind: CredentialKind::Recovery.as_str().to_owned(),
                credential_lookup_hash: vec![0x77; 32],
                seed_enc: vec![0x88; 48],
                wrapping_version: 1,
            }
            .insert(conn)
            .expect("concurrent INSERT must succeed unblocked");

            diesel::update(user_seed_wrappings::table.find(extra.id))
                .set(user_seed_wrappings::seed_enc.eq(vec![0x99; 48]))
                .execute(conn)?;

            diesel::delete(user_seed_wrappings::table.find(extra.id)).execute(conn)?;
            Ok(())
        })
        .expect("concurrent SELECT/INSERT/UPDATE/DELETE must succeed during VALIDATE CONSTRAINT");

    conn1.batch_execute("COMMIT").unwrap();
    assert!(
        is_constraint_validated(&mut observer),
        "constraint must be validated after COMMIT"
    );

    // Re-running VALIDATE CONSTRAINT after it already succeeded is idempotent.
    conn1.batch_execute(&validate_sql).unwrap();
    assert!(is_constraint_validated(&mut observer));

    let _ = app_state.db.delete_user(&user);
}
