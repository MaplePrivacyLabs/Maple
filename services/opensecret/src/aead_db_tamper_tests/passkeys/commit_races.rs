//! Commit-order races between passkey authentication or credential
//! management and the writes that invalidate it.
//!
//! A barrier connection holds a row lock while two jobs queue behind it in a
//! chosen order. PostgreSQL grants a contended row lock to waiters in arrival
//! order, so releasing the barrier makes the first job commit before the
//! second one reads anything under the lock. Every competing write goes
//! through the real route or DB function that production uses.
use super::*;
use diesel::OptionalExtension;
use std::collections::HashSet;

/// One side of a race, run on its own pooled connection. Only two exist per
/// race, so the request's size doesn't matter.
#[allow(clippy::large_enum_variant)]
enum Job {
    Route(Request<Body>),
    Db(Box<dyn FnOnce() -> Result<(), DBError> + Send>),
}

struct Outcome {
    status: StatusCode,
    body: Value,
}

fn spawn_job(app: &axum::Router, job: Job) -> tokio::task::JoinHandle<Outcome> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || match job {
        Job::Route(request) => {
            let (status, _, body) =
                tokio::runtime::Handle::current().block_on(send_json(app, request));
            Outcome { status, body }
        }
        Job::Db(run) => match run() {
            Ok(()) => Outcome {
                status: StatusCode::OK,
                body: Value::Null,
            },
            Err(err) => Outcome {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                body: json!(format!("{err:?}")),
            },
        },
    })
}

/// Waits until `count` backends in this database are blocked on a lock. The
/// second job queues behind the first rather than the barrier, so this counts
/// every lock waiter instead of only the barrier's direct waiters.
fn wait_for_lock_waiters(observer: &mut diesel::PgConnection, count: i64) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let waiters = diesel::sql_query(
            "SELECT count(*)::bigint AS count FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .get_result::<WaiterCount>(observer)
        .expect("pg_stat_activity query should succeed")
        .count;
        if waiters >= count {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {count} lock waiters (saw {waiters})"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Queues `first` then `second` behind `barrier`, then releases it.
async fn run_in_lock_order(
    app: &axum::Router,
    database_url: &str,
    mut barrier: diesel::PgConnection,
    first: Job,
    second: Job,
) -> (Outcome, Outcome) {
    let mut observer = diesel::PgConnection::establish(database_url).unwrap();
    let first = spawn_job(app, first);
    wait_for_lock_waiters(&mut observer, 1);
    let second = spawn_job(app, second);
    wait_for_lock_waiters(&mut observer, 2);
    barrier.batch_execute("COMMIT").unwrap();
    (first.await.unwrap(), second.await.unwrap())
}

fn open_session_lock_barrier(database_url: &str, session_id: Uuid) -> diesel::PgConnection {
    let mut conn = diesel::PgConnection::establish(database_url).unwrap();
    conn.batch_execute("BEGIN").unwrap();
    crate::models::schema::auth_sessions::table
        .find(session_id)
        .select(crate::models::schema::auth_sessions::session_id)
        .for_update()
        .first::<Uuid>(&mut conn)
        .unwrap();
    conn
}

fn fresh_transport() -> SessionId {
    SessionId::from_bytes(Uuid::new_v4().into_bytes())
}

fn durable_session_id(app_state: &AppState, access_token: &str) -> Uuid {
    let (claims, _) =
        validate_token_with_iat(access_token, app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
    Uuid::parse_str(claims.session_id.as_deref().unwrap()).unwrap()
}

fn minted_session_id(app_state: &AppState, body: &Value) -> Option<Uuid> {
    body["access_token"]
        .as_str()
        .map(|token| durable_session_id(app_state, token))
}

fn active_user_session_ids(app_state: &AppState, user: &User) -> HashSet<Uuid> {
    let deployment = app_state.app_mode.to_string();
    let now = Utc::now().timestamp();
    let conn = &mut app_state.db.get_pool().get().unwrap();
    crate::models::schema::auth_sessions::table
        .filter(crate::models::schema::auth_sessions::user_id.eq(user.uuid))
        .filter(crate::models::schema::auth_sessions::category.eq(SessionCategory::User.as_str()))
        .load::<AuthSessionRow>(conn)
        .unwrap()
        .into_iter()
        .filter(|row| {
            SessionBinding {
                session_id: row.session_id,
                user_id: user.uuid,
                project_id: user.project_id,
                deployment: &deployment,
                category: SessionCategory::User,
            }
            .open(&app_state.enclave_key, &row.ciphertext)
            .is_ok_and(|record| record.is_active(now))
        })
        .map(|row| row.session_id)
        .collect()
}

/// `(sign_count, last_used_at)` for the passkey, or `None` once deleted.
fn passkey_usage(
    app_state: &AppState,
    passkey_id: Uuid,
) -> Option<(i64, Option<chrono::DateTime<Utc>>)> {
    let conn = &mut app_state.db.get_pool().get().unwrap();
    user_passkeys::table
        .filter(user_passkeys::id.eq(passkey_id))
        .select((user_passkeys::sign_count, user_passkeys::last_used_at))
        .first(conn)
        .optional()
        .unwrap()
}

fn passkey_label(app_state: &AppState, passkey_id: Uuid) -> Option<String> {
    let conn = &mut app_state.db.get_pool().get().unwrap();
    user_passkeys::table
        .filter(user_passkeys::id.eq(passkey_id))
        .select(user_passkeys::label)
        .first(conn)
        .optional()
        .unwrap()
}

fn passkey_ids(app_state: &AppState, user: &User) -> HashSet<Uuid> {
    app_state
        .db
        .get_user_passkeys_for_user(user.uuid)
        .unwrap()
        .into_iter()
        .map(|passkey| passkey.id)
        .collect()
}

fn recovery_wrap_id(app_state: &AppState, user: &User) -> Option<i64> {
    app_state
        .db
        .get_recovery_wrap(user.uuid)
        .unwrap()
        .map(|wrap| wrap.id)
}

struct Harness {
    app_state: Arc<AppState>,
    app: axum::Router,
    database_url: String,
    project: OrgProject,
}

impl Harness {
    async fn new() -> Option<Self> {
        let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok()?;
        let app_state = Arc::new(build_passkey_test_app_state(database_url.clone()).await);
        let project = first_active_project(&app_state);
        let app = crate::application_routes(app_state.clone());
        Some(Self {
            app_state,
            app,
            database_url,
            project,
        })
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, Value) {
        let (status, _, body) = send_json(self.app.clone(), request).await;
        (status, body)
    }
}

/// A one-key passkey account signed in on `caller_token`.
struct RaceAccount {
    account: EnrolledPasskeyAccount,
    passkey_id: Uuid,
    caller_token: String,
    caller_sid: Uuid,
    recovery_code: Option<String>,
}

impl RaceAccount {
    async fn new(h: &Harness, label: &str) -> Self {
        let account = register_enrolled_passkey_account(
            &h.app_state,
            &h.app,
            h.project.client_id,
            label,
            fresh_transport(),
        )
        .await;
        let passkey_id = h
            .app_state
            .db
            .get_user_passkeys_for_user(account.user.uuid)
            .unwrap()[0]
            .id;
        let caller_token = account.access_token.clone();
        let caller_sid = durable_session_id(&h.app_state, &caller_token);
        Self {
            account,
            passkey_id,
            caller_token,
            caller_sid,
            recovery_code: None,
        }
    }

    fn user(&self) -> &User {
        &self.account.user
    }

    /// Completes a real step-up on `token` and returns the grant.
    async fn step_up(
        &mut self,
        h: &Harness,
        token: &str,
        action: &str,
        transport: SessionId,
    ) -> String {
        let body = complete_passkey_step_up(
            &h.app,
            token,
            self.account.password,
            action,
            transport,
            self.account.user.uuid,
            &mut self.account.authenticator,
        )
        .await;
        body["step_up_token"].as_str().unwrap().to_owned()
    }

    /// Enrolls a second key, approved by the caller's key, and returns its ID.
    async fn add_second_key(&mut self, h: &Harness) -> Uuid {
        let second =
            SoftwareAuthenticator::new(SoftwareCurve::P384, "localhost", "http://localhost:5173");
        let body = enroll_additional_passkey(
            &h.app,
            &self.caller_token,
            self.account.password,
            "Second Key",
            fresh_transport(),
            self.account.user.uuid,
            &mut self.account.authenticator,
            &second,
        )
        .await;
        Uuid::parse_str(body["passkey"]["id"].as_str().unwrap()).unwrap()
    }

    /// Signs in a second durable session with the same key.
    async fn sibling_session(&mut self, h: &Harness) -> (String, SessionId) {
        let transport = fresh_transport();
        let body = login_with_passkey(
            &h.app,
            &self.account.email,
            self.account.password,
            h.project.client_id,
            transport,
            self.account.user.uuid,
            &mut self.account.authenticator,
        )
        .await;
        (body["access_token"].as_str().unwrap().to_owned(), transport)
    }

    async fn enroll_recovery_code(&mut self, h: &Harness) {
        let transport = fresh_transport();
        let token = self.caller_token.clone();
        let grant = self.step_up(h, &token, "recovery_enroll", transport).await;
        let (status, body) = h
            .send(v2_request(
                "POST",
                "/protected/recovery-code/enroll",
                json!({ "step_up_token": grant }),
                transport,
                Some(&token),
            ))
            .await;
        assert_eq!(status, StatusCode::OK, "recovery enroll: {body}");
        self.recovery_code = Some(body["recovery_code"].as_str().unwrap().to_owned());
    }

    fn reset_completion(&self, h: &Harness, mode: Value) -> Request<Body> {
        reset_completion_request(h, self.user(), &self.account.email, mode)
    }
}

/// Files a reset request for `user` and returns the completion that spends it.
fn reset_completion_request(h: &Harness, user: &User, email: &str, mode: Value) -> Request<Body> {
    let code = "RACE0001";
    let secret = format!("reset-race-secret-{}", Uuid::new_v4());
    let mac =
        password_reset_code_mac(&h.app_state.enclave_key, h.project.id, user.uuid, code).unwrap();
    h.app_state
        .db
        .create_password_reset_request(NewPasswordResetRequest::new(
            user.uuid,
            generate_reset_hash(secret.clone()),
            mac.to_vec(),
            24,
        ))
        .unwrap();
    v2_request(
        "POST",
        "/password-reset/v2/complete",
        json!({
            "proof": {
                "email": email,
                "alphanumeric_code": code,
                "plaintext_secret": secret,
                "client_id": h.project.client_id,
            },
            "new_password": "reset-race-new-password",
            "mode": mode,
            "allow_tokenless_completion": true,
        }),
        fresh_transport(),
        None,
    )
}

/// A write that invalidates an in-flight passkey operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Invalidation {
    PasswordChange,
    MatchedKeyDelete,
    RecoverPasskeys,
    DestructiveReset,
    Logout,
    RevokeOthers,
}

const ALL_INVALIDATIONS: [Invalidation; 6] = [
    Invalidation::PasswordChange,
    Invalidation::MatchedKeyDelete,
    Invalidation::RecoverPasskeys,
    Invalidation::DestructiveReset,
    Invalidation::Logout,
    Invalidation::RevokeOthers,
];

impl Invalidation {
    /// Earns whatever the write needs up front, so the racing job only
    /// commits.
    async fn prepare(self, h: &Harness, acct: &mut RaceAccount) -> Job {
        match self {
            Invalidation::PasswordChange => {
                let (token, transport) = acct.sibling_session(h).await;
                let grant = acct.step_up(h, &token, "change_password", transport).await;
                Job::Route(v2_request(
                    "POST",
                    "/protected/change_password",
                    json!({
                        "new_password": "competing-new-password",
                        "step_up_token": grant,
                    }),
                    transport,
                    Some(&token),
                ))
            }
            Invalidation::MatchedKeyDelete => {
                let (token, transport) = acct.sibling_session(h).await;
                let grant = acct.step_up(h, &token, "delete_passkey", transport).await;
                Job::Route(v2_request(
                    "DELETE",
                    &format!("/protected/passkeys/{}", acct.passkey_id),
                    json!({ "step_up_token": grant }),
                    transport,
                    Some(&token),
                ))
            }
            Invalidation::RecoverPasskeys => {
                let code = acct
                    .recovery_code
                    .clone()
                    .expect("recovering passkeys needs an enrolled recovery code");
                Job::Route(
                    acct.reset_completion(
                        h,
                        json!({ "recover_passkeys": { "recovery_code": code } }),
                    ),
                )
            }
            Invalidation::DestructiveReset => Job::Route(acct.reset_completion(
                h,
                json!({ "destructive": { "acknowledge_data_loss": true } }),
            )),
            Invalidation::Logout => {
                let app_state = h.app_state.clone();
                let user = acct.user().clone();
                let caller_sid = acct.caller_sid;
                Job::Db(Box::new(move || {
                    let conn = &mut app_state.db.get_pool().get().unwrap();
                    AuthSessionRow::revoke_atomic(
                        conn,
                        caller_sid,
                        user.uuid,
                        user.project_id,
                        &app_state.app_mode.to_string(),
                        &app_state.enclave_key,
                        SessionCategory::User,
                        RevocationReason::Logout,
                        Utc::now().timestamp(),
                    )
                    .map(|_| ())
                }))
            }
            Invalidation::RevokeOthers => {
                let (token, _) = acct.sibling_session(h).await;
                let current = durable_session_id(&h.app_state, &token);
                let app_state = h.app_state.clone();
                let user = acct.user().clone();
                Job::Db(Box::new(move || {
                    let conn = &mut app_state.db.get_pool().get().unwrap();
                    AuthSessionRow::revoke_other_sessions_atomic(
                        conn,
                        user.uuid,
                        user.project_id,
                        &app_state.app_mode.to_string(),
                        &app_state.enclave_key,
                        Some(current),
                        false,
                        Utc::now().timestamp(),
                    )
                    .map(|_| ())
                }))
            }
        }
    }

    fn deletes_recovery_code(self) -> bool {
        self == Invalidation::DestructiveReset
    }
}

/// A passkey-authorized operation paused after verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Login,
    StepUp,
    ChangePassword,
    Rename,
    RecoveryEnroll,
    RecoveryRotate,
    RecoveryDisable,
    /// Deletes the caller's own key while another key remains.
    DeleteCurrentKey,
    /// Deletes a key the caller did not sign in with.
    DeleteOtherKey,
    /// Deletes the only key, which reissues password-only tokens.
    DeleteLastKey,
}

const RENAMED_RACE_LABEL: &str = "Renamed During Race";

impl Operation {
    fn applies_to(self, invalidation: Invalidation) -> bool {
        match (self, invalidation) {
            // Login has no caller session to sign out.
            (Operation::Login, Invalidation::Logout | Invalidation::RevokeOthers) => false,
            // Recovering passkeys needs a recovery code, and enrolling one
            // over an existing code is already a conflict.
            (Operation::RecoveryEnroll, Invalidation::RecoverPasskeys) => false,
            // Deletion races only the writes that sign out its caller; the
            // credential invalidations are covered by the login and step-up
            // cells that would have issued its approval.
            (
                Operation::DeleteCurrentKey | Operation::DeleteOtherKey | Operation::DeleteLastKey,
                invalidation,
            ) => matches!(
                invalidation,
                Invalidation::Logout | Invalidation::RevokeOthers
            ),
            _ => true,
        }
    }

    /// The status the operation must return when `invalidation` commits
    /// first. Every invalidation in this matrix signs out the caller, since
    /// the one key is the caller's key, so the caller check fails first with
    /// 401. Login has no caller and reports every commit failure as 401. The
    /// 409 case, a credential recheck losing while the caller stays signed in,
    /// needs a second key and has its own test.
    fn rejection_after(self, invalidation: Invalidation) -> StatusCode {
        match (self, invalidation) {
            (
                _,
                Invalidation::PasswordChange
                | Invalidation::MatchedKeyDelete
                | Invalidation::RecoverPasskeys
                | Invalidation::DestructiveReset
                | Invalidation::Logout
                | Invalidation::RevokeOthers,
            ) => StatusCode::UNAUTHORIZED,
        }
    }

    fn needs_recovery_code(self) -> bool {
        matches!(self, Operation::RecoveryRotate | Operation::RecoveryDisable)
    }

    fn records_usage(self) -> bool {
        matches!(self, Operation::Login | Operation::StepUp)
    }

    /// Whether a successful deletion must report the caller's session revoked.
    fn revokes_caller(self) -> Option<bool> {
        match self {
            Operation::DeleteCurrentKey | Operation::DeleteLastKey => Some(true),
            Operation::DeleteOtherKey => Some(false),
            _ => None,
        }
    }

    async fn prepare(self, h: &Harness, acct: &mut RaceAccount) -> Job {
        let token = acct.caller_token.clone();
        let transport = fresh_transport();
        let managed = |grant: String, method: &'static str, path: &str| {
            Job::Route(v2_request(
                method,
                path,
                json!({ "step_up_token": grant }),
                transport,
                Some(&token),
            ))
        };
        match self {
            Operation::Login => {
                let (status, start) =
                    start_passkey_login(&h.app, &acct.account, h.project.client_id, transport)
                        .await;
                assert_eq!(status, StatusCode::OK, "login start: {start}");
                Job::Route(self.assertion_request(acct, &start, transport, None))
            }
            Operation::StepUp => {
                let (status, start) = h
                    .send(v2_request(
                        "POST",
                        "/protected/passkeys/step-up/start",
                        json!({
                            "action": "change_password",
                            "current_password": acct.account.password,
                        }),
                        transport,
                        Some(&token),
                    ))
                    .await;
                assert_eq!(status, StatusCode::OK, "step-up start: {start}");
                Job::Route(self.assertion_request(acct, &start, transport, Some(&token)))
            }
            Operation::ChangePassword => {
                let grant = acct.step_up(h, &token, "change_password", transport).await;
                Job::Route(v2_request(
                    "POST",
                    "/protected/change_password",
                    json!({ "new_password": "operation-new-password", "step_up_token": grant }),
                    transport,
                    Some(&token),
                ))
            }
            Operation::Rename => Job::Route(v2_request(
                "PATCH",
                &format!("/protected/passkeys/{}", acct.passkey_id),
                json!({ "label": RENAMED_RACE_LABEL }),
                transport,
                Some(&token),
            )),
            Operation::RecoveryEnroll => {
                let grant = acct.step_up(h, &token, "recovery_enroll", transport).await;
                managed(grant, "POST", "/protected/recovery-code/enroll")
            }
            Operation::RecoveryRotate => {
                let grant = acct.step_up(h, &token, "recovery_rotate", transport).await;
                managed(grant, "POST", "/protected/recovery-code/rotate")
            }
            Operation::RecoveryDisable => {
                let grant = acct.step_up(h, &token, "recovery_disable", transport).await;
                managed(grant, "DELETE", "/protected/recovery-code")
            }
            Operation::DeleteCurrentKey | Operation::DeleteOtherKey | Operation::DeleteLastKey => {
                let target = match self {
                    Operation::DeleteLastKey => acct.passkey_id,
                    Operation::DeleteCurrentKey => {
                        acct.add_second_key(h).await;
                        acct.passkey_id
                    }
                    _ => acct.add_second_key(h).await,
                };
                let grant = acct.step_up(h, &token, "delete_passkey", transport).await;
                managed(grant, "DELETE", &format!("/protected/passkeys/{target}"))
            }
        }
    }

    fn assertion_request(
        self,
        acct: &mut RaceAccount,
        start: &Value,
        transport: SessionId,
        bearer: Option<&str>,
    ) -> Request<Body> {
        acct.account.authenticator.sign_count += 1;
        let assertion = acct.account.authenticator.assertion_response_json(
            start["public_key_options"]["challenge"].as_str().unwrap(),
            Some(acct.account.user.uuid.as_bytes()),
        );
        let path = match self {
            Operation::Login => "/login/v2/passkey/finish",
            _ => "/protected/passkeys/step-up/finish",
        };
        v2_request(
            "POST",
            path,
            json!({
                "challenge_id": start["challenge_id"].as_str().unwrap(),
                "credential": assertion,
            }),
            transport,
            bearer,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommitOrder {
    InvalidationFirst,
    OperationFirst,
}

async fn run_cell(
    h: &Harness,
    operation: Operation,
    invalidation: Invalidation,
    order: CommitOrder,
) {
    let case = format!("{operation:?} vs {invalidation:?}, {order:?}");
    let mut acct = RaceAccount::new(h, "pk-commit-race").await;
    if operation.needs_recovery_code() || invalidation == Invalidation::RecoverPasskeys {
        acct.enroll_recovery_code(h).await;
    }
    let invalidation_job = invalidation.prepare(h, &mut acct).await;
    let operation_job = operation.prepare(h, &mut acct).await;

    let sessions_before = active_user_session_ids(&h.app_state, acct.user());
    let passkeys_before = passkey_ids(&h.app_state, acct.user());
    let usage_before = passkey_usage(&h.app_state, acct.passkey_id);
    let label_before = passkey_label(&h.app_state, acct.passkey_id);
    let recovery_before = recovery_wrap_id(&h.app_state, acct.user());

    let barrier = open_user_lock_barrier(&h.database_url, acct.user().uuid).0;
    let (operation_out, invalidation_out) = match order {
        CommitOrder::InvalidationFirst => {
            let (inv, op) = run_in_lock_order(
                &h.app,
                &h.database_url,
                barrier,
                invalidation_job,
                operation_job,
            )
            .await;
            (op, inv)
        }
        CommitOrder::OperationFirst => {
            run_in_lock_order(
                &h.app,
                &h.database_url,
                barrier,
                operation_job,
                invalidation_job,
            )
            .await
        }
    };

    for (side, outcome) in [
        ("operation", &operation_out),
        ("invalidation", &invalidation_out),
    ] {
        assert!(
            !outcome.status.is_server_error(),
            "{case}: {side} must not fail with a deadlock or server error: {}",
            outcome.body
        );
    }
    let usage_after = passkey_usage(&h.app_state, acct.passkey_id);
    let label_after = passkey_label(&h.app_state, acct.passkey_id);

    match order {
        CommitOrder::InvalidationFirst => {
            assert_eq!(
                invalidation_out.status,
                StatusCode::OK,
                "{case}: invalidation: {}",
                invalidation_out.body
            );
            assert_eq!(
                operation_out.status,
                operation.rejection_after(invalidation),
                "{case}: operation must be rejected: {}",
                operation_out.body
            );
            for field in ["access_token", "step_up_token", "recovery_code", "passkey"] {
                assert!(
                    operation_out.body.get(field).is_none(),
                    "{case}: rejected operation returned {field}"
                );
            }
            let mut allowed = sessions_before;
            allowed.extend(minted_session_id(&h.app_state, &invalidation_out.body));
            let zombies: Vec<_> = active_user_session_ids(&h.app_state, acct.user())
                .difference(&allowed)
                .copied()
                .collect();
            assert!(zombies.is_empty(), "{case}: zombie sessions {zombies:?}");
            if usage_after.is_some() {
                assert_eq!(usage_after, usage_before, "{case}: usage must not advance");
            }
            if label_after.is_some() {
                assert_eq!(label_after, label_before, "{case}: label must not change");
            }
            if matches!(
                invalidation,
                Invalidation::Logout | Invalidation::RevokeOthers
            ) {
                assert_eq!(
                    passkey_ids(&h.app_state, acct.user()),
                    passkeys_before,
                    "{case}: rejected operation must leave every key enrolled"
                );
            }
            let expected_recovery = if invalidation.deletes_recovery_code() {
                None
            } else {
                recovery_before
            };
            assert_eq!(
                recovery_wrap_id(&h.app_state, acct.user()),
                expected_recovery,
                "{case}: recovery code must be left as the invalidation wrote it"
            );
        }
        CommitOrder::OperationFirst => {
            assert_eq!(
                operation_out.status,
                StatusCode::OK,
                "{case}: operation: {}",
                operation_out.body
            );
            if operation == Operation::Rename {
                assert_eq!(
                    operation_out.body["passkey"]["label"], RENAMED_RACE_LABEL,
                    "{case}: rename response must return updated label"
                );
                if let Some(ref persisted_label) = label_after {
                    assert_eq!(
                        persisted_label, RENAMED_RACE_LABEL,
                        "{case}: rename must persist before invalidation runs"
                    );
                }
            }
            if operation.records_usage() {
                if let Some((sign_count, last_used_at)) = usage_after {
                    assert_eq!(
                        sign_count,
                        i64::from(acct.account.authenticator.sign_count),
                        "{case}"
                    );
                    assert!(last_used_at.is_some(), "{case}: last_used_at recorded");
                }
            }
            if let Some(revoked) = operation.revokes_caller() {
                assert_eq!(
                    operation_out.body["current_session_revoked"], revoked,
                    "{case}: {}",
                    operation_out.body
                );
                assert_eq!(
                    operation_out.body.get("access_token").is_some(),
                    operation == Operation::DeleteLastKey,
                    "{case}: only final-key removal reissues tokens"
                );
                assert_eq!(
                    passkey_ids(&h.app_state, acct.user()).len(),
                    passkeys_before.len() - 1,
                    "{case}: exactly one key removed"
                );
            }
            if matches!(
                operation,
                Operation::ChangePassword | Operation::DeleteLastKey
            ) && invalidation == Invalidation::Logout
            {
                let replacement = minted_session_id(&h.app_state, &operation_out.body)
                    .expect("self-revoking operation returns a replacement session");
                assert!(
                    active_user_session_ids(&h.app_state, acct.user()).contains(&replacement),
                    "{case}: signing out the revoked caller leaves the replacement active"
                );
            }
        }
    }
    let _ = h.app_state.db.delete_user(acct.user());
}

async fn run_operation_matrix(operation: Operation) {
    let Some(h) = Harness::new().await else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    for invalidation in ALL_INVALIDATIONS {
        if !operation.applies_to(invalidation) {
            continue;
        }
        for order in [CommitOrder::InvalidationFirst, CommitOrder::OperationFirst] {
            run_cell(&h, operation, invalidation, order).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_login_finish_races_credential_invalidations_in_both_orders() {
    run_operation_matrix(Operation::Login).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_step_up_finish_races_credential_and_session_invalidations_in_both_orders() {
    run_operation_matrix(Operation::StepUp).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_password_change_races_credential_and_session_invalidations_in_both_orders() {
    run_operation_matrix(Operation::ChangePassword).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_rename_races_credential_and_session_invalidations_in_both_orders() {
    run_operation_matrix(Operation::Rename).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_recovery_enroll_races_credential_and_session_invalidations_in_both_orders() {
    run_operation_matrix(Operation::RecoveryEnroll).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_recovery_rotate_races_credential_and_session_invalidations_in_both_orders() {
    run_operation_matrix(Operation::RecoveryRotate).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_recovery_disable_races_credential_and_session_invalidations_in_both_orders() {
    run_operation_matrix(Operation::RecoveryDisable).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_delete_current_key_races_session_revocation_in_both_orders() {
    run_operation_matrix(Operation::DeleteCurrentKey).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_delete_other_key_races_session_revocation_in_both_orders() {
    run_operation_matrix(Operation::DeleteOtherKey).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_delete_last_key_races_session_revocation_in_both_orders() {
    run_operation_matrix(Operation::DeleteLastKey).await;
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_login_commit_rolls_back_usage_when_session_insert_fails() {
    let Some(h) = Harness::new().await else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let acct = RaceAccount::new(&h, "pk-login-rollback").await;
    let app_state = &h.app_state;
    let user = app_state.db.get_user_by_uuid(acct.user().uuid).unwrap();
    let passkey = app_state
        .db
        .get_user_passkeys_for_user(user.uuid)
        .unwrap()
        .remove(0);
    let lookup_hash = crate::seed_wrapping::passkey_credential_lookup_hash(
        &app_state.enclave_key,
        user.project_id,
        user.uuid,
        &passkey.rp_id,
        &passkey.credential_id,
    )
    .unwrap();
    let auth_context = AuthContext::new(AuthMethod::PasswordPasskey, user.project_id, [7; 32]);
    let prepared = crate::jwt::prepare_durable_user_session(
        &user,
        &auth_context,
        app_state,
        None,
        Some(crate::auth_sessions::PasskeySessionAttribution::new(
            passkey.id,
            *lookup_hash.as_bytes(),
        )),
    )
    .unwrap();
    // Collide with the enrollment session's primary key so the insert fails
    // after usage metadata was written inside the transaction.
    let mut colliding_row = prepared.row.clone();
    colliding_row.session_id = acct.caller_sid;
    let sessions_before = active_user_session_ids(app_state, &user);
    let usage_before = passkey_usage(app_state, passkey.id);

    let err = app_state
        .db
        .commit_passkey_assertion_atomic(
            crate::db::PasskeyAssertionCommit {
                user_id: user.uuid,
                project_id: user.project_id,
                expected_password_enc: user.password_enc.as_deref().unwrap(),
                passkey_id: passkey.id,
                credential_lookup_hash: lookup_hash.as_bytes(),
                sign_count: u32::try_from(passkey.sign_count).unwrap() + 5,
                asserted_backup_eligible: passkey.backup_eligible,
                backup_state: !passkey.backup_state,
            },
            crate::db::PasskeyAssertionPurpose::Login {
                new_session: &colliding_row,
            },
            &app_state.app_mode.to_string(),
            &app_state.enclave_key,
            prepared.approved_at,
        )
        .unwrap_err();
    assert!(
        matches!(err, DBError::AuthSessionAlreadyExists),
        "expected the colliding session insert to fail, got {err:?}"
    );
    assert_eq!(passkey_usage(app_state, passkey.id), usage_before);
    let reloaded = app_state
        .db
        .get_user_passkeys_for_user(user.uuid)
        .unwrap()
        .remove(0);
    assert_eq!(reloaded.backup_state, passkey.backup_state);
    assert_eq!(active_user_session_ids(app_state, &user), sessions_before);
    let _ = app_state.db.delete_user(&user);
}

/// A password-only account signed in on one durable session.
struct PasswordAccount {
    user: User,
    email: String,
    password: &'static str,
    sid: Uuid,
    access_token: String,
    refresh_token: String,
}

async fn password_account(h: &Harness, label: &str) -> PasswordAccount {
    let email = format!("{label}-{}@example.com", Uuid::new_v4());
    let password = test_credential(label);
    let user = h
        .app_state
        .register_user(RegisterCredentials {
            name: Some(label.to_owned()),
            email: Some(email.clone()),
            password: password.to_owned(),
            client_id: h.project.client_id,
        })
        .await
        .unwrap();
    let auth = h
        .app_state
        .authenticate_user(Some(email.clone()), None, password.to_owned(), h.project.id)
        .await
        .unwrap()
        .unwrap();
    let (sid, access, refresh) = issue_durable_user_tokens(
        &user,
        &auth.auth_context,
        &h.app_state,
        Some("maple-web".to_owned()),
        UserSessionIssuanceGuard::None,
    )
    .unwrap();
    PasswordAccount {
        user,
        email,
        password,
        sid,
        access_token: access.token,
        refresh_token: refresh.token,
    }
}

/// Starts a first-passkey registration and returns the finish request.
async fn first_enrollment_request(h: &Harness, account: &PasswordAccount) -> Request<Body> {
    let transport = fresh_transport();
    let (status, start) = h
        .send(v2_request(
            "POST",
            "/protected/passkeys/register/start",
            json!({ "current_password": account.password, "label": "Race Key" }),
            transport,
            Some(&account.access_token),
        ))
        .await;
    assert_eq!(status, StatusCode::OK, "register start: {start}");
    let authenticator =
        SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
    build_register_finish_request(&authenticator, &start, transport, &account.access_token)
}

fn password_change_request(account: &PasswordAccount, current_password: &str) -> Request<Body> {
    v2_request(
        "POST",
        "/protected/change_password",
        json!({
            "current_password": current_password,
            "new_password": "password-race-new-password",
        }),
        fresh_transport(),
        Some(&account.access_token),
    )
}

fn session_row_exists(app_state: &AppState, session_id: Uuid) -> bool {
    let conn = &mut app_state.db.get_pool().get().unwrap();
    AuthSessionRow::get(conn, session_id).unwrap().is_some()
}

fn refresh_request(refresh_token: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/refresh")
        .extension(TransportSession::new(fresh_transport()))
        .extension(
            Credential::new(
                crate::transport_v2::envelope::CredentialKind::Resumption,
                refresh_token.to_owned(),
            )
            .unwrap(),
        )
        .body(Body::empty())
        .unwrap()
}

/// A write that revokes the session a concurrent refresh rotates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefreshRacer {
    FirstEnrollment,
    PasswordChange,
    /// A password-only account's reset without a recovery code, which
    /// deletes the session history and signs in a new session.
    DestructiveReset,
    /// A password-only account's recovery-code reset, which revokes the old
    /// sessions and signs in a new one.
    PreservingReset,
    /// A passkey account's recovery-code reset, which signs nothing in.
    TokenlessReset,
    /// Deleting the key the refreshing session signed in with, while
    /// another key remains.
    DeleteCurrentKey,
    /// Deleting a key the refreshing session did not sign in with.
    DeleteOtherKey,
    /// Deleting the only key, which signs in a password-only session.
    DeleteLastKey,
}

/// The session a refresh race rotates, and the write racing it.
struct RefreshRace {
    user: User,
    sid: Uuid,
    refresh_token: String,
    writer: Request<Body>,
}

impl RefreshRacer {
    async fn prepare(self, h: &Harness) -> RefreshRace {
        match self {
            RefreshRacer::FirstEnrollment => {
                let account = password_account(h, "refresh-race").await;
                let writer = first_enrollment_request(h, &account).await;
                account.racing(writer)
            }
            RefreshRacer::PasswordChange => {
                let account = password_account(h, "refresh-race").await;
                let writer = password_change_request(&account, account.password);
                account.racing(writer)
            }
            RefreshRacer::DestructiveReset => {
                let account = password_account(h, "refresh-race").await;
                let destructive = json!({ "destructive": { "acknowledge_data_loss": true } });
                let writer =
                    reset_completion_request(h, &account.user, &account.email, destructive);
                account.racing(writer)
            }
            RefreshRacer::PreservingReset => {
                let account = password_account(h, "refresh-race").await;
                let recovery_code = enroll_password_recovery_code(h, &account).await;
                let preserve = json!({ "preserve": { "recovery_code": recovery_code } });
                let writer = reset_completion_request(h, &account.user, &account.email, preserve);
                account.racing(writer)
            }
            RefreshRacer::TokenlessReset => tokenless_reset_race(h).await,
            RefreshRacer::DeleteCurrentKey
            | RefreshRacer::DeleteOtherKey
            | RefreshRacer::DeleteLastKey => passkey_delete_race(h, self).await,
        }
    }

    /// Whether the writer revokes the session the refresh rotates.
    fn revokes_refreshed_session(self) -> bool {
        self != RefreshRacer::DeleteOtherKey
    }
}

/// Signs a passkey account in on a session with a refresh token, and has
/// that session delete a key with its own step-up approval.
async fn passkey_delete_race(h: &Harness, racer: RefreshRacer) -> RefreshRace {
    let mut acct = RaceAccount::new(h, "refresh-race-delete").await;
    let target = match racer {
        RefreshRacer::DeleteOtherKey => acct.add_second_key(h).await,
        RefreshRacer::DeleteCurrentKey => {
            acct.add_second_key(h).await;
            acct.passkey_id
        }
        _ => acct.passkey_id,
    };
    let transport = fresh_transport();
    let session = login_with_passkey(
        &h.app,
        &acct.account.email,
        acct.account.password,
        h.project.client_id,
        transport,
        acct.account.user.uuid,
        &mut acct.account.authenticator,
    )
    .await;
    let access = session["access_token"].as_str().unwrap().to_owned();
    let grant = acct.step_up(h, &access, "delete_passkey", transport).await;
    let writer = v2_request(
        "DELETE",
        &format!("/protected/passkeys/{target}"),
        json!({ "step_up_token": grant }),
        transport,
        Some(&access),
    );
    RefreshRace {
        user: acct.user().clone(),
        sid: durable_session_id(&h.app_state, &access),
        refresh_token: session["refresh_token"].as_str().unwrap().to_owned(),
        writer,
    }
}

async fn enroll_password_recovery_code(h: &Harness, account: &PasswordAccount) -> String {
    let (status, body) = h
        .send(v2_request(
            "POST",
            "/protected/recovery-code/enroll",
            json!({ "current_password": account.password }),
            fresh_transport(),
            Some(&account.access_token),
        ))
        .await;
    assert_eq!(status, StatusCode::OK, "recovery enroll: {body}");
    body["recovery_code"].as_str().unwrap().to_owned()
}

impl PasswordAccount {
    fn racing(self, writer: Request<Body>) -> RefreshRace {
        RefreshRace {
            user: self.user,
            sid: self.sid,
            refresh_token: self.refresh_token,
            writer,
        }
    }
}

/// Signs a passkey account in on a session with a refresh token and prepares
/// a recovery-code reset, which revokes every session without minting one.
async fn tokenless_reset_race(h: &Harness) -> RefreshRace {
    let mut acct = RaceAccount::new(h, "refresh-race-tokenless").await;
    acct.enroll_recovery_code(h).await;
    let session = login_with_passkey(
        &h.app,
        &acct.account.email,
        acct.account.password,
        h.project.client_id,
        fresh_transport(),
        acct.account.user.uuid,
        &mut acct.account.authenticator,
    )
    .await;
    let code = acct.recovery_code.clone().unwrap();
    let writer = acct.reset_completion(h, json!({ "recover_passkeys": { "recovery_code": code } }));
    RefreshRace {
        user: acct.user().clone(),
        sid: durable_session_id(&h.app_state, session["access_token"].as_str().unwrap()),
        refresh_token: session["refresh_token"].as_str().unwrap().to_owned(),
        writer,
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_session_refresh_races_credential_writers_in_both_orders() {
    let Some(h) = Harness::new().await else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let racers = [
        RefreshRacer::FirstEnrollment,
        RefreshRacer::PasswordChange,
        RefreshRacer::DestructiveReset,
        RefreshRacer::PreservingReset,
        RefreshRacer::TokenlessReset,
        RefreshRacer::DeleteCurrentKey,
        RefreshRacer::DeleteOtherKey,
        RefreshRacer::DeleteLastKey,
    ];
    for racer in racers {
        for writer_first in [true, false] {
            let case = format!("{racer:?}, writer_first={writer_first}");
            let race = racer.prepare(&h).await;
            // Refresh never touches `users`, so the writers and the refresh
            // only meet on the session row. Queue them there.
            let barrier = open_session_lock_barrier(&h.database_url, race.sid);
            let refresh = Job::Route(refresh_request(&race.refresh_token));
            let writer = Job::Route(race.writer);
            // Both sides finishing with a definite status also shows neither
            // was aborted as a deadlock victim.
            let (writer_out, refresh_out) = if writer_first {
                run_in_lock_order(&h.app, &h.database_url, barrier, writer, refresh).await
            } else {
                let (refresh, writer) =
                    run_in_lock_order(&h.app, &h.database_url, barrier, refresh, writer).await;
                (writer, refresh)
            };

            assert_eq!(
                writer_out.status,
                StatusCode::OK,
                "{case}: writer: {}",
                writer_out.body
            );
            if writer_first && racer.revokes_refreshed_session() {
                assert_eq!(
                    refresh_out.status,
                    StatusCode::UNAUTHORIZED,
                    "{case}: refresh of a revoked session: {}",
                    refresh_out.body
                );
            } else {
                assert_eq!(
                    refresh_out.status,
                    StatusCode::OK,
                    "{case}: refresh: {}",
                    refresh_out.body
                );
                assert_eq!(
                    minted_session_id(&h.app_state, &refresh_out.body),
                    Some(race.sid),
                    "{case}: refresh rotates the same durable session"
                );
            }
            let active = active_user_session_ids(&h.app_state, &race.user);
            assert_eq!(
                active.contains(&race.sid),
                !racer.revokes_refreshed_session(),
                "{case}: refreshed session active"
            );
            if racer == RefreshRacer::DestructiveReset {
                assert!(
                    !session_row_exists(&h.app_state, race.sid),
                    "{case}: a destructive reset deletes the session history"
                );
            } else {
                let record =
                    read_session_record(&h.app_state, &race.user, race.sid, SessionCategory::User);
                assert_eq!(
                    record.revoked_at.is_some(),
                    racer.revokes_refreshed_session(),
                    "{case}: the writer's effect on the refreshed session is the same in either order"
                );
            }
            match racer {
                RefreshRacer::DestructiveReset | RefreshRacer::PreservingReset => {
                    let minted = minted_session_id(&h.app_state, &writer_out.body)
                        .expect("a token-bearing reset signs in a new session");
                    assert_eq!(
                        active,
                        HashSet::from([minted]),
                        "{case}: only the reset's own session survives"
                    );
                }
                RefreshRacer::TokenlessReset => {
                    assert!(
                        writer_out.body.get("access_token").is_none(),
                        "{case}: {}",
                        writer_out.body
                    );
                    assert!(active.is_empty(), "{case}: every session is revoked");
                }
                RefreshRacer::DeleteCurrentKey
                | RefreshRacer::DeleteOtherKey
                | RefreshRacer::DeleteLastKey => {
                    assert_eq!(
                        writer_out.body["current_session_revoked"],
                        racer.revokes_refreshed_session(),
                        "{case}: {}",
                        writer_out.body
                    );
                    let minted = minted_session_id(&h.app_state, &writer_out.body);
                    assert_eq!(
                        minted.is_some(),
                        racer == RefreshRacer::DeleteLastKey,
                        "{case}: only final-key removal signs in a new session"
                    );
                    if racer == RefreshRacer::DeleteCurrentKey {
                        assert!(
                            active.is_empty(),
                            "{case}: every first-key session is revoked"
                        );
                    }
                    if let Some(minted) = minted {
                        assert_eq!(
                            active,
                            HashSet::from([minted]),
                            "{case}: only the password-only session survives"
                        );
                    }
                }
                RefreshRacer::FirstEnrollment | RefreshRacer::PasswordChange => {}
            }
            let _ = h.app_state.db.delete_user(&race.user);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_password_change_losing_to_first_enrollment_is_a_conflict() {
    let Some(h) = Harness::new().await else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let account = password_account(&h, "change-vs-enroll").await;
    let (status, body) = h
        .send(password_change_request(
            &account,
            "not-the-current-password",
        ))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "wrong password: {body}");

    let password_enc_before = h
        .app_state
        .db
        .get_user_by_uuid(account.user.uuid)
        .unwrap()
        .password_enc;
    let enrollment = first_enrollment_request(&h, &account).await;
    let barrier = open_user_lock_barrier(&h.database_url, account.user.uuid).0;
    let (enroll_out, change_out) = run_in_lock_order(
        &h.app,
        &h.database_url,
        barrier,
        Job::Route(enrollment),
        Job::Route(password_change_request(&account, account.password)),
    )
    .await;
    assert_eq!(enroll_out.status, StatusCode::OK, "{}", enroll_out.body);
    assert_eq!(
        change_out.status,
        StatusCode::CONFLICT,
        "a correct password that loses to enrollment is a conflict: {}",
        change_out.body
    );
    assert_eq!(
        h.app_state
            .db
            .get_user_by_uuid(account.user.uuid)
            .unwrap()
            .password_enc,
        password_enc_before
    );
    assert_eq!(
        h.app_state
            .db
            .count_user_passkeys_for_user(account.user.uuid)
            .unwrap(),
        1
    );
    let _ = h.app_state.db.delete_user(&account.user);
}

/// Calls `commit_passkey_assertion_atomic` for the account's only key with the
/// snapshot the ceremony would have verified at the start.
fn commit_assertion(
    app_state: &AppState,
    acct: &RaceAccount,
    snapshot: &User,
    login: bool,
) -> Result<(), DBError> {
    let passkey = app_state
        .db
        .get_user_passkeys_for_user(snapshot.uuid)
        .unwrap()
        .into_iter()
        .find(|passkey| passkey.id == acct.passkey_id)
        .unwrap();
    let lookup_hash = crate::seed_wrapping::passkey_credential_lookup_hash(
        &app_state.enclave_key,
        snapshot.project_id,
        snapshot.uuid,
        "localhost",
        &acct.account.authenticator.credential_id,
    )
    .unwrap();
    let auth_context = AuthContext::new(AuthMethod::PasswordPasskey, snapshot.project_id, [7; 32]);
    let session = crate::jwt::prepare_durable_user_session(
        snapshot,
        &auth_context,
        app_state,
        None,
        Some(crate::auth_sessions::PasskeySessionAttribution::new(
            passkey.id,
            *lookup_hash.as_bytes(),
        )),
    )
    .unwrap();
    let purpose = if login {
        crate::db::PasskeyAssertionPurpose::Login {
            new_session: &session.row,
        }
    } else {
        crate::db::PasskeyAssertionPurpose::StepUp {
            caller_session_id: acct.caller_sid,
            expected_email: snapshot.email.as_deref(),
        }
    };
    app_state.db.commit_passkey_assertion_atomic(
        crate::db::PasskeyAssertionCommit {
            user_id: snapshot.uuid,
            project_id: snapshot.project_id,
            expected_password_enc: snapshot.password_enc.as_deref().unwrap(),
            passkey_id: passkey.id,
            credential_lookup_hash: lookup_hash.as_bytes(),
            sign_count: u32::try_from(passkey.sign_count).unwrap() + 5,
            asserted_backup_eligible: passkey.backup_eligible,
            backup_state: passkey.backup_state,
        },
        purpose,
        &app_state.app_mode.to_string(),
        &app_state.enclave_key,
        session.approved_at,
    )
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_assertion_commit_rejects_a_key_whose_identity_changed() {
    let Some(h) = Harness::new().await else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    for login in [true, false] {
        let acct = RaceAccount::new(&h, "pk-commit-identity").await;
        let snapshot = h.app_state.db.get_user_by_uuid(acct.user().uuid).unwrap();
        // Same row id, different credential: the authenticated lookup hash
        // the ceremony matched no longer belongs to this row.
        diesel::update(user_passkeys::table.filter(user_passkeys::id.eq(acct.passkey_id)))
            .set(user_passkeys::credential_id.eq(Uuid::new_v4().as_bytes().to_vec()))
            .execute(&mut h.app_state.db.get_pool().get().unwrap())
            .unwrap();
        let usage_before = passkey_usage(&h.app_state, acct.passkey_id);
        let sessions_before = active_user_session_ids(&h.app_state, &snapshot);

        let result = commit_assertion(&h.app_state, &acct, &snapshot, login);
        assert!(
            matches!(result, Err(DBError::StaleCredentialState)),
            "login={login}: {result:?}"
        );
        assert_eq!(passkey_usage(&h.app_state, acct.passkey_id), usage_before);
        assert_eq!(
            active_user_session_ids(&h.app_state, &snapshot),
            sessions_before
        );
        let _ = h.app_state.db.delete_user(&snapshot);
    }
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_step_up_commit_rechecks_credentials_while_the_caller_stays_signed_in() {
    let Some(h) = Harness::new().await else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    for changed in ["password_enc", "email"] {
        let acct = RaceAccount::new(&h, "pk-commit-recheck").await;
        let snapshot = h.app_state.db.get_user_by_uuid(acct.user().uuid).unwrap();
        let target = crate::models::schema::users::table
            .filter(crate::models::schema::users::uuid.eq(snapshot.uuid));
        let conn = &mut h.app_state.db.get_pool().get().unwrap();
        match changed {
            "password_enc" => diesel::update(target)
                .set(crate::models::schema::users::password_enc.eq(Some(vec![0x5A; 48])))
                .execute(conn),
            _ => diesel::update(target)
                .set(
                    crate::models::schema::users::email
                        .eq(format!("changed-{}@example.com", Uuid::new_v4())),
                )
                .execute(conn),
        }
        .unwrap();
        let usage_before = passkey_usage(&h.app_state, acct.passkey_id);

        let result = commit_assertion(&h.app_state, &acct, &snapshot, false);
        assert!(
            matches!(result, Err(DBError::StaleCredentialState)),
            "{changed}: {result:?}"
        );
        assert_eq!(passkey_usage(&h.app_state, acct.passkey_id), usage_before);
        assert!(
            active_user_session_ids(&h.app_state, &snapshot).contains(&acct.caller_sid),
            "{changed}: the caller stays signed in, so only the recheck can reject"
        );
        let _ = h.app_state.db.delete_user(&snapshot);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_step_up_races_deleting_its_key_from_a_session_on_another_key() {
    let Some(h) = Harness::new().await else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    for order in [CommitOrder::InvalidationFirst, CommitOrder::OperationFirst] {
        let mut acct = RaceAccount::new(&h, "pk-two-key-race").await;
        let user_id = acct.user().uuid;
        let mut backup =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        enroll_additional_passkey(
            &h.app,
            &acct.caller_token,
            acct.account.password,
            "Backup",
            fresh_transport(),
            user_id,
            &mut acct.account.authenticator,
            &backup,
        )
        .await;

        // The caller signs in with the backup key, so deleting the first key
        // leaves the caller's session active.
        let caller_transport = fresh_transport();
        let caller = login_with_passkey(
            &h.app,
            &acct.account.email,
            acct.account.password,
            h.project.client_id,
            caller_transport,
            user_id,
            &mut backup,
        )
        .await["access_token"]
            .as_str()
            .unwrap()
            .to_owned();
        let caller_sid = durable_session_id(&h.app_state, &caller);

        let deleter_transport = fresh_transport();
        let deleter = login_with_passkey(
            &h.app,
            &acct.account.email,
            acct.account.password,
            h.project.client_id,
            deleter_transport,
            user_id,
            &mut backup,
        )
        .await["access_token"]
            .as_str()
            .unwrap()
            .to_owned();
        let grant = complete_passkey_step_up(
            &h.app,
            &deleter,
            acct.account.password,
            "delete_passkey",
            deleter_transport,
            user_id,
            &mut backup,
        )
        .await["step_up_token"]
            .as_str()
            .unwrap()
            .to_owned();
        let delete = Job::Route(v2_request(
            "DELETE",
            &format!("/protected/passkeys/{}", acct.passkey_id),
            json!({ "step_up_token": grant }),
            deleter_transport,
            Some(&deleter),
        ));

        // Step up on the backup-key session while asserting the key being
        // deleted.
        let (status, start) = h
            .send(v2_request(
                "POST",
                "/protected/passkeys/step-up/start",
                json!({ "action": "change_password", "current_password": acct.account.password }),
                caller_transport,
                Some(&caller),
            ))
            .await;
        assert_eq!(status, StatusCode::OK, "step-up start: {start}");
        let step_up = Job::Route(Operation::StepUp.assertion_request(
            &mut acct,
            &start,
            caller_transport,
            Some(&caller),
        ));
        let usage_before = passkey_usage(&h.app_state, acct.passkey_id);

        let barrier = open_user_lock_barrier(&h.database_url, user_id).0;
        let (step_up_out, delete_out) = match order {
            CommitOrder::InvalidationFirst => {
                let (delete, step_up) =
                    run_in_lock_order(&h.app, &h.database_url, barrier, delete, step_up).await;
                (step_up, delete)
            }
            CommitOrder::OperationFirst => {
                run_in_lock_order(&h.app, &h.database_url, barrier, step_up, delete).await
            }
        };
        assert_eq!(
            delete_out.status,
            StatusCode::OK,
            "{order:?}: {}",
            delete_out.body
        );
        assert!(
            active_user_session_ids(&h.app_state, acct.user()).contains(&caller_sid),
            "{order:?}: deleting another key keeps the caller signed in"
        );
        match order {
            CommitOrder::InvalidationFirst => {
                assert_eq!(
                    step_up_out.status,
                    StatusCode::CONFLICT,
                    "a step-up whose key was deleted first is a conflict: {}",
                    step_up_out.body
                );
                assert!(step_up_out.body.get("step_up_token").is_none());
                assert!(usage_before.is_some());
            }
            CommitOrder::OperationFirst => {
                assert_eq!(
                    step_up_out.status,
                    StatusCode::OK,
                    "step-up: {}",
                    step_up_out.body
                );
                assert!(step_up_out.body["step_up_token"].is_string());
            }
        }
        assert!(passkey_usage(&h.app_state, acct.passkey_id).is_none());
        let _ = h.app_state.db.delete_user(acct.user());
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_rename_races_deleting_target_key_from_another_key_session() {
    let Some(h) = Harness::new().await else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    for order in [CommitOrder::InvalidationFirst, CommitOrder::OperationFirst] {
        let mut acct = RaceAccount::new(&h, "pk-rename-two-key-race").await;
        let user_id = acct.user().uuid;
        let mut backup =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        enroll_additional_passkey(
            &h.app,
            &acct.caller_token,
            acct.account.password,
            "Backup",
            fresh_transport(),
            user_id,
            &mut acct.account.authenticator,
            &backup,
        )
        .await;

        let caller_transport = fresh_transport();
        let caller = login_with_passkey(
            &h.app,
            &acct.account.email,
            acct.account.password,
            h.project.client_id,
            caller_transport,
            user_id,
            &mut backup,
        )
        .await["access_token"]
            .as_str()
            .unwrap()
            .to_owned();
        let caller_sid = durable_session_id(&h.app_state, &caller);

        let deleter_transport = fresh_transport();
        let deleter = login_with_passkey(
            &h.app,
            &acct.account.email,
            acct.account.password,
            h.project.client_id,
            deleter_transport,
            user_id,
            &mut backup,
        )
        .await["access_token"]
            .as_str()
            .unwrap()
            .to_owned();
        let grant = complete_passkey_step_up(
            &h.app,
            &deleter,
            acct.account.password,
            "delete_passkey",
            deleter_transport,
            user_id,
            &mut backup,
        )
        .await["step_up_token"]
            .as_str()
            .unwrap()
            .to_owned();

        let delete = Job::Route(v2_request(
            "DELETE",
            &format!("/protected/passkeys/{}", acct.passkey_id),
            json!({ "step_up_token": grant }),
            deleter_transport,
            Some(&deleter),
        ));
        let rename = Job::Route(v2_request(
            "PATCH",
            &format!("/protected/passkeys/{}", acct.passkey_id),
            json!({ "label": RENAMED_RACE_LABEL }),
            caller_transport,
            Some(&caller),
        ));

        let barrier = open_user_lock_barrier(&h.database_url, user_id).0;
        let (rename_out, delete_out) = match order {
            CommitOrder::InvalidationFirst => {
                let (delete, rename) =
                    run_in_lock_order(&h.app, &h.database_url, barrier, delete, rename).await;
                (rename, delete)
            }
            CommitOrder::OperationFirst => {
                run_in_lock_order(&h.app, &h.database_url, barrier, rename, delete).await
            }
        };
        assert_eq!(
            delete_out.status,
            StatusCode::OK,
            "{order:?}: {}",
            delete_out.body
        );
        assert!(
            active_user_session_ids(&h.app_state, acct.user()).contains(&caller_sid),
            "{order:?}: deleting another key keeps the caller signed in"
        );
        match order {
            CommitOrder::InvalidationFirst => {
                assert_eq!(
                    rename_out.status,
                    StatusCode::NOT_FOUND,
                    "renaming a passkey deleted first while caller stays active returns 404: {}",
                    rename_out.body
                );
            }
            CommitOrder::OperationFirst => {
                assert_eq!(
                    rename_out.status,
                    StatusCode::OK,
                    "rename: {}",
                    rename_out.body
                );
                assert_eq!(rename_out.body["passkey"]["label"], RENAMED_RACE_LABEL);
            }
        }
        assert!(passkey_label(&h.app_state, acct.passkey_id).is_none());
        let _ = h.app_state.db.delete_user(acct.user());
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_rename_rejects_concurrent_inventory_corruption_with_conflict() {
    let Some(h) = Harness::new().await else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let acct = RaceAccount::new(&h, "pk-rename-corrupt-race").await;
    let user_id = acct.user().uuid;
    let label_before = passkey_label(&h.app_state, acct.passkey_id);

    // Queue a DB write that introduces a mixed standalone password wrap under
    // the user lock while the caller session stays active, proving the in-tx
    // bijection recheck fails with 409 even after the route precheck passed.
    let app_state = h.app_state.clone();
    let corrupt_inventory = Job::Db(Box::new(move || {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        conn.transaction::<_, DBError, _>(|conn| {
            crate::models::schema::users::table
                .filter(crate::models::schema::users::uuid.eq(user_id))
                .select(crate::models::schema::users::id)
                .for_update()
                .first::<i32>(conn)?;
            let mixed_wrap = crate::models::user_seed_wrappings::NewUserSeedWrapping {
                user_id,
                credential_kind: CredentialKind::Password.as_str().to_owned(),
                credential_lookup_hash: vec![0x42; 32],
                seed_enc: vec![0x24; 64],
                wrapping_version: 1,
            };
            mixed_wrap.insert(conn)?;
            Ok(())
        })
    }));
    let rename = Job::Route(v2_request(
        "PATCH",
        &format!("/protected/passkeys/{}", acct.passkey_id),
        json!({ "label": RENAMED_RACE_LABEL }),
        fresh_transport(),
        Some(&acct.caller_token),
    ));

    let barrier = open_user_lock_barrier(&h.database_url, user_id).0;
    let (corrupt_out, rename_out) =
        run_in_lock_order(&h.app, &h.database_url, barrier, corrupt_inventory, rename).await;
    assert_eq!(corrupt_out.status, StatusCode::OK, "{}", corrupt_out.body);
    assert_eq!(
        rename_out.status,
        StatusCode::CONFLICT,
        "corrupted inventory under lock must fail closed with 409: {}",
        rename_out.body
    );
    assert_eq!(passkey_label(&h.app_state, acct.passkey_id), label_before);
    assert!(
        active_user_session_ids(&h.app_state, acct.user()).contains(&acct.caller_sid),
        "caller session stays active so only the in-tx inventory check rejects"
    );

    let _ = h.app_state.db.delete_user(acct.user());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_rename_rejects_oauth_linked_after_the_route_precheck() {
    let Some(h) = Harness::new().await else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let acct = RaceAccount::new(&h, "pk-rename-oauth-race").await;
    let user_id = acct.user().uuid;
    let label_before = passkey_label(&h.app_state, acct.passkey_id);
    let google = h
        .app_state
        .db
        .get_oauth_provider_by_name("google")
        .unwrap()
        .unwrap();

    // The link queues on the user lock first, so the rename's route precheck
    // still sees a password-only account and only the commit-time recheck
    // can see the new OAuth connection.
    let app_state = h.app_state.clone();
    let link_oauth = Job::Db(Box::new(move || {
        let conn = &mut app_state.db.get_pool().get().unwrap();
        conn.transaction::<_, DBError, _>(|conn| {
            crate::models::schema::users::table
                .filter(crate::models::schema::users::uuid.eq(user_id))
                .select(crate::models::schema::users::id)
                .for_update()
                .first::<i32>(conn)?;
            diesel::insert_into(crate::models::schema::user_oauth_connections::table)
                .values(crate::models::oauth::NewUserOAuthConnection {
                    user_id,
                    provider_id: google.id,
                    provider_user_id: format!("rename-race-{user_id}"),
                    access_token_enc: Vec::new(),
                    refresh_token_enc: None,
                    expires_at: None,
                })
                .execute(conn)?;
            Ok(())
        })
    }));
    let rename = Job::Route(v2_request(
        "PATCH",
        &format!("/protected/passkeys/{}", acct.passkey_id),
        json!({ "label": RENAMED_RACE_LABEL }),
        fresh_transport(),
        Some(&acct.caller_token),
    ));

    let barrier = open_user_lock_barrier(&h.database_url, user_id).0;
    let (link_out, rename_out) =
        run_in_lock_order(&h.app, &h.database_url, barrier, link_oauth, rename).await;
    assert_eq!(link_out.status, StatusCode::OK, "{}", link_out.body);
    assert_eq!(
        rename_out.status,
        StatusCode::CONFLICT,
        "an OAuth link committed before the rename must fail it: {}",
        rename_out.body
    );
    assert_eq!(passkey_label(&h.app_state, acct.passkey_id), label_before);

    let _ = h.app_state.db.delete_user(acct.user());
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_passkey_delete_last_key_rolls_back_when_replacement_session_insert_fails() {
    let Some(h) = Harness::new().await else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let mut acct = RaceAccount::new(&h, "pk-delete-last-rollback").await;
    let (sibling_token, _) = acct.sibling_session(&h).await;
    let sibling_sid = durable_session_id(&h.app_state, &sibling_token);
    let user = h.app_state.db.get_user_by_uuid(acct.user().uuid).unwrap();

    let (caller_claims, _) =
        validate_token_with_iat(&acct.caller_token, &h.app_state, TRANSPORT_V2_USER_ACCESS)
            .unwrap();
    let seed = h
        .app_state
        .decrypt_seed_for_auth_context(&user, &AuthContext::from_claims(&caller_claims).unwrap())
        .unwrap();
    let password = h
        .app_state
        .verify_user_password(&user, acct.account.password.to_owned())
        .await
        .unwrap()
        .unwrap();
    let password_wrap = h
        .app_state
        .new_password_seed_wrapping_for_user(&user, &password.verifier, &seed)
        .unwrap();
    let password_context = h
        .app_state
        .password_auth_context_for_user(&user, &password.verifier)
        .unwrap();
    let replacement = crate::jwt::prepare_durable_user_session(
        &user,
        &password_context,
        &h.app_state,
        None,
        None,
    )
    .unwrap();
    let lookup = crate::seed_wrapping::passkey_credential_lookup_hash(
        &h.app_state.enclave_key,
        user.project_id,
        user.uuid,
        "localhost",
        &acct.account.authenticator.credential_id,
    )
    .unwrap();

    // Reusing a live session ID makes the replacement insert fail after the
    // key, wraps, legacy cutoff, and session revocations were written.
    let mut colliding_row = replacement.row.clone();
    colliding_row.session_id = sibling_sid;
    let sessions_before = active_user_session_ids(&h.app_state, &user);
    let err = h
        .app_state
        .db
        .delete_last_passkey_atomic(
            user.uuid,
            user.project_id,
            acct.caller_sid,
            user.email.as_deref(),
            &password.password_enc,
            acct.passkey_id,
            lookup.as_bytes(),
            acct.passkey_id,
            lookup.as_bytes(),
            password_wrap,
            &colliding_row,
            &h.app_state.app_mode.to_string(),
            &h.app_state.enclave_key,
            replacement.approved_at,
        )
        .unwrap_err();
    assert!(
        matches!(err, DBError::AuthSessionAlreadyExists),
        "expected a session ID collision, got: {err:?}"
    );

    let reloaded = h.app_state.db.get_user_by_uuid(user.uuid).unwrap();
    assert_eq!(
        reloaded.legacy_tokens_revoked_before,
        user.legacy_tokens_revoked_before
    );
    assert_eq!(
        passkey_ids(&h.app_state, &user),
        HashSet::from([acct.passkey_id])
    );
    for (kind, expected) in [
        (CredentialKind::PasswordPasskey, 1),
        (CredentialKind::Password, 0),
    ] {
        assert_eq!(
            h.app_state
                .db
                .get_user_seed_wrappings_for_user_and_kind(user.uuid, kind.as_str())
                .unwrap()
                .len(),
            expected,
            "{kind:?} wraps"
        );
    }
    assert_eq!(
        active_user_session_ids(&h.app_state, &user),
        sessions_before
    );
    let _ = h.app_state.db.delete_user(&user);
}
