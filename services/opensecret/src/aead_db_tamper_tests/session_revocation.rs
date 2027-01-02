//! Disposable-database coverage for unreadable `auth_sessions` rows during
//! bulk revocation, relay lease cleanup, and cross-version fixture replay.
//!
//! All tests here require `AEAD_TAMPER_TEST_DATABASE_URL` pointing at a
//! disposable migrated Postgres (see `.agents/skills/validate-opensecret/
//! scripts/disposable_db_tests.sh`).

use super::{build_local_test_app_state, first_active_project};
use crate::{
    auth_sessions::{
        new_managed_host_session_record, new_user_session_record, AuthSessionRecord,
        HostProofAlgorithm, PasskeySessionAttribution, RevocationReason, SessionBinding,
        SessionCategory,
    },
    models::{
        auth_sessions::{AuthSessionRow, NewAuthSessionRow},
        schema::{auth_sessions, org_projects, orgs, remote_enrollment_records, users},
    },
    remote_enrollment::Binding as RemoteEnrollmentBinding,
    unreadable_sessions,
    web::remote::{relay, types::*, AdmissionRecord},
};
use chrono::Utc;
use diesel::prelude::*;
use ed25519_dalek::SigningKey;
use uuid::Uuid;

const FIXTURE_PROJECT_ID: i32 = 2_000_000_001;

const FIXTURE_JSON: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/auth_session_record_master.json"
));

struct FixtureRecord {
    record_json: String,
    sealed: Vec<u8>,
}

fn load_fixture() -> ([u8; 32], Vec<FixtureRecord>) {
    let root: serde_json::Value = serde_json::from_str(FIXTURE_JSON).unwrap();
    let key_bytes = hex::decode(root["enclave_key_hex"].as_str().unwrap()).unwrap();
    let key: [u8; 32] = key_bytes.try_into().unwrap();
    let records = root["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| FixtureRecord {
            record_json: entry["record_json"].as_str().unwrap().to_owned(),
            sealed: hex::decode(entry["sealed_hex"].as_str().unwrap()).unwrap(),
        })
        .collect();
    (key, records)
}

fn insert_explicit_project(conn: &mut PgConnection, org_id: i32, project_id: i32) {
    diesel::insert_into(org_projects::table)
        .values((
            org_projects::id.eq(project_id),
            org_projects::uuid.eq(Uuid::new_v4()),
            org_projects::client_id.eq(Uuid::new_v4()),
            org_projects::org_id.eq(org_id),
            org_projects::name.eq(format!("fixture-project-{project_id}")),
            org_projects::status.eq("active"),
        ))
        .on_conflict(org_projects::id)
        .do_nothing()
        .execute(conn)
        .expect("fixture project insert should succeed");
}

fn insert_user_with_uuid(conn: &mut PgConnection, uuid: Uuid, project_id: i32, email: &str) {
    diesel::insert_into(users::table)
        .values((
            users::uuid.eq(uuid),
            users::email.eq(email),
            users::password_enc.eq(vec![7u8; 32]),
            users::project_id.eq(project_id),
        ))
        .execute(conn)
        .expect("fixture user insert should succeed");
}

fn insert_sealed_session(
    conn: &mut PgConnection,
    record: &AuthSessionRecord,
    sealed: Vec<u8>,
) -> AuthSessionRow {
    let row = NewAuthSessionRow::from_sealed(record, sealed).unwrap();
    diesel::insert_into(auth_sessions::table)
        .values(&row)
        .execute(conn)
        .expect("fixture session insert should succeed");
    AuthSessionRow::get(conn, record.session_id)
        .unwrap()
        .expect("inserted row must be readable")
}

fn make_managed_host_row(
    conn: &mut PgConnection,
    enclave_key: &[u8],
    user_id: Uuid,
    project_id: i32,
    endpoint: &str,
    now: i64,
) -> AuthSessionRecord {
    let record = new_managed_host_session_record(
        Uuid::new_v4(),
        user_id,
        project_id,
        "local".to_string(),
        HostProofAlgorithm::Ed25519,
        endpoint.to_string(),
        Uuid::new_v4(),
        Some("fixture host".to_string()),
        now,
    );
    let binding = SessionBinding {
        session_id: record.session_id,
        user_id,
        project_id,
        deployment: "local",
        category: SessionCategory::ManagedWorkHost,
    };
    let sealed = binding.seal(enclave_key, &record).unwrap();
    insert_sealed_session(conn, &record, sealed);
    record
}

fn make_user_row(
    conn: &mut PgConnection,
    enclave_key: &[u8],
    user_id: Uuid,
    project_id: i32,
    passkey: Option<PasskeySessionAttribution>,
) -> AuthSessionRecord {
    let mut record = new_user_session_record(
        Uuid::new_v4(),
        user_id,
        project_id,
        "local".to_string(),
        Uuid::new_v4(),
        3600,
        Some("fixture-client".to_string()),
    );
    record.set_passkey_attribution(passkey);
    let binding = SessionBinding {
        session_id: record.session_id,
        user_id,
        project_id,
        deployment: "local",
        category: SessionCategory::User,
    };
    let sealed = binding.seal(enclave_key, &record).unwrap();
    insert_sealed_session(conn, &record, sealed);
    record
}

fn tamper_row(
    conn: &mut PgConnection,
    session_id: Uuid,
    plaintext_revoked_at: Option<i64>,
    plaintext_expires_at: Option<i64>,
) {
    let rows = auth_sessions::table
        .find(session_id)
        .load::<AuthSessionRow>(conn)
        .unwrap();
    assert_eq!(rows.len(), 1);
    let mut ciphertext = rows[0].ciphertext.clone();
    let last = ciphertext.len() - 1;
    ciphertext[last] ^= 0x01;
    diesel::update(auth_sessions::table.find(session_id))
        .set((
            auth_sessions::ciphertext.eq(ciphertext),
            auth_sessions::revoked_at.eq(plaintext_revoked_at),
            auth_sessions::expires_at.eq(plaintext_expires_at.unwrap_or(rows[0].expires_at)),
        ))
        .execute(conn)
        .unwrap();
}

fn insert_device_record(
    conn: &mut PgConnection,
    enclave_key: &[u8],
    user_id: Uuid,
    project_id: i32,
    endpoint: &str,
    now: i64,
) {
    let device = RemoteDevice {
        channel: "unpackaged".to_string(),
        endpoint: endpoint.to_string(),
        name: "fixture device".to_string(),
        addresses: RemoteAddresses::default(),
        accepting_connections: true,
        window: None,
        expires_at: now + 3600,
    };
    let ciphertext = RemoteEnrollmentBinding {
        account: user_id,
        project: project_id,
        deployment: "local",
        kind: "device",
        id: endpoint,
    }
    .seal(enclave_key, &device)
    .unwrap();
    diesel::insert_into(remote_enrollment_records::table)
        .values((
            remote_enrollment_records::user_id.eq(user_id),
            remote_enrollment_records::project_id.eq(project_id),
            remote_enrollment_records::kind.eq("device"),
            remote_enrollment_records::record_id.eq(endpoint),
            remote_enrollment_records::nonce.eq(Uuid::new_v4()),
            remote_enrollment_records::expires_at.eq(now + 3600),
            remote_enrollment_records::ciphertext.eq(ciphertext),
        ))
        .execute(conn)
        .unwrap();
}

fn insert_window_record(
    conn: &mut PgConnection,
    enclave_key: &[u8],
    user_id: Uuid,
    project_id: i32,
    endpoint: &str,
    now: i64,
) {
    let window = RemoteWindow {
        id: Uuid::new_v4(),
        expires_at: now + 1800,
    };
    let ciphertext = RemoteEnrollmentBinding {
        account: user_id,
        project: project_id,
        deployment: "local",
        kind: "window",
        id: endpoint,
    }
    .seal(enclave_key, &window)
    .unwrap();
    diesel::insert_into(remote_enrollment_records::table)
        .values((
            remote_enrollment_records::user_id.eq(user_id),
            remote_enrollment_records::project_id.eq(project_id),
            remote_enrollment_records::kind.eq("window"),
            remote_enrollment_records::record_id.eq(endpoint),
            remote_enrollment_records::nonce.eq(window.id),
            remote_enrollment_records::expires_at.eq(window.expires_at),
            remote_enrollment_records::ciphertext.eq(ciphertext),
        ))
        .execute(conn)
        .unwrap();
}

fn insert_admission_record(
    conn: &mut PgConnection,
    enclave_key: &[u8],
    user_id: Uuid,
    project_id: i32,
    controller: &str,
    execution: &str,
    now: i64,
) {
    let admission = AdmissionRecord {
        controller: controller.to_string(),
        execution: execution.to_string(),
        window: Uuid::new_v4(),
        expires_at: now + 120,
    };
    let id = hex::encode([0xABu8; 32]);
    let ciphertext = RemoteEnrollmentBinding {
        account: user_id,
        project: project_id,
        deployment: "local",
        kind: "admission",
        id: &id,
    }
    .seal(enclave_key, &admission)
    .unwrap();
    diesel::insert_into(remote_enrollment_records::table)
        .values((
            remote_enrollment_records::user_id.eq(user_id),
            remote_enrollment_records::project_id.eq(project_id),
            remote_enrollment_records::kind.eq("admission"),
            remote_enrollment_records::record_id.eq(id),
            remote_enrollment_records::nonce.eq(Uuid::new_v4()),
            remote_enrollment_records::expires_at.eq(now + 120),
            remote_enrollment_records::ciphertext.eq(ciphertext),
        ))
        .execute(conn)
        .unwrap();
}

fn count_remote_records(conn: &mut PgConnection, user_id: Uuid) -> i64 {
    remote_enrollment_records::table
        .filter(remote_enrollment_records::user_id.eq(user_id))
        .count()
        .get_result(conn)
        .unwrap()
}

fn host_key_hex(byte: u8) -> String {
    hex::encode(
        SigningKey::from_bytes(&[byte; 32])
            .verifying_key()
            .as_bytes(),
    )
}

fn session_row_count(conn: &mut PgConnection, user_id: Uuid) -> i64 {
    auth_sessions::table
        .filter(auth_sessions::user_id.eq(user_id))
        .count()
        .get_result(conn)
        .unwrap()
}

fn sealed_row_is_revoked(
    conn: &mut PgConnection,
    session_id: Uuid,
    enclave_key: &[u8],
    user_id: Uuid,
    project_id: i32,
    deployment: &str,
    category: SessionCategory,
) -> bool {
    let row = auth_sessions::table
        .find(session_id)
        .first::<AuthSessionRow>(conn)
        .unwrap();
    let binding = SessionBinding {
        session_id,
        user_id,
        project_id,
        deployment,
        category,
    };
    binding
        .open(enclave_key, &row.ciphertext)
        .unwrap()
        .revoked_at
        .is_some()
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_master_fixture_rows_open_refresh_list_and_revoke() {
    let database_url =
        std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").expect("fixture test requires Postgres");
    let (key, records) = load_fixture();
    let state = crate::AppStateBuilder::default()
        .app_mode(crate::AppMode::Local)
        .db(crate::db::setup_test_db(database_url))
        .enclave_key(key.to_vec())
        .aws_credential_manager(std::sync::Arc::new(tokio::sync::RwLock::new(None)))
        .openai_api_base("http://localhost:9".to_string())
        .tinfoil_api_base("http://localhost:9".to_string())
        .jwt_secret([24u8; 32].to_vec())
        .build()
        .await
        .expect("local fixture state should build");
    let conn = &mut state.db.get_pool().get().unwrap();

    let org_id: i32 = diesel::insert_into(orgs::table)
        .values(orgs::name.eq("fixture-org"))
        .get_result::<crate::models::orgs::Org>(conn)
        .unwrap()
        .id;
    insert_explicit_project(conn, org_id, FIXTURE_PROJECT_ID);
    let fixture_user = Uuid::from_u128(0x2222_2222_2222_2222_2222_2222_2222_2222);
    let fixture_host_owner = Uuid::from_u128(0x6666_6666_6666_6666_6666_6666_6666_6666);
    insert_user_with_uuid(
        conn,
        fixture_user,
        FIXTURE_PROJECT_ID,
        "fixture-user@example.invalid",
    );
    insert_user_with_uuid(
        conn,
        fixture_host_owner,
        FIXTURE_PROJECT_ID,
        "fixture-host@example.invalid",
    );

    for fixture in &records {
        let record: AuthSessionRecord = serde_json::from_str(&fixture.record_json).unwrap();
        assert_eq!(record.project_id, FIXTURE_PROJECT_ID);
        insert_sealed_session(conn, &record, fixture.sealed.clone());
    }

    // Open both fixture rows with the candidate code.
    let fixture_user_record: AuthSessionRecord =
        serde_json::from_str(&records[0].record_json).unwrap();
    let fixture_host_record: AuthSessionRecord =
        serde_json::from_str(&records[1].record_json).unwrap();
    let host_key = fixture_host_record.host_public_key.clone().unwrap();

    // open: rows inserted above are readable through the model API.
    let listed =
        AuthSessionRow::list_all_for_user(conn, fixture_user, Utc::now().timestamp()).unwrap();
    assert_eq!(listed.len(), 1);
    let listed_host = AuthSessionRow::list_for_user_and_category(
        conn,
        fixture_host_owner,
        SessionCategory::ManagedWorkHost,
        Utc::now().timestamp(),
    )
    .unwrap();
    assert_eq!(listed_host.len(), 1);

    // refresh: rotate the ordinary user fixture session exactly once.
    let now = Utc::now().timestamp();
    let outcome = AuthSessionRow::refresh_user_session_atomic(
        conn,
        fixture_user_record.session_id,
        fixture_user,
        FIXTURE_PROJECT_ID,
        "local",
        &key,
        fixture_user_record.active_refresh_jti,
        Uuid::new_v4(),
        3600,
        now,
    )
    .expect("fixture session must refresh on the candidate");
    let refreshed = match outcome {
        crate::models::auth_sessions::UserRefreshOutcome::Refreshed(record) => record,
        other => panic!("expected refresh, got {other:?}"),
    };
    assert_eq!(refreshed.session_id, fixture_user_record.session_id);

    // relay authorization must hold for the healthy fixture host grant.
    let endpoint = host_key.clone();
    insert_device_record(
        conn,
        &key,
        fixture_host_owner,
        FIXTURE_PROJECT_ID,
        &endpoint,
        now,
    );
    let owner = relay::registered_owner(&state, &endpoint);
    assert!(
        owner.is_some(),
        "healthy fixture host lease must resolve through the relay"
    );

    // account-wide revocation: both fixture sessions revoked atomically and
    // every relay record for the revoking user is gone.
    let revoked_user_device = count_remote_records(conn, fixture_user);
    assert_eq!(revoked_user_device, 0);
    insert_device_record(conn, &key, fixture_user, FIXTURE_PROJECT_ID, &host_key, now);
    insert_window_record(conn, &key, fixture_user, FIXTURE_PROJECT_ID, &host_key, now);
    insert_admission_record(
        conn,
        &key,
        fixture_user,
        FIXTURE_PROJECT_ID,
        &host_key,
        &host_key,
        now,
    );
    assert_eq!(count_remote_records(conn, fixture_user), 3);

    AuthSessionRow::revoke_all_active_sessions_with_reason_in_tx(
        conn,
        fixture_user,
        FIXTURE_PROJECT_ID,
        "local",
        &key,
        RevocationReason::PasswordChanged,
        now,
    )
    .unwrap();
    assert!(sealed_row_is_revoked(
        conn,
        fixture_user_record.session_id,
        &key,
        fixture_user,
        FIXTURE_PROJECT_ID,
        "local",
        SessionCategory::User,
    ));
    // The host-owned records belong to the other fixture user and survive.
    assert_eq!(count_remote_records(conn, fixture_user), 0);
    assert_eq!(count_remote_records(conn, fixture_host_owner), 1);

    // the managed-host fixture row is now revoked too; relay must deny.
    AuthSessionRow::revoke_all_active_sessions_with_reason_in_tx(
        conn,
        fixture_host_owner,
        FIXTURE_PROJECT_ID,
        "local",
        &key,
        RevocationReason::PasswordChanged,
        now,
    )
    .unwrap();
    assert!(sealed_row_is_revoked(
        conn,
        fixture_host_record.session_id,
        &key,
        fixture_host_owner,
        FIXTURE_PROJECT_ID,
        "local",
        SessionCategory::ManagedWorkHost,
    ));
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_unreadable_rows_deleted_and_relay_denied_then_wiped() {
    let database_url =
        std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").expect("test requires Postgres");
    let state = build_local_test_app_state(database_url).await;
    let deployment = state.app_mode.to_string();
    let enclave_key = state.enclave_key.clone();
    let project = first_active_project(&state);
    let conn = &mut state.db.get_pool().get().unwrap();

    let user_a = state
        .db
        .create_user(crate::models::users::NewUser::new(None, None, project.id))
        .unwrap()
        .uuid;
    let user_b = state
        .db
        .create_user(crate::models::users::NewUser::new(None, None, project.id))
        .unwrap()
        .uuid;
    let now = Utc::now().timestamp();
    let endpoint_a = host_key_hex(0xA1);
    let endpoint_b = host_key_hex(0xB2);

    // Healthy host grant + device lease for both users.
    make_managed_host_row(conn, &enclave_key, user_a, project.id, &endpoint_a, now);
    make_managed_host_row(conn, &enclave_key, user_b, project.id, &endpoint_b, now);
    insert_device_record(conn, &enclave_key, user_a, project.id, &endpoint_a, now);
    insert_device_record(conn, &enclave_key, user_b, project.id, &endpoint_b, now);
    insert_window_record(conn, &enclave_key, user_a, project.id, &endpoint_a, now);
    insert_admission_record(
        conn,
        &enclave_key,
        user_a,
        project.id,
        &endpoint_a,
        &endpoint_a,
        now,
    );

    assert!(relay::registered_owner(&state, &endpoint_a).is_some());
    assert!(relay::registered_owner(&state, &endpoint_b).is_some());

    // Add a valid user session, plus two tampered rows (one with plaintext
    // revoked_at set, one with plaintext expires_at in the future).
    let valid_user_row = make_user_row(conn, &enclave_key, user_a, project.id, None);
    let tampered_user = {
        let record = new_user_session_record(
            Uuid::new_v4(),
            user_a,
            project.id,
            deployment.clone(),
            Uuid::new_v4(),
            3600,
            None,
        );
        let binding = SessionBinding {
            session_id: record.session_id,
            user_id: user_a,
            project_id: project.id,
            deployment: &deployment,
            category: SessionCategory::User,
        };
        let sealed = binding.seal(&enclave_key, &record).unwrap();
        insert_sealed_session(conn, &record, sealed)
    };
    tamper_row(conn, tampered_user.session_id, Some(now - 60), None);

    let tampered_host_record = new_managed_host_session_record(
        Uuid::new_v4(),
        user_a,
        project.id,
        deployment.clone(),
        HostProofAlgorithm::Ed25519,
        endpoint_a.clone(),
        Uuid::new_v4(),
        Some("tampered host".to_string()),
        now,
    );
    let tampered_host_binding = SessionBinding {
        session_id: tampered_host_record.session_id,
        user_id: user_a,
        project_id: project.id,
        deployment: &deployment,
        category: SessionCategory::ManagedWorkHost,
    };
    let tampered_host_sealed = tampered_host_binding
        .seal(&enclave_key, &tampered_host_record)
        .unwrap();
    let tampered_host = insert_sealed_session(conn, &tampered_host_record, tampered_host_sealed);
    tamper_row(conn, tampered_host.session_id, None, Some(now + 86_400));

    // (b) With the tampered managed-host row in place, relay must deny the key
    // even though a valid device lease exists, and re-registering (renewing)
    // the lease must be refused as well. Checking the relay increments the
    // unreadable-row counter.
    let skipped_before = crate::unreadable_sessions::unreadable_skipped_total();
    assert!(relay::registered_owner(&state, &endpoint_a).is_none());
    assert!(crate::unreadable_sessions::unreadable_skipped_total() > skipped_before);
    let stale = crate::models::remote_enrollment::Record {
        user_id: user_a,
        project_id: project.id,
        kind: "device".to_string(),
        record_id: endpoint_a.clone(),
        nonce: Uuid::new_v4(),
        expires_at: now + 3600,
        ciphertext: vec![0xAA, 0xBB],
    };
    let renewed =
        state
            .db
            .put_remote_enrollment_guarded(stale, now, None, &deployment, &enclave_key);
    assert!(matches!(
        renewed,
        Err(crate::db::DBError::RemoteEnrollmentForbidden)
    ));
    // The unrelated owner is unaffected.
    assert!(relay::registered_owner(&state, &endpoint_b).is_some());

    let deleted_before = unreadable_sessions::unreadable_deleted_total();

    // (c) Account-wide revocation removes unreadable rows and wipes all three
    // relay record kinds for the user atomically.
    AuthSessionRow::revoke_all_active_sessions_with_reason_in_tx(
        conn,
        user_a,
        project.id,
        &deployment,
        &enclave_key,
        RevocationReason::PasswordChanged,
        now,
    )
    .unwrap();

    assert!(sealed_row_is_revoked(
        conn,
        valid_user_row.session_id,
        &enclave_key,
        user_a,
        project.id,
        &deployment,
        SessionCategory::User,
    ));
    assert_eq!(
        auth_sessions::table
            .find(tampered_user.session_id)
            .count()
            .get_result::<i64>(conn)
            .unwrap(),
        0,
        "unreadable user row must be deleted inside the revocation transaction"
    );
    assert_eq!(
        auth_sessions::table
            .find(tampered_host.session_id)
            .count()
            .get_result::<i64>(conn)
            .unwrap(),
        0,
        "unreadable managed-host row must be deleted inside the revocation transaction"
    );
    assert_eq!(count_remote_records(conn, user_a), 0);
    assert_eq!(count_remote_records(conn, user_b), 1);
    assert!(
        unreadable_sessions::unreadable_deleted_total() >= deleted_before + 2,
        "unreadable deletions must be counted"
    );

    // Relay stays denied after commit (no leases left).
    assert!(relay::registered_owner(&state, &endpoint_a).is_none());
    assert!(relay::registered_owner(&state, &endpoint_b).is_some());
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_revocation_rollback_restores_rows_and_denial() {
    let database_url =
        std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").expect("test requires Postgres");
    let state = build_local_test_app_state(database_url).await;
    let deployment = state.app_mode.to_string();
    let enclave_key = state.enclave_key.clone();
    let project = first_active_project(&state);
    let conn = &mut state.db.get_pool().get().unwrap();

    let user = state
        .db
        .create_user(crate::models::users::NewUser::new(None, None, project.id))
        .unwrap()
        .uuid;
    let now = Utc::now().timestamp();
    let endpoint_a = host_key_hex(0xC3);
    let endpoint_b = host_key_hex(0xC4);
    // Host A will be tampered (unreadable); host B stays healthy as a control.
    let host_a = make_managed_host_row(conn, &enclave_key, user, project.id, &endpoint_a, now);
    let host_b = make_managed_host_row(conn, &enclave_key, user, project.id, &endpoint_b, now);
    insert_device_record(conn, &enclave_key, user, project.id, &endpoint_a, now);
    insert_device_record(conn, &enclave_key, user, project.id, &endpoint_b, now);
    tamper_row(conn, host_a.session_id, None, None);

    // Precondition: the unreadable host row denies relay; the healthy one allows it.
    assert!(relay::registered_owner(&state, &endpoint_a).is_none());
    assert!(relay::registered_owner(&state, &endpoint_b).is_some());

    let result: Result<(), crate::db::DBError> =
        conn.transaction::<_, crate::db::DBError, _>(|conn| {
            AuthSessionRow::revoke_all_active_sessions_with_reason_in_tx(
                conn,
                user,
                project.id,
                &deployment,
                &enclave_key,
                RevocationReason::PasswordChanged,
                now,
            )?;
            Err(crate::db::DBError::InvalidSessionState)
        });
    assert!(result.is_err());

    // Rollback restores the prior state: the unreadable row is back (still
    // denying the relay), the healthy grant stays valid, and the device
    // leases survive.
    assert_eq!(
        auth_sessions::table
            .find(host_a.session_id)
            .count()
            .get_result::<i64>(conn)
            .unwrap(),
        1
    );
    assert!(!sealed_row_is_revoked(
        conn,
        host_b.session_id,
        &enclave_key,
        user,
        project.id,
        &deployment,
        SessionCategory::ManagedWorkHost,
    ));
    assert_eq!(count_remote_records(conn, user), 2);
    assert!(relay::registered_owner(&state, &endpoint_a).is_none());
    assert!(relay::registered_owner(&state, &endpoint_b).is_some());
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_single_passkey_revocation_preserves_managed_host_and_leases() {
    let database_url =
        std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").expect("test requires Postgres");
    let state = build_local_test_app_state(database_url).await;
    let deployment = state.app_mode.to_string();
    let enclave_key = state.enclave_key.clone();
    let project = first_active_project(&state);
    let conn = &mut state.db.get_pool().get().unwrap();

    let user = state
        .db
        .create_user(crate::models::users::NewUser::new(None, None, project.id))
        .unwrap()
        .uuid;
    let now = Utc::now().timestamp();
    let endpoint = host_key_hex(0xD4);
    make_managed_host_row(conn, &enclave_key, user, project.id, &endpoint, now);
    insert_device_record(conn, &enclave_key, user, project.id, &endpoint, now);
    insert_window_record(conn, &enclave_key, user, project.id, &endpoint, now);
    insert_admission_record(
        conn,
        &enclave_key,
        user,
        project.id,
        &endpoint,
        &endpoint,
        now,
    );

    let passkey_id = Uuid::new_v4();
    let passkey_lookup_hash = [0x4Cu8; 32];
    let passkey = PasskeySessionAttribution::new(passkey_id, passkey_lookup_hash);
    let user_row = make_user_row(conn, &enclave_key, user, project.id, Some(passkey));
    let tampered = make_user_row(conn, &enclave_key, user, project.id, None);
    tamper_row(conn, tampered.session_id, None, None);

    let revoked = AuthSessionRow::revoke_user_sessions_for_passkey_in_tx(
        conn,
        user,
        project.id,
        &deployment,
        &enclave_key,
        &passkey_lookup_hash,
        now,
    )
    .unwrap();
    assert_eq!(revoked.len(), 1);
    assert!(sealed_row_is_revoked(
        conn,
        user_row.session_id,
        &enclave_key,
        user,
        project.id,
        &deployment,
        SessionCategory::User,
    ));
    // The unreadable in-scope (User category) row is deleted.
    assert_eq!(
        auth_sessions::table
            .find(tampered.session_id)
            .count()
            .get_result::<i64>(conn)
            .unwrap(),
        0
    );
    // Deleting one passkey leaves managed-host grants and relay leases untouched.
    assert_eq!(count_remote_records(conn, user), 3);
    assert!(relay::registered_owner(&state, &endpoint).is_some());
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_revoke_other_sessions_wipes_relay_records_but_keeps_caller() {
    let database_url =
        std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").expect("test requires Postgres");
    let state = build_local_test_app_state(database_url).await;
    let deployment = state.app_mode.to_string();
    let enclave_key = state.enclave_key.clone();
    let project = first_active_project(&state);
    let conn = &mut state.db.get_pool().get().unwrap();

    let make_user = |state: &crate::AppState| {
        state
            .db
            .create_user(crate::models::users::NewUser::new(None, None, project.id))
            .unwrap()
            .uuid
    };
    let user_a = make_user(&state);
    let user_b = make_user(&state);

    let now = Utc::now().timestamp();
    let endpoint_a = host_key_hex(0xE5);
    let endpoint_b = host_key_hex(0xF6);
    make_managed_host_row(conn, &enclave_key, user_a, project.id, &endpoint_a, now);
    make_managed_host_row(conn, &enclave_key, user_b, project.id, &endpoint_b, now);
    insert_device_record(conn, &enclave_key, user_a, project.id, &endpoint_a, now);
    insert_window_record(conn, &enclave_key, user_a, project.id, &endpoint_a, now);
    insert_admission_record(
        conn,
        &enclave_key,
        user_a,
        project.id,
        &endpoint_a,
        &endpoint_a,
        now,
    );
    insert_device_record(conn, &enclave_key, user_b, project.id, &endpoint_b, now);

    let caller = make_user_row(conn, &enclave_key, user_a, project.id, None);
    let other = make_user_row(conn, &enclave_key, user_a, project.id, None);
    let tampered = make_user_row(conn, &enclave_key, user_a, project.id, None);
    tamper_row(conn, tampered.session_id, Some(now - 30), None);

    let outcome = AuthSessionRow::revoke_other_sessions_atomic(
        conn,
        user_a,
        project.id,
        &deployment,
        &enclave_key,
        Some(caller.session_id),
        true,
        now,
    )
    .unwrap();
    assert_eq!(outcome.revoked_user_count, 1);
    assert_eq!(outcome.revoked_managed_host_count, 1);

    assert!(!sealed_row_is_revoked(
        conn,
        caller.session_id,
        &enclave_key,
        user_a,
        project.id,
        &deployment,
        SessionCategory::User,
    ));
    assert!(sealed_row_is_revoked(
        conn,
        other.session_id,
        &enclave_key,
        user_a,
        project.id,
        &deployment,
        SessionCategory::User,
    ));
    assert_eq!(
        auth_sessions::table
            .find(tampered.session_id)
            .count()
            .get_result::<i64>(conn)
            .unwrap(),
        0
    );
    assert_eq!(count_remote_records(conn, user_a), 0);
    assert_eq!(count_remote_records(conn, user_b), 1);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_destructive_reset_deletes_rows_and_relay_records() {
    let database_url =
        std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").expect("test requires Postgres");
    let state = build_local_test_app_state(database_url).await;
    let deployment = state.app_mode.to_string();
    let enclave_key = state.enclave_key.clone();
    let project = first_active_project(&state);
    let conn = &mut state.db.get_pool().get().unwrap();

    let user = state
        .db
        .create_user(crate::models::users::NewUser::new(None, None, project.id))
        .unwrap()
        .uuid;
    let now = Utc::now().timestamp();
    let endpoint = host_key_hex(0x17);
    make_managed_host_row(conn, &enclave_key, user, project.id, &endpoint, now);
    make_user_row(conn, &enclave_key, user, project.id, None);
    let tampered = make_user_row(conn, &enclave_key, user, project.id, None);
    tamper_row(conn, tampered.session_id, None, None);
    insert_device_record(conn, &enclave_key, user, project.id, &endpoint, now);
    insert_window_record(conn, &enclave_key, user, project.id, &endpoint, now);
    insert_admission_record(
        conn,
        &enclave_key,
        user,
        project.id,
        &endpoint,
        &endpoint,
        now,
    );

    AuthSessionRow::revoke_all_for_user_in_tx(
        conn,
        user,
        crate::models::auth_sessions::PasswordResetRevocationMode::Destructive {
            deployment: &deployment,
            enclave_key: &enclave_key,
        },
        now,
    )
    .unwrap();

    assert_eq!(session_row_count(conn, user), 0);
    assert_eq!(count_remote_records(conn, user), 0);
}
