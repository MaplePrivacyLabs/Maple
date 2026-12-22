use crate::{
    db::{setup_test_db, DBError},
    encrypt::{decrypt_with_key, encrypt_with_key},
    generate_reset_hash,
    login_routes::RegisterCredentials,
    models::{
        oauth::NewUserOAuthConnection,
        org_projects::OrgProject,
        password_reset::NewPasswordResetRequest,
        responses::{
            NewAssistantMessage, NewConversation, NewConversationProject, NewReasoningItem,
            NewResponse, NewToolCall, NewToolOutput, NewUserMessage, ResponseStatus,
            ResponsesError,
        },
        schema::{
            assistant_messages, conversation_projects, conversation_summaries, conversations,
            org_projects, password_reset_requests, reasoning_items, responses, tool_calls,
            tool_outputs, user_messages, user_oauth_connections, user_passkeys,
            user_seed_wrappings,
        },
        user_api_keys::NewUserApiKey,
        user_passkeys::{NewUserPasskey, UserPasskey, UserPasskeyError, MAX_PASSKEYS_PER_USER},
        user_seed_wrappings::{NewUserSeedWrapping, UserSeedWrappingError},
        users::{NewUser, User},
    },
    private_key::generate_twelve_word_seed,
    seed_wrapping::{
        new_password_passkey_seed_wrapping, normalize_email_login_identifier,
        password_reset_code_mac, CredentialKind, PasswordLoginIdentifierKind, PasswordPasskeyFacts,
        SEED_WRAP_VERSION_V1,
    },
    web::responses::{
        handlers::{ResponseTerminal, StorageMessage},
        storage::StorageTaskOutcome,
        storage_task, ConversationItemConverter, MessageContent,
    },
    AppMode, AppState, AppStateBuilder, Error,
};
use chrono::Utc;
use diesel::{ExpressionMethods, QueryDsl, RunQueryDsl};
use password_auth::generate_hash;
use secp256k1::SecretKey;
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, RwLock};
use uuid::Uuid;

mod api_key_creation;
mod hosted_auth;
mod hosted_platform;
mod remote_access;

fn test_credential(label: &str) -> &'static str {
    Box::leak(format!("aead-test-credential-{label}").into_boxed_str())
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_account_deletion_keeps_confirmation_on_billing_failure_then_retries() {
    use axum::{http::StatusCode, routing::post, Json, Router};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
        .expect("this test requires disposable migrated Postgres");
    let mut app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let user = app_state
        .db
        .create_user(NewUser::new(None, None, project.id))
        .unwrap();
    let code = Uuid::new_v4();
    let secret = "synthetic-account-deletion-confirmation-secret";
    let encrypted_code = crate::encrypt::encrypt_key_deterministic(
        &SecretKey::from_slice(&app_state.enclave_key).unwrap(),
        code.as_bytes(),
    );
    let confirmation = app_state
        .db
        .create_account_deletion_request(
            crate::models::account_deletion::NewAccountDeletionRequest::new(
                user.uuid,
                project.id,
                generate_reset_hash(secret.into()),
                encrypted_code.clone(),
                24,
            ),
        )
        .unwrap();
    let ready = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new().route(
        "/v1/admin/account-deletions",
        post({
            let ready = ready.clone();
            let calls = calls.clone();
            let db = app_state.db.clone();
            let encrypted_code = encrypted_code.clone();
            let user_id = user.uuid;
            move |headers: axum::http::HeaderMap, Json(body): Json<serde_json::Value>| {
                let db = db.clone();
                let encrypted_code = encrypted_code.clone();
                let ready = ready.clone();
                let calls = calls.clone();
                async move {
                    assert_eq!(headers["x-api-key"], "synthetic-admin-key");
                    assert_eq!(body, serde_json::json!({ "user_id": user_id }));
                    calls.fetch_add(1, Ordering::SeqCst);
                    // Billing must run while the account and confirmation still exist.
                    assert!(db.get_user_by_uuid(user_id).is_ok());
                    assert!(db
                        .get_account_deletion_request_by_user_id_and_code(user_id, encrypted_code)
                        .unwrap()
                        .is_some());
                    if ready.load(Ordering::SeqCst) {
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({ "user_id": user_id, "status": "ready" })),
                        )
                    } else {
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({ "error": "synthetic failure" })),
                        )
                    }
                }
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    app_state.billing_client = Some(crate::billing::BillingClient::new(
        "synthetic-admin-key".into(),
        format!("http://{address}"),
    ));

    assert!(matches!(
        app_state
            .confirm_account_deletion(user.uuid, code.to_string(), "wrong secret".into())
            .await,
        Err(Error::InvalidAccountDeletionSecret)
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(matches!(
        app_state
            .confirm_account_deletion(user.uuid, code.to_string(), secret.into())
            .await,
        Err(Error::BillingCleanupUnavailable)
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(app_state.db.get_user_by_uuid(user.uuid).unwrap() == user);
    let retained_confirmation = app_state
        .db
        .get_account_deletion_request_by_user_id_and_code(user.uuid, encrypted_code)
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::to_value(&retained_confirmation).unwrap(),
        serde_json::to_value(&confirmation).unwrap()
    );

    ready.store(true, Ordering::SeqCst);
    app_state
        .confirm_account_deletion(user.uuid, code.to_string(), secret.into())
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(matches!(
        app_state.db.get_user_by_uuid(user.uuid),
        Err(DBError::UserNotFound)
    ));
    server.abort();
    let _ = server.await;
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_password_registration_creates_initial_seed_wrap_and_login_works() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let email = format!("aead-registration-{marker}@example.com");
    let password = test_credential("registration-before-login");

    let user = app_state
        .register_user(RegisterCredentials {
            name: Some("AEAD Registration Test".to_string()),
            email: Some(email.clone()),
            password: password.to_string(),
            client_id: project.client_id,
        })
        .await
        .expect("registration should create user and initial seed wrap");

    let password_wraps = app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(user.uuid, CredentialKind::Password.as_str())
        .expect("registered user's password seed wraps should load");
    assert_eq!(
        password_wraps.len(),
        1,
        "password registration should commit exactly one initial password seed wrap"
    );

    let login = app_state
        .authenticate_user(Some(email), None, password.to_string(), project.id)
        .await
        .expect("registered user login should not error")
        .expect("registered password should verify and unwrap");
    app_state
        .get_user_key(&login.user, &login.auth_context, None, None)
        .await
        .expect("registered user's auth context should derive a user key");

    let _ = app_state.db.delete_user(&user);
}

fn new_test_passkey(user_id: Uuid, project_id: i32, credential_suffix: &str) -> NewUserPasskey {
    NewUserPasskey {
        id: Uuid::new_v4(),
        project_id,
        user_id,
        rp_id: "localhost".to_string(),
        credential_id: format!("credential-{credential_suffix}").into_bytes(),
        cose_alg: "es256".to_string(),
        public_key_data: vec![0x11; 64],
        sign_count: 0,
        transports: vec![Some("internal".to_string())],
        backup_eligible: false,
        backup_state: false,
        label: "Test passkey".to_string(),
    }
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_user_passkeys_enforce_credential_uniqueness_scoping_and_per_account_cap() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();

    let user = app_state
        .db
        .create_user(NewUser::new(
            Some(format!("passkey-owner-{marker}@example.com")),
            None,
            project.id,
        ))
        .expect("passkey owner should insert");
    let other_user = app_state
        .db
        .create_user(NewUser::new(
            Some(format!("passkey-bystander-{marker}@example.com")),
            None,
            project.id,
        ))
        .expect("bystander user should insert");

    let insert_passkey = |passkey: NewUserPasskey| -> Result<UserPasskey, DBError> {
        let conn = &mut app_state
            .db
            .get_pool()
            .get()
            .expect("test database connection should be available");
        passkey.insert_capped(conn).map_err(DBError::from)
    };

    let first = new_test_passkey(user.uuid, project.id, "alpha");
    let enrolled = insert_passkey(first.clone()).expect("first passkey should enroll");
    assert_eq!(enrolled.transports, vec![Some("internal".to_string())]);
    assert_eq!(enrolled.label, "Test passkey");

    // The same (project, rp, credential) tuple is unique across accounts: a
    // copied row or a second enrollment of the same credential is rejected.
    let same_credential_for_other_user = NewUserPasskey {
        id: Uuid::new_v4(),
        user_id: other_user.uuid,
        ..first.clone()
    };
    assert!(matches!(
        insert_passkey(same_credential_for_other_user),
        Err(DBError::UserPasskeyError(
            UserPasskeyError::CredentialAlreadyEnrolled
        ))
    ));

    let duplicate_for_same_user = NewUserPasskey {
        id: Uuid::new_v4(),
        ..first.clone()
    };
    assert!(matches!(
        insert_passkey(duplicate_for_same_user),
        Err(DBError::UserPasskeyError(
            UserPasskeyError::CredentialAlreadyEnrolled
        ))
    ));

    // A different rp_id or credential_id is a distinct passkey.
    let other_rp = NewUserPasskey {
        id: Uuid::new_v4(),
        rp_id: "maple.ai".to_string(),
        ..first.clone()
    };
    insert_passkey(other_rp).expect("same credential under another rp_id should enroll");

    // Per-account cap (D-014): the account is at 2 of 16 already.
    for index in 2..MAX_PASSKEYS_PER_USER {
        insert_passkey(new_test_passkey(
            user.uuid,
            project.id,
            &format!("filler-{index}"),
        ))
        .expect("passkeys under the cap should enroll");
    }
    assert_eq!(
        app_state
            .db
            .count_user_passkeys_for_user(user.uuid)
            .unwrap(),
        MAX_PASSKEYS_PER_USER
    );
    assert!(matches!(
        insert_passkey(new_test_passkey(user.uuid, project.id, "one-too-many")),
        Err(DBError::UserPasskeyError(UserPasskeyError::LimitExceeded))
    ));

    // Queries and mutations are scoped to the owning account.
    let listed = app_state.db.get_user_passkeys_for_user(user.uuid).unwrap();
    assert_eq!(listed.len() as i64, MAX_PASSKEYS_PER_USER);
    assert!(app_state
        .db
        .get_user_passkey_by_id(other_user.uuid, enrolled.id)
        .unwrap()
        .is_none());
    assert!(matches!(
        app_state
            .db
            .update_user_passkey_label(other_user.uuid, enrolled.id, "Stolen relabel"),
        Err(DBError::UserPasskeyError(UserPasskeyError::NotFound))
    ));
    assert!(matches!(
        app_state
            .db
            .delete_user_passkey_by_id(other_user.uuid, enrolled.id),
        Err(DBError::UserPasskeyError(UserPasskeyError::NotFound))
    ));

    let relabeled = app_state
        .db
        .update_user_passkey_label(user.uuid, enrolled.id, "  MacBook Touch ID  ")
        .expect("owner should relabel their passkey");
    assert_eq!(relabeled.label, "MacBook Touch ID");
    assert!(matches!(
        app_state
            .db
            .update_user_passkey_label(user.uuid, enrolled.id, ""),
        Err(DBError::UserPasskeyError(UserPasskeyError::InvalidLabel))
    ));

    app_state
        .db
        .record_user_passkey_authentication(user.uuid, enrolled.id, 7, false, true)
        .expect("verified assertion state should record");
    let after_login = app_state
        .db
        .get_user_passkey_by_id(user.uuid, enrolled.id)
        .unwrap()
        .expect("passkey should still exist");
    assert_eq!(after_login.sign_count, 7);
    assert!(after_login.backup_state);
    assert!(!after_login.backup_eligible);
    assert!(after_login.last_used_at.is_some());

    // Deleting the account cascades every enrolled passkey.
    let _ = app_state.db.delete_user(&user);
    let conn = &mut app_state
        .db
        .get_pool()
        .get()
        .expect("test database connection should be available");
    let remaining: i64 = user_passkeys::table
        .filter(user_passkeys::user_id.eq(user.uuid))
        .count()
        .get_result(conn)
        .expect("post-delete passkey count should load");
    assert_eq!(remaining, 0, "user deletion must cascade user_passkeys");
    let _ = app_state.db.delete_user(&other_user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_user_seed_wrappings_accept_composite_password_passkey_kind_only() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();

    let user = app_state
        .db
        .create_user(NewUser::new(
            Some(format!("passkey-wrap-{marker}@example.com")),
            None,
            project.id,
        ))
        .expect("passkey wrap owner should insert");
    let seed = b"passkey wrap db test seed";

    let identifier =
        normalize_email_login_identifier(&format!("passkey-wrap-{marker}@example.com"));
    let verifier = generate_hash(test_credential("passkey-wrap-password"));
    let facts = PasswordPasskeyFacts {
        login_identifier_kind: PasswordLoginIdentifierKind::Email,
        normalized_login_identifier: &identifier,
        decrypted_password_verifier: &verifier,
        rp_id: "localhost",
        credential_id: b"credential-alpha",
        canonical_public_key: &[0x22; 64],
    };
    let first_wrap =
        new_password_passkey_seed_wrapping(&app_state.enclave_key, &user, &facts, seed)
            .expect("composite wrap should seal against the real producer output");
    app_state
        .db
        .create_user_seed_wrapping(first_wrap.clone())
        .expect("password_passkey credential kind should be accepted by the schema");

    // One wrap per credential: a second passkey adds a second row.
    let second_facts = PasswordPasskeyFacts {
        credential_id: b"credential-beta",
        ..facts
    };
    let second_wrap =
        new_password_passkey_seed_wrapping(&app_state.enclave_key, &user, &second_facts, seed)
            .expect("second composite wrap should seal");
    app_state
        .db
        .create_user_seed_wrapping(second_wrap)
        .expect("second password_passkey wrap should be accepted");

    let passkey_wraps = app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(
            user.uuid,
            CredentialKind::PasswordPasskey.as_str(),
        )
        .expect("composite wraps should load");
    assert_eq!(passkey_wraps.len(), 2);
    assert!(passkey_wraps
        .iter()
        .all(|wrap| wrap.credential_kind == "password_passkey"));

    // The check constraint still rejects unknown credential kinds.
    let bogus_kind = NewUserSeedWrapping::new(
        user.uuid,
        "definitely-not-a-credential-kind",
        vec![0x33; 32],
        SEED_WRAP_VERSION_V1,
        vec![0x44; 64],
    );
    assert!(matches!(
        app_state.db.create_user_seed_wrapping(bogus_kind),
        Err(DBError::UserSeedWrappingError(
            UserSeedWrappingError::DatabaseError(diesel::result::Error::DatabaseError(
                diesel::result::DatabaseErrorKind::CheckViolation,
                _,
            ))
        ))
    ));

    // Deleting by kind removes exactly the composite wraps.
    let removed = app_state
        .db
        .delete_user_seed_wrappings_for_user_and_kind(
            user.uuid,
            CredentialKind::PasswordPasskey.as_str(),
        )
        .expect("composite wraps should delete");
    assert_eq!(removed, 2);
    let remaining = app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(
            user.uuid,
            CredentialKind::PasswordPasskey.as_str(),
        )
        .unwrap();
    assert!(remaining.is_empty());

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_seed_wrap_substitution_fails_before_issuing_password_session() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let victim_email = format!("aead-tamper-victim-{marker}@example.com");
    let attacker_email = format!("aead-tamper-attacker-{marker}@example.com");
    let victim_password = test_credential("victim-before-tamper");
    let attacker_password = test_credential("attacker-before-tamper");

    let victim = create_password_wrapped_user(
        &app_state,
        project.id,
        victim_email.clone(),
        victim_password,
    )
    .await;
    let attacker = create_password_wrapped_user(
        &app_state,
        project.id,
        attacker_email.clone(),
        attacker_password,
    )
    .await;

    let attacker_login_before_tamper = app_state
        .authenticate_user(
            Some(attacker_email.clone()),
            None,
            attacker_password.to_string(),
            project.id,
        )
        .await
        .expect("untampered attacker login should not error");
    assert!(
        attacker_login_before_tamper.is_some(),
        "untampered attacker login should verify and unwrap"
    );

    copy_victim_seed_wrap_ciphertext_to_attacker(&app_state, &victim, &attacker);

    let attacker_login_after_tamper = app_state
        .authenticate_user(
            Some(attacker_email),
            None,
            attacker_password.to_string(),
            project.id,
        )
        .await;

    assert!(
        matches!(attacker_login_after_tamper, Err(Error::AuthenticationError)),
        "tampered attacker row must fail before issuing a password session"
    );

    let _ = app_state.db.delete_user(&victim);
    let _ = app_state.db.delete_user(&attacker);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_password_verifier_substitution_fails_before_issuing_victim_session() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let victim_email = format!("aead-pw-tamper-victim-{marker}@example.com");
    let attacker_email = format!("aead-pw-tamper-attacker-{marker}@example.com");
    let victim_password = test_credential("victim-before-verifier-row-tamper");
    let attacker_password = test_credential("attacker-before-verifier-row-tamper");

    let victim = create_password_wrapped_user(
        &app_state,
        project.id,
        victim_email.clone(),
        victim_password,
    )
    .await;
    let attacker =
        create_password_wrapped_user(&app_state, project.id, attacker_email, attacker_password)
            .await;

    let victim_login_before_tamper = app_state
        .authenticate_user(
            Some(victim_email.clone()),
            None,
            victim_password.to_string(),
            project.id,
        )
        .await
        .expect("untampered victim login should not error");
    assert!(
        victim_login_before_tamper.is_some(),
        "untampered victim login should verify and unwrap"
    );

    copy_attacker_password_verifier_to_victim(&app_state, &attacker, &victim);

    let victim_shell_login_after_tamper = app_state
        .authenticate_user(
            Some(victim_email),
            None,
            attacker_password.to_string(),
            project.id,
        )
        .await;

    assert!(
        matches!(
            victim_shell_login_after_tamper,
            Err(Error::AuthenticationError)
        ),
        "copied attacker password verifier must not produce a victim session"
    );

    let _ = app_state.db.delete_user(&victim);
    let _ = app_state.db.delete_user(&attacker);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_victim_password_verifier_copy_to_attacker_does_not_issue_attacker_session() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let victim_email = format!("aead-pw-copy-victim-{marker}@example.com");
    let attacker_email = format!("aead-pw-copy-attacker-{marker}@example.com");
    let victim_password = test_credential("victim-before-copy-to-attacker");
    let attacker_password = test_credential("attacker-before-copy-to-attacker");

    let victim =
        create_password_wrapped_user(&app_state, project.id, victim_email, victim_password).await;
    let attacker = create_password_wrapped_user(
        &app_state,
        project.id,
        attacker_email.clone(),
        attacker_password,
    )
    .await;

    copy_victim_password_verifier_to_attacker(&app_state, &victim, &attacker);

    let attacker_password_login_after_tamper = app_state
        .authenticate_user(
            Some(attacker_email.clone()),
            None,
            attacker_password.to_string(),
            project.id,
        )
        .await
        .expect("attacker login with attacker password should not error");
    assert!(
        attacker_password_login_after_tamper.is_none(),
        "attacker password must not verify after victim password verifier is copied into attacker row"
    );

    let victim_password_login_in_attacker_row = app_state
        .authenticate_user(
            Some(attacker_email),
            None,
            victim_password.to_string(),
            project.id,
        )
        .await;
    assert!(
        matches!(
            victim_password_login_in_attacker_row,
            Err(Error::AuthenticationError)
        ),
        "even the password that matches the copied verifier must not unwrap the attacker's seed context"
    );

    let _ = app_state.db.delete_user(&victim);
    let _ = app_state.db.delete_user(&attacker);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_password_change_invalidates_old_auth_context_and_preserves_seed() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let email = format!("aead-password-change-{marker}@example.com");
    let old_password = test_credential("old-before-change");
    let new_password = test_credential("new-after-change");

    let user =
        create_password_wrapped_user(&app_state, project.id, email.clone(), old_password).await;

    let old_login = app_state
        .authenticate_user(
            Some(email.clone()),
            None,
            old_password.to_string(),
            project.id,
        )
        .await
        .expect("old password login should not error")
        .expect("old password login should verify and unwrap");
    let old_key = app_state
        .get_user_key(&old_login.user, &old_login.auth_context, None, None)
        .await
        .expect("old key should derive before password change");

    let new_auth_context = app_state
        .update_user_password_and_seed_wrap(
            &old_login.user,
            &old_login.auth_context,
            new_password.to_string(),
        )
        .await
        .expect("password change should rewrap seed");

    let old_context_after_change =
        app_state.verify_seed_wrap_for_auth_context(&old_login.user, &old_login.auth_context);
    assert!(
        matches!(old_context_after_change, Err(Error::AuthenticationError)),
        "old password auth context must not unwrap after password change"
    );

    let old_password_login_after_change = app_state
        .authenticate_user(
            Some(email.clone()),
            None,
            old_password.to_string(),
            project.id,
        )
        .await
        .expect("old password login after change should not error");
    assert!(
        old_password_login_after_change.is_none(),
        "old password must not authenticate after password change"
    );

    let new_password_login = app_state
        .authenticate_user(Some(email), None, new_password.to_string(), project.id)
        .await
        .expect("new password login should not error")
        .expect("new password should verify and unwrap");
    let new_key = app_state
        .get_user_key(
            &new_password_login.user,
            &new_password_login.auth_context,
            None,
            None,
        )
        .await
        .expect("new key should derive after password change");

    app_state
        .verify_seed_wrap_for_auth_context(&new_password_login.user, &new_auth_context)
        .expect("new auth context returned by password change should unwrap");
    assert_eq!(
        old_key.secret_bytes(),
        new_key.secret_bytes(),
        "normal password change must preserve the existing user seed"
    );

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_password_change_deletes_tampered_stale_password_wraps() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let email = format!("aead-password-change-stale-wrap-{marker}@example.com");
    let old_password = test_credential("old-before-stale-wrap-change");
    let new_password = test_credential("new-after-stale-wrap-change");

    let user =
        create_password_wrapped_user(&app_state, project.id, email.clone(), old_password).await;

    let old_login = app_state
        .authenticate_user(
            Some(email.clone()),
            None,
            old_password.to_string(),
            project.id,
        )
        .await
        .expect("old password login should not error")
        .expect("old password login should verify and unwrap");

    tamper_password_wrap_lookup_hash(&app_state, &user, marker.as_bytes().to_vec());

    app_state
        .update_user_password_and_seed_wrap(
            &old_login.user,
            &old_login.auth_context,
            new_password.to_string(),
        )
        .await
        .expect("password change should delete stale wraps and rewrap seed");

    let old_context_after_change =
        app_state.verify_seed_wrap_for_auth_context(&old_login.user, &old_login.auth_context);
    assert!(
        matches!(old_context_after_change, Err(Error::AuthenticationError)),
        "old auth context must not unwrap after lookup-hash-tampered password wrap replacement"
    );

    let password_wraps = app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(user.uuid, CredentialKind::Password.as_str())
        .expect("post-change password wraps should load");
    assert_eq!(
        password_wraps.len(),
        1,
        "password change must delete every existing password wrap before inserting the replacement"
    );

    let new_password_login = app_state
        .authenticate_user(Some(email), None, new_password.to_string(), project.id)
        .await
        .expect("new password login should not error")
        .expect("new password should verify and unwrap");
    app_state
        .verify_seed_wrap_for_auth_context(
            &new_password_login.user,
            &new_password_login.auth_context,
        )
        .expect("new auth context should unwrap the replacement wrap");

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_password_change_cannot_commit_after_destructive_reset_rotates_seed() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let email = format!("aead-password-change-reset-race-{marker}@example.com");
    let old_password = test_credential("old-before-reset-race");
    let reset_password = test_credential("reset-after-reset-race");
    let racing_password = test_credential("racing-after-stale-change");
    let reset_code = "RACE0001";
    let reset_secret = format!("reset-race-secret-{marker}");

    let user =
        create_password_wrapped_user(&app_state, project.id, email.clone(), old_password).await;

    let old_login = app_state
        .authenticate_user(
            Some(email.clone()),
            None,
            old_password.to_string(),
            project.id,
        )
        .await
        .expect("old password login should not error")
        .expect("old password login should verify and unwrap");
    let old_seed = app_state
        .decrypt_seed_for_auth_context(&old_login.user, &old_login.auth_context)
        .expect("old auth context should unwrap before reset");
    let expected_old_password_enc = old_login
        .user
        .password_enc
        .clone()
        .expect("password user should have old password verifier ciphertext");
    let (racing_password_hash, racing_password_enc) = app_state
        .encrypt_user_password_verifier(racing_password.to_string())
        .await
        .expect("racing password verifier should encrypt");
    let stale_racing_wrapping = app_state
        .new_password_seed_wrapping_for_user(&old_login.user, &racing_password_hash, &old_seed)
        .expect("stale racing password wrap should be constructible before reset");

    insert_valid_reset_request_for_user(&app_state, project.id, &user, reset_code, &reset_secret);
    app_state
        .confirm_password_reset(
            email.clone(),
            reset_code.to_string(),
            reset_secret,
            reset_password.to_string(),
            project.id,
        )
        .await
        .expect("destructive reset should win the race and commit first");

    let deployment = app_state.app_mode.to_string();
    let stale_password_change_result = app_state.db.update_user_password_and_seed_wrap(
        &old_login.user,
        &expected_old_password_enc,
        racing_password_enc,
        stale_racing_wrapping,
        &deployment,
        &app_state.enclave_key,
    );
    assert!(
        matches!(
            stale_password_change_result,
            Err(DBError::StaleCredentialState)
        ),
        "password change must fail if destructive reset changed the credential row after old auth proof"
    );

    let old_context_after_reset =
        app_state.verify_seed_wrap_for_auth_context(&old_login.user, &old_login.auth_context);
    assert!(
        matches!(old_context_after_reset, Err(Error::AuthenticationError)),
        "old auth context must remain invalid after the stale password change is rejected"
    );

    let racing_login = app_state
        .authenticate_user(
            Some(email.clone()),
            None,
            racing_password.to_string(),
            project.id,
        )
        .await
        .expect("racing password login should not error");
    assert!(
        racing_login.is_none(),
        "rejected stale password change must not make the racing password valid"
    );

    let reset_login = app_state
        .authenticate_user(Some(email), None, reset_password.to_string(), project.id)
        .await
        .expect("reset password login should not error")
        .expect("reset password should remain valid");
    app_state
        .verify_seed_wrap_for_auth_context(&reset_login.user, &reset_login.auth_context)
        .expect("reset auth context should still unwrap");

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_oauth_seed_wrap_substitution_fails_for_attacker_provider_subject() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let victim_email = format!("aead-oauth-tamper-victim-{marker}@example.com");
    let attacker_email = format!("aead-oauth-tamper-attacker-{marker}@example.com");
    let victim_provider_subject = format!("victim-google-sub-{marker}");
    let attacker_provider_subject = format!("attacker-google-sub-{marker}");

    let victim = create_oauth_wrapped_user(
        &app_state,
        project.id,
        victim_email,
        "google",
        victim_provider_subject,
    )
    .await;
    let attacker = create_oauth_wrapped_user(
        &app_state,
        project.id,
        attacker_email,
        "google",
        attacker_provider_subject.clone(),
    )
    .await;

    let attacker_auth_context = app_state
        .oauth_auth_context_for_user(&attacker, "google", &attacker_provider_subject)
        .expect("attacker OAuth auth context should compute");
    app_state
        .verify_seed_wrap_for_auth_context(&attacker, &attacker_auth_context)
        .expect("untampered attacker OAuth wrap should verify");

    copy_victim_seed_wrap_ciphertext_to_attacker_for_kind(
        &app_state,
        &victim,
        &attacker,
        CredentialKind::OAuth,
    );

    let attacker_unwrap_after_tamper =
        app_state.verify_seed_wrap_for_auth_context(&attacker, &attacker_auth_context);

    assert!(
        matches!(
            attacker_unwrap_after_tamper,
            Err(Error::AuthenticationError)
        ),
        "copied victim OAuth seed wrap must not unwrap for attacker provider subject"
    );

    let _ = app_state.db.delete_user(&victim);
    let _ = app_state.db.delete_user(&attacker);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_oauth_connection_remap_fails_before_victim_seed_unwrap() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let victim_email = format!("aead-oauth-remap-victim-{marker}@example.com");
    let attacker_email = format!("aead-oauth-remap-attacker-{marker}@example.com");
    let victim_provider_subject = format!("victim-google-remap-sub-{marker}");
    let attacker_provider_subject = format!("attacker-google-remap-sub-{marker}");

    let victim = create_oauth_wrapped_user(
        &app_state,
        project.id,
        victim_email,
        "google",
        victim_provider_subject,
    )
    .await;
    let attacker = create_oauth_wrapped_user(
        &app_state,
        project.id,
        attacker_email,
        "google",
        attacker_provider_subject.clone(),
    )
    .await;

    remap_attacker_oauth_connection_to_victim(
        &app_state,
        &attacker,
        &victim,
        &attacker_provider_subject,
    );

    let google_provider = app_state
        .db
        .get_oauth_provider_by_name("google")
        .expect("test OAuth provider lookup should succeed")
        .expect("test OAuth provider should exist after AppState build");
    let remapped_connection = app_state
        .db
        .get_project_user_oauth_connection_by_provider_subject(
            google_provider.id,
            &attacker_provider_subject,
            project.id,
        )
        .expect("remapped OAuth subject lookup should not error")
        .expect("remapped OAuth subject should resolve to a connection");
    assert_eq!(
        remapped_connection.user_id, victim.uuid,
        "DB tamper precondition should map attacker subject to victim user"
    );

    let victim_auth_context_from_attacker_subject = app_state
        .oauth_auth_context_for_user(&victim, "google", &attacker_provider_subject)
        .expect("victim OAuth auth context should compute from remapped subject");
    let victim_unwrap_after_connection_remap = app_state
        .verify_seed_wrap_for_auth_context(&victim, &victim_auth_context_from_attacker_subject);

    assert!(
        matches!(
            victim_unwrap_after_connection_remap,
            Err(Error::AuthenticationError)
        ),
        "remapped attacker OAuth subject must not unwrap victim seed"
    );

    let _ = app_state.db.delete_user(&victim);
    let _ = app_state.db.delete_user(&attacker);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_copied_password_reset_row_mac_fails_for_victim() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let victim_email = format!("aead-reset-tamper-victim-{marker}@example.com");
    let attacker_email = format!("aead-reset-tamper-attacker-{marker}@example.com");
    let victim_password = test_credential("victim-before-reset-row-tamper");
    let attacker_password = test_credential("attacker-before-reset-row-tamper");
    let reset_code = "R3S3T123";
    let reset_secret = format!("reset-secret-{marker}");
    let attempted_new_password = test_credential("attacker-reset-row-new");

    let victim = create_password_wrapped_user(
        &app_state,
        project.id,
        victim_email.clone(),
        victim_password,
    )
    .await;
    let attacker =
        create_password_wrapped_user(&app_state, project.id, attacker_email, attacker_password)
            .await;

    insert_copied_attacker_reset_request_for_victim(
        &app_state,
        project.id,
        &attacker,
        &victim,
        reset_code,
        &reset_secret,
    );

    let victim_reset_after_row_copy = app_state
        .confirm_password_reset(
            victim_email.clone(),
            reset_code.to_string(),
            reset_secret.clone(),
            attempted_new_password.to_string(),
            project.id,
        )
        .await;

    assert!(
        matches!(
            victim_reset_after_row_copy,
            Err(Error::InvalidPasswordResetRequest)
        ),
        "victim reset must not find a row containing an attacker-bound reset-code MAC"
    );

    let victim_login_after_failed_reset = app_state
        .authenticate_user(
            Some(victim_email),
            None,
            victim_password.to_string(),
            project.id,
        )
        .await
        .expect("victim login after failed reset should not error");
    assert!(
        victim_login_after_failed_reset.is_some(),
        "failed copied reset-row attempt must leave victim password usable"
    );

    let _ = app_state.db.delete_user(&victim);
    let _ = app_state.db.delete_user(&attacker);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_destructive_password_reset_invalidates_old_auth_context_and_rotates_seed() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let email = format!("aead-destructive-reset-{marker}@example.com");
    let old_password = test_credential("old-before-destructive-reset");
    let new_password = test_credential("new-after-destructive-reset");
    let reset_code = "R0T8KEY1";
    let reset_secret = format!("destructive-reset-secret-{marker}");

    let user =
        create_password_wrapped_user(&app_state, project.id, email.clone(), old_password).await;
    let api_key_name = format!("reset-preserved-api-key-{marker}");
    app_state
        .db
        .create_user_api_key(NewUserApiKey::new(
            user.uuid,
            format!("test-api-key-hash-{marker}"),
            api_key_name.clone(),
        ))
        .expect("test API key should insert before destructive reset");

    let old_login = app_state
        .authenticate_user(
            Some(email.clone()),
            None,
            old_password.to_string(),
            project.id,
        )
        .await
        .expect("old password login should not error")
        .expect("old password login should verify and unwrap");
    let old_key = app_state
        .get_user_key(&old_login.user, &old_login.auth_context, None, None)
        .await
        .expect("old key should derive before destructive reset");
    let old_authenticated_seed = app_state
        .decrypt_seed_for_auth_context(&old_login.user, &old_login.auth_context)
        .expect("old auth context should unwrap old seed before destructive reset");

    insert_valid_reset_request_for_user(&app_state, project.id, &user, reset_code, &reset_secret);
    app_state
        .confirm_password_reset(
            email.clone(),
            reset_code.to_string(),
            reset_secret,
            new_password.to_string(),
            project.id,
        )
        .await
        .expect("destructive password reset should complete");

    let old_context_after_reset =
        app_state.verify_seed_wrap_for_auth_context(&old_login.user, &old_login.auth_context);
    assert!(
        matches!(old_context_after_reset, Err(Error::AuthenticationError)),
        "old auth context must not unwrap after destructive reset"
    );

    let old_password_login_after_reset = app_state
        .authenticate_user(
            Some(email.clone()),
            None,
            old_password.to_string(),
            project.id,
        )
        .await
        .expect("old password login after reset should not error");
    assert!(
        old_password_login_after_reset.is_none(),
        "old password must not authenticate after destructive reset"
    );

    let new_password_login = app_state
        .authenticate_user(Some(email), None, new_password.to_string(), project.id)
        .await
        .expect("new password login should not error")
        .expect("new password should verify and unwrap after reset");
    let new_key = app_state
        .get_user_key(
            &new_password_login.user,
            &new_password_login.auth_context,
            None,
            None,
        )
        .await
        .expect("new key should derive after destructive reset");

    assert_ne!(
        old_key.secret_bytes(),
        new_key.secret_bytes(),
        "destructive password reset must rotate the user seed"
    );

    let new_authenticated_seed = app_state
        .decrypt_seed_for_auth_context(&new_password_login.user, &new_password_login.auth_context)
        .expect("new auth context should unwrap new seed after destructive reset");
    assert_ne!(
        old_authenticated_seed, new_authenticated_seed,
        "destructive reset must generate a fresh seed"
    );

    let api_keys_after_reset = app_state
        .db
        .get_all_user_api_keys_for_user(user.uuid)
        .expect("API keys should load after destructive reset");
    assert!(
        api_keys_after_reset.is_empty(),
        "destructive reset must atomically revoke existing user API keys (found {} for {api_key_name})",
        api_keys_after_reset.len()
    );

    let remaining_wraps = app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(user.uuid, CredentialKind::Password.as_str())
        .expect("post-reset seed wraps should load");
    assert_eq!(
        remaining_wraps.len(),
        1,
        "destructive reset should leave exactly one password seed wrap"
    );

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_destructive_password_reset_consumes_other_active_reset_requests() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let email = format!("aead-reset-consumes-stale-{marker}@example.com");
    let old_password = test_credential("old-before-reset-consume");
    let first_new_password = test_credential("new-after-first-reset-consume");
    let second_new_password = test_credential("new-after-stale-reset-consume");
    let first_reset_code = "CONSUME1";
    let first_reset_secret = format!("first-reset-secret-{marker}");
    let stale_reset_code = "CONSUME2";
    let stale_reset_secret = format!("stale-reset-secret-{marker}");

    let user =
        create_password_wrapped_user(&app_state, project.id, email.clone(), old_password).await;

    insert_valid_reset_request_for_user(
        &app_state,
        project.id,
        &user,
        first_reset_code,
        &first_reset_secret,
    );
    insert_valid_reset_request_for_user(
        &app_state,
        project.id,
        &user,
        stale_reset_code,
        &stale_reset_secret,
    );
    assert_eq!(
        active_password_reset_request_count(&app_state, user.uuid),
        2,
        "test setup should create two active reset requests"
    );

    app_state
        .confirm_password_reset(
            email.clone(),
            first_reset_code.to_string(),
            first_reset_secret,
            first_new_password.to_string(),
            project.id,
        )
        .await
        .expect("first destructive password reset should complete");

    assert_eq!(
        active_password_reset_request_count(&app_state, user.uuid),
        0,
        "successful destructive reset must invalidate every other active reset request"
    );

    let stale_reset_result = app_state
        .confirm_password_reset(
            email.clone(),
            stale_reset_code.to_string(),
            stale_reset_secret,
            second_new_password.to_string(),
            project.id,
        )
        .await;
    assert!(
        matches!(stale_reset_result, Err(Error::InvalidPasswordResetRequest)),
        "stale reset credential must not trigger a second destructive reset"
    );

    let first_new_login = app_state
        .authenticate_user(
            Some(email.clone()),
            None,
            first_new_password.to_string(),
            project.id,
        )
        .await
        .expect("first new password login should not error")
        .expect("first new password should still authenticate");
    app_state
        .verify_seed_wrap_for_auth_context(&first_new_login.user, &first_new_login.auth_context)
        .expect("first reset password auth context should still unwrap");

    let stale_new_password_login = app_state
        .authenticate_user(
            Some(email),
            None,
            second_new_password.to_string(),
            project.id,
        )
        .await
        .expect("stale reset password login should not error");
    assert!(
        stale_new_password_login.is_none(),
        "stale reset attempt must not rotate the account to the stale new password"
    );

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_destructive_password_reset_wipes_response_storage_cascade() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let email = format!("aead-reset-cascade-{marker}@example.com");
    let old_password = test_credential("old-before-reset-cascade");
    let new_password = test_credential("new-after-reset-cascade");
    let reset_code = "CASCADE1";
    let reset_secret = format!("cascade-reset-secret-{marker}");

    let user =
        create_password_wrapped_user(&app_state, project.id, email.clone(), old_password).await;
    insert_response_storage_stack_for_user(&app_state, user.uuid);
    assert_response_storage_counts(&app_state, user.uuid, 1);

    insert_valid_reset_request_for_user(&app_state, project.id, &user, reset_code, &reset_secret);
    app_state
        .confirm_password_reset(
            email,
            reset_code.to_string(),
            reset_secret,
            new_password.to_string(),
            project.id,
        )
        .await
        .expect("destructive password reset should complete with response storage rows present");

    assert_response_storage_counts(&app_state, user.uuid, 0);

    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_atomic_response_tool_items_overwrite_child_linkage_and_order_timestamps() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let owner = create_response_transaction_test_user(&app_state, project.id, marker, "owner");
    let hostile = create_response_transaction_test_user(&app_state, project.id, marker, "hostile");
    let owner_conversation = insert_response_transaction_test_conversation(&app_state, owner.uuid);
    let hostile_conversation =
        insert_response_transaction_test_conversation(&app_state, hostile.uuid);

    let response_uuid = Uuid::new_v4();
    let message_uuid = Uuid::new_v4();
    let first_call_uuid = Uuid::new_v4();
    let first_output_uuid = Uuid::new_v4();
    let second_call_uuid = Uuid::new_v4();
    let second_output_uuid = Uuid::new_v4();

    let persisted = app_state
        .db
        .create_response_with_message_and_tool_items(
            response_transaction_test_response(response_uuid, owner.uuid, owner_conversation),
            NewUserMessage {
                uuid: message_uuid,
                conversation_id: hostile_conversation,
                response_id: Some(i64::MAX),
                user_id: hostile.uuid,
                content_enc: vec![1, 2, 3],
                prompt_tokens: 3,
            },
            vec![
                response_transaction_test_tool_pair(
                    first_call_uuid,
                    first_output_uuid,
                    hostile.uuid,
                    hostile_conversation,
                ),
                response_transaction_test_tool_pair(
                    second_call_uuid,
                    second_output_uuid,
                    hostile.uuid,
                    hostile_conversation,
                ),
            ],
        )
        .expect("atomic response transaction should succeed");

    assert_eq!(persisted.response.uuid, response_uuid);
    assert_eq!(persisted.response.user_id, owner.uuid);
    assert_eq!(persisted.response.conversation_id, owner_conversation);
    assert_eq!(persisted.user_message.uuid, message_uuid);
    assert_eq!(persisted.user_message.user_id, owner.uuid);
    assert_eq!(persisted.user_message.conversation_id, owner_conversation);
    assert_eq!(
        persisted.user_message.response_id,
        Some(persisted.response.id)
    );
    assert_eq!(persisted.tool_items.len(), 2);

    let mut previous_created_at = persisted.user_message.created_at;
    for pair in &persisted.tool_items {
        assert_eq!(pair.tool_call.user_id, owner.uuid);
        assert_eq!(pair.tool_call.conversation_id, owner_conversation);
        assert_eq!(pair.tool_call.response_id, Some(persisted.response.id));
        assert_eq!(
            pair.tool_call
                .created_at
                .signed_duration_since(previous_created_at),
            chrono::Duration::microseconds(1),
            "each tool call must immediately follow the preceding durable item"
        );

        assert_eq!(pair.tool_output.user_id, owner.uuid);
        assert_eq!(pair.tool_output.conversation_id, owner_conversation);
        assert_eq!(pair.tool_output.response_id, Some(persisted.response.id));
        assert_eq!(pair.tool_output.tool_call_fk, pair.tool_call.id);
        assert_eq!(
            pair.tool_output
                .created_at
                .signed_duration_since(pair.tool_call.created_at),
            chrono::Duration::microseconds(1),
            "each tool output must immediately follow its directly linked call"
        );

        previous_created_at = pair.tool_output.created_at;
    }
    assert_eq!(persisted.last_item_created_at, previous_created_at);

    assert_response_transaction_row_counts(
        &app_state,
        response_uuid,
        message_uuid,
        &[first_call_uuid, second_call_uuid],
        &[first_output_uuid, second_output_uuid],
        (1, 1, 2, 2),
    );

    // Text-only Responses requests use the same atomic insert path with no
    // precomputed tool items; keep that compatibility path covered explicitly.
    let text_response_uuid = Uuid::new_v4();
    let text_message_uuid = Uuid::new_v4();
    let text_only = app_state
        .db
        .create_response_with_message_and_tool_items(
            response_transaction_test_response(text_response_uuid, owner.uuid, owner_conversation),
            NewUserMessage {
                uuid: text_message_uuid,
                conversation_id: owner_conversation,
                response_id: None,
                user_id: owner.uuid,
                content_enc: vec![10, 11, 12],
                prompt_tokens: 3,
            },
            Vec::new(),
        )
        .expect("text-only atomic response transaction should succeed");

    assert!(text_only.tool_items.is_empty());
    assert_eq!(
        text_only.last_item_created_at,
        text_only.user_message.created_at
    );
    assert_response_transaction_row_counts(
        &app_state,
        text_response_uuid,
        text_message_uuid,
        &[],
        &[],
        (1, 1, 0, 0),
    );

    let _ = app_state.db.delete_user(&owner);
    let _ = app_state.db.delete_user(&hostile);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_atomic_response_tool_items_reject_wrong_owner_without_partial_rows() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let conversation_owner =
        create_response_transaction_test_user(&app_state, project.id, marker, "conversation-owner");
    let requester =
        create_response_transaction_test_user(&app_state, project.id, marker, "requester");
    let conversation_id =
        insert_response_transaction_test_conversation(&app_state, conversation_owner.uuid);

    let response_uuid = Uuid::new_v4();
    let message_uuid = Uuid::new_v4();
    let call_uuid = Uuid::new_v4();
    let output_uuid = Uuid::new_v4();
    let result = app_state.db.create_response_with_message_and_tool_items(
        response_transaction_test_response(response_uuid, requester.uuid, conversation_id),
        NewUserMessage {
            uuid: message_uuid,
            conversation_id,
            response_id: None,
            user_id: requester.uuid,
            content_enc: vec![4, 5, 6],
            prompt_tokens: 3,
        },
        vec![response_transaction_test_tool_pair(
            call_uuid,
            output_uuid,
            requester.uuid,
            conversation_id,
        )],
    );

    assert!(
        matches!(
            result,
            Err(DBError::ResponsesError(
                ResponsesError::ConversationNotFound
            ))
        ),
        "a response must not be created in another user's conversation"
    );
    assert_response_transaction_row_counts(
        &app_state,
        response_uuid,
        message_uuid,
        &[call_uuid],
        &[output_uuid],
        (0, 0, 0, 0),
    );

    let _ = app_state.db.delete_user(&conversation_owner);
    let _ = app_state.db.delete_user(&requester);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_atomic_response_tool_items_roll_back_on_mid_batch_constraint_failure() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let owner = create_response_transaction_test_user(&app_state, project.id, marker, "rollback");
    let conversation_id = insert_response_transaction_test_conversation(&app_state, owner.uuid);

    let response_uuid = Uuid::new_v4();
    let message_uuid = Uuid::new_v4();
    let first_call_uuid = Uuid::new_v4();
    let second_call_uuid = Uuid::new_v4();
    let duplicate_output_uuid = Uuid::new_v4();
    let result = app_state.db.create_response_with_message_and_tool_items(
        response_transaction_test_response(response_uuid, owner.uuid, conversation_id),
        NewUserMessage {
            uuid: message_uuid,
            conversation_id,
            response_id: None,
            user_id: owner.uuid,
            content_enc: vec![7, 8, 9],
            prompt_tokens: 3,
        },
        vec![
            response_transaction_test_tool_pair(
                first_call_uuid,
                duplicate_output_uuid,
                owner.uuid,
                conversation_id,
            ),
            response_transaction_test_tool_pair(
                second_call_uuid,
                duplicate_output_uuid,
                owner.uuid,
                conversation_id,
            ),
        ],
    );

    assert!(
        matches!(
            result,
            Err(DBError::ResponsesError(ResponsesError::DatabaseError(
                diesel::result::Error::DatabaseError(
                    diesel::result::DatabaseErrorKind::UniqueViolation,
                    _
                )
            )))
        ),
        "the second output must fail specifically on its duplicate UUID"
    );
    assert_response_transaction_row_counts(
        &app_state,
        response_uuid,
        message_uuid,
        &[first_call_uuid, second_call_uuid],
        &[duplicate_output_uuid],
        (0, 0, 0, 0),
    );

    let _ = app_state.db.delete_user(&owner);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_response_storage_completion_acknowledges_durable_assistant() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let user =
        create_response_transaction_test_user(&app_state, project.id, marker, "storage-completion");
    let conversation_id = insert_response_transaction_test_conversation(&app_state, user.uuid);
    let response_uuid = Uuid::new_v4();
    let response = app_state
        .db
        .create_response(response_transaction_test_response(
            response_uuid,
            user.uuid,
            conversation_id,
        ))
        .expect("response should insert");
    let assistant_item_id = Uuid::new_v4();
    let assistant_text = "durable assistant before completion";
    let user_key = SecretKey::from_slice(&[7u8; 32]).expect("test key should be valid");
    let decryption_key = user_key;
    let (storage_tx, storage_rx) = mpsc::channel(8);
    let (terminal_tx, mut terminal_rx) = oneshot::channel();
    let storage_handle = tokio::spawn(storage_task(
        storage_rx,
        None,
        Some(terminal_tx),
        app_state.db.clone(),
        response.id,
        response_uuid,
        Utc::now(),
        conversation_id,
        user.uuid,
        user_key,
    ));

    storage_tx
        .send(StorageMessage::MessageStarted {
            item_id: assistant_item_id,
        })
        .await
        .expect("queue assistant start");
    storage_tx
        .send(StorageMessage::ContentDelta {
            item_id: assistant_item_id,
            delta: assistant_text.to_string(),
        })
        .await
        .expect("queue assistant content");
    storage_tx
        .send(StorageMessage::MessageDone {
            item_id: assistant_item_id,
            finish_reason: "stop".to_string(),
        })
        .await
        .expect("queue assistant completion");
    storage_tx
        .send(StorageMessage::Terminal(ResponseTerminal::Completed {
            finish_reason: "stop".to_string(),
        }))
        .await
        .expect("queue response completion");

    let terminal = (&mut terminal_rx)
        .await
        .expect("terminal sender should finish")
        .expect("terminal persistence should succeed")
        .expect("response still exists");
    assert_eq!(terminal.status(), ResponseStatus::Completed);
    let persisted_response = app_state
        .db
        .get_response_by_uuid_and_user(response_uuid, user.uuid)
        .expect("completed response should be readable");
    assert_eq!(persisted_response.status, ResponseStatus::Completed);
    let assistant = app_state
        .db
        .get_assistant_message_by_uuid(assistant_item_id)
        .expect("assistant lookup should succeed")
        .expect("assistant should exist before completion acknowledgement");
    assert_eq!(assistant.response_id, Some(response.id));
    assert_eq!(assistant.status, "completed");
    assert_eq!(assistant.finish_reason.as_deref(), Some("stop"));
    let plaintext = decrypt_with_key(
        &decryption_key,
        assistant
            .content_enc
            .as_deref()
            .expect("completed assistant should have ciphertext"),
    )
    .expect("assistant ciphertext should decrypt");
    assert_eq!(plaintext, assistant_text.as_bytes());

    assert_eq!(
        storage_handle.await.expect("join storage task"),
        StorageTaskOutcome::Completed
    );
    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_response_storage_terminal_yields_to_committed_authoritative_status() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    for (persisted_status, requested, expected_outcome) in [
        (
            ResponseStatus::Cancelled,
            ResponseTerminal::Completed {
                finish_reason: "stop".to_string(),
            },
            StorageTaskOutcome::Cancelled,
        ),
        (
            ResponseStatus::Completed,
            ResponseTerminal::Cancelled,
            StorageTaskOutcome::Completed,
        ),
    ] {
        let project = first_active_project(&app_state);
        let marker = Uuid::new_v4();
        let user = create_response_transaction_test_user(
            &app_state,
            project.id,
            marker,
            "storage-cancellation-race",
        );
        let conversation_id = insert_response_transaction_test_conversation(&app_state, user.uuid);
        let response_uuid = Uuid::new_v4();
        let response = app_state
            .db
            .create_response(response_transaction_test_response(
                response_uuid,
                user.uuid,
                conversation_id,
            ))
            .expect("response should insert");
        app_state
            .db
            .update_response_status_if_current(
                response.id,
                ResponseStatus::InProgress,
                persisted_status,
                Some(Utc::now()),
            )
            .expect("competing terminal should commit");
        let user_key = SecretKey::from_slice(&[8u8; 32]).expect("test key should be valid");
        let (storage_tx, storage_rx) = mpsc::channel(2);
        let (terminal_tx, mut terminal_rx) = oneshot::channel();
        let storage_handle = tokio::spawn(storage_task(
            storage_rx,
            None,
            Some(terminal_tx),
            app_state.db.clone(),
            response.id,
            response_uuid,
            Utc::now(),
            conversation_id,
            user.uuid,
            user_key,
        ));
        storage_tx
            .send(StorageMessage::Terminal(requested))
            .await
            .expect("queue racing response completion");

        let terminal = (&mut terminal_rx)
            .await
            .expect("terminal sender should finish")
            .expect("terminal persistence should succeed")
            .expect("response still exists");
        assert_eq!(terminal.status(), persisted_status);
        let persisted_response = app_state
            .db
            .get_response_by_uuid_and_user(response_uuid, user.uuid)
            .expect("cancelled response should be readable");
        assert_eq!(persisted_response.status, persisted_status);

        assert_eq!(
            storage_handle.await.expect("join storage task"),
            expected_outcome
        );
        let _ = app_state.db.delete_user(&user);
    }
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_response_storage_write_failure_never_acknowledges_completion() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let user = create_response_transaction_test_user(
        &app_state,
        project.id,
        marker,
        "storage-write-failure",
    );
    let conversation_id = insert_response_transaction_test_conversation(&app_state, user.uuid);
    let response_uuid = Uuid::new_v4();
    let response = app_state
        .db
        .create_response(response_transaction_test_response(
            response_uuid,
            user.uuid,
            conversation_id,
        ))
        .expect("response should insert");
    let missing_conversation_id = i64::MAX;
    let assistant_item_id = Uuid::new_v4();
    let user_key = SecretKey::from_slice(&[9u8; 32]).expect("test key should be valid");
    let (storage_tx, storage_rx) = mpsc::channel(8);
    let (terminal_tx, mut terminal_rx) = oneshot::channel();
    let storage_handle = tokio::spawn(storage_task(
        storage_rx,
        None,
        Some(terminal_tx),
        app_state.db.clone(),
        response.id,
        response_uuid,
        Utc::now(),
        missing_conversation_id,
        user.uuid,
        user_key,
    ));
    storage_tx
        .send(StorageMessage::MessageStarted {
            item_id: assistant_item_id,
        })
        .await
        .expect("queue assistant start");
    storage_tx
        .send(StorageMessage::ContentDelta {
            item_id: assistant_item_id,
            delta: "must not be acknowledged".to_string(),
        })
        .await
        .expect("queue assistant content");
    storage_tx
        .send(StorageMessage::MessageDone {
            item_id: assistant_item_id,
            finish_reason: "stop".to_string(),
        })
        .await
        .expect("queue assistant completion");
    storage_tx
        .send(StorageMessage::Terminal(ResponseTerminal::Completed {
            finish_reason: "stop".to_string(),
        }))
        .await
        .expect("queue response completion");

    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(250), &mut terminal_rx)
            .await
            .is_err(),
        "failed item persistence must not acknowledge a terminal"
    );
    assert!(
        !storage_handle.is_finished(),
        "storage must retain ownership while cleanup retries"
    );
    let persisted_response = app_state
        .db
        .get_response_by_uuid_and_user(response_uuid, user.uuid)
        .expect("unfinished response should be readable");
    assert_eq!(persisted_response.status, ResponseStatus::InProgress);
    assert!(
        app_state
            .db
            .get_assistant_message_by_uuid(assistant_item_id)
            .expect("assistant lookup should succeed")
            .is_none(),
        "failed assistant write must not produce a false durable item"
    );

    // Deleting this disposable row lets the retrying worker establish that no
    // terminal can be published, without pretending the failed write succeeded.
    app_state
        .db
        .delete_response(response_uuid, user.uuid)
        .expect("delete test response");
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), terminal_rx)
            .await
            .expect("storage should notice deletion")
            .expect("terminal sender")
            .expect("deletion is authoritative")
            .is_none()
    );
    assert_eq!(
        storage_handle.await.expect("join storage task"),
        StorageTaskOutcome::Failed
    );
    let _ = app_state.db.delete_user(&user);
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_conversation_item_lookup_matches_list_and_stays_in_its_conversation() {
    let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
        eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
        return;
    };

    let app_state = build_local_test_app_state(database_url).await;
    let project = first_active_project(&app_state);
    let marker = Uuid::new_v4();
    let owner = create_response_transaction_test_user(&app_state, project.id, marker, "owner");
    let other = create_response_transaction_test_user(&app_state, project.id, marker, "other");
    let user_key = SecretKey::from_slice(&[0x42; 32]).expect("valid test key");

    let conversation = insert_response_transaction_test_conversation(&app_state, owner.uuid);
    let sibling_conversation =
        insert_response_transaction_test_conversation(&app_state, owner.uuid);
    let other_conversation = insert_response_transaction_test_conversation(&app_state, other.uuid);
    let items =
        insert_conversation_item_of_each_type(&app_state, &user_key, owner.uuid, conversation)
            .await;
    let sibling_items = insert_conversation_item_of_each_type(
        &app_state,
        &user_key,
        owner.uuid,
        sibling_conversation,
    )
    .await;
    let other_items = insert_conversation_item_of_each_type(
        &app_state,
        &user_key,
        other.uuid,
        other_conversation,
    )
    .await;

    // The list endpoint's projection is the reference for every item type.
    let listed = app_state
        .db
        .get_conversation_context_messages(
            conversation,
            100,
            None,
            "asc",
            crate::web::responses::constants::MAX_CONVERSATION_ITEMS_LIST_BYTES,
        )
        .expect("conversation items should list")
        .items;
    assert_eq!(listed.len(), items.len());
    for (fixture, listed_item) in items.iter().zip(&listed) {
        assert_eq!(listed_item.uuid, fixture.uuid);
        assert_eq!(listed_item.message_type, fixture.message_type);

        let fetched = app_state
            .db
            .get_conversation_item(conversation, fixture.uuid)
            .expect("conversation item lookup should query")
            .expect("conversation item should be found");
        assert_eq!(
            format!("{fetched:?}"),
            format!("{listed_item:?}"),
            "{} lookup must return the same row as the list query",
            fixture.message_type
        );

        let item = serde_json::to_value(
            ConversationItemConverter::message_to_item(&fetched, &user_key)
                .expect("fetched conversation item should convert"),
        )
        .expect("conversation item should serialize");
        assert_eq!(item["type"], fixture.item_type);
        assert_eq!(item["id"], serde_json::json!(fixture.uuid));
        assert!(
            item.to_string().contains(fixture.text),
            "{} item should carry its decrypted content",
            fixture.message_type
        );
    }

    assert!(app_state
        .db
        .get_conversation_item(conversation, Uuid::new_v4())
        .expect("missing item lookup should query")
        .is_none());
    for (conversation_id, fixtures) in [
        (sibling_conversation, &sibling_items),
        (other_conversation, &other_items),
    ] {
        for fixture in fixtures {
            assert!(app_state
                .db
                .get_conversation_item(conversation_id, fixture.uuid)
                .expect("own conversation lookup should query")
                .is_some());
            assert!(
                app_state
                    .db
                    .get_conversation_item(conversation, fixture.uuid)
                    .expect("cross-conversation lookup should query")
                    .is_none(),
                "{} item from another conversation must not be returned",
                fixture.message_type
            );
        }
    }

    let _ = app_state.db.delete_user(&owner);
    let _ = app_state.db.delete_user(&other);
}

fn create_response_transaction_test_user(
    app_state: &AppState,
    project_id: i32,
    marker: Uuid,
    label: &str,
) -> User {
    app_state
        .db
        .create_user(NewUser::new(
            Some(format!("atomic-response-{label}-{marker}@example.com")),
            None,
            project_id,
        ))
        .expect("response transaction test user should insert")
}

fn insert_response_transaction_test_conversation(app_state: &AppState, user_id: Uuid) -> i64 {
    let conn = &mut app_state
        .db
        .get_pool()
        .get()
        .expect("test database connection should be available");

    NewConversation {
        uuid: Uuid::new_v4(),
        user_id,
        project_id: None,
        is_pinned: false,
        metadata_enc: None,
    }
    .insert(conn)
    .expect("response transaction test conversation should insert")
    .id
}

fn response_transaction_test_response(
    uuid: Uuid,
    user_id: Uuid,
    conversation_id: i64,
) -> NewResponse {
    NewResponse {
        uuid,
        user_id,
        conversation_id,
        status: ResponseStatus::InProgress,
        model: "atomic-response-transaction-test".to_string(),
        temperature: None,
        top_p: None,
        max_output_tokens: None,
        tool_choice: None,
        parallel_tool_calls: false,
        store: true,
        metadata_enc: None,
    }
}

fn response_transaction_test_tool_pair(
    call_uuid: Uuid,
    output_uuid: Uuid,
    hostile_user_id: Uuid,
    hostile_conversation_id: i64,
) -> (NewToolCall, NewToolOutput) {
    (
        NewToolCall {
            uuid: call_uuid,
            conversation_id: hostile_conversation_id,
            response_id: Some(i64::MAX),
            user_id: hostile_user_id,
            name: "read_image".to_string(),
            arguments_enc: Some(vec![10, 11, 12]),
            argument_tokens: 3,
            status: "completed".to_string(),
            created_at: Utc::now(),
        },
        NewToolOutput {
            uuid: output_uuid,
            conversation_id: hostile_conversation_id,
            response_id: Some(i64::MAX),
            user_id: hostile_user_id,
            tool_call_fk: i64::MAX,
            output_enc: vec![13, 14, 15],
            output_tokens: 3,
            status: "completed".to_string(),
            error: None,
            created_at: Utc::now(),
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn assert_response_transaction_row_counts(
    app_state: &AppState,
    response_uuid: Uuid,
    message_uuid: Uuid,
    call_uuids: &[Uuid],
    output_uuids: &[Uuid],
    expected: (i64, i64, i64, i64),
) {
    let conn = &mut app_state
        .db
        .get_pool()
        .get()
        .expect("test database connection should be available");

    let response_count = responses::table
        .filter(responses::uuid.eq(response_uuid))
        .count()
        .get_result::<i64>(conn)
        .expect("response count should query");
    let message_count = user_messages::table
        .filter(user_messages::uuid.eq(message_uuid))
        .count()
        .get_result::<i64>(conn)
        .expect("user message count should query");
    let call_count = tool_calls::table
        .filter(tool_calls::uuid.eq_any(call_uuids))
        .count()
        .get_result::<i64>(conn)
        .expect("tool call count should query");
    let output_count = tool_outputs::table
        .filter(tool_outputs::uuid.eq_any(output_uuids))
        .count()
        .get_result::<i64>(conn)
        .expect("tool output count should query");

    assert_eq!(
        (response_count, message_count, call_count, output_count),
        expected,
        "response transaction row counts"
    );
}

struct ConversationItemFixture {
    uuid: Uuid,
    message_type: &'static str,
    item_type: &'static str,
    text: &'static str,
}

/// Inserts one encrypted item of each conversation item type, in list order.
async fn insert_conversation_item_of_each_type(
    app_state: &AppState,
    user_key: &SecretKey,
    user_id: Uuid,
    conversation_id: i64,
) -> Vec<ConversationItemFixture> {
    let user_content = serde_json::to_string(&MessageContent::Text("lookup user text".into()))
        .expect("user content should serialize");
    let user_content_enc = encrypt_with_key(user_key, user_content.as_bytes()).await;
    let assistant_content_enc = encrypt_with_key(user_key, b"lookup assistant text").await;
    let arguments_enc = encrypt_with_key(user_key, b"lookup tool arguments").await;
    let output_enc = encrypt_with_key(user_key, b"lookup tool output").await;
    let reasoning_content_enc = encrypt_with_key(user_key, b"lookup reasoning text").await;

    let conn = &mut app_state
        .db
        .get_pool()
        .get()
        .expect("test database connection should be available");

    let response = response_transaction_test_response(Uuid::new_v4(), user_id, conversation_id)
        .insert(conn)
        .expect("item lookup test response should insert");
    let user_message = NewUserMessage {
        uuid: Uuid::new_v4(),
        conversation_id,
        response_id: Some(response.id),
        user_id,
        content_enc: user_content_enc,
        prompt_tokens: 3,
    }
    .insert(conn)
    .expect("item lookup test user message should insert");
    // Later items follow the user message so the list order is deterministic.
    let after_user_message =
        |offset: i64| user_message.created_at + chrono::Duration::microseconds(offset);
    let assistant_message = NewAssistantMessage {
        uuid: Uuid::new_v4(),
        conversation_id,
        response_id: Some(response.id),
        user_id,
        content_enc: Some(assistant_content_enc),
        completion_tokens: 3,
        status: "completed".to_string(),
        finish_reason: Some("stop".to_string()),
        created_at: after_user_message(1),
    }
    .insert(conn)
    .expect("item lookup test assistant message should insert");
    let tool_call = NewToolCall {
        uuid: Uuid::new_v4(),
        conversation_id,
        response_id: Some(response.id),
        user_id,
        name: "item_lookup_test_tool".to_string(),
        arguments_enc: Some(arguments_enc),
        argument_tokens: 3,
        status: "completed".to_string(),
        created_at: after_user_message(2),
    }
    .insert(conn)
    .expect("item lookup test tool call should insert");
    let tool_output = NewToolOutput {
        uuid: Uuid::new_v4(),
        conversation_id,
        response_id: Some(response.id),
        user_id,
        tool_call_fk: tool_call.id,
        output_enc,
        output_tokens: 3,
        status: "completed".to_string(),
        error: None,
        created_at: after_user_message(3),
    }
    .insert(conn)
    .expect("item lookup test tool output should insert");
    let reasoning_item = NewReasoningItem {
        uuid: Uuid::new_v4(),
        conversation_id,
        response_id: Some(response.id),
        assistant_message_id: Some(assistant_message.id),
        user_id,
        content_enc: Some(reasoning_content_enc),
        summary_enc: None,
        reasoning_tokens: 3,
        status: "completed".to_string(),
        created_at: after_user_message(4),
    }
    .insert(conn)
    .expect("item lookup test reasoning item should insert");

    vec![
        ConversationItemFixture {
            uuid: user_message.uuid,
            message_type: "user",
            item_type: "message",
            text: "lookup user text",
        },
        ConversationItemFixture {
            uuid: assistant_message.uuid,
            message_type: "assistant",
            item_type: "message",
            text: "lookup assistant text",
        },
        ConversationItemFixture {
            uuid: tool_call.uuid,
            message_type: "tool_call",
            item_type: "function_call",
            text: "lookup tool arguments",
        },
        ConversationItemFixture {
            uuid: tool_output.uuid,
            message_type: "tool_output",
            item_type: "function_call_output",
            text: "lookup tool output",
        },
        ConversationItemFixture {
            uuid: reasoning_item.uuid,
            message_type: "reasoning",
            item_type: "reasoning",
            text: "lookup reasoning text",
        },
    ]
}

async fn build_local_test_app_state(database_url: String) -> AppState {
    let db = setup_test_db(database_url);
    AppStateBuilder::default()
        .app_mode(AppMode::Local)
        .db(db)
        .enclave_key([42u8; 32].to_vec())
        .aws_credential_manager(Arc::new(RwLock::new(None)))
        .openai_api_base("http://localhost:9".to_string())
        .tinfoil_api_base("http://localhost:9".to_string())
        .jwt_secret([24u8; 32].to_vec())
        .build()
        .await
        .expect("local test app state should build")
}

fn first_active_project(app_state: &AppState) -> OrgProject {
    let conn = &mut app_state
        .db
        .get_pool()
        .get()
        .expect("test database connection should be available");

    org_projects::table
        .filter(org_projects::status.eq("active"))
        .order(org_projects::id.asc())
        .first::<OrgProject>(conn)
        .expect("test database should contain at least one active project")
}

fn insert_response_storage_stack_for_user(app_state: &AppState, user_id: Uuid) {
    let conn = &mut app_state
        .db
        .get_pool()
        .get()
        .expect("test database connection should be available");

    let conversation_project = NewConversationProject {
        uuid: Uuid::new_v4(),
        user_id,
        name_enc: vec![25, 26, 27],
    }
    .insert(conn)
    .expect("test conversation project should insert");

    let conversation = NewConversation {
        uuid: Uuid::new_v4(),
        user_id,
        project_id: Some(conversation_project.id),
        is_pinned: false,
        metadata_enc: Some(vec![1, 2, 3]),
    }
    .insert(conn)
    .expect("test conversation should insert");

    let response = NewResponse {
        uuid: Uuid::new_v4(),
        user_id,
        conversation_id: conversation.id,
        status: ResponseStatus::Completed,
        model: "aead-reset-cascade-test".to_string(),
        temperature: None,
        top_p: None,
        max_output_tokens: None,
        tool_choice: None,
        parallel_tool_calls: false,
        store: true,
        metadata_enc: Some(vec![4, 5, 6]),
    }
    .insert(conn)
    .expect("test response should insert");

    NewUserMessage {
        uuid: Uuid::new_v4(),
        conversation_id: conversation.id,
        response_id: Some(response.id),
        user_id,
        content_enc: vec![7, 8, 9],
        prompt_tokens: 3,
    }
    .insert(conn)
    .expect("test user message should insert");

    let assistant_message = NewAssistantMessage {
        uuid: Uuid::new_v4(),
        conversation_id: conversation.id,
        response_id: Some(response.id),
        user_id,
        content_enc: Some(vec![10, 11, 12]),
        completion_tokens: 3,
        status: "completed".to_string(),
        finish_reason: Some("stop".to_string()),
        created_at: Utc::now(),
    }
    .insert(conn)
    .expect("test assistant message should insert");

    let tool_call = NewToolCall {
        uuid: Uuid::new_v4(),
        conversation_id: conversation.id,
        response_id: Some(response.id),
        user_id,
        name: "aead_reset_test_tool".to_string(),
        arguments_enc: Some(vec![13, 14, 15]),
        argument_tokens: 3,
        status: "completed".to_string(),
        created_at: Utc::now(),
    }
    .insert(conn)
    .expect("test tool call should insert");

    NewToolOutput {
        uuid: Uuid::new_v4(),
        conversation_id: conversation.id,
        response_id: Some(response.id),
        user_id,
        tool_call_fk: tool_call.id,
        output_enc: vec![16, 17, 18],
        output_tokens: 3,
        status: "completed".to_string(),
        error: None,
        created_at: Utc::now(),
    }
    .insert(conn)
    .expect("test tool output should insert");

    NewReasoningItem {
        uuid: Uuid::new_v4(),
        conversation_id: conversation.id,
        response_id: Some(response.id),
        assistant_message_id: Some(assistant_message.id),
        user_id,
        content_enc: Some(vec![19, 20, 21]),
        summary_enc: Some(vec![22, 23, 24]),
        reasoning_tokens: 3,
        status: "completed".to_string(),
        created_at: Utc::now(),
    }
    .insert(conn)
    .expect("test reasoning item should insert");

    let summary_time = Utc::now();
    diesel::insert_into(conversation_summaries::table)
        .values((
            conversation_summaries::user_id.eq(user_id),
            conversation_summaries::conversation_id.eq(conversation.id),
            conversation_summaries::from_created_at.eq(summary_time),
            conversation_summaries::to_created_at.eq(summary_time),
            conversation_summaries::message_count.eq(1),
            conversation_summaries::content_enc.eq(vec![28, 29, 30]),
            conversation_summaries::content_tokens.eq(3),
        ))
        .execute(conn)
        .expect("test conversation summary should insert");
}

fn assert_response_storage_counts(app_state: &AppState, user_id: Uuid, expected_count: i64) {
    let conn = &mut app_state
        .db
        .get_pool()
        .get()
        .expect("test database connection should be available");

    let conversation_count = conversations::table
        .filter(conversations::user_id.eq(user_id))
        .count()
        .get_result::<i64>(conn)
        .expect("conversation count should query");
    let conversation_project_count = conversation_projects::table
        .filter(conversation_projects::user_id.eq(user_id))
        .count()
        .get_result::<i64>(conn)
        .expect("conversation project count should query");
    let conversation_summary_count = conversation_summaries::table
        .filter(conversation_summaries::user_id.eq(user_id))
        .count()
        .get_result::<i64>(conn)
        .expect("conversation summary count should query");
    let response_count = responses::table
        .filter(responses::user_id.eq(user_id))
        .count()
        .get_result::<i64>(conn)
        .expect("response count should query");
    let user_message_count = user_messages::table
        .filter(user_messages::user_id.eq(user_id))
        .count()
        .get_result::<i64>(conn)
        .expect("user message count should query");
    let assistant_message_count = assistant_messages::table
        .filter(assistant_messages::user_id.eq(user_id))
        .count()
        .get_result::<i64>(conn)
        .expect("assistant message count should query");
    let tool_call_count = tool_calls::table
        .filter(tool_calls::user_id.eq(user_id))
        .count()
        .get_result::<i64>(conn)
        .expect("tool call count should query");
    let tool_output_count = tool_outputs::table
        .filter(tool_outputs::user_id.eq(user_id))
        .count()
        .get_result::<i64>(conn)
        .expect("tool output count should query");
    let reasoning_item_count = reasoning_items::table
        .filter(reasoning_items::user_id.eq(user_id))
        .count()
        .get_result::<i64>(conn)
        .expect("reasoning item count should query");

    assert_eq!(conversation_count, expected_count, "conversation row count");
    assert_eq!(
        conversation_project_count, expected_count,
        "conversation project row count"
    );
    assert_eq!(
        conversation_summary_count, expected_count,
        "conversation summary row count"
    );
    assert_eq!(response_count, expected_count, "response row count");
    assert_eq!(user_message_count, expected_count, "user message row count");
    assert_eq!(
        assistant_message_count, expected_count,
        "assistant message row count"
    );
    assert_eq!(tool_call_count, expected_count, "tool call row count");
    assert_eq!(tool_output_count, expected_count, "tool output row count");
    assert_eq!(
        reasoning_item_count, expected_count,
        "reasoning item row count"
    );
}

async fn create_password_wrapped_user(
    app_state: &AppState,
    project_id: i32,
    email: String,
    password: &str,
) -> User {
    let secret_key =
        SecretKey::from_slice(&app_state.enclave_key).expect("test enclave key should be valid");
    let password_hash = generate_hash(password);
    let password_enc = encrypt_with_key(&secret_key, password_hash.as_bytes()).await;
    let user_seed_words = generate_twelve_word_seed(app_state.aws_credential_manager.clone())
        .await
        .expect("test seed should generate")
        .to_string();

    let user = app_state
        .db
        .create_user(NewUser::new(Some(email), Some(password_enc), project_id))
        .expect("test user should insert");

    app_state
        .create_password_seed_wrap_for_user(&user, &password_hash, user_seed_words.as_bytes())
        .expect("test user seed wrap should insert");

    user
}

async fn create_oauth_wrapped_user(
    app_state: &AppState,
    project_id: i32,
    email: String,
    provider_name: &str,
    provider_user_id: String,
) -> User {
    let user_seed_words = generate_twelve_word_seed(app_state.aws_credential_manager.clone())
        .await
        .expect("test seed should generate")
        .to_string();

    let user = app_state
        .db
        .create_user(NewUser::new(Some(email), None, project_id))
        .expect("test OAuth user should insert");

    let provider = app_state
        .db
        .get_oauth_provider_by_name(provider_name)
        .expect("test OAuth provider lookup should succeed")
        .expect("test OAuth provider should exist after AppState build");

    app_state
        .db
        .create_user_oauth_connection(NewUserOAuthConnection {
            user_id: user.uuid,
            provider_id: provider.id,
            provider_user_id: provider_user_id.clone(),
            access_token_enc: Vec::new(),
            refresh_token_enc: None,
            expires_at: None,
        })
        .expect("test OAuth connection should insert");

    app_state
        .create_oauth_seed_wrap_for_user(
            &user,
            provider_name,
            &provider_user_id,
            user_seed_words.as_bytes(),
        )
        .expect("test OAuth seed wrap should insert");

    user
}

fn copy_attacker_password_verifier_to_victim(app_state: &AppState, attacker: &User, victim: &User) {
    let conn = &mut app_state
        .db
        .get_pool()
        .get()
        .expect("test database connection should be available");

    victim
        .update_password(conn, attacker.password_enc.clone())
        .expect("tampered victim password verifier should update");
}

fn copy_victim_password_verifier_to_attacker(app_state: &AppState, victim: &User, attacker: &User) {
    let conn = &mut app_state
        .db
        .get_pool()
        .get()
        .expect("test database connection should be available");

    attacker
        .update_password(conn, victim.password_enc.clone())
        .expect("tampered attacker password verifier should update");
}

fn remap_attacker_oauth_connection_to_victim(
    app_state: &AppState,
    attacker: &User,
    victim: &User,
    attacker_provider_subject: &str,
) {
    let conn = &mut app_state
        .db
        .get_pool()
        .get()
        .expect("test database connection should be available");

    let updated_rows = diesel::update(user_oauth_connections::table)
        .filter(user_oauth_connections::user_id.eq(attacker.uuid))
        .filter(user_oauth_connections::provider_user_id.eq(attacker_provider_subject))
        .set(user_oauth_connections::user_id.eq(victim.uuid))
        .execute(conn)
        .expect("tampered OAuth connection should update");

    assert_eq!(
        updated_rows, 1,
        "DB tamper precondition should move exactly one OAuth connection"
    );
}

fn insert_copied_attacker_reset_request_for_victim(
    app_state: &AppState,
    project_id: i32,
    attacker: &User,
    victim: &User,
    reset_code: &str,
    reset_secret: &str,
) {
    let attacker_reset_code_mac = password_reset_code_mac(
        &app_state.enclave_key,
        project_id,
        attacker.uuid,
        reset_code,
    )
    .expect("attacker reset-code MAC should compute");
    let copied_request = NewPasswordResetRequest::new(
        victim.uuid,
        generate_reset_hash(reset_secret.to_string()),
        attacker_reset_code_mac.to_vec(),
        24,
    );

    app_state
        .db
        .create_password_reset_request(copied_request)
        .expect("copied reset request row should insert");
}

fn insert_valid_reset_request_for_user(
    app_state: &AppState,
    project_id: i32,
    user: &User,
    reset_code: &str,
    reset_secret: &str,
) {
    let reset_code_mac =
        password_reset_code_mac(&app_state.enclave_key, project_id, user.uuid, reset_code)
            .expect("reset-code MAC should compute");
    let request = NewPasswordResetRequest::new(
        user.uuid,
        generate_reset_hash(reset_secret.to_string()),
        reset_code_mac.to_vec(),
        24,
    );

    app_state
        .db
        .create_password_reset_request(request)
        .expect("valid reset request row should insert");
}

fn active_password_reset_request_count(app_state: &AppState, user_id: Uuid) -> i64 {
    let conn = &mut app_state
        .db
        .get_pool()
        .get()
        .expect("test database connection should be available");

    password_reset_requests::table
        .filter(password_reset_requests::user_id.eq(user_id))
        .filter(password_reset_requests::is_reset.eq(false))
        .count()
        .get_result::<i64>(conn)
        .expect("active password reset request count should query")
}

fn tamper_password_wrap_lookup_hash(app_state: &AppState, user: &User, new_lookup_hash: Vec<u8>) {
    let conn = &mut app_state
        .db
        .get_pool()
        .get()
        .expect("test database connection should be available");

    let updated_rows = diesel::update(user_seed_wrappings::table)
        .filter(user_seed_wrappings::user_id.eq(user.uuid))
        .filter(user_seed_wrappings::credential_kind.eq(CredentialKind::Password.as_str()))
        .set(user_seed_wrappings::credential_lookup_hash.eq(new_lookup_hash))
        .execute(conn)
        .expect("tampered password wrap lookup hash should update");

    assert_eq!(
        updated_rows, 1,
        "DB tamper precondition should mutate exactly one password seed wrap"
    );
}

fn copy_victim_seed_wrap_ciphertext_to_attacker(
    app_state: &AppState,
    victim: &User,
    attacker: &User,
) {
    copy_victim_seed_wrap_ciphertext_to_attacker_for_kind(
        app_state,
        victim,
        attacker,
        CredentialKind::Password,
    );
}

fn copy_victim_seed_wrap_ciphertext_to_attacker_for_kind(
    app_state: &AppState,
    victim: &User,
    attacker: &User,
    credential_kind: CredentialKind,
) {
    let victim_wraps = app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(victim.uuid, credential_kind.as_str())
        .expect("victim seed wraps should load");
    assert_eq!(
        victim_wraps.len(),
        1,
        "tamper helper expects exactly one victim wrap for the credential kind"
    );
    let victim_wrap = victim_wraps.into_iter().next().unwrap();

    let attacker_wraps = app_state
        .db
        .get_user_seed_wrappings_for_user_and_kind(attacker.uuid, credential_kind.as_str())
        .expect("attacker seed wraps should load");
    assert_eq!(
        attacker_wraps.len(),
        1,
        "tamper helper expects exactly one attacker wrap for the credential kind"
    );
    let attacker_wrap = attacker_wraps.into_iter().next().unwrap();

    app_state
        .db
        .upsert_user_seed_wrapping(NewUserSeedWrapping::new(
            attacker.uuid,
            credential_kind.as_str(),
            attacker_wrap.credential_lookup_hash,
            attacker_wrap.wrapping_version,
            victim_wrap.seed_enc,
        ))
        .expect("tampered attacker seed wrap should update");
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_remote_enrollment_rejects_cross_account_row_swaps_and_replayed_windows() {
    use crate::models::schema::remote_enrollment_records as records;
    use crate::web::remote::{admit_inner, read_record, register_inner, types::*};
    use ed25519_dalek::{Signer, SigningKey};
    let state =
        build_local_test_app_state(std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").unwrap()).await;
    let project = first_active_project(&state);
    let alice = state
        .db
        .create_user(NewUser::new(None, None, project.id))
        .unwrap();
    let bob = state
        .db
        .create_user(NewUser::new(None, None, project.id))
        .unwrap();
    let a_key = SigningKey::from_bytes(&[8; 32]);
    let b_key = SigningKey::from_bytes(&[9; 32]);
    let init = |user: &User, key: &SigningKey, window| {
        let registration = RemoteRegistration {
            account: user.uuid,
            project: project.client_id,
            deployment: "local".into(),
            channel: "unpackaged".into(),
            endpoint: hex::encode(key.verifying_key().to_bytes()),
            name: "Synthetic computer".into(),
            addresses: RemoteAddresses::default(),
            accepting_connections: true,
            window,
        };
        let signature = hex::encode(key.sign(&registration.proof_message().unwrap()).to_bytes());
        RegisterRemoteDevice {
            registration,
            signature,
        }
    };
    let window = Uuid::new_v4();
    let first = register_inner(
        &state,
        &alice,
        init(
            &alice,
            &b_key,
            Some(RemoteWindowInit {
                id: window,
                remaining_seconds: 1,
            }),
        ),
    )
    .unwrap();
    let repeated = register_inner(
        &state,
        &alice,
        init(
            &alice,
            &b_key,
            Some(RemoteWindowInit {
                id: window,
                remaining_seconds: 300,
            }),
        ),
    )
    .unwrap();
    assert_eq!(
        first.window.as_ref().unwrap().expires_at,
        repeated.window.as_ref().unwrap().expires_at
    );
    // Expired plaintext cleanup hints must not revive an identical W.
    {
        let conn = &mut state.db.get_pool().get().unwrap();
        diesel::update(
            records::table
                .filter(records::user_id.eq(alice.uuid))
                .filter(records::kind.eq("window")),
        )
        .set(records::expires_at.eq(0_i64))
        .execute(conn)
        .unwrap();
    }
    let repeated = register_inner(
        &state,
        &alice,
        init(
            &alice,
            &b_key,
            Some(RemoteWindowInit {
                id: window,
                remaining_seconds: 300,
            }),
        ),
    )
    .unwrap();
    assert_eq!(
        first.window.as_ref().unwrap().expires_at,
        repeated.window.as_ref().unwrap().expires_at
    );
    let fresh = Uuid::new_v4();
    let b = register_inner(
        &state,
        &alice,
        init(
            &alice,
            &b_key,
            Some(RemoteWindowInit {
                id: fresh,
                remaining_seconds: 300,
            }),
        ),
    )
    .unwrap();
    let a = register_inner(&state, &alice, init(&alice, &a_key, None)).unwrap();
    let request = || RemoteAdmissionRequest {
        controller: a.endpoint.clone(),
        execution: b.endpoint.clone(),
        window: fresh,
    };
    assert_eq!(
        crate::web::remote::relay::registered_owner(&state, &a.endpoint).map(|(user, _)| user.uuid),
        Some(alice.uuid)
    );
    assert!(admit_inner(&state, &alice, request()).is_ok());
    assert!(admit_inner(&state, &bob, request()).is_err());
    let mut forged = init(&alice, &a_key, None);
    forged.registration.account = bob.uuid;
    assert!(register_inner(&state, &bob, forged).is_err());
    // The DB attacker copies a valid row AND rewrites its owner/project lookup
    // columns. Only authenticated Bob supplies the AAD identity on the read.
    let mut copied = state
        .db
        .get_remote_enrollment(alice.uuid, "device", &b.endpoint)
        .unwrap()
        .unwrap();
    copied.user_id = bob.uuid;
    copied.project_id = bob.project_id;
    state
        .db
        .put_remote_enrollment(copied, Utc::now().timestamp())
        .unwrap();
    assert!(read_record::<RemoteDevice>(&state, &bob, "device", &b.endpoint).is_err());
    // Same-owner, different device-key substitution also fails.
    let mut swapped = state
        .db
        .get_remote_enrollment(alice.uuid, "device", &b.endpoint)
        .unwrap()
        .unwrap();
    swapped.record_id = a.endpoint.clone();
    state
        .db
        .put_remote_enrollment(swapped, Utc::now().timestamp())
        .unwrap();
    assert!(read_record::<RemoteDevice>(&state, &alice, "device", &a.endpoint).is_err());
    assert!(crate::web::remote::relay::registered_owner(&state, &a.endpoint).is_none());
    // A valid admission ciphertext cannot become another account's permit.
    let admission_row = state
        .db
        .list_remote_enrollment(alice.uuid, "admission")
        .unwrap()
        .pop()
        .unwrap();
    let mut copied = admission_row.clone();
    copied.user_id = bob.uuid;
    state
        .db
        .put_remote_enrollment(copied, Utc::now().timestamp())
        .unwrap();
    assert!(
        read_record::<serde_json::Value>(&state, &bob, "admission", &admission_row.record_id)
            .is_err()
    );
}

#[tokio::test]
#[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
async fn db_remote_windows_reclaim_authenticated_expiry_without_deleting_newer_records() {
    use crate::models::remote_enrollment::Record;
    use crate::remote_enrollment::Binding;
    use crate::web::remote::{register_inner, types::*};
    use ed25519_dalek::{Signer, SigningKey};
    let state =
        build_local_test_app_state(std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").unwrap()).await;
    let project = first_active_project(&state);
    let user = state
        .db
        .create_user(NewUser::new(None, None, project.id))
        .unwrap();
    let now = Utc::now().timestamp();
    for number in 0..64 {
        let endpoint = hex::encode(
            SigningKey::from_bytes(&[number; 32])
                .verifying_key()
                .to_bytes(),
        );
        let window = RemoteWindow {
            id: Uuid::new_v4(),
            expires_at: now - 172800,
        };
        let ciphertext = Binding {
            account: user.uuid,
            project: project.id,
            deployment: "local",
            kind: "window",
            id: &endpoint,
        }
        .seal(&state.enclave_key, &window)
        .unwrap();
        state
            .db
            .put_remote_enrollment(
                Record {
                    user_id: user.uuid,
                    project_id: project.id,
                    kind: "window".into(),
                    record_id: endpoint,
                    nonce: window.id,
                    expires_at: i64::MAX,
                    ciphertext,
                },
                now,
            )
            .unwrap();
    }
    let old = state
        .db
        .list_remote_enrollment(user.uuid, "window")
        .unwrap()
        .pop()
        .unwrap();
    let newer = RemoteWindow {
        id: Uuid::new_v4(),
        expires_at: now + 300,
    };
    let mut replaced = old.clone();
    replaced.nonce = newer.id;
    replaced.ciphertext = Binding {
        account: user.uuid,
        project: project.id,
        deployment: "local",
        kind: "window",
        id: &old.record_id,
    }
    .seal(&state.enclave_key, &newer)
    .unwrap();
    state.db.put_remote_enrollment(replaced, now).unwrap();
    state.db.delete_remote_enrollment_unchanged(&old).unwrap();
    assert_eq!(
        state
            .db
            .get_remote_enrollment(user.uuid, "window", &old.record_id)
            .unwrap()
            .unwrap()
            .nonce,
        newer.id
    );
    let key = SigningKey::from_bytes(&[99; 32]);
    let registration = RemoteRegistration {
        account: user.uuid,
        project: project.client_id,
        deployment: "local".into(),
        channel: "unpackaged".into(),
        endpoint: hex::encode(key.verifying_key().to_bytes()),
        name: "New computer".into(),
        addresses: RemoteAddresses::default(),
        accepting_connections: true,
        window: Some(RemoteWindowInit {
            id: Uuid::new_v4(),
            remaining_seconds: 300,
        }),
    };
    let signature = hex::encode(key.sign(&registration.proof_message().unwrap()).to_bytes());
    register_inner(
        &state,
        &user,
        RegisterRemoteDevice {
            registration,
            signature,
        },
    )
    .unwrap();
    let remaining = state
        .db
        .list_remote_enrollment(user.uuid, "window")
        .unwrap();
    assert_eq!(
        remaining.len(),
        2,
        "the live replacement and new window must survive"
    );
    assert!(remaining.iter().any(|r| r.nonce == newer.id));
}

/// The password-reset limits from `web::rate_limit`, for user and platform
/// accounts, exercised through the inner routers the Transport V2 gateway
/// dispatches to.
mod password_reset_limits {
    use super::{
        build_local_test_app_state, create_password_wrapped_user, first_active_project,
        test_credential,
    };
    use crate::{
        encrypt::encrypt_with_key,
        generate_reset_hash,
        models::{
            org_projects::OrgProject,
            platform_users::{NewPlatformUser, PlatformUser},
            schema::{password_reset_requests, platform_password_reset_requests, platform_users},
            users::User,
        },
        transport_v2::crypto::SessionId,
        web::{
            encryption_middleware::TransportSession, login_routes::router as login_routes,
            platform_login_routes,
        },
        ApiError, AppState, Error,
    };
    use axum::{
        body::Body,
        http::{header, Request, Response, StatusCode},
        Router,
    };
    use diesel::{ExpressionMethods, QueryDsl, RunQueryDsl};
    use password_auth::generate_hash;
    use secp256k1::SecretKey;
    use serde_json::{json, Value};
    use std::sync::Arc;
    use tower::ServiceExt;
    use uuid::Uuid;

    const GENERIC_REQUEST_MESSAGE: &str =
        "If an account with that email exists, we have sent a password reset link.";

    async fn test_app_state() -> Arc<AppState> {
        let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
            .expect("this test requires disposable migrated Postgres");
        Arc::new(build_local_test_app_state(database_url).await)
    }

    /// Short enough for the 64-character local part the routes validate.
    fn test_email(label: &str) -> String {
        format!("reset-{label}-{}@example.com", Uuid::new_v4().simple())
    }

    async fn create_user(app_state: &AppState, project: &OrgProject, label: &str) -> User {
        create_password_wrapped_user(
            app_state,
            project.id,
            test_email(label),
            test_credential(label),
        )
        .await
    }

    async fn create_platform_user(app_state: &AppState, label: &str) -> PlatformUser {
        let secret_key = SecretKey::from_slice(&app_state.enclave_key).unwrap();
        let password_enc = encrypt_with_key(
            &secret_key,
            generate_hash(test_credential(label)).as_bytes(),
        )
        .await;
        app_state
            .db
            .create_platform_user(NewPlatformUser::new(test_email(label), Some(password_enc)))
            .expect("test platform user should be created")
    }

    fn delete_platform_user(app_state: &AppState, user: &PlatformUser) {
        let conn = &mut app_state
            .db
            .get_pool()
            .get()
            .expect("test database connection should be available");
        diesel::delete(platform_users::table.filter(platform_users::uuid.eq(user.uuid)))
            .execute(conn)
            .expect("test platform user should be removed");
    }

    fn unconsumed_reset_requests(app_state: &AppState, user: &User) -> i64 {
        let conn = &mut app_state
            .db
            .get_pool()
            .get()
            .expect("test database connection should be available");
        password_reset_requests::table
            .filter(password_reset_requests::user_id.eq(user.uuid))
            .filter(password_reset_requests::is_reset.eq(false))
            .count()
            .get_result(conn)
            .expect("reset requests should be countable")
    }

    fn unconsumed_platform_reset_requests(app_state: &AppState, user: &PlatformUser) -> i64 {
        let conn = &mut app_state
            .db
            .get_pool()
            .get()
            .expect("test database connection should be available");
        platform_password_reset_requests::table
            .filter(platform_password_reset_requests::platform_user_id.eq(user.uuid))
            .filter(platform_password_reset_requests::is_reset.eq(false))
            .count()
            .get_result(conn)
            .expect("reset requests should be countable")
    }

    fn stored_platform_password(app_state: &AppState, user: &PlatformUser) -> Option<Vec<u8>> {
        app_state
            .db
            .get_platform_user_by_uuid(user.uuid)
            .expect("test platform user should still exist")
            .password_enc
    }

    async fn password_opens_account(
        app_state: &AppState,
        project: &OrgProject,
        user: &User,
        password: &str,
    ) -> bool {
        app_state
            .authenticate_user(user.email.clone(), None, password.to_string(), project.id)
            .await
            .is_ok_and(|authenticated| authenticated.is_some())
    }

    /// A code of the right shape that is certainly not `code`.
    fn wrong_code(code: &str) -> String {
        let replacement = if code.starts_with('A') { "B" } else { "A" };
        format!("{replacement}{}", &code[1..])
    }

    /// The inner request the gateway builds for an unauthenticated route: a
    /// live session and the decrypted JSON body, with no credential.
    fn v2_post(uri: &str, body: Value) -> Request<Body> {
        let (mut parts, body) = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .expect("request should build")
            .into_parts();
        parts
            .extensions
            .insert(TransportSession::new(SessionId::from_bytes([0xAB; 16])));
        Request::from_parts(parts, body)
    }

    async fn post(app: &Router, uri: &str, body: Value) -> Response<Body> {
        app.clone()
            .oneshot(v2_post(uri, body))
            .await
            .expect("router should respond")
    }

    async fn body_json(response: Response<Body>) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).expect("the inner router answers V2 requests in plain JSON")
    }

    async fn assert_generic_request_answer(response: Response<Body>) {
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get(header::RETRY_AFTER).is_none());
        assert_eq!(
            body_json(response).await,
            json!({ "message": GENERIC_REQUEST_MESSAGE })
        );
    }

    async fn assert_rate_limited(response: Response<Body>) {
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(response.headers().get(header::RETRY_AFTER).is_some());
        assert_eq!(
            response.headers().get(crate::ERROR_CODE_HEADER).unwrap(),
            "rate_limit_exceeded"
        );
        assert_eq!(
            body_json(response).await,
            json!({ "status": 429, "message": "Too many requests. Try again later." })
        );
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_reset_requests_are_capped_per_account_with_an_unchanged_response() {
        let app_state = test_app_state().await;
        let project = first_active_project(&app_state);
        let app = login_routes(app_state.clone());
        let user = create_user(&app_state, &project, "cap").await;
        let bystander = create_user(&app_state, &project, "bystander").await;

        // Two more requests than the budget: every answer is the same, but
        // only the budgeted ones create a request (and so a live code).
        for attempt in 0..7 {
            let response = post(
                &app,
                "/password-reset/request",
                json!({
                    "email": user.email,
                    "hashed_secret": generate_reset_hash(format!("cap-{attempt}")),
                    "client_id": project.client_id,
                }),
            )
            .await;
            assert_generic_request_answer(response).await;
        }
        assert_eq!(unconsumed_reset_requests(&app_state, &user), 5);

        // The budget belongs to the targeted account, not to the caller.
        let response = post(
            &app,
            "/password-reset/request",
            json!({
                "email": bystander.email,
                "hashed_secret": generate_reset_hash("bystander".to_string()),
                "client_id": project.client_id,
            }),
        )
        .await;
        assert_generic_request_answer(response).await;
        assert_eq!(unconsumed_reset_requests(&app_state, &bystander), 1);

        app_state.db.delete_user(&user).unwrap();
        app_state.db.delete_user(&bystander).unwrap();
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_reset_attempts_are_charged_to_the_request_their_secret_belongs_to() {
        let app_state = test_app_state().await;
        let project = first_active_project(&app_state);
        let app = login_routes(app_state.clone());
        let user = create_user(&app_state, &project, "guess").await;
        let email = user.email.clone().expect("test user has an email");
        let original_password = test_credential("guess");
        let new_password = test_credential("guess-new");

        let secret = "guess-owner-secret".to_string();
        let code = app_state
            .create_password_reset_request(
                email.clone(),
                generate_reset_hash(secret.clone()),
                project.id,
            )
            .await
            .unwrap();

        // Submissions with a secret no request was created with cannot
        // complete anything, so they are refused without being counted, even
        // when they carry the right code.
        for attempt in 0..10 {
            let result = app_state
                .confirm_password_reset(
                    email.clone(),
                    if attempt == 0 {
                        code.clone()
                    } else {
                        wrong_code(&code)
                    },
                    format!("guess-unrelated-secret-{attempt}"),
                    new_password.to_string(),
                    project.id,
                )
                .await;
            assert!(matches!(result, Err(Error::InvalidPasswordResetRequest)));
        }

        // The owner may still miss four times and succeed on the fifth.
        for _ in 0..4 {
            let result = app_state
                .confirm_password_reset(
                    email.clone(),
                    wrong_code(&code),
                    secret.clone(),
                    new_password.to_string(),
                    project.id,
                )
                .await;
            assert!(matches!(result, Err(Error::InvalidPasswordResetRequest)));
        }
        assert!(password_opens_account(&app_state, &project, &user, original_password).await);
        app_state
            .confirm_password_reset(
                email.clone(),
                code,
                secret,
                new_password.to_string(),
                project.id,
            )
            .await
            .expect("the fifth attempt with the right code completes the reset");
        assert!(password_opens_account(&app_state, &project, &user, new_password).await);

        // A request that has used its five attempts is closed, even to the
        // right code, and says so through the route.
        let exhausted_secret = "guess-exhausted-secret".to_string();
        let exhausted_code = app_state
            .create_password_reset_request(
                email.clone(),
                generate_reset_hash(exhausted_secret.clone()),
                project.id,
            )
            .await
            .unwrap();
        let attacker_password = test_credential("guess-attacker");
        for _ in 0..5 {
            let result = app_state
                .confirm_password_reset(
                    email.clone(),
                    wrong_code(&exhausted_code),
                    exhausted_secret.clone(),
                    attacker_password.to_string(),
                    project.id,
                )
                .await;
            assert!(matches!(result, Err(Error::InvalidPasswordResetRequest)));
        }
        let result = app_state
            .confirm_password_reset(
                email.clone(),
                exhausted_code.clone(),
                exhausted_secret.clone(),
                attacker_password.to_string(),
                project.id,
            )
            .await;
        assert!(matches!(
            result,
            Err(Error::RateLimited(ApiError::RateLimited { .. }))
        ));
        let response = post(
            &app,
            "/password-reset/confirm",
            json!({
                "email": email,
                "alphanumeric_code": exhausted_code,
                "plaintext_secret": exhausted_secret,
                "new_password": attacker_password,
                "client_id": project.client_id,
            }),
        )
        .await;
        assert_rate_limited(response).await;
        assert!(password_opens_account(&app_state, &project, &user, new_password).await);
        assert!(!password_opens_account(&app_state, &project, &user, attacker_password).await);

        // Each request has its own budget: a fresh one still works.
        let fresh_secret = "guess-fresh-secret".to_string();
        let fresh_code = app_state
            .create_password_reset_request(
                email.clone(),
                generate_reset_hash(fresh_secret.clone()),
                project.id,
            )
            .await
            .unwrap();
        let final_password = test_credential("guess-final");
        let response = post(
            &app,
            "/password-reset/confirm",
            json!({
                "email": email,
                "alphanumeric_code": fresh_code,
                "plaintext_secret": fresh_secret,
                "new_password": final_password,
                "client_id": project.client_id,
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(password_opens_account(&app_state, &project, &user, final_password).await);

        app_state.db.delete_user(&user).unwrap();
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_platform_reset_requests_are_capped_per_account_with_an_unchanged_response() {
        let app_state = test_app_state().await;
        let app = platform_login_routes(app_state.clone());
        let user = create_platform_user(&app_state, "cap").await;
        let bystander = create_platform_user(&app_state, "bystander").await;

        for attempt in 0..7 {
            let response = post(
                &app,
                "/platform/password-reset/request",
                json!({
                    "email": user.email,
                    "hashed_secret": generate_reset_hash(format!("cap-{attempt}")),
                }),
            )
            .await;
            assert_generic_request_answer(response).await;
        }
        assert_eq!(unconsumed_platform_reset_requests(&app_state, &user), 5);

        let response = post(
            &app,
            "/platform/password-reset/request",
            json!({
                "email": bystander.email,
                "hashed_secret": generate_reset_hash("bystander".to_string()),
            }),
        )
        .await;
        assert_generic_request_answer(response).await;
        assert_eq!(
            unconsumed_platform_reset_requests(&app_state, &bystander),
            1
        );

        delete_platform_user(&app_state, &user);
        delete_platform_user(&app_state, &bystander);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_platform_reset_attempts_are_charged_to_the_request_their_secret_belongs_to() {
        let app_state = test_app_state().await;
        let app = platform_login_routes(app_state.clone());
        let user = create_platform_user(&app_state, "guess").await;
        let original_password = stored_platform_password(&app_state, &user);
        let new_password = test_credential("guess-new");

        let secret = "guess-owner-secret".to_string();
        let code = app_state
            .create_platform_password_reset_request(
                user.email.clone(),
                generate_reset_hash(secret.clone()),
            )
            .await
            .unwrap();

        for attempt in 0..10 {
            let result = app_state
                .confirm_platform_password_reset(
                    user.email.clone(),
                    if attempt == 0 {
                        code.clone()
                    } else {
                        wrong_code(&code)
                    },
                    format!("guess-unrelated-secret-{attempt}"),
                    new_password.to_string(),
                )
                .await;
            assert!(matches!(result, Err(Error::InvalidPasswordResetRequest)));
        }

        for _ in 0..4 {
            let result = app_state
                .confirm_platform_password_reset(
                    user.email.clone(),
                    wrong_code(&code),
                    secret.clone(),
                    new_password.to_string(),
                )
                .await;
            assert!(matches!(result, Err(Error::InvalidPasswordResetRequest)));
        }
        assert_eq!(
            stored_platform_password(&app_state, &user),
            original_password
        );
        app_state
            .confirm_platform_password_reset(
                user.email.clone(),
                code,
                secret,
                new_password.to_string(),
            )
            .await
            .expect("the fifth attempt with the right code completes the reset");
        let reset_password = stored_platform_password(&app_state, &user);
        assert_ne!(reset_password, original_password);

        let exhausted_secret = "guess-exhausted-secret".to_string();
        let exhausted_code = app_state
            .create_platform_password_reset_request(
                user.email.clone(),
                generate_reset_hash(exhausted_secret.clone()),
            )
            .await
            .unwrap();
        let attacker_password = test_credential("guess-attacker");
        for _ in 0..5 {
            let result = app_state
                .confirm_platform_password_reset(
                    user.email.clone(),
                    wrong_code(&exhausted_code),
                    exhausted_secret.clone(),
                    attacker_password.to_string(),
                )
                .await;
            assert!(matches!(result, Err(Error::InvalidPasswordResetRequest)));
        }
        let result = app_state
            .confirm_platform_password_reset(
                user.email.clone(),
                exhausted_code.clone(),
                exhausted_secret.clone(),
                attacker_password.to_string(),
            )
            .await;
        assert!(matches!(
            result,
            Err(Error::RateLimited(ApiError::RateLimited { .. }))
        ));
        let response = post(
            &app,
            "/platform/password-reset/confirm",
            json!({
                "email": user.email,
                "alphanumeric_code": exhausted_code,
                "plaintext_secret": exhausted_secret,
                "new_password": attacker_password,
            }),
        )
        .await;
        assert_rate_limited(response).await;
        assert_eq!(stored_platform_password(&app_state, &user), reset_password);

        let fresh_secret = "guess-fresh-secret".to_string();
        let fresh_code = app_state
            .create_platform_password_reset_request(
                user.email.clone(),
                generate_reset_hash(fresh_secret.clone()),
            )
            .await
            .unwrap();
        let response = post(
            &app,
            "/platform/password-reset/confirm",
            json!({
                "email": user.email,
                "alphanumeric_code": fresh_code,
                "plaintext_secret": fresh_secret,
                "new_password": test_credential("guess-final"),
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_ne!(stored_platform_password(&app_state, &user), reset_password);

        delete_platform_user(&app_state, &user);
    }
}

mod account_deletion_cascade_tests {
    use super::*;
    use crate::models::schema::{
        account_deletion_requests, agent_schedule_runs, agent_schedules, agents, memory_blocks,
        notification_deliveries, notification_events, push_devices, remote_enrollment_records,
        user_api_keys, user_embeddings, user_preferences, users,
    };
    use diesel::{
        sql_query,
        sql_types::{BigInt, Integer, Text, Uuid as SqlUuid},
        Connection, QueryableByName,
    };

    #[derive(Debug, QueryableByName)]
    struct MissingCascadeIndexRow {
        #[diesel(sql_type = Text)]
        parent_table: String,
        #[diesel(sql_type = Text)]
        child_table: String,
        #[diesel(sql_type = Text)]
        fk_cols: String,
        #[diesel(sql_type = Text)]
        conname: String,
    }

    #[derive(Debug, QueryableByName)]
    struct InvalidIndexRow {
        #[diesel(sql_type = Text)]
        index_name: String,
        #[diesel(sql_type = Text)]
        table_name: String,
    }

    #[derive(Debug, QueryableByName)]
    struct PlanLineRow {
        #[diesel(sql_type = Text)]
        #[diesel(column_name = "QUERY PLAN")]
        query_plan: String,
    }

    #[derive(Debug, QueryableByName)]
    struct CountRow {
        #[diesel(sql_type = BigInt)]
        count: i64,
    }

    struct ExtendedCascadeIds {
        push_device_id: i64,
        notification_event_id: i64,
    }

    fn insert_extended_cascade_data_for_user(
        app_state: &AppState,
        project_id: i32,
        user_id: Uuid,
    ) -> ExtendedCascadeIds {
        insert_response_storage_stack_for_user(app_state, user_id);

        let conn = &mut app_state
            .db
            .get_pool()
            .get()
            .expect("test database connection should be available");

        let conversation_id: i64 = conversations::table
            .filter(conversations::user_id.eq(user_id))
            .select(conversations::id)
            .first(conn)
            .expect("inserted conversation should exist");

        let user_message_id: i64 = user_messages::table
            .filter(user_messages::user_id.eq(user_id))
            .select(user_messages::id)
            .first(conn)
            .expect("inserted user message should exist");

        // Second conversation for a subagent to exercise self-referential agents FK too.
        let sub_conversation = NewConversation {
            uuid: Uuid::new_v4(),
            user_id,
            project_id: None,
            is_pinned: false,
            metadata_enc: Some(vec![31, 32]),
        }
        .insert(conn)
        .expect("subagent conversation should insert");

        // Message-linked and archival embeddings
        diesel::insert_into(user_embeddings::table)
            .values((
                user_embeddings::uuid.eq(Uuid::new_v4()),
                user_embeddings::user_id.eq(user_id),
                user_embeddings::source_type.eq("message"),
                user_embeddings::user_message_id.eq(Some(user_message_id)),
                user_embeddings::conversation_id.eq(Some(conversation_id)),
                user_embeddings::vector_enc.eq(vec![1, 2, 3]),
                user_embeddings::embedding_model.eq("nomic-embed-text"),
                user_embeddings::content_enc.eq(vec![4, 5, 6]),
                user_embeddings::token_count.eq(4),
            ))
            .execute(conn)
            .expect("message embedding should insert");

        diesel::insert_into(user_embeddings::table)
            .values((
                user_embeddings::uuid.eq(Uuid::new_v4()),
                user_embeddings::user_id.eq(user_id),
                user_embeddings::source_type.eq("archival"),
                user_embeddings::vector_enc.eq(vec![7, 8, 9]),
                user_embeddings::embedding_model.eq("nomic-embed-text"),
                user_embeddings::content_enc.eq(vec![10, 11, 12]),
                user_embeddings::token_count.eq(5),
            ))
            .execute(conn)
            .expect("archival embedding should insert");

        // Agents (main + subagent), schedule, and schedule run
        let main_agent_id: i64 = diesel::insert_into(agents::table)
            .values((
                agents::user_id.eq(user_id),
                agents::conversation_id.eq(conversation_id),
                agents::kind.eq("main"),
            ))
            .returning(agents::id)
            .get_result(conn)
            .expect("main agent should insert");

        diesel::insert_into(agents::table)
            .values((
                agents::user_id.eq(user_id),
                agents::conversation_id.eq(sub_conversation.id),
                agents::kind.eq("subagent"),
                agents::parent_agent_id.eq(Some(main_agent_id)),
            ))
            .execute(conn)
            .expect("subagent should insert");

        let schedule_id: i64 = diesel::insert_into(agent_schedules::table)
            .values((
                agent_schedules::user_id.eq(user_id),
                agent_schedules::agent_id.eq(main_agent_id),
                agent_schedules::description.eq("synthetic schedule"),
                agent_schedules::instruction_enc.eq(vec![1, 2]),
                agent_schedules::schedule_kind.eq("one_off"),
                agent_schedules::schedule_spec.eq(serde_json::json!({})),
                agent_schedules::timezone_mode.eq("follow_user"),
                agent_schedules::resolved_timezone.eq("UTC"),
            ))
            .returning(agent_schedules::id)
            .get_result(conn)
            .expect("agent schedule should insert");

        let now = Utc::now();
        diesel::insert_into(agent_schedule_runs::table)
            .values((
                agent_schedule_runs::schedule_id.eq(schedule_id),
                agent_schedule_runs::user_id.eq(user_id),
                agent_schedule_runs::agent_id.eq(main_agent_id),
                agent_schedule_runs::scheduled_for.eq(now),
                agent_schedule_runs::stale_after_at.eq(now + chrono::Duration::minutes(15)),
            ))
            .execute(conn)
            .expect("agent schedule run should insert");

        // Push devices, notification events, and deliveries
        let push_device_id: i64 = diesel::insert_into(push_devices::table)
            .values((
                push_devices::user_id.eq(user_id),
                push_devices::installation_id.eq(Uuid::new_v4()),
                push_devices::platform.eq("ios"),
                push_devices::provider.eq("apns"),
                push_devices::environment.eq("dev"),
                push_devices::app_id.eq("ai.trymaple.test"),
                push_devices::push_token_enc.eq(vec![1, 2, 3]),
                push_devices::push_token_hash.eq(user_id.as_bytes().to_vec()),
                push_devices::notification_public_key.eq(vec![4, 5, 6]),
                push_devices::key_algorithm.eq("p256_ecdh_v1"),
            ))
            .returning(push_devices::id)
            .get_result(conn)
            .expect("push device should insert");

        let notification_event_id: i64 = diesel::insert_into(notification_events::table)
            .values((
                notification_events::project_id.eq(project_id),
                notification_events::user_id.eq(user_id),
                notification_events::kind.eq("synthetic"),
                notification_events::delivery_mode.eq("generic"),
                notification_events::fallback_title.eq("Title"),
                notification_events::fallback_body.eq("Body"),
            ))
            .returning(notification_events::id)
            .get_result(conn)
            .expect("notification event should insert");

        diesel::insert_into(notification_deliveries::table)
            .values((
                notification_deliveries::event_id.eq(notification_event_id),
                notification_deliveries::push_device_id.eq(push_device_id),
            ))
            .execute(conn)
            .expect("notification delivery should insert");

        // Additional user-scoped tables
        diesel::insert_into(user_preferences::table)
            .values((
                user_preferences::user_id.eq(user_id),
                user_preferences::key.eq("theme"),
                user_preferences::value_enc.eq(vec![5, 6]),
            ))
            .execute(conn)
            .expect("user_preferences should insert");

        diesel::insert_into(memory_blocks::table)
            .values((
                memory_blocks::user_id.eq(user_id),
                memory_blocks::label.eq("persona"),
                memory_blocks::value_enc.eq(vec![7, 8]),
            ))
            .execute(conn)
            .expect("memory_blocks should insert");

        NewUserApiKey::new(
            user_id,
            format!("{:064x}", user_id.as_u128()),
            "cascade-test-key".to_string(),
        )
        .insert(conn)
        .expect("user_api_keys should insert");

        NewUserSeedWrapping {
            user_id,
            credential_kind: CredentialKind::Password.as_str().to_string(),
            credential_lookup_hash: user_id.as_bytes().to_vec(),
            wrapping_version: 1,
            seed_enc: vec![9, 10, 11],
        }
        .insert(conn)
        .expect("user_seed_wrappings should insert");

        diesel::insert_into(remote_enrollment_records::table)
            .values((
                remote_enrollment_records::user_id.eq(user_id),
                remote_enrollment_records::project_id.eq(project_id),
                remote_enrollment_records::kind.eq("device"),
                remote_enrollment_records::record_id.eq(format!("dev-{user_id}")),
                remote_enrollment_records::nonce.eq(Uuid::new_v4()),
                remote_enrollment_records::expires_at.eq(now.timestamp() + 3600),
                remote_enrollment_records::ciphertext.eq(vec![12, 13]),
            ))
            .execute(conn)
            .expect("remote_enrollment_records should insert");

        ExtendedCascadeIds {
            push_device_id,
            notification_event_id,
        }
    }

    fn assert_all_cascade_rows_present_or_absent(
        app_state: &AppState,
        user_id: Uuid,
        ids: &ExtendedCascadeIds,
        expect_present: bool,
    ) {
        let conn = &mut app_state
            .db
            .get_pool()
            .get()
            .expect("test database connection should be available");

        let expected = i64::from(expect_present);
        let expected_two = if expect_present { 2 } else { 0 };

        assert_eq!(
            conversations::table
                .filter(conversations::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected_two,
            "conversations count for {user_id}"
        );
        assert_eq!(
            conversation_projects::table
                .filter(conversation_projects::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "conversation_projects count for {user_id}"
        );
        assert_eq!(
            conversation_summaries::table
                .filter(conversation_summaries::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "conversation_summaries count for {user_id}"
        );
        assert_eq!(
            responses::table
                .filter(responses::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "responses count for {user_id}"
        );
        assert_eq!(
            user_messages::table
                .filter(user_messages::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "user_messages count for {user_id}"
        );
        assert_eq!(
            assistant_messages::table
                .filter(assistant_messages::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "assistant_messages count for {user_id}"
        );
        assert_eq!(
            tool_calls::table
                .filter(tool_calls::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "tool_calls count for {user_id}"
        );
        assert_eq!(
            tool_outputs::table
                .filter(tool_outputs::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "tool_outputs count for {user_id}"
        );
        assert_eq!(
            reasoning_items::table
                .filter(reasoning_items::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "reasoning_items count for {user_id}"
        );
        assert_eq!(
            user_embeddings::table
                .filter(user_embeddings::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected_two,
            "user_embeddings count for {user_id}"
        );
        assert_eq!(
            agents::table
                .filter(agents::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected_two,
            "agents count for {user_id}"
        );
        assert_eq!(
            agent_schedules::table
                .filter(agent_schedules::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "agent_schedules count for {user_id}"
        );
        assert_eq!(
            agent_schedule_runs::table
                .filter(agent_schedule_runs::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "agent_schedule_runs count for {user_id}"
        );
        assert_eq!(
            push_devices::table
                .filter(push_devices::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "push_devices count for {user_id}"
        );
        assert_eq!(
            notification_events::table
                .filter(notification_events::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "notification_events count for {user_id}"
        );
        assert_eq!(
            notification_deliveries::table
                .filter(notification_deliveries::push_device_id.eq(ids.push_device_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "notification_deliveries by push_device_id for {user_id}"
        );
        assert_eq!(
            notification_deliveries::table
                .filter(notification_deliveries::event_id.eq(ids.notification_event_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "notification_deliveries by event_id for {user_id}"
        );
        assert_eq!(
            user_preferences::table
                .filter(user_preferences::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "user_preferences count for {user_id}"
        );
        assert_eq!(
            memory_blocks::table
                .filter(memory_blocks::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "memory_blocks count for {user_id}"
        );
        assert_eq!(
            user_api_keys::table
                .filter(user_api_keys::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "user_api_keys count for {user_id}"
        );
        assert_eq!(
            user_seed_wrappings::table
                .filter(user_seed_wrappings::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "user_seed_wrappings count for {user_id}"
        );
        assert_eq!(
            remote_enrollment_records::table
                .filter(remote_enrollment_records::user_id.eq(user_id))
                .count()
                .get_result::<i64>(conn)
                .unwrap(),
            expected,
            "remote_enrollment_records count for {user_id}"
        );
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_users_cascade_foreign_keys_have_valid_leading_indexes() {
        let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
            .expect("this test requires disposable migrated Postgres");
        let app_state = build_local_test_app_state(database_url).await;
        let conn = &mut app_state
            .db
            .get_pool()
            .get()
            .expect("test database connection should be available");

        let invalid_indexes: Vec<InvalidIndexRow> = sql_query(
            r#"
            SELECT c.relname AS index_name, t.relname AS table_name
            FROM pg_index i
            JOIN pg_class c ON c.oid = i.indexrelid
            JOIN pg_class t ON t.oid = i.indrelid
            JOIN pg_namespace n ON n.oid = t.relnamespace
            WHERE n.nspname = 'public'
              AND (NOT i.indisvalid OR NOT i.indisready)
            "#,
        )
        .load(conn)
        .expect("pg_index query should succeed");
        assert!(
            invalid_indexes.is_empty(),
            "expected no invalid/unready indexes, found: {:?}",
            invalid_indexes
                .iter()
                .map(|r| format!("{}.{}", r.table_name, r.index_name))
                .collect::<Vec<_>>()
        );

        // Every FK reachable from DELETE FROM users (direct or transitive) must have a
        // valid, ready index whose leading columns match conkey and whose partial
        // predicate (if any) only excludes NULL on a single-column FK.
        let missing: Vec<MissingCascadeIndexRow> = sql_query(
            r#"
            WITH RECURSIVE cascade_tree AS (
                SELECT
                    0 AS depth,
                    c.conname,
                    c.conrelid,
                    c.confrelid,
                    c.conkey,
                    ARRAY[c.confrelid, c.conrelid] AS path
                FROM pg_constraint c
                WHERE c.contype = 'f'
                  AND c.confrelid = 'users'::regclass

                UNION ALL

                SELECT
                    ct.depth + 1,
                    c.conname,
                    c.conrelid,
                    c.confrelid,
                    c.conkey,
                    ct.path || c.conrelid
                FROM pg_constraint c
                JOIN cascade_tree ct ON c.confrelid = ct.conrelid
                WHERE c.contype = 'f'
                  AND c.confdeltype IN ('c', 'n', 'd')
                  AND ct.depth < 6
                  AND NOT (c.conrelid = ANY(ct.path) AND c.conrelid <> c.confrelid)
            ),
            distinct_fks AS (
                SELECT DISTINCT ON (conname)
                    conname,
                    conrelid,
                    confrelid,
                    conkey
                FROM cascade_tree
                ORDER BY conname, depth
            )
            SELECT
                f.confrelid::regclass::text AS parent_table,
                f.conrelid::regclass::text AS child_table,
                (
                    SELECT string_agg(a.attname, ', ' ORDER BY u.ord)
                    FROM unnest(f.conkey) WITH ORDINALITY AS u(attnum, ord)
                    JOIN pg_attribute a ON a.attrelid = f.conrelid AND a.attnum = u.attnum
                ) AS fk_cols,
                f.conname::text AS conname
            FROM distinct_fks f
            WHERE NOT EXISTS (
                SELECT 1
                FROM pg_index i
                WHERE i.indrelid = f.conrelid
                  AND i.indisvalid
                  AND i.indisready
                  AND (i.indkey::int2[])[0:array_length(f.conkey, 1) - 1] = f.conkey
                  AND (
                      i.indpred IS NULL
                      OR (
                          array_length(f.conkey, 1) = 1
                          AND pg_get_expr(i.indpred, i.indrelid) = (
                              SELECT '(' || quote_ident(a.attname) || ' IS NOT NULL)'
                              FROM pg_attribute a
                              WHERE a.attrelid = f.conrelid AND a.attnum = f.conkey[1]
                          )
                      )
                  )
            )
            ORDER BY 1, 2, 4
            "#,
        )
        .load(conn)
        .expect("cascade FK index audit query should succeed");
        assert!(
            missing.is_empty(),
            "every FK in the users cascade tree must have a supporting leading index; missing: {:?}",
            missing
                .iter()
                .map(|r| format!(
                    "{}.{} ({}) -> {}",
                    r.child_table, r.fk_cols, r.conname, r.parent_table
                ))
                .collect::<Vec<_>>()
        );

        // Verify PostgreSQL can actually plan index lookups for each newly indexed FK
        // (including the partial index on user_embeddings.conversation_id).
        let plan_checks: &[(&str, &str)] = &[
            (
                "EXPLAIN SELECT 1 FROM ONLY responses WHERE user_id = '00000000-0000-0000-0000-000000000000'::uuid",
                "idx_responses_user_id",
            ),
            (
                "EXPLAIN SELECT 1 FROM ONLY user_messages WHERE user_id = '00000000-0000-0000-0000-000000000000'::uuid",
                "idx_user_messages_user_id",
            ),
            (
                "EXPLAIN SELECT 1 FROM ONLY assistant_messages WHERE user_id = '00000000-0000-0000-0000-000000000000'::uuid",
                "idx_assistant_messages_user_id",
            ),
            (
                "EXPLAIN SELECT 1 FROM ONLY tool_calls WHERE user_id = '00000000-0000-0000-0000-000000000000'::uuid",
                "idx_tool_calls_user_id",
            ),
            (
                "EXPLAIN SELECT 1 FROM ONLY tool_outputs WHERE user_id = '00000000-0000-0000-0000-000000000000'::uuid",
                "idx_tool_outputs_user_id",
            ),
            (
                "EXPLAIN SELECT 1 FROM ONLY reasoning_items WHERE user_id = '00000000-0000-0000-0000-000000000000'::uuid",
                "idx_reasoning_items_user_id",
            ),
            (
                "EXPLAIN SELECT 1 FROM ONLY agent_schedule_runs WHERE user_id = '00000000-0000-0000-0000-000000000000'::uuid",
                "idx_agent_schedule_runs_user_id",
            ),
            (
                "EXPLAIN SELECT 1 FROM ONLY conversation_summaries WHERE conversation_id = -1",
                "idx_conversation_summaries_conversation_id",
            ),
            (
                "EXPLAIN SELECT 1 FROM ONLY user_embeddings WHERE conversation_id = -1",
                "idx_user_embeddings_conversation_id",
            ),
            (
                "EXPLAIN SELECT 1 FROM ONLY notification_deliveries WHERE push_device_id = -1",
                "idx_notification_deliveries_push_device_id",
            ),
            (
                "EXPLAIN SELECT 1 FROM ONLY user_passkeys WHERE user_id = '00000000-0000-0000-0000-000000000000'::uuid",
                "idx_user_passkeys_user_id",
            ),
        ];

        conn.transaction::<_, diesel::result::Error, _>(|tx| {
            sql_query("SET LOCAL enable_seqscan = off").execute(tx)?;
            for (explain_sql, expected_index) in plan_checks {
                let plan_lines: Vec<PlanLineRow> = sql_query(*explain_sql).load(tx)?;
                let rendered = plan_lines
                    .iter()
                    .map(|line| line.query_plan.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(
                    rendered.contains(expected_index),
                    "expected query plan for `{explain_sql}` to use `{expected_index}`, got:\n{rendered}"
                );
            }
            Ok(())
        })
        .expect("planner check transaction should succeed");
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_single_account_deletion_cascades_all_child_tables_and_preserves_other_users() {
        let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
            .expect("this test requires disposable migrated Postgres");
        let app_state = build_local_test_app_state(database_url).await;
        let project = first_active_project(&app_state);
        let marker = Uuid::new_v4();

        let target_user = app_state
            .db
            .create_user(NewUser::new(
                Some(format!("cascade-single-target-{marker}@example.com")),
                None,
                project.id,
            ))
            .expect("target user should insert");
        let bystander_user = app_state
            .db
            .create_user(NewUser::new(
                Some(format!("cascade-single-bystander-{marker}@example.com")),
                None,
                project.id,
            ))
            .expect("bystander user should insert");

        let target_ids =
            insert_extended_cascade_data_for_user(&app_state, project.id, target_user.uuid);
        let bystander_ids =
            insert_extended_cascade_data_for_user(&app_state, project.id, bystander_user.uuid);

        let code = Uuid::new_v4();
        let encrypted_code = crate::encrypt::encrypt_key_deterministic(
            &SecretKey::from_slice(&app_state.enclave_key).unwrap(),
            code.as_bytes(),
        );
        let deletion_request = app_state
            .db
            .create_account_deletion_request(
                crate::models::account_deletion::NewAccountDeletionRequest::new(
                    target_user.uuid,
                    project.id,
                    generate_reset_hash("synthetic-single-cascade-secret".into()),
                    encrypted_code,
                    24,
                ),
            )
            .expect("deletion request should insert");

        assert_all_cascade_rows_present_or_absent(&app_state, target_user.uuid, &target_ids, true);
        assert_all_cascade_rows_present_or_absent(
            &app_state,
            bystander_user.uuid,
            &bystander_ids,
            true,
        );

        app_state
            .db
            .mark_and_delete_user(&target_user, &deletion_request)
            .expect("single-account deletion should succeed");

        assert!(matches!(
            app_state.db.get_user_by_uuid(target_user.uuid),
            Err(DBError::UserNotFound)
        ));
        assert_all_cascade_rows_present_or_absent(&app_state, target_user.uuid, &target_ids, false);

        // Deletion audit record is preserved and marked complete.
        let conn = &mut app_state
            .db
            .get_pool()
            .get()
            .expect("test database connection should be available");
        let completed_requests: i64 = account_deletion_requests::table
            .filter(account_deletion_requests::user_id.eq(target_user.uuid))
            .filter(account_deletion_requests::is_deleted.eq(true))
            .filter(account_deletion_requests::completed_at.is_not_null())
            .count()
            .get_result(conn)
            .expect("account_deletion_requests should be readable");
        assert_eq!(completed_requests, 1);

        // Bystander user and all child tables remain untouched.
        assert_eq!(
            app_state.db.get_user_by_uuid(bystander_user.uuid).unwrap(),
            bystander_user
        );
        assert_all_cascade_rows_present_or_absent(
            &app_state,
            bystander_user.uuid,
            &bystander_ids,
            true,
        );

        // Cleanup bystander so disposable DB stays tidy.
        app_state
            .db
            .delete_user(&bystander_user)
            .expect("bystander cleanup should succeed");
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_bounded_batch_account_deletion_commits_chunks_and_rolls_back_on_error() {
        let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
            .expect("this test requires disposable migrated Postgres");
        let app_state = build_local_test_app_state(database_url).await;
        let project = first_active_project(&app_state);
        let marker = Uuid::new_v4();

        let mut targets = Vec::new();
        for idx in 0..5 {
            let user = app_state
                .db
                .create_user(NewUser::new(
                    Some(format!("cascade-batch-{marker}-target-{idx}@example.com")),
                    None,
                    project.id,
                ))
                .expect("target user should insert");
            let ids = insert_extended_cascade_data_for_user(&app_state, project.id, user.uuid);
            targets.push((user, ids));
        }

        let mut bystanders = Vec::new();
        for idx in 0..2 {
            let user = app_state
                .db
                .create_user(NewUser::new(
                    Some(format!(
                        "cascade-batch-{marker}-bystander-{idx}@example.com"
                    )),
                    None,
                    project.id,
                ))
                .expect("bystander user should insert");
            let ids = insert_extended_cascade_data_for_user(&app_state, project.id, user.uuid);
            bystanders.push((user, ids));
        }

        let target_uuids: Vec<Uuid> = targets.iter().map(|(u, _)| u.uuid).collect();
        let conn = &mut app_state
            .db
            .get_pool()
            .get()
            .expect("test database connection should be available");

        // 1. Rollback on error inside a bounded batch leaves all targets and child rows intact.
        let rolled_back = conn.transaction::<(), diesel::result::Error, _>(|tx| {
            let deleted =
                diesel::delete(users::table.filter(users::uuid.eq_any(&target_uuids[..2])))
                    .execute(tx)?;
            assert_eq!(deleted, 2);
            Err(diesel::result::Error::RollbackTransaction)
        });
        assert!(matches!(
            rolled_back,
            Err(diesel::result::Error::RollbackTransaction)
        ));

        let remaining_after_rollback: i64 = users::table
            .filter(users::uuid.eq_any(&target_uuids))
            .count()
            .get_result(conn)
            .expect("count after rollback should succeed");
        assert_eq!(remaining_after_rollback, 5);
        for (user, ids) in &targets {
            assert_all_cascade_rows_present_or_absent(&app_state, user.uuid, ids, true);
        }

        // 2. Bounded chunked deletion (batch_size = 2 across 5 accounts -> chunks of 2, 2, 1)
        //    using the same CTE pattern documented in the incident runbook.
        let batch_size: i32 = 2;
        let mut chunk_counts = Vec::new();
        loop {
            let deleted_in_chunk = conn
                .transaction::<i64, diesel::result::Error, _>(|tx| {
                    sql_query("SET LOCAL statement_timeout = '15s'").execute(tx)?;
                    sql_query("SET LOCAL lock_timeout = '5s'").execute(tx)?;
                    let row: CountRow = sql_query(
                        r#"
                        WITH batch AS (
                            SELECT uuid
                            FROM users
                            WHERE uuid = ANY($1)
                            ORDER BY id
                            LIMIT $2
                            FOR UPDATE SKIP LOCKED
                        ),
                        deleted AS (
                            DELETE FROM users
                            WHERE uuid IN (SELECT uuid FROM batch)
                            RETURNING uuid
                        )
                        SELECT count(*)::bigint AS count FROM deleted
                        "#,
                    )
                    .bind::<diesel::sql_types::Array<SqlUuid>, _>(&target_uuids)
                    .bind::<Integer, _>(batch_size)
                    .get_result(tx)?;
                    Ok(row.count)
                })
                .expect("bounded batch chunk transaction should commit");

            if deleted_in_chunk == 0 {
                break;
            }
            chunk_counts.push(deleted_in_chunk);
        }

        assert_eq!(chunk_counts, vec![2, 2, 1]);

        let remaining_targets: i64 = users::table
            .filter(users::uuid.eq_any(&target_uuids))
            .count()
            .get_result(conn)
            .expect("final target count should succeed");
        assert_eq!(remaining_targets, 0);

        for (user, ids) in &targets {
            assert_all_cascade_rows_present_or_absent(&app_state, user.uuid, ids, false);
        }
        for (user, ids) in &bystanders {
            assert_eq!(app_state.db.get_user_by_uuid(user.uuid).unwrap(), *user);
            assert_all_cascade_rows_present_or_absent(&app_state, user.uuid, ids, true);
        }

        // Cleanup bystanders so disposable DB stays tidy.
        for (user, _) in &bystanders {
            app_state
                .db
                .delete_user(user)
                .expect("bystander cleanup should succeed");
        }
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_api_key_public_id_soft_delete_and_name_reuse() {
        use sha2::{Digest, Sha256};

        let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
            eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
            return;
        };
        let app_state = build_local_test_app_state(database_url).await;
        let project = first_active_project(&app_state);
        let email = format!("apikey-softdel-{}@example.com", Uuid::new_v4());
        let user = create_password_wrapped_user(
            &app_state,
            project.id,
            email,
            test_credential("api-key-soft-delete"),
        )
        .await;

        let key1_secret = Uuid::new_v4().to_string();
        let mut h1 = Sha256::new();
        h1.update(key1_secret.as_bytes());
        let hash1 = format!("{:x}", h1.finalize());

        let created1 = app_state
            .db
            .create_user_api_key(crate::models::user_api_keys::NewUserApiKey::new(
                user.uuid,
                hash1.clone(),
                "prod-bot".to_owned(),
            ))
            .expect("create first key");
        assert!(created1.revoked_at.is_none());
        assert_eq!(created1.key_hash.as_deref(), Some(hash1.as_str()));

        // Active key resolves to (user, public_id).
        let (authed_user, authed_public_id) = app_state
            .db
            .get_user_by_api_key_hash(&hash1)
            .expect("lookup active key")
            .expect("active key should resolve");
        assert_eq!(authed_user.uuid, user.uuid);
        assert_eq!(authed_public_id, created1.public_id);

        // Duplicate active name is rejected.
        let dup_err = app_state
            .db
            .create_user_api_key(crate::models::user_api_keys::NewUserApiKey::new(
                user.uuid,
                format!(
                    "{:x}",
                    Sha256::digest(Uuid::new_v4().to_string().as_bytes())
                ),
                "prod-bot".to_owned(),
            ))
            .unwrap_err();
        assert!(matches!(
            dup_err,
            crate::db::DBError::UserApiKeyError(
                crate::models::user_api_keys::UserApiKeyError::DuplicateName
            )
        ));

        // Soft-delete revokes key, nulls key_hash, rejects auth, hides from default list,
        // and keeps historical name + public_id in include_revoked list.
        app_state
            .db
            .delete_user_api_key_by_name("prod-bot", user.uuid)
            .expect("soft-delete active key");
        assert!(app_state
            .db
            .get_user_by_api_key_hash(&hash1)
            .expect("lookup revoked key")
            .is_none());
        assert!(app_state
            .db
            .get_all_user_api_keys_for_user(user.uuid)
            .expect("list active keys")
            .is_empty());

        let with_revoked = app_state
            .db
            .get_all_user_api_keys_for_user_including_revoked(user.uuid)
            .expect("list including revoked");
        assert_eq!(with_revoked.len(), 1);
        assert_eq!(with_revoked[0].public_id, created1.public_id);
        assert_eq!(with_revoked[0].name, "prod-bot");
        assert!(with_revoked[0].revoked_at.is_some());
        assert!(with_revoked[0].key_hash.is_none());

        // Reusing the same name succeeds with a fresh public_id!
        let hash2 = format!(
            "{:x}",
            Sha256::digest(Uuid::new_v4().to_string().as_bytes())
        );
        let created2 = app_state
            .db
            .create_user_api_key(crate::models::user_api_keys::NewUserApiKey::new(
                user.uuid,
                hash2.clone(),
                "prod-bot".to_owned(),
            ))
            .expect("recreate key with same name after soft-delete");
        assert_ne!(created2.public_id, created1.public_id);
        let (_, authed_public_id_2) = app_state
            .db
            .get_user_by_api_key_hash(&hash2)
            .expect("lookup second key")
            .expect("second key should resolve");
        assert_eq!(authed_public_id_2, created2.public_id);

        let active_now = app_state
            .db
            .get_all_user_api_keys_for_user(user.uuid)
            .expect("list active keys");
        assert_eq!(active_now.len(), 1);
        assert_eq!(active_now[0].public_id, created2.public_id);

        let all_now = app_state
            .db
            .get_all_user_api_keys_for_user_including_revoked(user.uuid)
            .expect("list all keys");
        assert_eq!(all_now.len(), 2);

        let _ = app_state.db.delete_user(&user);
    }
}

mod passkey_2fa_db_tests {
    use super::*;
    use crate::auth_sessions::{
        new_managed_host_session_record, HostProofAlgorithm, RevocationReason, SessionBinding,
        SessionCategory,
    };
    use crate::jwt::{
        issue_durable_user_tokens, validate_token_with_iat, AuthContext, AuthMethod, NewToken,
        TRANSPORT_V2_MANAGED_HOST_ACCESS, TRANSPORT_V2_USER_ACCESS,
    };
    use crate::models::auth_sessions::{
        AuthSessionRow, NewAuthSessionRow, UserSessionIssuanceGuard,
    };
    use crate::models::schema::{user_passkeys, user_seed_wrappings};
    use crate::passkeys::test_authenticator::{SoftwareAuthenticator, SoftwareCurve};
    use crate::passkeys::{canonical_public_key_bytes, cose_key_from_canonical_public_key};
    use crate::transport_v2::{crypto::SessionId, envelope::Credential};
    use crate::web::encryption_middleware::TransportSession;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    use diesel::connection::SimpleConnection;
    use diesel::Connection;
    use serde_json::{json, Value};
    use tower::ServiceExt;

    fn v2_request(
        method: &'static str,
        uri: &str,
        body_json: Value,
        session_id: SessionId,
        bearer_token: Option<&str>,
    ) -> Request<Body> {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if uri.starts_with("/protected/") {
            builder = builder.header("x-maple-client", "maple-web");
        }
        let (mut parts, body) = builder
            .body(Body::from(body_json.to_string()))
            .expect("request should build")
            .into_parts();
        parts.extensions.insert(TransportSession::new(session_id));
        if let Some(token) = bearer_token {
            parts.extensions.insert(
                Credential::new(
                    crate::transport_v2::envelope::CredentialKind::Bearer,
                    token.to_owned(),
                )
                .expect("bearer credential should build"),
            );
        }
        Request::from_parts(parts, body)
    }

    async fn send_json(
        app: axum::Router,
        request: Request<Body>,
    ) -> (StatusCode, axum::http::HeaderMap, Value) {
        let response = app.oneshot(request).await.expect("router should respond");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).expect("response should be JSON");
        (status, headers, body)
    }

    async fn enroll_first_passkey(
        app: &axum::Router,
        access_token: &str,
        password: &str,
        label: &str,
        session_id: SessionId,
        authenticator: &SoftwareAuthenticator,
    ) -> Value {
        let (start_status, _, start_body) = send_json(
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
        .await;
        assert_eq!(start_status, StatusCode::OK, "start response: {start_body}");

        let challenge_id = start_body["challenge_id"].as_str().unwrap();
        let challenge_b64 = start_body["public_key_options"]["challenge"]
            .as_str()
            .unwrap();
        let credential_json = authenticator.registration_response_json(challenge_b64);

        let (finish_status, _, finish_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/finish",
                json!({
                    "challenge_id": challenge_id,
                    "credential": credential_json,
                }),
                session_id,
                Some(access_token),
            ),
        )
        .await;
        assert_eq!(
            finish_status,
            StatusCode::OK,
            "finish response: {finish_body}"
        );
        finish_body
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_passkey_register_and_login_v2_round_trip_es256_and_es384() {
        let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
            eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
            return;
        };

        let app_state = Arc::new(build_local_test_app_state(database_url).await);
        let project = first_active_project(&app_state);
        let app = crate::application_routes(app_state.clone());

        for (curve, expected_alg) in [
            (SoftwareCurve::P256, "es256"),
            (SoftwareCurve::P384, "es384"),
        ] {
            let marker = Uuid::new_v4();
            let email = format!("passkey-rt-{expected_alg}-{marker}@example.com");
            let password = test_credential(&format!("passkey-rt-{expected_alg}"));
            let user = app_state
                .register_user(RegisterCredentials {
                    name: Some("Passkey Tester".to_owned()),
                    email: Some(email.clone()),
                    password: password.to_owned(),
                    client_id: project.client_id,
                })
                .await
                .expect("user should register");

            // Non-2FA login/v2 returns authenticated immediately.
            let non_2fa_session = SessionId::from_bytes([0x10; 16]);
            let (status, _, login_body) = send_json(
                app.clone(),
                v2_request(
                    "POST",
                    "/login/v2",
                    json!({
                        "email": email,
                        "password": password,
                        "client_id": project.client_id,
                    }),
                    non_2fa_session,
                    None,
                ),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(login_body["status"], "authenticated");
            let initial_access_token = login_body["access_token"].as_str().unwrap().to_owned();

            // Record original plaintext seed to verify the composite wrap
            // opens the exact same seed before and after enrollment.
            let (initial_claims, _) = validate_token_with_iat(
                &initial_access_token,
                &app_state,
                TRANSPORT_V2_USER_ACCESS,
            )
            .unwrap();
            let initial_ctx = AuthContext::from_claims(&initial_claims).unwrap();
            let original_seed = app_state
                .decrypt_seed_for_auth_context(&user, &initial_ctx)
                .unwrap();
            let initial_user_sid =
                Uuid::parse_str(initial_claims.session_id.as_deref().unwrap()).unwrap();

            // Also create a second active user session AND a managed_work_host
            // session to prove 1st-passkey enrollment revokes all other sessions.
            let (other_user_sid, _, _) = issue_durable_user_tokens(
                &user,
                &initial_ctx,
                &app_state,
                Some("maple-desktop".to_owned()),
                UserSessionIssuanceGuard::None,
            )
            .unwrap();

            let host_sid = Uuid::new_v4();
            let host_key_hex = hex::encode(
                ed25519_dalek::SigningKey::from_bytes(&[0x44u8; 32])
                    .verifying_key()
                    .as_bytes(),
            );
            let now = Utc::now().timestamp();
            let host_record = new_managed_host_session_record(
                host_sid,
                user.uuid,
                user.project_id,
                app_state.app_mode.to_string(),
                HostProofAlgorithm::Ed25519,
                host_key_hex.clone(),
                Uuid::new_v4(),
                Some("Work Host".to_owned()),
                now,
            );
            let host_binding = SessionBinding {
                session_id: host_sid,
                user_id: user.uuid,
                project_id: user.project_id,
                deployment: &app_state.app_mode.to_string(),
                category: SessionCategory::ManagedWorkHost,
            };
            let host_ct = host_binding
                .seal(&app_state.enclave_key, &host_record)
                .unwrap();
            let host_row = NewAuthSessionRow::from_sealed(&host_record, host_ct).unwrap();
            {
                let conn = &mut app_state.db.get_pool().get().unwrap();
                diesel::insert_into(crate::models::schema::auth_sessions::table)
                    .values(&host_row)
                    .execute(conn)
                    .unwrap();
            }

            // Start registration and inspect advertised WebAuthn options.
            let reg_session = SessionId::from_bytes([0x11; 16]);
            let (start_status, _, start_body) = send_json(
                app.clone(),
                v2_request(
                    "POST",
                    "/protected/passkeys/register/start",
                    json!({
                        "current_password": password,
                        "label": "  MacBook Touch ID  ",
                    }),
                    reg_session,
                    Some(&initial_access_token),
                ),
            )
            .await;
            assert_eq!(start_status, StatusCode::OK, "start: {start_body}");
            let algs: Vec<i64> = start_body["public_key_options"]["pubKeyCredParams"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["alg"].as_i64().unwrap())
                .collect();
            assert_eq!(algs, vec![-35, -7, -257]);
            assert_eq!(start_body["public_key_options"]["attestation"], "none");
            assert_eq!(
                start_body["public_key_options"]["authenticatorSelection"]["userVerification"],
                "preferred"
            );
            assert_eq!(
                start_body["public_key_options"]["user"]["id"].as_str(),
                Some(URL_SAFE_NO_PAD.encode(user.uuid.as_bytes()).as_str())
            );

            // Finish registration with a real software authenticator.
            let mut authenticator =
                SoftwareAuthenticator::new(curve, "localhost", "http://localhost:5173");
            let reg_cred = authenticator.registration_response_json(
                start_body["public_key_options"]["challenge"]
                    .as_str()
                    .unwrap(),
            );
            let (finish_status, _, finish_body) = send_json(
                app.clone(),
                v2_request(
                    "POST",
                    "/protected/passkeys/register/finish",
                    json!({
                        "challenge_id": start_body["challenge_id"].as_str().unwrap(),
                        "credential": reg_cred,
                    }),
                    reg_session,
                    Some(&initial_access_token),
                ),
            )
            .await;
            assert_eq!(finish_status, StatusCode::OK, "finish: {finish_body}");
            assert_eq!(finish_body["passkey"]["label"], "MacBook Touch ID");
            assert_eq!(finish_body["passkey"]["cose_alg"], expected_alg);
            assert_eq!(finish_body["user_verified"], true);

            let enrolled_passkey_id =
                Uuid::parse_str(finish_body["passkey"]["id"].as_str().unwrap()).unwrap();
            let reg_access_token = finish_body["access_token"].as_str().unwrap();

            // Verify stored public_key_data matches canonical_public_key_bytes.
            let stored_passkeys = app_state.db.get_user_passkeys_for_user(user.uuid).unwrap();
            assert_eq!(stored_passkeys.len(), 1);
            let expected_canonical =
                canonical_public_key_bytes(&authenticator.expected_cose_key()).unwrap();
            assert_eq!(stored_passkeys[0].public_key_data, expected_canonical);
            assert_eq!(
                cose_key_from_canonical_public_key(&stored_passkeys[0].public_key_data).unwrap(),
                authenticator.expected_cose_key()
            );

            // Standalone password wrap was deleted and replaced by 1 composite wrap.
            assert!(app_state
                .db
                .get_user_seed_wrappings_for_user_and_kind(
                    user.uuid,
                    CredentialKind::Password.as_str()
                )
                .unwrap()
                .is_empty());
            assert_eq!(
                app_state
                    .db
                    .get_user_seed_wrappings_for_user_and_kind(
                        user.uuid,
                        CredentialKind::PasswordPasskey.as_str()
                    )
                    .unwrap()
                    .len(),
                1
            );

            // Legacy tokens cutoff bumped.
            let reloaded_user = app_state.db.get_user_by_uuid(user.uuid).unwrap();
            assert!(reloaded_user.legacy_tokens_revoked_before.is_some());

            // Verify fresh PasswordPasskey token opens the exact original seed
            // and records passkey_id on its AuthSessionRecord.
            let (reg_claims, _) =
                validate_token_with_iat(reg_access_token, &app_state, TRANSPORT_V2_USER_ACCESS)
                    .unwrap();
            let reg_ctx = AuthContext::from_claims(&reg_claims).unwrap();
            assert_eq!(reg_ctx.method, AuthMethod::PasswordPasskey);
            assert_eq!(
                app_state
                    .decrypt_seed_for_auth_context(&reloaded_user, &reg_ctx)
                    .unwrap(),
                original_seed
            );
            let new_reg_sid = Uuid::parse_str(reg_claims.session_id.as_deref().unwrap()).unwrap();

            // All prior user and managed_work_host sessions are revoked with
            // RevocationReason::PasskeyEnrolled; only the new session is active.
            let deployment = app_state.app_mode.to_string();
            {
                let conn = &mut app_state.db.get_pool().get().unwrap();
                for (sid, category, expected_revoked) in [
                    (initial_user_sid, SessionCategory::User, true),
                    (other_user_sid, SessionCategory::User, true),
                    (host_sid, SessionCategory::ManagedWorkHost, true),
                    (new_reg_sid, SessionCategory::User, false),
                ] {
                    let row = AuthSessionRow::get(conn, sid).unwrap().unwrap();
                    let binding = SessionBinding {
                        session_id: sid,
                        user_id: user.uuid,
                        project_id: user.project_id,
                        deployment: &deployment,
                        category,
                    };
                    let record = binding
                        .open(&app_state.enclave_key, &row.ciphertext)
                        .unwrap();
                    if expected_revoked {
                        assert_eq!(
                            record.revocation_reason,
                            Some(RevocationReason::PasskeyEnrolled),
                            "session {sid} should be revoked with PasskeyEnrolled"
                        );
                    } else {
                        assert!(record.revoked_at.is_none());
                        assert_eq!(record.passkey_id, Some(enrolled_passkey_id));
                    }
                }
            }

            // Two-step /login/v2 -> /login/v2/passkey/finish round trip.
            let login_session = SessionId::from_bytes([0x12; 16]);
            let (step1_status, _, step1_body) = send_json(
                app.clone(),
                v2_request(
                    "POST",
                    "/login/v2",
                    json!({
                        "email": email,
                        "password": password,
                        "client_id": project.client_id,
                    }),
                    login_session,
                    None,
                ),
            )
            .await;
            assert_eq!(step1_status, StatusCode::OK, "login/v2: {step1_body}");
            assert_eq!(step1_body["status"], "passkey_required");

            authenticator.sign_count = 3;
            authenticator.backup_state = true;
            authenticator.user_verified = false; // D-007: UP=1, UV=0 works under preferred
            let assertion_json = authenticator.assertion_response_json(
                step1_body["public_key_options"]["challenge"]
                    .as_str()
                    .unwrap(),
                Some(user.uuid.as_bytes()),
            );

            let (step2_status, _, step2_body) = send_json(
                app.clone(),
                v2_request(
                    "POST",
                    "/login/v2/passkey/finish",
                    json!({
                        "challenge_id": step1_body["challenge_id"].as_str().unwrap(),
                        "credential": assertion_json,
                    }),
                    login_session,
                    None,
                ),
            )
            .await;
            assert_eq!(
                step2_status,
                StatusCode::OK,
                "login/v2/passkey/finish: {step2_body}"
            );
            let login_access_token = step2_body["access_token"].as_str().unwrap();
            let (login_claims, _) =
                validate_token_with_iat(login_access_token, &app_state, TRANSPORT_V2_USER_ACCESS)
                    .unwrap();
            let login_ctx = AuthContext::from_claims(&login_claims).unwrap();
            assert_eq!(login_ctx.method, AuthMethod::PasswordPasskey);
            assert_eq!(
                app_state
                    .decrypt_seed_for_auth_context(&reloaded_user, &login_ctx)
                    .unwrap(),
                original_seed
            );

            // Durable session from /login/v2/passkey/finish records passkey_id.
            let login_sid = Uuid::parse_str(login_claims.session_id.as_deref().unwrap()).unwrap();
            {
                let conn = &mut app_state.db.get_pool().get().unwrap();
                let row = AuthSessionRow::get(conn, login_sid).unwrap().unwrap();
                let binding = SessionBinding {
                    session_id: login_sid,
                    user_id: user.uuid,
                    project_id: user.project_id,
                    deployment: &deployment,
                    category: SessionCategory::User,
                };
                let record = binding
                    .open(&app_state.enclave_key, &row.ciphertext)
                    .unwrap();
                assert_eq!(record.passkey_id, Some(enrolled_passkey_id));
            }

            // Metadata updated after AEAD verify.
            let updated_passkey = app_state
                .db
                .get_user_passkey_by_id(user.uuid, enrolled_passkey_id)
                .unwrap()
                .unwrap();
            assert_eq!(updated_passkey.sign_count, 3);
            assert!(updated_passkey.backup_state);
            assert!(updated_passkey.last_used_at.is_some());

            let _ = app_state.db.delete_user(&user);
        }
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_passkey_legacy_login_returns_401_on_wrong_password_and_403_on_correct_password() {
        let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
            eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
            return;
        };

        let app_state = Arc::new(build_local_test_app_state(database_url).await);
        let project = first_active_project(&app_state);
        let app = crate::application_routes(app_state.clone());
        let marker = Uuid::new_v4();
        let email = format!("passkey-legacy-{marker}@example.com");
        let password = test_credential("passkey-legacy-login");

        let user = app_state
            .register_user(RegisterCredentials {
                name: Some("Legacy Login Tester".to_owned()),
                email: Some(email.clone()),
                password: password.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let auth = app_state
            .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let token = NewToken::new_with_auth_context(
            &user,
            crate::jwt::TokenType::TransportV2Access,
            &app_state,
            &auth.auth_context,
        )
        .unwrap()
        .token;

        let authenticator =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        enroll_first_passkey(
            &app,
            &token,
            password,
            "My Key",
            SessionId::from_bytes([0x21; 16]),
            &authenticator,
        )
        .await;

        // Wrong password returns 401 (matching missing/non-2FA accounts).
        let (wrong_status, wrong_headers, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login",
                json!({
                    "email": email,
                    "password": "definitely-not-the-password",
                    "client_id": project.client_id,
                }),
                SessionId::from_bytes([0x22; 16]),
                None,
            ),
        )
        .await;
        assert_eq!(wrong_status, StatusCode::UNAUTHORIZED);
        assert!(wrong_headers.get(crate::ERROR_CODE_HEADER).is_none());

        // Wrong password on /login/v2 also returns 401.
        let (wrong_v2_status, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login/v2",
                json!({
                    "email": email,
                    "password": "definitely-not-the-password",
                    "client_id": project.client_id,
                }),
                SessionId::from_bytes([0x23; 16]),
                None,
            ),
        )
        .await;
        assert_eq!(wrong_v2_status, StatusCode::UNAUTHORIZED);

        // Correct password on legacy /login returns 403 passkey_2fa_required.
        let (legacy_status, legacy_headers, legacy_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login",
                json!({
                    "email": email,
                    "password": password,
                    "client_id": project.client_id,
                }),
                SessionId::from_bytes([0x24; 16]),
                None,
            ),
        )
        .await;
        assert_eq!(legacy_status, StatusCode::FORBIDDEN);
        assert_eq!(
            legacy_headers
                .get(crate::ERROR_CODE_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("passkey_2fa_required")
        );
        assert_eq!(legacy_body["error"], "passkey_2fa_required");
        assert!(legacy_body["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty()));

        let _ = app_state.db.delete_user(&user);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_passkey_ceremony_rejects_replay_wrong_session_origin_up_zero_counter_and_backup_eligible_flip(
    ) {
        let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
            eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
            return;
        };

        let app_state = Arc::new(build_local_test_app_state(database_url).await);
        let project = first_active_project(&app_state);
        let app = crate::application_routes(app_state.clone());
        let marker = Uuid::new_v4();
        let email = format!("passkey-reject-{marker}@example.com");
        let password = test_credential("passkey-reject");

        let user = app_state
            .register_user(RegisterCredentials {
                name: Some("Reject Tester".to_owned()),
                email: Some(email.clone()),
                password: password.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let auth = app_state
            .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let token = NewToken::new_with_auth_context(
            &user,
            crate::jwt::TokenType::TransportV2Access,
            &app_state,
            &auth.auth_context,
        )
        .unwrap()
        .token;

        // 1. Register start on session A; wrong session B rejected without consuming.
        let reg_session_a = SessionId::from_bytes([0x31; 16]);
        let reg_session_b = SessionId::from_bytes([0x32; 16]);
        let (status, _, start_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({ "current_password": password, "label": "Primary" }),
                reg_session_a,
                Some(&token),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let reg_challenge_id = start_body["challenge_id"].as_str().unwrap().to_owned();
        let reg_challenge_b64 = start_body["public_key_options"]["challenge"]
            .as_str()
            .unwrap()
            .to_owned();

        let mut authenticator =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        authenticator.backup_eligible = false;
        authenticator.sign_count = 5;

        let valid_reg_cred = authenticator.registration_response_json(&reg_challenge_b64);
        let (wrong_sess_status, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/finish",
                json!({ "challenge_id": reg_challenge_id, "credential": valid_reg_cred }),
                reg_session_b,
                Some(&token),
            ),
        )
        .await;
        assert_eq!(wrong_sess_status, StatusCode::BAD_REQUEST);

        // Legitimate session A still succeeds, and replaying the same challenge fails.
        let (ok_reg_status, _, finish_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/finish",
                json!({ "challenge_id": reg_challenge_id, "credential": valid_reg_cred }),
                reg_session_a,
                Some(&token),
            ),
        )
        .await;
        assert_eq!(ok_reg_status, StatusCode::OK);
        let passkey_id = Uuid::parse_str(finish_body["passkey"]["id"].as_str().unwrap()).unwrap();
        let new_passkey_token = finish_body["access_token"].as_str().unwrap();

        // The old Password token is immediately invalid (standalone wrap deleted +
        // session revoked), and replaying the challenge even with the fresh
        // PasswordPasskey token is rejected as already consumed.
        let (old_token_replay_status, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/finish",
                json!({ "challenge_id": reg_challenge_id, "credential": valid_reg_cred }),
                reg_session_a,
                Some(&token),
            ),
        )
        .await;
        assert_eq!(old_token_replay_status, StatusCode::UNAUTHORIZED);

        let (replay_reg_status, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/finish",
                json!({ "challenge_id": reg_challenge_id, "credential": valid_reg_cred }),
                reg_session_a,
                Some(new_passkey_token),
            ),
        )
        .await;
        assert_eq!(replay_reg_status, StatusCode::BAD_REQUEST);

        // Helper to start a fresh /login/v2 challenge.
        let start_login = |session: SessionId| {
            let app = app.clone();
            let email = email.clone();
            async move {
                let (st, _, body) = send_json(
                    app,
                    v2_request(
                        "POST",
                        "/login/v2",
                        json!({
                            "email": email,
                            "password": password,
                            "client_id": project.client_id,
                        }),
                        session,
                        None,
                    ),
                )
                .await;
                assert_eq!(st, StatusCode::OK);
                (
                    body["challenge_id"].as_str().unwrap().to_owned(),
                    body["public_key_options"]["challenge"]
                        .as_str()
                        .unwrap()
                        .to_owned(),
                )
            }
        };

        // 2. Wrong TransportSession rejected on /login/v2/passkey/finish, then
        // legitimate session succeeds and replay fails.
        let login_a = SessionId::from_bytes([0x33; 16]);
        let login_b = SessionId::from_bytes([0x34; 16]);
        let (cid, chal) = start_login(login_a).await;
        authenticator.sign_count = 6;
        let assertion = authenticator.assertion_response_json(&chal, None);
        let (wrong_sess, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login/v2/passkey/finish",
                json!({ "challenge_id": cid, "credential": assertion }),
                login_b,
                None,
            ),
        )
        .await;
        assert_eq!(wrong_sess, StatusCode::UNAUTHORIZED);

        let (ok_login, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login/v2/passkey/finish",
                json!({ "challenge_id": cid, "credential": assertion }),
                login_a,
                None,
            ),
        )
        .await;
        assert_eq!(ok_login, StatusCode::OK);

        let (replay_login, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login/v2/passkey/finish",
                json!({ "challenge_id": cid, "credential": assertion }),
                login_a,
                None,
            ),
        )
        .await;
        assert_eq!(replay_login, StatusCode::UNAUTHORIZED);

        // 3. Wrong origin rejected.
        let (cid, chal) = start_login(login_a).await;
        authenticator.sign_count = 7;
        authenticator.origin = "http://localhost:9999".to_owned();
        let bad_origin = authenticator.assertion_response_json(&chal, None);
        authenticator.origin = "http://localhost:5173".to_owned();
        let (st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login/v2/passkey/finish",
                json!({ "challenge_id": cid, "credential": bad_origin }),
                login_a,
                None,
            ),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        // 4. UP = 0 rejected.
        let (cid, chal) = start_login(login_a).await;
        authenticator.user_present = false;
        let up_zero = authenticator.assertion_response_json(&chal, None);
        authenticator.user_present = true;
        let (st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login/v2/passkey/finish",
                json!({ "challenge_id": cid, "credential": up_zero }),
                login_a,
                None,
            ),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        // 5. sign_count downgrade (stored=6, asserted=6 and asserted=4) rejected.
        for bad_count in [6u32, 4u32] {
            let (cid, chal) = start_login(login_a).await;
            authenticator.sign_count = bad_count;
            let bad_counter = authenticator.assertion_response_json(&chal, None);
            let (st, _, _) = send_json(
                app.clone(),
                v2_request(
                    "POST",
                    "/login/v2/passkey/finish",
                    json!({ "challenge_id": cid, "credential": bad_counter }),
                    login_a,
                    None,
                ),
            )
            .await;
            assert_eq!(st, StatusCode::UNAUTHORIZED);
        }

        // 6. backup_eligible change (false -> true) rejected.
        let (cid, chal) = start_login(login_a).await;
        authenticator.sign_count = 8;
        authenticator.backup_eligible = true;
        let flipped_be = authenticator.assertion_response_json(&chal, None);
        authenticator.backup_eligible = false;
        let (st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login/v2/passkey/finish",
                json!({ "challenge_id": cid, "credential": flipped_be }),
                login_a,
                None,
            ),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        // 7. Corrupted password_passkey AEAD ciphertext rejects login BEFORE
        // updating sign_count (remains 6, not 9).
        {
            let conn = &mut app_state.db.get_pool().get().unwrap();
            let wraps = app_state
                .db
                .get_user_seed_wrappings_for_user_and_kind(
                    user.uuid,
                    CredentialKind::PasswordPasskey.as_str(),
                )
                .unwrap();
            let mut corrupted = wraps[0].seed_enc.clone();
            let last = corrupted.len() - 1;
            corrupted[last] ^= 0xFF;
            diesel::update(user_seed_wrappings::table.find(wraps[0].id))
                .set(user_seed_wrappings::seed_enc.eq(corrupted))
                .execute(conn)
                .unwrap();
        }
        let (cid, chal) = start_login(login_a).await;
        authenticator.sign_count = 9;
        let valid_assertion = authenticator.assertion_response_json(&chal, None);
        let (tampered_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login/v2/passkey/finish",
                json!({ "challenge_id": cid, "credential": valid_assertion }),
                login_a,
                None,
            ),
        )
        .await;
        assert_eq!(tampered_st, StatusCode::UNAUTHORIZED);
        let after = app_state
            .db
            .get_user_passkey_by_id(user.uuid, passkey_id)
            .unwrap()
            .unwrap();
        assert_eq!(
            after.sign_count, 6,
            "sign_count must not advance when AEAD seed-wrap verification fails"
        );

        let _ = app_state.db.delete_user(&user);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_passkey_mixed_state_fails_closed_on_login_and_login_v2() {
        let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
            eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
            return;
        };

        let app_state = Arc::new(build_local_test_app_state(database_url).await);
        let project = first_active_project(&app_state);
        let app = crate::application_routes(app_state.clone());
        let marker = Uuid::new_v4();
        let email = format!("passkey-mixed-{marker}@example.com");
        let password = test_credential("passkey-mixed");

        let user = app_state
            .register_user(RegisterCredentials {
                name: Some("Mixed State Tester".to_owned()),
                email: Some(email.clone()),
                password: password.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let original_password_wrap = app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(user.uuid, CredentialKind::Password.as_str())
            .unwrap()
            .pop()
            .unwrap();
        let auth = app_state
            .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let token = NewToken::new_with_auth_context(
            &user,
            crate::jwt::TokenType::TransportV2Access,
            &app_state,
            &auth.auth_context,
        )
        .unwrap()
        .token;

        let authenticator =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        enroll_first_passkey(
            &app,
            &token,
            password,
            "Mixed Key",
            SessionId::from_bytes([0x41; 16]),
            &authenticator,
        )
        .await;

        // Re-inject the deleted standalone password wrap (DB attacker replay).
        app_state
            .db
            .create_user_seed_wrapping(NewUserSeedWrapping::new(
                user.uuid,
                CredentialKind::Password.as_str(),
                original_password_wrap.credential_lookup_hash,
                original_password_wrap.wrapping_version,
                original_password_wrap.seed_enc,
            ))
            .unwrap();

        // Wrong password still returns 401 (parity preserved).
        for path in ["/login", "/login/v2"] {
            let (st, _, _) = send_json(
                app.clone(),
                v2_request(
                    "POST",
                    path,
                    json!({
                        "email": email,
                        "password": "wrong-password",
                        "client_id": project.client_id,
                    }),
                    SessionId::from_bytes([0x42; 16]),
                    None,
                ),
            )
            .await;
            assert_eq!(st, StatusCode::UNAUTHORIZED, "{path} wrong password");
        }

        // Correct password fails closed on both /login and /login/v2.
        for path in ["/login", "/login/v2"] {
            let (st, _, _) = send_json(
                app.clone(),
                v2_request(
                    "POST",
                    path,
                    json!({
                        "email": email,
                        "password": password,
                        "client_id": project.client_id,
                    }),
                    SessionId::from_bytes([0x43; 16]),
                    None,
                ),
            )
            .await;
            assert_eq!(
                st,
                StatusCode::INTERNAL_SERVER_ERROR,
                "{path} must fail closed on mixed state"
            );
        }

        let _ = app_state.db.delete_user(&user);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_passkey_enrollment_rejects_oauth_guest_second_passkey_and_managed_host_tokens() {
        let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
            eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
            return;
        };

        let app_state = Arc::new(build_local_test_app_state(database_url).await);
        let project = first_active_project(&app_state);
        let app = crate::application_routes(app_state.clone());
        let marker = Uuid::new_v4();

        // 1. OAuth-only account is rejected.
        let oauth_user = create_oauth_wrapped_user(
            &app_state,
            project.id,
            format!("passkey-oauth-only-{marker}@example.com"),
            "google",
            format!("google-sub-pk-{marker}"),
        )
        .await;
        let oauth_ctx = app_state
            .oauth_auth_context_for_user(&oauth_user, "google", &format!("google-sub-pk-{marker}"))
            .unwrap();
        let oauth_token = NewToken::new_with_auth_context(
            &oauth_user,
            crate::jwt::TokenType::TransportV2Access,
            &app_state,
            &oauth_ctx,
        )
        .unwrap()
        .token;
        let (oauth_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({ "current_password": "irrelevant", "label": "Key" }),
                SessionId::from_bytes([0x51; 16]),
                Some(&oauth_token),
            ),
        )
        .await;
        assert_eq!(oauth_st, StatusCode::BAD_REQUEST);

        // 2. Hybrid account (password user with a user_oauth_connections row) is rejected.
        let hybrid_email = format!("passkey-hybrid-{marker}@example.com");
        let hybrid_pw = test_credential("passkey-hybrid");
        let hybrid_user = app_state
            .register_user(RegisterCredentials {
                name: Some("Hybrid".to_owned()),
                email: Some(hybrid_email.clone()),
                password: hybrid_pw.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let google = app_state
            .db
            .get_oauth_provider_by_name("google")
            .unwrap()
            .unwrap();
        app_state
            .db
            .create_user_oauth_connection(NewUserOAuthConnection {
                user_id: hybrid_user.uuid,
                provider_id: google.id,
                provider_user_id: format!("hybrid-sub-{marker}"),
                access_token_enc: Vec::new(),
                refresh_token_enc: None,
                expires_at: None,
            })
            .unwrap();
        let hybrid_auth = app_state
            .authenticate_user(Some(hybrid_email), None, hybrid_pw.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let hybrid_token = NewToken::new_with_auth_context(
            &hybrid_user,
            crate::jwt::TokenType::TransportV2Access,
            &app_state,
            &hybrid_auth.auth_context,
        )
        .unwrap()
        .token;
        let (hybrid_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({ "current_password": hybrid_pw, "label": "Key" }),
                SessionId::from_bytes([0x52; 16]),
                Some(&hybrid_token),
            ),
        )
        .await;
        assert_eq!(hybrid_st, StatusCode::BAD_REQUEST);

        // 3. Guest account is rejected.
        let guest_pw = test_credential("passkey-guest");
        let guest_user = app_state
            .register_user(RegisterCredentials {
                name: None,
                email: None,
                password: guest_pw.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let guest_auth = app_state
            .authenticate_user(None, Some(guest_user.uuid), guest_pw.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let guest_token = NewToken::new_with_auth_context(
            &guest_user,
            crate::jwt::TokenType::TransportV2Access,
            &app_state,
            &guest_auth.auth_context,
        )
        .unwrap()
        .token;
        let (guest_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({ "current_password": guest_pw, "label": "Key" }),
                SessionId::from_bytes([0x53; 16]),
                Some(&guest_token),
            ),
        )
        .await;
        assert_eq!(guest_st, StatusCode::BAD_REQUEST);

        // 4. Managed work host token is rejected by user-only validate_jwt
        // (never mounted in host_safe_router).
        let host_pub_hex = hex::encode(
            ed25519_dalek::SigningKey::from_bytes(&[0x77u8; 32])
                .verifying_key()
                .as_bytes(),
        );
        let host_token = NewToken::new_for_managed_host(
            &hybrid_user,
            TRANSPORT_V2_MANAGED_HOST_ACCESS,
            Uuid::new_v4(),
            Uuid::new_v4(),
            HostProofAlgorithm::Ed25519,
            &host_pub_hex,
            Utc::now() + chrono::Duration::minutes(10),
            &app_state,
        )
        .unwrap()
        .token;
        let (host_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({ "current_password": hybrid_pw, "label": "Key" }),
                SessionId::from_bytes([0x54; 16]),
                Some(&host_token),
            ),
        )
        .await;
        assert_eq!(host_st, StatusCode::UNAUTHORIZED);

        // 5. Account that already has a passkey is rejected from 1st-passkey
        // enrollment until ticket 004 adds step-up.
        let enrolled_email = format!("passkey-second-{marker}@example.com");
        let enrolled_pw = test_credential("passkey-second");
        let enrolled_user = app_state
            .register_user(RegisterCredentials {
                name: Some("Second Passkey".to_owned()),
                email: Some(enrolled_email.clone()),
                password: enrolled_pw.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let enrolled_auth = app_state
            .authenticate_user(
                Some(enrolled_email),
                None,
                enrolled_pw.to_owned(),
                project.id,
            )
            .await
            .unwrap()
            .unwrap();
        let enrolled_token = NewToken::new_with_auth_context(
            &enrolled_user,
            crate::jwt::TokenType::TransportV2Access,
            &app_state,
            &enrolled_auth.auth_context,
        )
        .unwrap()
        .token;
        let second_auth =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let enrolled_resp = enroll_first_passkey(
            &app,
            &enrolled_token,
            enrolled_pw,
            "First Key",
            SessionId::from_bytes([0x55; 16]),
            &second_auth,
        )
        .await;
        let passkey_token = enrolled_resp["access_token"].as_str().unwrap();
        let (second_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({ "current_password": enrolled_pw, "label": "Second Key" }),
                SessionId::from_bytes([0x56; 16]),
                Some(passkey_token),
            ),
        )
        .await;
        assert_eq!(second_st, StatusCode::BAD_REQUEST);

        let _ = app_state.db.delete_user(&oauth_user);
        let _ = app_state.db.delete_user(&hybrid_user);
        let _ = app_state.db.delete_user(&guest_user);
        let _ = app_state.db.delete_user(&enrolled_user);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_passkey_001_down_migration_guard_refuses_rollback_with_passkey_or_wrap() {
        let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
            eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
            return;
        };

        let app_state = build_local_test_app_state(database_url).await;
        let project = first_active_project(&app_state);
        let down_sql = include_str!("../migrations/2026-12-21-120000_passkey_2fa_core/down.sql");
        let user = app_state
            .db
            .create_user(NewUser::new(
                Some(format!("down-guard-{}@example.com", Uuid::new_v4())),
                None,
                project.id,
            ))
            .unwrap();

        let conn = &mut app_state.db.get_pool().get().unwrap();

        // Roll back inside an outer transaction so the test database schema is
        // never altered even if the guard ever broke.
        let _: Result<(), diesel::result::Error> = conn.transaction(|conn| {
            diesel::insert_into(user_passkeys::table)
                .values(new_test_passkey(user.uuid, project.id, "down-guard-row"))
                .execute(conn)?;

            let err = conn
                .transaction::<(), diesel::result::Error, _>(|sp| {
                    sp.batch_execute(down_sql)?;
                    Ok(())
                })
                .expect_err("down.sql must refuse rollback when user_passkeys has rows");
            assert!(
                err.to_string().contains("user_passkeys contains rows"),
                "unexpected down.sql error: {err}"
            );

            diesel::delete(user_passkeys::table.filter(user_passkeys::user_id.eq(user.uuid)))
                .execute(conn)?;

            diesel::insert_into(user_seed_wrappings::table)
                .values(NewUserSeedWrapping::new(
                    user.uuid,
                    CredentialKind::PasswordPasskey.as_str(),
                    vec![0x99; 32],
                    SEED_WRAP_VERSION_V1,
                    vec![0xAA; 64],
                ))
                .execute(conn)?;

            let err = conn
                .transaction::<(), diesel::result::Error, _>(|sp| {
                    sp.batch_execute(down_sql)?;
                    Ok(())
                })
                .expect_err("down.sql must refuse rollback when password_passkey wraps exist");
            assert!(
                err.to_string()
                    .contains("password_passkey seed wraps exist"),
                "unexpected down.sql error: {err}"
            );

            Err(diesel::result::Error::RollbackTransaction)
        });

        let _ = app_state.db.delete_user(&user);
    }

    async fn complete_passkey_step_up(
        app: &axum::Router,
        access_token: &str,
        password: &str,
        action: &str,
        session_id: SessionId,
        user_id: Uuid,
        authenticator: &mut SoftwareAuthenticator,
    ) -> Value {
        let (start_status, _, start_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/step-up/start",
                json!({
                    "action": action,
                    "current_password": password,
                }),
                session_id,
                Some(access_token),
            ),
        )
        .await;
        assert_eq!(
            start_status,
            StatusCode::OK,
            "step-up start response: {start_body}"
        );

        let challenge_id = start_body["challenge_id"].as_str().unwrap();
        let challenge_b64 = start_body["public_key_options"]["challenge"]
            .as_str()
            .unwrap();
        authenticator.sign_count += 1;
        let assertion_json =
            authenticator.assertion_response_json(challenge_b64, Some(user_id.as_bytes()));

        let (finish_status, _, finish_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/step-up/finish",
                json!({
                    "challenge_id": challenge_id,
                    "credential": assertion_json,
                }),
                session_id,
                Some(access_token),
            ),
        )
        .await;
        assert_eq!(
            finish_status,
            StatusCode::OK,
            "step-up finish response: {finish_body}"
        );
        finish_body
    }

    #[allow(clippy::too_many_arguments)]
    async fn enroll_additional_passkey(
        app: &axum::Router,
        access_token: &str,
        password: &str,
        label: &str,
        session_id: SessionId,
        user_id: Uuid,
        step_up_authenticator: &mut SoftwareAuthenticator,
        new_authenticator: &SoftwareAuthenticator,
    ) -> Value {
        let step_up = complete_passkey_step_up(
            app,
            access_token,
            password,
            "register_passkey",
            session_id,
            user_id,
            step_up_authenticator,
        )
        .await;
        let (start_status, _, start_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({
                    "step_up_token": step_up["step_up_token"].as_str().unwrap(),
                    "label": label,
                }),
                session_id,
                Some(access_token),
            ),
        )
        .await;
        assert_eq!(
            start_status,
            StatusCode::OK,
            "additional register start: {start_body}"
        );
        let reg_cred = new_authenticator.registration_response_json(
            start_body["public_key_options"]["challenge"]
                .as_str()
                .unwrap(),
        );
        let (finish_status, _, finish_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/finish",
                json!({
                    "challenge_id": start_body["challenge_id"].as_str().unwrap(),
                    "credential": reg_cred,
                }),
                session_id,
                Some(access_token),
            ),
        )
        .await;
        assert_eq!(
            finish_status,
            StatusCode::OK,
            "additional register finish: {finish_body}"
        );
        finish_body
    }

    async fn login_with_passkey(
        app: &axum::Router,
        email: &str,
        password: &str,
        client_id: Uuid,
        session_id: SessionId,
        user_id: Uuid,
        authenticator: &mut SoftwareAuthenticator,
    ) -> Value {
        let (step1_status, _, step1_body) = send_json(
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
        assert_eq!(step1_status, StatusCode::OK, "login/v2: {step1_body}");
        assert_eq!(step1_body["status"], "passkey_required");

        authenticator.sign_count += 1;
        let assertion = authenticator.assertion_response_json(
            step1_body["public_key_options"]["challenge"]
                .as_str()
                .unwrap(),
            Some(user_id.as_bytes()),
        );
        let (step2_status, _, step2_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login/v2/passkey/finish",
                json!({
                    "challenge_id": step1_body["challenge_id"].as_str().unwrap(),
                    "credential": assertion,
                }),
                session_id,
                None,
            ),
        )
        .await;
        assert_eq!(
            step2_status,
            StatusCode::OK,
            "login/v2/passkey/finish: {step2_body}"
        );
        step2_body
    }

    fn insert_test_managed_host_session(app_state: &AppState, user: &User, seed_byte: u8) -> Uuid {
        let host_sid = Uuid::new_v4();
        let host_key_hex = hex::encode(
            ed25519_dalek::SigningKey::from_bytes(&[seed_byte; 32])
                .verifying_key()
                .as_bytes(),
        );
        let now = Utc::now().timestamp();
        let host_record = new_managed_host_session_record(
            host_sid,
            user.uuid,
            user.project_id,
            app_state.app_mode.to_string(),
            HostProofAlgorithm::Ed25519,
            host_key_hex,
            Uuid::new_v4(),
            Some("Work Host".to_owned()),
            now,
        );
        let host_binding = SessionBinding {
            session_id: host_sid,
            user_id: user.uuid,
            project_id: user.project_id,
            deployment: &app_state.app_mode.to_string(),
            category: SessionCategory::ManagedWorkHost,
        };
        let host_ct = host_binding
            .seal(&app_state.enclave_key, &host_record)
            .unwrap();
        let host_row = NewAuthSessionRow::from_sealed(&host_record, host_ct).unwrap();
        let conn = &mut app_state.db.get_pool().get().unwrap();
        diesel::insert_into(crate::models::schema::auth_sessions::table)
            .values(&host_row)
            .execute(conn)
            .unwrap();
        host_sid
    }

    fn read_session_record(
        app_state: &AppState,
        user: &User,
        session_id: Uuid,
        category: SessionCategory,
    ) -> crate::auth_sessions::AuthSessionRecord {
        let deployment = app_state.app_mode.to_string();
        let conn = &mut app_state.db.get_pool().get().unwrap();
        let row = AuthSessionRow::get(conn, session_id).unwrap().unwrap();
        let binding = SessionBinding {
            session_id,
            user_id: user.uuid,
            project_id: user.project_id,
            deployment: &deployment,
            category,
        };
        binding
            .open(&app_state.enclave_key, &row.ciphertext)
            .unwrap()
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_passkey_step_up_token_rejects_replay_wrong_action_wrong_session_wrong_user_and_password_change(
    ) {
        let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
            eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
            return;
        };

        let app_state = Arc::new(build_local_test_app_state(database_url).await);
        let project = first_active_project(&app_state);
        let app = crate::application_routes(app_state.clone());
        let marker = Uuid::new_v4();

        // Register Alice and enroll her first passkey.
        let alice_email = format!("stepup-alice-{marker}@example.com");
        let alice_pw = test_credential("stepup-alice");
        let alice = app_state
            .register_user(RegisterCredentials {
                name: Some("Alice".to_owned()),
                email: Some(alice_email.clone()),
                password: alice_pw.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let alice_auth = app_state
            .authenticate_user(Some(alice_email), None, alice_pw.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let alice_initial_token = NewToken::new_with_auth_context(
            &alice,
            crate::jwt::TokenType::TransportV2Access,
            &app_state,
            &alice_auth.auth_context,
        )
        .unwrap()
        .token;

        let mut alice_key =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let alice_enrolled = enroll_first_passkey(
            &app,
            &alice_initial_token,
            alice_pw,
            "Alice Key",
            SessionId::from_bytes([0x61; 16]),
            &alice_key,
        )
        .await;
        let alice_pk_id =
            Uuid::parse_str(alice_enrolled["passkey"]["id"].as_str().unwrap()).unwrap();
        let alice_token = alice_enrolled["access_token"].as_str().unwrap().to_owned();

        // Register Bob and enroll his first passkey for cross-user binding checks.
        let bob_email = format!("stepup-bob-{marker}@example.com");
        let bob_pw = test_credential("stepup-bob");
        let bob = app_state
            .register_user(RegisterCredentials {
                name: Some("Bob".to_owned()),
                email: Some(bob_email.clone()),
                password: bob_pw.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let bob_auth = app_state
            .authenticate_user(Some(bob_email), None, bob_pw.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let bob_initial_token = NewToken::new_with_auth_context(
            &bob,
            crate::jwt::TokenType::TransportV2Access,
            &app_state,
            &bob_auth.auth_context,
        )
        .unwrap()
        .token;
        let bob_key =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let bob_enrolled = enroll_first_passkey(
            &app,
            &bob_initial_token,
            bob_pw,
            "Bob Key",
            SessionId::from_bytes([0x62; 16]),
            &bob_key,
        )
        .await;
        let bob_token = bob_enrolled["access_token"].as_str().unwrap().to_owned();

        // Wrong password on step-up start returns 401.
        let session_a = SessionId::from_bytes([0x63; 16]);
        let session_b = SessionId::from_bytes([0x64; 16]);
        let (wrong_pw_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/step-up/start",
                json!({ "action": "register_passkey", "current_password": "wrong-password" }),
                session_a,
                Some(&alice_token),
            ),
        )
        .await;
        assert_eq!(wrong_pw_st, StatusCode::UNAUTHORIZED);

        // Start step-up on session A; wrong session B on finish is rejected without
        // consuming the challenge.
        let (start_st, _, start_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/step-up/start",
                json!({ "action": "register_passkey", "current_password": alice_pw }),
                session_a,
                Some(&alice_token),
            ),
        )
        .await;
        assert_eq!(start_st, StatusCode::OK);
        let challenge_id = start_body["challenge_id"].as_str().unwrap().to_owned();
        let challenge_b64 = start_body["public_key_options"]["challenge"]
            .as_str()
            .unwrap()
            .to_owned();
        alice_key.sign_count = 4;
        alice_key.backup_state = true;
        let assertion =
            alice_key.assertion_response_json(&challenge_b64, Some(alice.uuid.as_bytes()));

        let (wrong_sess_finish_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/step-up/finish",
                json!({ "challenge_id": challenge_id, "credential": assertion }),
                session_b,
                Some(&alice_token),
            ),
        )
        .await;
        assert_eq!(wrong_sess_finish_st, StatusCode::BAD_REQUEST);

        // Finish succeeds on session A and updates passkey metadata.
        let (finish_st, _, finish_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/step-up/finish",
                json!({ "challenge_id": challenge_id, "credential": assertion }),
                session_a,
                Some(&alice_token),
            ),
        )
        .await;
        assert_eq!(finish_st, StatusCode::OK, "finish: {finish_body}");
        assert_eq!(finish_body["action"], "register_passkey");
        assert_eq!(finish_body["passkey_id"], alice_pk_id.to_string());
        assert_eq!(finish_body["expires_in_seconds"], 120);
        let step_up_token = finish_body["step_up_token"].as_str().unwrap().to_owned();

        let updated_pk = app_state
            .db
            .get_user_passkey_by_id(alice.uuid, alice_pk_id)
            .unwrap()
            .unwrap();
        assert_eq!(updated_pk.sign_count, 4);
        assert!(updated_pk.backup_state);
        assert!(updated_pk.last_used_at.is_some());

        // Wrong action: using register_passkey token on DELETE fails with 401.
        let (wrong_action_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "DELETE",
                &format!("/protected/passkeys/{alice_pk_id}"),
                json!({ "step_up_token": step_up_token }),
                session_a,
                Some(&alice_token),
            ),
        )
        .await;
        assert_eq!(wrong_action_st, StatusCode::UNAUTHORIZED);

        // Wrong TransportSession: fails with 401.
        let (wrong_sess_use_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({ "step_up_token": step_up_token, "label": "Second Key" }),
                session_b,
                Some(&alice_token),
            ),
        )
        .await;
        assert_eq!(wrong_sess_use_st, StatusCode::UNAUTHORIZED);

        // Wrong user (Bob presenting Alice's token on the same session): fails with 401.
        let (wrong_user_use_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({ "step_up_token": step_up_token, "label": "Stolen Token" }),
                session_a,
                Some(&bob_token),
            ),
        )
        .await;
        assert_eq!(wrong_user_use_st, StatusCode::UNAUTHORIZED);

        // Valid owner consumes the single-use token; replay is rejected.
        let (valid_use_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({ "step_up_token": step_up_token, "label": "Second Key" }),
                session_a,
                Some(&alice_token),
            ),
        )
        .await;
        assert_eq!(valid_use_st, StatusCode::OK);

        let (replay_use_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({ "step_up_token": step_up_token, "label": "Replay Key" }),
                session_a,
                Some(&alice_token),
            ),
        )
        .await;
        assert_eq!(replay_use_st, StatusCode::UNAUTHORIZED);

        // Managed work host tokens are rejected on every passkey CRUD / step-up route.
        let host_pub_hex = hex::encode(
            ed25519_dalek::SigningKey::from_bytes(&[0x78u8; 32])
                .verifying_key()
                .as_bytes(),
        );
        let host_token = NewToken::new_for_managed_host(
            &alice,
            TRANSPORT_V2_MANAGED_HOST_ACCESS,
            Uuid::new_v4(),
            Uuid::new_v4(),
            HostProofAlgorithm::Ed25519,
            &host_pub_hex,
            Utc::now() + chrono::Duration::minutes(10),
            &app_state,
        )
        .unwrap()
        .token;
        for (method, path, body) in [
            ("GET", "/protected/passkeys".to_owned(), json!({})),
            (
                "POST",
                "/protected/passkeys/step-up/start".to_owned(),
                json!({ "action": "delete_passkey", "current_password": alice_pw }),
            ),
            (
                "PATCH",
                format!("/protected/passkeys/{alice_pk_id}"),
                json!({ "label": "Host Rename" }),
            ),
            (
                "DELETE",
                format!("/protected/passkeys/{alice_pk_id}"),
                json!({ "step_up_token": "anything" }),
            ),
        ] {
            let (host_st, _, _) = send_json(
                app.clone(),
                v2_request(method, &path, body, session_b, Some(&host_token)),
            )
            .await;
            assert_eq!(
                host_st,
                StatusCode::UNAUTHORIZED,
                "managed_work_host must be rejected on {method} {path}"
            );
        }

        // CAS rejection after users.password_enc changes.
        let delete_step_up = complete_passkey_step_up(
            &app,
            &alice_token,
            alice_pw,
            "delete_passkey",
            session_a,
            alice.uuid,
            &mut alice_key,
        )
        .await;
        let delete_token = delete_step_up["step_up_token"].as_str().unwrap();

        {
            use crate::models::schema::users;
            let conn = &mut app_state.db.get_pool().get().unwrap();
            let mut mutated_pw_enc = alice.password_enc.clone().unwrap();
            mutated_pw_enc[0] ^= 0xFF;
            diesel::update(users::table.filter(users::uuid.eq(alice.uuid)))
                .set(users::password_enc.eq(Some(mutated_pw_enc)))
                .execute(conn)
                .unwrap();
        }

        let (cas_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "DELETE",
                &format!("/protected/passkeys/{alice_pk_id}"),
                json!({ "step_up_token": delete_token }),
                session_a,
                Some(&alice_token),
            ),
        )
        .await;
        assert_eq!(cas_st, StatusCode::CONFLICT);
        assert_eq!(
            app_state
                .db
                .count_user_passkeys_for_user(alice.uuid)
                .unwrap(),
            1
        );

        let _ = app_state.db.delete_user(&alice);
        let _ = app_state.db.delete_user(&bob);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_passkey_additional_enrollment_excludes_existing_keeps_sessions_and_caps_at_16() {
        let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
            eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
            return;
        };

        let app_state = Arc::new(build_local_test_app_state(database_url).await);
        let project = first_active_project(&app_state);
        let app = crate::application_routes(app_state.clone());
        let marker = Uuid::new_v4();
        let email = format!("passkey-multi-{marker}@example.com");
        let password = test_credential("passkey-multi");

        let user = app_state
            .register_user(RegisterCredentials {
                name: Some("Multi Key Tester".to_owned()),
                email: Some(email.clone()),
                password: password.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let initial_auth = app_state
            .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let original_seed = app_state
            .decrypt_seed_for_auth_context(&user, &initial_auth.auth_context)
            .unwrap();
        let initial_token = NewToken::new_with_auth_context(
            &user,
            crate::jwt::TokenType::TransportV2Access,
            &app_state,
            &initial_auth.auth_context,
        )
        .unwrap()
        .token;

        let mut key1 =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let first_resp = enroll_first_passkey(
            &app,
            &initial_token,
            password,
            "Key 1",
            SessionId::from_bytes([0x71; 16]),
            &key1,
        )
        .await;
        let passkey_token = first_resp["access_token"].as_str().unwrap().to_owned();
        let (first_claims, _) =
            validate_token_with_iat(&passkey_token, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
        let first_sid = Uuid::parse_str(first_claims.session_id.as_deref().unwrap()).unwrap();
        let host_sid = insert_test_managed_host_session(&app_state, &user, 0x55);

        // Step up and enroll 2nd passkey (ES384).
        let session2 = SessionId::from_bytes([0x72; 16]);
        let step_up2 = complete_passkey_step_up(
            &app,
            &passkey_token,
            password,
            "register_passkey",
            session2,
            user.uuid,
            &mut key1,
        )
        .await;
        let (start2_st, _, start2_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({
                    "step_up_token": step_up2["step_up_token"].as_str().unwrap(),
                    "label": "Key 2 Backup",
                }),
                session2,
                Some(&passkey_token),
            ),
        )
        .await;
        assert_eq!(start2_st, StatusCode::OK, "start2: {start2_body}");

        let excluded2: Vec<&str> = start2_body["public_key_options"]["excludeCredentials"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert_eq!(excluded2, vec![URL_SAFE_NO_PAD.encode(&key1.credential_id)]);

        let mut key2 =
            SoftwareAuthenticator::new(SoftwareCurve::P384, "localhost", "http://localhost:5173");
        let reg2_cred = key2.registration_response_json(
            start2_body["public_key_options"]["challenge"]
                .as_str()
                .unwrap(),
        );
        let (finish2_st, _, finish2_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/finish",
                json!({
                    "challenge_id": start2_body["challenge_id"].as_str().unwrap(),
                    "credential": reg2_cred,
                }),
                session2,
                Some(&passkey_token),
            ),
        )
        .await;
        assert_eq!(finish2_st, StatusCode::OK, "finish2: {finish2_body}");
        assert_eq!(finish2_body["passkey"]["label"], "Key 2 Backup");
        assert_eq!(finish2_body["passkey"]["cose_alg"], "es384");
        assert!(finish2_body.get("access_token").is_none());
        assert!(finish2_body.get("refresh_token").is_none());

        // Existing user session and managed_work_host session stay active.
        assert!(
            read_session_record(&app_state, &user, first_sid, SessionCategory::User)
                .revoked_at
                .is_none()
        );
        assert!(read_session_record(
            &app_state,
            &user,
            host_sid,
            SessionCategory::ManagedWorkHost
        )
        .revoked_at
        .is_none());

        // Both key 1 and key 2 can sign in via /login/v2 and open the exact same seed.
        let reloaded_user = app_state.db.get_user_by_uuid(user.uuid).unwrap();
        let login2 = login_with_passkey(
            &app,
            &email,
            password,
            project.client_id,
            SessionId::from_bytes([0x73; 16]),
            user.uuid,
            &mut key2,
        )
        .await;
        let (login2_claims, _) = validate_token_with_iat(
            login2["access_token"].as_str().unwrap(),
            &app_state,
            TRANSPORT_V2_USER_ACCESS,
        )
        .unwrap();
        let login2_ctx = AuthContext::from_claims(&login2_claims).unwrap();
        assert_eq!(
            app_state
                .decrypt_seed_for_auth_context(&reloaded_user, &login2_ctx)
                .unwrap(),
            original_seed
        );

        // Start a 3rd registration to confirm excludeCredentials lists ALL existing keys.
        let session3 = SessionId::from_bytes([0x74; 16]);
        let step_up3 = complete_passkey_step_up(
            &app,
            &passkey_token,
            password,
            "register_passkey",
            session3,
            user.uuid,
            &mut key2,
        )
        .await;
        let (start3_st, _, start3_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({
                    "step_up_token": step_up3["step_up_token"].as_str().unwrap(),
                    "label": "Key 3",
                }),
                session3,
                Some(&passkey_token),
            ),
        )
        .await;
        assert_eq!(start3_st, StatusCode::OK);
        let excluded3: std::collections::HashSet<&str> = start3_body["public_key_options"]
            ["excludeCredentials"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert_eq!(excluded3.len(), 2);
        assert!(excluded3.contains(URL_SAFE_NO_PAD.encode(&key1.credential_id).as_str()));
        assert!(excluded3.contains(URL_SAFE_NO_PAD.encode(&key2.credential_id).as_str()));

        // Fill remaining slots 3..=16 via the real atomic DB path so we hit the 16-passkey cap.
        let pw_snapshot = app_state
            .verify_user_password(&reloaded_user, password.to_owned())
            .await
            .unwrap()
            .unwrap();
        let (login_identifier_kind, normalized_login_identifier) =
            AppState::password_login_identifier_for_user(&reloaded_user);
        for slot in 3..=16 {
            let synth = SoftwareAuthenticator::new(
                SoftwareCurve::P256,
                "localhost",
                "http://localhost:5173",
            );
            let canonical_pk = canonical_public_key_bytes(&synth.expected_cose_key()).unwrap();
            let facts = PasswordPasskeyFacts {
                login_identifier_kind,
                normalized_login_identifier: &normalized_login_identifier,
                decrypted_password_verifier: &pw_snapshot.verifier,
                rp_id: "localhost",
                credential_id: &synth.credential_id,
                canonical_public_key: &canonical_pk,
            };
            let wrapping = crate::seed_wrapping::new_password_passkey_seed_wrapping(
                &app_state.enclave_key,
                &reloaded_user,
                &facts,
                &original_seed,
            )
            .unwrap();
            let new_pk = NewUserPasskey {
                id: Uuid::new_v4(),
                project_id: reloaded_user.project_id,
                user_id: reloaded_user.uuid,
                rp_id: "localhost".to_owned(),
                credential_id: synth.credential_id,
                cose_alg: "es256".to_owned(),
                public_key_data: canonical_pk,
                sign_count: 0,
                transports: Vec::new(),
                backup_eligible: true,
                backup_state: false,
                label: format!("Key {slot}"),
            };
            app_state
                .db
                .enroll_additional_passkey_atomic(
                    reloaded_user.uuid,
                    reloaded_user.project_id,
                    &pw_snapshot.password_enc,
                    new_pk,
                    wrapping,
                    &app_state.enclave_key,
                )
                .unwrap();
        }
        assert_eq!(
            app_state
                .db
                .count_user_passkeys_for_user(user.uuid)
                .unwrap(),
            16
        );

        // Attempting a 17th passkey via HTTP is rejected with 409 Conflict.
        let session17 = SessionId::from_bytes([0x75; 16]);
        let step_up17 = complete_passkey_step_up(
            &app,
            &passkey_token,
            password,
            "register_passkey",
            session17,
            user.uuid,
            &mut key1,
        )
        .await;
        let (start17_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/protected/passkeys/register/start",
                json!({
                    "step_up_token": step_up17["step_up_token"].as_str().unwrap(),
                    "label": "Key 17",
                }),
                session17,
                Some(&passkey_token),
            ),
        )
        .await;
        assert_eq!(start17_st, StatusCode::CONFLICT);

        let _ = app_state.db.delete_user(&user);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_passkey_list_and_rename_enforce_safe_metadata_and_label_bounds() {
        let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
            eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
            return;
        };

        let app_state = Arc::new(build_local_test_app_state(database_url).await);
        let project = first_active_project(&app_state);
        let app = crate::application_routes(app_state.clone());
        let marker = Uuid::new_v4();
        let email = format!("passkey-list-rename-{marker}@example.com");
        let password = test_credential("passkey-list-rename");

        let user = app_state
            .register_user(RegisterCredentials {
                name: Some("List Rename Tester".to_owned()),
                email: Some(email.clone()),
                password: password.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let auth = app_state
            .authenticate_user(Some(email), None, password.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let initial_token = NewToken::new_with_auth_context(
            &user,
            crate::jwt::TokenType::TransportV2Access,
            &app_state,
            &auth.auth_context,
        )
        .unwrap()
        .token;

        let session = SessionId::from_bytes([0x81; 16]);

        // Non-2FA account gets an empty passkeys list.
        let (empty_st, _, empty_body) = send_json(
            app.clone(),
            v2_request(
                "GET",
                "/protected/passkeys",
                json!({}),
                session,
                Some(&initial_token),
            ),
        )
        .await;
        assert_eq!(empty_st, StatusCode::OK);
        assert_eq!(empty_body["passkeys"].as_array().unwrap().len(), 0);

        let key =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let enrolled = enroll_first_passkey(
            &app,
            &initial_token,
            password,
            "Initial Label",
            session,
            &key,
        )
        .await;
        let passkey_id = Uuid::parse_str(enrolled["passkey"]["id"].as_str().unwrap()).unwrap();
        let passkey_token = enrolled["access_token"].as_str().unwrap();

        // GET /protected/passkeys returns only the allowlisted safe metadata keys.
        let (list_st, _, list_body) = send_json(
            app.clone(),
            v2_request(
                "GET",
                "/protected/passkeys",
                json!({}),
                session,
                Some(passkey_token),
            ),
        )
        .await;
        assert_eq!(list_st, StatusCode::OK);
        let items = list_body["passkeys"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        let keys: std::collections::BTreeSet<&str> = items[0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let expected_keys: std::collections::BTreeSet<&str> = [
            "id",
            "label",
            "cose_alg",
            "created_at",
            "last_used_at",
            "backup_eligible",
            "backup_state",
            "transports",
        ]
        .into_iter()
        .collect();
        assert_eq!(keys, expected_keys);

        // Snapshot user_seed_wrappings before rename attempts.
        let wraps_before = app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(
                user.uuid,
                CredentialKind::PasswordPasskey.as_str(),
            )
            .unwrap();
        assert_eq!(wraps_before.len(), 1);

        // Empty, whitespace-only, and >64-char labels are rejected with 400.
        for bad_label in ["", "    ", &"x".repeat(65), &"🔑".repeat(65)] {
            let (bad_st, _, _) = send_json(
                app.clone(),
                v2_request(
                    "PATCH",
                    &format!("/protected/passkeys/{passkey_id}"),
                    json!({ "label": bad_label }),
                    session,
                    Some(passkey_token),
                ),
            )
            .await;
            assert_eq!(bad_st, StatusCode::BAD_REQUEST, "label={bad_label:?}");
        }

        // Unknown passkey ID returns 404.
        let (missing_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "PATCH",
                &format!("/protected/passkeys/{}", Uuid::new_v4()),
                json!({ "label": "Valid Name" }),
                session,
                Some(passkey_token),
            ),
        )
        .await;
        assert_eq!(missing_st, StatusCode::NOT_FOUND);

        // Valid rename trims whitespace and preserves user_seed_wrappings unchanged.
        let sixty_four_chars = "🔑".repeat(64);
        let (ok_st, _, ok_body) = send_json(
            app.clone(),
            v2_request(
                "PATCH",
                &format!("/protected/passkeys/{passkey_id}"),
                json!({ "label": format!("  {sixty_four_chars}  ") }),
                session,
                Some(passkey_token),
            ),
        )
        .await;
        assert_eq!(ok_st, StatusCode::OK, "rename: {ok_body}");
        assert_eq!(ok_body["passkey"]["label"], sixty_four_chars);

        let wraps_after = app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(
                user.uuid,
                CredentialKind::PasswordPasskey.as_str(),
            )
            .unwrap();
        assert_eq!(wraps_after.len(), 1);
        assert_eq!(wraps_after[0].id, wraps_before[0].id);
        assert_eq!(wraps_after[0].seed_enc, wraps_before[0].seed_enc);
        assert_eq!(
            wraps_after[0].credential_lookup_hash,
            wraps_before[0].credential_lookup_hash
        );
        assert_eq!(wraps_after[0].updated_at, wraps_before[0].updated_at);

        let _ = app_state.db.delete_user(&user);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_passkey_delete_selective_revocation_and_last_passkey_reseal() {
        let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
            eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
            return;
        };

        let app_state = Arc::new(build_local_test_app_state(database_url).await);
        let project = first_active_project(&app_state);
        let app = crate::application_routes(app_state.clone());
        let marker = Uuid::new_v4();
        let email = format!("passkey-delete-{marker}@example.com");
        let password = test_credential("passkey-delete");

        let user = app_state
            .register_user(RegisterCredentials {
                name: Some("Delete Tester".to_owned()),
                email: Some(email.clone()),
                password: password.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let initial_auth = app_state
            .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let original_seed = app_state
            .decrypt_seed_for_auth_context(&user, &initial_auth.auth_context)
            .unwrap();
        let initial_token = NewToken::new_with_auth_context(
            &user,
            crate::jwt::TokenType::TransportV2Access,
            &app_state,
            &initial_auth.auth_context,
        )
        .unwrap()
        .token;

        // Enroll key 1 (creates session sid_pk1_a).
        let mut key1 =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let enroll1 = enroll_first_passkey(
            &app,
            &initial_token,
            password,
            "Key 1",
            SessionId::from_bytes([0x91; 16]),
            &key1,
        )
        .await;
        let pk1_id = Uuid::parse_str(enroll1["passkey"]["id"].as_str().unwrap()).unwrap();
        let pk1_token_a = enroll1["access_token"].as_str().unwrap().to_owned();
        let (pk1_claims_a, _) =
            validate_token_with_iat(&pk1_token_a, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
        let sid_pk1_a = Uuid::parse_str(pk1_claims_a.session_id.as_deref().unwrap()).unwrap();

        // Create a second user session authenticated with key 1 (sid_pk1_b).
        let login_pk1_b = login_with_passkey(
            &app,
            &email,
            password,
            project.client_id,
            SessionId::from_bytes([0x92; 16]),
            user.uuid,
            &mut key1,
        )
        .await;
        let (pk1_claims_b, _) = validate_token_with_iat(
            login_pk1_b["access_token"].as_str().unwrap(),
            &app_state,
            TRANSPORT_V2_USER_ACCESS,
        )
        .unwrap();
        let sid_pk1_b = Uuid::parse_str(pk1_claims_b.session_id.as_deref().unwrap()).unwrap();

        // Create a managed_work_host session that must survive passkey deletions.
        let host_sid = insert_test_managed_host_session(&app_state, &user, 0x66);

        // Enroll key 2 and create a user session authenticated with key 2 (sid_pk2).
        let mut key2 =
            SoftwareAuthenticator::new(SoftwareCurve::P384, "localhost", "http://localhost:5173");
        let reg2_fin = enroll_additional_passkey(
            &app,
            &pk1_token_a,
            password,
            "Key 2",
            SessionId::from_bytes([0x93; 16]),
            user.uuid,
            &mut key1,
            &key2,
        )
        .await;
        let pk2_id = Uuid::parse_str(reg2_fin["passkey"]["id"].as_str().unwrap()).unwrap();

        let login_pk2 = login_with_passkey(
            &app,
            &email,
            password,
            project.client_id,
            SessionId::from_bytes([0x94; 16]),
            user.uuid,
            &mut key2,
        )
        .await;
        let pk2_token = login_pk2["access_token"].as_str().unwrap().to_owned();
        let (pk2_claims, _) =
            validate_token_with_iat(&pk2_token, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
        let sid_pk2 = Uuid::parse_str(pk2_claims.session_id.as_deref().unwrap()).unwrap();

        // A. Delete key 1 while authenticated on key 2: revokes only key 1's sessions,
        // keeps key 2's session and managed_work_host alive.
        let del1_session = SessionId::from_bytes([0x95; 16]);
        let del1_step_up = complete_passkey_step_up(
            &app,
            &pk2_token,
            password,
            "delete_passkey",
            del1_session,
            user.uuid,
            &mut key2,
        )
        .await;
        let (del1_st, _, del1_body) = send_json(
            app.clone(),
            v2_request(
                "DELETE",
                &format!("/protected/passkeys/{pk1_id}"),
                json!({ "step_up_token": del1_step_up["step_up_token"].as_str().unwrap() }),
                del1_session,
                Some(&pk2_token),
            ),
        )
        .await;
        assert_eq!(del1_st, StatusCode::OK, "del1: {del1_body}");
        assert_eq!(del1_body["deleted_id"], pk1_id.to_string());
        assert_eq!(del1_body["remaining_passkeys"], 1);
        assert_eq!(del1_body["revoked_sessions"], 2);
        assert!(del1_body.get("access_token").is_none());
        assert!(del1_body.get("refresh_token").is_none());

        // Exact passkey row + exact wrap removed; key 2 intact.
        let remaining = app_state.db.get_user_passkeys_for_user(user.uuid).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, pk2_id);
        assert_eq!(
            app_state
                .db
                .get_user_seed_wrappings_for_user_and_kind(
                    user.uuid,
                    CredentialKind::PasswordPasskey.as_str(),
                )
                .unwrap()
                .len(),
            1
        );

        // Both key 1 sessions are revoked with PasskeyRemoved; key 2 & host stay active.
        assert_eq!(
            read_session_record(&app_state, &user, sid_pk1_a, SessionCategory::User)
                .revocation_reason,
            Some(RevocationReason::PasskeyRemoved)
        );
        assert_eq!(
            read_session_record(&app_state, &user, sid_pk1_b, SessionCategory::User)
                .revocation_reason,
            Some(RevocationReason::PasskeyRemoved)
        );
        assert!(
            read_session_record(&app_state, &user, sid_pk2, SessionCategory::User)
                .revoked_at
                .is_none()
        );
        assert!(read_session_record(
            &app_state,
            &user,
            host_sid,
            SessionCategory::ManagedWorkHost
        )
        .revoked_at
        .is_none());

        // Key 1's access token is immediately rejected, while key 2's still works.
        let (pk1_dead_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "GET",
                "/protected/passkeys",
                json!({}),
                del1_session,
                Some(&pk1_token_a),
            ),
        )
        .await;
        assert_eq!(pk1_dead_st, StatusCode::UNAUTHORIZED);
        let (pk2_alive_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "GET",
                "/protected/passkeys",
                json!({}),
                del1_session,
                Some(&pk2_token),
            ),
        )
        .await;
        assert_eq!(pk2_alive_st, StatusCode::OK);

        // B. Enroll key 3, sign in with key 3, then have caller delete their OWN session's
        // passkey (key 3): caller is logged out while key 2 and managed_work_host stay alive.
        let mut key3 =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let reg3_fin = enroll_additional_passkey(
            &app,
            &pk2_token,
            password,
            "Key 3 Self-Delete",
            SessionId::from_bytes([0x96; 16]),
            user.uuid,
            &mut key2,
            &key3,
        )
        .await;
        let pk3_id = Uuid::parse_str(reg3_fin["passkey"]["id"].as_str().unwrap()).unwrap();

        let login_pk3 = login_with_passkey(
            &app,
            &email,
            password,
            project.client_id,
            SessionId::from_bytes([0x97; 16]),
            user.uuid,
            &mut key3,
        )
        .await;
        let pk3_token = login_pk3["access_token"].as_str().unwrap().to_owned();
        let (pk3_claims, _) =
            validate_token_with_iat(&pk3_token, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
        let sid_pk3 = Uuid::parse_str(pk3_claims.session_id.as_deref().unwrap()).unwrap();

        let del3_session = SessionId::from_bytes([0x98; 16]);
        let del3_step_up = complete_passkey_step_up(
            &app,
            &pk3_token,
            password,
            "delete_passkey",
            del3_session,
            user.uuid,
            &mut key3,
        )
        .await;
        let (del3_st, _, del3_body) = send_json(
            app.clone(),
            v2_request(
                "DELETE",
                &format!("/protected/passkeys/{pk3_id}"),
                json!({ "step_up_token": del3_step_up["step_up_token"].as_str().unwrap() }),
                del3_session,
                Some(&pk3_token),
            ),
        )
        .await;
        assert_eq!(del3_st, StatusCode::OK, "del3: {del3_body}");
        assert_eq!(del3_body["remaining_passkeys"], 1);
        assert_eq!(del3_body["revoked_sessions"], 1);
        assert_eq!(
            read_session_record(&app_state, &user, sid_pk3, SessionCategory::User)
                .revocation_reason,
            Some(RevocationReason::PasskeyRemoved)
        );
        let (pk3_dead_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "GET",
                "/protected/passkeys",
                json!({}),
                del3_session,
                Some(&pk3_token),
            ),
        )
        .await;
        assert_eq!(pk3_dead_st, StatusCode::UNAUTHORIZED);
        assert!(
            read_session_record(&app_state, &user, sid_pk2, SessionCategory::User)
                .revoked_at
                .is_none()
        );

        // C. Delete the last remaining passkey (key 2): atomically deletes final wrap,
        // re-seals standalone password wrap opening the exact original seed, revokes old
        // PasswordPasskey session, and returns fresh durable Password tokens.
        let del_last_session = SessionId::from_bytes([0x99; 16]);
        let del_last_step_up = complete_passkey_step_up(
            &app,
            &pk2_token,
            password,
            "delete_passkey",
            del_last_session,
            user.uuid,
            &mut key2,
        )
        .await;
        let (del_last_st, _, del_last_body) = send_json(
            app.clone(),
            v2_request(
                "DELETE",
                &format!("/protected/passkeys/{pk2_id}"),
                json!({ "step_up_token": del_last_step_up["step_up_token"].as_str().unwrap() }),
                del_last_session,
                Some(&pk2_token),
            ),
        )
        .await;
        assert_eq!(del_last_st, StatusCode::OK, "del_last: {del_last_body}");
        assert_eq!(del_last_body["deleted_id"], pk2_id.to_string());
        assert_eq!(del_last_body["remaining_passkeys"], 0);
        assert_eq!(del_last_body["revoked_sessions"], 1);
        let fresh_pw_access = del_last_body["access_token"].as_str().unwrap();
        let fresh_pw_refresh = del_last_body["refresh_token"].as_str().unwrap();
        assert!(!fresh_pw_refresh.is_empty());

        // Zero passkeys and zero composite wraps remain; 1 standalone password wrap exists.
        assert!(app_state
            .db
            .get_user_passkeys_for_user(user.uuid)
            .unwrap()
            .is_empty());
        assert!(app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(
                user.uuid,
                CredentialKind::PasswordPasskey.as_str(),
            )
            .unwrap()
            .is_empty());
        assert_eq!(
            app_state
                .db
                .get_user_seed_wrappings_for_user_and_kind(
                    user.uuid,
                    CredentialKind::Password.as_str(),
                )
                .unwrap()
                .len(),
            1
        );

        // Old PasswordPasskey session is revoked; managed_work_host stays alive.
        assert_eq!(
            read_session_record(&app_state, &user, sid_pk2, SessionCategory::User)
                .revocation_reason,
            Some(RevocationReason::PasskeyRemoved)
        );
        assert!(read_session_record(
            &app_state,
            &user,
            host_sid,
            SessionCategory::ManagedWorkHost
        )
        .revoked_at
        .is_none());

        // Fresh Password token is durable, has AuthMethod::Password, passkey_id=None,
        // and opens the exact original seed.
        let (pw_claims, _) =
            validate_token_with_iat(fresh_pw_access, &app_state, TRANSPORT_V2_USER_ACCESS).unwrap();
        let pw_ctx = AuthContext::from_claims(&pw_claims).unwrap();
        assert_eq!(pw_ctx.method, AuthMethod::Password);
        let reloaded_user = app_state.db.get_user_by_uuid(user.uuid).unwrap();
        assert_eq!(
            app_state
                .decrypt_seed_for_auth_context(&reloaded_user, &pw_ctx)
                .unwrap(),
            original_seed
        );
        let fresh_pw_sid = Uuid::parse_str(pw_claims.session_id.as_deref().unwrap()).unwrap();
        let fresh_pw_record =
            read_session_record(&app_state, &user, fresh_pw_sid, SessionCategory::User);
        assert!(fresh_pw_record.revoked_at.is_none());
        assert_eq!(fresh_pw_record.passkey_id, None);

        // /login/v2 now authenticates directly with password again (2FA disabled).
        let (pw_login_st, _, pw_login_body) = send_json(
            app.clone(),
            v2_request(
                "POST",
                "/login/v2",
                json!({
                    "email": email,
                    "password": password,
                    "client_id": project.client_id,
                }),
                SessionId::from_bytes([0x9A; 16]),
                None,
            ),
        )
        .await;
        assert_eq!(pw_login_st, StatusCode::OK);
        assert_eq!(pw_login_body["status"], "authenticated");

        let _ = app_state.db.delete_user(&user);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_passkey_delete_verifies_step_up_passkey_is_still_enrolled() {
        let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
            eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
            return;
        };

        let app_state = Arc::new(build_local_test_app_state(database_url).await);
        let project = first_active_project(&app_state);
        let app = crate::application_routes(app_state.clone());
        let marker = Uuid::new_v4();
        let email = format!("passkey-stepup-enrolled-{marker}@example.com");
        let password = test_credential("passkey-stepup-enrolled");

        let user = app_state
            .register_user(RegisterCredentials {
                name: Some("Step-Up Enrolled Tester".to_owned()),
                email: Some(email.clone()),
                password: password.to_owned(),
                client_id: project.client_id,
            })
            .await
            .unwrap();
        let initial_auth = app_state
            .authenticate_user(Some(email.clone()), None, password.to_owned(), project.id)
            .await
            .unwrap()
            .unwrap();
        let original_seed = app_state
            .decrypt_seed_for_auth_context(&user, &initial_auth.auth_context)
            .unwrap();
        let initial_token = NewToken::new_with_auth_context(
            &user,
            crate::jwt::TokenType::TransportV2Access,
            &app_state,
            &initial_auth.auth_context,
        )
        .unwrap()
        .token;

        // Enroll key A and key B.
        let mut key_a =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let enroll_a = enroll_first_passkey(
            &app,
            &initial_token,
            password,
            "Key A",
            SessionId::from_bytes([0xA1; 16]),
            &key_a,
        )
        .await;
        let pk_a_id = Uuid::parse_str(enroll_a["passkey"]["id"].as_str().unwrap()).unwrap();
        let token_a = enroll_a["access_token"].as_str().unwrap().to_owned();

        let key_b =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let enroll_b = enroll_additional_passkey(
            &app,
            &token_a,
            password,
            "Key B",
            SessionId::from_bytes([0xA2; 16]),
            user.uuid,
            &mut key_a,
            &key_b,
        )
        .await;
        let pk_b_id = Uuid::parse_str(enroll_b["passkey"]["id"].as_str().unwrap()).unwrap();

        // 1. A step-up token earned with key A deletes key B (cross-key delete succeeds).
        let del_b_session = SessionId::from_bytes([0xA3; 16]);
        let del_b_step_up = complete_passkey_step_up(
            &app,
            &token_a,
            password,
            "delete_passkey",
            del_b_session,
            user.uuid,
            &mut key_a,
        )
        .await;
        assert_eq!(del_b_step_up["passkey_id"], pk_a_id.to_string());
        let (del_b_st, _, del_b_body) = send_json(
            app.clone(),
            v2_request(
                "DELETE",
                &format!("/protected/passkeys/{pk_b_id}"),
                json!({ "step_up_token": del_b_step_up["step_up_token"].as_str().unwrap() }),
                del_b_session,
                Some(&token_a),
            ),
        )
        .await;
        assert_eq!(del_b_st, StatusCode::OK, "cross-key delete: {del_b_body}");
        assert_eq!(del_b_body["deleted_id"], pk_b_id.to_string());
        assert_eq!(del_b_body["remaining_passkeys"], 1);

        // Enroll key C and key D so we can test removing the step-up passkey
        // before both a multi-passkey delete and a last-passkey delete.
        let mut key_c =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let enroll_c = enroll_additional_passkey(
            &app,
            &token_a,
            password,
            "Key C",
            SessionId::from_bytes([0xA4; 16]),
            user.uuid,
            &mut key_a,
            &key_c,
        )
        .await;
        let pk_c_id = Uuid::parse_str(enroll_c["passkey"]["id"].as_str().unwrap()).unwrap();

        let mut key_d =
            SoftwareAuthenticator::new(SoftwareCurve::P256, "localhost", "http://localhost:5173");
        let enroll_d = enroll_additional_passkey(
            &app,
            &token_a,
            password,
            "Key D",
            SessionId::from_bytes([0xA5; 16]),
            user.uuid,
            &mut key_a,
            &key_d,
        )
        .await;
        let pk_d_id = Uuid::parse_str(enroll_d["passkey"]["id"].as_str().unwrap()).unwrap();

        let login_c = login_with_passkey(
            &app,
            &email,
            password,
            project.client_id,
            SessionId::from_bytes([0xA6; 16]),
            user.uuid,
            &mut key_c,
        )
        .await;
        let token_c = login_c["access_token"].as_str().unwrap().to_owned();

        let login_d = login_with_passkey(
            &app,
            &email,
            password,
            project.client_id,
            SessionId::from_bytes([0xA7; 16]),
            user.uuid,
            &mut key_d,
        )
        .await;
        let token_d = login_d["access_token"].as_str().unwrap().to_owned();

        // 2. Multi-passkey path: earn a delete_passkey token with key A, then remove
        // key A using key C. Presenting key A's stale token to delete key D fails
        // closed with 409 Conflict and deletes nothing.
        let stale_multi_session = SessionId::from_bytes([0xA8; 16]);
        let stale_from_a = complete_passkey_step_up(
            &app,
            &token_c,
            password,
            "delete_passkey",
            stale_multi_session,
            user.uuid,
            &mut key_a,
        )
        .await;
        assert_eq!(stale_from_a["passkey_id"], pk_a_id.to_string());

        let del_a_session = SessionId::from_bytes([0xA9; 16]);
        let del_a_step_up = complete_passkey_step_up(
            &app,
            &token_c,
            password,
            "delete_passkey",
            del_a_session,
            user.uuid,
            &mut key_c,
        )
        .await;
        let (del_a_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "DELETE",
                &format!("/protected/passkeys/{pk_a_id}"),
                json!({ "step_up_token": del_a_step_up["step_up_token"].as_str().unwrap() }),
                del_a_session,
                Some(&token_c),
            ),
        )
        .await;
        assert_eq!(del_a_st, StatusCode::OK);

        let (stale_multi_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "DELETE",
                &format!("/protected/passkeys/{pk_d_id}"),
                json!({ "step_up_token": stale_from_a["step_up_token"].as_str().unwrap() }),
                stale_multi_session,
                Some(&token_c),
            ),
        )
        .await;
        assert_eq!(stale_multi_st, StatusCode::CONFLICT);
        assert_eq!(
            app_state
                .db
                .count_user_passkeys_for_user(user.uuid)
                .unwrap(),
            2
        );
        assert_eq!(
            app_state
                .db
                .get_user_seed_wrappings_for_user_and_kind(
                    user.uuid,
                    CredentialKind::PasswordPasskey.as_str(),
                )
                .unwrap()
                .len(),
            2
        );

        // Also verify the in-transaction guard directly on delete_passkey_atomic
        // (simulating a concurrent removal between route pre-check and FOR UPDATE).
        let reloaded_user = app_state.db.get_user_by_uuid(user.uuid).unwrap();
        let pw_enc = reloaded_user.password_enc.as_deref().unwrap();
        let deployment = app_state.app_mode.to_string();
        let key_d_row = app_state
            .db
            .get_user_passkey_by_id(user.uuid, pk_d_id)
            .unwrap()
            .unwrap();
        let key_d_lookup = crate::seed_wrapping::passkey_credential_lookup_hash(
            &app_state.enclave_key,
            reloaded_user.project_id,
            reloaded_user.uuid,
            &key_d_row.rp_id,
            &key_d_row.credential_id,
        )
        .unwrap();
        let multi_tx_err = app_state
            .db
            .delete_passkey_atomic(
                reloaded_user.uuid,
                reloaded_user.project_id,
                pw_enc,
                pk_a_id,
                pk_d_id,
                key_d_lookup.as_bytes(),
                &deployment,
                &app_state.enclave_key,
                Utc::now().timestamp(),
            )
            .unwrap_err();
        assert!(matches!(
            multi_tx_err,
            crate::db::DBError::StaleCredentialState
        ));
        assert_eq!(
            app_state
                .db
                .count_user_passkeys_for_user(user.uuid)
                .unwrap(),
            2
        );

        // 3. Last-passkey path: earn a delete_passkey token with key C while C and D
        // exist, then remove key C using key D (leaving only D). Presenting key C's
        // stale token to delete the last passkey D fails closed and deletes nothing.
        let stale_last_session = SessionId::from_bytes([0xAA; 16]);
        let stale_from_c = complete_passkey_step_up(
            &app,
            &token_d,
            password,
            "delete_passkey",
            stale_last_session,
            user.uuid,
            &mut key_c,
        )
        .await;
        assert_eq!(stale_from_c["passkey_id"], pk_c_id.to_string());

        let del_c_session = SessionId::from_bytes([0xAB; 16]);
        let del_c_step_up = complete_passkey_step_up(
            &app,
            &token_d,
            password,
            "delete_passkey",
            del_c_session,
            user.uuid,
            &mut key_d,
        )
        .await;
        let (del_c_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "DELETE",
                &format!("/protected/passkeys/{pk_c_id}"),
                json!({ "step_up_token": del_c_step_up["step_up_token"].as_str().unwrap() }),
                del_c_session,
                Some(&token_d),
            ),
        )
        .await;
        assert_eq!(del_c_st, StatusCode::OK);

        let (stale_last_st, _, _) = send_json(
            app.clone(),
            v2_request(
                "DELETE",
                &format!("/protected/passkeys/{pk_d_id}"),
                json!({ "step_up_token": stale_from_c["step_up_token"].as_str().unwrap() }),
                stale_last_session,
                Some(&token_d),
            ),
        )
        .await;
        assert_eq!(stale_last_st, StatusCode::CONFLICT);
        assert_eq!(
            app_state
                .db
                .count_user_passkeys_for_user(user.uuid)
                .unwrap(),
            1
        );
        assert!(
            app_state
                .db
                .get_user_seed_wrappings_for_user_and_kind(
                    user.uuid,
                    CredentialKind::Password.as_str(),
                )
                .unwrap()
                .is_empty()
        );

        // Also verify the in-transaction guard directly on delete_last_passkey_atomic.
        let pw_snapshot = app_state
            .verify_user_password(&reloaded_user, password.to_owned())
            .await
            .unwrap()
            .unwrap();
        let new_pw_wrap = app_state
            .new_password_seed_wrapping_for_user(
                &reloaded_user,
                &pw_snapshot.verifier,
                &original_seed,
            )
            .unwrap();
        let new_pw_ctx = app_state
            .password_auth_context_for_user(&reloaded_user, &pw_snapshot.verifier)
            .unwrap();
        let prepared_session = crate::jwt::prepare_durable_user_session(
            &reloaded_user,
            &new_pw_ctx,
            &app_state,
            None,
            None,
        )
        .unwrap();
        let last_tx_err = app_state
            .db
            .delete_last_passkey_atomic(
                reloaded_user.uuid,
                reloaded_user.project_id,
                pw_enc,
                pk_c_id,
                pk_d_id,
                key_d_lookup.as_bytes(),
                new_pw_wrap,
                &prepared_session.row,
                &deployment,
                &app_state.enclave_key,
                prepared_session.approved_at,
            )
            .unwrap_err();
        assert!(matches!(
            last_tx_err,
            crate::db::DBError::StaleCredentialState
        ));
        assert_eq!(
            app_state
                .db
                .count_user_passkeys_for_user(user.uuid)
                .unwrap(),
            1
        );
        assert!(
            app_state
                .db
                .get_user_seed_wrappings_for_user_and_kind(
                    user.uuid,
                    CredentialKind::Password.as_str(),
                )
                .unwrap()
                .is_empty()
        );

        let _ = app_state.db.delete_user(&user);
    }
}
