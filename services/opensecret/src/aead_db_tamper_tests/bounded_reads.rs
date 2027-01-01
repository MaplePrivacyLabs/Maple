//! Real-PostgreSQL coverage for the bounded credential and wrapping readers
//! and the `user_passkeys` storage bounds. Every test runs against the
//! disposable migrated database behind `AEAD_TAMPER_TEST_DATABASE_URL`.

use super::*;
use crate::db::require_no_passkey_state_in_tx;
use crate::models::user_seed_wrappings::{get_candidates_for_user_and_kind, UserSeedWrapping};
use crate::seed_wrapping::{
    passkey_credential_lookup_hash, MAX_RECOVERY_ENVELOPE_BYTES, MIN_RECOVERY_ENVELOPE_BYTES,
};
use diesel::Connection;

/// Runs `body` inside a transaction that always rolls back, so a test can
/// drop CHECK constraints and insert rows that violate them without leaving
/// anything behind for later tests on the shared database.
fn with_rolled_back_transaction<T>(
    conn: &mut diesel::PgConnection,
    body: impl FnOnce(&mut diesel::PgConnection) -> T,
) -> T {
    let captured = std::cell::RefCell::new(None);
    conn.transaction(|conn| -> Result<(), diesel::result::Error> {
        *captured.borrow_mut() = Some(body(conn));
        Err(diesel::result::Error::RollbackTransaction)
    })
    .expect_err("the test transaction must always roll back");
    captured.into_inner().expect("the body must have run")
}

fn insert_passkey_row(
    conn: &mut diesel::PgConnection,
    row: &NewUserPasskey,
) -> Result<usize, diesel::result::Error> {
    diesel::insert_into(user_passkeys::table)
        .values(row)
        .execute(conn)
}

fn insert_wrap_row(
    conn: &mut diesel::PgConnection,
    user_id: Uuid,
    kind: &str,
    lookup_hash: Vec<u8>,
    seed_enc: Vec<u8>,
) -> Result<usize, diesel::result::Error> {
    diesel::insert_into(user_seed_wrappings::table)
        .values(NewUserSeedWrapping::new(
            user_id,
            kind,
            lookup_hash,
            SEED_WRAP_VERSION_V1,
            seed_enc,
        ))
        .execute(conn)
}

/// Asserts the insert failed with the named CHECK or foreign-key violation.
fn assert_constraint_violation(
    result: Result<usize, diesel::result::Error>,
    expected_constraint: &str,
) {
    match result {
        Err(diesel::result::Error::DatabaseError(
            diesel::result::DatabaseErrorKind::CheckViolation
            | diesel::result::DatabaseErrorKind::ForeignKeyViolation,
            info,
        )) => {
            assert_eq!(
                info.constraint_name(),
                Some(expected_constraint),
                "violation should come from {expected_constraint}"
            );
        }
        other => panic!("expected {expected_constraint} violation, got {other:?}"),
    }
}

/// A wrap-sized seed value that satisfies the reader bounds: the smallest
/// structurally valid envelope (nonce plus tag).
fn in_bounds_seed_enc() -> Vec<u8> {
    vec![0x5A; MIN_RECOVERY_ENVELOPE_BYTES]
}

type PasskeyMutation = fn(&mut NewUserPasskey);

/// A seed value one byte past the reader bound.
fn oversized_seed_enc() -> Vec<u8> {
    vec![0x5A; MAX_RECOVERY_ENVELOPE_BYTES + 1]
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_bounded_passkey_reader_enumerates_up_to_the_account_cap() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let app_state = Arc::new(build_local_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let user = app_state
        .db
        .create_user(NewUser::new(
            Some(format!("bounded-passkeys-{}@example.com", Uuid::new_v4())),
            None,
            project.id,
        ))
        .unwrap();
    let conn = &mut app_state.db.get_pool().get().unwrap();

    let empty = UserPasskey::get_for_user(conn, user.uuid).unwrap();
    assert!(empty.is_empty(), "an account with no passkeys reads empty");

    for index in 0..MAX_PASSKEYS_PER_USER {
        insert_passkey_row(
            conn,
            &new_test_passkey(user.uuid, project.id, &format!("cap-{index}")),
        )
        .unwrap();
    }
    let at_cap = UserPasskey::get_for_user(conn, user.uuid).unwrap();
    assert_eq!(at_cap.len() as i64, MAX_PASSKEYS_PER_USER);
    assert!(at_cap
        .iter()
        .all(|passkey| passkey.credential_id.starts_with(b"credential-")));

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_bounded_passkey_reader_fails_closed_beyond_the_account_cap() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let app_state = Arc::new(build_local_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let user = app_state
        .db
        .create_user(NewUser::new(
            Some(format!(
                "bounded-passkeys-overflow-{}@example.com",
                Uuid::new_v4()
            )),
            None,
            project.id,
        ))
        .unwrap();
    let conn = &mut app_state.db.get_pool().get().unwrap();

    for index in 0..=MAX_PASSKEYS_PER_USER {
        insert_passkey_row(
            conn,
            &new_test_passkey(user.uuid, project.id, &format!("overflow-{index}")),
        )
        .unwrap();
    }
    assert!(matches!(
        UserPasskey::get_for_user(conn, user.uuid),
        Err(UserPasskeyError::StorageIntegrity)
    ));

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_bounded_passkey_reader_fails_closed_on_oversized_rows() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let app_state = Arc::new(build_local_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let user = app_state
        .db
        .create_user(NewUser::new(
            Some(format!(
                "bounded-passkeys-tamper-{}@example.com",
                Uuid::new_v4()
            )),
            None,
            project.id,
        ))
        .unwrap();
    let conn = &mut app_state.db.get_pool().get().unwrap();

    // A healthy row the corrupt sibling would hide if the reader truncated.
    insert_passkey_row(
        conn,
        &new_test_passkey(user.uuid, project.id, "healthy-sibling"),
    )
    .unwrap();

    // (constraint that must be lifted so PostgreSQL accepts the oversized
    // row, row mutation that goes past a storage bound)
    let oversized_cases: &[(&str, PasskeyMutation)] = &[
        ("user_passkeys_credential_id_check", |row| {
            row.credential_id = vec![0x42; 1024]
        }),
        ("user_passkeys_public_key_data_check", |row| {
            row.public_key_data = vec![0x42; 565]
        }),
        ("user_passkeys_label_check", |row| {
            row.label = "x".repeat(65)
        }),
        ("user_passkeys_transports_check", |row| {
            row.transports = vec![Some("internal".to_owned()); 7]
        }),
        // A single oversized element passes the cardinality bound; only the
        // containment half of the guard keeps it out of memory.
        ("user_passkeys_transports_check", |row| {
            row.transports = vec![Some("x".repeat(1024))]
        }),
        ("user_passkeys_rp_id_check", |row| {
            row.rp_id = "x".repeat(254)
        }),
    ];
    for &(constraint, mutate) in oversized_cases {
        let read = with_rolled_back_transaction(conn, |conn| {
            diesel::sql_query(format!(
                "ALTER TABLE user_passkeys DROP CONSTRAINT {constraint}"
            ))
            .execute(conn)
            .unwrap();
            let mut row = new_test_passkey(user.uuid, project.id, constraint);
            mutate(&mut row);
            insert_passkey_row(conn, &row).unwrap();
            UserPasskey::get_for_user(conn, user.uuid)
        });
        assert!(
            matches!(read, Err(UserPasskeyError::StorageIntegrity)),
            "oversized {constraint} column must fail the whole read closed"
        );
    }

    // The healthy row still reads cleanly once the corrupt rows are gone.
    let healthy = UserPasskey::get_for_user(conn, user.uuid).unwrap();
    assert_eq!(healthy.len(), 1);

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_bounded_wrap_reader_enumerates_up_to_the_account_cap() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let app_state = Arc::new(build_local_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let user = app_state
        .db
        .create_user(NewUser::new(
            Some(format!("bounded-wraps-{}@example.com", Uuid::new_v4())),
            None,
            project.id,
        ))
        .unwrap();
    let conn = &mut app_state.db.get_pool().get().unwrap();
    let kind = CredentialKind::PasswordPasskey.as_str();

    let empty = UserSeedWrapping::get_for_user_and_kind(conn, user.uuid, kind).unwrap();
    assert!(empty.is_empty(), "an account with no wraps reads empty");

    for index in 0..MAX_PASSKEYS_PER_USER {
        insert_wrap_row(
            conn,
            user.uuid,
            kind,
            vec![index as u8; 32],
            in_bounds_seed_enc(),
        )
        .unwrap();
    }
    let at_cap = UserSeedWrapping::get_for_user_and_kind(conn, user.uuid, kind).unwrap();
    assert_eq!(at_cap.len() as i64, MAX_PASSKEYS_PER_USER);
    assert!(at_cap
        .iter()
        .all(|wrap| wrap.wrapping_version == SEED_WRAP_VERSION_V1));

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_bounded_wrap_reader_fails_closed_beyond_the_account_cap() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let app_state = Arc::new(build_local_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let user = app_state
        .db
        .create_user(NewUser::new(
            Some(format!(
                "bounded-wraps-overflow-{}@example.com",
                Uuid::new_v4()
            )),
            None,
            project.id,
        ))
        .unwrap();
    let conn = &mut app_state.db.get_pool().get().unwrap();
    let kind = CredentialKind::PasswordPasskey.as_str();

    for index in 0..=MAX_PASSKEYS_PER_USER {
        insert_wrap_row(
            conn,
            user.uuid,
            kind,
            vec![index as u8; 32],
            in_bounds_seed_enc(),
        )
        .unwrap();
    }
    assert!(matches!(
        UserSeedWrapping::get_for_user_and_kind(conn, user.uuid, kind),
        Err(UserSeedWrappingError::StorageIntegrity)
    ));
    assert!(matches!(
        get_candidates_for_user_and_kind(conn, user.uuid, kind),
        Err(UserSeedWrappingError::StorageIntegrity)
    ));
    assert!(matches!(
        UserSeedWrapping::get_references_for_user_and_kind(conn, user.uuid, kind),
        Err(UserSeedWrappingError::StorageIntegrity)
    ));

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_bounded_wrap_readers_exclude_oversized_rows() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let app_state = Arc::new(build_local_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let user = app_state
        .db
        .create_user(NewUser::new(
            Some(format!(
                "bounded-wraps-tamper-{}@example.com",
                Uuid::new_v4()
            )),
            None,
            project.id,
        ))
        .unwrap();
    let conn = &mut app_state.db.get_pool().get().unwrap();
    let kind = CredentialKind::PasswordPasskey.as_str();

    insert_wrap_row(conn, user.uuid, kind, vec![0x10; 32], in_bounds_seed_enc()).unwrap();

    // An oversized envelope is never materialized: both readers skip the
    // tampered row and keep answering from the healthy one, and the cap
    // still fails closed on overflow.
    let (full_rows, candidates) = with_rolled_back_transaction(conn, |conn| {
        insert_wrap_row(conn, user.uuid, kind, vec![0x20; 32], oversized_seed_enc()).unwrap();
        let full_rows = UserSeedWrapping::get_for_user_and_kind(conn, user.uuid, kind);
        let candidates = get_candidates_for_user_and_kind(conn, user.uuid, kind);
        (full_rows, candidates)
    });
    assert_eq!(
        full_rows.unwrap().len(),
        1,
        "the full reader must skip the oversized envelope"
    );
    assert_eq!(
        candidates.unwrap().len(),
        1,
        "the candidate reader must skip the oversized envelope"
    );

    // A corrupt lookup hash disqualifies the row for every full-row reader
    // (the guarded projection turns it into NULL) but NOT for unwrapping:
    // the hash is lookup metadata the decrypt loop never reads, so the
    // envelope stays a candidate and password change can heal the account.
    let (full_rows, candidates) = with_rolled_back_transaction(conn, |conn| {
        insert_wrap_row(conn, user.uuid, kind, vec![0x21; 16], in_bounds_seed_enc()).unwrap();
        let full_rows = UserSeedWrapping::get_for_user_and_kind(conn, user.uuid, kind);
        let candidates = get_candidates_for_user_and_kind(conn, user.uuid, kind);
        (full_rows, candidates)
    });
    assert_eq!(
        full_rows.unwrap().len(),
        1,
        "the full reader must skip the corrupt-hash wrap"
    );
    assert_eq!(
        candidates.unwrap().len(),
        2,
        "the corrupt-hash wrap must stay an unwrap candidate so maintenance flows heal it"
    );

    let healthy = UserSeedWrapping::get_for_user_and_kind(conn, user.uuid, kind).unwrap();
    assert_eq!(
        healthy.len(),
        1,
        "the healthy wrap reads once tamper rows are gone"
    );

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_bounded_credential_reader_fails_closed_on_oversized_matched_row() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let app_state = Arc::new(build_local_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let user = app_state
        .db
        .create_user(NewUser::new(
            Some(format!("bounded-credential-{}@example.com", Uuid::new_v4())),
            None,
            project.id,
        ))
        .unwrap();
    let conn = &mut app_state.db.get_pool().get().unwrap();
    let kind = CredentialKind::PasswordPasskey.as_str();

    let absent = UserSeedWrapping::get_by_credential(
        conn,
        user.uuid,
        kind,
        &[0x30; 32],
        SEED_WRAP_VERSION_V1,
    )
    .unwrap();
    assert!(absent.is_none(), "a credential with no wrap reads as None");

    // A damaged sibling wrap must not take the healthy credential's wrap
    // down with it: the lookup is scoped to the exact hash.
    insert_wrap_row(conn, user.uuid, kind, vec![0x30; 32], in_bounds_seed_enc()).unwrap();
    insert_wrap_row(conn, user.uuid, kind, vec![0x31; 32], oversized_seed_enc()).unwrap();

    let healthy = UserSeedWrapping::get_by_credential(
        conn,
        user.uuid,
        kind,
        &[0x30; 32],
        SEED_WRAP_VERSION_V1,
    )
    .unwrap();
    assert_eq!(
        healthy.expect("healthy wrap should load").seed_enc,
        in_bounds_seed_enc()
    );

    let damaged = UserSeedWrapping::get_by_credential(
        conn,
        user.uuid,
        kind,
        &[0x31; 32],
        SEED_WRAP_VERSION_V1,
    );
    assert!(
        matches!(damaged, Err(UserSeedWrappingError::StorageIntegrity)),
        "the oversized matched wrap must fail closed"
    );

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_account_state_helpers_count_without_reading_wrap_ciphertext() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let app_state = Arc::new(build_local_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let user = app_state
        .db
        .create_user(NewUser::new(
            Some(format!("bounded-state-{}@example.com", Uuid::new_v4())),
            None,
            project.id,
        ))
        .unwrap();
    let conn = &mut app_state.db.get_pool().get().unwrap();

    assert!(!app_state.user_has_any_passkey_state(user.uuid).unwrap());
    assert!(!app_state.user_has_any_oauth_state(user.uuid).unwrap());
    conn.transaction(|conn| require_no_passkey_state_in_tx(conn, user.uuid))
        .unwrap();
    assert!(matches!(
        app_state.inspect_account_passkey_state(&user),
        Ok(crate::AccountPasskeyState::Disabled)
    ));

    // A wrap whose ciphertext is oversized proves the helpers count rows
    // instead of loading them: both row readers refuse to materialize the
    // envelope while the helpers still see the row.
    insert_wrap_row(
        conn,
        user.uuid,
        CredentialKind::PasswordPasskey.as_str(),
        vec![0x40; 32],
        oversized_seed_enc(),
    )
    .unwrap();
    assert!(app_state.user_has_any_passkey_state(user.uuid).unwrap());
    assert!(UserSeedWrapping::get_for_user_and_kind(
        conn,
        user.uuid,
        CredentialKind::PasswordPasskey.as_str()
    )
    .unwrap()
    .is_empty());
    assert!(get_candidates_for_user_and_kind(
        conn,
        user.uuid,
        CredentialKind::PasswordPasskey.as_str()
    )
    .unwrap()
    .is_empty());
    assert!(matches!(
        conn.transaction(|conn| require_no_passkey_state_in_tx(conn, user.uuid)),
        Err(DBError::StaleCredentialState)
    ));

    insert_wrap_row(
        conn,
        user.uuid,
        CredentialKind::OAuth.as_str(),
        vec![0x41; 32],
        oversized_seed_enc(),
    )
    .unwrap();
    assert!(app_state.user_has_any_oauth_state(user.uuid).unwrap());

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_inspect_account_passkey_state_skips_wrap_ciphertext() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let app_state = Arc::new(build_local_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let user = app_state
        .db
        .create_user(NewUser::new(
            Some(format!("bounded-inspect-{}@example.com", Uuid::new_v4())),
            None,
            project.id,
        ))
        .unwrap();
    let conn = &mut app_state.db.get_pool().get().unwrap();
    let kind = CredentialKind::PasswordPasskey.as_str();

    // One healthy enrolled passkey with a matching wrap, plus a second
    // passkey whose wrap ciphertext is oversized. The bijection check works
    // from wrap references (lookup hash and version only), so the damaged
    // sibling wrap neither breaks the account state nor is read.
    let first_passkey = new_test_passkey(user.uuid, project.id, "inspect-first");
    let second_passkey = new_test_passkey(user.uuid, project.id, "inspect-second");
    let first_hash = passkey_credential_lookup_hash(
        &app_state.enclave_key,
        project.id,
        user.uuid,
        &first_passkey.rp_id,
        &first_passkey.credential_id,
    )
    .unwrap();
    let second_hash = passkey_credential_lookup_hash(
        &app_state.enclave_key,
        project.id,
        user.uuid,
        &second_passkey.rp_id,
        &second_passkey.credential_id,
    )
    .unwrap();
    insert_passkey_row(conn, &first_passkey).unwrap();
    insert_passkey_row(conn, &second_passkey).unwrap();
    insert_wrap_row(
        conn,
        user.uuid,
        kind,
        first_hash.as_bytes().to_vec(),
        in_bounds_seed_enc(),
    )
    .unwrap();
    insert_wrap_row(
        conn,
        user.uuid,
        kind,
        second_hash.as_bytes().to_vec(),
        oversized_seed_enc(),
    )
    .unwrap();

    match app_state.inspect_account_passkey_state(&user) {
        Ok(crate::AccountPasskeyState::Enabled { passkeys }) => {
            assert_eq!(passkeys.len(), 2);
        }
        Ok(crate::AccountPasskeyState::Disabled) => {
            panic!("bijection should pass without reading seed_enc")
        }
        Err(e) => panic!("bijection should pass without reading seed_enc: {e:?}"),
    }

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_user_passkeys_check_constraints_accept_boundary_rows() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let app_state = Arc::new(build_local_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let user = app_state
        .db
        .create_user(NewUser::new(
            Some(format!("passkey-bounds-{}@example.com", Uuid::new_v4())),
            None,
            project.id,
        ))
        .unwrap();
    let conn = &mut app_state.db.get_pool().get().unwrap();

    // Rows at the exact storage bounds: the schema accepts them and the
    // bounded reader loads them without tripping its CASE guards.
    let boundary = NewUserPasskey {
        id: Uuid::new_v4(),
        rp_id: "a".repeat(253),
        credential_id: vec![0x42; 1023],
        cose_alg: "rs256".to_owned(),
        public_key_data: vec![0x42; 564],
        sign_count: 4294967295,
        transports: vec![
            Some("usb".to_owned()),
            Some("nfc".to_owned()),
            Some("ble".to_owned()),
            Some("internal".to_owned()),
            Some("test".to_owned()),
            Some("hybrid".to_owned()),
        ],
        backup_eligible: true,
        backup_state: true,
        label: "y".repeat(64),
        project_id: project.id,
        user_id: user.uuid,
    };
    insert_passkey_row(conn, &boundary).unwrap();

    let without_backup = NewUserPasskey {
        id: Uuid::new_v4(),
        credential_id: vec![0x43; 1023],
        backup_eligible: false,
        backup_state: false,
        ..boundary.clone()
    };
    insert_passkey_row(conn, &without_backup).unwrap();

    let loaded = UserPasskey::get_for_user(conn, user.uuid).unwrap();
    assert_eq!(loaded.len(), 2);
    let boundary_row = loaded
        .iter()
        .find(|passkey| passkey.credential_id.len() == 1023)
        .expect("the boundary row should load");
    assert_eq!(boundary_row.public_key_data.len(), 564);
    assert_eq!(boundary_row.label.chars().count(), 64);
    assert_eq!(boundary_row.sign_count, 4294967295);
    assert_eq!(boundary_row.transports.len(), 6);
    assert_eq!(boundary_row.rp_id, "a".repeat(253));
    assert!(boundary_row.backup_eligible && boundary_row.backup_state);

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_user_passkeys_check_constraints_reject_out_of_bounds_rows() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };
    let app_state = Arc::new(build_local_test_app_state(database_url).await);
    let project = first_active_project(&app_state);
    let user = app_state
        .db
        .create_user(NewUser::new(
            Some(format!("passkey-reject-{}@example.com", Uuid::new_v4())),
            None,
            project.id,
        ))
        .unwrap();
    let conn = &mut app_state.db.get_pool().get().unwrap();

    // (mutation that must be rejected, constraint that rejects it)
    let reject_cases: &[(PasskeyMutation, &str)] = &[
        (
            |row| row.project_id = i32::MAX,
            "user_passkeys_project_id_fkey",
        ),
        (|row| row.sign_count = -1, "user_passkeys_sign_count_check"),
        (
            |row| row.sign_count = 4294967296,
            "user_passkeys_sign_count_check",
        ),
        (
            |row| {
                row.backup_eligible = false;
                row.backup_state = true;
            },
            "user_passkeys_backup_state_requires_eligible",
        ),
        (
            |row| row.credential_id = Vec::new(),
            "user_passkeys_credential_id_check",
        ),
        (
            |row| row.credential_id = vec![0x42; 1024],
            "user_passkeys_credential_id_check",
        ),
        (
            |row| row.cose_alg = "ed25519".to_owned(),
            "user_passkeys_cose_alg_check",
        ),
        (
            |row| row.rp_id = "a".repeat(254),
            "user_passkeys_rp_id_check",
        ),
        (
            |row| row.public_key_data = vec![0x42; 565],
            "user_passkeys_public_key_data_check",
        ),
        (
            |row| row.label = "x".repeat(65),
            "user_passkeys_label_check",
        ),
        (
            |row| row.transports = vec![Some("internal".to_owned()); 7],
            "user_passkeys_transports_check",
        ),
        (
            |row| row.transports = vec![Some("telepathy".to_owned())],
            "user_passkeys_transports_check",
        ),
    ];
    for (index, (mutate, constraint)) in reject_cases.iter().enumerate() {
        let mut row = new_test_passkey(user.uuid, project.id, &format!("reject-{index}"));
        mutate(&mut row);
        let result = insert_passkey_row(conn, &row);
        assert_constraint_violation(result, constraint);
    }
    assert!(
        UserPasskey::get_for_user(conn, user.uuid)
            .unwrap()
            .is_empty(),
        "no rejected row should have been stored"
    );

    let _ = app_state.db.delete_user(&user);
}
