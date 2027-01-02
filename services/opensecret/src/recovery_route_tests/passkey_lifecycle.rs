use super::*;
use crate::auth_sessions::{
    new_managed_host_session_record, AuthSessionRecord, HostProofAlgorithm,
    PasskeySessionAttribution, RevocationReason, SessionBinding, SessionCategory,
};
use crate::jwt::{issue_durable_user_tokens_with_passkey, validate_jwt};
use crate::models::{
    auth_sessions::{NewAuthSessionRow, UserSessionIssuanceGuard},
    schema::{auth_sessions, user_passkeys, user_seed_wrappings, users},
    user_passkeys::{NewUserPasskey, UserPasskey},
};
use crate::passkeys::{
    canonical_public_key_bytes, cose_algorithm_name,
    test_authenticator::{SoftwareAuthenticator, SoftwareCurve},
    StepUpAction, StepUpGrant,
};
use crate::seed_wrapping::{
    compute_password_passkey_auth_binding, new_password_passkey_seed_wrapping,
    passkey_credential_lookup_hash, SEED_WRAP_VERSION_V1,
};
use chrono::Utc;

const NEW_PASSWORD: &str = "updated-password-for-passkey-lifecycle";
const REQUEST_SESSION: [u8; 16] = [0xAA; 16];

struct PasskeyFixture {
    account: AuthenticatedFixture,
    seed: Zeroizing<Vec<u8>>,
    verifier: Zeroizing<String>,
    passkeys: [UserPasskey; 2],
    access_token: String,
    user_session: Uuid,
    managed_session: Uuid,
}

impl PasskeyFixture {
    async fn new(label: &str) -> Self {
        let account = authenticated_password_fixture(label).await;
        let app = &account.app_state;
        let user = &account.user;
        let seed = app
            .decrypt_seed_for_auth_context(user, &account.auth_context)
            .unwrap();
        let verifier = app
            .verify_user_password(user, account.password.to_string())
            .await
            .unwrap()
            .unwrap()
            .verifier;
        let passkeys = {
            let conn = &mut app.db.get_pool().get().unwrap();
            UserSeedWrapping::delete_for_user_and_kind(
                conn,
                user.uuid,
                CredentialKind::Password.as_str(),
            )
            .unwrap();
            ["Laptop", "Security key"].map(|label| {
                let authenticator = SoftwareAuthenticator::new(
                    SoftwareCurve::P256,
                    "localhost",
                    "http://localhost:3000",
                );
                let canonical_key =
                    canonical_public_key_bytes(&authenticator.expected_cose_key()).unwrap();
                let cose_alg = cose_algorithm_name(authenticator.expected_cose_key().type_)
                    .unwrap()
                    .to_owned();
                let passkey = NewUserPasskey {
                    id: Uuid::new_v4(),
                    user_id: user.uuid,
                    project_id: user.project_id,
                    rp_id: authenticator.rp_id,
                    credential_id: authenticator.credential_id,
                    // Stored exactly as the register route would: the
                    // lowercase algorithm name from the real producer, which
                    // credential_from_stored_passkey later compares against.
                    cose_alg,
                    public_key_data: canonical_key,
                    sign_count: 0,
                    transports: vec![],
                    backup_eligible: authenticator.backup_eligible,
                    backup_state: false,
                    label: label.to_owned(),
                }
                .insert_capped(conn)
                .unwrap();
                let (kind, identifier) = AppState::password_login_identifier_for_user(user);
                let facts = passkey.password_facts(kind, &identifier, &verifier);
                new_password_passkey_seed_wrapping(&TEST_ROOT_KEY, user, &facts, &seed)
                    .unwrap()
                    .insert(conn)
                    .unwrap();
                passkey
            })
        };
        let auth_context = passkey_context(user, &passkeys[0], &verifier);
        let pk0_lookup_hash = passkey_credential_lookup_hash(
            &TEST_ROOT_KEY,
            user.project_id,
            user.uuid,
            &passkeys[0].rp_id,
            &passkeys[0].credential_id,
        )
        .unwrap();
        let (user_session, token, _) = issue_durable_user_tokens_with_passkey(
            user,
            &auth_context,
            app,
            None,
            UserSessionIssuanceGuard::None,
            Some(PasskeySessionAttribution::new(
                passkeys[0].id,
                *pk0_lookup_hash.as_bytes(),
            )),
        )
        .unwrap();
        let managed_session = Uuid::new_v4();
        let deployment = app.app_mode.to_string();
        let host_key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]).verifying_key();
        let managed_record = new_managed_host_session_record(
            managed_session,
            user.uuid,
            user.project_id,
            deployment.clone(),
            HostProofAlgorithm::Ed25519,
            hex::encode(host_key.as_bytes()),
            Uuid::new_v4(),
            None,
            Utc::now().timestamp(),
        );
        let binding = SessionBinding {
            session_id: managed_session,
            user_id: user.uuid,
            project_id: user.project_id,
            deployment: &deployment,
            category: SessionCategory::ManagedWorkHost,
        };
        let sealed = binding.seal(&TEST_ROOT_KEY, &managed_record).unwrap();
        let row = NewAuthSessionRow::from_sealed(&managed_record, sealed).unwrap();
        diesel::insert_into(auth_sessions::table)
            .values(row)
            .execute(&mut app.db.get_pool().get().unwrap())
            .unwrap();
        Self {
            account,
            seed,
            verifier,
            passkeys,
            access_token: token.token,
            user_session,
            managed_session,
        }
    }

    fn grant(&self, action: StepUpAction, passkey_id: Uuid, session: [u8; 16]) -> String {
        let credential_lookup_hash = self
            .passkeys
            .iter()
            .find(|pk| pk.id == passkey_id)
            .map(|pk| {
                *passkey_credential_lookup_hash(
                    &TEST_ROOT_KEY,
                    self.account.user.project_id,
                    self.account.user.uuid,
                    &pk.rp_id,
                    &pk.credential_id,
                )
                .unwrap()
                .as_bytes()
            })
            .unwrap_or([0xEEu8; 32]);
        self.account
            .app_state
            .passkey_step_up_grants()
            .insert(
                SessionId::from_bytes(session),
                StepUpGrant {
                    user_id: self.account.user.uuid,
                    project_id: self.account.user.project_id,
                    caller_session_id: self.user_session,
                    action,
                    passkey_id,
                    credential_lookup_hash,
                    expected_email: self.account.user.email.clone(),
                    verified_password_verifier: self.verifier.clone(),
                    expected_password_enc: self.account.user.password_enc.clone().unwrap(),
                },
            )
            .unwrap()
    }

    async fn change_password(&self, grant: Option<&str>) -> axum::http::Response<Body> {
        let app = &self.account.app_state;
        let router = crate::web::protected_routes::router(app.clone()).route_layer(
            axum::middleware::from_fn_with_state(app.clone(), validate_jwt),
        );
        let body = match grant {
            Some(token) => json!({ "new_password": NEW_PASSWORD, "step_up_token": token }),
            None => {
                json!({ "new_password": NEW_PASSWORD, "current_password": self.account.password })
            }
        };
        let request = v2_request(
            "POST",
            "/protected/change_password",
            Some(body),
            Some(self.access_token.clone()),
        );
        send(router, request).await
    }

    async fn manage_recovery(
        &self,
        method: &'static str,
        path: &str,
        grant: Option<&str>,
    ) -> axum::http::Response<Body> {
        send(
            recovery_router(self.account.app_state.clone()),
            v2_request(
                method,
                path,
                Some(json!({ "step_up_token": grant })),
                Some(self.access_token.clone()),
            ),
        )
        .await
    }

    fn reset_proof(&self) -> (ResetProofFixture, PasswordResetRequest) {
        let app = &self.account.app_state;
        let project = first_active_project(app);
        let code = "PKLIFE01";
        let secret = "passkey-lifecycle-reset-fixture";
        let reset =
            insert_reset_request_fixture(app, &project, &self.account.user, code, secret, 24);
        (
            proof_fixture(&self.account.email, code, secret, project.client_id),
            reset,
        )
    }

    fn enroll_recovery(&self) -> RecoveryCode {
        let code = RecoveryCode {
            secret: Zeroizing::new([0x22; 32]),
        };
        let user = &self.account.user;
        let wrapping = new_recovery_seed_wrapping(&TEST_ROOT_KEY, user, &code, &self.seed).unwrap();
        self.account
            .app_state
            .db
            .create_user_seed_wrapping(wrapping)
            .unwrap();
        code
    }

    fn assert_revoked(&self, reason: RevocationReason) {
        let app = &self.account.app_state;
        let user = app.db.get_user_by_uuid(self.account.user.uuid).unwrap();
        assert!(user.legacy_tokens_revoked_before.is_some());
        for session_id in [self.user_session, self.managed_session] {
            let record = self.session_record(session_id);
            assert!(record.revoked_at.is_some());
            assert_eq!(record.revocation_reason, Some(reason));
        }
    }

    fn session_record(&self, session_id: Uuid) -> AuthSessionRecord {
        let app = &self.account.app_state;
        let row = app.db.get_auth_session(session_id).unwrap().unwrap();
        SessionBinding {
            session_id,
            user_id: self.account.user.uuid,
            project_id: self.account.user.project_id,
            deployment: &app.app_mode.to_string(),
            category: SessionCategory::from_str_strict(&row.category).unwrap(),
        }
        .open(&TEST_ROOT_KEY, &row.ciphertext)
        .unwrap()
    }

    async fn assert_passkeys_rewrapped(&self) {
        let app = &self.account.app_state;
        let user = app.db.get_user_by_uuid(self.account.user.uuid).unwrap();
        let new_verifier = app
            .verify_user_password(&user, NEW_PASSWORD.to_string())
            .await
            .unwrap()
            .unwrap()
            .verifier;
        let stored_keys = app.db.get_user_passkeys_for_user(user.uuid).unwrap();
        assert_eq!(stored_keys.len(), self.passkeys.len());
        for passkey in &self.passkeys {
            assert!(stored_keys.iter().any(|row| row.id == passkey.id));
            let old_context = passkey_context(&user, passkey, &self.verifier);
            assert!(app
                .decrypt_seed_for_auth_context(&user, &old_context)
                .is_err());
            let new_context = passkey_context(&user, passkey, &new_verifier);
            let seed = app
                .decrypt_seed_for_auth_context(&user, &new_context)
                .unwrap();
            assert_eq!(seed.as_slice(), self.seed.as_slice());
        }
        assert_no_wraps(app, user.uuid, CredentialKind::Password);
    }

    async fn assert_removal_email(
        &self,
        mail: ResetMailSink,
        proof: &ResetProofFixture,
        recovery: &RecoveryCode,
    ) {
        let html = mail
            .single_confirmation(&self.account, proof, NEW_PASSWORD)
            .await;
        assert!(html.contains("All passkeys were removed"));
        assert!(html.contains("all other sessions were signed out"));
        assert!(!html.contains(recovery.display().as_str()));
        for passkey in &self.passkeys {
            assert!(!html.contains(&passkey.label));
            assert!(!html.contains(&passkey.id.to_string()));
            assert!(!html.contains(&hex::encode(&passkey.credential_id)));
        }
    }

    fn cleanup(self) {
        self.account
            .app_state
            .db
            .delete_user(&self.account.user)
            .unwrap();
    }
}

fn passkey_context(
    user: &crate::models::users::User,
    passkey: &UserPasskey,
    verifier: &str,
) -> AuthContext {
    let (kind, identifier) = AppState::password_login_identifier_for_user(user);
    let facts = passkey.password_facts(kind, &identifier, verifier);
    let binding =
        compute_password_passkey_auth_binding(&TEST_ROOT_KEY, user.project_id, user.uuid, &facts)
            .unwrap();
    AuthContext::new(
        AuthMethod::PasswordPasskey,
        user.project_id,
        *binding.as_bytes(),
    )
}

/// Counts raw rows, so a malformed wrap the typed lookup would skip still
/// fails the check.
fn assert_no_wraps(app: &AppState, user_id: Uuid, kind: CredentialKind) {
    assert_eq!(
        app.db
            .count_user_seed_wrappings_for_user_and_kind(user_id, kind.as_str())
            .unwrap(),
        0
    );
}

fn recover_mode(code: &str) -> Value {
    json!({ "recover_passkeys": { "recovery_code": code } })
}

#[tokio::test]
#[ignore = "requires a disposable migrated recovery test database"]
async fn password_change_requires_step_up_and_issues_a_session_for_the_asserted_passkey() {
    let f = PasskeyFixture::new("pk-change").await;
    assert_eq!(
        f.change_password(None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let wrong_action = f.grant(
        StepUpAction::RecoveryEnroll,
        f.passkeys[1].id,
        REQUEST_SESSION,
    );
    assert_eq!(
        f.change_password(Some(&wrong_action)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let other_session = f.grant(StepUpAction::ChangePassword, f.passkeys[1].id, [0xBB; 16]);
    assert_eq!(
        f.change_password(Some(&other_session)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let removed_key = f.grant(
        StepUpAction::ChangePassword,
        Uuid::new_v4(),
        REQUEST_SESSION,
    );
    assert_eq!(
        f.change_password(Some(&removed_key)).await.status(),
        StatusCode::CONFLICT
    );
    let grant = f.grant(
        StepUpAction::ChangePassword,
        f.passkeys[1].id,
        REQUEST_SESSION,
    );
    let response = f.change_password(Some(&grant)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_json(response).await;
    assert!(body["refresh_token"].is_string());
    let claims = validate_token(
        body["access_token"].as_str().unwrap(),
        &f.account.app_state,
        TRANSPORT_V2_USER_ACCESS,
    )
    .unwrap();
    assert_eq!(
        AuthContext::from_claims(&claims).unwrap().method,
        AuthMethod::PasswordPasskey
    );
    let sid = claims.session_id.unwrap().parse().unwrap();
    let session = f.session_record(sid);
    assert_eq!(session.passkey_id, Some(f.passkeys[1].id));
    assert!(session.revoked_at.is_none());
    f.assert_revoked(RevocationReason::PasswordChanged);
    f.assert_passkeys_rewrapped().await;
    f.cleanup();
}

#[tokio::test]
#[ignore = "requires a disposable migrated recovery test database"]
async fn recovery_management_requires_the_grant_for_each_action() {
    let f = PasskeyFixture::new("pk-manage").await;
    let app = &f.account.app_state;
    let user_id = f.account.user.uuid;
    // Every recovery-code management action must reject a stale or
    // removed-passkey grant with 409 — the same conflict contract as
    // change_password — and leave the stored recovery wrap untouched.
    let steps = [
        (
            "POST",
            "/protected/recovery-code/enroll",
            StepUpAction::RecoveryEnroll,
        ),
        (
            "POST",
            "/protected/recovery-code/rotate",
            StepUpAction::RecoveryRotate,
        ),
        (
            "DELETE",
            "/protected/recovery-code",
            StepUpAction::RecoveryDisable,
        ),
    ];
    for (method, route, action) in steps {
        let before = app.db.get_recovery_wrap(user_id).unwrap();
        assert_eq!(
            f.manage_recovery(method, route, None).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let wrong = f.grant(
            StepUpAction::ChangePassword,
            f.passkeys[0].id,
            REQUEST_SESSION,
        );
        assert_eq!(
            f.manage_recovery(method, route, Some(&wrong))
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        // A grant earned with a passkey that is no longer enrolled must fail
        // closed for every recovery-code management action, without touching
        // the stored recovery wrap.
        let removed = f.grant(action, Uuid::new_v4(), REQUEST_SESSION);
        assert_eq!(
            f.manage_recovery(method, route, Some(&removed))
                .await
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            app.db
                .get_recovery_wrap(user_id)
                .unwrap()
                .map(|wrap| wrap.id),
            before.as_ref().map(|wrap| wrap.id),
        );

        let grant = f.grant(action, f.passkeys[1].id, REQUEST_SESSION);
        let response = f.manage_recovery(method, route, Some(&grant)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let after = app.db.get_recovery_wrap(user_id).unwrap();
        match after {
            Some(wrap) => {
                assert_ne!(Some(wrap.id), before.map(|old| old.id));
                let body = response_json(response).await;
                let code = RecoveryCode::parse(body["recovery_code"].as_str().unwrap()).unwrap();
                let binding = compute_recovery_auth_binding(
                    &TEST_ROOT_KEY,
                    f.account.user.project_id,
                    user_id,
                    code.secret_bytes(),
                )
                .unwrap();
                let seed = decrypt_seed_v1(
                    &TEST_ROOT_KEY,
                    &wrap.seed_enc,
                    user_id,
                    f.account.user.project_id,
                    CredentialKind::Recovery,
                    &binding,
                )
                .unwrap();
                assert_eq!(seed.as_slice(), f.seed.as_slice());
            }
            None => assert_eq!(action, StepUpAction::RecoveryDisable),
        }
        assert_eq!(
            f.manage_recovery(method, route, Some(&grant))
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    f.cleanup();
}

#[tokio::test]
#[ignore = "requires a disposable migrated recovery test database"]
async fn preserving_reset_rewraps_each_passkey_and_requires_passkey_login() {
    let f = PasskeyFixture::new("pk-preserve").await;
    let recovery = f.enroll_recovery();
    let app = &f.account.app_state;
    let (proof, request) = f.reset_proof();
    let (router, mail) = reset_mail_router(app).await;
    let mut bad_proof = proof.request_body();
    bad_proof["proof"]["plaintext_secret"] = json!("incorrect-reset-secret");
    let options_uri = "/password-reset/v2/options";
    assert_generic_bad_request(
        send(
            router.clone(),
            v2_request("POST", options_uri, Some(bad_proof), None),
        )
        .await,
    )
    .await;
    let response = send(
        router.clone(),
        v2_request("POST", options_uri, Some(proof.request_body()), None),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response_json(response).await,
        json!({
            "passkeys_enrolled": true, "recovery_enrolled": true, "destructive_reset_available": true,
        })
    );
    assert!(!reset_request_by_id(app, request.id).is_reset);

    let response = complete_request(
        router,
        tokenless_complete_body(&proof, NEW_PASSWORD, preserve_mode(&recovery.display())),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response_json(response).await,
        json!({
            "message": "Password reset successful.", "passkey_login_required": true,
            "user_id": f.account.user.uuid,
        })
    );
    assert!(reset_request_by_id(app, request.id).is_reset);
    f.assert_revoked(RevocationReason::PasswordChanged);
    f.assert_passkeys_rewrapped().await;
    let html = mail
        .single_confirmation(&f.account, &proof, NEW_PASSWORD)
        .await;
    assert!(!html.contains("passkeys"));
    // The failed confirmation send has finished; the reset stays committed.
    assert!(reset_request_by_id(app, request.id).is_reset);
    f.assert_passkeys_rewrapped().await;
    f.cleanup();
}

#[tokio::test]
#[ignore = "requires a disposable migrated recovery test database"]
async fn lost_passkey_recovery_requires_new_password_and_returns_no_tokens() {
    let f = PasskeyFixture::new("pk-recover").await;
    let recovery = f.enroll_recovery();
    let app = &f.account.app_state;
    let (proof, request) = f.reset_proof();
    let (router, rejected_mail) = reset_mail_router(app).await;
    let body = tokenless_complete_body(&proof, NEW_PASSWORD, recover_mode(&recovery.display()));
    let mut invalid = body.clone();
    invalid["proof"]["plaintext_secret"] = json!("incorrect-reset-secret");
    assert_generic_bad_request(complete_request(router.clone(), invalid).await).await;
    let mut missing = body.clone();
    missing.as_object_mut().unwrap().remove("new_password");
    assert_eq!(
        complete_request(router.clone(), missing).await.status(),
        StatusCode::BAD_REQUEST
    );
    let mut too_short = body.clone();
    too_short["new_password"] = json!("short");
    assert!(complete_request(router.clone(), too_short)
        .await
        .status()
        .is_client_error());
    assert_generic_bad_request(
        complete_request(
            router.clone(),
            tokenless_complete_body(&proof, NEW_PASSWORD, recover_mode("malformed-code")),
        )
        .await,
    )
    .await;
    assert!(!reset_request_by_id(app, request.id).is_reset);

    let wrong_code = RecoveryCode {
        secret: Zeroizing::new([0x23; 32]),
    };
    assert_generic_bad_request(
        complete_request(
            router,
            tokenless_complete_body(&proof, NEW_PASSWORD, recover_mode(&wrong_code.display())),
        )
        .await,
    )
    .await;
    assert!(reset_request_by_id(app, request.id).is_reset);
    rejected_mail.assert_empty().await;
    let (router, mail) = reset_mail_router(app).await;
    let (proof, request) = f.reset_proof();
    let body = tokenless_complete_body(&proof, NEW_PASSWORD, recover_mode(&recovery.display()));
    let response = complete_request(router.clone(), body.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response_json(response).await,
        json!({ "message": "Password reset successful.", "user_id": f.account.user.uuid })
    );
    let user = &f.account.user;
    assert_eq!(app.db.count_user_passkeys_for_user(user.uuid).unwrap(), 0);
    assert_no_wraps(app, user.uuid, CredentialKind::PasswordPasskey);
    let login = app
        .authenticate_user(
            Some(f.account.email.clone()),
            None,
            NEW_PASSWORD.to_string(),
            user.project_id,
        )
        .await
        .unwrap()
        .unwrap();
    let seed = app
        .decrypt_seed_for_auth_context(&login.user, &login.auth_context)
        .unwrap();
    assert_eq!(seed.as_slice(), f.seed.as_slice());
    assert!(app
        .authenticate_user(
            Some(f.account.email.clone()),
            None,
            f.account.password.to_string(),
            user.project_id
        )
        .await
        .unwrap()
        .is_none());
    f.assert_revoked(RevocationReason::PasskeyRecovered);
    assert!(reset_request_by_id(app, request.id).is_reset);
    assert_generic_bad_request(complete_request(router, body).await).await;
    f.assert_removal_email(mail, &proof, &recovery).await;
    // The failed confirmation send has finished; the recovery stays committed.
    assert!(reset_request_by_id(app, request.id).is_reset);
    assert_eq!(app.db.count_user_passkeys_for_user(user.uuid).unwrap(), 0);
    assert_no_wraps(app, user.uuid, CredentialKind::PasswordPasskey);
    f.assert_revoked(RevocationReason::PasskeyRecovered);
    f.cleanup();
}

#[tokio::test]
#[ignore = "requires a disposable migrated recovery test database"]
async fn destructive_reset_clears_passkeys_and_every_previous_session() {
    let f = PasskeyFixture::new("pk-destruct").await;
    let recovery = f.enroll_recovery();
    let app = &f.account.app_state;
    let (proof, request) = f.reset_proof();
    let (router, mail) = reset_mail_router(app).await;
    let reset = complete_body(&proof, NEW_PASSWORD, destructive_mode(true));
    let response = complete_request(router.clone(), reset.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response_json(response).await;
    assert!(body["access_token"].is_string());
    assert!(body["refresh_token"].is_string());
    let user_id = f.account.user.uuid;
    assert_eq!(app.db.count_user_passkeys_for_user(user_id).unwrap(), 0);
    assert_no_wraps(app, user_id, CredentialKind::Recovery);
    assert_no_wraps(app, user_id, CredentialKind::PasswordPasskey);
    assert!(app.db.get_auth_session(f.user_session).unwrap().is_none());
    assert!(app
        .db
        .get_auth_session(f.managed_session)
        .unwrap()
        .is_none());
    assert!(reset_request_by_id(app, request.id).is_reset);
    assert_generic_bad_request(complete_request(router, reset).await).await;
    f.assert_removal_email(mail, &proof, &recovery).await;
    // The failed confirmation send has finished; the reset stays committed.
    assert!(reset_request_by_id(app, request.id).is_reset);
    assert_eq!(app.db.count_user_passkeys_for_user(user_id).unwrap(), 0);
    assert_no_wraps(app, user_id, CredentialKind::Recovery);
    assert_no_wraps(app, user_id, CredentialKind::PasswordPasskey);
    f.cleanup();
}

#[derive(Clone, Copy, Debug)]
enum InvalidPasskeyState {
    ReplacedPublicKey,
    MismatchedAlgorithm,
    SwappedWrap,
    DifferentSeed,
    MissingWrap,
    ExtraPasswordWrap,
    OrphanWrap,
    SwappedPasswordEnc,
}

impl InvalidPasskeyState {
    async fn apply(self, f: &PasskeyFixture) {
        let app = &f.account.app_state;
        let user = &f.account.user;
        let [first, second] = &f.passkeys;
        let get_wrap = |key: &UserPasskey| {
            let lookup = passkey_credential_lookup_hash(
                &TEST_ROOT_KEY,
                user.project_id,
                user.uuid,
                &key.rp_id,
                &key.credential_id,
            )
            .unwrap();
            app.db
                .get_user_seed_wrapping_by_credential(
                    user.uuid,
                    CredentialKind::PasswordPasskey.as_str(),
                    lookup.as_bytes(),
                    SEED_WRAP_VERSION_V1,
                )
                .unwrap()
                .unwrap()
        };
        // Sealed under the same enclave key so the substitution is
        // byte-plausible to any reader; only the plaintext differs.
        let swapped_password_enc = match self {
            Self::SwappedPasswordEnc => {
                let secret_key = secp256k1::SecretKey::from_slice(&TEST_ROOT_KEY).unwrap();
                Some(
                    crate::encrypt::encrypt_with_key(&secret_key, b"attacker-password-verifier")
                        .await,
                )
            }
            _ => None,
        };
        let conn = &mut app.db.get_pool().get().unwrap();
        match self {
            Self::ReplacedPublicKey => {
                diesel::update(user_passkeys::table.find(second.id))
                    .set(user_passkeys::public_key_data.eq(&first.public_key_data))
                    .execute(conn)
                    .unwrap();
            }
            Self::MismatchedAlgorithm => {
                diesel::update(user_passkeys::table.find(second.id))
                    .set(user_passkeys::cose_alg.eq("es384"))
                    .execute(conn)
                    .unwrap();
            }
            Self::SwappedWrap => {
                let copied = get_wrap(first);
                diesel::update(user_seed_wrappings::table.find(get_wrap(second).id))
                    .set(user_seed_wrappings::seed_enc.eq(copied.seed_enc))
                    .execute(conn)
                    .unwrap();
            }
            Self::DifferentSeed => {
                // The second wrap still authenticates, but the seed bytes differ.
                let mut other_seed = f.seed.clone();
                other_seed.push(b' ');
                let (kind, identifier) = AppState::password_login_identifier_for_user(user);
                let facts = second.password_facts(kind, &identifier, &f.verifier);
                let wrapping =
                    new_password_passkey_seed_wrapping(&TEST_ROOT_KEY, user, &facts, &other_seed)
                        .unwrap();
                wrapping.upsert_by_credential(conn).unwrap();
            }
            Self::MissingWrap => {
                diesel::delete(user_seed_wrappings::table.find(get_wrap(second).id))
                    .execute(conn)
                    .unwrap();
            }
            Self::ExtraPasswordWrap => {
                app.new_password_seed_wrapping_for_user(user, &f.verifier, &f.seed)
                    .unwrap()
                    .insert(conn)
                    .unwrap();
            }
            Self::SwappedPasswordEnc => {
                // A DB attacker replaces users.password_enc with a
                // ciphertext of their own verifier. Lost-passkey recovery
                // must not seal the victim's seed to a password the attacker
                // chose: the pre-rewrap verification decrypts the stored
                // verifier and fails AEAD against the victim's wraps.
                diesel::update(users::table.filter(users::uuid.eq(user.uuid)))
                    .set(users::password_enc.eq(swapped_password_enc))
                    .execute(conn)
                    .unwrap();
            }
            Self::OrphanWrap => {
                // A password_passkey wrap whose lookup hash matches no
                // user_passkeys row: the strict 1:1 bijection must reject
                // the account before any credential work runs.
                let copied = get_wrap(first);
                let orphan_lookup = passkey_credential_lookup_hash(
                    &TEST_ROOT_KEY,
                    user.project_id,
                    user.uuid,
                    "localhost",
                    &[0x0F; 64],
                )
                .unwrap();
                NewUserSeedWrapping::new(
                    user.uuid,
                    CredentialKind::PasswordPasskey.as_str(),
                    orphan_lookup.as_bytes().to_vec(),
                    SEED_WRAP_VERSION_V1,
                    copied.seed_enc,
                )
                .insert(conn)
                .unwrap();
            }
        }
    }
}

#[derive(Debug, PartialEq)]
struct CredentialSnapshot {
    password_enc: Option<Vec<u8>>,
    legacy_cutoff: Option<i64>,
    updated_at: chrono::DateTime<Utc>,
    passkeys: Vec<(Uuid, Vec<u8>, Vec<u8>, String)>,
    wraps: Vec<(i64, Vec<u8>, i32)>,
    sessions: Vec<(Uuid, Vec<u8>, Option<i64>)>,
    reset_used: bool,
}

fn snapshot(f: &PasskeyFixture, request: &PasswordResetRequest) -> CredentialSnapshot {
    let app = &f.account.app_state;
    let id = f.account.user.uuid;
    let user = app.db.get_user_by_uuid(id).unwrap();
    let conn = &mut app.db.get_pool().get().unwrap();
    CredentialSnapshot {
        password_enc: user.password_enc,
        legacy_cutoff: user.legacy_tokens_revoked_before,
        updated_at: user.updated_at,
        passkeys: user_passkeys::table
            .filter(user_passkeys::user_id.eq(id))
            .order(user_passkeys::id)
            .select((
                user_passkeys::id,
                user_passkeys::credential_id,
                user_passkeys::public_key_data,
                user_passkeys::cose_alg,
            ))
            .load(conn)
            .unwrap(),
        wraps: user_seed_wrappings::table
            .filter(user_seed_wrappings::user_id.eq(id))
            .order(user_seed_wrappings::id)
            .select((
                user_seed_wrappings::id,
                user_seed_wrappings::seed_enc,
                user_seed_wrappings::recovery_use_count,
            ))
            .load(conn)
            .unwrap(),
        sessions: auth_sessions::table
            .filter(auth_sessions::user_id.eq(id))
            .order(auth_sessions::session_id)
            .select((
                auth_sessions::session_id,
                auth_sessions::ciphertext,
                auth_sessions::revoked_at,
            ))
            .load(conn)
            .unwrap(),
        reset_used: reset_request_by_id(app, request.id).is_reset,
    }
}

#[tokio::test]
#[ignore = "requires a disposable migrated recovery test database"]
async fn credential_lifecycle_rejects_inconsistent_passkey_rows_and_wraps_without_writing() {
    for invalid in [
        InvalidPasskeyState::MismatchedAlgorithm,
        InvalidPasskeyState::ReplacedPublicKey,
        InvalidPasskeyState::SwappedWrap,
        InvalidPasskeyState::DifferentSeed,
        InvalidPasskeyState::MissingWrap,
        InvalidPasskeyState::ExtraPasswordWrap,
        InvalidPasskeyState::OrphanWrap,
        InvalidPasskeyState::SwappedPasswordEnc,
    ] {
        let f = PasskeyFixture::new("pk-invalid").await;
        let recovery = f.enroll_recovery();
        let (proof, request) = f.reset_proof();
        let (router, mail) = reset_mail_router(&f.account.app_state).await;
        invalid.apply(&f).await;
        let before = snapshot(&f, &request);

        let grant = f.grant(
            StepUpAction::ChangePassword,
            f.passkeys[0].id,
            REQUEST_SESSION,
        );
        assert_eq!(
            f.change_password(Some(&grant)).await.status(),
            StatusCode::CONFLICT,
            "{invalid:?}"
        );
        assert_eq!(
            snapshot(&f, &request),
            before,
            "password change wrote with {invalid:?}"
        );

        let response = complete_request(
            router.clone(),
            tokenless_complete_body(&proof, NEW_PASSWORD, preserve_mode(&recovery.display())),
        )
        .await;
        assert_generic_bad_request(response).await;
        assert_eq!(
            snapshot(&f, &request),
            before,
            "preserving reset wrote with {invalid:?}"
        );

        let response = complete_request(
            router,
            tokenless_complete_body(&proof, NEW_PASSWORD, recover_mode(&recovery.display())),
        )
        .await;
        assert_generic_bad_request(response).await;
        assert_eq!(
            snapshot(&f, &request),
            before,
            "lost-passkey recovery wrote with {invalid:?}"
        );
        mail.assert_empty().await;
        f.cleanup();
    }
}

#[tokio::test]
#[ignore = "requires a disposable migrated recovery test database"]
async fn wrong_password_rejections_match_across_account_states_and_rate_limit_together() {
    let f = PasskeyFixture::new("pk-parity").await;
    let app_state = f.account.app_state.clone();
    let project = first_active_project(&app_state);
    let router = login_router(app_state.clone());
    let marker = Uuid::new_v4();

    // A non-2FA password account in the same app.
    let plain_email = format!("passkey-parity-plain-{marker}@example.com");
    let plain_user = app_state
        .register_user(RegisterCredentials {
            name: Some("Parity Plain".to_owned()),
            email: Some(plain_email.clone()),
            password: test_credential("passkey-parity-plain").to_owned(),
            client_id: project.client_id,
        })
        .await
        .unwrap();

    // An OAuth-only account: a stored user with no password verifier.
    let oauth_email = format!("passkey-parity-oauth-{marker}@example.com");
    let oauth_user = app_state
        .db
        .create_user(NewUser::new(Some(oauth_email.clone()), None, project.id))
        .unwrap();

    // A missing account never gets a row.
    let missing_email = format!("passkey-parity-missing-{marker}@example.com");

    let states: [(&str, String); 4] = [
        ("2FA", f.account.email.clone()),
        ("non-2FA", plain_email.clone()),
        ("OAuth-only", oauth_email.clone()),
        ("missing", missing_email.clone()),
    ];

    let wrong_password = |email: &str| {
        json!({
            "email": email,
            "password": "definitely-not-any-accounts-password",
            "client_id": project.client_id,
        })
    };

    // A wrong password must be indistinguishable across all four account
    // states on both login endpoints: same status, same headers, same body.
    for endpoint in ["/login", "/login/v2"] {
        let mut baseline: Option<(StatusCode, axum::http::HeaderMap, serde_json::Value)> = None;
        for (label, email) in &states {
            let response = send(
                router.clone(),
                v2_request("POST", endpoint, Some(wrong_password(email)), None),
            )
            .await;
            let status = response.status();
            let headers = response.headers().clone();
            let body = response_json(response).await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "{label} wrong password on {endpoint}: {body}"
            );
            match &baseline {
                None => baseline = Some((status, headers, body)),
                Some((baseline_status, baseline_headers, baseline_body)) => {
                    assert_eq!(&status, baseline_status, "{label} status on {endpoint}");
                    assert_eq!(&headers, baseline_headers, "{label} headers on {endpoint}");
                    assert_eq!(&body, baseline_body, "{label} body on {endpoint}");
                }
            }
        }
    }

    // Wrong passwords charge login_attempt for every account state, so all
    // four must flip to 429 on the same attempt.
    let mut limited_at = [None; 4];
    for attempt in 0..40 {
        let mut all_limited = true;
        for (idx, (label, email)) in states.iter().enumerate() {
            let response = send(
                router.clone(),
                v2_request("POST", "/login/v2", Some(wrong_password(email)), None),
            )
            .await;
            let status = response.status();
            if status == StatusCode::TOO_MANY_REQUESTS {
                if limited_at[idx].is_none() {
                    limited_at[idx] = Some(attempt);
                }
            } else {
                assert_eq!(
                    status,
                    StatusCode::UNAUTHORIZED,
                    "{label} attempt {attempt}: {status}"
                );
                all_limited = false;
            }
        }
        if all_limited {
            break;
        }
    }
    let flips: Vec<usize> = limited_at
        .iter()
        .map(|flip| flip.expect("every account state must hit the login rate limit"))
        .collect();
    assert!(
        flips.iter().all(|flip| *flip == flips[0]),
        "every account state must hit 429 on the same attempt: {flips:?}"
    );

    // The 429 itself must also be indistinguishable across account states.
    // `retry-after` is a per-request countdown to the same shared window, so
    // it is compared for presence, not for the exact remaining seconds.
    let mut baseline: Option<(StatusCode, axum::http::HeaderMap, serde_json::Value)> = None;
    for (label, email) in &states {
        let response = send(
            router.clone(),
            v2_request("POST", "/login/v2", Some(wrong_password(email)), None),
        )
        .await;
        let status = response.status();
        let mut headers = response.headers().clone();
        assert!(
            headers.remove("retry-after").is_some(),
            "{label} 429 must carry retry-after"
        );
        let body = response_json(response).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{label}: {body}");
        match &baseline {
            None => baseline = Some((status, headers, body)),
            Some((baseline_status, baseline_headers, baseline_body)) => {
                assert_eq!(&status, baseline_status, "{label} 429 status");
                assert_eq!(&headers, baseline_headers, "{label} 429 headers");
                assert_eq!(&body, baseline_body, "{label} 429 body");
            }
        }
    }

    let _ = app_state.db.delete_user(&plain_user);
    let _ = app_state.db.delete_user(&oauth_user);
    f.cleanup();
}

#[tokio::test]
#[ignore = "requires a disposable migrated recovery test database"]
async fn passkey_password_change_rolls_back_when_the_replacement_session_insert_fails() {
    let f = PasskeyFixture::new("pk-change-rollback").await;
    let app = &f.account.app_state;
    let user = &f.account.user;
    let approving = &f.passkeys[1];
    let (new_verifier, new_password_enc) = app
        .encrypt_user_password_verifier(NEW_PASSWORD.to_string())
        .await
        .unwrap();
    let (kind, identifier) = AppState::password_login_identifier_for_user(user);
    let binding = compute_password_passkey_auth_binding(
        &TEST_ROOT_KEY,
        user.project_id,
        user.uuid,
        &approving.password_facts(kind, &identifier, &new_verifier),
    )
    .unwrap();
    let lookup_hash = passkey_credential_lookup_hash(
        &TEST_ROOT_KEY,
        user.project_id,
        user.uuid,
        &approving.rp_id,
        &approving.credential_id,
    )
    .unwrap();
    let grant = StepUpGrant {
        user_id: user.uuid,
        project_id: user.project_id,
        caller_session_id: f.user_session,
        action: StepUpAction::ChangePassword,
        passkey_id: approving.id,
        credential_lookup_hash: *lookup_hash.as_bytes(),
        expected_email: user.email.clone(),
        verified_password_verifier: f.verifier.clone(),
        expected_password_enc: user.password_enc.clone().unwrap(),
    };
    let new_context = AuthContext::new(
        AuthMethod::PasswordPasskey,
        user.project_id,
        *binding.as_bytes(),
    );
    let replacement = crate::jwt::prepare_durable_user_session(
        user,
        &new_context,
        app,
        None,
        Some(PasskeySessionAttribution::new(
            approving.id,
            *lookup_hash.as_bytes(),
        )),
    )
    .unwrap();
    let deployment = app.app_mode.to_string();
    let change = |session: &NewAuthSessionRow| {
        app.db.change_passkey_password(
            user,
            crate::db::PasskeyStepUpProof {
                grant: &grant,
                enclave_key: &TEST_ROOT_KEY,
                seed: &f.seed,
                deployment: &deployment,
            },
            new_password_enc.clone(),
            &new_verifier,
            &binding,
            session,
            &deployment,
        )
    };

    // Colliding with the managed host session's key makes the replacement
    // insert fail after the rewrap, password update, and revocation ran.
    let mut colliding = replacement.row.clone();
    colliding.session_id = f.managed_session;
    assert!(matches!(
        change(&colliding),
        Err(crate::DBError::AuthSessionAlreadyExists)
    ));
    let reloaded = app.db.get_user_by_uuid(user.uuid).unwrap();
    assert_eq!(reloaded.password_enc, user.password_enc);
    for passkey in &f.passkeys {
        let old_context = passkey_context(user, passkey, &f.verifier);
        assert!(app
            .decrypt_seed_for_auth_context(user, &old_context)
            .is_ok());
    }
    for session_id in [f.user_session, f.managed_session] {
        assert!(f.session_record(session_id).revoked_at.is_none());
    }
    assert!(app
        .db
        .get_auth_session(replacement.session_id)
        .unwrap()
        .is_none());

    change(&replacement.row).expect("the valid replacement commits");
    assert!(f
        .session_record(replacement.session_id)
        .revoked_at
        .is_none());
    f.assert_revoked(RevocationReason::PasswordChanged);
    f.assert_passkeys_rewrapped().await;
    f.cleanup();
}

async fn assert_upgrade_required(response: axum::http::Response<Body>) {
    assert_eq!(response.status(), StatusCode::UPGRADE_REQUIRED);
    assert_eq!(
        response.headers()["x-opensecret-error-code"],
        "passkey_reset_upgrade_required"
    );
    let body = response_json(response).await;
    assert_eq!(body["status"], json!(426));
    assert_eq!(body["error"], json!("passkey_reset_upgrade_required"));
    assert!(body["message"].as_str().is_some_and(|m| !m.is_empty()));
}

#[tokio::test]
#[ignore = "requires a disposable migrated recovery test database"]
async fn tokenless_reset_refuses_older_clients_without_spending_the_proof() {
    let f = PasskeyFixture::new("pk-upgrade").await;
    let recovery = f.enroll_recovery();
    let (proof, request) = f.reset_proof();
    let (router, refused_mail) = reset_mail_router(&f.account.app_state).await;
    let before = snapshot(&f, &request);

    // A bad proof gets the generic rejection, so the upgrade error never
    // reveals passkey enrollment to someone without the emailed code.
    let mut bad_proof = complete_body(&proof, NEW_PASSWORD, preserve_mode(&recovery.display()));
    bad_proof["proof"]["plaintext_secret"] = json!("incorrect-reset-secret");
    assert_generic_bad_request(complete_request(router.clone(), bad_proof).await).await;

    let wrong_code = RecoveryCode {
        secret: Zeroizing::new([0x23; 32]),
    };
    for (mode, allow) in [
        (preserve_mode(&recovery.display()), None),
        (preserve_mode(&recovery.display()), Some(false)),
        (recover_mode(&recovery.display()), None),
        (recover_mode(&recovery.display()), Some(false)),
        // Refused before the code is tried, so a wrong one burns nothing.
        (preserve_mode(&wrong_code.display()), None),
    ] {
        let mut body = complete_body(&proof, NEW_PASSWORD, mode);
        if let Some(allow) = allow {
            body["allow_tokenless_completion"] = json!(allow);
        }
        assert_upgrade_required(complete_request(router.clone(), body).await).await;
        assert_eq!(snapshot(&f, &request), before);
    }
    drop(router);
    refused_mail.assert_empty().await;

    let response = complete_request(
        login_router(f.account.app_state.clone()),
        tokenless_complete_body(&proof, NEW_PASSWORD, preserve_mode(&recovery.display())),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response_json(response).await,
        json!({
            "message": "Password reset successful.", "passkey_login_required": true,
            "user_id": f.account.user.uuid,
        })
    );
    assert!(reset_request_by_id(&f.account.app_state, request.id).is_reset);
    f.assert_passkeys_rewrapped().await;
    f.cleanup();
}

/// A passkey enrolled after the route read the account's state still turns
/// the reset tokenless; the transaction refuses it under the user lock before
/// consuming the proof.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a disposable migrated recovery test database"]
async fn reset_transaction_rechecks_tokenless_outcome_under_the_user_lock() {
    let f = PasskeyFixture::new("pk-upgrade-tx").await;
    let recovery = f.enroll_recovery();
    let (proof, request) = f.reset_proof();
    let before = snapshot(&f, &request);
    let app = &f.account.app_state;
    let user = &f.account.user;
    let recovery_wrap = app.db.get_recovery_wrap(user.uuid).unwrap().unwrap();
    let password_wrap =
        NewUserSeedWrapping::new(user.uuid, "password", vec![2; 32], 1, vec![3; 32]);

    let result = app.db.complete_preserving_password_reset(
        user,
        &request,
        &recovery_wrap,
        vec![4; 32],
        crate::db::RecoveryResetWrapping::Password(password_wrap),
        false,
        &app.app_mode.to_string(),
        &TEST_ROOT_KEY,
    );

    assert!(matches!(
        result,
        Err(crate::DBError::TokenlessResetNotAllowed)
    ));
    assert_eq!(snapshot(&f, &request), before);

    // Through the route: the passkeys are gone when the route reads the
    // account, so it expects a token-bearing reset, and they are back by the
    // time its transaction takes the user lock.
    #[derive(diesel::QueryableByName)]
    struct Blocked {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        count: i64,
    }
    use diesel::connection::SimpleConnection;
    use diesel::Connection;
    let (router, refused_mail) = reset_mail_router(app).await;
    let conn = &mut app.db.get_pool().get().unwrap();
    conn.batch_execute(&format!(
        "CREATE TEMP TABLE hidden_passkeys AS SELECT * FROM user_passkeys WHERE user_id = '{id}';
         CREATE TEMP TABLE hidden_wraps AS SELECT * FROM user_seed_wrappings
           WHERE user_id = '{id}' AND credential_kind = 'password_passkey';
         DELETE FROM user_seed_wrappings WHERE id IN (SELECT id FROM hidden_wraps);
         DELETE FROM user_passkeys WHERE id IN (SELECT id FROM hidden_passkeys);",
        id = user.uuid
    ))
    .unwrap();
    let mut pending = None;
    conn.transaction::<_, diesel::result::Error, _>(|conn| {
        crate::models::schema::users::table
            .filter(crate::models::schema::users::uuid.eq(user.uuid))
            .for_update()
            .first::<crate::models::users::User>(conn)?;
        conn.batch_execute(
            "INSERT INTO user_passkeys SELECT * FROM hidden_passkeys;
             INSERT INTO user_seed_wrappings SELECT * FROM hidden_wraps;",
        )?;
        pending = Some(tokio::spawn(complete_request(
            router,
            complete_body(&proof, NEW_PASSWORD, preserve_mode(&recovery.display())),
        )));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            // pg_stat_activity is snapshotted once per transaction.
            diesel::sql_query("SELECT pg_stat_clear_snapshot()").execute(conn)?;
            let blocked = diesel::sql_query(
                "SELECT count(*) FROM pg_stat_activity WHERE pg_blocking_pids(pid) @> ARRAY[pg_backend_pid()]",
            )
            .get_result::<Blocked>(conn)?;
            if blocked.count > 0 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the reset must wait on the user-row lock"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Ok(())
    })
    .unwrap();
    conn.batch_execute("DROP TABLE hidden_passkeys; DROP TABLE hidden_wraps;")
        .unwrap();
    assert_upgrade_required(pending.unwrap().await.unwrap()).await;
    assert_eq!(snapshot(&f, &request), before);
    refused_mail.assert_empty().await;
    f.cleanup();
}
